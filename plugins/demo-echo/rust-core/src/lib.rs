//! demo-echo 插件核心：统一 C ABI 的参考实现。
//!
//! 契约（v3，向后兼容 v2.1）：
//! ABI v3:
//!   int plugin_init_v3(void *ctx, host_call_fn host_call,
//!                      const char *data_dir, const char *config_json)
//!   插件可调 host_call(ctx, method, params, out, out_len) 反向请求宿主资源
//!   （DB/FS/HTTP/Clipboard/Notify/KV），宿主做权限管控。
//! ABI v2.1（保留兼容）:
//!   int plugin_init(const char *data_dir, const char *config_json)
//!
//! invoke 共用（缓冲区模式）：
//!   size_t plugin_invoke(method, params_json, out, out_len) -> usize
//!   - 缓冲区足够 → 写入 JSON 信封（UTF-8 + NUL），返回写入字节数（含 NUL）
//!   - 缓冲区不足 → 不写入，返回所需字节数（含 NUL），宿主扩容后重试
//!
//! 响应信封：{"ok":true,"data":...} / {"ok":false,"error":{"code":"...","message":"..."}}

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
    /// 插件运行时状态：data_dir + config。所有 invoke 调用与 init 在同一线程
    /// （宿主 Bridge 在主线程串行调用，满足该约束）。
    static STATE: RefCell<Option<State>> = RefCell::new(None);
}

/// ABI v3：宿主上下文（opaque ptr）+ host_call 函数指针
/// 用 static mut 是因为 host_call 可能被任意线程调用（虽然 demo-echo 只在
/// invoke 同步路径调，单线程；多线程并发场景由具体插件自己加锁）
static mut HOST_CTX: *mut c_void = std::ptr::null_mut();
static mut HOST_CALL: Option<HostCallFn> = None;
static mut HOST_CALL_ADDR: c_ulong = 0;

struct State {
    data_dir: String,
    config: serde_json::Value,
    invoke_count: u64,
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

/// 插件调宿主的包装函数：缓冲区模式（两段式调用）
/// 返回 Ok(json_string) 或 Err(error_string)
fn host_call(method: &str, params: &str) -> Result<String, String> {
    let host_call_fn = unsafe { HOST_CALL };
    let ctx = unsafe { HOST_CTX };
    if host_call_fn.is_none() || ctx.is_null() {
        return Err("host_call 未初始化（插件以 ABI v2 加载，无 host_call 能力）".into());
    }
    let call = unsafe { host_call_fn.unwrap() };

    let cm = CString::new(method).map_err(|_| "method 含 NUL".to_string())?;
    let cp = CString::new(params).map_err(|_| "params 含 NUL".to_string())?;

    // 探长度
    let needed = unsafe { call(ctx, cm.as_ptr(), cp.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return Err("host_call 返回 0（空结果）".into());
    }
    let mut buf = vec![0u8; needed];
    let written = unsafe {
        call(ctx, cm.as_ptr(), cp.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len())
    };
    if written > buf.len() {
        return Err(format!("host_call 缓冲区不足（需要 {written}）"));
    }
    // 去 NUL
    let end = if written > 0 && buf[written - 1] == 0 { written - 1 } else { written };
    let s = std::str::from_utf8(&buf[..end]).map_err(|_| "host_call 非 UTF-8".to_string())?;
    Ok(s.to_string())
}

/// 方法路由：宿主完全不知道插件有哪些方法，路由全部在这里完成。
fn route(method: &str, params: &str) -> String {
    let params: serde_json::Value = serde_json::from_str(params)
        .unwrap_or(serde_json::Value::Null);

    match method {
        "echo" => envelope_ok(serde_json::json!({
            "echo": params,
            "serverTimeMs": 0,
        })),

        "hostInfo" => {
            let (data_dir, config, invoke_count) = STATE.with(|s| match s.borrow().as_ref() {
                Some(st) => (st.data_dir.clone(), st.config.clone(), st.invoke_count),
                None => (String::new(), serde_json::Value::Null, 0u64),
            });
            let host_call_ready = unsafe { HOST_CALL_ADDR != 0 };
            envelope_ok(serde_json::json!({
                "plugin": "demo-echo",
                "version": env!("CARGO_PKG_VERSION"),
                "abi": 3,
                "hostCallReady": host_call_ready,
                "dataDir": data_dir,
                "config": config,
                "invokeCount": invoke_count,
            }))
        }

        "add" => {
            let a = params.get("a").and_then(|v| v.as_f64());
            let b = params.get("b").and_then(|v| v.as_f64());
            match (a, b) {
                (Some(a), Some(b)) => envelope_ok(serde_json::json!({ "sum": a + b })),
                _ => envelope_err("BAD_PARAMS", "需要数字参数 a 和 b"),
            }
        }

        // ABI v3 验证方法：调 host_call("kv.set") + host_call("kv.get") 验证反向链路通
        "kv.test" => {
            let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("demo");
            let value = params.get("value").and_then(|v| v.as_str()).unwrap_or("hello-from-plugin");

            // kv.set
            let set_params = serde_json::json!({ "key": key, "value": value }).to_string();
            let set_result = match host_call("kv.set", &set_params) {
                Ok(s) => s,
                Err(e) => return envelope_err("HOST_CALL_FAILED", &format!("kv.set 失败: {e}")),
            };

            // kv.get
            let get_params = serde_json::json!({ "key": key }).to_string();
            let get_result = match host_call("kv.get", &get_params) {
                Ok(s) => s,
                Err(e) => return envelope_err("HOST_CALL_FAILED", &format!("kv.get 失败: {e}")),
            };

            // 解析 get 结果，校验值回读正确
            let get_env: serde_json::Value = serde_json::from_str(&get_result).unwrap_or_default();
            let got = get_env
                .get("data")
                .and_then(|d| d.get("value"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let value_matches = got == value;

            envelope_ok(serde_json::json!({
                "setResult": set_result,
                "getResult": get_result,
                "valueMatches": value_matches,
                "expected": value,
                "got": got,
            }))
        }

        // ABI v3 验证方法：调 host_call("clipboard.read") 验证宿主能力可达
        "clipboard.ping" => {
            match host_call("clipboard.read", "{}") {
                Ok(s) => envelope_ok(serde_json::json!({
                    "hostCallOk": true,
                    "clipboardContent": s,
                })),
                Err(e) => envelope_err("HOST_CALL_FAILED", &format!("clipboard.read 失败: {e}")),
            }
        }

        "fail" => {
            let msg = params
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("演示错误");
            envelope_err("DEMO_ERROR", msg)
        }

        // 工具栏按钮点击响应：返回当前调用计数 + 演示 host_call 链路
        "toolbarClick" => {
            let invoke_count = STATE.with(|s| match s.borrow().as_ref() {
                Some(st) => st.invoke_count,
                None => 0u64,
            });
            // 顺便读取系统剪贴板内容演示宿主能力可达
            let clipboard_text = match host_call("clipboard.read", "{}") {
                Ok(s) => s,
                Err(_) => String::new(),
            };
            envelope_ok(serde_json::json!({
                "clicked": true,
                "buttonId": params.get("buttonId").and_then(|v| v.as_str()).unwrap_or(""),
                "source": params.get("source").and_then(|v| v.as_str()).unwrap_or(""),
                "invokeCount": invoke_count,
                "clipboard": clipboard_text,
            }))
        }

        _ => envelope_err("METHOD_NOT_FOUND", &format!("未知方法: {method}")),
    }
}

// ---------- C ABI 导出 ----------

/// ABI v2.1 入口（保留兼容；不带 host_call）
#[no_mangle]
pub extern "C" fn plugin_init(data_dir: *const c_char, config_json: *const c_char) -> c_int {
    let data_dir = unsafe { cstr(data_dir) }.to_string();
    let config = serde_json::from_str(unsafe { cstr(config_json) }).unwrap_or(serde_json::Value::Null);
    STATE.with(|s| {
        *s.borrow_mut() = Some(State { data_dir, config, invoke_count: 0 });
    });
    0
}

/// ABI v3 入口：接收 ctx + host_call_fn，调旧 init 设置 state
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
    // 复用 v2 init 逻辑设置 state
    plugin_init(data_dir, config_json);

    // UI 扩展点演示：注册一个顶部工具栏按钮
    // 点击会调插件 toolbarClick 方法（返回 ok + 当前 invoke_count）
    register_toolbar_button();

    0
}

/// 在宿主顶部工具栏注册一个按钮「⚡ echo 测试」
fn register_toolbar_button() {
    let params = serde_json::json!({
        "id": "btn-echo",
        "label": "echo 测试",
        "icon": "$(plug)",
        "tooltip": "点击触发 demo-echo.toolbarClick（演示工具栏 UI 扩展点）",
        "command": "toolbarClick",
        "alignment": "left",
        "priority": 5,
        "visible": true
    }).to_string();
    match host_call("ui.toolbar.addButton", &params) {
        Ok(_) => eprintln!("[demo-echo] 工具栏按钮已注册：btn-echo"),
        Err(e) => eprintln!("[demo-echo] 注册工具栏按钮失败: {e}"),
    }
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
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.invoke_count += 1;
        }
    });

    // 含结尾 NUL 的完整字节数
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
    // 不清 HOST_CTX/HOST_CALL（v3 由 loader 释放 ctx，这里只清插件自己的状态）
    0
}
