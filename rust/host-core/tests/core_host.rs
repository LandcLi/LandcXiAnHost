//! `core.*` 三个只读方法。
//!
//! 它们「不需要声明权限」（`ALWAYS_ALLOWED`）—— 但**不需要权限不等于有人实现**：
//! 桌面壳的分派里原来没有 `core` 这一支，`core.ping` 过得了闸门、却落到
//! `UNKNOWN_NS`。而 e2e 只断言了外层 `ok=true`（插件把宿主回复塞进 `data.host`，
//! 外层永远成功），所以一直是绿的。

use host_core::hostcall::LocalHosts;
use serde_json::json;

fn ok(r: Option<Result<serde_json::Value, host_core::hostcall::HostCallError>>) -> serde_json::Value {
    match r {
        Some(Ok(v)) => v,
        Some(Err(e)) => panic!("本该成功，实际 {}: {}", e.code, e.message),
        None => panic!("dispatch 说这不是它能处理的命名空间"),
    }
}

#[test]
fn ping_returns_pong_with_host_label() {
    let h = LocalHosts::new(std::env::temp_dir(), "tauri");
    let r = ok(h.dispatch("core", "ping", &json!({})));
    assert_eq!(r["pong"], true);
    assert_eq!(r["host"], "tauri", "宿主标识该原样带出来");
}

#[test]
fn version_reports_core_and_host() {
    let h = LocalHosts::new(std::env::temp_dir(), "flutter");
    let r = ok(h.dispatch("core", "version", &json!({})));
    assert!(r["core"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
    assert_eq!(r["host"], "flutter");
}

#[test]
fn log_acks_without_pretending() {
    let h = LocalHosts::new(std::env::temp_dir(), "tauri");
    let r = ok(h.dispatch("core", "log", &json!({"level": "info", "msg": "hi"})));
    // core 里没有落盘通道；回「收到」而不是「失败」—— 日志没落地是宿主的事。
    assert_eq!(r["logged"], true);
}

#[test]
fn unknown_core_op_has_distinct_code() {
    let h = LocalHosts::new(std::env::temp_dir(), "tauri");
    match h.dispatch("core", "reboot", &json!({})) {
        Some(Err(e)) => assert_eq!(e.code, "UNKNOWN_OP"),
        other => panic!("本该 UNKNOWN_OP: {other:?}"),
    }
}

#[test]
fn core_is_not_swallowed_by_fs_or_kv() {
    // LocalHosts 里三个分派是顺序试的：core 必须自己接住，别落到 fs/kv 的
    // `UNKNOWN_OP`（那样错误码是对的、语义是错的：看起来像「这个 fs 操作不存在」）。
    let h = LocalHosts::new(std::env::temp_dir(), "tauri");
    let r = ok(h.dispatch("core", "ping", &json!({})));
    assert_eq!(r["pong"], true);
    // 反方向：core 不接 fs/kv 的活
    assert!(ok(h.dispatch("kv", "get", &json!({"key": "x"})))["value"].is_null());
}
