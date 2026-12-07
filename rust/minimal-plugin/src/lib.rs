//! 最小 ABI v3 插件 —— 只做「能被加载、能回信封、能反向调宿主」这三件事。
//!
//! 它是宿主侧的测试夹具，不是任何业务插件。刻意不引入 serde：
//! 插件自带依赖是 ABI v2.1 的语义，但一个 300 行的夹具没必要拖一个 JSON 库，
//! 手写拼接反而让「信封长什么样」在插件侧也是透明的。

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Mutex;

type HostCallFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize;

/// 插件进程内只有一份 bridge。真实插件也该是单实例（ABI 没有多实例语义）。
static BRIDGE: Mutex<Option<(usize, HostCallFn)>> = Mutex::new(None);

/// 按协议写缓冲：够就写 + NUL + 返回含 NUL 的字节数；不够就只返回所需字节数。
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

fn call_host(method: &str, params: &str) -> String {
    let bridge = match BRIDGE.lock() {
        Ok(g) => *g,
        Err(_) => None,
    };
    let (ctx, call) = match bridge {
        Some(v) => v,
        None => return "null".to_string(),
    };
    let m = match CString::new(method) {
        Ok(c) => c,
        Err(_) => return "null".to_string(),
    };
    let p = match CString::new(params) {
        Ok(c) => c,
        Err(_) => return "null".to_string(),
    };
    let mut buf = vec![0u8; 8192];
    let n = unsafe {
        call(
            ctx as *mut c_void,
            m.as_ptr(),
            p.as_ptr(),
            buf.as_mut_ptr() as *mut c_char,
            buf.len(),
        )
    };
    // 宿主返回「需要更多空间」或什么都没写 → 插件侧不做扩容，如实报 null
    if n == 0 || n > buf.len() {
        return "null".to_string();
    }
    let end = if buf[n - 1] == 0 { n - 1 } else { n };
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

#[no_mangle]
pub extern "C" fn plugin_init_v3(
    ctx: *mut c_void,
    host_call: HostCallFn,
    _data_dir: *const c_char,
    _config_json: *const c_char,
) -> c_int {
    if let Ok(mut g) = BRIDGE.lock() {
        *g = Some((ctx as usize, host_call));
    }
    0
}

#[no_mangle]
pub extern "C" fn plugin_invoke(
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let method = if method.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(method) }.to_string_lossy().into_owned()
    };
    let params = if params.is_null() {
        "null".to_string()
    } else {
        let s = unsafe { std::ffi::CStr::from_ptr(params) }.to_string_lossy().into_owned();
        if s.is_empty() { "null".to_string() } else { s }
    };

    let reply = match method.as_str() {
        // 原样回显参数：验「参数真的从宿主走到了插件」
        "echo" => format!(r#"{{"ok":true,"data":{{"echo":{params}}}}}"#),
        // 反向调宿主，把宿主回的东西塞进 data：验 ABI v3 的那条反向通道。
        // `core.ping` 是无需声明权限的只读方法 —— 用 `host.ping` 会撞上闸门的
        // 「未知命名空间」，那条断言就变成在验「拒绝路径」而不是「通道通」。
        "ping" => {
            let host = call_host("core.ping", r#"{"from":"minimal-plugin"}"#);
            format!(r#"{{"ok":true,"data":{{"host":{host}}}}}"#)
        }
        // `relay:fs.read` → 以原样参数反向调 `fs.read`。
        // 用来验权限闸门：同一份插件代码，换个方法名，宿主的判定就该跟着变。
        // 不解析 JSON（夹具刻意不带 serde），方法名与参数都原样透传。
        m if m.starts_with("relay:") => {
            let host = call_host(&m["relay:".len()..], &params);
            format!(r#"{{"ok":true,"data":{{"host":{host}}}}}"#)
        }
        // 超过宿主的初始 64 KiB 缓冲：验扩容重试协议
        "big" => {
            let payload = "x".repeat(100_000);
            format!(r#"{{"ok":true,"data":{{"blob":"{payload}"}}}}"#)
        }
        // 非法 JSON：验宿主 BAD_ENVELOPE
        "badjson" => "this is not json".to_string(),
        // 什么都不写：验宿主 EMPTY_RESULT（0 是合法的「写 0 字节」）
        "empty" => return 0,
        other => format!(
            r#"{{"ok":false,"error":{{"code":"NO_METHOD","message":"未知方法: {other}"}}}}"#
        ),
    };

    unsafe { write_out(out, out_len, &reply) }
}

#[no_mangle]
pub extern "C" fn plugin_dispose() -> c_int {
    if let Ok(mut g) = BRIDGE.lock() {
        *g = None;
    }
    0
}
