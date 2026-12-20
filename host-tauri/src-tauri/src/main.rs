// Landc XiAn Host - Tauri 2 宿主入口

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod embedded_plugins;
mod form_probe;
mod host_api;
mod loader;
mod manager;
mod protocol;
mod ui_extension;
// 建窗与 WindowOps 的 Tauri 实现（D123 从 manager 里摘出来）。
mod window;

use std::sync::Mutex;
use tauri::Manager;

/// 把额外的 Chromium 参数交给 WebView2 —— 窗口级验证靠它开 DevTools 端口。
///
/// 为什么走 API 值而不是 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` 环境变量：
/// wry 会**无条件**调 `set_additional_browser_arguments`，而 WebView2 157 让 API 值
/// 覆盖环境变量、158 起才合并 —— 同一个环境变量在一台机器上生效、在另一台不生效。
/// （LandcNote 的 `desktop-verify.mjs` 2026-11-30 在 CI 上踩过一次，本机全绿、CI 端口从没出现。）
///
/// 一旦自己给 API 值，wry 就不再追加它的默认参数（`unwrap_or_else` 只在 None 时用默认），
/// 所以 wry 的默认那几项要在这里补齐，否则会悄悄改掉产品行为。
///
/// release 构建里没有这个函数，产品不带测试开关。
#[cfg(debug_assertions)]
fn apply_extra_browser_args(config: &mut tauri::Config) {
    let Ok(extra) = std::env::var("LANDCXIAN_BROWSER_ARGS") else {
        return;
    };
    let extra = extra.trim();
    if extra.is_empty() {
        return;
    }
    let args = format!(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=no-user-gesture-required {extra}"
    );
    for w in config.app.windows.iter_mut() {
        w.additional_browser_args = Some(args.clone());
    }
}

fn main() {
    // --e2e：**在构建 Tauri 应用之前**就跑，不建窗口。
    // 原来它挂在 setup 里，而窗口由 Builder 先建 —— 非交互会话建不出 WebView2，
    // 进程就卡在建窗口那一步，自测一条都走不到（实测 90 秒超时、日志只有一行
    // WebView2 错误）。判据：自测不能依赖它要测的东西之外的运行时。
    if std::env::args().any(|a| a == "--e2e") {
        let ok = commands::run_e2e_headless();
        std::process::exit(if ok { 0 } else { 1 });
    }

    // --e2e-embedded-exports：**通用**内嵌探针。上一条的步骤表是 note.* 写死的，
    // 换一个插件（比如 Frame 的 hello-plugin）就没法用；这一条只按 manifest 的
    // exports 走，因此「宿主能内嵌任意插件」这句才有判据。
    let argv: Vec<String> = std::env::args().collect();
    if argv.iter().any(|a| a == "--e2e-embedded-exports") {
        let dir = argv
            .iter()
            .position(|a| a == "--data-dir")
            .and_then(|i| argv.get(i + 1))
            .cloned()
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join(format!("xianhost-exports-{}", std::process::id()))
                    .to_string_lossy()
                    .into_owned()
            });
        let path = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&path);
        let ok = form_probe::run_exports(&path);
        std::process::exit(if ok { 0 } else { 1 });
    }

    // --e2e-embedded / --e2e-installed <id>：产物形态探针。三种产物用同一组业务步骤，
    // 差别只有「插件代码从哪儿来」。数据目录由调用方给（等价脚本要让 CLI 指到同一个库）。
    let probe_origin = if argv.iter().any(|a| a == "--e2e-embedded") {
        Some(form_probe::Origin::Embedded)
    } else if argv.iter().any(|a| a == "--e2e-installed") {
        Some(form_probe::Origin::Installed)
    } else {
        None
    };
    if let Some(origin) = probe_origin {
        let dir = argv
            .iter()
            .position(|a| a == "--data-dir")
            .and_then(|i| argv.get(i + 1))
            .cloned()
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join(format!("xianhost-probe-{}", std::process::id()))
                    .to_string_lossy()
                    .into_owned()
            });
        let plugin_id = argv
            .iter()
            .position(|a| a == "--e2e-installed")
            .and_then(|i| argv.get(i + 1))
            .cloned();
        let path = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&path);
        let ok = form_probe::run(origin, &path, plugin_id.as_deref());
        std::process::exit(if ok { 0 } else { 1 });
    }

    // D154：窗口模式同样接受 `--data-dir <目录>`（不传仍是 `%APPDATA%\landc.xian.host`）——
    // 与 host-cli、host-app 一致；端到端实测可用隔离目录，不碰用户那套数据 + 授权。
    let cli_data_dir: Option<String> = argv
        .iter()
        .position(|a| a == "--data-dir")
        .and_then(|i| argv.get(i + 1))
        .cloned();

    // context 先拿出来改配置：窗口参数（含 additionalBrowserArgs）在窗口建出来之前
    // 就已经定了，Builder 内部再改来不及。
    let mut context = tauri::generate_context!();
    #[cfg(debug_assertions)]
    apply_extra_browser_args(context.config_mut());

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // plugin:// 自定义协议：安全加载插件 webui 静态资源
        .register_uri_scheme_protocol("plugin", protocol::handler())
        .setup(move |app| {
            // 数据目录与窗口能力都由宿主给（D123）：运行时不再自己去问 tauri，
            // 于是同一份 manager 也能被 CLI 用（那边传 NoWindows + 同一个目录）。
            let data_dir = cli_data_dir
                .as_ref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    app.path()
                        .app_data_dir()
                        .unwrap_or_else(|_| dirs::data_dir().unwrap_or_default().join("landc-xian-host"))
                });
            let manager = manager::PluginManager::new(
                Box::new(window::TauriWindows::new(app.handle().clone())),
                data_dir.clone(),
            );
            // D159：自动上传后台线程（配置开启且到期时才真正发请求；失败也记状态）。
            let _ = host_runtime::cloud::spawn_auto_uploader(data_dir.clone());
            // ② 形态判定（D125）：内嵌的主插件声明了 presentation=app → 外壳白标。
            // 打一行日志，否则「白标有没有生效」只能靠肉眼看侧边栏还在不在。
            match manager.app_shell() {
                Some(id) => eprintln!("[main] ② 形态：外壳白标，主插件 = {id}"),
                None => eprintln!("[main] ① 形态：完整宿主（侧边栏 / 插件管理可见）"),
            }
            // 启动时按 manifest.autoLoad + 用户偏好（plugin-prefs.json）决策：
            //   final = user_override ?? manifest.auto_load ?? false
            // 只加载 final=true 的插件，避免 VSCode 那种"装越多越卡"。
            // autoLoad=false 的插件保持未加载状态，用户主动打开窗口/调 invoke 时按需加载。
            let (ok, fail, skip, failures) = manager.load_auto_activated();
            eprintln!(
                "[main] 启动加载完成：成功 {}，失败 {}，跳过 {}（autoLoad=false）",
                ok, fail, skip
            );
            if !failures.is_empty() {
                eprintln!("[main] 启动自加载失败明细：");
                for (id, e) in &failures {
                    eprintln!("[main]   - {} : {}", id, e);
                }
            }
            app.manage(Mutex::new(manager));

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::host_get_host_info,
            commands::host_shell_get_plugins,
            commands::host_shell_get_plugin_detail,
            commands::host_shell_set_plugin_autoload,
            commands::host_shell_get_ui_state,
            commands::host_shell_get_shell_mode,
            commands::host_shell_get_plugin_settings,
            commands::host_shell_set_plugin_setting,
            commands::host_shell_get_ui_prefs,
            commands::host_shell_set_ui_prefs,
            commands::host_shell_status_bar_click,
            commands::host_shell_get_plugin_panel_html,
            commands::host_shell_panel_action,
            commands::host_shell_get_plugin_sidebar_view_html,
            commands::host_shell_sidebar_action,
            commands::host_shell_toolbar_click,
            commands::host_shell_install_plugin_zip,
            commands::host_shell_get_plugin_consent,
            commands::host_shell_set_plugin_consent,
            commands::host_shell_open_plugin,
            commands::host_shell_get_plugin_embed_html,
            commands::host_shell_uninstall_plugin,
            commands::plugin_invoke,
            commands::plugin_config_get,
            commands::plugin_config_set,
            commands::plugin_config_get_data_path,
            commands::notification_show,
            commands::host_cloud_get_config,
            commands::host_cloud_save_config,
            commands::host_cloud_get_state,
            commands::host_cloud_test,
            commands::host_cloud_upload,
            commands::host_cloud_get_restore_state,
            commands::host_cloud_list_snapshots,
            commands::host_cloud_restore,
        ])
        .run(context)
        .expect("error while running tauri application");
}
