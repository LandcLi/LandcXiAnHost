//! `host_core::hostcall::KvHost` 的契约。
//!
//! `kv` 原来是桌面独有的（还带一个进程内缓存），移动端没有 —— 插件「存点
//! 配置」这件事在手机上不可能。搬进 core 之后两端同一份，也就没有了
//! 「两份缓存谁先写」的问题。

use host_core::hostcall::KvHost;
use serde_json::json;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("xh-kvhost-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("建临时目录");
    d
}

fn val(r: Option<Result<serde_json::Value, host_core::hostcall::HostCallError>>) -> serde_json::Value {
    match r {
        Some(Ok(v)) => v,
        Some(Err(e)) => panic!("本该成功，实际 {}: {}", e.code, e.message),
        None => panic!("dispatch 说这不是 kv 的方法"),
    }
}

#[test]
fn set_then_get_roundtrip_and_file_is_valid_json() {
    let d = tmp("roundtrip");
    let kv = KvHost::new(&d);

    val(kv.dispatch("kv", "set", &json!({"key": "theme", "value": "dark"})));
    let got = val(kv.dispatch("kv", "get", &json!({"key": "theme"})));
    assert_eq!(got["value"], "dark");

    // 正对照：确实是落盘了，不是活在内存里
    let text = std::fs::read_to_string(d.join("kv.json")).expect("kv.json 该存在");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("必须是合法 JSON");
    assert_eq!(parsed["theme"], "dark");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn new_instance_sees_old_value() {
    // 这条钉的是「不是靠进程内缓存活着的」：换一个 KvHost 就相当于重启宿主。
    let d = tmp("persist");
    val(KvHost::new(&d).dispatch("kv", "set", &json!({"key": "n", "value": 1})));
    let got = val(KvHost::new(&d).dispatch("kv", "get", &json!({"key": "n"})));
    assert_eq!(got["value"], 1, "重启之后值没了");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn missing_key_returns_null() {
    let d = tmp("missing");
    let got = val(KvHost::new(&d).dispatch("kv", "get", &json!({"key": "nope"})));
    assert!(got["value"].is_null(), "{got}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn delete_第一次_true_第二次_false() {
    let d = tmp("delete");
    let kv = KvHost::new(&d);
    val(kv.dispatch("kv", "set", &json!({"key": "k", "value": true})));
    assert_eq!(val(kv.dispatch("kv", "delete", &json!({"key": "k"})))["deleted"], true);
    // 再删一次：没删掉东西就得说没删掉，不能一律回 true
    assert_eq!(val(kv.dispatch("kv", "delete", &json!({"key": "k"})))["deleted"], false);
    assert!(val(kv.dispatch("kv", "get", &json!({"key": "k"})))["value"].is_null());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn corrupt_file_reads_as_empty_and_can_be_rewritten() {
    let d = tmp("corrupt");
    std::fs::write(d.join("kv.json"), b"{ this is not json").unwrap();
    let kv = KvHost::new(&d);
    // 坏文件不该让插件的调用直接炸
    let got = val(kv.dispatch("kv", "get", &json!({"key": "a"})));
    assert!(got["value"].is_null());
    // 写一次就恢复正常结构（旧内容丢了 —— 这是明说的取舍，不是无损）
    val(kv.dispatch("kv", "set", &json!({"key": "a", "value": "ok"})));
    let text = std::fs::read_to_string(d.join("kv.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("该被覆盖成合法 JSON");
    assert_eq!(parsed["a"], "ok");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn empty_key_is_rejected_on_write_paths() {
    // 空 key 会在 kv.json 里造一个 `"": ...` 的条目，读的时候又永远命中不了
    // 任何正常 key —— 属于「静默写坏数据」，写路径上直接拒。
    let d = tmp("emptykey");
    let kv = KvHost::new(&d);
    match kv.dispatch("kv", "set", &json!({"key": "", "value": 1})) {
        Some(Err(e)) => assert_eq!(e.code, "BAD_PARAMS"),
        other => panic!("空 key 该被拒: {other:?}"),
    }
    match kv.dispatch("kv", "delete", &json!({"key": ""})) {
        Some(Err(e)) => assert_eq!(e.code, "BAD_PARAMS"),
        other => panic!("空 key 该被拒: {other:?}"),
    }
    // 正对照：非空 key 照常能写
    val(kv.dispatch("kv", "set", &json!({"key": "k", "value": 1})));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn missing_key_vs_unknown_op() {
    let d = tmp("params");
    let kv = KvHost::new(&d);
    match kv.dispatch("kv", "get", &json!({})) {
        Some(Err(e)) => assert_eq!(e.code, "BAD_PARAMS"),
        other => panic!("本该 BAD_PARAMS: {other:?}"),
    }
    match kv.dispatch("kv", "flush", &json!({"key": "a"})) {
        Some(Err(e)) => assert_eq!(e.code, "UNKNOWN_OP"),
        other => panic!("本该 UNKNOWN_OP: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn non_kv_methods_are_left_to_the_caller() {
    let d = tmp("notmine");
    let kv = KvHost::new(&d);
    assert!(kv.dispatch("fs", "read", &json!({"path": "a"})).is_none());
    assert!(kv.dispatch("kv", "get", &json!({"key": "a"})).is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// kv 的落盘同样走 `kit-store`：第二次写要留单代备份。
///
/// 这一段原先自己实现 tmp+rename（注释还写着「下次读会静默回落到空对象」）。
/// 换成 kit 之后多了 fsync 与备份 —— 用一个可观察的副作用把它钉住。
#[test]
fn kv_save_leaves_backup() {
    let d = tmp("backup");
    let kv = KvHost::new(&d);
    val(kv.dispatch("kv", "set", &json!({"key": "a", "value": 1})));
    assert!(!d.join("kv.json.bak").exists(), "第一次不该有备份");

    val(kv.dispatch("kv", "set", &json!({"key": "b", "value": 2})));
    assert!(d.join("kv.json.bak").exists(), "第二次必须留单代备份");

    let bak = std::fs::read_to_string(d.join("kv.json.bak")).expect("读备份");
    assert!(bak.contains("\"a\""), "备份应当是上一版（含 a）");
    assert_eq!(val(kv.dispatch("kv", "get", &json!({"key": "b"})))["value"], 2);
    let _ = std::fs::remove_dir_all(&d);
}

/// D144：`kv.set` 带 `base` → 三向合并（base=上次读到的值），不是整体覆盖。
#[test]
fn set_with_base_three_way_merges_instead_of_clobbering() {
    let d = tmp("kv-merge");
    let kv = KvHost::new(&d);
    val(kv.dispatch("kv", "set", &json!({"key": "cfg", "value": {"a": 1, "b": 2}})));
    let base = json!({"a": 1, "b": 2});
    // 另一端先改了 a
    val(kv.dispatch("kv", "set", &json!({"key": "cfg", "value": {"a": 10, "b": 2}})));
    // 我基于旧值改 b（a 没动）：不带 base 会把 a 改回 1；带 base 应合并两边的改
    let r = val(kv.dispatch(
        "kv",
        "set",
        &json!({"key": "cfg", "value": {"a": 1, "b": 20}, "base": base}),
    ));
    assert_eq!(r["merged"], true, "带 base 应走合并分支：{r}");
    let got = val(kv.dispatch("kv", "get", &json!({"key": "cfg"})));
    assert_eq!(got["value"]["a"], 10, "对方的改要保留：{got}");
    assert_eq!(got["value"]["b"], 20, "我的改要生效：{got}");
    let _ = std::fs::remove_dir_all(&d);
}
