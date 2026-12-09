//! manifest 校验的契约测试。
//!
//! 这些代码从 `host-tauri` 搬进 `host-core` 时**一条测试都没有** —— 而
//! `validate_manifest` 是宿主里最像「门禁」的东西：它决定一个插件能不能装。
//! 搬完不钉，等于把「它能用」当成搬家自带的。
//!
//! 钉的重点不是「合法 manifest 能过」，是**每条拒绝路径各自的理由**：
//! 一条断言覆盖多个失败原因时，改动其中一条会静默通过。

use host_core::manifest::{current_platform, http_allowed, validate_manifest, Permissions};
use host_core::manifest::PluginManifest as HostManifest;
use serde_json::{json, Value};

fn platform() -> &'static str {
    current_platform()
}

fn valid_manifest() -> Value {
    json!({
        "id": "landc.test-echo",
        "name": "Echo 测试插件",
        "version": "0.1.0",
        "platforms": [platform()],
        "entry": "index.html",
        "binary": { platform(): "native/echo.dll" },
        "abi": 3,
    })
}

#[test]
fn accepts_a_minimal_valid_manifest() {
    let m = validate_manifest(&valid_manifest(), "0.1.0").expect("最小 manifest 应当通过");
    assert_eq!(m.id, "landc.test-echo");
    assert_eq!(m.version, "0.1.0");
    assert_eq!(m.abi, 3);
    assert!(m.permissions.is_empty());
}

#[test]
fn rejects_each_required_field_separately() {
    // 缺字段的理由必须各不相同：合成一条断言时，删掉其中一条检查不会被发现
    for (field, expect) in [
        ("id", "id"),
        ("name", "name"),
        ("version", "version"),
        ("platforms", "platforms"),
        ("entry", "entry"),
        ("binary", "binary"),
    ] {
        let mut v = valid_manifest();
        v.as_object_mut().unwrap().remove(field);
        let err = validate_manifest(&v, "0.1.0").expect_err(&format!("缺 {field} 应当被拒"));
        assert!(
            err.to_string().contains(expect),
            "缺 {field} 的报错应提到它，实际: {err}"
        );
    }
}

#[test]
fn rejects_illegal_id_shapes() {
    for bad in ["Landc.Test", "landc test", "", "landc/echo"] {
        let mut v = valid_manifest();
        v["id"] = json!(bad);
        assert!(
            validate_manifest(&v, "0.1.0").is_err(),
            "id={bad:?} 不该通过（大写/空格/斜杠/空都不行）"
        );
    }
    // 正对照：合法 id 必须还能过，否则上面四条「都拒绝」可能只是恒拒绝。
    // 注：`landc..echo` 当前**是允许的**（is_valid_id 只管字符集与首字符），
    // 它不做路径拼接，不构成风险 —— 不把「我觉得难看」写成判据。
    let mut ok = valid_manifest();
    ok["id"] = json!("landc.demo-echo");
    assert!(validate_manifest(&ok, "0.1.0").is_ok());
}

#[test]
fn rejects_non_semver_version() {
    for bad in ["1.0", "v1.0.0", "", "1"] {
        let mut v = valid_manifest();
        v["version"] = json!(bad);
        assert!(validate_manifest(&v, "0.1.0").is_err(), "version={bad:?} 不该通过");
    }
    // 预发布是合法 semver，实现也允许 —— 钉住这个选择，避免以后被当成 bug「修掉」
    let mut pre = valid_manifest();
    pre["version"] = json!("1.0.0-beta.1");
    assert!(validate_manifest(&pre, "0.1.0").is_ok(), "预发布版本应被接受");
}

#[test]
fn rejects_abi_newer_than_host() {
    let mut v = valid_manifest();
    v["abi"] = json!(99);
    let err = validate_manifest(&v, "0.1.0").expect_err("ABI 高于宿主必须拒绝");
    assert!(err.to_string().contains("ABI"), "{err}");
}

#[test]
fn rejects_other_platform_and_missing_binary_for_this_one() {
    let mut v = valid_manifest();
    v["platforms"] = json!(["plan9"]);
    assert!(validate_manifest(&v, "0.1.0").is_err(), "不支持的平台应被拒");

    let mut v = valid_manifest();
    v["binary"] = json!({ "plan9": "x.dll" });
    assert!(validate_manifest(&v, "0.1.0").is_err(), "缺本平台 binary 应被拒");
}

#[test]
fn rejects_entry_path_traversal() {
    let mut v = valid_manifest();
    v["entry"] = json!("../etc/passwd");
    assert!(validate_manifest(&v, "0.1.0").is_err(), "entry 不得包含 ..");
}

#[test]
fn enforces_min_host_version() {
    let mut v = valid_manifest();
    v["minHostVersion"] = json!("9.0.0");
    assert!(validate_manifest(&v, "0.1.0").is_err(), "宿主太旧应被拒");

    v["minHostVersion"] = json!("0.0.9");
    assert!(validate_manifest(&v, "0.1.0").is_ok(), "宿主够新应通过");
}

// ---- 权限：声明与执行必须对得上 ----

#[test]
fn http_permission_matches_exact_and_glob() {
    // http 的列表存的是**目标**（域名），不是操作名。所以：
    //   - 方法级 `allows("http", "get")` 只要列表非空就过；
    //   - 真正的判定在参数级 `http_allowed(列表, url)`，按 host 比。
    // 这条原来拿域名当 op 传给 allows，等于在验一个不该存在的用法 ——
    // 真实链路上 url 是参数，不是 op。
    let p: Permissions = serde_json::from_value(json!({
        "http": ["api.github.com", "*.example.com"]
    }))
    .unwrap();
    assert!(p.allows("http", "get"), "方法级：列表非空即过，url 维度在参数级");
    assert!(http_allowed(&p.http, "https://api.github.com/user"));
    assert!(http_allowed(&p.http, "https://cdn.example.com/x"), "glob 后缀应匹配");
    assert!(!http_allowed(&p.http, "https://evil.com"));
    assert!(!http_allowed(&p.http, "https://example.com"), "glob 不该匹配裸域");
    // 路径里出现域名不算命中
    assert!(!http_allowed(&p.http, "https://evil.com/api.github.com"));
}

#[test]
fn empty_namespace_denies_everything() {
    let p = Permissions::default();
    assert!(!p.allows("http", "api.github.com"));
    assert!(!p.allows("db", "query"));
    assert!(!p.allows_ui_component("statusBar"));
}

#[test]
fn ui_component_whitelist_is_actually_enforced() {
    // 这条是这次搬家时发现的真洞：原来 ui op 不看 perms.permissions.ui 的内容，
    // 只要列表非空就能注册任意组件。
    let only_status: Permissions = serde_json::from_value(json!({ "ui": ["statusBar"] })).unwrap();
    assert!(only_status.allows_ui_component("statusBar"));
    assert!(!only_status.allows_ui_component("panel"), "声明了 statusBar 不等于能注册 panel");
    assert!(!only_status.allows_ui_component("toolbar"));

    let own: Permissions = serde_json::from_value(json!({ "ui": ["own"] })).unwrap();
    assert!(own.allows_ui_component("statusBar"));
    assert!(own.allows_ui_component("panel"));

    let star: Permissions = serde_json::from_value(json!({ "ui": ["*"] })).unwrap();
    assert!(star.allows_ui_component("sidebar"));
}

#[test]
fn plugin_namespace_still_defers_target_check_to_caller() {
    // `allows("plugin", x)` 对任意 x 都为真 —— 这是设计（目标 id 由 plugin_op 二次校验）。
    // 钉住它，是为了防止有人误以为这里已经做了白名单判断。
    let p: Permissions = serde_json::from_value(json!({ "plugin": ["landc.crypto"] })).unwrap();
    assert!(p.allows("plugin", "call"));
    assert!(p.allows("plugin", "anything"), "命名空间层不做目标校验");
    assert!(!p.plugin.iter().any(|x| x == "landc.other"), "目标白名单本身只含声明项");
}

#[test]
fn 能过校验的_manifest_也能被直接反序列化() {
    // 这条防的是一类很隐蔽的分叉：`validate_manifest` 逐字段填默认值，
    // 而 `PluginManifest` 的 serde 定义是另一套规则。两套不一致时，
    // 「校验通过」的 manifest 在别处 `from_str::<PluginManifest>` 会失败，
    // 表现为「装好了但列表里显示成坏包」。
    let minimal = json!({
        "id": "landc.min",
        "name": "Min",
        "version": "1.0.0",
        "platforms": [current_platform()],
        "entry": "plugin.dll",
        "binary": { current_platform(): "plugin.dll" }
    });
    validate_manifest(&minimal, "0.1.0").expect("最小 manifest 该通过校验");
    let m: HostManifest = serde_json::from_value(minimal).expect("同一个 manifest 该能被 serde 读进来");
    assert_eq!(m.id, "landc.min");
    assert_eq!(m.description, "");
    assert_eq!(m.min_host_version, "");
}

// ---------------- requires：带票调用方的票要求（D101） ----------------

#[test]
fn parses_and_keeps_requires() {
    let mut v = valid_manifest();
    v["requires"] = json!({ "note.add": "note:write", "echo": "demo:read" });
    let m = validate_manifest(&v, "0.1.0").expect("requires 格式正确应当通过");
    assert_eq!(m.requires.get("note.add").map(String::as_str), Some("note:write"));
    // 键不要求带点：`echo` 这种裸方法名是合法的（夹具插件就是这样）
    assert_eq!(m.requires.get("echo").map(String::as_str), Some("demo:read"));
}

#[test]
fn rejects_malformed_requires() {
    for bad in [
        json!("note:read"),                       // 不是对象
        json!({ "note.add": "note" }),             // 缺动作
        json!({ "note.add": ":write" }),           // 资源空
        json!({ "note.add": "note:admin" }),       // 动作不在集合里
        json!({ "note.add": 3 }),                  // 值不是字符串
        json!({ " ": "note:read" }),               // 方法名空
    ] {
        let mut v = valid_manifest();
        v["requires"] = bad.clone();
        let err = validate_manifest(&v, "0.1.0")
            .expect_err(&format!("这个 requires 应当被拒：{bad}"));
        assert!(
            err.message.contains("requires"),
            "报错要点名 requires，实际：{}",
            err.message
        );
    }

    // 正对照：同样的位置放一个合法的，必须过 —— 否则上面六条可能只是
    // 「带 requires 就不收」，那更像一个 bug 而不是校验。
    let mut v = valid_manifest();
    v["requires"] = json!({ "note.add": "note:write" });
    validate_manifest(&v, "0.1.0").expect("合法 requires 应当通过");
}
