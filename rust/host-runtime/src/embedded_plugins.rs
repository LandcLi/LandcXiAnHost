//! 编译期内嵌插件表。
//!
//! 默认是**空的**：产品构建不内嵌任何插件（插件应当由用户安装，D068 的
//! 「独立桌面程序」是一种发行形态，不是默认形态）。
//!
//! 有两条路把插件编进来，都是验证「换个链接目标」的第三条产物，不是产品默认行为：
//!
//! | feature | 内嵌谁 | 谁决定 |
//! |---|---|---|
//! | `embed-note` | `LandcNote` 的 note-plugin | 宿主写死（历史路径，保留） |
//! | `embed-external` | `embed/plugin` 里那个 crate 的宿主 | **生成器决定**（通用路径） |
//!
//! 通用路径存在的理由：「打包成桌面程序」如果不能对**任意**插件成立，那就只是
//! 给某一个应用开的后门。宿主这里只认一个固定路径与三个名字
//! （`MANIFEST_JSON` / `FILES` / `plugin_init_v3`…），对插件是谁一无所知 ——
//! 这与插件侧的对称：插件也不知道自己在哪种宿主里跑（D068 / ABI v3）。
//!
//! manifest 与面板页都用 `include_str!` / 生成器注入的方式取**同一份文件**：
//! `tooling/pack-plugin.sh` 打的 zip 里装的也是这几份。两份文本一旦分叉，
//! 「同一个插件工程」这句话就不成立了，所以宁可在编译期就把它们绑在一起。

use host_core::EmbeddedPlugin;

// ---- 通用路径优先 ----
// 两个 feature 同时开时只有一份 `all()` 能存在（否则重复定义），这里让通用路径说话。
#[cfg(feature = "embed-external")]
pub fn all() -> Vec<EmbeddedPlugin> {
    vec![EmbeddedPlugin {
        manifest_json: embed_plugin::MANIFEST_JSON,
        files: embed_plugin::FILES,
        abi: host_core::StaticAbi::v3(
            embed_plugin::plugin_init_v3,
            embed_plugin::plugin_invoke,
            embed_plugin::plugin_dispose,
        ),
    }]
}

#[cfg(all(feature = "embed-note", not(feature = "embed-external")))]
pub fn all() -> Vec<EmbeddedPlugin> {
    vec![EmbeddedPlugin {
        manifest_json: include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../LandcNote/rust/note-plugin/manifest.json"
        )),
        files: &[(
            // D124：桌面端=插件端，界面只有一份 `webui/index.html`
            // （独立窗口与底部面板都加载它，靠容器宽度自适应）。
            "webui/index.html",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../LandcNote/rust/note-plugin/webui/index.html"
            )),
        )],
        abi: host_core::StaticAbi::v3(
            note_plugin::plugin_init_v3,
            note_plugin::plugin_invoke,
            note_plugin::plugin_dispose,
        ),
    }]
}

#[cfg(all(not(feature = "embed-note"), not(feature = "embed-external")))]
pub fn all() -> Vec<EmbeddedPlugin> {
    Vec::new()
}
