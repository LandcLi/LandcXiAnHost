// Tauri commands：宿主外壳 UI 与插件 init script 的所有请求入口
// 对应 Electron 版 ipc.ts 的 ipcMain.handle

use crate::loader::InvokeEnvelope;
use crate::manager::{PluginDetail, PluginManager, PluginSummary};
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};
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

fn file_path_to_string(fp: &FilePath) -> String {
    fp.as_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{fp}"))
}

#[tauri::command]
pub fn host_shell_install_plugin_zip(
    app: AppHandle,
    state: State<'_, Mutex<PluginManager>>,
) -> InstallResult {
    // 选择 zip 文件
    let picked = app
        .dialog().file()
        .add_filter("插件包", &["zip"])
        .blocking_pick_file();
    let Some(path) = picked else {
        return InstallResult { installed: false, id: None, message: None };
    };
    let zip_path = file_path_to_string(&path);

    // 先 peek manifest
    let manifest = {
        let mgr = state.lock().unwrap();
        match mgr.peek_manifest_from_zip(&zip_path) {
            Ok(m) => m,
            Err(e) => {
                show_error(&app, "插件包无效", &e.message);
                return InstallResult { installed: false, id: None, message: Some(e.message) };
            }
        }
    };

    // 权限确认
    // 权限展示：优先旧格式（迁移前的原始数组），无则用新结构化权限拼字
    let perms = if !manifest.legacy_permissions.is_empty() {
        manifest.legacy_permissions.join("、")
    } else if manifest.permissions.is_empty() {
        "（无）".to_string()
    } else {
        format_perms_summary(&manifest.permissions)
    };
    let detail = format!(
        "插件 ID：{}\n版本：v{}\n所需权限：{}\n来源：{}",
        manifest.id, manifest.version, perms, zip_path
    );
    let confirmed = app
        .dialog().message(format!("安装「{}」？\n\n{}", manifest.name, detail))
        .title("安装插件")
        .buttons(MessageDialogButtons::OkCancel)
        .kind(MessageDialogKind::Info)
        .blocking_show();
    if !confirmed {
        return InstallResult { installed: false, id: None, message: None };
    }

    // 真正安装
    let mgr = state.lock().unwrap();
    match mgr.install_from_zip(&zip_path) {
        Ok(m) => {
            // 用户刚在上面点过「确定」—— 把这次同意落盘。
            // 不落盘的话，装完立刻打不开：`ensure_loaded` 会按「没记录」
            // 拒绝加载，用户看到的是「安装成功」紧接着「权限尚未授权」。
            let mut warn = None;
            if let Err(e) = mgr.decide_consent(&m.id, true) {
                show_error(&app, "已安装，但授权记录没写进去", &e.message);
                warn = Some(format!("安装完成，但授权记录写入失败：{}", e.message));
            }
            InstallResult { installed: true, id: Some(m.id), message: warn }
        }
        Err(e) => {
            show_error(&app, "安装失败", &e.message);
            InstallResult { installed: false, id: None, message: Some(e.message) }
        }
    }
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
    // 拒绝时要把已经加载的那份放掉：用户的意思是不许跑，不能留着一个
    // 之前加载好的实例继续在后台响应 invoke。
    if !allow {
        mgr.deactivate_force(&id);
    }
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
pub fn host_shell_uninstall_plugin(
    id: String,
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
    drop(mgr);

    let confirmed = app
        .dialog().message(format!("卸载「{}」？插件本体将被删除。", manifest.name))
        .title("卸载插件")
        .buttons(MessageDialogButtons::OkCancel)
        .kind(MessageDialogKind::Warning)
        .blocking_show();
    if !confirmed {
        return false;
    }

    let mgr = state.lock().unwrap();
    mgr.uninstall(&id, false); // MVP: 不 purge 数据
    true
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

// ---------- 工具 ----------

fn show_error(app: &AppHandle, title: &str, body: &str) {
    app.dialog().message(body)
        .title(title)
        .kind(MessageDialogKind::Error)
        .blocking_show();
}

/// 结构化权限拼成可读字符串（用于安装确认弹窗）
fn format_perms_summary(p: &host_core::manifest::Permissions) -> String {
    let mut parts = Vec::new();
    if !p.db.is_empty() { parts.push(format!("db:{{{}}}", p.db.join(","))); }
    if !p.fs.is_empty() { parts.push(format!("fs:{{{}}}", p.fs.join(","))); }
    if !p.http.is_empty() { parts.push(format!("http:{{{}}}", p.http.join(","))); }
    if !p.clipboard.is_empty() { parts.push(format!("clipboard:{{{}}}", p.clipboard.join(","))); }
    if !p.notify.is_empty() { parts.push(format!("notify:{{{}}}", p.notify.join(","))); }
    if !p.kv.is_empty() { parts.push(format!("kv:{{{}}}", p.kv.join(","))); }
    if parts.is_empty() { "（无）".to_string() } else { parts.join("、") }
}

// ---------- 端到端自测（--e2e） ----------

pub fn run_e2e(app: &AppHandle) {
    let manager = app.state::<Mutex<PluginManager>>();
    let mgr = manager.lock().unwrap();

    let mut passed = 0;
    let mut failed = 0;
    let plugin_id = "landc.demo-echo";

    macro_rules! check {
        ($name:expr, $cond:expr) => {{
            if $cond {
                passed += 1;
                println!("[E2E PASS] {}", $name);
            } else {
                failed += 1;
                println!("[E2E FAIL] {}", $name);
            }
        }};
    }

    // 1. 插件已安装
    check!("插件已安装", mgr.is_installed(plugin_id));

    // 1b. 授权：e2e 是测试夹具，直接以「用户已同意」为前提，不弹框。
    //     顺序必须在任何 invoke 之前 —— ensure_loaded 会查授权状态，
    //     没有记录就拒绝加载，后面每条都会连带失败。
    match mgr.decide_consent(plugin_id, true) {
        Ok(c) => {
            check!(
                "授权记录写入并可回读",
                matches!(c, host_core::grant::Consent::Granted)
            );
        }
        Err(e) => check!(format!("授权记录写入失败: {}", e.message), false),
    }

    // 2. manifest 校验
    let manifest = mgr.get_manifest(plugin_id);
    check!("manifest 校验通过", manifest.is_ok());

    // 3. invoke echo（返回 {"echo": params, "serverTimeMs": 0}）
    let r = mgr.invoke(plugin_id, "echo", serde_json::json!({ "message": "tauri-smoke" }));
    check!("echo ok=true", r.ok);
    check!("echo data.echo.message 回显正确", r.data.as_ref()
        .and_then(|d| d.get("echo"))
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str()) == Some("tauri-smoke"));

    // 4. invoke add（返回 {"sum": f64}）
    let r = mgr.invoke(plugin_id, "add", serde_json::json!({ "a": 17, "b": 25 }));
    check!("add ok=true", r.ok);
    check!("add 结果=42", r.data.as_ref()
        .and_then(|d| d.get("sum"))
        .and_then(|s| s.as_f64()) == Some(42.0));

    // 5. invoke hostInfo（data_dir/config 注入验证）
    let r = mgr.invoke(plugin_id, "hostInfo", serde_json::json!({}));
    check!("hostInfo ok=true", r.ok);
    let data_dir_ok = r.data.as_ref()
        .and_then(|d| d.get("dataDir"))
        .and_then(|s| s.as_str())
        .map(|s| s.contains("landc") || s.contains("Landc"))
        .unwrap_or(false);
    check!("hostInfo.dataDir 注入正确", data_dir_ok);

    // 6. 错误信封：未知方法
    let r = mgr.invoke(plugin_id, "nonexistent_method", serde_json::json!({}));
    check!("未知方法返回 ok=false", !r.ok);
    check!("错误信封有 error.code", r.error.is_some() && r.error.as_ref().unwrap().code == "METHOD_NOT_FOUND");

    // 7. 配置代管
    let _ = mgr.config_set(plugin_id, serde_json::json!({ "testKey": "testValue" }));
    let cfg = mgr.config_get(plugin_id);
    check!("config 代管 set/get 生效", cfg.get("testKey").and_then(|v| v.as_str()) == Some("testValue"));

    // 8. 数据目录
    let dp = mgr.get_data_path(plugin_id);
    check!("getDataPath 返回非空路径", !dp.is_empty());

    // 9. ABI v3 host_call 反向调用链路：kv.test（kv.set + kv.get 验证）
    // 用唯一 key 避免多次 E2E 干扰
    let unique_val = format!("e2e-{}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
    let r = mgr.invoke(plugin_id, "kv.test", serde_json::json!({
        "key": "e2e.kv.test",
        "value": unique_val
    }));
    check!("kv.test ok=true（host_call 反向链路通）", r.ok);
    let value_matches = r.data.as_ref()
        .and_then(|d| d.get("valueMatches"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    check!("kv.test valueMatches=true（kv.set+kv.get 数据一致）", value_matches);

    // 10. ABI v3 host_call：clipboard.ping（读系统剪贴板）
    let r = mgr.invoke(plugin_id, "clipboard.ping", serde_json::json!({}));
    check!("clipboard.ping ok=true（host_call 调宿主 clipboard.read 通）", r.ok);

    // ---------- clipboard-history 插件 E2E ----------
    let cb_id = "landc.clipboard-history";
    check!("clipboard-history 已安装", mgr.is_installed(cb_id));
    check!("clipboard-history manifest 校验通过", mgr.get_manifest(cb_id).is_ok());

    // ABI v3 加载 + host_call 链路验证
    let r = mgr.invoke(cb_id, "hostInfo", serde_json::json!({}));
    check!("cb hostInfo ok=true", r.ok);
    let cb_abi_v3 = r.data.as_ref()
        .and_then(|d| d.get("abi"))
        .and_then(|v| v.as_i64()) == Some(3);
    check!("cb hostInfo abi=3", cb_abi_v3);
    let cb_host_call_ready = r.data.as_ref()
        .and_then(|d| d.get("hostCallReady"))
        .and_then(|v| v.as_bool()) == Some(true);
    check!("cb hostCallReady=true（host_call 链路注入成功）", cb_host_call_ready);
    let monitor_running = r.data.as_ref()
        .and_then(|d| d.get("monitorRunning"))
        .and_then(|v| v.as_bool()) == Some(true);
    check!("cb monitorRunning=true（plugin_init_v3 自动启动后台监听）", monitor_running);

    // config.set/get（kv 链路）
    let _ = mgr.invoke(cb_id, "config.set", serde_json::json!({ "key": "maxKeep", "value": 1000 }));
    let r = mgr.invoke(cb_id, "config.get", serde_json::json!({ "key": "maxKeep" }));
    check!("cb config.get/set ok=true（kv 链路通）", r.ok);
    let max_keep_ok = r.data.as_ref()
        .and_then(|d| d.get("value"))
        .and_then(|v| v.as_i64()) == Some(1000);
    check!("cb config maxKeep=1000 回读一致", max_keep_ok);

    // history.count（db 链路）
    let r = mgr.invoke(cb_id, "history.count", serde_json::json!({}));
    check!("cb history.count ok=true（db 链路通）", r.ok);
    let count_field = r.data.as_ref()
        .and_then(|d| d.get("count"))
        .and_then(|v| v.as_i64())
        .map(|n| n >= 0)
        .unwrap_or(false);
    check!("cb history.count 返回 count 字段", count_field);

    // history.stop（停止后台监听，避免影响后续）
    let r = mgr.invoke(cb_id, "history.stop", serde_json::json!({}));
    check!("cb history.stop ok=true", r.ok);

    // ---------- demo-deps 插件 E2E：依赖 + 跨插件调用 ----------
    let deps_id = "landc.demo-deps";
    check!("demo-deps 已安装", mgr.is_installed(deps_id));
    {
        use host_core::manifest::validate_manifest;
        let manifest_path = mgr.plugin_dir(deps_id).join("manifest.json");
        let raw = std::fs::read_to_string(&manifest_path).unwrap_or_default();
        let raw_v: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        let m = validate_manifest(&raw_v, &mgr.host_version());
        check!("demo-deps manifest 校验通过", m.is_ok());
        let m = m.unwrap();
        let dep_count = m.dependencies.len();
        check!("demo-deps dependencies 声明 1 项", dep_count == 1);
        let has_demo_echo = m.dependencies.contains_key("landc.demo-echo");
        check!("demo-deps 依赖 landc.demo-echo", has_demo_echo);
        let has_plugin_perm = m.permissions.plugin.contains(&"landc.demo-echo".to_string());
        check!("demo-deps permissions.plugin 含 landc.demo-echo", has_plugin_perm);
    }

    // 拓扑排序：landc.demo-echo 应排在 landc.demo-deps 前
    {
        use host_core::deps::topological_sort;
        let manifests = mgr.collect_all_manifests();
        let order = topological_sort(&manifests);
        check!("topological_sort 成功", order.is_ok());
        if let Ok(order) = order {
            let pos_echo = order.iter().position(|x| x == "landc.demo-echo");
            let pos_deps = order.iter().position(|x| x == "landc.demo-deps");
            if let (Some(pe), Some(pd)) = (pos_echo, pos_deps) {
                check!("topo: demo-echo 排在 demo-deps 前面", pe < pd);
            } else {
                check!("topo: demo-echo 排在 demo-deps 前面", false);
            }
        }
    }

    // 递归加载：激活 demo-deps 应自动先加载 demo-echo
    let r = mgr.invoke(deps_id, "hostInfo", serde_json::json!({}));
    check!("deps hostInfo ok=true", r.ok);
    let deps_data_ok = r.data.as_ref()
        .and_then(|d| d.get("hostCallReady"))
        .and_then(|v| v.as_bool()) == Some(true);
    check!("deps hostCallReady=true", deps_data_ok);
    let deps_list = r.data.as_ref()
        .and_then(|d| d.get("dependsOn"))
        .and_then(|v| v.as_array())
        .map(|a| a.len() == 1)
        .unwrap_or(false);
    check!("deps hostInfo 返回 dependsOn=[demo-echo]", deps_list);

    // 验证 demo-echo 也已加载（递归 ensure_loaded 副作用）
    // 注：检查 loaders map 在外部无法直接访问，但下一步 callEcho 调用 demo-echo 会失败如果未加载

    // 跨插件调用：demo-deps.callEcho → demo-echo.echo
    let r = mgr.invoke(deps_id, "callEcho", serde_json::json!({ "message": "e2e-cross-call" }));
    check!("deps.callEcho ok=true（跨插件调用成功）", r.ok);
    let cross_call_sent = r.data.as_ref()
        .and_then(|d| d.get("sent"))
        .and_then(|v| v.as_str()) == Some("e2e-cross-call");
    check!("deps.callEcho sent=e2e-cross-call", cross_call_sent);
    let cross_call_recv = r.data.as_ref()
        .and_then(|d| d.get("received"))
        .and_then(|v| if v.is_object() { Some(true) } else { None })
        .unwrap_or(false);
    check!("deps.callEcho received 是对象（demo-echo.echo 返回）", cross_call_recv);

    // 跨插件调用：demo-deps.callAdd → demo-echo.add
    let r = mgr.invoke(deps_id, "callAdd", serde_json::json!({ "a": 7, "b": 8 }));
    check!("deps.callAdd ok=true", r.ok);
    let add_sum_ok = r.data.as_ref()
        .and_then(|d| d.get("echoResult"))
        .and_then(|e| e.get("sum"))
        .and_then(|v| v.as_f64()) == Some(15.0);
    check!("deps.callAdd demo-echo.add 返回 sum=15.0", add_sum_ok);

    println!("[E2E] {}/{} 通过", passed, passed + failed);
    if failed > 0 {
        println!("[E2E] {} 项失败", failed);
    }
}
