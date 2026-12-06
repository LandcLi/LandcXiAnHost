//! 桌面宿主的插件加载器 —— `host-core::plugin` 的薄包装。
//!
//! 缓冲区协议、信封解析、v3/v2 回退、扩容重试全在 `host-core` 里，
//! 与移动宿主共用同一份。这里只负责桌面独有的一件事：
//! **为每个插件分配一个 `HostCallCtx`（带 HostApi + permissions），
//! 并把 trampoline 交给核心。**
//!
//! 历史：这段代码以前是 loader.rs 自己实现的（约 240 行，含自己的
//! InvokeEnvelope 与扩容协议）。移动端接入时如果照抄一遍，就会有两份
//! 「缓冲区不足怎么办」的答案 —— 这正是抽 core 的原因。

use crate::host_api::{HostApi, HostCallCtx, HostCallFn};
use host_core::manifest::Permissions;
use host_core::plugin::{HostBridge, PluginInstance};
use serde_json::Value;
use std::sync::Arc;

pub use host_core::plugin::{InvokeEnvelope, InvokeError};

/// 一个已加载的插件。持有插件与它的宿主 ctx。
pub struct PluginLoader {
    inner: PluginInstance,
    /// `HostCallCtx` 的裸指针地址。必须在 `inner` dispose 之后才释放 ——
    /// 插件可能在 dispose 里调 host_call。
    ctx_addr: Option<usize>,
    pub loaded_at: u64,
    pub abi: u32,
}

impl PluginLoader {
    /// 加载插件二进制。v3 优先、v2 回退由核心决定。
    pub fn load(
        binary_path: &str,
        data_dir: &str,
        config_json: &str,
        plugin_id: &str,
        host_api: Arc<HostApi>,
        perms: Permissions,
    ) -> Result<Self, String> {
        let ctx_box = Box::new(HostCallCtx {
            plugin_id: plugin_id.to_string(),
            host_api,
            perms,
        });
        let ctx_addr = Box::into_raw(ctx_box) as usize;

        let bridge = HostBridge {
            ctx: ctx_addr,
            call: crate::host_api::host_call_trampoline as HostCallFn,
        };

        match PluginInstance::load(binary_path, data_dir, config_json, bridge) {
            Ok(inner) => {
                let abi = inner.abi;
                Ok(Self { inner, ctx_addr: Some(ctx_addr), loaded_at: current_ts(), abi })
            }
            Err(e) => {
                // init 失败：插件没活下来，ctx 立即回收
                unsafe { drop(Box::from_raw(ctx_addr as *mut HostCallCtx)) };
                Err(e.to_string())
            }
        }
    }

    pub fn invoke(&mut self, method: &str, params: Value) -> InvokeEnvelope {
        self.inner.invoke(method, params)
    }

    /// 供 host_api 注册跨插件调用路由
    pub fn fn_invoke_ptr(&self) -> crate::host_api::PluginInvokeFn {
        self.inner.invoke_fn()
    }

    /// 先让插件 dispose（可能反向调宿主），再释放 ctx。顺序不可换。
    pub fn dispose(&mut self) {
        self.inner.dispose();
        self.release_ctx();
    }

    fn release_ctx(&mut self) {
        if let Some(addr) = self.ctx_addr.take() {
            unsafe { drop(Box::from_raw(addr as *mut HostCallCtx)) };
        }
    }
}

impl Drop for PluginLoader {
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.inner.dispose();
            self.release_ctx();
        }));
    }
}

fn current_ts() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
