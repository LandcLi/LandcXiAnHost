//! 插件加载与调用：宿主与插件之间唯一的 C ABI 边界。
//!
//! 与 `host-tauri` 原来的 `loader.rs` 是**同一份实现**，只是把 `host_call`
//! 从「写死成 trampoline」改成「宿主注入」：
//!
//! ```text
//!   desktop:  PluginInstance::load(..., HostBridge{ ctx: Box<HostCallCtx>, call: trampoline })
//!   mobile:   PluginInstance::load(..., HostBridge{ ctx: *ctx from Dart,  call: NativeCallable })
//! ```
//!
//! 这样两端不需要各自实现一遍缓冲区协议和信封解析 —— 那是最容易漂移的地方。

use libloading::{Library, Symbol};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};

/// ABI v3 的反向调用签名。必须与 `host-tauri/src/host_api.rs` 中的
/// `HostCallFn` 逐字一致，也必须与 Dart 侧 `NativeCallable` 的签名一致。
pub type HostCallFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize;

pub type FnInitV3 = unsafe extern "C" fn(*mut c_void, HostCallFn, *const c_char, *const c_char) -> c_int;
pub type FnInitV2 = unsafe extern "C" fn(*const c_char, *const c_char) -> c_int;
pub type FnInvoke = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_char, usize) -> usize;
pub type FnDispose = unsafe extern "C" fn() -> c_int;

/// 一个**编译期内嵌**插件的 ABI 面。
///
/// 三种产物（插件 zip / 独立桌面程序 / 独立程序 + 模块导出）在 D068 那句话里是
/// 「同一份实现、换个链接目标」。换链接目标唯一改变的只有一件事：函数指针从哪儿来 ——
/// dlopen 拿 `Symbol<F>`,静态链接拿 `plugin_init_v3 as FnInitV3`。**拿到之后**
/// 缓冲区协议、信封解析、dispose 幂等、权限闸门全都该是同一份代码；
/// 如果它们分叉了，说明「换个链接目标」这句话当时只是叙述。
///
/// 所以这里不写第二套调用逻辑，只把函数指针收进来。
#[derive(Clone, Copy)]
pub struct StaticAbi {
    /// 2 或 3。写错比缺符号更危险：abi=3 却按 v2 调会把 `ctx` 当 `data_dir`。
    pub abi: u32,
    pub init_v3: Option<FnInitV3>,
    pub init_v2: Option<FnInitV2>,
    pub invoke: FnInvoke,
    pub dispose: FnDispose,
}

impl StaticAbi {
    /// v3 形态的便利构造：内嵌插件实际用的都是这个。
    pub fn v3(init: FnInitV3, invoke: FnInvoke, dispose: FnDispose) -> Self {
        Self { abi: 3, init_v3: Some(init), init_v2: None, invoke, dispose }
    }
}

const INITIAL_BUF: usize = 64 * 1024;
const MAX_BUF: usize = 256 * 1024 * 1024;

/// 宿主交给插件的那对身份。`ctx` 用 usize 而不是裸指针：usize 是 Send+Sync，
/// 否则 `PluginInstance` 无法放进的 `Mutex<HashMap<_,_>>`。
#[derive(Clone, Copy)]
pub struct HostBridge {
    pub ctx: usize,
    pub call: HostCallFn,
}

/// 宿主侧错误码。3xx 段是 D073 里留给宿主的（1xx 数据平面、2xx 控制平面）。
///
/// 为什么要数字：字符串消息会随措辞改，而 Dart 侧要能分支处理；
/// 只有数字是稳定的，`as_str()` 只给人看、进日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum HostErrorCode {
    DlopenFailed = 301,
    MissingInit = 302,
    MissingSymbol = 303,
    InitFailed = 304,
    BadCString = 305,
    ResultTooLarge = 306,
    UnstableSize = 307,
    EmptyResult = 308,
    BadUtf8 = 309,
    BadEnvelope = 310,
    /// manifest 校验没过。3xx 段是宿主侧错误，manifest 是宿主的判断，
    /// 所以放这里而不是 1xx（插件自己报的）或 2xx（票据拒绝）。
    ManifestRejected = 311,
}

impl HostErrorCode {
    pub fn code(self) -> u32 {
        self as u32
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DlopenFailed => "DLOPEN_FAILED",
            Self::MissingInit => "MISSING_INIT",
            Self::MissingSymbol => "MISSING_SYMBOL",
            Self::InitFailed => "INIT_FAILED",
            Self::BadCString => "BAD_CSTRING",
            Self::ResultTooLarge => "RESULT_TOO_LARGE",
            Self::UnstableSize => "UNSTABLE_SIZE",
            Self::EmptyResult => "EMPTY_RESULT",
            Self::BadUtf8 => "BAD_UTF8",
            Self::BadEnvelope => "BAD_ENVELOPE",
            Self::ManifestRejected => "MANIFEST_REJECTED",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadError {
    pub code: HostErrorCode,
    pub message: String,
}

impl LoadError {
    fn new(code: HostErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code.as_str())
    }
}

impl std::error::Error for LoadError {}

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

impl InvokeEnvelope {
    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(InvokeError { code: code.into(), message: message.into() }),
        }
    }
}

/// 插件实例的**函数指针来源**。这是 dlopen 与编译期内嵌之间唯一允许分叉的地方：
/// `Library` 必须保活到 dispose 之后（函数指针指向它的映像），静态链接则无可保活之物。
enum Source {
    /// 这个字段看起来「没人读」，但它的 Drop 就是保活：函数指针指向它的映像。
    #[allow(dead_code)]
    Dynamic(Library),
    Static,
}

/// 一个已加载的插件实例。持有 `Library` 的所有权 —— 函数指针指向它，
/// 所以这里不能提前 unload。
pub struct PluginInstance {
    /// 必须保活到 invoke/dispose 之后。函数指针是裸地址，不参与 drop。
    _source: Source,
    fn_invoke: FnInvoke,
    fn_dispose: FnDispose,
    buf: Vec<u8>,
    /// 2 或 3，取决于插件导出了哪个 init
    pub abi: u32,
    /// dispose 可能被宿主显式调用，也会在 Drop 里兜底；只许真正执行一次。
    disposed: bool,
}

impl PluginInstance {
    /// 加载插件二进制。
    ///
    /// - 优先 `plugin_init_v3`（宿主注入 `bridge`，插件可反向调宿主）
    /// - 回退 `plugin_init`（v2，插件自带依赖，无反向调用）
    pub fn load(
        binary_path: &str,
        data_dir: &str,
        config_json: &str,
        bridge: HostBridge,
    ) -> Result<Self, LoadError> {
        let lib = unsafe { Library::new(binary_path) }
            .map_err(|e| LoadError::new(HostErrorCode::DlopenFailed, format!("dlopen 失败: {e}")))?;

        let (fn_init_v3, fn_init_v2): (Option<FnInitV3>, Option<FnInitV2>) = unsafe {
            let v3: Option<Symbol<FnInitV3>> = lib.get(b"plugin_init_v3\0").ok();
            let v2: Option<Symbol<FnInitV2>> = lib.get(b"plugin_init\0").ok();
            if v3.is_none() && v2.is_none() {
                return Err(LoadError::new(
                    HostErrorCode::MissingInit,
                    "二进制缺少 plugin_init 或 plugin_init_v3 符号",
                ));
            }
            (v3.map(|s| *s), v2.map(|s| *s))
        };
        let abi: u32 = if fn_init_v3.is_some() { 3 } else { 2 };

        let (fn_invoke, fn_dispose) = unsafe {
            let s_invoke: Symbol<FnInvoke> = lib
                .get(b"plugin_invoke\0")
                .map_err(|e| LoadError::new(HostErrorCode::MissingSymbol, format!("缺 plugin_invoke: {e}")))?;
            let s_dispose: Symbol<FnDispose> = lib
                .get(b"plugin_dispose\0")
                .map_err(|e| LoadError::new(HostErrorCode::MissingSymbol, format!("缺 plugin_dispose: {e}")))?;
            (*s_invoke, *s_dispose)
        };

        Self::finish(fn_init_v3, fn_init_v2, abi, fn_invoke, fn_dispose, Source::Dynamic(lib), data_dir, config_json, bridge)
    }

    /// 从静态链接进来的符号加载 —— 与 `load` 的差别**只在**函数指针的来处。
    pub fn from_static(abi: StaticAbi, data_dir: &str, config_json: &str, bridge: HostBridge) -> Result<Self, LoadError> {
        // 声明与实际不符要先拦：abi=3 却只有 v2 的 init，调用方传进来的 ctx 会被当成路径。
        match abi.abi {
            3 if abi.init_v3.is_none() => {
                return Err(LoadError::new(
                    HostErrorCode::MissingInit,
                    "内嵌插件声明 abi=3 但没有提供 plugin_init_v3",
                ))
            }
            2 if abi.init_v2.is_none() => {
                return Err(LoadError::new(
                    HostErrorCode::MissingInit,
                    "内嵌插件声明 abi=2 但没有提供 plugin_init",
                ))
            }
            3 | 2 => {}
            other => {
                return Err(LoadError::new(
                    HostErrorCode::MissingInit,
                    format!("内嵌插件声明的 abi={other} 不受支持（只认 2 与 3）"),
                ))
            }
        }
        let eff_abi = abi.abi;
        Self::finish(
            abi.init_v3,
            abi.init_v2,
            eff_abi,
            abi.invoke,
            abi.dispose,
            Source::Static,
            data_dir,
            config_json,
            bridge,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        fn_init_v3: Option<FnInitV3>,
        fn_init_v2: Option<FnInitV2>,
        abi: u32,
        fn_invoke: FnInvoke,
        fn_dispose: FnDispose,
        source: Source,
        data_dir: &str,
        config_json: &str,
        bridge: HostBridge,
    ) -> Result<Self, LoadError> {
        let c_data = CString::new(data_dir)
            .map_err(|_| LoadError::new(HostErrorCode::BadCString, "data_dir 含内部 NUL"))?;
        let c_cfg = CString::new(config_json)
            .map_err(|_| LoadError::new(HostErrorCode::BadCString, "config_json 含内部 NUL"))?;

        let rc = if let Some(f) = fn_init_v3 {
            unsafe {
                f(
                    bridge.ctx as *mut c_void,
                    bridge.call,
                    c_data.as_ptr(),
                    c_cfg.as_ptr(),
                )
            }
        } else {
            let f = fn_init_v2.ok_or_else(|| {
                LoadError::new(HostErrorCode::MissingInit, "二进制缺少 plugin_init 或 plugin_init_v3 符号")
            })?;
            unsafe { f(c_data.as_ptr(), c_cfg.as_ptr()) }
        };

        if rc != 0 {
            return Err(LoadError::new(HostErrorCode::InitFailed, format!("plugin_init 返回错误码 {rc}")));
        }

        Ok(Self { _source: source, fn_invoke, fn_dispose, buf: vec![0u8; INITIAL_BUF], abi, disposed: false })
    }

    /// 暴露 `plugin_invoke` 裸指针，供桌面宿主做跨插件转发。
    pub fn invoke_fn(&self) -> FnInvoke {
        self.fn_invoke
    }

    /// 调插件的方法。缓冲区不足会扩容重试一次（协议要求第二次结果尺寸稳定）。
    pub fn invoke(&mut self, method: &str, params: Value) -> InvokeEnvelope {
        if self.disposed {
            return InvokeEnvelope::err("DISPOSED", "插件已 dispose，不能再调用");
        }
        let params_json = if params.is_null() { "{}".to_string() } else { params.to_string() };

        let c_method = match CString::new(method.as_bytes()) {
            Ok(c) => c,
            Err(_) => return InvokeEnvelope::err("BAD_METHOD", "method 含内部 NUL"),
        };
        let c_params = match CString::new(params_json.as_bytes()) {
            Ok(c) => c,
            Err(_) => return InvokeEnvelope::err("BAD_PARAMS", "params 含内部 NUL"),
        };

        let needed = unsafe {
            (self.fn_invoke)(
                c_method.as_ptr(),
                c_params.as_ptr(),
                self.buf.as_mut_ptr() as *mut c_char,
                self.buf.len(),
            )
        };

        if needed > self.buf.len() {
            if needed > MAX_BUF {
                return InvokeEnvelope::err(
                    "RESULT_TOO_LARGE",
                    format!("结果需要 {needed} 字节，超过上限"),
                );
            }
            self.buf.resize(needed, 0);
            let needed2 = unsafe {
                (self.fn_invoke)(
                    c_method.as_ptr(),
                    c_params.as_ptr(),
                    self.buf.as_mut_ptr() as *mut c_char,
                    self.buf.len(),
                )
            };
            if needed2 > self.buf.len() {
                return InvokeEnvelope::err("UNSTABLE_SIZE", "插件返回的结果大小不稳定");
            }
            return self.decode(needed2);
        }
        self.decode(needed)
    }

    fn decode(&self, needed: usize) -> InvokeEnvelope {
        if needed == 0 {
            return InvokeEnvelope::err("EMPTY_RESULT", "插件返回空结果");
        }
        // 协议是「含 NUL」，但容错地接受不带 NUL 的实现
        let end = if self.buf[needed - 1] == 0 { needed - 1 } else { needed };
        let text = match std::str::from_utf8(&self.buf[..end]) {
            Ok(s) => s,
            Err(_) => return InvokeEnvelope::err("BAD_UTF8", "插件返回非 UTF-8"),
        };
        match serde_json::from_str::<InvokeEnvelope>(text) {
            Ok(env) if env.ok || env.error.is_some() => env,
            Ok(_) => InvokeEnvelope::err("BAD_ENVELOPE", "信封缺少 ok 字段"),
            Err(e) => InvokeEnvelope::err(
                "BAD_ENVELOPE",
                format!("插件返回非法 JSON: {} ({})", &text[..text.len().min(200)], e),
            ),
        }
    }

    /// 幂等：宿主可能显式调一次，Drop 再兜一次。
    /// 顺序很重要 —— 插件可能在 dispose 里反向调 host_call，所以宿主的 ctx
    /// 必须活到这一次调用之后才能释放。
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        unsafe {
            (self.fn_dispose)();
        }
    }
}

impl Drop for PluginInstance {
    fn drop(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        // 插件可能在 dispose 里 panic（跨 ABI 的 panic 是 UB），拦一层。
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (self.fn_dispose)();
        }));
    }
}
