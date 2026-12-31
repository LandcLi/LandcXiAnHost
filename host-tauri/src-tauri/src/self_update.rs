//! 宿主自更新（D179）：宿主自己向 GitHub Release 查询最新版本，确认后下载并替换自身。
//!
//! 为什么不是 Tauri updater 插件：本项目现在只有 portable exe（没有安装器 / 代码签名），
//! 官方插件下载的是 NSIS 安装包并要求 minisign 签名 —— 两样都还没有（D120 遗留）。
//! 这里做最小闭环：更新源写死为 GitHub Release（[`UPDATE_REPO`]），
//! 界面不提供地址输入；检查 → 比对版本（与插件同一套 [`crate::commands::is_newer`]）→
//! 下载 zip → 取出 `landc-xian-host.exe` → PowerShell 助手等本进程退出后覆盖并重启。
//!
//! 边界（写清楚，别当已经做了）：
//! - **不验签**：只保证检查结果来自 GitHub API 的 Release 响应，下载走 http(s)；
//! - 只替换 `landc-xian-host.exe`（同目录的 `WebView2Loader.dll` 等文件不动）；
//! - 仅 Windows 能自助替换；其它平台检查可以，安装直接报错；
//! - 没有下载进度、不能中途取消（与 D176 插件下载同一口径）。
//!
//! 两个环境变量（都不是给最终用户用的界面输入）：
//! - `LANDCXIAN_GITHUB_TOKEN`：仓库为私有仓时 GitHub API 匿名请求会 404 ——
//!   设了它就用 Bearer 认证查 release 并下载资产（走 API asset URL）；
//! - `LANDCXIAN_UPDATE_API`：仅测试 / 自建镜像用，替换 release.json 的地址
//!   （默认就是 GitHub API 的 `releases/latest`）。

use serde::Serialize;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, State};

/// 更新源仓库：发布地址 = GitHub Release。写死在宿主里，界面不提供输入。
pub const UPDATE_REPO: &str = "LandcLi/LandcXiAnHost";
const DEFAULT_RELEASE_API: &str =
    "https://api.github.com/repos/LandcLi/LandcXiAnHost/releases/latest";
/// 更新包上限：512 MB（release 约 6.5 MB，但 debug 构建可达 337 MB —— 开发机自测也要能走通）。
const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_JSON_BYTES: u64 = 2 * 1024 * 1024;
const EXE_NAME: &str = "landc-xian-host.exe";
/// 更新说明最多显示多少字符（release body 可以很长）
const NOTES_MAX_CHARS: usize = 1200;

fn release_api() -> String {
    env::var("LANDCXIAN_UPDATE_API")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_API.to_string())
}

fn github_token() -> Option<String> {
    env::var("LANDCXIAN_GITHUB_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub notes: String,
    pub release_url: String,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub can_install: bool,
    /// 有新版但不能装的原因（没有本平台更新包 / 非 Windows 等）
    pub reason: Option<String>,
}

/// 检查通过、等用户点「下载并更新」的待装更新。只由检查命令写入 ——
/// 安装命令不带 URL 参数，前端无法让它去下任意地址。
#[derive(Debug, Clone)]
pub struct PendingHostUpdate {
    browser_url: String,
    api_url: Option<String>,
    asset_size: Option<u64>,
}

#[derive(Default)]
pub struct HostUpdateState(pub Mutex<Option<PendingHostUpdate>>);

#[derive(Debug, Clone)]
struct ParsedRelease {
    version: String,
    notes: String,
    release_url: String,
    published_at: Option<String>,
    asset_name: Option<String>,
    browser_url: Option<String>,
    api_url: Option<String>,
    asset_size: Option<u64>,
}

struct CheckOutcome {
    info: HostUpdateInfo,
    pending: Option<PendingHostUpdate>,
}

fn current_platform_label() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows x64"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "当前平台"
    }
}

/// 版本号规范化：去掉前导 `v`，校验是 1～3 段纯数字（可带 `-pre` 后缀，比较时忽略）。
/// 不校验的话 `semver_gte` 会把乱码当成 0.0.0，界面就会一本正经地说「已是最新」。
fn normalize_version(tag: &str) -> Option<String> {
    let t = tag.trim();
    let t = t.strip_prefix('v').or_else(|| t.strip_prefix('V')).unwrap_or(t);
    let core = t.split('-').next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    if parts
        .iter()
        .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some(t.to_string())
}

/// 平台资产命名约定：`*.zip` 且带当前平台关键字。
/// 约定名 `landc-xian-host-windows-x64.zip`；也认 `win64` / `amd64` 这类写法。
fn asset_matches_platform(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if !n.ends_with(".zip") {
        return false;
    }
    if cfg!(target_os = "windows") {
        n.contains("win") && (n.contains("x64") || n.contains("amd64"))
    } else if cfg!(target_os = "macos") {
        n.contains("mac") || n.contains("darwin") || n.contains("osx")
    } else {
        n.contains("linux")
    }
}

fn parse_release(v: &serde_json::Value) -> Result<ParsedRelease, String> {
    let tag = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .ok_or_else(|| "更新源返回的数据缺少 tag_name".to_string())?;
    let version = normalize_version(tag)
        .ok_or_else(|| format!("更新源返回了无法识别的版本号：{tag}"))?;
    let notes_raw = v
        .get("body")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let notes: String = notes_raw.chars().take(NOTES_MAX_CHARS).collect();
    let release_url = v
        .get("html_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let published_at = v
        .get("published_at")
        .and_then(|x| x.as_str())
        .map(String::from);

    let assets = v
        .get("assets")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let chosen = assets.iter().find(|a| {
        a.get("name")
            .and_then(|x| x.as_str())
            .map(asset_matches_platform)
            .unwrap_or(false)
    });
    let asset_name = chosen
        .and_then(|a| a.get("name").and_then(|x| x.as_str()))
        .map(String::from);
    let browser_url = chosen
        .and_then(|a| a.get("browser_download_url").and_then(|x| x.as_str()))
        .map(String::from);
    // GitHub 资产还有个 API 地址（`url`）：私有仓要带 token + octet-stream 走它
    let api_url = chosen
        .and_then(|a| a.get("url").and_then(|x| x.as_str()))
        .map(String::from);
    let asset_size = chosen.and_then(|a| a.get("size").and_then(|x| x.as_u64()));

    Ok(ParsedRelease {
        version,
        notes,
        release_url,
        published_at,
        asset_name,
        browser_url,
        api_url,
        asset_size,
    })
}

/// 纯逻辑：由 release 信息 + 当前版本得出「有没有新版 / 能不能装 / 原因」。
/// `platform_supported` 由调用方注入（测试里可模拟非 Windows），避免把 cfg! 写死。
fn build_outcome(
    current_version: &str,
    rel: &ParsedRelease,
    platform_supported: bool,
) -> CheckOutcome {
    let has_update = crate::commands::is_newer(&rel.version, current_version);
    let mut reason: Option<String> = None;
    let mut can_install = false;
    if has_update {
        if rel.asset_name.is_none() || rel.browser_url.is_none() {
            reason = Some(format!(
                "该版本未提供 {} 的更新包（zip）",
                current_platform_label()
            ));
        } else if !platform_supported {
            reason = Some("当前平台暂不支持自助更新，请手动下载".to_string());
        } else {
            can_install = true;
        }
    }
    let pending = if can_install {
        Some(PendingHostUpdate {
            browser_url: rel.browser_url.clone().unwrap_or_default(),
            api_url: rel.api_url.clone(),
            asset_size: rel.asset_size,
        })
    } else {
        None
    };
    CheckOutcome {
        info: HostUpdateInfo {
            current_version: current_version.to_string(),
            latest_version: rel.version.clone(),
            has_update,
            notes: rel.notes.clone(),
            release_url: rel.release_url.clone(),
            published_at: rel.published_at.clone(),
            asset_name: rel.asset_name.clone(),
            asset_size: rel.asset_size,
            can_install,
            reason,
        },
        pending,
    }
}

fn fetch_release_json(url: &str) -> Result<serde_json::Value, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(&format!("LandcXiAnHost/{}", env!("CARGO_PKG_VERSION")))
        .build();
    let mut req = agent
        .get(url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tk) = github_token() {
        req = req.set("Authorization", &format!("Bearer {tk}"));
    }
    match req.call() {
        Ok(resp) => {
            let mut body = String::new();
            resp.into_reader()
                .take(MAX_JSON_BYTES)
                .read_to_string(&mut body)
                .map_err(|e| format!("读取更新源响应失败：{e}"))?;
            serde_json::from_str(&body).map_err(|e| format!("更新源返回的不是合法 JSON：{e}"))
        }
        Err(ureq::Error::Status(404, _)) => Err(format!(
            "更新源不可达（HTTP 404）：仓库 {UPDATE_REPO} 不可见（私有仓）或尚未发布 Release"
        )),
        Err(ureq::Error::Status(403, _)) => Err(
            "更新源拒绝访问（HTTP 403）：可能触发了 GitHub API 限流，稍后再试".to_string(),
        ),
        Err(ureq::Error::Status(code, _)) => Err(format!("检查更新失败：HTTP {code}")),
        Err(ureq::Error::Transport(t)) => Err(format!("无法连接更新源：{t}")),
    }
}

fn check_blocking(current_version: &str) -> Result<CheckOutcome, String> {
    let api = release_api();
    let v = fetch_release_json(&api)?;
    let rel = parse_release(&v)?;
    Ok(build_outcome(current_version, &rel, cfg!(target_os = "windows")))
}

/// 检查更新：向 GitHub Release 的 `releases/latest` 发请求（地址写死，不接收参数）。
/// 只有「有新版且能装」时才把待装更新放进状态槽位；每次检查都会覆盖上一次的槽位。
#[tauri::command]
pub async fn host_update_check(
    app: AppHandle,
    state: State<'_, HostUpdateState>,
) -> Result<HostUpdateInfo, String> {
    let current = app.package_info().version.to_string();
    let outcome = tauri::async_runtime::spawn_blocking(move || check_blocking(&current))
        .await
        .map_err(|e| format!("检查更新任务失败：{e}"))??;
    let CheckOutcome { info, pending } = outcome;
    *state.0.lock().unwrap() = pending;
    Ok(info)
}

struct PreparedInstall {
    new_exe: PathBuf,
    work_dir: PathBuf,
}

fn work_base_dir() -> PathBuf {
    env::temp_dir().join("landc-xian-host-update")
}

fn validate_update_url(raw: &str) -> Result<(), String> {
    let u = url::Url::parse(raw).map_err(|_| "更新包地址不合法".to_string())?;
    match u.scheme() {
        "http" | "https" => Ok(()),
        other => Err(format!("更新包地址只支持 http / https（当前 {other}）")),
    }
}

fn pick_download(p: &PendingHostUpdate) -> (String, bool) {
    if github_token().is_some() {
        if let Some(api) = &p.api_url {
            return (api.clone(), true);
        }
    }
    (p.browser_url.clone(), false)
}

fn download_to_file(
    raw_url: &str,
    dest: &Path,
    expected_size: Option<u64>,
    with_token: bool,
) -> Result<(), String> {
    validate_update_url(raw_url)?;
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .redirects(5)
        .user_agent(&format!("LandcXiAnHost/{}", env!("CARGO_PKG_VERSION")))
        .build();
    let mut req = agent.get(raw_url);
    if with_token {
        if let Some(tk) = github_token() {
            req = req
                .set("Authorization", &format!("Bearer {tk}"))
                .set("Accept", "application/octet-stream");
        }
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("下载更新包失败：HTTP {code}")),
        Err(ureq::Error::Transport(t)) => return Err(format!("下载更新包失败：网络错误（{t}）")),
    };
    if let Some(len) = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        if len > MAX_PACKAGE_BYTES {
            return Err(format!(
                "更新包过大（{len} 字节，上限 {MAX_PACKAGE_BYTES} 字节）"
            ));
        }
    }
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(dest).map_err(|e| format!("写入临时文件失败：{e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(dest);
                return Err(format!("下载中断：{e}"));
            }
        };
        total += n as u64;
        if total > MAX_PACKAGE_BYTES {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(format!("更新包过大（上限 {MAX_PACKAGE_BYTES} 字节）"));
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(format!("写入临时文件失败：{e}"));
        }
    }
    drop(file);
    if total == 0 {
        let _ = fs::remove_file(dest);
        return Err("更新包为空".into());
    }
    if let Some(exp) = expected_size {
        if exp != total {
            let _ = fs::remove_file(dest);
            return Err(format!(
                "更新包大小不符（期望 {exp} 字节，实际 {total} 字节）"
            ));
        }
    }
    Ok(())
}

/// 从更新 zip 里取出 `landc-xian-host.exe` 写到固定路径 `dest`。
/// 不按条目路径解压（zip-slip 无从谈起）：只认文件名，且落点是写死的。
fn extract_exe(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("打开更新包失败：{e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("更新包不是合法 zip：{e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取更新包失败：{e}"))?;
        let name = entry.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or("");
        if !base.eq_ignore_ascii_case(EXE_NAME) {
            continue;
        }
        if entry.size() > MAX_PACKAGE_BYTES {
            return Err("更新包内的程序过大".into());
        }
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("解压更新包失败：{e}"))?;
        if buf.len() < 2 || &buf[..2] != b"MZ" {
            return Err("更新包内的文件不是 Windows 可执行文件".into());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        fs::write(dest, &buf).map_err(|e| format!("写入新程序失败：{e}"))?;
        return Ok(());
    }
    Err(format!("更新包里找不到 {EXE_NAME}"))
}

fn prepare_install(pending: &PendingHostUpdate) -> Result<PreparedInstall, String> {
    let work = work_base_dir();
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let zip_path = work.join("update.zip");
    let (url, with_token) = pick_download(pending);
    if let Err(e) = download_to_file(&url, &zip_path, pending.asset_size, with_token) {
        let _ = fs::remove_dir_all(&work);
        return Err(e);
    }
    let new_exe = work.join(EXE_NAME);
    if let Err(e) = extract_exe(&zip_path, &new_exe) {
        let _ = fs::remove_dir_all(&work);
        return Err(e);
    }
    let _ = fs::remove_file(&zip_path);
    Ok(PreparedInstall {
        new_exe,
        work_dir: work,
    })
}

/// Windows：启动一个隐藏的 PowerShell 助手，等本进程退出后把新 exe 覆盖到当前路径，
/// 用原参数重新启动；成功后删掉临时目录。
/// 为什么用 `-Command` 而不是写 .cmd/.ps1 脚本：命令行参数在 Win32 是 UTF-16，
/// 中文用户名 / 空格路径不会遇到脚本文件的代码页问题。
#[cfg(target_os = "windows")]
fn launch_swap(_app: &AppHandle, prepared: &PreparedInstall) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let current_exe = env::current_exe().map_err(|e| format!("找不到当前程序路径：{e}"))?;
    let ps = |p: &Path| -> String { p.to_string_lossy().replace('\'', "''") };
    let cur = ps(&current_exe);
    let new = ps(&prepared.new_exe);
    let work = ps(&prepared.work_dir);
    let dir = current_exe.parent().map(ps).unwrap_or_default();

    // 重新启动要带上原参数（--data-dir 等）；含空格的参数自己补引号
    let args: Vec<String> = env::args().skip(1).collect();
    let arg_list = args
        .iter()
        .map(|a| {
            let s = a.replace('\'', "''");
            if s.contains(' ') || s.is_empty() {
                format!("'\"{}\"'", s)
            } else {
                format!("'{}'", s)
            }
        })
        .collect::<Vec<_>>()
        .join(",");

    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         for($i=0;$i -lt 60;$i++){{ Start-Sleep -Milliseconds 500; \
           try {{ Copy-Item -LiteralPath '{new}' -Destination '{cur}' -Force -ErrorAction Stop; break }} catch {{ }} }}; \
         Remove-Item -LiteralPath '{work}' -Recurse -Force -ErrorAction SilentlyContinue; \
         Start-Process -FilePath '{cur}' -WorkingDirectory '{dir}' -ArgumentList @({arg_list})"
    );

    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &script,
    ]);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("启动更新进程失败：{e}"))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch_swap(_app: &AppHandle, _prepared: &PreparedInstall) -> Result<(), String> {
    Err("当前平台暂不支持自助更新，请手动下载".into())
}

/// 下载并安装待装更新：不接受参数（URL 只来自上一次检查的结果）。
/// 成功后宿主在约 0.6 秒后退出，由 PowerShell 助手覆盖 exe 并重新启动。
#[tauri::command]
pub async fn host_update_install(
    app: AppHandle,
    state: State<'_, HostUpdateState>,
) -> Result<(), String> {
    let pending = { state.0.lock().unwrap().clone() }
        .ok_or_else(|| "没有待安装的更新，请先检查更新".to_string())?;
    if !cfg!(target_os = "windows") {
        return Err("当前平台暂不支持自助更新，请手动下载".into());
    }
    let prepared = tauri::async_runtime::spawn_blocking(move || prepare_install(&pending))
        .await
        .map_err(|e| format!("更新任务失败：{e}"))??;
    launch_swap(&app, &prepared)?;
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        handle.exit(0);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;
    use std::thread;

    fn release_json(tag: &str, assets: Vec<(&str, &str)>) -> serde_json::Value {
        let assets: Vec<serde_json::Value> = assets
            .into_iter()
            .map(|(name, url)| {
                json!({
                    "name": name,
                    "browser_download_url": url,
                    "url": format!("https://api.github.com/repos/LandcLi/LandcXiAnHost/releases/assets/1"),
                    "size": 12345
                })
            })
            .collect();
        json!({
            "tag_name": tag,
            "html_url": "https://github.com/LandcLi/LandcXiAnHost/releases/tag/".to_string() + tag,
            "body": "  ## 更新说明\n- 修复若干问题\n  ",
            "published_at": "2026-12-31T00:00:00Z",
            "assets": assets
        })
    }

    fn win_asset() -> Vec<(&'static str, &'static str)> {
        vec![
            ("landc-xian-host-linux-x64.tar.gz", "https://example.com/linux"),
            (
                "landc-xian-host-windows-x64.zip",
                "https://example.com/landc-xian-host-windows-x64.zip",
            ),
        ]
    }

    #[test]
    fn normalize_version_strips_v_and_rejects_garbage() {
        assert_eq!(normalize_version("v0.2.0").as_deref(), Some("0.2.0"));
        assert_eq!(normalize_version(" 0.2.1 ").as_deref(), Some("0.2.1"));
        assert_eq!(normalize_version("1.0").as_deref(), Some("1.0"));
        assert_eq!(normalize_version("V2.0.0-rc1").as_deref(), Some("2.0.0-rc1"));
        for bad in ["", "v", "latest", "0.x.0", "1.2.3.4", "1..2"] {
            assert!(normalize_version(bad).is_none(), "应当被拒: {bad:?}");
        }
    }

    #[test]
    fn parse_release_reads_tag_notes_and_platform_asset() {
        let v = release_json("v0.2.0", win_asset());
        let rel = parse_release(&v).expect("合法 release 应能解析");
        assert_eq!(rel.version, "0.2.0");
        assert_eq!(rel.notes, "## 更新说明\n- 修复若干问题");
        assert!(rel.release_url.contains("releases/tag/v0.2.0"));
        assert_eq!(rel.asset_name.as_deref(), Some("landc-xian-host-windows-x64.zip"));
        assert_eq!(
            rel.browser_url.as_deref(),
            Some("https://example.com/landc-xian-host-windows-x64.zip")
        );
        assert_eq!(rel.asset_size, Some(12345));
    }

    #[test]
    fn parse_release_rejects_missing_or_bad_tag() {
        let mut v = release_json("v0.2.0", win_asset());
        v.as_object_mut().unwrap().remove("tag_name");
        assert!(parse_release(&v).unwrap_err().contains("tag_name"));

        let v = release_json("nightly", win_asset());
        let err = parse_release(&v).unwrap_err();
        assert!(err.contains("nightly"), "{err}");
    }

    #[test]
    fn outcome_is_update_only_when_strictly_newer() {
        let rel = parse_release(&release_json("v0.2.0", win_asset())).unwrap();
        let o = build_outcome("0.1.0", &rel, true);
        assert!(o.info.has_update);
        assert!(o.info.can_install);
        assert!(o.info.reason.is_none());
        assert!(o.pending.is_some(), "可安装时必须把待装更新放进槽位");
        assert_eq!(
            o.pending.as_ref().unwrap().browser_url,
            "https://example.com/landc-xian-host-windows-x64.zip"
        );

        let o = build_outcome("0.2.0", &rel, true);
        assert!(!o.info.has_update, "同版本不算更新");
        assert!(!o.info.can_install);
        assert!(o.pending.is_none());

        let o = build_outcome("0.3.0", &rel, true);
        assert!(!o.info.has_update, "线上版本更旧不算更新");
        assert!(o.pending.is_none());
    }

    #[test]
    fn numeric_comparison_not_lexicographic() {
        let rel = parse_release(&release_json("v0.10.0", win_asset())).unwrap();
        assert!(build_outcome("0.9.0", &rel, true).info.has_update);
        let rel = parse_release(&release_json("v0.9.0", win_asset())).unwrap();
        assert!(!build_outcome("0.10.0", &rel, true).info.has_update);
    }

    #[test]
    fn missing_platform_asset_cannot_install_with_reason() {
        let assets = vec![
            ("landc-xian-host-linux-x64.tar.gz", "https://example.com/linux"),
            ("landc-xian-host-windows-x64.zip.sha256", "https://example.com/sha"),
        ];
        let rel = parse_release(&release_json("v0.2.0", assets)).unwrap();
        assert!(rel.asset_name.is_none(), "非 zip 的资产不能当更新包");
        let o = build_outcome("0.1.0", &rel, true);
        assert!(o.info.has_update, "有新版仍要说有新版");
        assert!(!o.info.can_install, "但没有更新包不能装");
        assert!(o.info.reason.unwrap().contains("更新包"));
        assert!(o.pending.is_none(), "不能装时不能占槽位");
    }

    #[test]
    fn unsupported_platform_cannot_install_but_still_reports_update() {
        let rel = parse_release(&release_json("v0.2.0", win_asset())).unwrap();
        let o = build_outcome("0.1.0", &rel, false);
        assert!(o.info.has_update);
        assert!(!o.info.can_install);
        assert!(o.info.reason.unwrap().contains("暂不支持"));
        assert!(o.pending.is_none());
    }

    #[test]
    fn http_404_is_readable_and_mentions_repo() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
            }
        });
        let url = format!("http://{addr}/releases/latest");
        let err = fetch_release_json(&url).unwrap_err();
        assert!(err.contains("404"), "{err}");
        assert!(err.contains(UPDATE_REPO), "404 要说明是哪个仓库不可见: {err}");
    }

    #[test]
    fn extract_exe_takes_only_the_named_binary_and_rejects_slip_paths() {
        let dir = env::temp_dir().join(format!("landc-self-update-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("update.zip");

        // 先造一个假的「新 exe」：MZ 开头即可
        let mut w = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        // 恶意路径：如果按条目路径解压会落到 dir 外面；必须被无视
        w.start_file("../evil.txt", opts).unwrap();
        w.write_all(b"evil").unwrap();
        w.start_file("not-the-exe.exe", opts).unwrap();
        w.write_all(b"MZ-not-this").unwrap();
        w.start_file("bundle/", opts).unwrap();
        w.start_file("bundle/landc-xian-host.exe", opts).unwrap();
        w.write_all(b"MZ-new-host-binary").unwrap();
        w.finish().unwrap();

        let dest = dir.join("out").join(EXE_NAME);
        extract_exe(&zip_path, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"MZ-new-host-binary");
        assert!(!dir.join("evil.txt").exists(), "不能按条目路径写文件");
        assert!(!dir.parent().unwrap().join("evil.txt").exists());

        // 没有目标 exe 的 zip 要报错
        let z2 = dir.join("noexe.zip");
        let mut w = zip::ZipWriter::new(fs::File::create(&z2).unwrap());
        w.start_file("readme.txt", opts).unwrap();
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
        let err = extract_exe(&z2, &dest).unwrap_err();
        assert!(err.contains(EXE_NAME), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
