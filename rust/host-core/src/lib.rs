//! XiAnHost 宿主核心。
//!
//! 这里是「宿主」与「插件」之间唯一的那份实现：
//!
//! - `manifest`：manifest 的形状、校验、权限解析（纯数据，无平台依赖）
//! - `deps`：依赖图与拓扑排序（纯逻辑）
//! - `install`：插件安装（.zip → 目录 + 通过校验的 manifest，含 zip-slip 防护）
//! - `grant`：用户授权记录（同意/拒绝落盘，绑定权限指纹而非版本）
//! - `perm`：`host_call` 的权限闸门（方法级 + 参数级，两端唯一的判据）
//! - `plugin`：dlopen + ABI v2/v3 调用 + 缓冲区协议
//!
//! **`host_call` 不在这里实现，是注入的。** 桌面宿主传自己的 Rust 实现
//! （`host-tauri` 的 `HostCallCtx` + trampoline），移动宿主传 Dart 的
//! `NativeCallable`。核心只负责把这对 `(ctx, 函数指针)` 原样交给插件，
//! 插件调回来时宿主自己认得自己的 ctx —— 所以两端可以是完全不同的宿主实现。
//!
//! 这份切分的价值不在代码行数，在**边界**：插件看到的 C ABI 只有一份定义，
//! 两端不会各自漂移成「桌面能调、移动调不到」的两套契约。

pub mod deps;
pub mod grant;
pub mod install;
pub mod manifest;
pub mod path;
pub mod perm;
pub mod plugin;

pub use grant::{Consent, Grant, GrantStore};
pub use perm::{check as check_host_call, Denial, ALWAYS_ALLOWED, NAMESPACES};
pub use plugin::{HostBridge, HostCallFn, HostErrorCode, InvokeEnvelope, InvokeError, PluginInstance};
