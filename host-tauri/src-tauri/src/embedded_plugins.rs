//! 编译期内嵌插件表。
//!
//! 默认是**空的**：产品构建不内嵌任何插件（插件应当由用户安装，D068 的
//! 「独立桌面程序」是一种发行形态，不是默认形态）。打开 `embed-note` feature
//! 才把 LandcNote 那一个插件编进来 —— 这是验证「换个链接目标」的第三条产物，
//! 不是产品默认行为。
//!
//! manifest 与面板页都用 `include_str!` 从 LandcNote 仓里取**同一份文件**：
//! `tooling/pack-plugin.sh` 打的 zip 里装的也是这两份。两份文本一旦分叉，
//! 「同一个插件工程」这句话就不成立了，所以宁可在编译期就把它们绑在一起。

use host_core::EmbeddedPlugin;

#[cfg(feature = "embed-note")]
pub fn all() -> Vec<EmbeddedPlugin> {
    vec![EmbeddedPlugin {
        manifest_json: include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../LandcNote/rust/note-plugin/manifest.json"
        )),
        files: &[(
            "webui/panel.html",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../LandcNote/rust/note-plugin/webui/panel.html"
            )),
        )],
        abi: host_core::StaticAbi::v3(
            note_plugin::plugin_init_v3,
            note_plugin::plugin_invoke,
            note_plugin::plugin_dispose,
        ),
    }]
}

#[cfg(not(feature = "embed-note"))]
pub fn all() -> Vec<EmbeddedPlugin> {
    Vec::new()
}
