// 通用加载器：通过 libloading 加载"统一 C ABI"插件二进制（cdylib）
// Tauri 版优势：宿主即 Rust，libloading 直连 C ABI，零中间层（无 koffi）。
//
// C ABI 契约（v3，向后兼容 v2.1）：
//
// ABI v3（推荐）—— 插件通过 host_call 反向调宿主，宿主做权限管控：
//   int  plugin_init_v3(void *ctx, host_call_fn host_call,
//                       const char *data_dir, const char *config_json)
//   size_t plugin_invoke(const char *method, const char *params_json,
//                         char *out, size_t out_len)   // 缓冲区模式同 v2
//   int  plugin_dispose()
//
//   ctx 是宿主 opaque 指针，插件调 host_call 时原样传回。ctx 永久有效，
//   任意线程都能用 host_call(ctx, method, params, out, out_len)。
//
// ABI v2.1（兼容）—— 插件自带依赖，无权限管控：
//   int  plugin_init(const char *data_dir, const char *config_json)
//   size_t plugin_invoke(...)  // 同 v3
//   int  plugin_dispose()
//
// 缓冲区模式（v2/v3 一致）：
//   缓冲区足够 → 写入 JSON 信封（UTF-8 + NUL），返回写入字节数（含 NUL）
//   缓冲区不足 → 不写入，返回所需字节数（含 NUL），宿主扩容重试
//
// 加载时优先取 plugin_init_v3，失败回退 plugin_init。

use crate::host_api::{HostApi, HostCallCtx, HostCallFn};
use crate::manifest::Permissions;
use libloading::{Library, Symbol};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Arc;
const INITIAL_BUF: usize = 64 * 1024;
const MAX_BUF: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeEnvelope {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<InvokeError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeError {
    pub code: String,
    pub message: String,
}

/// 函数指针类型（从符号表取出后以裸指针形式存储，与 Library 同生命周期）
pub type FnInitV3 = unsafe extern "C" fn(*mut c_void, HostCallFn, *const c_char, *const c_char) -> c_int;
type FnInitV2 = unsafe extern "C" fn(*const c_char, *const c_char) -> c_int;
pub type FnInvoke = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_char, usize) -> usize;
type FnDispose = unsafe extern "C" fn() -> c_int;

pub struct PluginLoader {
    // Library 必须最后 drop（fn_* 指向它的符号），所以放最后
    _lib: Library,
    fn_invoke: FnInvoke,
    fn_dispose: FnDispose,
    /// ABI v3：ctx 指针地址（usize 是 Send+Sync，避免裸指针污染 Send 边界）
    /// dispose 时由本 loader 释放
    ctx_addr: Option<usize>,
    buf: Vec<u8>,
    pub loaded_at: u64,
    /// ABI 版本（用于显示/审计）
    pub abi: u32,
}

impl PluginLoader {
    /// 取出 fn_invoke 函数指针副本（Copy）供 host_api 注册跨插件调用路由
    pub fn fn_invoke_ptr(&self) -> crate::host_api::PluginInvokeFn {
        self.fn_invoke
    }

    /// 加载插件二进制。
    /// - 优先取 plugin_init_v3 符号（ABI v3），传 ctx + host_call_trampoline 给插件
    /// - 失败回退 plugin_init（ABI v2），不传 ctx
    pub fn load(
        binary_path: &str,
        data_dir: &str,
        config_json: &str,
        plugin_id: &str,
        host_api: Arc<HostApi>,
        perms: Permissions,
    ) -> Result<Self, String> {
        let lib = unsafe { Library::new(binary_path) }
            .map_err(|e| format!("dlopen 失败: {e}"))?;

        // 取符号：v3 优先，v2 fallback。解引用后取出函数指针值（Copy），Symbol 用随后结束
        let (fn_init_v3, fn_init_v2): (Option<FnInitV3>, Option<FnInitV2>) = unsafe {
            let v3: Option<Symbol<FnInitV3>> = lib.get(b"plugin_init_v3\0").ok();
            let v2: Option<Symbol<FnInitV2>> = lib.get(b"plugin_init\0").ok();
            if v3.is_none() && v2.is_none() {
                return Err("二进制缺少 plugin_init 或 plugin_init_v3 符号".into());
            }
            (v3.map(|s| *s), v2.map(|s| *s))
        };
        let abi: u32 = if fn_init_v3.is_some() { 3 } else { 2 };

        // 取 invoke / dispose（必须）
        let (fn_invoke, fn_dispose) = unsafe {
            let s_invoke: Symbol<FnInvoke> = lib
                .get(b"plugin_invoke\0")
                .map_err(|e| format!("缺 plugin_invoke: {e}"))?;
            let s_dispose: Symbol<FnDispose> = lib
                .get(b"plugin_dispose\0")
                .map_err(|e| format!("缺 plugin_dispose: {e}"))?;
            (*s_invoke, *s_dispose)
        };

        let c_data = CString::new(data_dir).map_err(|_| "data_dir 含内部 NUL")?;
        let c_cfg = CString::new(config_json).map_err(|_| "config_json 含内部 NUL")?;

        // 调 init：v3 优先传 ctx，否则回退 v2
        let mut ctx_addr: Option<usize> = None;
        let rc = if let Some(f) = fn_init_v3 {
            // ABI v3：创建 ctx（Box::leak 成 'static，dispose 时由 loader 释放）
            let ctx_box = Box::new(HostCallCtx {
                plugin_id: plugin_id.to_string(),
                host_api: host_api.clone(),
                perms: perms.clone(),
            });
            let ctx_ptr = Box::into_raw(ctx_box);
            ctx_addr = Some(ctx_ptr as usize);
            unsafe {
                f(
                    ctx_ptr as *mut c_void,
                    crate::host_api::host_call_trampoline as HostCallFn,
                    c_data.as_ptr(),
                    c_cfg.as_ptr(),
                )
            }
        } else {
            // ABI v2：无 ctx（fn_init_v2 必存在，因为前面已校验至少有一个 init 符号）
            let f = fn_init_v2.unwrap();
            unsafe { f(c_data.as_ptr(), c_cfg.as_ptr()) }
        };

        if rc != 0 {
            // 失败时释放已分配的 ctx
            if let Some(addr) = ctx_addr {
                unsafe { let _ = Box::from_raw(addr as *mut HostCallCtx); }
            }
            return Err(format!("plugin_init 返回错误码 {rc}"));
        }

        Ok(Self {
            _lib: lib,
            fn_invoke,
            fn_dispose,
            ctx_addr,
            buf: vec![0u8; INITIAL_BUF],
            loaded_at: current_ts(),
            abi,
        })
    }

    pub fn invoke(&mut self, method: &str, params: Value) -> InvokeEnvelope {
        let params_json = if params.is_null() { "{}".to_string() } else { params.to_string() };

        let c_method = match CString::new(method.as_bytes()) {
            Ok(c) => c,
            Err(_) => return err_envelope("BAD_METHOD", "method 含内部 NUL"),
        };
        let c_params = match CString::new(params_json.as_bytes()) {
            Ok(c) => c,
            Err(_) => return err_envelope("BAD_PARAMS", "params 含内部 NUL"),
        };

        let needed = unsafe {
            (self.fn_invoke)(c_method.as_ptr(), c_params.as_ptr(), self.buf.as_mut_ptr() as *mut c_char, self.buf.len())
        };

        if needed > self.buf.len() {
            if needed > MAX_BUF {
                return err_envelope("RESULT_TOO_LARGE", format!("结果需要 {needed} 字节，超过上限"));
            }
            self.buf.resize(needed, 0);
            let needed2 = unsafe {
                (self.fn_invoke)(c_method.as_ptr(), c_params.as_ptr(), self.buf.as_mut_ptr() as *mut c_char, self.buf.len())
            };
            if needed2 > self.buf.len() {
                return err_envelope("UNSTABLE_SIZE", "插件返回的结果大小不稳定");
            }
            return self.decode(needed2);
        }
        self.decode(needed)
    }

    fn decode(&self, needed: usize) -> InvokeEnvelope {
        if needed == 0 {
            return err_envelope("EMPTY_RESULT", "插件返回空结果");
        }
        // 去掉结尾 NUL
        let end = if needed > 0 && self.buf[needed - 1] == 0 { needed - 1 } else { needed };
        let text = match std::str::from_utf8(&self.buf[..end]) {
            Ok(s) => s,
            Err(_) => return err_envelope("BAD_UTF8", "插件返回非 UTF-8"),
        };
        match serde_json::from_str::<InvokeEnvelope>(text) {
            Ok(env) if env.ok || env.error.is_some() => env,
            Ok(_) => err_envelope("BAD_ENVELOPE", "信封缺少 ok 字段"),
            Err(e) => err_envelope("BAD_ENVELOPE", format!("插件返回非法 JSON: {} ({})", &text[..text.len().min(200)], e)),
        }
    }

    pub fn dispose(&mut self) {
        unsafe { (self.fn_dispose)(); }
        if let Some(addr) = self.ctx_addr.take() {
            unsafe { let _ = Box::from_raw(addr as *mut HostCallCtx); }
        }
        // Library 在 drop 时自动 unload
    }
}

impl Drop for PluginLoader {
    fn drop(&mut self) {
        // 尝试 dispose（忽略错误）
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { (self.fn_dispose)(); }
            if let Some(addr) = self.ctx_addr.take() {
                unsafe { let _ = Box::from_raw(addr as *mut HostCallCtx); }
            }
        }));
    }
}

fn err_envelope(code: &str, msg: impl Into<String>) -> InvokeEnvelope {
    InvokeEnvelope {
        ok: false,
        data: None,
        error: Some(InvokeError { code: code.to_string(), message: msg.into() }),
    }
}

fn current_ts() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
