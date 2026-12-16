//! 用宿主的加载器驱动 `note_plugin`，把结果打成 JSON。
//!
//! 它是「同一组步骤跑两遍」里的**宿主那一遍**：脚本
//! `tooling/equiv-note-plugin.sh` 会用同样的步骤再跑一遍 `note-ctl`，然后比较
//! 归一化之后的输出。为什么不是「读两份断言」：等价要证的是**同一份数据被两个
//! 入口操作出同样的结果**，而不是「两边各自的自测都绿」。
//!
//! 用法：`cargo run --example note_plugin_probe -- <dll> <data_dir>`
//!
//! 输出：一行一个步骤的 JSON（`{"step":..,"ok":..,"data":..}`），由脚本归一化。
//!
//! 这个 example 刻意**不放进测试**：它需要另一个仓库的产物（`note_plugin.dll`），
//! 而 CI 上那个产物要单独编 —— 放进 `cargo test` 会让「没编就红」变成常态，
//! 于是大家会习惯性忽略它。

use host_core::plugin::{HostBridge, PluginInstance};
use serde_json::{json, Value};

/// 这个探针不反向调宿主（Note 的读写在本地库上完成），所以 bridge 是空实现。
/// 但**必须给一个**：`plugin_init_v3` 的契约要求注入，给 null 是违约。
unsafe extern "C" fn no_bridge(
    _ctx: *mut std::os::raw::c_void,
    _method: *const std::os::raw::c_char,
    _params: *const std::os::raw::c_char,
    _out: *mut std::os::raw::c_char,
    _out_len: usize,
) -> usize {
    0
}

fn emit(step: &str, env: host_core::plugin::InvokeEnvelope) {
    let line = json!({
        "step": step,
        "ok": env.ok,
        "data": env.data,
        "error": env.error.map(|e| json!({"code": e.code})),
    });
    println!("{}", line);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("用法: note_plugin_probe <dll> <data_dir>");
        std::process::exit(2);
    }
    let dll = &args[1];
    let data_dir = &args[2];

    let bridge = HostBridge {
        ctx: 0,
        call: no_bridge,
    };
    let mut p = match PluginInstance::load(dll, data_dir, "{}", bridge) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("加载失败：{} {}", e.code.as_str(), e.message);
            std::process::exit(3);
        }
    };

    // 步骤与脚本里 note-ctl 那一遍**逐条对应**。顺序也是判据的一部分：
    // 先读空库、再写、再读 —— 只验「写完能读」的话，一个「永远返回空」的实现
    // 在第一次读时也能过。
    emit("count.before", p.invoke("note.count", Value::Null));
    emit(
        "add.1",
        p.invoke("note.add", json!({"title":"第一条","body":"甲"})),
    );
    emit(
        "add.2",
        p.invoke("note.add", json!({"title":"第二条","body":"乙"})),
    );
    emit("count.after", p.invoke("note.count", Value::Null));
    emit("list", p.invoke("note.list", Value::Null));
    emit("search", p.invoke("note.search", json!({"query":"条"})));
    // 任务：先读空、写一条、再读 —— 同样的「先证空再证非空」形状，
    // 否则一个「永远返回空列表」的实现也能过。
    emit("tasks.before", p.invoke("note.tasks", Value::Null));
    emit(
        "task.add",
        p.invoke("note.task.add", json!({"title":"差分待办"})),
    );
    emit("tasks.after", p.invoke("note.tasks", Value::Null));
    emit("unknown", p.invoke("note.nope", Value::Null));

    // 显式 dispose：验证「宿主能干净地卸掉一个真业务插件」。
    // 它没有返回值（内部幂等，Drop 里也会兜底），所以这一步只记录「调用过」。
    p.dispose();
    println!("{}", json!({"step": "dispose", "ok": true, "data": null}));
}
