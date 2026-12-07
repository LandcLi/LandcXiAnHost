// Landc XiAn Host - Tauri 2 宿主入口

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod host_api;
mod loader;
mod manager;
mod protocol;
mod ui_extension;

use std::sync::Mutex;
use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // plugin:// 自定义协议：安全加载插件 webui 静态资源
        .register_uri_scheme_protocol("plugin", protocol::handler())
        .setup(|app| {
            let manager = manager::PluginManager::new(app.handle().clone());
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

            // --e2e 自测模式：不开 GUI，直接跑全链路验证后退出
            if std::env::args().any(|a| a == "--e2e") {
                let app_handle = app.handle();
                commands::run_e2e(&app_handle);
                std::process::exit(0);
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::host_get_host_info,
            commands::host_shell_get_plugins,
            commands::host_shell_get_plugin_detail,
            commands::host_shell_set_plugin_autoload,
            commands::host_shell_get_ui_state,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
