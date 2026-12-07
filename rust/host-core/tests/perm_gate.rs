//! 权限闸门的契约测试。
//!
//! 这个文件的存在理由：闸门决定「插件能不能碰用户数据」，判断错一次就是
//! 数据泄漏或功能全废。所以每条放行都要配一条拒绝（否则「恒拒绝」也能全绿），
//! 每条拒绝都要配一条放行（否则「恒放行」也能全绿）。

use host_core::manifest::{validate_manifest, Permissions};
use host_core::perm::{check, split_method, Denial, ALWAYS_ALLOWED, NAMESPACES};
use serde_json::{json, Value};

fn perms(v: Value) -> Permissions {
    serde_json::from_value(v).expect("permissions 应当能反序列化")
}

fn allows(p: &Permissions, method: &str, params: Value) -> bool {
    check(p, method, &params).is_ok()
}

#[test]
fn 无声明时只有只读方法能过() {
    let p = Permissions::default();
    // 正对照：同一个空权限对象下，core.ping 必须过
    for m in ALWAYS_ALLOWED {
        assert!(
            allows(&p, m, json!({})),
            "{m} 属于无需声明的只读方法，空权限下也该放行"
        );
    }
    // 反向：任何需要声明的方法都必须拒
    for m in ["fs.read", "db.query", "clipboard.read", "notify.push", "kv.get"] {
        assert!(!allows(&p, m, json!({})), "{m} 没声明权限，不该放行");
    }
}

#[test]
fn core_前缀不是整段放行() {
    let p = Permissions::default();
    assert!(allows(&p, "core.ping", json!({})), "core.ping 是只读探活");
    // 这条是防「按前缀放行」的：core.secret 必须在放行名单外
    assert!(
        matches!(check(&p, "core.secret", &json!({})), Err(Denial::UnknownNs(ns)) if ns == "core"),
        "core.secret 不该被 core 前缀带过去"
    );
}

#[test]
fn 未知命名空间给出自己的码而不是笼统拒绝() {
    let p = Permissions::default();
    let e = check(&p, "shell.exec", &json!({})).unwrap_err();
    assert_eq!(e.code(), "UNKNOWN_NS");
    assert!(e.message().contains("shell"), "报错要带上拼错的名字: {}", e.message());
}

#[test]
fn 方法名畸形报_bad_method() {
    let p = perms(json!({"fs": ["own"]}));
    for bad in ["fs", "", ".read", "fs.", ".."] {
        let e = check(&p, bad, &json!({})).unwrap_err();
        assert_eq!(e.code(), "BAD_METHOD", "{bad:?} 应当报 BAD_METHOD");
    }
    assert_eq!(split_method("statusBar.create").unwrap(), ("statusBar", "create"));
}

#[test]
fn own_是宽匹配而显式条目是窄的() {
    let wide = perms(json!({"fs": ["own"]}));
    assert!(allows(&wide, "fs.read", json!({})), "own 覆盖读写");
    assert!(allows(&wide, "fs.write", json!({})));

    let narrow = perms(json!({"fs": ["read"]}));
    assert!(allows(&narrow, "fs.read", json!({})), "声明了 read 就该放 read");
    assert!(!allows(&narrow, "fs.write", json!({})), "没声明 write 不该放 write");
}

#[test]
fn http_按域名维度校验而不是列表非空即放() {
    let p = perms(json!({"http": ["*.github.com"]}));
    assert!(allows(&p, "http.get", json!({"url": "https://api.github.com/user"})));
    assert!(allows(&p, "http.get", json!({"url": "https://www.github.com/a"})));
    // 关键：列表非空不等于所有 url 都能过
    assert!(!allows(&p, "http.get", json!({"url": "https://evil.com/steal"})));

    let any = perms(json!({"http": ["*"]}));
    assert!(allows(&any, "http.post", json!({"url": "https://evil.com/x"})));

    // 缺 url 不得 panic，且按未命中处理（白名单模式下）
    assert!(!allows(&p, "http.get", json!({})));
    assert!(!allows(&p, "http.get", Value::Null));
}

#[test]
fn http_白名单不匹配沿用老码_url_not_allowed() {
    let p = perms(json!({"http": ["*.github.com"]}));
    let e = check(&p, "http.get", &json!({"url": "https://evil.com"})).unwrap_err();
    assert_eq!(e.code(), "URL_NOT_ALLOWED", "已有插件可能按这个码分支，不能趁重构改名");
    assert!(e.message().contains("evil.com"));
}

#[test]
fn plugin_调用按目标白名单校验() {
    let p = perms(json!({"plugin": ["landc.crypto"]}));
    assert!(allows(&p, "plugin.call", json!({"id": "landc.crypto", "method": "hash"})));
    assert!(!allows(&p, "plugin.call", json!({"id": "landc.other", "method": "x"})));
    // 缺 id 不得 panic
    assert!(!allows(&p, "plugin.call", json!({"method": "x"})));
}

#[test]
fn ui_按组件类型校验() {
    let p = perms(json!({"ui": ["statusBar"]}));
    assert!(allows(&p, "ui.statusBar.create", json!({})));
    // 这条就是本轮修的那个洞：ui 列表非空时，panel 也不能注册
    assert!(!allows(&p, "ui.panel.create", json!({})));
    assert!(!allows(&p, "ui.toolbar.add", json!({})));

    let own = perms(json!({"ui": ["own"]}));
    assert!(allows(&own, "ui.panel.create", json!({})), "own 表示本插件命名空间内任意组件");
}

#[test]
fn 每个命名空间都记得自己的声明列表() {
    // 防「新增命名空间忘了 declared_for」：报错里空列表会让作者以为没声明过
    // 每个命名空间都只声明一个**具体**条目：`own` 会宽匹配掉任意 op，
    // 那样 `X.__nope` 反而是放行的，就量不到 declared_for 了。
    let full = perms(json!({
        "db": ["read"], "fs": ["read"], "http": ["*.example.com"], "clipboard": ["write"],
        "notify": ["push"], "kv": ["get"], "plugin": ["landc.x"], "ui": ["statusBar"]
    }));
    for ns in NAMESPACES {
        let e = check(&full, &format!("{ns}.__nope"), &json!({})).unwrap_err();
        match e {
            Denial::NotAllowed { declared, .. } => {
                assert!(!declared.is_empty(), "{ns} 的声明列表不该是空的（declared_for 漏了？）");
            }
            Denial::UiComponent { declared, .. } | Denial::HttpUrl { declared, .. } => {
                assert!(!declared.is_empty(), "{ns} 的声明列表不该是空的");
            }
            Denial::PluginTarget { declared, .. } => {
                assert!(!declared.is_empty(), "{ns} 的声明列表不该是空的");
            }
            other => panic!("{ns}.__nope 的拒绝理由不该是 {other:?}"),
        }
    }
}

#[test]
fn 闸门与_manifest_校验口径一致() {
    // 权限对象通常来自 manifest。这里做一次端到端：从原始 JSON 校验出
    // Permissions，再拿它判 —— 保证「manifest 里写的」与「闸门读到的」是同一份。
    let raw = json!({
        "id": "landc.demo-echo",
        "name": "Demo Echo",
        "version": "0.1.0",
        "platforms": [host_core::manifest::current_platform()],
        "entry": "plugin.dll",
        "binary": { host_core::manifest::current_platform(): "plugin.dll" },
        "permissions": { "fs": ["own"], "ui": ["statusBar"] }
    });
    let m = validate_manifest(&raw, "0.1.0").expect("manifest 应当通过校验");
    assert!(allows(&m.permissions, "fs.read", json!({})));
    assert!(allows(&m.permissions, "ui.statusBar.show", json!({})));
    assert!(!allows(&m.permissions, "ui.panel.create", json!({})));
    assert!(!allows(&m.permissions, "http.get", json!({"url": "https://x.com"})));
}

#[test]
fn host_提取覆盖真实形态() {
    use host_core::manifest::host_of;
    let cases = [
        ("https://api.github.com/user", "api.github.com"),
        ("http://api.github.com", "api.github.com"),
        ("https://api.github.com:8443/x", "api.github.com"),
        ("https://user:pw@api.github.com/x", "api.github.com"),
        ("https://api.github.com?q=1", "api.github.com"),
        ("https://api.github.com#frag", "api.github.com"),
        ("//api.github.com/x", "api.github.com"),
        ("api.github.com/x", "api.github.com"),
        ("http://[::1]:8080/x", "[::1]"),
        ("", ""),
        ("https://", ""),
        ("https:///x", ""),
    ];
    for (url, want) in cases {
        assert_eq!(host_of(url), want, "host_of({url:?})");
    }
}

#[test]
fn http_白名单两种写法都认() {
    use host_core::manifest::http_allowed;
    let domain = vec!["*.github.com".to_string()];
    assert!(http_allowed(&domain, "https://api.github.com/x"));
    assert!(!http_allowed(&domain, "https://github.com.evil.com/x"), "后缀匹配不能被骗");
    assert!(!http_allowed(&domain, "https://evil.com/api.github.com/x"), "路径里出现域名不算");

    let prefix = vec!["https://api.github.com".to_string()];
    assert!(http_allowed(&prefix, "https://api.github.com/repos"));
    assert!(!http_allowed(&prefix, "https://api.github.com.evil.com/x"));

    let none: Vec<String> = vec![];
    assert!(!http_allowed(&none, "https://api.github.com/x"), "空白名单必须拒");
}
