//! 插件权限（`manifest.permissions`）与票（`kit-ticket`）的交界 —— **契约测试**。
//!
//! 2026-12-09 之前这里有一段「参照实现」`authorize`，写在测试文件里，只在注释里
//! 说「将来要搬进 host-core」。**那就是没接上**：宿主的生产路径上仍然只有
//! `perm::check`（只看 manifest），票一条都没走到。现在它是
//! `perm::Caller::authorize` —— 生产代码，桌面与移动都调它。
//!
//! 三条判定（D095）在这一版里都落在生产函数上：
//!
//! 1. 能力闸门单独能拒（`PERMISSION_DENIED`）；
//! 2. 身份闸门单独能拒（`TICKET_NOT_COVERED`，带 `request_id`）；
//! 3. 顺序：**票不能扩能力** —— 能力先判，不通过就不读票。
//!
//! 票是拼出来的字节、验签器是玩具（只区分过/不过，不模拟密码学）；但
//! `verify_ticket` 是真的，拒因与 `allows` 也是真的。
//!
//! 本机不验的：真实 ed25519 签名（那是 `kit-ticket` 自己的测试）、撤销表
//! （`FileRevocations` 要文件，`Caller` 只管验签那一步）。宿主侧现在还没有
//! 「撤销即失效」的路径 —— 桌面 `--ticket` 只在启动时验一次，见 D100。

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use host_core::manifest::Permissions;
use host_core::perm::{self, Caller, Denial};
use kit_ticket::{
    verify_ticket, Action, Capability, Resource, SignatureVerifier, Subject, SubjectKind, Ticket,
};
use serde_json::{json, Value};

/// 「签名」= 固定字节。只为区分「验签通过 / 不通过」，不模拟任何密码学。
struct ToySigner;

impl SignatureVerifier for ToySigner {
    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        signature == b"toy-signature" && !message.is_empty()
    }
}

fn signed(ticket: &Ticket) -> String {
    let payload = serde_json::to_vec(ticket).expect("序列化票");
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&payload),
        URL_SAFE_NO_PAD.encode(b"toy-signature")
    )
}

/// 一张「用户 u-1、资源 fs 上只有 read」的票。
///
/// 资源名就是**权限命名空间**（`fs`）：`host_call` 的 `fs.read` 要翻译成票上的
/// `fs:read`，这张表在 `perm::action_of` 里，只有一份。
fn fs_read_ticket(now: i64) -> Ticket {
    Ticket {
        subject: Subject {
            kind: SubjectKind::User,
            id: "u-1".into(),
            on_behalf_of: None,
        },
        capabilities: vec![Capability {
            resource: Resource::new("fs"),
            actions: vec![Action::Read],
            constraints: None,
        }],
        issued_at: now - 10,
        expires_at: None,
        nonce: "n-1".into(),
    }
}

fn perms(json_perms: Value) -> Permissions {
    serde_json::from_value(json_perms).expect("权限 JSON 不合法")
}

const NOW: i64 = 1_764_600_000;

fn caller_for(ticket: Ticket) -> Caller {
    let raw = signed(&ticket);
    Caller::from_ticket(&raw, &ToySigner, NOW).expect("票应当验得过")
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
fn system_caller_has_no_ticket_narrowing() {
    // 正对照：没有票时，manifest 允许的就放行。少了这条，「票能拒」可能只是
    // 「什么都被拒」。
    let p = perms(json!({ "fs": ["own"] }));
    Caller::system()
        .authorize(&p, "fs.write", &json!({ "path": "a.txt", "content": "x" }))
        .expect("system 身份不该被票拦");
}

#[test]
fn ticket_narrows_capability_it_does_not_grant() {
    let p = perms(json!({ "fs": ["own"] }));
    let c = caller_for(fs_read_ticket(NOW));

    // 票上有的：快照读放行（正对照）
    c.authorize(&p, "fs.read", &json!({ "path": "a.txt" }))
        .expect("fs:read 在票上");

    // 票上没有的：manifest 允许也拒，且拒因是「身份不够」不是「没声明」
    let d = c
        .authorize(&p, "fs.write", &json!({ "path": "a.txt", "content": "x" }))
        .expect_err("票只有 fs:read");
    assert_eq!(d.code(), "TICKET_NOT_COVERED", "码要与 PERMISSION_DENIED 分开");
    assert!(
        d.message().contains("fs:write"),
        "报错要点名「哪个动作」不够，实际：{}",
        d.message()
    );
    assert!(
        d.message().contains("request_id") || d.message().contains('['),
        "要带验签器的 request_id（两端日志靠它对齐），实际：{}",
        d.message()
    );
}

#[test]
fn ticket_cannot_expand_manifest_capability() {
    // 一张**覆盖 fs:write** 的票（故意造得比插件声明的宽）
    let wide = Ticket {
        subject: Subject {
            kind: SubjectKind::Agent,
            id: "agent-1".into(),
            on_behalf_of: Some("u-1".into()),
        },
        capabilities: vec![Capability {
            resource: Resource::new("fs"),
            actions: vec![Action::Write],
            constraints: None,
        }],
        issued_at: NOW - 10,
        expires_at: None,
        nonce: "n-2".into(),
    };
    let c = caller_for(wide);
    let params = json!({ "path": "a.txt", "content": "x" });

    // 插件只声明了 fs:read，票却覆盖 fs:write → 仍然拒，且拒的是 manifest
    let d = c
        .authorize(&perms(json!({ "fs": ["read"] })), "fs.write", &params)
        .expect_err("票不能扩能力");
    assert_eq!(
        d.code(),
        "PERMISSION_DENIED",
        "能力闸门必须先拒绝，报的是 manifest 不是票"
    );

    // 能力有了、票也覆盖 → 放行（两个闸门都过）
    c.authorize(&perms(json!({ "fs": ["own"] })), "fs.write", &params)
        .expect("能力与票都满足");

    // 能力有了、票没覆盖别的资源 → 拒在票上
    let only_note = Ticket {
        capabilities: vec![Capability {
            resource: Resource::new("note"),
            actions: vec![Action::Read],
            constraints: None,
        }],
        ..fs_read_ticket(NOW)
    };
    let d2 = caller_for(only_note)
        .authorize(&perms(json!({ "fs": ["own"] })), "fs.read", &json!({}))
        .expect_err("票上没有 fs 资源");
    assert_eq!(d2.code(), "TICKET_NOT_COVERED");
}

#[test]
fn always_allowed_methods_are_not_narrowed_by_ticket() {
    // 票上一条都没有，`core.ping` 仍要放行：它不读用户数据，让它受票管
    // 只会得到「带票就 ping 不通」。
    let empty = Ticket {
        capabilities: vec![],
        ..fs_read_ticket(NOW)
    };
    caller_for(empty)
        .authorize(&perms(json!({})), "core.ping", &json!({}))
        .expect("core.ping 不读数据，票不该管它");
}

#[test]
fn unknown_ops_fall_back_to_write() {
    // fail-closed 的那一半：`op` 认不出时按 Write。
    // 反过来（认不出当 Read）会让「加了个新写动作但忘了登记」变成静默扩权。
    assert_eq!(perm::action_of("fs", "read"), Action::Read);
    assert_eq!(perm::action_of("fs", "rename"), Action::Write);
    assert_eq!(perm::action_of("kv", "get"), Action::Read);
    assert_eq!(perm::action_of("plugin", "call"), Action::Write);
    assert_eq!(perm::action_of("ui", "statusBar.create"), Action::Write);
}

#[test]
fn bad_ticket_is_rejected_at_construction() {
    // 坏票不该被构造出来 —— 如果 `from_ticket` 宽松，后面「有没有票」就成了
    // 唯一判据，一张乱码票会被当成合法身份。
    let e = Caller::from_ticket("not-a-ticket", &ToySigner, NOW)
        .expect_err("乱码票应当验不过");
    assert!(
        !e.is_empty(),
        "拒绝理由不能是空串（空串等于「没人知道为什么」）"
    );

    // 正对照：同一把玩具钥匙、同一时刻，真票验得过
    verify_ticket(&signed(&fs_read_ticket(NOW)), &ToySigner, NOW).expect("真票应当验得过");
}

#[test]
fn denial_names_the_gate() {
    // 两条闸门的码不能撞：`TICKET_NOT_COVERED` 让调用方去「重新申请权限」，
    // `PERMISSION_DENIED` 让它去「改 manifest」。混成一个，两边的处置全错。
    let ticket_denial =
        Denial::TicketNotCovered { request: "fs:write".into(), detail: "x".into() };
    assert_ne!(ticket_denial.code(), "PERMISSION_DENIED");
    assert_eq!(ticket_denial.code(), "TICKET_NOT_COVERED");
}

// ---------------- 撤销表（D102） ----------------

fn revocations_with(nonces: &[&str], tag: &str) -> (host_core::revocation::CachedRevocations, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "xianhost-perm-rev-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|x| x.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let path = dir.join("revoked.txt");
    std::fs::write(&path, nonces.join("\n") + "\n").expect("写撤销表");
    (host_core::revocation::CachedRevocations::new(&path), path)
}

#[test]
fn revoked_ticket_is_denied_even_if_it_covers_the_action() {
    // 票覆盖 fs:read（能力与覆盖都够），但撤销表里有它的 nonce。
    // 改代码把撤销那一段去掉 → 这条会变绿，正好是「静默放行」的样子。
    let (list, _p) = revocations_with(&["n-1"], "hit");
    let caller = Caller::from_ticket(&signed(&fs_read_ticket(NOW)), &ToySigner, NOW)
        .expect("票应当验得过")
        .with_revocations(std::sync::Arc::new(list));

    let d = caller
        .authorize(&perms(json!({ "fs": ["own"] })), "fs.read", &json!({}))
        .expect_err("撤销了的票不该放行");
    assert_eq!(d.code(), "TICKET_REVOKED");
    assert!(
        d.message().contains("撤销"),
        "报错要指向撤销，不是权限：{}",
        d.message()
    );
}

#[test]
fn revocation_list_without_the_nonce_does_not_block() {
    // 正对照：同一张票、同一张表，只是表里没有它 —— 必须放行。
    // 少了这条，「撤销表读错」和「撤销表正常工作」看起来一模一样。
    let (list, _p) = revocations_with(&["other-nonce"], "miss");
    let caller = Caller::from_ticket(&signed(&fs_read_ticket(NOW)), &ToySigner, NOW)
        .expect("票应当验得过")
        .with_revocations(std::sync::Arc::new(list));
    caller
        .authorize(&perms(json!({ "fs": ["own"] })), "fs.read", &json!({}))
        .expect("没被撤销就该放行");
}

#[test]
fn unreachable_revocation_list_fails_closed() {
    let missing = std::env::temp_dir().join("xianhost-perm-rev-does-not-exist.txt");
    let _ = std::fs::remove_file(&missing);
    let caller = Caller::from_ticket(&signed(&fs_read_ticket(NOW)), &ToySigner, NOW)
        .expect("票应当验得过")
        .with_revocations(std::sync::Arc::new(
            host_core::revocation::CachedRevocations::new(&missing),
        ));
    let d = caller
        .authorize(&perms(json!({ "fs": ["own"] })), "fs.read", &json!({}))
        .expect_err("查不了撤销状态不能放行");
    assert_eq!(d.code(), "TICKET_UNAVAILABLE", "要可区分：这是「查不了」，不是「被撤销」");
}

#[test]
fn revocation_also_applies_to_plugin_methods() {
    // 业务方法那条闸门必须用**同一套**判定：撤销了就该在两道门上都拦住。
    // 只在一处判的话，「资源方法被拦、业务方法照跑」这种不一致很难被发现。
    let (list, _p) = revocations_with(&["n-1"], "plugin");
    let caller = Caller::from_ticket(&signed(&fs_read_ticket(NOW)), &ToySigner, NOW)
        .expect("票应当验得过")
        .with_revocations(std::sync::Arc::new(list));

    let mut requires = std::collections::BTreeMap::new();
    requires.insert("note.list".to_string(), "fs:read".to_string());
    let d = perm::gate_plugin_invoke(&caller, &requires, "note.list")
        .expect_err("撤销了的票，业务方法也要拒");
    assert_eq!(d.code(), "TICKET_REVOKED");
}
