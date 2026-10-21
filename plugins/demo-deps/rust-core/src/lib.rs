//! demo-deps 插件核心：演示插件依赖与跨插件调用。
//!
//! 依赖 landc.demo-echo，调其 echo 方法。
//! 调用路径：插件调 host_call("plugin.call", {id:"landc.demo-echo", method:"echo", params:{...}})
//! 宿主校验 permissions.plugin: ["landc.demo-echo"] 通过，路由到 demo-echo 的 plugin_invoke

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::raw::c_ulong;

/// host_call_fn C 函数签名（与宿主 host_api::HostCallFn 一致）
pub type HostCallFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize;

thread_local! {
    static STATE: RefCell<Option<State>> = RefCell::new(None);
}

static mut HOST_CTX: *mut c_void = std::ptr::null_mut();
static mut HOST_CALL: Option<HostCallFn> = None;
static mut HOST_CALL_ADDR: c_ulong = 0;

struct State {
    data_dir: String,
    config: serde_json::Value,
}

unsafe fn cstr<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() {
        ""
    } else {
        CStr::from_ptr(ptr).to_str().unwrap_or("")
    }
}

fn envelope_ok(data: serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "data": data }).to_string()
}

fn envelope_err(code: &str, message: &str) -> String {
    serde_json::json!({ "ok": false, "error": { "code": code, "message": message } }).to_string()
}

/// 调 host_call（缓冲区模式两段式）
fn host_call(method: &str, params: &str) -> Result<String, String> {
    let host_call_fn = unsafe { HOST_CALL };
    let ctx = unsafe { HOST_CTX };
    if host_call_fn.is_none() || ctx.is_null() {
        return Err("host_call 未初始化".into());
    }
    let call = unsafe { host_call_fn.unwrap() };
    let cm = CString::new(method).map_err(|_| "method 含 NUL".to_string())?;
    let cp = CString::new(params).map_err(|_| "params 含 NUL".to_string())?;
    let needed = unsafe { call(ctx, cm.as_ptr(), cp.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return Err("host_call 返回 0".into());
    }
    let mut buf = vec![0u8; needed];
    let written = unsafe {
        call(ctx, cm.as_ptr(), cp.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len())
    };
    if written > buf.len() {
        return Err(format!("host_call 缓冲区不足（需要 {written}）"));
    }
    let end = if written > 0 && buf[written - 1] == 0 { written - 1 } else { written };
    let s = std::str::from_utf8(&buf[..end]).map_err(|_| "host_call 非 UTF-8".to_string())?;
    Ok(s.to_string())
}

/// 跨插件调用 demo-echo 的 echo 方法
fn call_demo_echo_echo(message: &str) -> Result<serde_json::Value, String> {
    // 构造 plugin.call 参数
    let params = serde_json::json!({
        "id": "landc.demo-echo",
        "method": "echo",
        "params": { "message": message }
    }).to_string();
    let result_str = host_call("plugin.call", &params)?;
    let env: serde_json::Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("解析 host_call 返回 JSON 失败: {e}"))?;
    let ok = env.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        let err_msg = env.get("error").and_then(|e| e.get("message")).and_then(|v| v.as_str()).unwrap_or("unknown");
        return Err(format!("demo-echo 返回错误: {err_msg}"));
    }
    Ok(env.get("data").cloned().unwrap_or(serde_json::Value::Null))
}

fn route(method: &str, params: &str) -> String {
    let params: serde_json::Value = serde_json::from_str(params).unwrap_or(serde_json::Value::Null);

    match method {
        "hostInfo" => {
            let (data_dir, config) = STATE.with(|s| match s.borrow().as_ref() {
                Some(st) => (st.data_dir.clone(), st.config.clone()),
                None => (String::new(), serde_json::Value::Null),
            });
            envelope_ok(serde_json::json!({
                "plugin": "demo-deps",
                "version": env!("CARGO_PKG_VERSION"),
                "abi": 3,
                "hostCallReady": unsafe { HOST_CALL_ADDR != 0 },
                "dataDir": data_dir,
                "config": config,
                "dependsOn": ["landc.demo-echo"],
            }))
        }

        // 演示：调用 demo-echo 的 echo 方法
        "callEcho" => {
            let message = params.get("message").and_then(|v| v.as_str()).unwrap_or("hello from demo-deps");
            match call_demo_echo_echo(message) {
                Ok(data) => envelope_ok(serde_json::json!({
                    "sent": message,
                    "received": data,
                })),
                Err(e) => envelope_err("CROSS_PLUGIN_FAILED", &format!("调用 demo-echo.echo 失败: {e}")),
            }
        }

        // 演示：调用 demo-echo 的 add 方法
        "callAdd" => {
            let a = params.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let b = params.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let params_for_call = serde_json::json!({ "a": a, "b": b }).to_string();
            let cross_params = serde_json::json!({
                "id": "landc.demo-echo",
                "method": "add",
                "params": serde_json::from_str::<serde_json::Value>(&params_for_call).unwrap_or(serde_json::Value::Null),
            }).to_string();
            match host_call("plugin.call", &cross_params) {
                Ok(s) => {
                    let env: serde_json::Value = serde_json::from_str(&s).unwrap_or_default();
                    let ok = env.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    if ok {
                        envelope_ok(serde_json::json!({
                            "a": a, "b": b,
                            "echoResult": env.get("data").cloned().unwrap_or(serde_json::Value::Null),
                        }))
                    } else {
                        envelope_err("CROSS_PLUGIN_ERROR", "demo-echo.add 返回错误")
                    }
                }
                Err(e) => envelope_err("HOST_CALL_FAILED", &format!("plugin.call 失败: {e}")),
            }
        }

        _ => envelope_err("METHOD_NOT_FOUND", &format!("未知方法: {method}")),
    }
}

// ---------- C ABI 导出 ----------

#[no_mangle]
pub extern "C" fn plugin_init(data_dir: *const c_char, config_json: *const c_char) -> c_int {
    let data_dir = unsafe { cstr(data_dir) }.to_string();
    let config = serde_json::from_str(unsafe { cstr(config_json) }).unwrap_or(serde_json::Value::Null);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State { data_dir, config });
    });
    0
}

#[no_mangle]
pub extern "C" fn plugin_init_v3(
    ctx: *mut c_void,
    host_call: HostCallFn,
    data_dir: *const c_char,
    config_json: *const c_char,
) -> c_int {
    unsafe {
        HOST_CTX = ctx;
        HOST_CALL = Some(host_call);
        HOST_CALL_ADDR = host_call as c_ulong;
    }
    plugin_init(data_dir, config_json)
}

#[no_mangle]
pub extern "C" fn plugin_invoke(
    method: *const c_char,
    params_json: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let method = unsafe { cstr(method) };
    let params = unsafe { cstr(params_json) };
    let result = route(method, params);
    let bytes = result.as_bytes();
    let needed = bytes.len() + 1;
    if out.is_null() || out_len < needed {
        return needed;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    needed
}

#[no_mangle]
pub extern "C" fn plugin_dispose() -> c_int {
    STATE.with(|s| *s.borrow_mut() = None);
    0
}
