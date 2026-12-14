//! 内嵌插件位的生成物 —— 由 `LandcClientFrame/tooling/gen-embed.sh` 写，不要手改。
//!
//! 内嵌的是 `landc.note`。宿主对「你是谁」一无所知：它只认这个 crate 里的
//! 三个 ABI 符号和两份常量，这正是 ABI v3 那句「插件不知道自己在哪种宿主里」的对称面。

// 契约里的规范类型是 `unsafe extern "C" fn`，但插件作者可以写安全版（hello-plugin
// 与 note-plugin 都是），两者都能 coerce。这里不猜作者写的是哪种。
#![allow(unused_unsafe)]

pub use plugin::{plugin_dispose, plugin_init_v3, plugin_invoke};

/// 插件 manifest 的**原文**（宿主按它建安装记录、读 exports 与 permissions）。
pub const MANIFEST_JSON: &str = include_str!("Z:/software/conding/project/repos/LandcNote/rust/note-plugin/manifest.json");

/// 面板等随包资源：与 zip 里装的**同一份文件**。
pub const FILES: &[(&str, &str)] = &[
    ("webui/index.html", include_str!("Z:/software/conding/project/repos/LandcNote/rust/note-plugin/webui/index.html")),
];
