//! 插件权限（`manifest.permissions`）与票（`kit-ticket`）的交界 —— **契约测试**。
//!
//! 为什么这个文件里没有一条生产代码被调用两次以上：这两条闸门目前**都还没有
//! 一起出现在同一条生产路径上**（宿主没有数据平面，插件在进程内被调用 = 身份是宿主
//! 自己）。所以这里钉的是**语义**，不是实现：等 `LandcNote` 作为插件跑起来，
//! 票才成为必经路径，那时这几条要改成测生产路径。
//!
//! 三条断言对应 D095 的三条判定：
//!
//! 1. 能力闸门单独能拒（`PERMISSION_DENIED`）—— 这条走的是**生产代码** `perm::check`；
//! 2. 身份闸门单独能拒（`not_covered`）—— 这条走的是**真的** `verify_ticket`，
//!    票是拼出来的字节、验签器是玩具（只区分过/不过，不模拟密码学）；
//! 3. 顺序：**票不能扩能力**。给一张覆盖 `fs.write` 的票，也不能让没声明 `fs`
//!    的插件写文件 —— 因为能力先判，票压根不该被读到。
//!
//! 第 3 条最容易退化成空话，所以用一个**参照实现**（`authorize`，只在本文件里）
//! 把顺序写成可执行的东西，并对四种组合各断言一次。它不是生产代码：
//! 生产接上票的时候，应当把这段逻辑搬进 `host-core` 而不是在别处重写一遍。

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use host_core::manifest::Permissions;
use host_core::perm;
use kit_ticket::{
    verify_ticket, Action, Capability, DenyReason, Resource, SignatureVerifier, Subject,
    SubjectKind, Ticket,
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

/// 一张「用户 u-1、只读 note」的票。资源名只是字符串 —— kit 不认识 `note`，
/// 这里用它是因为这套命名最早在 `LandcNote` 上定的，宿主将来接的也是同一个数据平面。
fn note_read_ticket(now: i64) -> Ticket {
    Ticket {
        subject: Subject {
            kind: SubjectKind::User,
            id: "u-1".into(),
            on_behalf_of: None,
        },
        capabilities: vec![Capability {
            resource: Resource::new("note"),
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

/// 两条闸门的**参照实现**：顺序 = 能力 → 身份。
///
/// 写成函数而不是散在断言里，是为了让「顺序」这件事可以被单独变异：
/// 把两个 `if` 换个位置，下面「都无」那条就会从 `Manifest` 变成 `Ticket`。
fn authorize(
    perms: &Permissions,
    method: &str,
    params: &Value,
    ticket: Option<&kit_ticket::VerifiedTicket>,
    resource: &str,
    action: Action,
) -> Result<(), &'static str> {
    // 1. 能力。不通过就不看票 —— 报「票没覆盖」会把排查方向引到控制平面，
    //    而真因在 manifest 里。
    if perm::check(perms, method, params).is_err() {
        return Err("manifest");
    }
    // 2. 身份。票只能在这里**收窄**，不能扩张上一步的结果。
    if let Some(t) = ticket {
        if t.allows(Resource::new(resource), action).is_err() {
            return Err("ticket");
        }
    }
    Ok(())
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
}

#[test]
fn ticket_gate_denies_uncovered_action() {
    let now = 1_764_600_000;
    let v = verify_ticket(&signed(&note_read_ticket(now)), &ToySigner, now).expect("票应当验得过");

    // 正对照：它覆盖的那一件事要放行，否则下面的「拒」可能只是全都没通过
    v.allows(Resource::new("note"), Action::Read)
        .expect("note:read 在票上");

    let err = v
        .allows(Resource::new("note"), Action::Write)
        .expect_err("票上只有 note:read");
    assert!(
        matches!(err.reason, DenyReason::NotCovered { .. }),
        "拒因必须是 not_covered（可重试性不同），实际：{:?}",
        err.reason
    );
}

#[test]
fn ticket_cannot_expand_manifest_capability() {
    let now = 1_764_600_000;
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
        issued_at: now - 10,
        expires_at: None,
        nonce: "n-2".into(),
    };
    let v = verify_ticket(&signed(&wide), &ToySigner, now).expect("票应当验得过");

    // 插件只声明了 fs:read
    let p = perms(json!({ "fs": ["read"] }));
    let params = json!({ "path": "a.txt", "content": "x" });

    // 票覆盖了 fs:write，但能力先判 —— 仍然拒，且拒的是 manifest
    let r = authorize(&p, "fs.write", &params, Some(&v), "fs", Action::Write);
    assert_eq!(r, Err("manifest"), "票不能扩能力：能力闸门必须先拒绝");

    // 能力给了、票没覆盖 → 拒在票上
    let p2 = perms(json!({ "fs": ["read", "write"] }));
    let r2 = authorize(&p2, "fs.write", &params, Some(&v), "fs", Action::Write);
    assert_eq!(r2, Ok(()), "两条都满足时才放行（正对照）");

    let r3 = authorize(&p2, "fs.write", &params, Some(&v), "other", Action::Write);
    assert_eq!(r3, Err("ticket"), "能力有了但票没覆盖别的资源 → 拒在票上");

    // 都缺：顺序决定报什么。报 manifest 才有排查价值。
    let r4 = authorize(&perms(json!({})), "fs.write", &params, None, "fs", Action::Write);
    assert_eq!(r4, Err("manifest"), "两条都缺时报 manifest，不是票");
}
