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

/// 包内 manifest 的文件名。三处判据（安装 / 加载 / 列表）都用它，
/// 别各写一份字面量 —— 改一处漏一处是这类代码最常见的事故。
pub const MANIFEST_NAME: &str = "manifest.json";

/// 插件**数据**目录名（在 `plugins_root` 下，与安装目录并列）。
///
/// 为什么不放在安装目录里：`install_zip` 换版本是**整目录替换**
///（旧目录挪到 `.trash-*` 再删），数据放在里面就会随升级一起消失。
/// 那种丢失是静默的 —— 插件只是「失忆」了，宿主这边一行报错都没有。
/// 桌面宿主早就把数据放 `<app_data>/plugin-data/<id>`，移动端原来直接把
/// 安装目录当数据目录传进去（两件事两种实现，D074 那一族）。
///
/// 点开头是**必须的**：`list_installed` 遍历 `plugins_root` 时跳过点开头的
/// 目录（它已经跳过 `.tmp-*` / `.trash-*`），否则 `.data` 会以
/// 「没有可读的 manifest.json」的不健康插件出现在用户的插件列表里。
pub const DATA_DIR_NAME: &str = ".data";

/// `<plugins_root>/.data/<id>` —— 这个插件的用户数据。
///
/// 卸载**不删**它（与桌面一致）：重装同 id 时配置与数据还在。
/// 要清干净得显式做，这是产品决定，已记在决策里等拍板。
pub fn data_dir(plugins_root: &Path, id: &str) -> PathBuf {
    plugins_root.join(DATA_DIR_NAME).join(id)
}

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
    /// 原始文本（给需要原样转存的调用方，比如移动端 C ABI 要回传给 Dart）
    pub manifest_json: String,
    /// 校验过的结构体。带着它，调用方不必再解析一遍文本
    /// （解析两遍就是两处可能失败的地方）。
    pub manifest: PluginManifest,
    /// 用户数据目录（`<plugins_root>/.data/<id>`），与安装目录**分开**。
    /// 覆盖安装只换安装目录，这里一个字节都不动。
    pub data_dir: PathBuf,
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
    /// 还有别的插件依赖它 —— 删了会让依赖者打不开
    HasDependents(Vec<String>),
    /// 包里的版本**低于**已装的那份 —— 拒绝（D105）。
    /// 回滚的正确姿势是「先卸载（`.data/<id>` 保留）再装旧版」，不是覆盖安装。
    Downgrade { installed: String, incoming: String },
}

impl InstallError {
    /// 3xx：311 = manifest 被拒（与 `HostErrorCode::ManifestRejected` 同值），
    /// 312 = 安装失败。分开的理由：前者用户可以改 manifest 重试，
    /// 后者要重新打包。
    /// 314 单独给「还有插件依赖它」：这不是包装坏了（311/312），
    /// 是「你得先决定那些依赖者怎么办」。混成 312 会让用户去重新打包。
    pub fn code(&self) -> u32 {
        match self {
            InstallError::ManifestRejected(_) => 311,
            InstallError::HasDependents(_) => 314,
            // 315：与 312（包装坏了）分开。312 让用户去重新打包，
            // 而这里的动作是「要么升版本号，要么先卸载再装」。
            InstallError::Downgrade { .. } => 315,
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
            InstallError::HasDependents(ids) => {
                write!(f, "还有插件依赖它: {}", ids.join(", "))
            }
            InstallError::Downgrade { installed, incoming } => write!(
                f,
                "拒绝降级：已装 {installed}，包里是 {incoming}。\
                 想回滚请先卸载再装旧版（卸载不删 .data/<id>，数据还在）"
            ),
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
pub(crate) fn unique_suffix() -> String {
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
        .find(|(_, raw)| rel_of(raw) == MANIFEST_NAME)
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

    // 4b. 拒绝降级（D105）。放在**解压之前**：拒绝的前提是「一个字节都没动」，
    // 先解到 .tmp 再删也能做到「没动」，但会白拷一遍几十 MB 的二进制，
    // 而且中途失败留下的 .tmp 需要清理 —— 判据在便宜的时机判。
    //
    // 同版本允许：覆盖安装是幂等操作，用户「重装一次」不该被拦。
    let installed_manifest = plugins_root.join(&manifest.id).join(MANIFEST_NAME);
    if let Ok(text) = fs::read_to_string(&installed_manifest) {
        // 已装的那份读不懂就算了（不因为「旧包不健康」阻拦装新的）：
        // 列目录那条路会给它标 problem，修复动作正是「重装」。
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(installed) = v.get("version").and_then(|x| x.as_str()) {
                if !crate::manifest::semver_gte(&manifest.version, installed) {
                    return Err(InstallError::Downgrade {
                        installed: installed.to_string(),
                        incoming: manifest.version.clone(),
                    });
                }
            }
        }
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

    // 数据目录在这里建：目录不存在时插件 `plugin_init` 拿到的是一个
    // 「存在但打不开」的路径，各家插件的反应不一样（有的直接失败）。
    // 建在这里也顺手保证了 `.data` 的存在，不必等第一次加载。
    let data = data_dir(plugins_root, &manifest.id);
    if let Err(e) = fs::create_dir_all(&data) {
        return Err(InstallError::Io(format!("建数据目录 {data:?}: {e}")));
    }

    Ok(InstalledPlugin {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        dir: final_dir,
        binary: bin_abs,
        manifest_json,
        manifest,
        data_dir: data,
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

// ---------- 已装插件的查看与移除 ----------

/// 一个安装目录的快照。`problem` 非空表示这个目录**不健康**：
/// manifest 缺失/坏、或者声明了当前平台却没有那份二进制。
///
/// 为什么要能表示「坏」而不是直接跳过：管理界面如果只显示健康的条目，
/// 用户会看到一个装了一半的插件「消失」了，而磁盘上还占着地方。
#[derive(Debug, Clone)]
pub struct PluginSummary {
    pub id: String,
    pub version: String,
    pub dir: PathBuf,
    pub binary: Option<PathBuf>,
    pub problem: Option<String>,
}

/// 数一下装了什么。`plugins_root` 不存在时返回空表（不是错误 ——
/// 「还没装过东西」是正常状态）。
pub fn list_installed(plugins_root: &Path) -> Result<Vec<PluginSummary>, InstallError> {
    if !plugins_root.is_dir() {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(plugins_root)
        .map_err(|e| InstallError::Io(format!("读 {plugins_root:?}: {e}")))?;
    let mut out = Vec::new();
    for e in rd {
        let e = e.map_err(|e| InstallError::Io(format!("遍历条目: {e}")))?;
        let name = e.file_name().to_string_lossy().into_owned();
        // `.tmp-*` / `.trash-*` 是安装器自己的中间目录，不是插件
        if name.starts_with('.') || !e.path().is_dir() {
            continue;
        }
        let dir = e.path();
        let mpath = dir.join(MANIFEST_NAME);
        let trimmed = match fs::read_to_string(&mpath) {
            Ok(t) => t,
            Err(_) => {
                out.push(PluginSummary {
                    id: name.clone(),
                    version: String::new(),
                    dir,
                    binary: None,
                    problem: Some("没有可读的 manifest.json".into()),
                });
                continue;
            }
        };
        let m: PluginManifest = match serde_json::from_str(&trimmed) {
            Ok(m) => m,
            Err(e) => {
                out.push(PluginSummary {
                    id: name.clone(),
                    version: String::new(),
                    dir,
                    binary: None,
                    problem: Some(format!("manifest 不是合法 JSON: {e}")),
                });
                continue;
            }
        };
        // 目录名与 manifest.id 不一致时以 manifest 为准（它是身份），
        // 但必须标出来：`uninstall(id)` 是按目录名找的，这种目录删不掉。
        // 正常安装不会出现这种情况 —— 出现就是有人手工摊的，或是被改过。
        let mismatch = if m.id != name {
            Some(format!("目录名 {name} 与 manifest.id {} 不一致", m.id))
        } else {
            None
        };
        let bin_rel = m.binary.get(current_platform()).cloned();
        let (binary, bin_problem) = match &bin_rel {
            None => (None, Some(format!("manifest.binary 没有 {}", current_platform()))),
            Some(rel) => {
                let p = dir.join(rel);
                if p.is_file() {
                    (Some(p), None)
                } else {
                    (None, Some(format!("缺二进制 {rel}")))
                }
            }
        };
        out.push(PluginSummary {
            id: m.id,
            version: m.version,
            dir,
            binary,
            problem: mismatch.or(bin_problem),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// 卸载：删掉 `<plugins_root>/<id>` 整个目录。
///
/// **id 要当不可信输入处理。** 它最终会拼进路径，所以走一遍 `safe_rel`
/// 并额外要求「就是一个名字」—— 否则 `uninstall("..")` 能把父目录删掉。
/// 这不是假想的攻击面：id 来自界面输入、命令行参数、甚至另一个插件。
/// 从**已安装目录**里读回「怎么加载它」：manifest 原文 + 校验过的结构体 + 当前平台二进制。
///
/// 这是「重启之后重新打开一个装好的插件」的入口。没有它，宿主每次启动都只能
/// 让用户再挑一次 zip —— 移动端原来就是这样：装完能跑，关掉应用就再也打不开。
///
/// 校验用的是与 `xianhost_set_manifest` / 安装时**同一个** `validate_manifest`：
/// 三处判据必须一致，否则会出现「装得上、读不回来」或反过来。
pub fn resolve_installed(
    plugins_root: &Path,
    id: &str,
    host_version: &str,
) -> Result<InstalledPlugin, InstallError> {
    // id 是不可信输入（可能来自界面或另一个插件），三道校验与 uninstall 一致
    let rel = safe_rel(id)?;
    if rel.components().count() != 1 {
        return Err(InstallError::UnsafeEntry(format!("id 必须是单个名字: {id}")));
    }
    if id.starts_with('.') {
        return Err(InstallError::UnsafeEntry(format!("id 不能以 . 开头: {id}")));
    }
    let dir = plugins_root.join(&rel);
    if !dir.is_dir() {
        return Err(InstallError::BadPackage(format!("{id} 未安装")));
    }
    let manifest_path = dir.join(MANIFEST_NAME);
    let manifest_json = fs::read_to_string(&manifest_path)
        .map_err(|e| InstallError::BadPackage(format!("读 {manifest_path:?}: {e}")))?;
    let raw: serde_json::Value = serde_json::from_str(&manifest_json)
        .map_err(|e| InstallError::BadPackage(format!("manifest 不是合法 JSON: {e}")))?;
    let manifest = validate_manifest(&raw, host_version).map_err(|e| {
        InstallError::ManifestRejected(format!("{}（{}）", e.message, manifest_path.display()))
    })?;
    let platform = current_platform();
    let bin_rel = manifest
        .binary
        .get(platform)
        .ok_or_else(|| InstallError::MissingBinary(format!("binary 缺少平台 {platform}")))?;
    let binary = dir.join(bin_rel);
    if !binary.is_file() {
        return Err(InstallError::MissingBinary(format!(
            "manifest 指向的 {} 不在包里",
            binary.display()
        )));
    }
    let data = data_dir(plugins_root, &manifest.id);
    Ok(InstalledPlugin {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        dir,
        binary,
        manifest_json,
        manifest,
        data_dir: data,
    })
}

/// 查出「谁依赖 [id]」。
///
/// 只看**已安装目录里的 manifest**，不看加载状态：依赖者此刻没加载，
/// 不代表它下次打开时不缺东西。上一版桌面的检查只在「依赖者已加载」时
/// 才拦（`check_unload_safe`），而那个函数根本没人调 —— 等于没保护。
///
/// 解析刻意宽松：只取 `dependencies` 的键名，不走 `validate_manifest`。
/// 依赖者的 manifest 可能因为别的原因校验不过，但它声明的依赖关系仍然
/// 是真实存在的，不能因为「它自己不健康」就把它依赖的东西删掉。
pub fn dependents_of(plugins_root: &Path, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(plugins_root) else { return out };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == id {
            continue;
        }
        let Ok(text) = fs::read_to_string(p.join(MANIFEST_NAME)) else { continue };
        let Ok(raw) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let Some(deps) = raw.get("dependencies").and_then(|d| d.as_object()) else { continue };
        if deps.contains_key(id) {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// 卸载插件。**默认不允许删掉「还有插件依赖它」的那个** —— 删了之后依赖者
/// 下次打开会因为缺依赖而失败，而用户当时的动作看起来只是「卸载一个插件」。
///
/// 需要强行删时调 [uninstall_force]，把「我知道会连累谁」这个决定留在调用方
/// （覆盖安装、撤销授权这类场景）。
pub fn uninstall(plugins_root: &Path, id: &str) -> Result<(), InstallError> {
    // 先做 id 的三道校验，再扫目录：非法的 id 不该触发任何磁盘遍历。
    let rel = safe_rel(id)?;
    if rel.components().count() != 1 {
        return Err(InstallError::UnsafeEntry(format!("id 必须是单个名字: {id}")));
    }
    if id.starts_with('.') {
        return Err(InstallError::UnsafeEntry(format!("id 不能以 . 开头: {id}")));
    }
    let deps = dependents_of(plugins_root, id);
    if !deps.is_empty() {
        return Err(InstallError::HasDependents(deps));
    }
    remove_installed(plugins_root, id, &rel)
}

/// 不管依赖关系，直接删。[uninstall] 的强制版。
pub fn uninstall_force(plugins_root: &Path, id: &str) -> Result<(), InstallError> {
    let rel = safe_rel(id)?;
    if rel.components().count() != 1 {
        return Err(InstallError::UnsafeEntry(format!("id 必须是单个名字: {id}")));
    }
    if id.starts_with('.') {
        return Err(InstallError::UnsafeEntry(format!("id 不能以 . 开头: {id}")));
    }
    remove_installed(plugins_root, id, &rel)
}

fn remove_installed(plugins_root: &Path, id: &str, rel: &Path) -> Result<(), InstallError> {
    let dir = plugins_root.join(rel);
    if !dir.is_dir() {
        return Err(InstallError::BadPackage(format!("{id} 未安装")));
    }
    fs::remove_dir_all(&dir).map_err(|e| InstallError::Io(format!("删 {dir:?}: {e}")))?;
    // 授权记录跟着插件走。不在这里做的话，每个宿主都得自己记得删 ——
    // 忘了删的后果不是「多一条垃圾」：下次装回同一个包，权限指纹一模一样，
    // 宿主会认定「用户已经同意过」而跳过询问。目录删成功之后才清记录，
    // 清失败也只影响那一条记录，不改变「已卸载」这个事实。
    let _ = crate::grant::forget_after_uninstall(plugins_root, id);
    Ok(())
}

/// 清掉安装器留下的中间目录（`.tmp-*` / `.trash-*`）。返回删掉的名字。
///
/// 为什么需要它：安装失败时的清理只在「当次」执行；进程被杀、断电、
/// 文件被占用（Windows 上很常见）都会留下半截目录。它们不会被
/// `list_installed` 认成插件，但会一直占地方。
pub fn clean_residue(plugins_root: &Path) -> Result<Vec<String>, InstallError> {
    if !plugins_root.is_dir() {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(plugins_root)
        .map_err(|e| InstallError::Io(format!("读 {plugins_root:?}: {e}")))?;
    let mut removed = Vec::new();
    for e in rd {
        let e = e.map_err(|e| InstallError::Io(format!("遍历条目: {e}")))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with(".tmp-") || name.starts_with(".trash-")) {
            continue;
        }
        let p = e.path();
        let r = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
        // 删不掉不算失败：可能是另一个进程正在用。如实报告没删掉的更危险，
        // 所以这里只把真删掉的放进返回值。
        if r.is_ok() {
            removed.push(name);
        }
    }
    removed.sort();
    Ok(removed)
}

/// 只读 zip 里的 manifest，不落地任何文件。
///
/// 桌面宿主用它「先看看这个包要什么权限」再弹确认框 —— 那个顺序很重要：
/// 先解压再问，等于已经在磁盘上摊开了一个用户还没同意的插件。
pub fn read_manifest_from_zip(zip_path: &Path) -> Result<PluginManifest, InstallError> {
    let file = fs::File::open(zip_path)
        .map_err(|e| InstallError::Io(format!("打开 {zip_path:?}: {e}")))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| InstallError::BadPackage(format!("不是合法 zip: {e}")))?;

    let mut names: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let f = archive
            .by_index(i)
            .map_err(|e| InstallError::BadPackage(format!("读第 {i} 个条目: {e}")))?;
        if f.is_dir() {
            continue;
        }
        let raw = f.name().to_string();
        safe_rel(&raw)?;
        names.push((i, raw));
    }
    let prefix = common_prefix(&names);
    let idx = names
        .iter()
        .find(|(_, raw)| raw.strip_prefix(prefix.as_str()).unwrap_or(raw) == MANIFEST_NAME)
        .map(|(i, _)| *i)
        .ok_or_else(|| InstallError::BadPackage("包里没有 manifest.json".into()))?;

    let mut text = String::new();
    archive
        .by_index(idx)
        .map_err(|e| InstallError::BadPackage(format!("读 manifest: {e}")))?
        .read_to_string(&mut text)
        .map_err(|e| InstallError::BadPackage(format!("manifest 不是 UTF-8: {e}")))?;

    let raw: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| InstallError::ManifestRejected(format!("不是合法 JSON: {e}")))?;
    validate_manifest(&raw, "0.1.0").map_err(|e| InstallError::ManifestRejected(e.message))
}
