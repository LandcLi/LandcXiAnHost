//! 内嵌插件的占位 —— 由 `LandcClientFrame/tooling/gen-embed.sh` 覆写。
//!
//! 这个文件存在的唯一原因是「让报错说人话」：应用壳（`host-app`）打开
//! `host-runtime/embed-external` 时，`embedded_plugins.rs` 会引用生成的
//! `embed_plugin::all()`。占位版不提供它，缺了就直接报「找不到符号」，
//! 而那句话不会告诉任何人「你该先跑一次生成器」。这里把它换成一句能照着做的。

compile_error!(
    "内嵌插件还没生成：先跑 `bash LandcClientFrame/tooling/gen-app.sh <插件目录> [宿主目录]`\
     （或 `gen-embed.sh` 只生成内嵌位），再 `cargo build --features custom-protocol`。\
     占位 crate 不提供 all() —— 那是生成器的事；宿主 host-tauri 本身不内嵌插件。"
);
