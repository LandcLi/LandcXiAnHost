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
fn manifest(id: &str) -> String {
    format!(
        r#"{{
  "id": "{id}",
  "name": "LandcNote",
  "version": "0.1.0",
  "platforms": ["{p}"],
  "entry": "{bin}",
  "binary": {{ "{p}": "{bin}" }},
  "permissions": {{}}
}}"#,
        p = platform(),
        bin = bin_name()
    )
}

fn make_zip(zip_path: &Path, dll: &Path) -> std::io::Result<()> {
    let f = std::fs::File::create(zip_path)?;
    let mut zw = zip::ZipWriter::new(f);
    let opts: zip::write::SimpleFileOptions =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("manifest.json", opts)?;
    zw.write_all(manifest("landc.note").as_bytes())?;
    zw.start_file(bin_name(), opts)?;
    zw.write_all(&std::fs::read(dll)?)?;
    zw.finish()?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("用法: note_install_probe <note_plugin.dll> <work_dir>");
        std::process::exit(2);
    }
    let dll = PathBuf::from(&args[1]);
    let work = PathBuf::from(&args[2]);
    let plugins = work.join("plugins");
    std::fs::create_dir_all(&plugins).expect("建 plugins 目录");
    let zip = work.join("landc.note.zip");

    make_zip(&zip, &dll).expect("打 zip 失败");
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

    // 4. 卸载：目录清掉，授权记录在 `forget_after_uninstall` 里一并清（D087 的语义）。
    //    这里只验「目录真的没了」—— 记录那条已有 `tests/grant.rs` 的断言。
    match uninstall(&plugins, "landc.note") {
        Ok(()) => {}
        Err(e) => {
            step("uninstall", false, json!({"error": format!("{e}")}));
            unreachable!()
        }
    }
    step("uninstall", !inst.dir.exists(), json!({"dir": "gone"}));
}
