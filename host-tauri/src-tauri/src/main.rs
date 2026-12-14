// Landc XiAn Host - Tauri 2 宿主入口

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod embedded_plugins;
mod form_probe;
mod host_api;
mod loader;
mod manager;
mod protocol;
mod ticket_probe;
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

/// 命令行取值：支持 `--name 值`。找不到就 None（不是错误 —— 这些参数都可选）。
fn opt_arg(argv: &[String], name: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == name)
        .and_then(|i| argv.get(i + 1))
        .cloned()
}

/// `@文件` 间接值。票是几百个字符，shell 里贴容易掉字符，而掉一个字符的表现是
/// 「签名验证失败」—— 与 `note-cli` / `bookmark-cli` 用同一个约定。
fn indirect(v: &str) -> Result<String, String> {
    match v.strip_prefix('@') {
        None => Ok(v.to_string()),
        Some(path) => std::fs::read_to_string(path)
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("读 {path} 失败：{e}")),
    }
}

/// 从命令行得出「这个宿主实例代表谁」。
///
/// 不带票 = 本地系统身份（全权，D017）。带了票就必须给公钥：数据平面只持公钥，
/// 没有公钥的票等于一张没人验的纸。
fn caller_from_args(argv: &[String]) -> Result<host_core::perm::Caller, String> {
    let Some(raw) = opt_arg(argv, "--ticket") else {
        return Ok(host_core::perm::Caller::system());
    };
    let raw = indirect(&raw)?;
    if raw.trim().is_empty() {
        return Err("--ticket 是空的（`@文件` 读到空内容也算空）".into());
    }
    let pubkey = opt_arg(argv, "--pubkey").ok_or_else(|| {
        "带 --ticket 必须同时给 --pubkey（数据平面只持公钥，私钥不在这边）".to_string()
    })?;
    let pubkey = indirect(&pubkey)?;
    let verifier = kit_ticket::ed25519::Verifier::from_hex(pubkey.trim())
        .map_err(|e| format!("--pubkey 不合法：{e}"))?;
    let caller = host_core::perm::Caller::from_ticket(&raw, &verifier, kit_ticket::now_secs())?;

    // 撤销表（D102）：不给就是「不查撤销」——那是显式选择，不是默认安全。
    // 给了就必须读得出来：路径写错时**启动即失败**，而不是跑起来之后
    // 每次调用都 fail-closed（那种表现是「插件全挂」，而原因在启动参数里）。
    match opt_arg(argv, "--revocations") {
        None => Ok(caller),
        Some(path) => {
            // **这里不套 `indirect`**：`--ticket` / `--pubkey` 是「值」，`@文件` 表示
            // 「值写在这个文件里」；而 `--revocations` 的**值就是路径**。套一层会把
            // 文件名当内容读进来，然后拿着文件内容去当路径 —— 报错是
            // 「文件名、目录名或卷标语法不正确」，与「撤销表格式错」看起来毫无关系。
            let list = host_core::revocation::CachedRevocations::new(path.trim());
            // 启动时先读一次：读不出来就现在报，别等到第一次调用。
            use kit_ticket::RevocationList as _;
            list.is_revoked("__startup_probe__")
                .map_err(|e| format!("--revocations 给的撤销表读不出来：{e}"))?;
            eprintln!("[main] 撤销表：{path}（每次带票判定都会查，表变了立刻生效）");
            Ok(caller.with_revocations(std::sync::Arc::new(list)))
        }
    }
}

/// `--check-identity` 的输出：这张票是谁、能干什么、还算不算数。
///
/// 为什么要有这个自检入口：真实 ed25519 的 hex 解析、`@文件` 间接值、撤销表挂载，
/// 这三条只有在**带票启动**时才走到 —— 而带票启动会开窗口，窗口在非交互会话里
/// 建不出来。于是那三条的生产路径一直只有单元测试（玩具验签器）在证。
/// 这个入口把同一段代码放到「不开窗口」的地方跑一遍。
fn identity_json(c: &host_core::perm::Caller) -> serde_json::Value {
    let Some(t) = c.ticket() else {
        return serde_json::json!({"ok": true, "identity": "system"});
    };
    let caps: Vec<String> = t
        .capabilities()
        .iter()
        .flat_map(|cap| {
            cap.actions
                .iter()
                .map(move |a| format!("{}:{}", cap.resource.as_str(), a.as_str()))
        })
        .collect();
    let revoked = match c.revocation_status() {
        Ok(v) => serde_json::json!(v),
        Err(e) => serde_json::json!({"error": e}),
    };
    serde_json::json!({
        "ok": true,
        "identity": "ticket",
        "subject": t.subject().id,
        "on_behalf_of": t.subject().on_behalf_of,
        // 归属与调用者是两个字段：owner = on_behalf_of ?? subject.id
        "owner": t.subject().on_behalf_of.clone().unwrap_or_else(|| t.subject().id.clone()),
        "nonce": t.nonce(),
        "expires_at": t.expires_at(),
        "capabilities": caps,
        "revoked": revoked,
    })
}

fn main() {
    // --check-identity：把命令行里的票过一遍**真实**验签 + 撤销表，打印身份后退出。
    // 不开窗口 —— 这一段与启动时走的是同一个 `caller_from_args`。
    if std::env::args().any(|a| a == "--check-identity") {
        let argv: Vec<String> = std::env::args().collect();
        match caller_from_args(&argv) {
            Ok(c) => {
                println!("{}", identity_json(&c));
                std::process::exit(0);
            }
            Err(e) => {
                println!("{}", serde_json::json!({"ok": false, "error": e}));
                std::process::exit(1);
            }
        }
    }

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

    // --ticket-probe：带**这一张**票调一次插件方法，只回答「放行还是拒绝」。
    //
    // 与 CLI 那一半组成 D104 缺的那条自动判据：同一张票、同一个业务效果，
    // 两条路径必须同结论。「命令 → 能力」三张表里任何一张写错，这里就会分叉。
    // 不开窗口、不装包 —— 装与同意由 `--e2e-installed` 那一步做完。
    if std::env::args().any(|a| a == "--ticket-probe") {
        let argv: Vec<String> = std::env::args().collect();
        let caller = match caller_from_args(&argv) {
            Ok(c) => c,
            Err(e) => {
                // 身份读不懂就别装懂：退出 2，别让调用方把「配置错」当成「票不够」。
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "error": {"code": "CALLER", "message": e}})
                );
                std::process::exit(2);
            }
        };
        std::process::exit(ticket_probe::run(&argv, caller));
    }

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
        .setup(|app| {
            // 数据目录与窗口能力都由宿主给（D123）：运行时不再自己去问 tauri，
            // 于是同一份 manager 也能被 CLI 用（那边传 NoWindows + 同一个目录）。
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| dirs::data_dir().unwrap_or_default().join("landc-xian-host"));
            let manager = manager::PluginManager::new(
                Box::new(window::TauriWindows::new(app.handle().clone())),
                data_dir,
            );
            // ② 形态判定（D125）：内嵌的主插件声明了 presentation=app → 外壳白标。
            // 打一行日志，否则「白标有没有生效」只能靠肉眼看侧边栏还在不在。
            match manager.app_shell() {
                Some(id) => eprintln!("[main] ② 形态：外壳白标，主插件 = {id}"),
                None => eprintln!("[main] ① 形态：完整宿主（侧边栏 / 插件管理可见）"),
            }
            // 身份先定，再自加载 —— 顺序反了的话，autoLoad 的插件在票生效之前
            // 就已经跑起来了，那一段的 host_call 是全权的。
            match caller_from_args(&std::env::args().collect::<Vec<_>>()) {
                Ok(c) => {
                    eprintln!("[main] 调用方身份：{c:?}");
                    manager.set_caller(c);
                }
                Err(e) => {
                    // 配置错就退出：带着「以为带了票」启动比不带票更危险。
                    eprintln!("[main] 身份配置有误：{e}");
                    std::process::exit(2);
                }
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
        ])
        .run(context)
        .expect("error while running tauri application");
}

#[cfg(test)]
mod caller_args_tests {
    //! 命令行 → 身份 这条接线也要钉：参数拼错时的表现是「以为带了票、其实是全权」，
    //! 而那种状态从外面完全看不出来。
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn without_ticket_it_is_the_local_system_identity() {
        let c = caller_from_args(&args(&[])).expect("不带票不该失败");
        assert!(c.ticket().is_none(), "不带 --ticket 就是本地系统身份（D017）");
        assert!(format!("{c:?}").contains("system"));
    }

    #[test]
    fn ticket_without_pubkey_is_a_usage_error() {
        let e = caller_from_args(&args(&["--ticket", "abc.def"])).expect_err("必须拒");
        assert!(e.contains("--pubkey"), "要点名缺的是公钥：{e}");
    }

    #[test]
    fn empty_ticket_is_rejected() {
        let e = caller_from_args(&args(&["--ticket", "", "--pubkey", "00"])).expect_err("必须拒");
        assert!(e.contains("空"), "空票要说「空」，别说「验签失败」：{e}");
    }

    #[test]
    fn bad_pubkey_is_rejected() {
        let e = caller_from_args(&args(&["--ticket", "abc.def", "--pubkey", "zz"]))
            .expect_err("公钥不合法必须拒");
        assert!(e.contains("--pubkey"), "要点名是公钥的问题：{e}");
    }

    #[test]
    fn indirect_file_that_does_not_exist_is_reported() {
        let e = caller_from_args(&args(&["--ticket", "@/definitely/not/here.txt", "--pubkey", "00"]))
            .expect_err("读不到文件必须拒");
        assert!(e.contains("失败"), "要说清是读文件失败：{e}");
    }
}
