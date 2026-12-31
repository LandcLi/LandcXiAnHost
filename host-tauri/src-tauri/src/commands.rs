// Tauri commands：宿主外壳 UI 与插件 init script 的所有请求入口
// 对应 Electron 版 ipc.ts 的 ipcMain.handle

use crate::loader::InvokeEnvelope;
use crate::manager::{PluginDetail, PluginManager, PluginSummary, SettingView, UiPrefs};
use host_runtime::cloud::{
    self, CloudConfigPatch, CloudConfigView, CloudRestoreReport, CloudSnapshot, CloudTestResult,
    CloudUploadReport,
};
use host_runtime::fetch;
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::{DialogExt, FilePath, MessageDialogButtons, MessageDialogKind};
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub version: String,
    pub platform: String,
    pub tauri: String,
    pub plugin_count: usize,
}

fn current_platform_str() -> &'static str {
    #[cfg(target_os = "windows")]
    { "win32" }
    #[cfg(target_os = "macos")]
    { "darwin" }
    #[cfg(target_os = "linux")]
    { "linux" }
    #[cfg(target_os = "android")]
    { "android" }
    #[cfg(target_os = "ios")]
    { "ios" }
}

// ---------- 宿主信息 ----------

#[tauri::command]
pub fn host_get_host_info(app: AppHandle, state: State<'_, Mutex<PluginManager>>) -> HostInfo {
    let mgr = state.lock().unwrap();
    HostInfo {
        version: app.package_info().version.to_string(),
        platform: current_platform_str().to_string(),
        tauri: "2".to_string(),
        plugin_count: mgr.list_installed().len(),
    }
}

// ---------- 宿主外壳 UI ----------

#[tauri::command]
pub fn host_shell_get_plugins(state: State<'_, Mutex<PluginManager>>) -> Vec<PluginSummary> {
    state.lock().unwrap().list_installed()
}

#[tauri::command]
pub fn host_shell_get_plugin_detail(
    id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<PluginDetail, String> {
    state.lock().unwrap().get_detail(&id).map_err(|e| e.message)
}

/// 详情页切换「启动时自动加载」开关：
///   auto_load: Option<bool>——true / false / null（回到 manifest 默认）
/// 立即生效（true → 加载；false → 卸载）+ 持久化到 plugin-prefs.json
/// 返回切换后该插件是否仍处于已加载状态
#[tauri::command]
pub fn host_shell_set_plugin_autoload(
    id: String,
    auto_load: Option<bool>,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<bool, String> {
    let mgr = state.lock().unwrap();
    mgr.apply_autoload_change(&id, auto_load)
        .map_err(|e| format!("切换 autoLoad 失败: {e}"))
}

// ---------- UI 扩展点 ----------

#[tauri::command]
pub fn host_shell_get_ui_state(state: State<'_, Mutex<PluginManager>>) -> crate::ui_extension::UiState {
    state.lock().unwrap().get_ui_state()
}

/// ② 形态：这个 exe 是不是「某个插件的应用」（D125）。
///
/// 返回主插件 id（`Some`）时前端要白标：隐藏插件管理、安装入口、宿主标识，
/// 并直接打开这个插件的界面。`None` = 普通宿主（① 形态）。
///
/// 判据在 manager 里（内嵌 + manifest 声明 app），前端不重复判断 ——
/// 「谁是主插件」这件事只有宿主知道。
#[tauri::command]
pub fn host_shell_get_shell_mode(state: State<'_, Mutex<PluginManager>>) -> Option<String> {
    state.lock().ok().and_then(|m| m.app_shell())
}

// ---------- 设置（D125：插件只声明，宿主渲染 + 存储） ----------

/// 设置页要的数据：声明（manifest）+ 当前生效值（config.json）。
#[tauri::command]
pub fn host_shell_get_plugin_settings(
    state: State<'_, Mutex<PluginManager>>,
    id: String,
) -> Result<Vec<SettingView>, String> {
    let mgr = state.lock().map_err(|_| "宿主状态已损坏".to_string())?;
    mgr.settings_of(&id)
}

/// 写一个设置项。值在这里按声明校验（类型 / 范围 / 选项），
/// 前端不重复判断 —— 一份契约只校一次。
#[tauri::command]
pub fn host_shell_set_plugin_setting(
    state: State<'_, Mutex<PluginManager>>,
    id: String,
    key: String,
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mgr = state.lock().map_err(|_| "宿主状态已损坏".to_string())?;
    mgr.set_setting(&id, &key, value)
}

// ---------- 宿主界面偏好（D128：面板高度 / 侧边栏宽度） ----------

/// 读界面偏好。没有就是默认（前端自己定默认值，宿主不替它决定"舒服"是多少）。
#[tauri::command]
pub fn host_shell_get_ui_prefs(state: State<'_, Mutex<PluginManager>>) -> UiPrefs {
    state
        .lock()
        .map(|m| m.ui_prefs())
        .unwrap_or_default()
}

/// 写界面偏好（合并式）。只在拖拽结束时调 —— 拖动过程中每帧写盘会让 SMB 上的
/// 界面卡顿，而且中途的高度本来也不值得存。
#[tauri::command]
pub fn host_shell_set_ui_prefs(
    state: State<'_, Mutex<PluginManager>>,
    patch: UiPrefs,
) -> Result<UiPrefs, String> {
    let mgr = state.lock().map_err(|_| "宿主状态已损坏".to_string())?;
    mgr.set_ui_prefs(patch)
}

/// 用户点击状态栏项：路由到 plugin_invoke(plugin_id, command, {})
/// command 字段是插件 create 时声明的 method 名
#[tauri::command]
pub fn host_shell_status_bar_click(
    plugin_id: String,
    item_id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> crate::loader::InvokeEnvelope {
    let mgr = state.lock().unwrap();
    // 先查该插件注册的状态栏项，拿到 command 方法名
    let registry = mgr.get_ui_state();
    let item = registry.status_bar.left.iter().chain(registry.status_bar.right.iter())
        .find(|i| i.plugin_id == plugin_id && i.item_id == item_id);
    let Some(item) = item else {
        return crate::loader::InvokeEnvelope {
            ok: false,
            data: None,
            error: Some(crate::loader::InvokeError {
                code: "ITEM_NOT_FOUND".into(),
                message: format!("状态栏项不存在: {plugin_id}/{item_id}"),
            }),
        };
    };
    let command = item.command.clone();
    if command.is_empty() {
        return crate::loader::InvokeEnvelope {
            ok: false, data: None,
            error: Some(crate::loader::InvokeError {
                code: "NO_COMMAND".into(),
                message: "状态栏项未声明 command".into(),
            }),
        };
    }
    // 在同一 manager 锁内调 invoke（invoke 内部的 loaders / host_api 锁互不冲突）
    mgr.invoke(&plugin_id, &command, serde_json::json!({ "source": "statusBar", "itemId": item_id }))
}

// ---------- 面板 dock ----------

/// 取面板 dock 的 srcdoc HTML（用户切 tab 时调用）
#[tauri::command]
pub fn host_shell_get_plugin_panel_html(
    plugin_id: String,
    panel_id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<String, String> {
    state.lock().unwrap().get_plugin_panel_html(&plugin_id, &panel_id)
}

/// 面板 dock 的 UI 操作：show / hide / minimize / activate
/// 由前端发起（用户点 tab、点关闭、点最小化），路由到 UiRegistry 操作
/// 不需要调插件方法（插件主动 show 已通过 host_call 完成）
#[tauri::command]
pub fn host_shell_panel_action(
    plugin_id: String,
    panel_id: String,
    action: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<bool, String> {
    let mgr = state.lock().unwrap();
    let registry_arc = mgr.host_api_ui_registry();
    let mut reg = registry_arc.lock().unwrap();
    let ok = match action.as_str() {
        "activate" => reg.panel_activate(&plugin_id, &panel_id),
        "hide" => reg.panel_hide(&plugin_id, &panel_id),
        "minimize" => reg.panel_minimize(&plugin_id, &panel_id),
        // show 已由 host_call 在插件侧触发，前端不需要直接调；保留兼容
        _ => false,
    };
    Ok(ok)
}

// ---------- 侧边栏视图 ----------

/// 取侧边栏视图的 srcdoc HTML（用户切视图时调用）
#[tauri::command]
pub fn host_shell_get_plugin_sidebar_view_html(
    plugin_id: String,
    view_id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<String, String> {
    state.lock().unwrap().get_plugin_sidebar_view_html(&plugin_id, &view_id)
}

/// 侧边栏视图的 UI 操作：activateView / deactivateView
/// 由前端发起（用户点活动栏图标），路由到 UiRegistry
#[tauri::command]
pub fn host_shell_sidebar_action(
    plugin_id: String,
    view_id: String,
    action: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<bool, String> {
    let mgr = state.lock().unwrap();
    let registry_arc = mgr.host_api_ui_registry();
    let mut reg = registry_arc.lock().unwrap();
    let ok = match action.as_str() {
        "activateView" => reg.sidebar_activate(&plugin_id, &view_id),
        "deactivateView" => reg.sidebar_deactivate(&plugin_id, &view_id),
        _ => false,
    };
    Ok(ok)
}

// ---------- 顶部工具栏 ----------

/// 用户点击工具栏按钮：路由到 plugin_invoke(plugin_id, command, {})
#[tauri::command]
pub fn host_shell_toolbar_click(
    plugin_id: String,
    button_id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> crate::loader::InvokeEnvelope {
    let mgr = state.lock().unwrap();
    // 先查该插件注册的工具栏按钮，拿到 command 方法名
    let registry = mgr.get_ui_state();
    let btn = registry.toolbar.left.iter().chain(registry.toolbar.right.iter())
        .find(|b| b.plugin_id == plugin_id && b.button_id == button_id);
    let Some(btn) = btn else {
        return crate::loader::InvokeEnvelope {
            ok: false,
            data: None,
            error: Some(crate::loader::InvokeError {
                code: "BUTTON_NOT_FOUND".into(),
                message: format!("工具栏按钮不存在: {plugin_id}/{button_id}"),
            }),
        };
    };
    let command = btn.command.clone();
    if command.is_empty() {
        return crate::loader::InvokeEnvelope {
            ok: false, data: None,
            error: Some(crate::loader::InvokeError {
                code: "NO_COMMAND".into(),
                message: "工具栏按钮未声明 command".into(),
            }),
        };
    }
    mgr.invoke(&plugin_id, &command, serde_json::json!({ "source": "toolbar", "buttonId": button_id }))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub installed: bool,
    pub id: Option<String>,
    pub message: Option<String>,
}

/// 待确认安装的插件包（D176/D177）：值里带 `owned` —— 下载到临时目录的副本
/// 在安装/放弃时删掉；用户选中的本地文件只读，不能删。
pub struct PendingPackage {
    pub path: PathBuf,
    pub owned: bool,
}

#[derive(Default)]
pub struct PendingDownloads(pub Mutex<HashMap<String, PendingPackage>>);

/// 已装同 id 的旧版本信息（D178）：更新确认框拿它显示 `v旧 → v新` 与权限增删。
///
/// **不参与**安装决策（降级拒绝在 `host-core::install` 里判）；这里只负责
/// 把「用户即将改掉的旧东西」摆到确认框里 —— 没有它，权限变宽的升级看起来
/// 和第一次安装一样。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousVersion {
    pub version: String,
    pub added_permissions: Vec<String>,
    pub removed_permissions: Vec<String>,
}

/// 读清单后的返回值：界面拿它显示确认信息，再决定是否安装。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedPlugin {
    pub token: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub permissions: String,
    pub bytes: u64,
    pub source: String,
    /// 已装过同 id 时带旧版本与权限差异；首次安装为 None
    pub previous: Option<PreviousVersion>,
}

/// 「检查更新」的结果（D178）。`hasUpdate=true` 时 `package` 里带着待确认的
/// 新包 token（一次性，取消即删临时副本）；否则 `reason` 说明为什么没更新。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub has_update: bool,
    pub id: String,
    pub name: String,
    pub installed_version: String,
    pub latest_version: String,
    pub package: Option<FetchedPlugin>,
    pub reason: Option<String>,
}

fn file_path_to_string(fp: &FilePath) -> String {
    fp.as_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{fp}"))
}

/// 选一个本地插件包，只返回路径（回填到安装输入框），不安装。
#[tauri::command]
pub fn host_shell_pick_plugin_file(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .add_filter("插件包", &["zip"])
        .blocking_pick_file()
        .map(|fp| file_path_to_string(&fp))
}

fn make_token() -> String {
    format!(
        "{:x}-{:x}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

// ---------- 统一安装 / 更新入口（D176 下载安装 + D177 合并为单弹窗 + D178 检查更新） ----------

/// 把待确认的包放进 pending（返回一次性 token）。同一时间只留最近一个：
/// 旧的临时副本删掉；本地文件只读，不动。
fn hold_pending(pending: &PendingDownloads, path: PathBuf, owned: bool) -> String {
    let token = make_token();
    let mut map = pending.0.lock().unwrap();
    for old in map.values() {
        if old.owned {
            let _ = fs::remove_file(&old.path);
        }
    }
    map.clear();
    map.insert(token.clone(), PendingPackage { path, owned });
    token
}

/// 权限摘要（确认框用）：旧数组格式原样列出，结构化权限走 core 的分组摘要。
fn permissions_summary(m: &host_core::manifest::PluginManifest) -> String {
    if !m.legacy_permissions.is_empty() {
        m.legacy_permissions.join("、")
    } else {
        m.permissions.summary()
    }
}

/// 已装同 id 的旧版本 + 权限差异（没有已装过则 None）。
fn previous_of(mgr: &PluginManager, incoming: &host_core::manifest::PluginManifest) -> Option<PreviousVersion> {
    let old = mgr.get_manifest(&incoming.id).ok()?;
    let (added, removed) = host_core::grant::permission_diff(&old.permissions, &incoming.permissions);
    Some(PreviousVersion {
        version: old.version,
        added_permissions: added,
        removed_permissions: removed,
    })
}

/// 「候选版本比已装更新」= 候选 >= 已装 且 已装不 >= 候选。
/// `semver_gte` 是偏序（预发布后缀不参与），与 `host-core::install` 拒绝降级
/// 用的是同一套比较 —— 不能一边说「更新」、另一边说「降级拒绝」。
pub(crate) fn is_newer(candidate: &str, installed: &str) -> bool {
    host_core::manifest::semver_gte(candidate, installed)
        && !host_core::manifest::semver_gte(installed, candidate)
}

/// 第一步：source 是本地 zip 路径或 http(s) 下载地址。
/// URL → 下到临时目录（owned=true）；本地路径 → 直接读。只解析清单，不安装。
#[tauri::command]
pub async fn host_shell_prepare_plugin_install(
    source: String,
    state: State<'_, Mutex<PluginManager>>,
    pending: State<'_, PendingDownloads>,
) -> Result<FetchedPlugin, String> {
    let raw = source.trim().trim_matches('"').trim().to_string();
    if raw.is_empty() {
        return Err("请输入本地路径或下载地址".into());
    }
    let lower = raw.to_ascii_lowercase();
    let is_url = lower.starts_with("http://") || lower.starts_with("https://");
    if lower.contains("://") && !is_url {
        return Err("仅支持本地路径或 http/https 下载地址".into());
    }

    let (path, owned, bytes) = if is_url {
        let url = raw.clone();
        let dl = tauri::async_runtime::spawn_blocking(move || fetch::download_plugin_zip(&url))
            .await
            .map_err(|e| format!("下载任务失败：{e}"))??;
        (dl.path, true, dl.bytes)
    } else {
        let p = PathBuf::from(&raw);
        let meta = fs::metadata(&p).map_err(|_| format!("找不到文件：{raw}"))?;
        if !meta.is_file() {
            return Err(format!("不是文件：{raw}"));
        }
        (p, false, meta.len())
    };
    let zip_path = path.to_string_lossy().into_owned();

    let (manifest, previous) = {
        let mgr = state.lock().unwrap();
        match mgr.peek_manifest_from_zip(&zip_path) {
            Ok(m) => {
                let prev = previous_of(&mgr, &m);
                (m, prev)
            }
            Err(e) => {
                if owned {
                    let _ = fs::remove_file(&path);
                }
                return Err(format!("插件包无效：{}", e.message));
            }
        }
    };
    let permissions = permissions_summary(&manifest);
    let token = hold_pending(&pending, path, owned);
    Ok(FetchedPlugin {
        token,
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        permissions,
        bytes,
        source: raw,
        previous,
    })
}

/// 第二步：安装待确认的插件包并落授权记录（界面已让用户确认过清单）。
#[tauri::command]
pub fn host_shell_install_fetched_plugin(
    token: String,
    state: State<'_, Mutex<PluginManager>>,
    pending: State<'_, PendingDownloads>,
) -> InstallResult {
    let Some(pkg) = ({ pending.0.lock().unwrap().remove(&token) }) else {
        return InstallResult {
            installed: false,
            id: None,
            message: Some("待安装的插件包已失效，请重新选择".into()),
        };
    };
    let zip_path = pkg.path.to_string_lossy().into_owned();
    let result = {
        let mgr = state.lock().unwrap();
        match mgr.install_from_zip(&zip_path) {
            Ok(m) => {
                let mut warn = None;
                if let Err(e) = mgr.decide_consent(&m.id, true) {
                    warn = Some(format!("安装完成，但授权记录写入失败：{}", e.message));
                }
                InstallResult { installed: true, id: Some(m.id), message: warn }
            }
            Err(e) => InstallResult { installed: false, id: None, message: Some(e.message) },
        }
    };
    if pkg.owned {
        let _ = fs::remove_file(&pkg.path);
    }
    result
}

/// 放弃待确认安装的包（取消/关闭弹窗时调用）：只删下载的临时副本。
#[tauri::command]
pub fn host_shell_discard_fetched_plugin(
    token: String,
    pending: State<'_, PendingDownloads>,
) -> bool {
    match pending.0.lock().unwrap().remove(&token) {
        Some(pkg) => {
            if pkg.owned {
                let _ = fs::remove_file(&pkg.path);
            }
            true
        }
        None => false,
    }
}

/// 检查已装插件有没有新版（D178）。更新源 = manifest 的 `updateUrl`（http/https，指向最新 zip）。
///
/// 判定顺序：已装 → 非内嵌 → 有 updateUrl → 下载 → 读包内 manifest → id 必须一致 →
/// 版本更高才算更新。**只有确实有更新才占 pending 槽位**（token 交给确认框，
/// 取消即删临时副本）；没更新 / 出错当场删掉刚下的包。
#[tauri::command]
pub async fn host_shell_check_plugin_update(
    id: String,
    state: State<'_, Mutex<PluginManager>>,
    pending: State<'_, PendingDownloads>,
) -> Result<UpdateCheck, String> {
    let (installed_version, name, update_url) = {
        let mgr = state.lock().unwrap();
        let m = mgr.get_manifest(&id).map_err(|e| e.message)?;
        if mgr.is_embedded(&id) {
            return Err("内嵌插件随宿主构建更新，不能通过插件包更新".into());
        }
        let url = m
            .update_url
            .clone()
            .ok_or_else(|| "该插件未声明更新地址（updateUrl）".to_string())?;
        (m.version, m.name, url)
    };

    let download_url = update_url.clone();
    let dl = tauri::async_runtime::spawn_blocking(move || fetch::download_plugin_zip(&download_url))
        .await
        .map_err(|e| format!("下载任务失败：{e}"))??;
    let zip_path = dl.path.to_string_lossy().into_owned();

    let manifest = {
        let mgr = state.lock().unwrap();
        match mgr.peek_manifest_from_zip(&zip_path) {
            Ok(m) => m,
            Err(e) => {
                let _ = fs::remove_file(&dl.path);
                return Err(format!("更新包无效：{}", e.message));
            }
        }
    };
    if manifest.id != id {
        let _ = fs::remove_file(&dl.path);
        return Err(format!("更新地址返回的是另一个插件（{}），已放弃", manifest.id));
    }

    if !is_newer(&manifest.version, &installed_version) {
        let _ = fs::remove_file(&dl.path);
        let reason = if is_newer(&installed_version, &manifest.version) {
            format!("更新源版本 v{} 低于已装版本 v{}，不更新", manifest.version, installed_version)
        } else {
            "已是最新版本".to_string()
        };
        return Ok(UpdateCheck {
            has_update: false,
            id,
            name,
            installed_version,
            latest_version: manifest.version,
            package: None,
            reason: Some(reason),
        });
    }

    let previous = {
        let mgr = state.lock().unwrap();
        previous_of(&mgr, &manifest)
    };
    let permissions = permissions_summary(&manifest);
    let token = hold_pending(&pending, dl.path, true);
    Ok(UpdateCheck {
        has_update: true,
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        installed_version,
        latest_version: manifest.version.clone(),
        package: Some(FetchedPlugin {
            token,
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            permissions,
            bytes: dl.bytes,
            source: update_url,
            previous,
        }),
        reason: None,
    })
}

/// 授权状态。`state` 是字符串而不是枚举：前端只做分支渲染，
/// 多一层 serde 枚举反而在畸形数据上多一个 panic 点。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsentResult {
    /// "granted" | "denied" | "needed"
    pub state: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub decided_at_unix: u64,
    /// 给界面直接显示的一句话（不用前端再拼一遍权限措辞）
    pub message: String,
}

fn consent_to_result(id: &str, c: host_core::grant::Consent) -> ConsentResult {
    use host_core::grant::Consent;
    match c {
        Consent::Granted => ConsentResult {
            state: "granted".into(),
            added: Vec::new(),
            removed: Vec::new(),
            decided_at_unix: 0,
            message: format!("已授权：{id} 的当前权限你同意过"),
        },
        Consent::Denied { decided_at_unix } => ConsentResult {
            state: "denied".into(),
            added: Vec::new(),
            removed: Vec::new(),
            decided_at_unix,
            message: format!("已拒绝：{id} 在获得重新授权前不会加载"),
        },
        Consent::Needed { added, removed } => ConsentResult {
            state: "needed".into(),
            added,
            removed,
            decided_at_unix: 0,
            message: format!("{id} 的权限需要你确认"),
        },
    }
}

/// 查某插件的授权状态（详情页 / 启动自加载失败后的提示都读它）。
#[tauri::command]
pub fn host_shell_get_plugin_consent(
    id: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<ConsentResult, String> {
    let mgr = state.lock().unwrap();
    mgr.consent_of(&id)
        .map(|c| consent_to_result(&id, c))
        .map_err(|e| e.message)
}

/// 记录用户的决定。「同意」不放宽任何东西 —— 它只是把「这次同意的是哪组权限」
/// 写下来；真正的边界仍然由 `perm::check` 在每次 `host_call` 时判。
#[tauri::command]
pub fn host_shell_set_plugin_consent(
    id: String,
    allow: bool,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<ConsentResult, String> {
    let mgr = state.lock().unwrap();
    // 「拒绝就停实例」这条在 `decide_consent` 里面做 —— 这里只转交决定。
    // 放在命令里的话，第二个调用方（`--e2e`、以后的 CLI）就会漏掉它。
    mgr.decide_consent(&id, allow)
        .map(|c| consent_to_result(&id, c))
        .map_err(|e| e.message)
}

#[tauri::command]
pub fn host_shell_get_plugin_embed_html(id: String, state: State<'_, Mutex<PluginManager>>) -> Result<String, String> {
    state.lock().unwrap().get_plugin_embed_html(&id)
}

#[tauri::command]
pub async fn host_shell_open_plugin(id: String, state: State<'_, Mutex<PluginManager>>, app: AppHandle) -> Result<bool, String> {
    // 持锁阶段只读数据；创建窗口在锁释放后进行
    let prepared = {
        let mgr = state.lock().unwrap();
        mgr.prepare_open(&id)
    };

    match prepared {
        Ok(p) => match crate::manager::create_plugin_window(&app, &p).await {
            Ok(()) => Ok(true),
            Err(e) => {
                show_error(&app, "无法打开插件", &e);
                Ok(false)
            }
        },
        Err(e) => {
            show_error(&app, "无法打开插件", &e);
            Ok(false)
        }
    }
}

#[tauri::command]
///
/// `force`：强制卸载（无视依赖关系）。前端不传就是安全的那条 ——
/// 有依赖者时返回 `false` 并弹错误，而不是「成功但没删掉」。
pub fn host_shell_uninstall_plugin(
    id: String,
    force: Option<bool>,
    app: AppHandle,
    state: State<'_, Mutex<PluginManager>>,
) -> bool {
    let mgr = state.lock().unwrap();
    let manifest = match mgr.get_manifest(&id) {
        Ok(m) => m,
        Err(e) => {
            drop(mgr);
            show_error(&app, "卸载失败", &e.message);
            return false;
        }
    };
    // 先看依赖者，再决定问什么 —— 原来这里是「先按安全那条卸，失败了再弹一句
    // 错误」，于是用户看到「有依赖者」之后**无路可走**：界面没有强制卸载的入口，
    // 后端能力（`uninstall(.., force)`）就在那儿闲着。从报错文本里解析「是不是
    // 依赖者」太脆，干脆提前查一次。
    let dependents: Vec<String> = mgr
        .get_detail(&id)
        .map(|d| d.dependents.into_iter().map(|x| x.id).collect())
        .unwrap_or_default();
    drop(mgr);

    let force = force.unwrap_or(false);
    let (title, prompt, force) = uninstall_prompt(&manifest.name, &dependents, force);
    let confirmed = app
        .dialog().message(prompt)
        .title(title)
        .buttons(MessageDialogButtons::OkCancel)
        .kind(MessageDialogKind::Warning)
        .blocking_show();
    if !confirmed {
        return false;
    }

    let mgr = state.lock().unwrap();
    match mgr.uninstall(&id, false, force) {
        // MVP: 不 purge 数据
        Ok(()) => true,
        Err(e) => {
            drop(mgr);
            show_error(&app, "卸载失败", &e);
            false
        }
    }
}

// ---------- 插件 WebView（window.host → plugin_*） ----------

#[tauri::command]
pub fn plugin_invoke(
    plugin_id: String,
    method: String,
    params: serde_json::Value,
    state: State<'_, Mutex<PluginManager>>,
) -> InvokeEnvelope {
    state.lock().unwrap().invoke(&plugin_id, &method, params)
}

#[tauri::command]
pub fn plugin_config_get(plugin_id: String, state: State<'_, Mutex<PluginManager>>) -> serde_json::Value {
    state.lock().unwrap().config_get(&plugin_id)
}

#[tauri::command]
pub fn plugin_config_set(
    plugin_id: String,
    patch: serde_json::Value,
    state: State<'_, Mutex<PluginManager>>,
) -> serde_json::Value {
    state.lock().unwrap().config_set(&plugin_id, patch)
}

#[tauri::command]
pub fn plugin_config_get_data_path(plugin_id: String, state: State<'_, Mutex<PluginManager>>) -> String {
    state.lock().unwrap().get_data_path(&plugin_id)
}

#[tauri::command]
pub fn notification_show(app: AppHandle, title: String, body: String) -> bool {
    use tauri_plugin_notification::NotificationExt;
    let _ = app.notification().builder().title(&title).body(&body).show();
    true
}

// ---------- 工作空间（D175：目录型工作空间，宿主级概念） ----------
// 逻辑全在 host-runtime::workspace（可单测、CLI/桌面同一份）；这里只是取 data_dir + 原生选目录。

#[tauri::command]
pub fn host_workspace_get_state(state: State<'_, Mutex<PluginManager>>) -> host_runtime::workspace::WorkspaceState {
    let dir = state
        .lock()
        .map(|m| m.host_data_dir())
        .unwrap_or_default();
    host_runtime::workspace::state(&dir)
}

/// 弹原生文件夹选择框；取消返回 None（不开新的工作空间）。
#[tauri::command]
pub fn host_workspace_pick_folder(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .blocking_pick_folder()
        .map(|fp| file_path_to_string(&fp))
}

#[tauri::command]
pub fn host_workspace_open(
    root: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<host_runtime::workspace::WorkspaceState, String> {
    let dir = host_data_dir_of(&state)?;
    host_runtime::workspace::open(&dir, &root)
}

#[tauri::command]
pub fn host_workspace_set_trust(
    root: String,
    trusted: bool,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<host_runtime::workspace::WorkspaceState, String> {
    let dir = host_data_dir_of(&state)?;
    host_runtime::workspace::set_trust(&dir, &root, trusted)
}

#[tauri::command]
pub fn host_workspace_close(
    state: State<'_, Mutex<PluginManager>>,
) -> Result<host_runtime::workspace::WorkspaceState, String> {
    let dir = host_data_dir_of(&state)?;
    host_runtime::workspace::close(&dir)
}

#[tauri::command]
pub fn host_workspace_remove(
    root: String,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<host_runtime::workspace::WorkspaceState, String> {
    let dir = host_data_dir_of(&state)?;
    host_runtime::workspace::remove(&dir, &root)
}

// ---------- 上云（D158：插件数据快照上传到 S3 兼容对象存储） ----------

fn host_data_dir_of(state: &State<'_, Mutex<PluginManager>>) -> Result<PathBuf, String> {
    let mgr = state.lock().map_err(|_| "宿主状态已损坏".to_string())?;
    Ok(mgr.host_data_dir())
}

#[tauri::command]
pub fn host_cloud_get_config(
    state: State<'_, Mutex<PluginManager>>,
) -> Result<CloudConfigView, String> {
    let dir = host_data_dir_of(&state)?;
    Ok(cloud::view(&cloud::load_config(&dir)?))
}

#[tauri::command]
pub fn host_cloud_save_config(
    patch: CloudConfigPatch,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<CloudConfigView, String> {
    let dir = host_data_dir_of(&state)?;
    let current = cloud::load_config(&dir)?;
    let next = cloud::save_config(&dir, &cloud::apply_patch(current, patch))?;
    Ok(cloud::view(&next))
}

#[tauri::command]
pub fn host_cloud_get_state(
    state: State<'_, Mutex<PluginManager>>,
) -> Option<CloudUploadReport> {
    let dir = state.lock().ok()?.host_data_dir();
    cloud::load_state(&dir)
}

/// 探测连接：真往桶里 PUT 一个探测对象（只验上传用到的能力）。
#[tauri::command]
pub async fn host_cloud_test(
    state: State<'_, Mutex<PluginManager>>,
) -> Result<CloudTestResult, String> {
    let dir = host_data_dir_of(&state)?;
    let cfg = cloud::load_config(&dir)?;
    tauri::async_runtime::spawn_blocking(move || cloud::test_connection(&cfg))
        .await
        .map_err(|e| format!("测试任务异常：{e}"))
}

/// 上传当前插件数据快照；返回完整报告（失败也带明细），由界面原样展示。
#[tauri::command]
pub async fn host_cloud_upload(
    state: State<'_, Mutex<PluginManager>>,
) -> Result<CloudUploadReport, String> {
    let dir = host_data_dir_of(&state)?;
    let cfg = cloud::load_config(&dir)?;
    tauri::async_runtime::spawn_blocking(move || cloud::upload(&dir, &cfg))
        .await
        .map_err(|e| format!("上传任务异常：{e}"))
}

/// 上一次恢复结果（持久化在 cloud-restore-state.json）。
#[tauri::command]
pub fn host_cloud_get_restore_state(
    state: State<'_, Mutex<PluginManager>>,
) -> Option<CloudRestoreReport> {
    let dir = state.lock().ok()?.host_data_dir();
    cloud::load_restore_state(&dir)
}

/// 列出云端历史快照（`<prefix>/manifests/*.json`）。
#[tauri::command]
pub async fn host_cloud_list_snapshots(
    state: State<'_, Mutex<PluginManager>>,
) -> Result<Vec<CloudSnapshot>, String> {
    let dir = host_data_dir_of(&state)?;
    let cfg = cloud::load_config(&dir)?;
    tauri::async_runtime::spawn_blocking(move || cloud::list_snapshots(&cfg))
        .await
        .map_err(|e| format!("列举快照任务异常：{e}"))?
}

/// 从对象存储恢复：`manifest_key` 为空表示恢复最新清单。
/// 下载 → 全部校验 sha256 → 本机留底 → 原子写回，任何校验失败不改本机数据。
#[tauri::command]
pub async fn host_cloud_restore(
    manifest_key: Option<String>,
    state: State<'_, Mutex<PluginManager>>,
) -> Result<CloudRestoreReport, String> {
    let dir = host_data_dir_of(&state)?;
    let cfg = cloud::load_config(&dir)?;
    tauri::async_runtime::spawn_blocking(move || {
        cloud::restore(&dir, &cfg, manifest_key.as_deref())
    })
    .await
    .map_err(|e| format!("恢复任务异常：{e}"))
}

// ---------- 工具 ----------

fn show_error(app: &AppHandle, title: &str, body: &str) {
    app.dialog().message(body)
        .title(title)
        .kind(MessageDialogKind::Error)
        .blocking_show();
}

// ---------- 端到端自测（--e2e） ----------

/// 造一份夹具 zip：manifest + 仓库里编出来的 `minimal_plugin`。
///
/// **夹具必须由自测自己造。** 这一套断言原来依赖仓库里的 `plugins/`
/// （demo-echo / demo-deps / clipboard-history），而那个目录在 24e4928 里
/// 被整目录删掉了（「宿主仓库不承载插件源码」）—— 于是 `--e2e` 从那以后
/// 一条都跑不了，却仍然以「全链路验证」的名义留在入口里。
/// 一个跑不起来、也没人跑的自测，比没有自测更坏：它会让下一个人以为
/// 这条路径有覆盖。
///
/// zip 是手写的（stored，不压缩）：为「造两个条目的夹具」引入 flate2
/// 不值得 —— 安装器读 stored 与 deflate 是同一套代码。
fn e2e_fixture_zip() -> Result<(std::path::PathBuf, String), String> {
    e2e_fixture_zip_with("0.0.1", r#"{"fs":["write"],"kv":["own"]}"#)
}

/// 同 [`e2e_fixture_zip`]，但版本与权限可指定 —— 用来造「升级后权限变宽」的包。
/// 文件名带上版本：两次调用不能互相覆盖（同一个临时路径会让第二条断言
/// 装到的还是第一份包，而它看起来完全正常）。
fn e2e_fixture_zip_with(
    version: &str,
    perms_json: &str,
) -> Result<(std::path::PathBuf, String), String> {
    let dll = std::env::var("XIANHOST_FIXTURE_DLL")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from("../../rust/target/debug/minimal_plugin.dll")
        });
    let bytes = std::fs::read(&dll).map_err(|e| {
        format!(
            "读夹具二进制 {dll:?} 失败: {e}\n  先跑：cargo build -p minimal-plugin（在 rust/ 下）"
        )
    })?;

    let id = "landc.e2e-echo".to_string();
    let platform = host_core::manifest::current_platform();
    let bin = if platform.contains("windows") {
        "minimal_plugin.dll"
    } else {
        "libminimal_plugin.so"
    };
    // 默认只声明 fs.write：这样 `relay:fs.write` 该放行、`relay:fs.read`
    // 该被拒 —— 一条声明能同时验闸门的两个方向。
    let manifest = format!(
        // D147：`requires`（票的被调方要求）已随票删 —— 夹具不再写它。
        r#"{{"id":"{id}","name":"E2E Echo","version":"{version}","platforms":["{platform}"],"entry":"{bin}","binary":{{"{platform}":"{bin}"}},"permissions":{perms_json}}}"#
    );

    let zip = std::env::temp_dir().join(format!(
        "xianhost-e2e-{}-{version}.zip",
        std::process::id()
    ));
    write_stored_zip(
        &zip,
        &[("manifest.json", manifest.as_bytes()), (bin, &bytes)],
    )?;
    Ok((zip, id))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// 写一个 **stored（method=0）** 的 zip：本地头 + 数据 + 中央目录 + EOCD。
fn write_stored_zip(path: &std::path::Path, entries: &[(&str, &[u8])]) -> Result<(), String> {
    use std::io::Write;

    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut meta: Vec<(u32, u32, u32, u16)> = Vec::new(); // offset, crc, size, namelen

    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let n = name.as_bytes();

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method = stored
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(n);
        out.extend_from_slice(data);

        meta.push((offset, crc, data.len() as u32, n.len() as u16));
    }

    let cd_offset = out.len() as u32;
    for (i, (name, _)) in entries.iter().enumerate() {
        let (offset, crc, size, nlen) = meta[i];
        let n = name.as_bytes();
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method
        central.extend_from_slice(&0u16.to_le_bytes()); // time
        central.extend_from_slice(&0u16.to_le_bytes()); // date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&nlen.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(n);
    }
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    let mut f = std::fs::File::create(path).map_err(|e| format!("建 {path:?}: {e}"))?;
    f.write_all(&out).map_err(|e| format!("写 {path:?}: {e}"))
}

/// 无头入口：`--e2e` 用。数据目录用**临时目录**，不碰真实的插件数据 ——
/// 自测会安装、卸载、写授权记录，落在一个临时根里才不会污染用户那套。
pub fn run_e2e_headless() -> bool {
    let dir = std::env::temp_dir().join(format!("xianhost-e2e-data-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let mgr = PluginManager::headless(dir.clone());
    // 形态判据（D125）：`--e2e` 用的是同一份 manager，所以这里也能看出
    // 当前编的是 ① 还是 ② —— ② 形态下内嵌插件声明了 app，app_shell 有值。
    // 打出来给构建脚本与排障看；GUI 侧那行日志在 setup 里（两条入口各打一次）。
    match mgr.app_shell() {
        Some(id) => eprintln!("[e2e] ② 形态：白标，主插件 = {id}"),
        None => eprintln!("[e2e] ① 形态：完整宿主"),
    }
    let ok = run_e2e(&mgr);
    let _ = std::fs::remove_dir_all(&dir);
    ok
}

/// 跑一遍全链路。返回是否全绿。
pub fn run_e2e(mgr: &PluginManager) -> bool {
    let mut passed = 0;
    let mut failed = 0;

    macro_rules! check {
        ($name:expr, $cond:expr) => {{
            if $cond {
                passed += 1;
                println!("[E2E PASS] {}", $name);
            } else {
                failed += 1;
                println!("[E2E FAIL] {}", $name);
            }
            // 每写一条就刷一次：e2e 的输出常被重定向到文件，
            // 而 stdout 在非终端下是块缓冲 —— 一旦中途卡住或被杀，
            // 日志会一条都不剩，只剩「卡住了」这个症状。
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }};
    }

    // ---- 0. 夹具 ----
    let fixture = match e2e_fixture_zip() {
        Ok(v) => {
            check!("夹具 zip 造得出（自造，不依赖仓库里的 plugins/）", true);
            v
        }
        Err(e) => {
            check!(format!("夹具 zip 造不出: {e}"), false);
            println!("[E2E] 中止：没有夹具，后面的断言只会连锁失败");
            println!("[E2E] {}/{} 通过", passed, passed + failed);
            return false;
        }
    };
    let (zip_path, plugin_id) = fixture;
    let zip_s = zip_path.to_string_lossy().into_owned();

    // ---- 1. 安装（与界面同一条路） ----
    let installed = mgr.install_from_zip(&zip_s);
    check!("install_from_zip 成功", installed.is_ok());
    match &installed {
        Ok(m) => {
            check!("安装返回的 manifest.id 与包内一致", m.id == plugin_id);
            check!("安装返回的 manifest.version = 0.0.1", m.version == "0.0.1");
        }
        Err(e) => check!(format!("安装失败: {}", e.message), false),
    }
    check!("is_installed 认得出它", mgr.is_installed(&plugin_id));

    // ---- 2. 授权闸门：装完不许直接跑 ----
    // 这一条是本轮（D079）的核心：装上 ≠ 可以加载，得有人说过同意。
    let consent0 = mgr.consent_of(&plugin_id);
    check!(
        "首次授权状态是 needed",
        matches!(consent0, Ok(host_core::grant::Consent::Needed { .. }))
    );
    let added0 = match &consent0 {
        Ok(host_core::grant::Consent::Needed { added, .. }) => added.clone(),
        _ => Vec::new(),
    };
    check!(
        "needed 时列出全量声明（含 fs:write）",
        added0.iter().any(|a| a == "fs:write")
    );

    let blocked = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "x" }));
    check!("未授权时 invoke 被拒（不是静默放行）", !blocked.ok);
    check!(
        "拒绝理由说的是「尚未授权」",
        blocked
            .error
            .as_ref()
            .map(|e| e.message.contains("尚未授权"))
            .unwrap_or(false)
    );

    // ---- 3. 记下同意，才能加载 ----
    match mgr.decide_consent(&plugin_id, true) {
        Ok(c) => check!(
            "同意后状态变 granted",
            matches!(c, host_core::grant::Consent::Granted)
        ),
        Err(e) => check!(format!("写授权失败: {}", e.message), false),
    }

    // ---- 4. 加载 + invoke ----
    let r = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "tauri-e2e" }));
    check!("echo ok=true", r.ok);
    check!(
        "echo 回显正确",
        r.data
            .as_ref()
            .and_then(|d| d.get("echo"))
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            == Some("tauri-e2e")
    );
    let r = mgr.invoke(&plugin_id, "ping", serde_json::json!({}));
    check!("ping ok=true（core.ping 无需声明）", r.ok);

    // ---- 4b. 撤销授权：记录要写，**实例也要停** ----
    // 这几条钉的是「拒绝 = 不许跑」落在哪一层。只落盘不停实例的话，
    // 界面显示「已撤销」而插件还在内存里响应 invoke —— 状态与事实相反，
    // 而且从外面看不出来（`ensure_loaded` 见已加载就直接 Ok）。
    match mgr.decide_consent(&plugin_id, false) {
        Ok(c) => check!(
            "撤销后状态变 denied",
            matches!(c, host_core::grant::Consent::Denied { .. })
        ),
        Err(e) => check!(format!("撤销授权失败: {}", e.message), false),
    }
    check!(
        "撤销后实例真的被放掉了（不是只写了记录）",
        !mgr.is_loaded(&plugin_id)
    );
    let after_revoke = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "x" }));
    check!("撤销后 invoke 被拒", !after_revoke.ok);
    check!(
        "撤销后的拒绝理由是「曾被拒绝」",
        after_revoke
            .error
            .as_ref()
            .map(|e| e.message.contains("曾被拒绝"))
            .unwrap_or(false)
    );

    // 正对照：再同意一次必须能恢复。没有这一条，上面「被拒」也可能是
    // 插件在这之前就已经坏了（比如卸载残留），而断言照样绿。
    match mgr.decide_consent(&plugin_id, true) {
        Ok(c) => check!(
            "重新同意后状态回到 granted",
            matches!(c, host_core::grant::Consent::Granted)
        ),
        Err(e) => check!(format!("重新同意失败: {}", e.message), false),
    }
    let resumed = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "again" }));
    check!("重新同意后 invoke 又能跑（正对照）", resumed.ok);

    // ---- 5. host_call 反向链路 + 闸门的两个方向 ----
    // 夹具的 `relay:` 把宿主信封**原样嵌进** `data.host`，外层恒 ok=true。
    // 断言必须看嵌套的那一层 —— 只看外层的话，「被拒」和「放行」都是 ok=true，
    // 这条检查就变成了在验「调用没崩」。
    let r = mgr.invoke(
        &plugin_id,
        "relay:fs.write",
        serde_json::json!({ "path": "e2e.txt", "text": "hello-e2e" }),
    );
    check!("relay:fs.write 外层 ok=true", r.ok);
    let host_ok = |env: &host_core::plugin::InvokeEnvelope| -> Option<bool> {
        env.data
            .as_ref()
            .and_then(|d| d.get("host"))
            .and_then(|h| h.get("ok"))
            .and_then(|v| v.as_bool())
    };
    check!(
        "relay:fs.write 内层 host.ok=true（声明过就放行）",
        host_ok(&r) == Some(true)
    );

    let r = mgr.invoke(
        &plugin_id,
        "relay:fs.read",
        serde_json::json!({ "path": "e2e.txt" }),
    );
    check!(
        "relay:fs.read 内层 host.ok=false（fs.read 没声明）",
        host_ok(&r) == Some(false)
    );
    let denied_code = r
        .data
        .as_ref()
        .and_then(|d| d.get("host"))
        .and_then(|h| h.get("error"))
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_str());
    check!(
        "内层拒绝码是 PERMISSION_DENIED",
        denied_code == Some("PERMISSION_DENIED")
    );

    // ---- 5b. kv 也在核心里（D090）----
    // 这一段之前**没有任何**断言：kv 的实现搬进 core 时，桌面这条路是靠
    // 「编译过了 + 别的测试没红」撑着的。两个宿主共用一份实现，就该两边都有断言。
    let r = mgr.invoke(
        &plugin_id,
        "relay:kv.set",
        serde_json::json!({ "key": "theme", "value": "dark" }),
    );
    check!("relay:kv.set 内层 host.ok=true", host_ok(&r) == Some(true));

    let r = mgr.invoke(&plugin_id, "relay:kv.get", serde_json::json!({ "key": "theme" }));
    let kv_value = r
        .data
        .as_ref()
        .and_then(|d| d.get("host"))
        .and_then(|h| h.get("data"))
        .and_then(|d| d.get("value"));
    check!(
        "relay:kv.get 读回 dark（不是 null）",
        kv_value == Some(&serde_json::json!("dark"))
    );

    // 落盘：桌面原来带进程内缓存，缓存能掩盖「写盘失败」。现在没有缓存了，
    // 所以直接看文件 —— 文件在，才是真的存住了。
    let kv_file = mgr.data_dir_of(&plugin_id).join("kv.json");
    check!("kv 落盘到插件数据目录", kv_file.is_file());
    check!(
        "kv.json 里有那个值",
        std::fs::read_to_string(&kv_file)
            .map(|t| t.contains("dark"))
            .unwrap_or(false)
    );

    let r = mgr.invoke(&plugin_id, "relay:kv.get", serde_json::json!({ "key": "nope" }));
    let missing = r
        .data
        .as_ref()
        .and_then(|d| d.get("host"))
        .and_then(|h| h.get("data"))
        .and_then(|d| d.get("value"));
    check!(
        "没存过的键给 null（不是报错）",
        missing == Some(&serde_json::Value::Null)
    );

    // ---- 5c. core.* 由核心回答（D091）----
    // 这三个方法不需要声明权限（ALWAYS_ALLOWED），于是**过得了闸门**，
    // 但「不需要权限」不等于「有人实现」：桌面壳的分派里原来没有 core 这一支，
    // `core.ping` 落到 `_ => UNKNOWN_NS`。而 e2e 只看了外层 ok（插件把宿主回复
    // 塞进 data.host，外层永远成功），所以这条一直是绿的。
    let r = mgr.invoke(&plugin_id, "relay:core.ping", serde_json::json!({}));
    check!(
        "relay:core.ping 内层 host.ok=true（不需要声明，但得有人实现）",
        host_ok(&r) == Some(true)
    );
    let nested = |env: &host_core::plugin::InvokeEnvelope, key: &str| -> Option<serde_json::Value> {
        env.data
            .as_ref()
            .and_then(|d| d.get("host"))
            .and_then(|h| h.get("data"))
            .and_then(|d| d.get(key))
            .cloned()
    };
    check!(
        "core.ping 回的是 pong=true",
        nested(&r, "pong") == Some(serde_json::json!(true))
    );

    let r = mgr.invoke(&plugin_id, "relay:core.version", serde_json::json!({}));
    check!(
        "core.version 带 core 版本号（不是空串）",
        nested(&r, "core")
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false)
    );
    check!(
        "core.version 带宿主标识 tauri",
        nested(&r, "host") == Some(serde_json::json!("tauri"))
    );

    // ---- 6. 错误信封 ----
    let r = mgr.invoke(&plugin_id, "nonexistent_method", serde_json::json!({}));
    check!("未知方法 ok=false", !r.ok);
    // 码由夹具自己给（NO_METHOD），宿主只负责原样带出来。
    // 断言写死宿主的常量会验错对象 —— 这里要证明的是「插件给的错误没被吞掉」。
    check!(
        "插件自报的错误码被原样带出（NO_METHOD）",
        r.error.as_ref().map(|e| e.code.as_str()) == Some("NO_METHOD")
    );

    // ---- 6b. 升级把权限变宽：旧授权不顶用 ----
    // 这是「绑指纹而不是绑版本」这条设计的兑现处（D079）。按版本记的话，
    // 0.0.1 → 0.0.2 是一次「正常升级」，用户不会被告知多了 fs:read。
    let widened = match e2e_fixture_zip_with("0.0.2", r#"{"fs":["write","read"],"kv":["own"]}"#) {
        Ok((z, _)) => Some(z.to_string_lossy().into_owned()),
        Err(e) => {
            check!(format!("造不出「权限变宽」的包: {e}"), false);
            None
        }
    };
    if let Some(z) = widened {
        let up = mgr.install_from_zip(&z);
        check!("同 id 覆盖安装（0.0.1 → 0.0.2）成功", up.is_ok());
        match up {
            Ok(m) => check!("覆盖安装后的版本是 0.0.2", m.version == "0.0.2"),
            Err(e) => check!(format!("覆盖安装失败: {}", e.message), false),
        }

        let after_up = mgr.consent_of(&plugin_id);
        let added_up: Vec<String> = match &after_up {
            Ok(host_core::grant::Consent::Needed { added, .. }) => added.clone(),
            _ => Vec::new(),
        };
        check!(
            "权限变宽后状态回到 needed",
            matches!(after_up, Ok(host_core::grant::Consent::Needed { .. }))
        );
        check!(
            "needed 里指出新增的是 fs:read",
            added_up.iter().any(|a| a == "fs:read")
        );
        check!(
            "只加了权限不该被当成「移除」",
            matches!(&after_up, Ok(host_core::grant::Consent::Needed { removed, .. }) if removed.is_empty())
        );

        let blocked_up = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "x" }));
        check!("旧授权不顶用：变宽后 invoke 被拒", !blocked_up.ok);
        check!(
            "拒绝理由仍说「尚未授权」",
            blocked_up
                .error
                .as_ref()
                .map(|e| e.message.contains("尚未授权"))
                .unwrap_or(false)
        );

        // 同意之后要真的恢复（否则上面那条「被拒」可能只是因为升级把插件弄坏了）
        let _ = mgr.decide_consent(&plugin_id, true);
        let after_ok = mgr.invoke(&plugin_id, "echo", serde_json::json!({ "message": "v2" }));
        check!("重新确认变宽的权限后能跑（正对照）", after_ok.ok);
        check!(
            "跑的是新版本装的那份（fs.read 现在也放行）",
            {
                let r = mgr.invoke(&plugin_id, "relay:fs.read", serde_json::json!({ "path": "e2e.txt" }));
                r.data
                    .as_ref()
                    .and_then(|d| d.get("host"))
                    .and_then(|h| h.get("ok"))
                    .and_then(|v| v.as_bool())
                    == Some(true)
            }
        );
    }

    // ---- 7. 依赖保护（D080）----
    // 造一个依赖者目录：只写 manifest，声明 dependencies，就够拦住了。
    let plugins_root = mgr.plugin_dir(&plugin_id).parent().map(|p| p.to_path_buf());
    if let Some(root) = plugins_root {
        let consumer = root.join("landc.e2e-consumer");
        let _ = std::fs::create_dir_all(&consumer);
        let dep_manifest = format!(
            r#"{{"id":"landc.e2e-consumer","name":"Consumer","version":"0.0.1","dependencies":{{"{plugin_id}":">=0.0.1"}}}}"#
        );
        let _ = std::fs::write(consumer.join("manifest.json"), dep_manifest);

        let denied = mgr.uninstall(&plugin_id, false, false);
        check!("有依赖者时卸载被拒", denied.is_err());
        check!(
            "拒绝理由里带依赖者 id",
            denied.as_ref().err().map(|e| e.contains("landc.e2e-consumer")).unwrap_or(false)
        );
        check!(
            "被拒之后插件还在（不是先删后报）",
            mgr.plugin_dir(&plugin_id).is_dir()
        );

        // 收尾：先删依赖者，再强制卸载
        let _ = std::fs::remove_dir_all(&consumer);
        let forced = mgr.uninstall(&plugin_id, false, true);
        check!("强制卸载成功", forced.is_ok());
        check!("卸载后目录没了", !mgr.plugin_dir(&plugin_id).is_dir());
        check!(
            "授权记录随卸载清掉",
            mgr.grants().get(&plugin_id).is_none()
        );
    } else {
        check!("拿得到 plugins 根目录", false);
    }

    // ---- 8. 残留清理 ----
    if let Some(root) = mgr.plugin_dir("__none__").parent().map(|p| p.to_path_buf()) {
        let r = host_core::install::clean_residue(&root);
        check!("clean_residue 不报错", r.is_ok());
    }

    // 夹具 zip 留在临时目录没意义
    let _ = std::fs::remove_file(&zip_path);

    println!("[E2E] {}/{} 通过", passed, passed + failed);
    if failed > 0 {
        println!("[E2E] {failed} 项失败");
    }
    failed == 0
}


// ---------- 卸载确认框的「问什么」 ----------

/// 决定卸载确认框的标题、正文，以及要不要走强制那条。
///
/// 抽成纯函数是为了**能测**：这段逻辑原来散在命令里，而命令需要一个真的
/// `AppHandle` 才能弹框 —— 无头环境里一行都验不到，只能靠肉眼读代码。
/// 判据是三条：有依赖者时标题变「强制卸载？」、正文点名依赖者、
/// 且 `force` 必须为真（否则点了确定仍然删不掉，用户会以为按钮坏了）。
fn uninstall_prompt(name: &str, dependents: &[String], force: bool) -> (&'static str, String, bool) {
    if !dependents.is_empty() {
        return (
            "强制卸载？",
            format!(
                "「{name}」被这些插件依赖：{}\n\n卸载后它们会打不开。仍要强制卸载吗？",
                dependents.join("、")
            ),
            true,
        );
    }
    if force {
        return (
            "卸载插件",
            format!("强制卸载「{name}」？\n\n依赖它的插件会因此打不开。"),
            true,
        );
    }
    ("卸载插件", format!("卸载「{name}」？插件本体将被删除。"), false)
}

#[cfg(test)]
mod uninstall_prompt_tests {
    use super::uninstall_prompt;

    #[test]
    fn 有依赖者时标题变强制且正文点名依赖者() {
        let (title, body, force) =
            uninstall_prompt("Demo", &["landc.consumer".to_string()], false);
        assert_eq!(title, "强制卸载？");
        assert!(force, "点了确定就得真删掉，否则按钮是坏的");
        assert!(body.contains("landc.consumer"), "正文没点名是谁依赖: {body}");
        assert!(body.contains("打不开"), "得说清后果: {body}");
    }

    #[test]
    fn 没有依赖者时是普通卸载() {
        let (title, body, force) = uninstall_prompt("Demo", &[], false);
        assert_eq!(title, "卸载插件");
        assert!(!force);
        assert!(body.contains("卸载「Demo」"), "{body}");
        assert!(!body.contains("强制"), "没依赖者却问强制，会让用户以为有风险: {body}");
    }

    #[test]
    fn 调用方显式要求强制时保持强制() {
        let (_, body, force) = uninstall_prompt("Demo", &[], true);
        assert!(force);
        assert!(body.contains("强制卸载"), "{body}");
    }

    #[test]
    fn 多个依赖者全部点名() {
        let deps = vec!["a.one".to_string(), "b.two".to_string()];
        let (_, body, _) = uninstall_prompt("Demo", &deps, false);
        assert!(body.contains("a.one") && body.contains("b.two"), "{body}");
    }
}

#[cfg(test)]
mod update_version_tests {
    use super::is_newer;

    #[test]
    fn 更新的判据是严格更高而不是不低() {
        // 与 host-core 安装判据同口径：相等不算更新，否则「已是最新」会被说成有新版
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"), "同版本不能当更新");
        assert!(!is_newer("0.1.0", "0.2.0"), "更旧的包不能当更新");

        // 数字比较而不是字符串比较：0.10.0 > 0.9.0（字典序会反过来）
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(!is_newer("0.9.0", "0.10.0"));
        // 三段数字，缺位按 0
        assert!(is_newer("1.0.1", "1.0.0"));
    }
}
