//! 移动宿主的 C ABI 门面。
//!
//! 这一层只做三件事：把 Dart 的裸指针收成 `Runtime`、把 `host-core` 的
//! `Result`/信封转成缓冲区协议、把 panic 拦在边界内。
//!
//! **它不含任何宿主业务逻辑。** manifest 校验、依赖图、加载、缓冲区扩容
//! 全在 `host-core` 里 —— 与桌面宿主是同一份。这里多写一行，就是多一处
//! 「桌面能跑、移动跑不了」的漂移点。
//!
//! 导出面（Dart 侧逐字对应）：
//!
//! ```text
//!   Runtime* xianhost_runtime_new(HostCallFn call, void* ctx)   // call 可为 NULL
//!   void     xianhost_runtime_free(Runtime*)
//!   uint32_t xianhost_load(Runtime*, const char* path, const char* data_dir, const char* config)
//!   size_t   xianhost_invoke(Runtime*, const char* method, const char* params, char* out, size_t out_len)
//!   size_t   xianhost_last_error(Runtime*, char* out, size_t out_len)
//!   uint32_t xianhost_abi(Runtime*)
//!   void     xianhost_unload(Runtime*)
//!   uint32_t xianhost_set_manifest(Runtime*, const char* manifest_json, const char* host_version)
//!   size_t   xianhost_gate(Runtime*, const char* method, const char* params, char* out, size_t out_len)
//!   size_t   xianhost_plugin_id(Runtime*, char* out, size_t out_len)
//!   size_t   xianhost_install(const char* zip, const char* plugins_root, char* out, size_t out_len)
//!   size_t   xianhost_list(const char* plugins_root, char* out, size_t out_len)
//!   size_t   xianhost_uninstall(const char* plugins_root, const char* id, char* out, size_t out_len)
//!   size_t   xianhost_uninstall_force(const char* plugins_root, const char* id, char* out, size_t out_len)
//!   uint32_t xianhost_load_installed(Runtime*, const char* plugins_root, const char* id)
//!   size_t   xianhost_cleanup(const char* plugins_root, char* out, size_t out_len)
//!   size_t   xianhost_consent(const char* plugins_root, const char* id, char* out, size_t out_len)
//!   size_t   xianhost_grant(const char* plugins_root, const char* id, uint32_t allow, char* out, size_t out_len)
//!   size_t   xianhost_grants(const char* plugins_root, char* out, size_t out_len)
//! ```
//!
//! `xianhost_invoke` 用与插件完全相同的缓冲区协议（够则写并返回含 NUL 字节数，
//! 不够则只返回所需字节数）。Dart 侧因此可以只写一份「读缓冲区」的代码。

pub use host_core::manifest;
pub use host_core::perm;

use host_core::manifest::{validate_manifest, PluginManifest};
use host_core::perm::ALWAYS_ALLOWED;
use host_core::plugin::{HostBridge, HostCallFn, HostErrorCode, InvokeEnvelope, PluginInstance};
use std::ffi::CStr;
use std::os::raw::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub struct Runtime {
    plugin: Option<PluginInstance>,
    bridge: Option<HostBridge>,
    last: Option<(u32, &'static str, String)>,
    /// 已校验的 manifest。**没有它就是没有权限** —— 闸门对 `core.*` 以外的
    /// 一切返回 NO_MANIFEST。宁可全拒，也不能因为「Dart 忘了调 set_manifest」
    /// 而变成全放行。
    manifest: Option<PluginManifest>,
    /// 本轮加载时给插件的那对 `(ctx, 函数指针)` —— 指向下面这个 Box 里的
    /// `LocalHost`，不是 Dart 的。**必须和 `plugin` 同生共死**：插件手里存着
    /// 这个指针，实例还活着时它就不能被释放。
    local: Option<Box<LocalHost>>,
}

/// 转发用的 ctx：核心里能自己答的（`fs`）自己答，剩下的交给 Dart。
///
/// 为什么要包一层：原来 `(ctx, fn)` 是 Dart 的 `NativeCallable`，插件调
/// `fs.read` 会一路落到 Dart 壳里，而壳里只有 `core.*` 和一句
/// `NOT_IMPLEMENTED` —— 声明了 `permissions.fs` 的插件在移动端什么也做不了。
/// 把 `fs` 挪进 core 之后，两端跑的是同一份实现（`host_core::hostcall`），
/// 桌面与手机不会再各长一套。
struct LocalHost {
    data_dir: std::path::PathBuf,
    perms: host_core::manifest::Permissions,
    /// 有没有**已校验**的 manifest。没有时除 `core.*` 外一律 `NO_MANIFEST` ——
    /// 与 `xianhost_gate` 保持同一个码，否则同一个拒绝在两条路径上说法不同。
    has_manifest: bool,
    dart_ctx: usize,
    dart_call: HostCallFn,
}

fn envelope_ok(v: &serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "data": v }).to_string()
}

fn envelope_err(code: &str, message: &str) -> String {
    serde_json::json!({ "ok": false, "error": { "code": code, "message": message } }).to_string()
}

/// 插件的 `host_call` 落到这里：先过闸门，再看是不是核心里能答的，最后才转给 Dart。
///
/// 闸门放在这里而不是等 Dart 调 `xianhost_gate`：Dart 忘调一次就是全放行，
/// 而这种「忘调」不会有任何报错。判定仍然只有一份（`host_core::perm::check`），
/// 这里只是把它放在必经之路上。
unsafe extern "C" fn host_call_local(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let Some(local) = (ctx as *const LocalHost).as_ref() else {
        return write_out(out, out_len, &envelope_err("NO_CTX", "host_call 的 ctx 为空"));
    };
    let m = read_str(method).unwrap_or_default();
    let raw = read_str(params).unwrap_or_else(|| "{}".to_string());
    let p: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);

    if !local.has_manifest && !ALWAYS_ALLOWED.contains(&m.as_str()) {
        return write_out(
            out,
            out_len,
            &envelope_err("NO_MANIFEST", "未设置 manifest，除 core.* 外一律拒绝"),
        );
    }
    // 移动端是**本地宿主**（D017）：没有票，身份就是本方系统。
    // 仍然走 `Caller::authorize` 而不是 `perm::check` —— 两端必须是同一个
    // 判定入口，否则「桌面带票、手机不带」这种差别会退化成两份实现。
    let (ns, op) = match perm::Caller::system().authorize(&local.perms, &m, &p) {
        Ok(x) => x,
        Err(d) => {
            return write_out(out, out_len, &envelope_err(d.code(), &d.message()));
        }
    };
    let host = host_core::hostcall::LocalHosts::new(&local.data_dir, "flutter");
    match host.dispatch(ns, op, &p) {
        Some(Ok(v)) => write_out(out, out_len, &envelope_ok(&v)),
        Some(Err(e)) => write_out(out, out_len, &envelope_err(e.code, &e.message)),
        // 核心不认识这个命名空间（db/http/ui/plugin…）：原样交给 Dart，
        // 由壳自己实现 —— 注入式设计对这部分仍然成立。
        None => (local.dart_call)(
            local.dart_ctx as *mut c_void,
            method,
            params,
            out,
            out_len,
        ),
    }
}

impl Runtime {
    /// 给这次加载准备好的 bridge：ctx 指向 `self.local` 里的 `LocalHost`。
    ///
    /// 顺序不能反：先把 Box 放进 `Runtime`（堆地址稳定），再取它的指针 ——
    /// 反过来先取指针再移动 Box 就是悬垂指针，而它只在插件真调 host_call 时炸。
    fn make_bridge(
        &mut self,
        data_dir: &str,
        perms: host_core::manifest::Permissions,
        has_manifest: bool,
    ) -> HostBridge {
        let Some(dart) = self.bridge else {
            return HostBridge { ctx: 0, call: no_host_call };
        };
        let boxed = Box::new(LocalHost {
            data_dir: std::path::PathBuf::from(data_dir),
            perms,
            has_manifest,
            dart_ctx: dart.ctx,
            dart_call: dart.call,
        });
        let ctx = (&*boxed as *const LocalHost) as *mut c_void as usize;
        self.local = Some(boxed);
        HostBridge { ctx, call: host_call_local }
    }
}

impl Runtime {
    fn new_with(call: Option<HostCallFn>, ctx: *mut c_void) -> Self {
        Self {
            plugin: None,
            bridge: call.map(|c| HostBridge { ctx: ctx as usize, call: c }),
            last: None,
            manifest: None,
            local: None,
        }
    }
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

fn read_str(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn name_of(code: u32) -> &'static str {
    match code {
        301 => HostErrorCode::DlopenFailed.as_str(),
        302 => HostErrorCode::MissingInit.as_str(),
        303 => HostErrorCode::MissingSymbol.as_str(),
        304 => HostErrorCode::InitFailed.as_str(),
        305 => HostErrorCode::BadCString.as_str(),
        306 => HostErrorCode::ResultTooLarge.as_str(),
        307 => HostErrorCode::UnstableSize.as_str(),
        308 => HostErrorCode::EmptyResult.as_str(),
        309 => HostErrorCode::BadUtf8.as_str(),
        310 => HostErrorCode::BadEnvelope.as_str(),
        311 => HostErrorCode::ManifestRejected.as_str(),
        312 => "INSTALL_FAILED",
        313 => "NOT_GRANTED",
        314 => "HAS_DEPENDENTS",
        // 315：版本比已装的低。与 312（包装坏了）分开 —— 这个动作是
        // 「升版本号」或「先卸载再装」，不是重新打包。
        315 => "DOWNGRADE",
        _ => "UNKNOWN",
    }
}

fn err_json(code: u32, name: &str, message: &str) -> String {
    let msg = serde_json::to_string(message).unwrap_or_else(|_| "\"<unserializable>\"".into());
    format!(r#"{{"code":{code},"name":"{name}","message":{msg}}}"#)
}

unsafe extern "C" fn no_host_call(
    _ctx: *mut c_void,
    _method: *const c_char,
    _params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    write_out(out, out_len, r#"{"error":"no host channel"}"#)
}

/// 建一个运行时。`call` 为 NULL 时插件没有反向通道（与 ABI v2 语义一致）。
///
/// # Safety
/// `call` 必须是 Dart 侧 `NativeCallable` 的有效指针，且生命周期覆盖整个 Runtime。
#[no_mangle]
pub unsafe extern "C" fn xianhost_runtime_new(
    call: Option<HostCallFn>,
    ctx: *mut c_void,
) -> *mut Runtime {
    Box::into_raw(Box::new(Runtime::new_with(call, ctx)))
}

/// # Safety
/// `rt` 必须是 `xianhost_runtime_new` 的返回值且未被释放。
#[no_mangle]
pub unsafe extern "C" fn xianhost_runtime_free(rt: *mut Runtime) {
    if rt.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(rt))));
}

/// 加载插件。返回 0 成功，否则是宿主错误码（3xx）。
///
/// # Safety
/// 三个字符串指针须为有效的 NUL 结尾 UTF-8。
#[no_mangle]
pub unsafe extern "C" fn xianhost_load(
    rt: *mut Runtime,
    path: *const c_char,
    data_dir: *const c_char,
    config: *const c_char,
) -> u32 {
    if rt.is_null() {
        return HostErrorCode::DlopenFailed.code();
    }
    let rt = &mut *rt;

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let path = match read_str(path) {
            Some(p) if !p.is_empty() => p,
            _ => return Err((HostErrorCode::DlopenFailed.code(), "path 为空".to_string())),
        };
        let data_dir = read_str(data_dir).unwrap_or_default();
        let config = read_str(config).unwrap_or_else(|| "{}".to_string());
        // 这里给插件的不是 Dart 的 (ctx, fn)，而是核心里那层转发（见 LocalHost）。
        // 没 manifest 就用空权限（fail-closed），不给「还没 set_manifest」留口子。
        let perms = rt
            .manifest
            .as_ref()
            .map(|m| m.permissions.clone())
            .unwrap_or_default();
        let has_manifest = rt.manifest.is_some();
        let bridge = rt.make_bridge(&data_dir, perms, has_manifest);
        PluginInstance::load(&path, &data_dir, &config, bridge)
            .map_err(|e| (e.code.code(), e.message))
    }));

    match outcome {
        Ok(Ok(p)) => {
            rt.plugin = Some(p);
            rt.last = None;
            0
        }
        Ok(Err((code, msg))) => {
            rt.last = Some((code, name_of(code), msg));
            code
        }
        Err(_) => {
            let code = HostErrorCode::InitFailed.code();
            rt.last = Some((code, "PANIC", "插件加载时宿主侧 panic".into()));
            code
        }
    }
}

/// 调插件方法，返回信封 JSON。缓冲区不够时返回所需字节数（同插件协议）。
///
/// # Safety
/// `rt` 有效；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_invoke(
    rt: *mut Runtime,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    if rt.is_null() {
        return write_out(out, out_len, &serde_json::to_string(&InvokeEnvelope::err("NO_RUNTIME", "运行时为空")).unwrap_or_else(|_| "{}".into()));
    }
    let rt = &mut *rt;

    let env = catch_unwind(AssertUnwindSafe(|| {
        let method = read_str(method).unwrap_or_default();
        let params_json = read_str(params).unwrap_or_else(|| "{}".to_string());
        let params: serde_json::Value =
            serde_json::from_str(&params_json).unwrap_or(serde_json::Value::Null);
        match rt.plugin.as_mut() {
            Some(p) => p.invoke(&method, params),
            None => InvokeEnvelope::err("NOT_LOADED", "没有已加载的插件"),
        }
    }))
    .unwrap_or_else(|_| InvokeEnvelope::err("HOST_PANIC", "调用插件时宿主侧 panic"));

    write_out(out, out_len, &serde_json::to_string(&env).unwrap_or_else(|_| "{}".into()))
}

/// 取最近一次错误（JSON）。成功时返回 `{}`。
///
/// # Safety
/// 同 `xianhost_invoke`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_last_error(
    rt: *mut Runtime,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    if rt.is_null() {
        return write_out(out, out_len, "{}");
    }
    let rt = &*rt;
    let s = match &rt.last {
        Some((code, name, msg)) => err_json(*code, name, msg),
        None => "{}".to_string(),
    };
    write_out(out, out_len, &s)
}

/// 已加载插件的 ABI 版本（2/3），未加载返回 0。
///
/// # Safety
/// `rt` 有效。
#[no_mangle]
pub unsafe extern "C" fn xianhost_abi(rt: *mut Runtime) -> u32 {
    if rt.is_null() {
        return 0;
    }
    (*rt).plugin.as_ref().map(|p| p.abi).unwrap_or(0)
}

/// 卸载插件（drop 会调 plugin_dispose 并 unload 动态库）。
///
/// # Safety
/// `rt` 有效。
#[no_mangle]
pub unsafe extern "C" fn xianhost_unload(rt: *mut Runtime) {
    if rt.is_null() {
        return;
    }
    let rt = &mut *rt;
    let _ = catch_unwind(AssertUnwindSafe(|| {
        rt.plugin = None;
    }));
}

/// 设置并校验 manifest。返回 0 成功，否则 311 且 `lastError` 带原因。
///
/// 为什么单独一步而不是塞进 `xianhost_load`：manifest 是**权限与身份的来源**，
/// 二进制是**执行体**。合成一个调用会让人以为「加载成功 = 权限就绪」，
/// 而实际上你得先知道插件是谁、允许它干什么，才谈得上加载它。
///
/// # Safety
/// 两个指针须为有效的 NUL 结尾 UTF-8；`rt` 有效。
#[no_mangle]
pub unsafe extern "C" fn xianhost_set_manifest(
    rt: *mut Runtime,
    manifest_json: *const c_char,
    host_version: *const c_char,
) -> u32 {
    if rt.is_null() {
        return HostErrorCode::ManifestRejected.code();
    }
    let rt = &mut *rt;
    let raw = match read_str(manifest_json) {
        Some(s) if !s.is_empty() => s,
        _ => {
            rt.last = Some((311, "MANIFEST_REJECTED", "manifest 为空".into()));
            return 311;
        }
    };
    let host_version = read_str(host_version).unwrap_or_else(|| "0.1.0".to_string());

    let parsed: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            rt.last = Some((311, "MANIFEST_REJECTED", format!("manifest 不是合法 JSON: {e}")));
            return 311;
        }
    };

    let outcome = match validate_manifest(&parsed, &host_version) {
        Ok(m) => {
            rt.manifest = Some(m);
            rt.last = None;
            0
        }
        Err(e) => {
            rt.last = Some((311, "MANIFEST_REJECTED", e.message));
            311
        }
    };
    // 插件可能**已经加载**了（ABI 允许先 load 再 set_manifest）。加载时给它的
    // ctx 里存的是当时的权限快照，不同步的话，之后 set_manifest 就只改了
    // `rt.manifest`、插件手里的那份还是旧的 —— 表现为「刚设的权限不生效」，
    // 或者更糟：311 之后仍然按旧权限放行。
    if let Some(local) = rt.local.as_mut() {
        match rt.manifest.as_ref() {
            Some(m) => {
                local.perms = m.permissions.clone();
                local.has_manifest = true;
            }
            None => {
                local.perms = host_core::manifest::Permissions::default();
                local.has_manifest = false;
            }
        }
    }
    outcome
}

/// 权限闸门。返回 `{"allow":true,"ns":..,"op":..}` 或
/// `{"allow":false,"code":..,"message":..}`。
///
/// 与插件用的是同一套缓冲区协议，所以 Dart 侧只有一份「读缓冲区」的代码。
/// 判定本身在 `host_core::perm` —— 桌面宿主调的是同一个函数。
///
/// # Safety
/// `rt` 有效；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_gate(
    rt: *mut Runtime,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let method_s = read_str(method).unwrap_or_default();
    if rt.is_null() {
        return write_out(out, out_len, r#"{"allow":false,"code":"NO_RUNTIME","message":"运行时为空"}"#);
    }
    let rt = &*rt;
    let params_val: serde_json::Value =
        serde_json::from_str(&read_str(params).unwrap_or_else(|| "{}".to_string()))
            .unwrap_or(serde_json::Value::Null);

    let reply = match &rt.manifest {
        None => {
            // 没 manifest 也能调 core.*（只读探活），其余一律拒
            if ALWAYS_ALLOWED.contains(&method_s.as_str()) {
                let (ns, op) = perm::split_method(&method_s).unwrap_or(("core", ""));
                format!(r#"{{"allow":true,"ns":"{ns}","op":"{op}"}}"#)
            } else {
                r#"{"allow":false,"code":"NO_MANIFEST","message":"未设置 manifest，除 core.* 外一律拒绝"}"#.to_string()
            }
        }
        // 同上：`xianhost_gate` 是给 Dart 的前置闸门，判据与真正放行处
        // 必须是同一个函数（`Caller::authorize`，本地系统身份）。
        Some(m) => match perm::Caller::system().authorize(&m.permissions, &method_s, &params_val) {
            Ok((ns, op)) => format!(r#"{{"allow":true,"ns":"{ns}","op":"{op}"}}"#),
            Err(d) => format!(
                r#"{{"allow":false,"code":"{}","message":{}}}"#,
                d.code(),
                serde_json::to_string(&d.message()).unwrap_or_else(|_| "\"\"".into())
            ),
        },
    };
    write_out(out, out_len, &reply)
}

/// 已校验 manifest 里的插件 id（`{}` 表示还没有 manifest）。
///
/// # Safety
/// `rt` 有效；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_plugin_id(rt: *mut Runtime, out: *mut c_char, out_len: usize) -> usize {
    if rt.is_null() {
        return write_out(out, out_len, "{}");
    }
    let rt = &*rt;
    let s = match &rt.manifest {
        Some(m) => format!(
            r#"{{"id":{},"version":{}}}"#,
            serde_json::to_string(&m.id).unwrap_or_else(|_| "\"\"".into()),
            serde_json::to_string(&m.version).unwrap_or_else(|_| "\"\"".into())
        ),
        None => "{}".to_string(),
    };
    write_out(out, out_len, &s)
}

/// 从 zip 安装插件（不需要 Runtime：安装发生在加载之前）。
///
/// 应答 JSON：
///   成功 `{"ok":true,"id":..,"version":..,"dir":..,"binary":..,"manifest":{...}}`
///   失败 `{"ok":false,"code":311|312,"message":..}`
///
/// 把 `manifest` 一并返回，是因为调用方紧接着要 `xianhost_set_manifest` ——
/// 让 Dart 侧再读一次文件，中间就多了一个「文件被换掉」的窗口。
///
/// # Safety
/// 两个字符串指针须为有效的 NUL 结尾 UTF-8；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_install(
    zip_path: *const c_char,
    plugins_root: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let zip = match read_str(zip_path) {
        Some(s) if !s.is_empty() => s,
        _ => {
            return write_out(
                out,
                out_len,
                r#"{"ok":false,"code":312,"message":"zip 路径为空"}"#,
            )
        }
    };
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => {
            return write_out(
                out,
                out_len,
                r#"{"ok":false,"code":312,"message":"安装目录为空"}"#,
            )
        }
    };

    let reply = catch_unwind(AssertUnwindSafe(|| {
        host_core::install::install_zip(std::path::Path::new(&zip), std::path::Path::new(&root))
    }))
    .unwrap_or_else(|_| {
        Err(host_core::install::InstallError::Io(
            "安装时宿主侧 panic".into(),
        ))
    });

    let s = match reply {
        Ok(p) => {
            // manifest_json 已经是合法 JSON，直接内嵌；其余字段逐个转义
            // `dataDir` 与 `dir` 是**两个**位置：`dir` 是安装目录（换版本会整目录
            // 替换），`dataDir` 是用户数据（换版本一个字节都不动）。
            // 原来只回 `dir`，Dart 侧就拿它当 `dataDir` 传给插件 —— 升级一次
            // 插件的库和数据全没了，而宿主这边没有任何报错。
            format!(
                r#"{{"ok":true,"id":{},"version":{},"dir":{},"dataDir":{},"binary":{},"manifest":{}}}"#,
                serde_json::to_string(&p.id).unwrap_or_else(|_| "\"\"".into()),
                serde_json::to_string(&p.version).unwrap_or_else(|_| "\"\"".into()),
                serde_json::to_string(&p.dir.to_string_lossy()).unwrap_or_else(|_| "\"\"".into()),
                serde_json::to_string(&p.data_dir.to_string_lossy()).unwrap_or_else(|_| "\"\"".into()),
                serde_json::to_string(&p.binary.to_string_lossy()).unwrap_or_else(|_| "\"\"".into()),
                p.manifest_json
            )
        }
        Err(e) => format!(
            r#"{{"ok":false,"code":{},"message":{}}}"#,
            e.code(),
            serde_json::to_string(&e.to_string()).unwrap_or_else(|_| "\"\"".into())
        ),
    };
    write_out(out, out_len, &s)
}

fn fail_json(code: u32, msg: &str) -> String {
    format!(
        r#"{{"ok":false,"code":{code},"message":{}}}"#,
        serde_json::to_string(msg).unwrap_or_else(|_| "\"\"".into())
    )
}

/// 列出已安装插件。`plugins_root` 不存在时是空表（不是错误）。
///
/// 应答 `{"ok":true,"plugins":[{id,version,dir,binary,problem}]}`，
/// `problem` 非空表示这个目录不健康（manifest 缺失/坏、二进制不在、目录名与 id 不符）。
///
/// # Safety
/// 指针须为有效的 NUL 结尾 UTF-8；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_list(
    plugins_root: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "安装目录为空")),
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        host_core::install::list_installed(std::path::Path::new(&root))
    }))
    .unwrap_or_else(|_| Err(host_core::install::InstallError::Io("列目录时宿主侧 panic".into())));

    let s = match r {
        Ok(list) => {
            let items: Vec<String> = list
                .iter()
                .map(|p| {
                    format!(
                        r#"{{"id":{},"version":{},"dir":{},"binary":{},"problem":{}}}"#,
                        serde_json::to_string(&p.id).unwrap_or_else(|_| "\"\"".into()),
                        serde_json::to_string(&p.version).unwrap_or_else(|_| "\"\"".into()),
                        serde_json::to_string(&p.dir.to_string_lossy()).unwrap_or_else(|_| "null".into()),
                        match &p.binary {
                            Some(b) => serde_json::to_string(&b.to_string_lossy()).unwrap_or_else(|_| "null".into()),
                            None => "null".into(),
                        },
                        match &p.problem {
                            Some(x) => serde_json::to_string(x).unwrap_or_else(|_| "null".into()),
                            None => "null".into(),
                        }
                    )
                })
                .collect();
            format!(r#"{{"ok":true,"plugins":[{}]}}"#, items.join(","))
        }
        Err(e) => fail_json(e.code(), &e.to_string()),
    };
    write_out(out, out_len, &s)
}

/// 卸载：删掉 `<plugins_root>/<id>`。id 是不可信输入，core 里有三道校验。
///
/// # Safety
/// 同 `xianhost_list`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_uninstall(
    plugins_root: *const c_char,
    id: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "安装目录为空")),
    };
    let id_s = match read_str(id) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "id 为空")),
    };
    unsafe { uninstall_common(&root, &id_s, false, out, out_len) }
}

/// 加载一个**已经装在磁盘上**的插件：读 manifest → 校验 → 查授权 → dlopen。
///
/// 为什么需要它：`xianhost_install` 是「装完立刻加载」，一旦宿主重启，插件还在
/// 磁盘上却没有任何入口能把它打开 —— 用户只能重新挑一次 zip。这个函数补上那个
/// 入口，也是「装好的插件在下次启动时能自己起来」的前提。
///
/// 顺序不能换：**先校验 manifest、再查授权、最后 dlopen**。反过来的话，一个权限
/// 没被同意的插件已经跑起来了才被告知「不许跑」。
///
/// 返回：0 成功；311 manifest 被拒；312 读不到/二进制缺失；313 未授权；3xx 加载失败。
///
/// # Safety
/// `rt` 有效；`plugins_root` / `id` 是 NUL 结尾的 UTF-8。
#[no_mangle]
pub unsafe extern "C" fn xianhost_load_installed(
    rt: *mut Runtime,
    plugins_root: *const c_char,
    id: *const c_char,
) -> u32 {
    let Some(rt) = rt.as_mut() else { return 301 };
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => {
            rt.last = Some((312, "INSTALL_FAILED", "安装目录为空".into()));
            return 312;
        }
    };
    let id_s = match read_str(id) {
        Some(s) if !s.is_empty() => s,
        _ => {
            rt.last = Some((312, "INSTALL_FAILED", "id 为空".into()));
            return 312;
        }
    };

    let root_path = std::path::Path::new(&root);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let inst = host_core::install::resolve_installed(root_path, &id_s, "0.1.0")
            .map_err(|e| (e.code(), e.to_string()))?;
        let store = host_core::grant::GrantStore::load(root_path);
        if !matches!(store.consent(&inst.manifest), host_core::grant::Consent::Granted) {
            return Err((
                host_core::grant::CODE_NOT_GRANTED,
                format!("插件 {} 尚未授权，装载前需要用户同意", inst.id),
            ));
        }
        // manifest 在这一步才拿到（resolve_installed 读的），所以权限从这里传进去；
        // 不能用 rt.manifest —— 它要等下面 `Ok(..)` 才被赋值。
        let perms = inst.manifest.permissions.clone();
        let bridge = rt.make_bridge(&inst.data_dir.to_string_lossy(), perms, true);
        let instance = PluginInstance::load(
            &inst.binary.to_string_lossy(),
            // 数据目录与安装目录分开（见 `install::data_dir`）：这里原来传的是
            // `inst.dir`，于是「升级 = 整目录替换 = 插件数据一起被删」。
            &inst.data_dir.to_string_lossy(),
            "{}",
            bridge,
        )
        .map_err(|e| (e.code.code(), e.message))?;
        Ok((inst.manifest, instance))
    }));

    match outcome {
        Ok(Ok((manifest, instance))) => {
            rt.manifest = Some(manifest);
            rt.plugin = Some(instance);
            rt.last = None;
            0
        }
        Ok(Err((code, msg))) => {
            rt.last = Some((code, name_of(code), msg));
            code
        }
        Err(_) => {
            rt.last = Some((304, "INIT_FAILED", "加载时宿主侧 panic".into()));
            304
        }
    }
}

/// 强制卸载：**无视依赖关系**。`xianhost_uninstall` 会拒绝「还有插件依赖它」
/// 的那个（返回 314，message 里带依赖者 id）。
///
/// 为什么要两个而不是一个带 force 参数：默认行为必须是安全的那个。
/// 只提供一个 `force` 开关，调用方很容易在 for 循环里顺手传 true ——
/// 名字分开写的时候，写 `uninstall_force` 这个动作本身就得先想一下。
///
/// # Safety
/// 同 `xianhost_uninstall`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_uninstall_force(
    plugins_root: *const c_char,
    id: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "安装目录为空")),
    };
    let id_s = match read_str(id) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "id 为空")),
    };
    unsafe { uninstall_common(&root, &id_s, true, out, out_len) }
}

unsafe fn uninstall_common(
    root: &str,
    id: &str,
    force: bool,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let r = catch_unwind(AssertUnwindSafe(|| {
        if force {
            host_core::install::uninstall_force(std::path::Path::new(root), id)
        } else {
            host_core::install::uninstall(std::path::Path::new(root), id)
        }
    }))
    .unwrap_or_else(|_| Err(host_core::install::InstallError::Io("卸载时宿主侧 panic".into())));
    let s = match r {
        Ok(()) => r#"{"ok":true}"#.to_string(),
        Err(e) => fail_json(e.code(), &e.to_string()),
    };
    write_out(out, out_len, &s)
}

/// 清掉安装器留下的 `.tmp-*` / `.trash-*`。
///
/// # Safety
/// 同 `xianhost_list`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_cleanup(
    plugins_root: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(312, "安装目录为空")),
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        host_core::install::clean_residue(std::path::Path::new(&root))
    }))
    .unwrap_or_else(|_| Err(host_core::install::InstallError::Io("清残留时宿主侧 panic".into())));
    let s = match r {
        Ok(names) => {
            let items: Vec<String> = names
                .iter()
                .map(|n| serde_json::to_string(n).unwrap_or_else(|_| "\"\"".into()))
                .collect();
            format!(r#"{{"ok":true,"removed":[{}]}}"#, items.join(","))
        }
        Err(e) => fail_json(e.code(), &e.to_string()),
    };
    write_out(out, out_len, &s)
}

// ---------- 用户授权（判定全在 host-core::grant）----------
//
// 三个导出对应「查 / 决定 / 审计」：Dart 侧没有桌面对话框那套，所以状态
// 必须能单独查出来交给界面渲染。**判定一行都不在这里** —— 「权限变了要重问」
// 如果写在载体层，桌面和手机会各自演化成两套规则。

/// 从安装目录读一份校验过的 manifest。
///
/// 为什么不信调用方传进来的 manifest：授权记录的意义是「同意的是**磁盘上
/// 这个插件**的权限」。如果允许宿主把一份改过的 manifest 传进来算同意，
/// 那这份记录只能证明「宿主当时那么说」，不能证明插件要什么。
fn installed_manifest(plugins_root: &str, id: &str) -> Result<PluginManifest, String> {
    // id 会拼进路径，按不可信输入处理（与 uninstall 同一套判断）。
    if id.is_empty() || id.starts_with('.') || id.contains('/') || id.contains('\\') {
        return Err(format!("id 非法: {id}"));
    }
    let p = std::path::Path::new(plugins_root).join(id).join("manifest.json");
    let text = std::fs::read_to_string(&p).map_err(|e| format!("读 {p:?}: {e}"))?;
    let raw: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("manifest 不是合法 JSON: {e}"))?;
    validate_manifest(&raw, "0.1.0").map_err(|e| e.message)
}

fn consent_json(id: &str, version: &str, c: &host_core::grant::Consent) -> String {
    use host_core::grant::Consent;
    let (state, added, removed, at) = match c {
        Consent::Granted => ("granted", Vec::new(), Vec::new(), 0u64),
        Consent::Denied { decided_at_unix } => ("denied", Vec::new(), Vec::new(), *decided_at_unix),
        Consent::Needed { added, removed } => ("needed", added.clone(), removed.clone(), 0u64),
    };
    let arr = |v: &[String]| {
        let items: Vec<String> = v
            .iter()
            .map(|s| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()))
            .collect();
        format!("[{}]", items.join(","))
    };
    format!(
        r#"{{"ok":true,"state":"{state}","pluginId":{},"version":{},"added":{},"removed":{},"decidedAtUnix":{at}}}"#,
        serde_json::to_string(id).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(version).unwrap_or_else(|_| "\"\"".into()),
        arr(&added),
        arr(&removed),
    )
}

/// 查授权状态。答见 `consent_json`；读不出 manifest 返回 code 313。
///
/// # Safety
/// 指针须为有效的 NUL 结尾 UTF-8；`out` 可写 `out_len` 字节。
#[no_mangle]
pub unsafe extern "C" fn xianhost_consent(
    plugins_root: *const c_char,
    id: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(313, "安装目录为空")),
    };
    let id_s = match read_str(id) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(313, "id 为空")),
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        let m = installed_manifest(&root, &id_s)?;
        let store = host_core::grant::GrantStore::load(std::path::Path::new(&root));
        Ok::<String, String>(consent_json(&id_s, &m.version, &store.consent(&m)))
    }))
    .unwrap_or_else(|_| Err("查授权状态时宿主侧 panic".into()));
    let s = match r {
        Ok(s) => s,
        Err(e) => fail_json(313, &e),
    };
    write_out(out, out_len, &s)
}

/// 记录用户的决定（`allow != 0` → 同意，否则拒绝）。
///
/// 答 `{"ok":true,"state":..,"fingerprint":..,"decidedAtUnix":..}`。
/// 写盘失败是 313 —— 这时候**不能**回「已同意」：用户以为同意了，
/// 下次启动却按「没记录」拒绝加载，两次界面说法不一致。
///
/// # Safety
/// 同 `xianhost_consent`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_grant(
    plugins_root: *const c_char,
    id: *const c_char,
    allow: u32,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(313, "安装目录为空")),
    };
    let id_s = match read_str(id) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(313, "id 为空")),
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        let m = installed_manifest(&root, &id_s)?;
        let rootp = std::path::Path::new(&root);
        let mut store = host_core::grant::GrantStore::load(rootp);
        let rec = if allow != 0 { store.grant(&m) } else { store.deny(&m) };
        store.save(rootp).map_err(|e| format!("保存授权记录: {e}"))?;
        Ok::<String, String>(format!(
            r#"{{"ok":true,"state":"{}","fingerprint":{},"decidedAtUnix":{}}}"#,
            if rec.granted { "granted" } else { "denied" },
            serde_json::to_string(&rec.perms_fingerprint).unwrap_or_else(|_| "\"\"".into()),
            rec.decided_at_unix
        ))
    }))
    .unwrap_or_else(|_| Err("记录授权时宿主侧 panic".into()));
    let s = match r {
        Ok(s) => s,
        Err(e) => fail_json(313, &e),
    };
    write_out(out, out_len, &s)
}

/// 列出全部授权记录（设置页「我同意过什么」/ 审计）。
///
/// 答 `{"ok":true,"grants":[{pluginId,version,granted,fingerprint,decidedAtUnix,declared}],"loadError":..}`。
/// `loadError` 非空表示记录文件本身有问题（读不了/被手改）—— 这时 `grants`
/// 是空表或已剔除坏记录，看起来和「从来没同意过」一模一样，所以必须单独报。
///
/// # Safety
/// 同 `xianhost_consent`。
#[no_mangle]
pub unsafe extern "C" fn xianhost_grants(
    plugins_root: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let root = match read_str(plugins_root) {
        Some(s) if !s.is_empty() => s,
        _ => return write_out(out, out_len, &fail_json(313, "安装目录为空")),
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        host_core::grant::GrantStore::load(std::path::Path::new(&root))
    }))
    .unwrap_or_else(|_| host_core::grant::GrantStore::default());
    let items: Vec<String> = r
        .grants
        .iter()
        .map(|g| {
            format!(
                r#"{{"pluginId":{},"version":{},"granted":{},"fingerprint":{},"decidedAtUnix":{},"declared":{}}}"#,
                serde_json::to_string(&g.plugin_id).unwrap_or_else(|_| "\"\"".into()),
                serde_json::to_string(&g.version).unwrap_or_else(|_| "\"\"".into()),
                g.granted,
                serde_json::to_string(&g.perms_fingerprint).unwrap_or_else(|_| "\"\"".into()),
                g.decided_at_unix,
                serde_json::to_string(&g.declared).unwrap_or_else(|_| "null".into()),
            )
        })
        .collect();
    let s = format!(
        r#"{{"ok":true,"grants":[{}],"loadError":{}}}"#,
        items.join(","),
        match &r.load_error {
            Some(e) => serde_json::to_string(e).unwrap_or_else(|_| "null".into()),
            None => "null".into(),
        }
    );
    write_out(out, out_len, &s)
}
