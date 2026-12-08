//! 用**真实的发布包**驱动 Note 插件：拿 `tooling/pack-plugin.sh` 打出来的 zip，
//! 走 `install_zip` → 加载 → 调用 → 数据落位 → 卸载。
//!
//! # 它验的是什么
//!
//! 不是「ABI 通不通」（那是 `note_plugin_probe` 的事），而是**包长什么样能不能装**：
//! manifest 校验、平台名、目录布局、面板随包落地、卸载清理。
//!
//! # 为什么不再自己拼 zip
//!
//! 这个探针原来用 `format!` 拼一份 manifest、再把 dll 和 panel 塞进 zip。那等于
//! **在验证工具里造了一个第二份插件包**：
//!
//! - 插件工程没有自己的 manifest，作者要声明的东西（`exports`、面板默认可见）
//!   只活在这里；
//! - 探针拼出来的包与真实发布的包会漂移，而漂移要到用户装不上那天才看得见。
//!
//! 现在 manifest 与打包都在 LandcNote 那侧（`rust/note-plugin/manifest.json` +
//! `tooling/pack-plugin.sh`），这里只吃产物。组件只有一处，判据才可信。
//!
//! 用法：`note_install_probe <plugin.zip> <work_dir> [--keep]`
//! `--keep`：装完保留不卸载（窗口级验证要用它把插件留在真实 app_data 里）。
//! 退出码非 0 表示某一步不成立。

use std::path::PathBuf;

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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let keep = args.iter().any(|a| a == "--keep");
    let args: Vec<String> = args.into_iter().filter(|a| a != "--keep").collect();
    if args.len() < 3 {
        eprintln!("用法: note_install_probe <plugin.zip> <work_dir> [--keep]");
        std::process::exit(2);
    }
    let zip = PathBuf::from(&args[1]);
    let work = PathBuf::from(&args[2]);
    if !zip.is_file() {
        eprintln!("没有这个包：{}（先跑 LandcNote 的 tooling/pack-plugin.sh）", zip.display());
        std::process::exit(2);
    }
    let plugins = work.join("plugins");
    std::fs::create_dir_all(&plugins).expect("建 plugins 目录");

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
    // 装完的 manifest 是**包里那份**，不是我们手上这份 —— 读它才知道包里到底声明了什么。
    let manifest_text = std::fs::read_to_string(inst.dir.join("manifest.json")).unwrap_or_default();
    let manifest: Value = serde_json::from_str(&manifest_text).unwrap_or(Value::Null);
    step(
        "install",
        inst.id == "landc.note" && inst.binary.is_file() && manifest.get("id").and_then(|v| v.as_str()) == Some("landc.note"),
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

    // 3b. manifest 里声明的面板必须跟着包落地，路径与声明一致，且内容真的调了宿主桥。
    //     这条以前靠「打包时顺手塞了个 panel.html」通过 —— 现在读的是**包里那份
    //     manifest 声明的路径**，所以「声明了但没打进去」会在这里红。
    let panels = manifest.get("panels").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !panels.is_empty() {
        let mut ok = true;
        let mut detail = Vec::new();
        for p in &panels {
            let entry = p.get("entry").and_then(|v| v.as_str()).unwrap_or("");
            let path = inst.dir.join(entry);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let bridged = text.contains("plugin.invoke") && text.contains("note.list");
            ok = ok && path.is_file() && bridged;
            detail.push(json!({"id": p.get("id"), "entry": entry, "landed": path.is_file(), "calls": "plugin.invoke(note.list)"}));
        }
        step("ui.panel.shipped", ok, json!({"panels": detail}));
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
