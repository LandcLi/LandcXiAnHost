//! 权限探针 —— 一个「故意没有权限」的插件，用来证明闸门对真实插件生效。
//!
//! # 它要回答的问题
//!
//! `db` / `http` / `clipboard` / `notify` 这四个命名空间，宿主都实现了，但此前
//! **没有任何真实插件碰过它们** —— 「实现了」和「用起来是对的」是两件事。
//! 单元测试能验 `perm::check` 这个函数，验不了「插件真的调过来时，闸门会不会挡住」。
//!
//! # 它怎么证明
//!
//! manifest 里只声明 `fs: ["own"]`，然后依次去调六样东西：
//!
//! | 方法 | 期望 |
//! |---|---|
//! | `fs.write` / `fs.read` | 通（`fs:own` 覆盖它自己的数据目录） |
//! | `db.query` / `http.get` / `clipboard.read` / `notify.create` | **被拒**（没声明） |
//!
//! 输出一份逐项结果，谁来都能一眼看出闸门是「真的挡住了」还是「只是没实现所以报错」——
//! 这两者的错误码不同（`DENIED` vs `NOT_IMPLEMENTED`），混淆了就等于没验。
//!
//! # 它不做什么
//!
//! 不写业务、不做重试、不吞错误。它是一次性的证据。

use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Mutex;

use kit_plugin::abi::{write_out, HostCallFn, InvokeEnvelope};

struct Ctx {
    data_dir: String,
    bridge: (usize, HostCallFn),
}

static CTX: Mutex<Option<Ctx>> = Mutex::new(None);

fn to_json(env: InvokeEnvelope) -> String {
    serde_json::to_string(&env).unwrap_or_else(|_| {
        r#"{"ok":false,"error":{"code":"SERIALIZE","message":"信封序列化失败"}}"#.to_string()
    })
}

/// 反向调宿主。返回宿主给的信封（`{ok, data|error}`）。
///
/// 缓冲区给 16KB：`fs.read` 可能回一段不长不短的文本，4KB 容易截断；
/// 而截断会表现成「参数不对」之类的怪错误，最难查。
fn call_host(method: &str, params: serde_json::Value) -> serde_json::Value {
    let bridge = match CTX.lock() {
        Ok(g) => g.as_ref().map(|c| c.bridge),
        Err(_) => None,
    };
    let Some((ctx, f)) = bridge else {
        return serde_json::json!({
            "ok": false,
            "error": { "code": "NO_BRIDGE", "message": "没有拿到宿主给的 bridge" }
        });
    };

    let m = match std::ffi::CString::new(method) {
        Ok(v) => v,
        Err(_) => {
            return serde_json::json!({
                "ok": false,
                "error": { "code": "BAD_ARG", "message": "方法名里有 NUL" }
            })
        }
    };
    let p = match std::ffi::CString::new(
        serde_json::to_string(&params).unwrap_or_else(|_| "{}".to_string()),
    ) {
        Ok(v) => v,
        Err(_) => {
            return serde_json::json!({
                "ok": false,
                "error": { "code": "BAD_ARG", "message": "参数里有 NUL" }
            })
        }
    };

    let mut buf = vec![0u8; 16384];
    let n = unsafe {
        f(
            ctx as *mut c_void,
            m.as_ptr(),
            p.as_ptr(),
            buf.as_mut_ptr() as *mut c_char,
            buf.len(),
        )
    };
    if n == 0 {
        return serde_json::json!({
            "ok": false,
            "error": { "code": "EMPTY_REPLY", "message": "宿主没回内容" }
        });
    }
    // 与 write_out 的约定一致：返回值含结尾 NUL
    let end = if buf[n - 1] == 0 { n - 1 } else { n };
    serde_json::from_slice(&buf[..end]).unwrap_or_else(|e| {
        serde_json::json!({
            "ok": false,
            "error": { "code": "BAD_ENVELOPE", "message": format!("宿主回的不是合法信封: {e}") }
        })
    })
}

/// 把一次调用压成一行结论。**只留 ok 与错误码** —— 消息文本会随实现变，
/// 而「通没通」「被谁拒的」才是这份探针要钉的东西。
fn verdict(method: &str, reply: &serde_json::Value) -> serde_json::Value {
    let ok = reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if ok {
        serde_json::json!({ "method": method, "ok": true })
    } else {
        let code = reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|v| v.as_str())
            .unwrap_or("(没有错误码)");
        serde_json::json!({ "method": method, "ok": false, "code": code })
    }
}

fn dispatch(method: &str, _params: &str) -> String {
    match method {
        // manifest 里唯一声明过的权限：写自己的数据目录。
        "probe.fs" => {
            let w = call_host("fs.write", serde_json::json!({ "path": "probe.txt", "text": "闸门探针" }));
            let r = call_host("fs.read", serde_json::json!({ "path": "probe.txt" }));
            to_json(InvokeEnvelope::ok(serde_json::json!({
                "checks": [verdict("fs.write", &w), verdict("fs.read", &r)],
            })))
        }
        // 一次跑完六项：fs 应当通，其余四项应当被拒。
        "probe.all" => {
            let w = call_host("fs.write", serde_json::json!({ "path": "probe.txt", "text": "闸门探针" }));
            let r = call_host("fs.read", serde_json::json!({ "path": "probe.txt" }));
            let db = call_host("db.query", serde_json::json!({ "sql": "select 1" }));
            let http = call_host("http.get", serde_json::json!({ "url": "https://example.com" }));
            let clip = call_host("clipboard.read", serde_json::json!({}));
            let notify = call_host("notify.create", serde_json::json!({ "title": "t", "body": "b" }));

            to_json(InvokeEnvelope::ok(serde_json::json!({
                "declared": "fs:[own]",
                "checks": [
                    verdict("fs.write", &w),
                    verdict("fs.read", &r),
                    verdict("db.query", &db),
                    verdict("http.get", &http),
                    verdict("clipboard.read", &clip),
                    verdict("notify.create", &notify),
                ],
            })))
        }
        other => to_json(InvokeEnvelope::err("NO_METHOD", format!("未知方法: {other}"))),
    }
}

#[no_mangle]
pub extern "C" fn plugin_init_v3(
    ctx: *mut c_void,
    host_call: HostCallFn,
    data_dir: *const c_char,
    _config_json: *const c_char,
) -> c_int {
    let dir = if data_dir.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(data_dir) }.to_string_lossy().into_owned()
    };
    if let Ok(mut g) = CTX.lock() {
        *g = Some(Ctx {
            data_dir: dir,
            bridge: (ctx as usize, host_call),
        });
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
        unsafe { CStr::from_ptr(method) }.to_string_lossy().into_owned()
    };
    let params = if params.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(params) }.to_string_lossy().into_owned()
    };
    if CTX.lock().map(|g| g.is_none()).unwrap_or(true) {
        let reply = to_json(InvokeEnvelope::err("NOT_INITIALIZED", "还没有 plugin_init_v3"));
        return unsafe { write_out(out, out_len, &reply) };
    }
    let reply = dispatch(&method, &params);
    unsafe { write_out(out, out_len, &reply) }
}

#[no_mangle]
pub extern "C" fn plugin_dispose() -> c_int {
    if let Ok(mut g) = CTX.lock() {
        *g = None;
    }
    0
}

// ---------------------------------------------------------------------------
// 本 crate 的测试：没有 bridge 时必须明说，不能假装探过。
// （真正的闸门行为由宿主侧 e2e 验 —— 那需要真宿主，不在插件自己的测试里造。）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn call_without_init(method: &str) -> serde_json::Value {
        plugin_dispose();
        // bridge 为空时 dispatch 应当直接返回错误信封，而不是 panic
        let reply = dispatch(method, "{}");
        serde_json::from_str(&reply).unwrap()
    }

    #[test]
    fn probe_all_without_bridge_reports_no_bridge() {
        let v = call_without_init("probe.all");
        assert_eq!(v["ok"], true, "外层信封应当是 ok（探针本身跑完了）");
        let checks = v["data"]["checks"].as_array().expect("要有 checks");
        assert_eq!(checks.len(), 6);
        for c in checks {
            assert_eq!(c["ok"], false);
            assert_eq!(c["code"], "NO_BRIDGE", "没有 bridge 时必须明说，不能装作通过");
        }
    }

    #[test]
    fn unknown_method_is_error_envelope() {
        let v = call_without_init("probe.nope");
        assert_eq!(v["error"]["code"], "NO_METHOD");
    }

    #[test]
    fn verdict_keeps_code_not_message() {
        let reply = serde_json::json!({
            "ok": false,
            "error": { "code": "DENIED", "message": "这段文本不该出现在结论里" }
        });
        let v = verdict("db.query", &reply);
        assert_eq!(v["code"], "DENIED");
        assert!(v.get("message").is_none(), "结论里不该带易变的文本");
    }
}
