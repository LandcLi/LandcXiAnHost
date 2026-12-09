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
//! **`host_call` 的实现分两层。** 纯 std、与平台无关的那部分（`fs`、`kv`）
//! 在 `hostcall` 里，两端共用一份 —— 否则「桌面有、移动没有」会长期没人发现，
//! 因为声明了 `permissions.fs` 的插件在移动端只会拿到 `NOT_IMPLEMENTED`。
//! 其余依赖平台/UI 的命名空间（`db`/`http`/`clipboard`/`notify`/`ui`/`plugin`）
//! 仍然是**注入**的：桌面传自己的 Rust 实现，移动传 Dart 的 `NativeCallable`。
//! 核心只负责把这对 `(ctx, 函数指针)` 原样交给插件。
//!
//! 这份切分的价值不在代码行数，在**边界**：插件看到的 C ABI 只有一份定义，
//! 两端不会各自漂移成「桌面能调、移动调不到」的两套契约。

pub mod deps;
pub mod embedded;
pub mod grant;
pub mod hostcall;
pub mod install;
pub mod manifest;
pub mod path;
pub mod perm;
pub mod plugin;
pub mod revocation;

pub use grant::{Consent, Grant, GrantStore};
pub use hostcall::{CoreHost, FsHost, HostCallError, KvHost, LocalHosts};
pub use perm::{check as check_host_call, Denial, ALWAYS_ALLOWED, NAMESPACES};
pub use plugin::{HostBridge, HostCallFn, HostErrorCode, InvokeEnvelope, InvokeError, PluginInstance, StaticAbi};
pub use embedded::{EmbeddedPlugin, materialize as materialize_embedded};
