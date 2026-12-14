//! 产物形态探针：同一组业务步骤，两种**代码来源**。
//!
//! 三种产物（插件 zip / 独立桌面程序 / 独立程序 + 模块导出）要「用同一组断言验证」，
//! 而这组断言必须跑在**本来面目**上，不能为了好测就把形态拆掉：
//!
//! - `--e2e-installed <id>`：插件是装进来的 dll，走 dlopen；
//! - `--e2e-embedded`：插件代码链接在 exe 里，磁盘上没有它的二进制。
//! - `--e2e-embedded-exports`：**通用**版内嵌探针 —— 不认任何具体插件，
//!   只按内嵌 manifest 的 `exports` 逐条问「这个方法路由得到吗」。上一条的步骤表
//!   是 `note.*` 写死的（它要和 LandcNote 的 CLI 逐字比），换一个插件就没法用。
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

/// 面板入口是否真的落盘了 —— **按 manifest 声明判断，不写死文件名**。
///
/// 原来这里写的是 `webui/panel.html`。D124 把 LandcNote 的界面改成一份
/// `webui/index.html`（桌面端=插件端），写死的检查就会报「面板不存在」，
/// 而实际上面板好好的。探针是通用件（要验任意插件），所以改成读声明。
fn panel_entry_exists(pdir: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(pdir.join("manifest.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    v["panels"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|p| p["entry"].as_str())
        .map(|e| pdir.join(e).exists())
        .unwrap_or(false)
}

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
                "panel": panel_entry_exists(&pdir),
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

/// **通用**内嵌探针：不写死任何业务步骤，只认内嵌 manifest。
///
/// 判据只有两条，但必须成对出现，否则都可以被空实现骗过：
///
/// 1. **正对照**：manifest 里声明的每个 `exports[].name` 都路由得到 ——
///    插件若把方法表写错（改了名、少写一条），这里立刻红。
/// 2. **负对照**：一个没声明的方法名必须被拒（插件自己回 `NO_METHOD`）——
///    否则「全都路由得到」可能只是「宿主什么都接」。
///
/// 加上形态自身那条：磁盘上**不该**有这个插件的二进制（代码在 exe 里）。
pub fn run_exports(data_dir: &Path) -> bool {
    let mgr = PluginManager::headless(data_dir.to_path_buf());

    let list = crate::embedded_plugins::all();
    let Some(spec) = list.first() else {
        println!("[PROBE] 没有内嵌插件 —— 这个构建既没开 embed-external 也没开 embed-note");
        return false;
    };
    let id = match host_core::embedded::id_of(spec.manifest_json) {
        Ok(id) => id,
        Err(e) => {
            println!("[PROBE] 内嵌 manifest 取不出 id：{e}");
            return false;
        }
    };
    let manifest = match mgr.get_manifest(&id) {
        Ok(m) => m,
        Err(_) => {
            println!("[PROBE] 内嵌插件 {id} 的 manifest 取不到（资源没落到插件目录）");
            return false;
        }
    };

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
        "form.identity",
        json!({ "ok": !id.is_empty(), "data": { "id": id, "exports": manifest.exports.len() } }),
    );

    // 形态分界线：内嵌 = 代码在 exe 里，磁盘上不许有那个二进制。
    let pdir = mgr.plugin_dir(&id);
    let bin_rel = manifest
        .binary
        .get(host_core::manifest::current_platform())
        .cloned();
    let bin_present = bin_rel
        .as_ref()
        .map(|b| pdir.join(b).exists())
        .unwrap_or(false);
    step(
        "form.binary",
        json!({
            "ok": !bin_present,
            "data": { "binaryRel": bin_rel, "present": bin_present, "expected": false }
        }),
    );

    // 内嵌不是免检通道：授权闸门照走。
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

    let call = |m: &str, p: Value| serde_json::to_value(mgr.invoke(&id, m, p)).unwrap_or(Value::Null);

    // 正对照：声明过的每个方法都要路由得到。
    // 参数一律 null —— 通用探针不知道每个方法的参数形状；它问的是「在不在」，
    // 不是「业务对不对」（业务判据在插件自己那边，或专形态的探针里）。
    let mut any_ok = false;
    for e in manifest.exports.clone() {
        let v = call(&e.name, Value::Null);
        let rejected_as_unknown = v["error"]["code"].as_str() == Some("NO_METHOD");
        if v["ok"].as_bool() == Some(true) {
            any_ok = true;
        }
        step(
            &format!("export.{}", e.name),
            json!({
                "ok": !rejected_as_unknown,
                "data": { "rejectedAsUnknown": rejected_as_unknown, "result": v },
            }),
        );
    }

    // 「路由得到」不等于「插件真的跑了」：宿主自己的加载失败（`DLOPEN_FAILED` 等）
    // 同样不是 `NO_METHOD`。所以再加一条**必须有方法真的执行成功**。
    //
    // 这一条是变异撑起来的：用 `--features embed-external,mutant-dlopen`（把内嵌
    // 强制退回 dlopen、而磁盘上并没有 dll）重编，若这条不变红，就说明上面那组
    // 「全路由得到」只是在验宿主有没有接电话，没验电话那头有没有人。
    step(
        "form.executed",
        json!({
            "ok": any_ok,
            "data": { "anyExportRan": any_ok, "declared": manifest.exports.len() }
        }),
    );

    // 负对照：没声明的方法必须被拒。名字故意取得不可能撞上真实导出。
    let nope = call("__landc_definitely_not_a_method__", Value::Null);
    let unknown_rejected =
        nope["ok"].as_bool() == Some(false) && nope["error"]["code"].as_str() == Some("NO_METHOD");
    step(
        "export.unknown_rejected",
        json!({ "ok": unknown_rejected, "data": { "result": nope } }),
    );

    bad == 0
}
