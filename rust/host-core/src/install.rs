//! 插件安装：把一个 `.zip` 变成「一个目录 + 一份通过校验的 manifest」。
//!
//! 为什么要有这一层：在此之前两端都是「手填二进制路径」—— 那等于让使用者
//! 自己保证「这个 .so 与这份 manifest 是配套的」，而宿主没有任何依据。
//! 装上之后，id / version / 权限 / 该平台上哪份二进制，全部来自包里的
//! `manifest.json`，宿主只需要校验它。
//!
//! 三个刻意的选择：
//!
//! 1. **先校验全部条目名，再解压任何一个字节。** 不是「跳过可疑条目」——
//!    那种写法会给出一半的包。整包拒绝更简单，也更容易在测试里断言
//!    「外部一个文件都没多」。
//! 2. **先解到临时目录，再整体换名。** 解压到一半失败时，用户看到的是
//!    「没装上」，而不是一个装了一半的插件目录（那种目录能加载，会让人
//!    以为是插件本身的 bug）。
//! 3. **支持单层目录布局。** `zip` 命令默认会包一层 `<name>/`，强迫打包者
//!    改命令行不如识别它。但要「只有一个共同顶层目录」且其中确实有
//!    `manifest.json`，否则不剥。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::manifest::{validate_manifest, current_platform, PluginManifest};

/// 安装成功的结果。`manifest_json` 一并给出，免得调用方再读一次文件
/// （读完到用之间文件可能已经被换掉）。
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub id: String,
    pub version: String,
    /// 安装目录（`<plugins_root>/<id>`）
    pub dir: PathBuf,
    /// 当前平台的那份二进制，已确认存在
    pub binary: PathBuf,
    pub manifest_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// 磁盘/权限问题
    Io(String),
    /// zip 本身坏了、缺 manifest
    BadPackage(String),
    /// manifest 存在但校验没过 —— 与 `xianhost_set_manifest` 同一个判据，
    /// 错误码也用同一个 311，调用方不必分两套
    ManifestRejected(String),
    /// 目录里有非法条目名（`..`、绝对路径、盘符）
    UnsafeEntry(String),
    /// manifest 声明了当前平台的二进制，但包里没有
    MissingBinary(String),
}

impl InstallError {
    /// 3xx：311 = manifest 被拒（与 `HostErrorCode::ManifestRejected` 同值），
    /// 312 = 安装失败。分开的理由：前者用户可以改 manifest 重试，
    /// 后者要重新打包。
    pub fn code(&self) -> u32 {
        match self {
            InstallError::ManifestRejected(_) => 311,
            _ => 312,
        }
    }
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::Io(m) => write!(f, "IO: {m}"),
            InstallError::BadPackage(m) => write!(f, "包有问题: {m}"),
            InstallError::ManifestRejected(m) => write!(f, "manifest 被拒: {m}"),
            InstallError::UnsafeEntry(m) => write!(f, "条目名非法: {m}"),
            InstallError::MissingBinary(m) => write!(f, "包内缺二进制: {m}"),
        }
    }
}

/// 把条目名收成安全的相对路径。**这是唯一的路径净化点**。
///
/// 拒绝：绝对路径、带盘符、任何 `..` 段。允许空段与 `.`（`./a` 与 `a` 等价）。
/// 反斜杠先统一成 `/`，因为 Windows 打的包含反斜杠，而 zip 规范是 `/`。
fn safe_rel(name: &str) -> Result<PathBuf, InstallError> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return Err(InstallError::UnsafeEntry(name.to_string()));
    }
    let mut out = PathBuf::new();
    for comp in normalized.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            return Err(InstallError::UnsafeEntry(name.to_string()));
        }
        out.push(comp);
    }
    if out.as_os_str().is_empty() {
        return Err(InstallError::UnsafeEntry(name.to_string()));
    }
    Ok(out)
}

/// 唯一的临时名来源：进程 id + 纳秒。够用且不引依赖。
fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{}", std::process::id(), nanos)
}

/// 从 zip 安装。`plugins_root` 下会建 `<id>/`。
pub fn install_zip(zip_path: &Path, plugins_root: &Path) -> Result<InstalledPlugin, InstallError> {
    let file = fs::File::open(zip_path).map_err(|e| InstallError::Io(format!("打开 {zip_path:?}: {e}")))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| InstallError::BadPackage(format!("不是合法 zip: {e}")))?;

    // 1. 先收全部条目名并净化。任何一个非法就整包拒 —— 不解压任何字节。
    let mut entries: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let f = archive
            .by_index(i)
            .map_err(|e| InstallError::BadPackage(format!("读第 {i} 个条目: {e}")))?;
        let raw = f.name().to_string();
        if f.is_dir() {
            continue;
        }
        safe_rel(&raw)?;
        entries.push((i, raw));
    }
    if entries.is_empty() {
        return Err(InstallError::BadPackage("包是空的".into()));
    }

    // 2. 剥掉单层目录（`zip -r x.zip plugin/` 的常见结果）。
    let prefix = common_prefix(&entries);
    let rel_of = |raw: &str| -> String {
        raw.strip_prefix(prefix.as_str()).unwrap_or(raw).to_string()
    };

    // 3. 读 manifest 并校验。判据与 `xianhost_set_manifest` 完全一致。
    let manifest_idx = entries
        .iter()
        .find(|(_, raw)| rel_of(raw) == "manifest.json")
        .map(|(i, _)| *i)
        .ok_or_else(|| InstallError::BadPackage("包里没有 manifest.json".into()))?;
    let manifest_json = {
        let mut buf = String::new();
        archive
            .by_index(manifest_idx)
            .map_err(|e| InstallError::BadPackage(format!("读 manifest: {e}")))?
            .read_to_string(&mut buf)
            .map_err(|e| InstallError::BadPackage(format!("manifest 不是 UTF-8: {e}")))?;
        buf
    };
    let raw_manifest: serde_json::Value = serde_json::from_str(&manifest_json)
        .map_err(|e| InstallError::ManifestRejected(format!("不是合法 JSON: {e}")))?;
    let manifest: PluginManifest = validate_manifest(&raw_manifest, "0.1.0")
        .map_err(|e| InstallError::ManifestRejected(e.message))?;

    // 4. 当前平台的二进制必须在包里。`binary` 是相对安装目录的路径。
    let platform = current_platform();
    let bin_rel = manifest
        .binary
        .get(platform)
        .ok_or_else(|| InstallError::MissingBinary(format!("manifest.binary 没有 {platform}")))?
        .clone();
    let bin_rel = safe_rel(&bin_rel)?;
    let bin_rel_str = bin_rel.to_string_lossy().replace('\\', "/");
    if !entries.iter().any(|(_, raw)| rel_of(raw) == bin_rel_str) {
        return Err(InstallError::MissingBinary(format!(
            "manifest 指向 {bin_rel_str}，但包里没有这个条目"
        )));
    }

    // 5. 解到临时目录
    fs::create_dir_all(plugins_root)
        .map_err(|e| InstallError::Io(format!("建 {plugins_root:?}: {e}")))?;
    let tmp = plugins_root.join(format!(".tmp-{}-{}", manifest.id, unique_suffix()));
    if let Err(e) = extract_all(&mut archive, &entries, &prefix, &tmp) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }

    // 6. 整体换名。旧版本先挪开，换完再删 —— 失败时至少还能退回去。
    let final_dir = plugins_root.join(&manifest.id);
    let bin_abs = final_dir.join(&bin_rel);
    let trash = plugins_root.join(format!(".trash-{}-{}", manifest.id, unique_suffix()));
    let had_old = final_dir.exists();
    if had_old {
        fs::rename(&final_dir, &trash)
            .map_err(|e| InstallError::Io(format!("挪开旧版本: {e}")))?;
    }
    if let Err(e) = fs::rename(&tmp, &final_dir) {
        if had_old {
            let _ = fs::rename(&trash, &final_dir);
        }
        let _ = fs::remove_dir_all(&tmp);
        return Err(InstallError::Io(format!("换名成 {final_dir:?}: {e}")));
    }
    if had_old {
        let _ = fs::remove_dir_all(&trash);
    }

    if !bin_abs.is_file() {
        return Err(InstallError::BadPackage(format!(
            "解压后 {bin_abs:?} 不是文件（manifest 写的是 {bin_rel_str}）"
        )));
    }

    Ok(InstalledPlugin {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        dir: final_dir,
        binary: bin_abs,
        manifest_json,
    })
}

/// 只有一个共同顶层目录时返回 `"dir/"`，否则空串。
fn common_prefix(entries: &[(usize, String)]) -> String {
    let mut first: Option<&str> = None;
    for (_, raw) in entries {
        let top = raw.split('/').next().unwrap_or("");
        // 顶层就是文件（比如根下的 manifest.json）→ 没有共同目录
        if !raw.contains('/') {
            return String::new();
        }
        match first {
            None => first = Some(top),
            Some(f) if f == top => {}
            Some(_) => return String::new(),
        }
    }
    match first {
        Some(t) => format!("{t}/"),
        None => String::new(),
    }
}

fn extract_all<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    entries: &[(usize, String)],
    prefix: &str,
    dest: &Path,
) -> Result<(), InstallError> {
    fs::create_dir_all(dest).map_err(|e| InstallError::Io(format!("建临时目录: {e}")))?;
    for (idx, raw) in entries {
        let rel = raw.strip_prefix(prefix).unwrap_or(raw);
        if rel.is_empty() {
            continue;
        }
        // 净化过一次，这里再用一遍：不依赖「前面已经验过」这种跨函数假设
        let rel = safe_rel(rel)?;
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| InstallError::Io(format!("建 {parent:?}: {e}")))?;
        }
        let mut src = archive
            .by_index(*idx)
            .map_err(|e| InstallError::BadPackage(format!("读 {raw}: {e}")))?;
        let mut out = fs::File::create(&target)
            .map_err(|e| InstallError::Io(format!("写 {target:?}: {e}")))?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = src
                .read(&mut buf)
                .map_err(|e| InstallError::BadPackage(format!("解压 {raw}: {e}")))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| InstallError::Io(format!("写 {target:?}: {e}")))?;
        }
    }
    Ok(())
}
