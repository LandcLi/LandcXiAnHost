//! 编译期内嵌插件表 —— `host-app`（插件自己的应用壳，② 形态）专用。
//!
//! 默认是**空的**：宿主 `host-tauri`（① 形态）不内嵌任何插件，插件由用户装 zip。
//! 只有应用壳 `host-app` 在依赖里显式打开 `host-runtime/embed-external`，把
//! 「主插件 + `manifest.dependencies`」静态链进同一个 exe。
//!
//! 内嵌位是固定路径 `host-tauri/src-tauri/embed/plugin`，内容由
//! `LandcClientFrame/tooling/gen-embed.sh` 生成（仓库里留的是 `compile_error!`
//! 占位版）。宿主对它内嵌的是谁一无所知：只认 `all()` 交回的三项
//! （manifest 原文 / 随包资源 / 三个 ABI 函数指针）。
//!
//! D153 之前这里还有一条写死 `note-plugin` 的历史路径（`--features embed-note`，
//! 把 note 直接 `include_str!` 进宿主 exe）。「第三种形态」删除后一并清掉：
//! 内嵌只有应用壳这一条路，且对任意插件成立。

use host_core::EmbeddedPlugin;

/// 内嵌表：通用生成位（主插件在前，其后是递归解析出的依赖插件）。
#[cfg(feature = "embed-external")]
pub fn all() -> Vec<EmbeddedPlugin> {
    embed_plugin::all()
}

/// 没开 `embed-external`（宿主 ① 形态 / CLI / 移动端 core）：没有任何内嵌插件。
#[cfg(not(feature = "embed-external"))]
pub fn all() -> Vec<EmbeddedPlugin> {
    Vec::new()
}
