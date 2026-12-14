//! 转发层（D123）：实现已搬到 `rust/host-runtime`，GUI 与 CLI 共用同一份。
//!
//! 留这个文件而不是改遍全仓的 `crate::embedded_plugins::` 引用：`commands.rs` 有 30 多处，
//! 逐个改是纯噪音。这里**没有一行逻辑**，所以不构成第二份实现。

pub use host_runtime::embedded_plugins::*;
