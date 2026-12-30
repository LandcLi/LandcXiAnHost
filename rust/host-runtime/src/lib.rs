//! 宿主运行时：插件纳管与资源代管，**不依赖任何 UI 框架**（D123）。
//!
//! 谁在用它：
//! - `host-tauri`（桌面宿主）：注入 `TauriWindows` 实现，窗口由它自己建；
//! - `host-cli`（命令行）：注入 `NoWindows`，同一套纳管逻辑跑在无图形会话里。
//!
//! 为什么拆出来：纳管逻辑（安装 / 卸载 / 授权 / 自动加载 / 加载与调用）只允许一份实现。
//! 它原先住在 host-tauri 里，于是「给 CLI 用」只有两条路 —— 把整条 Tauri 依赖链拖进 CLI
//! （Linux 无显示服务器上编不动），或者抄一份（第二套实现）。两条都不可接受。
//!
//! 边界：这里**不做窗口、不做 IPC、不认识 Tauri 命令**。建窗是宿主的事，
//! 运行时只产出 `PreparedWindow` 这类纯数据。

pub mod cloud;
pub mod embedded_plugins;
pub mod fetch;
pub mod host_api;
pub mod loader;
pub mod manager;
pub mod ui_extension;
pub mod workspace;

pub use manager::{
    DependencyInfo, DependentInfo, NoWindows, PluginDetail, PluginManager, PluginSummary,
    PreparedWindow, WindowOps,
};
