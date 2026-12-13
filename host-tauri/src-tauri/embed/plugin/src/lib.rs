//! 内嵌插件的占位 —— 由 `LandcClientFrame/tooling/gen-embed.sh` 覆写。
//!
//! 这个文件存在的唯一原因是「让报错说人话」：`--features embed-external` 时
//! `embedded_plugins.rs` 会引用 `embed_plugin::MANIFEST_JSON` / `FILES` /
//! `plugin_init_v3` 三个名字。占位版不提供它们，缺了就直接报「找不到符号」，
//! 而那句话不会告诉任何人「你该先跑一次生成器」。这里把它换成一句能照着做的。

compile_error!(
    "内嵌插件还没生成：先跑 `bash LandcClientFrame/tooling/gen-embed.sh <插件目录> <本宿主目录>`，\
     再 `cargo build --features embed-external`。\
     占位 crate 不提供 MANIFEST_JSON / FILES / plugin_init_v3 —— 那是生成器的事。"
);
