//! 宿主核心的闭环测试：Rust 当宿主、真 cdylib 当插件。
//!
//! 这里验的不是「代码能编」，是 ABI 的三条实际通道：
//!   1. 宿主 → 插件（invoke + 缓冲区协议 + 扩容重试）
//!   2. 插件 → 宿主（host_call，ctx 原样传回）
//!   3. 异常回传（BAD_ENVELOPE / EMPTY_RESULT / NO_METHOD / DLOPEN_FAILED）

use host_core::plugin::{HostBridge, HostCallFn, HostErrorCode, PluginInstance};
use serde_json::json;
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static HOST_CALLS: AtomicUsize = AtomicUsize::new(0);
const SENTINEL: u64 = 0xC0FFEE_1234;

fn plugin_path() -> String {
    let name = format!(
        "{}minimal_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("debug")
        .join(name);
    p.to_string_lossy().into_owned()
}

unsafe fn write_out(out: *mut c_char, out_len: usize, s: &str) -> usize {
    let bytes = s.as_bytes();
    let need = bytes.len() + 1;
    if out.is_null() || out_len < need {
        return need;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
    *(out.add(bytes.len()) as *mut u8) = 0;
    need
}

/// 宿主侧实现。真实桌面宿主是 `host-tauri` 的 `host_call_trampoline`，
/// 移动端是 Dart 的 `NativeCallable` —— 三者形状完全相同。
unsafe extern "C" fn test_host_call(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    HOST_CALLS.fetch_add(1, Ordering::SeqCst);
    // ctx 必须原样回到宿主手里 —— 这是「插件不认识 ctx，只是搬运」的判据
    let sentinel = unsafe { *(ctx as *const u64) };
    let m = unsafe { std::ffi::CStr::from_ptr(method) }.to_string_lossy().into_owned();
    let p = if params.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(params) }.to_string_lossy().into_owned()
    };

    let reply = if m == "host.ping" {
        // 把看到的 ctx 与 params 一起回给插件，插件再原样放进信封 ——
        // 这样 Dart/Rust 宿主都能从最终结果里读出「反向调用确实走到了我这里」
        format!(r#"{{"pong":true,"ctxSentinel":{sentinel},"sawParams":{p}}}"#)
    } else {
        format!(r#"{{"error":"unknown method {m}"}}"#)
    };
    unsafe { write_out(out, out_len, &reply) }
}

fn load() -> (PluginInstance, *mut u64) {
    let sentinel = Box::into_raw(Box::new(SENTINEL));
    let bridge = HostBridge { ctx: sentinel as usize, call: test_host_call as HostCallFn };
    let p = PluginInstance::load(&plugin_path(), ".", "{}", bridge).expect("加载最小插件失败");
    (p, sentinel)
}

#[test]
fn loads_v3_and_round_trips_params() {
    let (mut p, sentinel) = load();
    assert_eq!(p.abi, 3, "最小插件导出 plugin_init_v3，应走 ABI v3");

    let env = p.invoke("echo", json!({"n": 42, "s": "中文"}));
    assert!(env.ok, "echo 应该成功: {:?}", env.error);
    let data = env.data.unwrap();
    assert_eq!(data["echo"]["n"], 42);
    assert_eq!(data["echo"]["s"], "中文");

    drop(p); // dispose 由 Drop 负责；先卸插件再还宿主哨兵
    unsafe { drop(Box::from_raw(sentinel)) };
}

#[test]
fn plugin_can_call_back_into_host_with_same_ctx() {
    HOST_CALLS.store(0, Ordering::SeqCst);
    let (mut p, sentinel) = load();

    let env = p.invoke("host.ping", json!({}));
    assert!(env.ok, "host.ping 应该成功: {:?}", env.error);
    let data = env.data.unwrap();
    assert_eq!(data["host"]["pong"], true, "宿主必须收到并要求 pong");
    assert_eq!(
        data["host"]["ctxSentinel"].as_u64().unwrap(),
        SENTINEL,
        "插件必须把宿主给的 ctx 原样传回（插件不该认识它）"
    );
    assert_eq!(data["host"]["sawParams"]["from"], "minimal-plugin");
    assert_eq!(HOST_CALLS.load(Ordering::SeqCst), 1, "反向调用应恰好发生一次");

    drop(p); // dispose 由 Drop 负责；先卸插件再还宿主哨兵
    unsafe { drop(Box::from_raw(sentinel)) };
}

#[test]
fn grows_buffer_on_retry() {
    let (mut p, sentinel) = load();
    // 插件返回 100 KB，超过初始 64 KiB → 走「不足则报需要多少、宿主扩容重试」
    let env = p.invoke("big", json!({}));
    assert!(env.ok, "big 应该成功: {:?}", env.error);
    let blob = env.data.unwrap()["blob"].as_str().unwrap().to_string();
    assert_eq!(blob.len(), 100_000, "扩容后必须拿到完整 payload");
    assert!(blob.bytes().all(|b| b == b'x'));
    drop(p); // dispose 由 Drop 负责；先卸插件再还宿主哨兵
    unsafe { drop(Box::from_raw(sentinel)) };
}

#[test]
fn surfaces_plugin_errors_instead_of_swallowing() {
    let (mut p, sentinel) = load();

    let bad = p.invoke("badjson", json!({}));
    assert!(!bad.ok);
    assert_eq!(bad.error.unwrap().code, "BAD_ENVELOPE");

    let empty = p.invoke("empty", json!({}));
    assert!(!empty.ok);
    assert_eq!(empty.error.unwrap().code, "EMPTY_RESULT");

    let unknown = p.invoke("no.such.method", json!({}));
    assert!(!unknown.ok);
    assert_eq!(unknown.error.unwrap().code, "NO_METHOD", "插件的错误码要原样上浮");

    drop(p); // dispose 由 Drop 负责；先卸插件再还宿主哨兵
    unsafe { drop(Box::from_raw(sentinel)) };
}

#[test]
fn reports_dlopen_failure_with_host_code() {
    let bridge = HostBridge { ctx: 0, call: test_host_call as HostCallFn };
    let err = PluginInstance::load("no/such/plugin.dll", ".", "{}", bridge).err().expect("应当失败");
    assert_eq!(err.code, HostErrorCode::DlopenFailed);
    assert_eq!(err.code.code(), 301);
}

#[test]
fn host_codes_are_stable_and_in_host_range() {
    let all = [
        HostErrorCode::DlopenFailed,
        HostErrorCode::MissingInit,
        HostErrorCode::MissingSymbol,
        HostErrorCode::InitFailed,
        HostErrorCode::BadCString,
        HostErrorCode::ResultTooLarge,
        HostErrorCode::UnstableSize,
        HostErrorCode::EmptyResult,
        HostErrorCode::BadUtf8,
        HostErrorCode::BadEnvelope,
    ];
    for c in all {
        assert!((300..400).contains(&c.code()), "{:?} 必须落在宿主段 3xx", c);
        assert!(!c.as_str().is_empty());
    }
    // 域内不重复：重复意味着「一个码两种含义」，调用方无法分支
    let mut codes: Vec<u32> = all.iter().map(|c| c.code()).collect();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), all.len(), "宿主错误码不许重复");
}

#[test]
fn rejects_embedded_nul_in_data_dir() {
    // data_dir 含 NUL 应报 305，而不是走到 dlopen 报 301
    let bridge = HostBridge { ctx: 0, call: test_host_call as HostCallFn };
    let err = PluginInstance::load(&plugin_path(), "bad\0dir", "{}", bridge).err().expect("应当失败");
    assert_eq!(err.code, HostErrorCode::BadCString);
}
