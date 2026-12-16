//! 插件权限（`manifest.permissions`）边界 —— D141 票清后只剩这组。
//!
//! 原来还有「票与 permissions 的交界」一组（票收窄/扩权/坏票/白名单不被票收窄）；
//! 个人工作台无授权票，那组随票一起删了。这里留的是 manifest 闸门本身。

use host_core::manifest::Permissions;
use host_core::perm::{self, Caller};
use serde_json::{json, Value};

fn perms(json_perms: Value) -> Permissions {
    serde_json::from_value(json_perms).expect("权限 JSON 不合法")
}

#[test]
fn manifest_gate_denies_undeclared_namespace() {
    // 只声明了 fs:read 的插件调 fs.write
    let p = perms(json!({ "fs": ["read"] }));
    let err = perm::check(&p, "fs.write", &json!({ "path": "a.txt", "content": "x" }))
        .expect_err("没声明 fs:write 就该拒");
    assert_eq!(err.code(), "PERMISSION_DENIED", "码要对插件稳定");
    assert!(
        err.message().contains("fs"),
        "报错要点名命名空间，实际：{}",
        err.message()
    );

    // 同一个 manifest 走生产入口（system 身份）结论必须一样 ——
    // 两份实现不一致就等于「测试通过、线上放行」。
    let d = Caller::system()
        .authorize(&p, "fs.write", &json!({}))
        .expect_err("system 身份也要过能力闸门");
    assert_eq!(d.code(), "PERMISSION_DENIED");
}

#[test]
fn system_caller_follows_manifest_permissions() {
    // 没有票的概念：manifest 允许的就放行
    let p = perms(json!({ "fs": ["own"] }));
    Caller::system()
        .authorize(&p, "fs.write", &json!({ "path": "a.txt", "content": "x" }))
        .expect("本地身份不该被拒");

    // 没声明的命名空间仍拒
    let err = Caller::system()
        .authorize(&p, "http.get", &json!({ "url": "https://example.com" }))
        .expect_err("没声明 http 就该拒");
    assert_eq!(err.code(), "PERMISSION_DENIED", "{}", err.message());
}

/// D145：note-plugin 的 manifest.permissions.fs = ["own_data_dir"] ——
/// 存储走 `host_call` 的 fs.stat / fs.read / fs.write，三个 op 都得过闸门。
#[test]
fn own_data_dir_allows_fs_read_write_stat() {
    let p = perms(json!({ "fs": ["own_data_dir"], "ui": ["panel"] }));
    for op in ["stat", "read", "write"] {
        Caller::system()
            .authorize(&p, &format!("fs.{op}"), &json!({}))
            .unwrap_or_else(|d| panic!("fs.{op} 该放行：{} {}", d.code(), d.message()));
    }
    // 没声明的命名空间仍然拒（正对照：不是「有 fs 权限就全通」）
    let d = Caller::system()
        .authorize(&p, "http.get", &json!({"url": "https://example.com"}))
        .expect_err("http 没声明就该拒");
    assert_eq!(d.code(), "PERMISSION_DENIED");
}
