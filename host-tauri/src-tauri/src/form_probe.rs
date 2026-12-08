//! 产物形态探针：同一组业务步骤，两种**代码来源**。
//!
//! 三种产物（插件 zip / 独立桌面程序 / 独立程序 + 模块导出）要「用同一组断言验证」，
//! 而这组断言必须跑在**本来面目**上，不能为了好测就把形态拆掉：
//!
//! - `--e2e-installed <id>`：插件是装进来的 dll，走 dlopen；
//! - `--e2e-embedded`：插件代码链接在 exe 里，磁盘上没有它的二进制。
//!
//! 两条路都经过宿主的授权闸门、`PluginLoader`、缓冲区协议与信封，**只有函数指针
//! 的来处不同**。所以两者的步骤流可以用同一个判据文件比
//! （`tooling/check-form-parity.py`）—— 那才是「同一组断言」，不是各写一套。
//!
//! 步骤名与 `LandcNote/rust/note-plugin/examples/standalone.rs` 逐字一致：
//! 那一个是第三种产物（rlib 编进普通 exe），比的就是这三份输出。
//!
//! 输出 JSONL。全部步骤符合预期时退出码 0。

use crate::manager::PluginManager;
use serde_json::{json, Value};
use std::path::Path;

/// 代码从哪儿来。形态自身的那几条判据跟着它走。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 用户装进来的包：目录里应该有 dll，加载走 dlopen
    Installed,
    /// 编译期内嵌：目录里**不该**有 dll
    Embedded,
}

/// 跑一遍。`plugin_id` 只在 Installed 时需要（Embedded 从内嵌表里取）。
pub fn run(origin: Origin, data_dir: &Path, plugin_id: Option<&str>) -> bool {
    // 验「装进来的 zip」时必须把内嵌表拿掉：内置优先是产品语义，否则同一 id 的
    // 安装品会被内嵌那份顶掉，验出来的就不是 dlopen 那条路。
    let mgr = match origin {
        Origin::Installed => PluginManager::headless_plain(data_dir.to_path_buf()),
        Origin::Embedded => PluginManager::headless(data_dir.to_path_buf()),
    };

    let (id, expected_binary) = match origin {
        Origin::Installed => {
            let Some(id) = plugin_id.map(str::to_string) else {
                println!("[PROBE] --e2e-installed 需要插件 id");
                return false;
            };
            if !mgr.is_installed(&id) {
                println!("[PROBE] 插件 {id} 没装在这个数据目录里：{}", data_dir.display());
                return false;
            }
            (id, true)
        }
        Origin::Embedded => {
            let list = crate::embedded_plugins::all();
            let Some(spec) = list.first() else {
                println!("[PROBE] 没有内嵌插件 —— 这个构建没开 embed-note");
                return false;
            };
            match host_core::embedded::id_of(spec.manifest_json) {
                Ok(id) => (id, false),
                Err(e) => {
                    println!("[PROBE] 内嵌 manifest 取不出 id：{e}");
                    return false;
                }
            }
        }
    };

    // 形态自身的判据：资源在不在、二进制该不该在。
    let pdir = mgr.plugin_dir(&id);
    let bin_rel = mgr.get_manifest(&id).ok().and_then(|m| {
        m.binary
            .get(host_core::manifest::current_platform())
            .cloned()
    });
    let bin_present = bin_rel
        .as_ref()
        .map(|b| pdir.join(b).exists())
        .unwrap_or(false);

    let mut bad = 0usize;
    let mut step = |name: &str, v: Value| {
        if v["ok"].as_bool() != Some(true) {
            bad += 1;
        }
        println!(
            "{}",
            json!({"step": name, "ok": v["ok"], "data": v["data"], "error": v["error"]})
        );
    };

    step(
        "form.resources",
        json!({
            "ok": pdir.join("manifest.json").exists(),
            "data": {
                "origin": match origin { Origin::Installed => "installed", Origin::Embedded => "embedded" },
                "pluginsDir": pdir.to_string_lossy(),
                "manifest": pdir.join("manifest.json").exists(),
                "panel": pdir.join("webui").join("panel.html").exists(),
            }
        }),
    );
    // 这一条是两种形态的**分界线**，也是「内嵌」这个名字的全部内容：
    // 装进来的必须有 dll；内嵌的不许有。
    step(
        "form.binary",
        json!({
            "ok": bin_present == expected_binary,
            "data": {
                "binaryRel": bin_rel,
                "present": bin_present,
                "expected": expected_binary,
            }
        }),
    );

    // 授权闸门：两种形态都要人同意过。内嵌不是免检通道。
    let consent_before = mgr.consent_of(&id).ok();
    step(
        "consent.needed",
        json!({
            "ok": matches!(consent_before, Some(host_core::grant::Consent::Needed { .. })),
            "data": { "state": format!("{consent_before:?}") }
        }),
    );
    match mgr.decide_consent(&id, true) {
        Ok(c) => step(
            "consent.granted",
            json!({ "ok": matches!(c, host_core::grant::Consent::Granted), "data": {} }),
        ),
        Err(e) => step(
            "consent.granted",
            json!({ "ok": false, "error": { "message": e.message } }),
        ),
    }

    // ---- 业务步骤：与 standalone 那一份**同名同序** ----
    let call = |m: &str, p: Value| {
        // 信封序列化成与 standalone 同形的 JSON：那边调的是裸 ABI，这边调的是宿主，
        // 输出必须是同一种形状，否则「同一组断言」比不了。
        serde_json::to_value(mgr.invoke(&id, m, p)).unwrap_or(Value::Null)
    };
    step("count.before", call("note.count", Value::Null));
    step(
        "add1",
        call("note.add", json!({"title":"宿主写的第一条","body":"正文"})),
    );
    step(
        "add2",
        call("note.add", json!({"title":"宿主写的第二条","body":"正文"})),
    );
    step("count.after", call("note.count", Value::Null));
    step("list", call("note.list", Value::Null));
    step("tasks.before", call("note.tasks", Value::Null));
    step("task.add", call("note.task.add", json!({"title":"宿主建的任务"})));
    step("tasks.after", call("note.tasks", Value::Null));
    step("search", call("note.search", json!({"query":"宿主写"})));
    // `unknown` 是唯一**预期失败**的步骤：它必须被以 NO_METHOD 拒掉，
    // 而不是「什么都没发生」。所以先取信封、判它确实被拒，再走统一打印。
    let nope = call("note.__nope__", Value::Null);
    let unknown_rejected = nope["ok"].as_bool() == Some(false)
        && nope["error"]["code"].as_str() == Some("NO_METHOD");
    step("unknown", nope);

    // 前面每一步都 ok（bad 只数到 unknown 这一条）+ unknown 确实被拒。
    bad == 1 && unknown_rejected
}
