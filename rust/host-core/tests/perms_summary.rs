//! 权限摘要的契约：**声明了就一定要出现在给人看的文字里**。
//!
//! 这条约束以前既没有集中实现、也没有测试。桌面装插件的确认框里那段摘要
//! 是逐个字段手写的，唯独漏了 `ui` —— 于是一个只声明
//! `permissions.ui: ["statusBar"]` 的插件，弹窗显示「所需权限：（无）」。
//! 全链路一行报错都没有：`is_empty()` 说「非空」、`perm::check` 也照样按
//! `ui` 放行，只有**用户看到的那句话**是错的，而确认框是用户唯一的判断依据。
//!
//! 所以核心断言不是「fs 能拼出来」，而是**遍历 `NAMESPACES` 逐项验**：
//! 下次给 `Permissions` 加一个命名空间、只改了结构体和 `NAMESPACES`、
//! 忘了改 `groups()` 时，必须红。

use host_core::manifest::Permissions;
use host_core::NAMESPACES;
use serde_json::json;

fn one(ns: &str, items: &[&str]) -> Permissions {
    serde_json::from_value(json!({ ns: items }))
        .unwrap_or_else(|e| panic!("按命名空间 {ns} 构造 Permissions 失败: {e}"))
}

#[test]
fn every_declared_namespace_shows_up_in_summary() {
    for ns in NAMESPACES {
        let p = one(ns, &["x"]);
        // 前提：这些确实是「有权限」的，不是被当成空
        assert!(!p.is_empty(), "命名空间 {ns} 声明了却算空权限");
        let s = p.summary();
        assert!(
            s.contains(&format!("{ns}:{{x}}")),
            "命名空间 {ns} 没有出现在摘要里：{s:?}（用户看到的就是这句）"
        );
    }
}

#[test]
fn ui_only_plugin_is_not_reported_as_none() {
    // 这一条是上面那轮回归的原样复现：曾经唯一的答案就是「（无）」。
    let p = one("ui", &["statusBar"]);
    assert_eq!(p.summary(), "ui:{statusBar}");
    assert_ne!(p.summary(), "（无）");
}

#[test]
fn only_an_empty_declaration_is_reported_as_none() {
    assert_eq!(Permissions::default().summary(), "（无）");
    assert!(Permissions::default().groups().is_empty());
}

#[test]
fn group_order_follows_namespaces_and_skips_empty() {
    // 只声明 fs / ui，中间那些命名空间必须整组消失，且顺序稳定
    let p: Permissions = serde_json::from_value(json!({
        "ui": ["statusBar"],
        "fs": ["read", "write"],
    }))
    .unwrap();

    let names: Vec<&str> = p.groups().iter().map(|(ns, _)| *ns).collect();
    assert_eq!(names, vec!["fs", "ui"], "分组顺序应与 NAMESPACES 一致且跳过空组");
    assert_eq!(p.summary(), "fs:{read,write}、ui:{statusBar}");
}

#[test]
fn summary_carries_values_verbatim() {
    // 措辞是界面的事；core 只负责「声明了哪些」。插件写了两遍 `own` 就显示两遍 ——
    // 顺手去重会让「用户看见的」和「manifest 里写的」对不上。
    let p = one("http", &["*.github.com", "api.example.com"]);
    assert_eq!(p.summary(), "http:{*.github.com,api.example.com}");

    let dup = one("kv", &["own", "own"]);
    assert_eq!(dup.summary(), "kv:{own,own}");
}
