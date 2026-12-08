//! 用**真实的安装路径**驱动 Note 插件：打 zip → `install_zip` → 加载 → 调用 → 卸载。
//!
//! 与 `note_plugin_probe` 的分工：
//! - 那个直接 `PluginInstance::load(dll)`，验的是**ABI 与业务**；
//! - 这个从 zip 开始走 `install_zip`，验的是**安装器认得这个包**：manifest 校验、
//!   平台/入口名、目录布局、卸载清理。
//!
//! 为什么要分开：直接 load 会跳过「包长什么样」这一层。真机上用户拿到的是 zip，
//! 不是 dll —— 只测 dll 等于测了「组装好之后」，没测「能不能装」。
//!
//! 用法：`cargo run --example note_install_probe -- <note_plugin.dll> <work_dir>`
//! 退出码非 0 表示某一步不成立。

use std::io::Write;
use std::path::{Path, PathBuf};

use host_core::install::{install_zip, uninstall};
use host_core::plugin::{HostBridge, PluginInstance};
use serde_json::{json, Value};

unsafe extern "C" fn no_bridge(
    _ctx: *mut std::os::raw::c_void,
    _method: *const std::os::raw::c_char,
    _params: *const std::os::raw::c_char,
    _out: *mut std::os::raw::c_char,
    _out_len: usize,
) -> usize {
    0
}

fn bin_name() -> &'static str {
    if cfg!(windows) {
        "note_plugin.dll"
    } else if cfg!(target_os = "macos") {
        "libnote_plugin.dylib"
    } else {
        "libnote_plugin.so"
    }
}

/// 平台名**不要自己猜**：以 `manifest::current_platform()` 为准。
///
/// 第一版我按直觉写成 `windows-x64`，安装器直接拒了：
/// 「插件不支持当前平台 win32（支持: windows-x64）」。宿主用的是一套短名
/// （`win32` / `darwin` / `linux` / `android` / `ios`），而这三个应用仓库的习惯
/// 写法是 `windows-x64`。同一件事两种命名，只有对着校验器写才不会错。
fn platform() -> &'static str {
    host_core::manifest::current_platform()
}

/// 包里的 manifest。权限给空的：Note 插件目前不借宿主的 `fs`/`kv`/`http`
/// （它自己的库在自己的数据目录里），所以 `permissions` 为空是**如实声明**，
/// 不是「先空着以后再说」。
fn manifest(id: &str, with_panel: bool) -> String {
    // `panels` 是静态声明的底部 dock 面板：宿主加载时注册 tab，点开取
    // `entry` 指向的 HTML（相对插件目录），内联后注入 `window.host` 桥。
    //
    // 权限 `ui` 声明 `panel` 而不是 `own`：面板是一个新的 UI 位置，不是「在插件
    // 自己的命名空间里画东西」。声明少了会被闸门拦，声明宽了等于多要权限 ——
    // 所以这里写的是实际用到的那个。
    let panels = if with_panel {
        r#",
  "panels": [{ "id": "notes", "title": "笔记", "icon": "$(book)", "entry": "webui/panel.html", "defaultHeight": 240, "defaultVisible": true }]"#
    } else {
        ""
    };
    format!(
        r#"{{
  "id": "{id}",
  "name": "LandcNote",
  "version": "0.1.0",
  "platforms": ["{p}"],
  "entry": "{bin}",
  "binary": {{ "{p}": "{bin}" }},
  "autoLoad": true,
  "permissions": {{ "ui": ["panel"] }}{panels}
}}"#,
        p = platform(),
        bin = bin_name(),
        panels = panels
    )
}

fn make_zip(zip_path: &Path, dll: &Path, panel: Option<&Path>) -> std::io::Result<()> {
    let f = std::fs::File::create(zip_path)?;
    let mut zw = zip::ZipWriter::new(f);
    let opts: zip::write::SimpleFileOptions =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("manifest.json", opts)?;
    zw.write_all(manifest("landc.note", panel.is_some()).as_bytes())?;
    zw.start_file(bin_name(), opts)?;
    zw.write_all(&std::fs::read(dll)?)?;
    if let Some(p) = panel {
        zw.start_file("webui/panel.html", opts)?;
        zw.write_all(&std::fs::read(p)?)?;
    }
    zw.finish()?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // `--keep`：装完保留，不卸载。窗口级验证（tooling/window-verify.mjs）要用它把
    // 插件留在真实 app_data 目录里 —— 那里的安装只能由真实安装器做，而「安装」
    // 与「卸载」在这条用例里是两个独立结论，不该捆在一起。
    let keep = args.iter().any(|a| a == "--keep");
    let args: Vec<String> = args.into_iter().filter(|a| a != "--keep").collect();
    if args.len() < 3 {
        eprintln!("用法: note_install_probe <note_plugin.dll> <work_dir> [panel.html] [--keep]");
        std::process::exit(2);
    }
    let dll = PathBuf::from(&args[1]);
    // 面板是可选参数：不给就装一个「没有界面」的插件（服务端形态）。
    // 给了就顺便验「包里的 webui 也能落地」—— 界面那一半目前只到这一步，
    // 浏览器里真的渲染不在这条链路里（本仓没有窗口级 e2e）。
    let panel = args.get(3).map(PathBuf::from);
    let work = PathBuf::from(&args[2]);
    let plugins = work.join("plugins");
    std::fs::create_dir_all(&plugins).expect("建 plugins 目录");
    let zip = work.join("landc.note.zip");

    make_zip(&zip, &dll, panel.as_deref()).expect("打 zip 失败");
    let step = |name: &str, ok: bool, data: Value| {
        println!("{}", json!({"step": name, "ok": ok, "data": data}));
        if !ok {
            eprintln!("这一步不成立：{name}");
            std::process::exit(1);
        }
    };

    // 1. 装：整个包走安装器，而不是「把 dll 放进目录」
    let inst = match install_zip(&zip, &plugins) {
        Ok(i) => i,
        Err(e) => {
            step("install", false, json!({"error": format!("{e}")}));
            unreachable!()
        }
    };
    step(
        "install",
        inst.id == "landc.note" && inst.binary.is_file(),
        json!({"id": inst.id, "version": inst.version, "binary": inst.binary.file_name().map(|s| s.to_string_lossy().into_owned())}),
    );

    // 2. 装完的二进制必须真能加载并回答 —— 否则「装上」只是目录存在
    let mut p = match PluginInstance::load(
        &inst.binary.to_string_lossy(),
        &inst.dir.to_string_lossy(),
        "{}",
        HostBridge { ctx: 0, call: no_bridge },
    ) {
        Ok(p) => p,
        Err(e) => {
            step("load", false, json!({"error": format!("{} {}", e.code.as_str(), e.message)}));
            unreachable!()
        }
    };
    let env = p.invoke("note.count", Value::Null);
    step("invoke.count.empty", env.ok, json!({"data": env.data}));

    let added = p.invoke("note.add", json!({"title":"装完之后写的","body":"x"}));
    step("invoke.add", added.ok, json!({"data": added.data}));

    let env = p.invoke("note.count", Value::Null);
    let docs = env
        .data
        .as_ref()
        .and_then(|d| d.get("documents"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    step("invoke.count.after", docs == 1, json!({"documents": docs}));
    p.dispose();
    // **必须 drop**：Windows 上已加载的 DLL 不能被删除，`dispose` 只调插件的
    // `plugin_dispose`，不卸载 `Library`（它随 `PluginInstance` 的 Drop 才释放）。
    // 少了这一句，卸载会报「拒绝访问 (os error 5)」—— 看起来像权限问题，
    // 实际是「文件还被自己这个进程占着」。宿主侧同一件事由 manager 负责
    // （D084：卸载正在跑的插件要先停实例）。
    drop(p);

    // 3. 数据落在插件自己的目录里（不是散在 plugins 根上）
    let db = inst.dir.join("notes").join("landc_note.json");
    step(
        "data.in.plugin.dir",
        db.is_file(),
        json!({"path": db.file_name().map(|s| s.to_string_lossy().into_owned())}),
    );

    // 3b. 面板：声明了就要跟着包落地，路径与 manifest 里写的一致
    if panel.is_some() {
        let html = inst.dir.join("webui").join("panel.html");
        let text = std::fs::read_to_string(&html).unwrap_or_default();
        step(
            "ui.panel.shipped",
            html.is_file() && text.contains("plugin.invoke") && text.contains("note.list"),
            json!({"path": "webui/panel.html", "calls": "plugin.invoke(note.list)"}),
        );
    }

    // 4. 卸载：目录清掉，授权记录在 `forget_after_uninstall` 里一并清（D087 的语义）。
    //    这里只验「目录真的没了」—— 记录那条已有 `tests/grant.rs` 的断言。
    if keep {
        step(
            "keep",
            inst.dir.is_dir(),
            json!({"dir": inst.dir.to_string_lossy(), "note": "保留安装，供窗口级验证使用"}),
        );
        return;
    }
    match uninstall(&plugins, "landc.note") {
        Ok(()) => {}
        Err(e) => {
            step("uninstall", false, json!({"error": format!("{e}")}));
            unreachable!()
        }
    }
    step("uninstall", !inst.dir.exists(), json!({"dir": "gone"}));
}
