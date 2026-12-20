//! `landc-app` —— 通用应用壳（D152）：把**一个插件**编译成它自己的桌面应用。
//!
//! 与旧「宿主内嵌插件」的区别是主体：
//! - 产物身份（窗口标题/尺寸/入口/应用标识）来自插件 `manifest.json`；
//! - 窗口直接载入插件的 `entry`（webui），注入 `window.host` 桥 —— **没有宿主外壳**、
//!   没有插件管理/安装器/同意流程；
//! - 运行时只带这个插件（及其 `dependencies`）需要的 host_call 服务 —— 走 host-runtime
//!   同一份实现（fs / kv / 权限校验），因此行为与它作为插件时一致；
//! - 数据目录**沿用 XiAnHost 的路径**（`%APPDATA%/landc.xian.host`）：插件数据仍在
//!   `plugin-data/<id>/`，不另起目录。
//!
//! 身份由 `LandcClientFrame/tooling/gen-app.sh` 生成的 `tauri.conf.json` + 生成的
//! `embed/plugin`（主插件 + 依赖插件）决定；本 crate 不含任何插件名字。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use host_core::manifest::{
    HostedUiEntry, HostedUiKind, HostedUiMode, HostedUiPlacement, PluginManifest,
};
use host_runtime::manager::PluginManager;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use tauri::{Manager, State};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostInfo {
    version: String,
    platform: String,
    tauri: String,
    plugin_count: usize,
}

fn current_platform_str() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else {
        "linux"
    }
}

/// **沿用 XiAnHost 的数据目录**（用户第 4 点）：不另起 `landc.note`。
fn default_data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("landc.xian.host")
}

fn arg_value(argv: &[String], flag: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1))
        .cloned()
}

/// 内嵌主插件（`embed_plugin::all()` 的第一项）。
fn main_manifest() -> PluginManifest {
    let all = host_runtime::embedded_plugins::all();
    let first = all
        .first()
        .expect("应用壳必须内嵌一个主插件（先跑 LandcClientFrame/tooling/gen-app.sh）");
    serde_json::from_str(first.manifest_json).expect("内嵌 manifest 不是合法 PluginManifest")
}

/// 授予并加载内嵌插件（主插件 + 依赖）—— 不看插件目录里宿主装过的其他插件。
fn grant_and_load_embedded(mgr: &PluginManager) -> (usize, usize, Vec<(String, String)>) {
    for e in host_runtime::embedded_plugins::all() {
        if let Ok(m) = serde_json::from_str::<PluginManifest>(e.manifest_json) {
            if let Err(err) = mgr.decide_consent(&m.id, true) {
                eprintln!("[app] 授权 {} 失败：{err}", m.id);
            }
        }
    }
    mgr.load_embedded()
}

// ---------- Tauri 命令（window.host 桥 + 应用壳） ----------

#[tauri::command]
fn plugin_invoke(
    plugin_id: String,
    method: String,
    params: Value,
    state: State<'_, PluginManager>,
) -> host_runtime::loader::InvokeEnvelope {
    state.invoke(&plugin_id, &method, params)
}

#[tauri::command]
fn plugin_config_get(plugin_id: String, state: State<'_, PluginManager>) -> Value {
    state.config_get(&plugin_id)
}

#[tauri::command]
fn plugin_config_set(plugin_id: String, patch: Value, state: State<'_, PluginManager>) -> Value {
    state.config_set(&plugin_id, patch)
}

#[tauri::command]
fn plugin_config_get_data_path(plugin_id: String, state: State<'_, PluginManager>) -> String {
    state.get_data_path(&plugin_id)
}

#[tauri::command]
fn host_get_host_info(_state: State<'_, PluginManager>) -> HostInfo {
    let m = main_manifest();
    HostInfo {
        version: m.version,
        platform: current_platform_str().to_string(),
        tauri: "2".to_string(),
        plugin_count: host_runtime::embedded_plugins::all().len(),
    }
}

#[tauri::command]
fn notification_show(app: tauri::AppHandle, title: String, body: String) -> bool {
    use tauri_plugin_notification::NotificationExt;
    let _ = app.notification().builder().title(&title).body(&body).show();
    true
}

/// 托管 UI 的声明 + 当前值（D152）：按形态过滤 —— 应用壳只渲染 `showIn` 含 `app` 的项。
/// 未在 manifest 显式声明 `hostedUi` 但声明了 `settings` 的插件，默认合成一项
/// `settings`（仅 app，右上角）—— 老插件不改 manifest 也能在应用里改设置。
#[tauri::command]
fn hosted_ui_state(state: State<'_, PluginManager>) -> Value {
    let mut entries: Vec<Value> = Vec::new();
    for e in host_runtime::embedded_plugins::all() {
        let m: PluginManifest = match serde_json::from_str(e.manifest_json) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let mut ui: Vec<HostedUiEntry> = m.hosted_ui.clone();
        if ui.is_empty() && !m.settings.is_empty() {
            ui.push(HostedUiEntry {
                id: "settings".into(),
                kind: HostedUiKind::Settings,
                placement: HostedUiPlacement::TopRight,
                show_in: vec![HostedUiMode::App],
            });
        }
        for h in ui {
            if !h.show_in.contains(&HostedUiMode::App) {
                continue;
            }
            let settings = state.settings_of(&m.id).unwrap_or_default();
            entries.push(json!({
                "pluginId": m.id,
                "pluginName": m.name,
                "id": h.id,
                "kind": h.kind,
                "placement": h.placement,
                "settings": settings,
            }));
        }
    }
    json!({ "entries": entries })
}

#[tauri::command]
fn hosted_ui_set_setting(
    plugin_id: String,
    key: String,
    value: Value,
    state: State<'_, PluginManager>,
) -> Result<Value, String> {
    state.set_setting(&plugin_id, &key, value)
}

// ---------- 无头自检（build-artifacts 用它验产物，不建窗口） ----------

fn run_self_test(argv: &[String]) -> bool {
    let data_dir = arg_value(argv, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);
    let _ = std::fs::create_dir_all(&data_dir);
    let mgr = PluginManager::headless(data_dir.clone());
    let manifest = main_manifest();
    let id = manifest.id.clone();

    // 应用里这些插件是「自己编进来的」：manifest 权限就是应用能力，静默授予；
    // 只加载内嵌（主插件 + 依赖），不看共享数据目录里宿主装过的其他插件。
    let (_ok, fail, failures) = grant_and_load_embedded(&mgr);
    if fail > 0 {
        eprintln!("[self-test] 加载内嵌插件失败：{failures:?}");
        return false;
    }

    let mut routed = 0usize;
    let mut succeeded = 0usize;
    let mut unrouted: Vec<String> = Vec::new();
    for ex in &manifest.exports {
        let env = mgr.invoke(&id, &ex.name, Value::Null);
        let code = env
            .error
            .as_ref()
            .map(|e| e.code.clone())
            .unwrap_or_default();
        if code == "NO_METHOD" {
            unrouted.push(ex.name.clone());
            continue;
        }
        routed += 1;
        if env.ok {
            succeeded += 1;
        }
    }

    // 入口文件应该已被铺到 plugins/<id>/<entry>（窗口要加载它）
    let entry_ok = mgr
        .installed_dir_of(&id)
        .map(|d| d.join(&manifest.entry).exists())
        .unwrap_or(false);

    let ok = unrouted.is_empty() && entry_ok;
    println!(
        "{}",
        json!({
            "ok": ok,
            "plugin": id,
            "name": manifest.name,
            "version": manifest.version,
            "entry": entry_ok,
            "exports": manifest.exports.len(),
            "routed": routed,
            "okCalls": succeeded,
            "dataDir": data_dir.display().to_string(),
        })
    );
    ok
}

/// 把主窗口收敛到当前显示器**工作区**内（D152）：manifest 的 `window` 是 CSS 逻辑尺寸，
/// 在高 DPI 屏上（如 4K@200% 逻辑宽仅 1280）1280×820 会高过工作区 —— 窗口底部落到任务栏
/// 下面，应用自己的 UI（比如托管 UI 的浮钮）看不到。居中 + 按工作区留边距缩小。
fn clamp_window_to_work_area(win: &tauri::WebviewWindow) {
    let Ok(Some(mon)) = win.current_monitor() else { return };
    let scale = mon.scale_factor();
    let wa = mon.work_area().size;
    let avail_w = wa.width as f64 / scale;
    let avail_h = wa.height as f64 / scale;
    let desired = main_manifest()
        .window
        .map(|w| (w.width, w.height))
        .unwrap_or((1024.0, 720.0));
    // 留边距（标题栏/边框由逻辑尺寸外的装饰另算；这里保守收 24 逻辑像素）
    let max_w = (avail_w - 24.0).max(320.0);
    let max_h = (avail_h - 24.0).max(200.0);
    let w = desired.0.min(max_w);
    let h = desired.1.min(max_h);
    if (w - desired.0).abs() > 0.5 || (h - desired.1).abs() > 0.5 {
        eprintln!("[app] 窗口收敛到工作区：{}×{} → {}×{}（工作区 {:.0}×{:.0}@{scale}x）", desired.0, desired.1, w, h, avail_w, avail_h);
        let _ = win.set_size(tauri::LogicalSize::new(w, h));
        let _ = win.center();
    }
}

fn main() {
    eprintln!("[app] boot is_dev={}", tauri::is_dev());
    let argv: Vec<String> = std::env::args().collect();
    if argv.iter().any(|a| a == "--self-test") {
        let ok = run_self_test(&argv);
        std::process::exit(if ok { 0 } else { 1 });
    }

    // 默认沿用 XiAnHost 的数据目录；`--data-dir` 只给端到端实测/隔离运行用
    // （同一份 exe、同一套逻辑，不碰用户真实笔记库）。
    let data_dir = arg_value(&argv, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);
    let _ = std::fs::create_dir_all(&data_dir);

    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            eprintln!("[app] setup entered");
            // 数据目录沿用 XiAnHost 路径；窗口由 tauri.conf.json 声明（gen-app.sh 生成：
            // 标题/尺寸/url 全来自 manifest；dist 副本里的 index.html 已注入
            // window.host 桥 + 托管 UI 脚本 —— 插件形态时没有这些，作者零分支代码）。
            let manager = PluginManager::new(Box::new(host_runtime::manager::NoWindows), data_dir.clone());
            let _ = host_runtime::cloud::spawn_auto_uploader(data_dir.clone());
            let (ok, fail, failures) = grant_and_load_embedded(&manager);
            eprintln!("[app] 启动加载内嵌插件：成功 {ok}，失败 {fail}");
            if !failures.is_empty() {
                eprintln!("[app] 加载失败明细：{failures:?}");
            }
            app.manage(manager);
            if let Some(win) = app.get_webview_window("main") {
                clamp_window_to_work_area(&win);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            plugin_invoke,
            plugin_config_get,
            plugin_config_set,
            plugin_config_get_data_path,
            host_get_host_info,
            notification_show,
            hosted_ui_state,
            hosted_ui_set_setting,
        ])
        .run(tauri::generate_context!())
        .expect("landc-app 启动失败");
    eprintln!("[app] run returned");
}
