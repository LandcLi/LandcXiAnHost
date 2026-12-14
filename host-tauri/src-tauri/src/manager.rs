//! 转发层（D123）：实现已搬到 `rust/host-runtime`，GUI 与 CLI 共用同一份。
//!
//! 留这个文件而不是改遍全仓的 `crate::manager::` 引用：`commands.rs` 1205 行里有 30 多处，
//! 逐个改是纯噪音。这里**没有一行逻辑** —— 除了把建窗入口也挂回来：
//! 建窗是宿主的事（运行时只产 `PreparedWindow`），实现见 `src/window.rs`。

pub use host_runtime::manager::*;

// `commands.rs` 里调的是 `crate::manager::create_plugin_window`，保持路径不变。
pub use crate::window::create_plugin_window;
