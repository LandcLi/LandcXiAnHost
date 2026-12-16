//! D145 真实联调探针：真宿主（`PluginManager::headless_plain`）装 note 的插件 zip →
//! `invoke` 经真 `host_call`（trampoline + perm 校验 + LocalHosts）→ 用 audit log 证明
//! 「note 存储真走了 host_call」（出现 `method=fs.*` 行）。
//!
//! 跑法：
//!   LANDC_NOTE_ZIP=<landc.note-*.zip> cargo run -p host-runtime --example note_host_probe
//!
//! 为什么单独这条：note-plugin 的单测用的是 fake mini host（信封/缓冲协议同形），
//! host 的 `--e2e` 用的是自造夹具（不加载 note）；「真 trampoline + 真 perm + 真
//! LocalHosts ↔ note-plugin 的 PluginHost」这一整条此前还没在一台真宿主里跑过。

use host_runtime::PluginManager;
use serde_json::json;

fn show(name: &str, ok: bool, err: &Option<host_core::InvokeError>) {
    match err {
        Some(e) => println!("{name} -> ok={ok} err=({}, {})", e.code, e.message),
        None => println!("{name} -> ok={ok}"),
    }
}

fn main() {
    let zip = match std::env::var("LANDC_NOTE_ZIP") {
        Ok(v) => v,
        Err(_) => {
            eprintln!("设 LANDC_NOTE_ZIP=<note 插件 zip>");
            std::process::exit(2);
        }
    };
    let dir = std::env::temp_dir().join(format!("xianhost-note-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时 dir");

    let mgr = PluginManager::headless_plain(dir.clone());
    let m = match mgr.install_from_zip(&zip) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("install_from_zip 失败：{e}");
            std::process::exit(1);
        }
    };
    let id = m.id.clone();
    println!("installed: {} {}", id, m.version);

    if let Err(e) = mgr.decide_consent(&id, true) {
        eprintln!("decide_consent 失败：{e}");
        std::process::exit(1);
    }
    println!("consent: ok");

    // 1) 读：note.count（probe core.ping 成功 → host_call 开门 → fs）
    let r1 = mgr.invoke(&id, "note.count", json!({}));
    show("note.count", r1.ok, &r1.error);

    // 2) 写：note.add（host fs.write）
    let r2 = mgr.invoke(
        &id,
        "note.add",
        json!({ "title": "host-call 探针", "body": "经 host_call 写入" }),
    );
    show("note.add", r2.ok, &r2.error);

    // 3) 再读（新一次 invoke → open_host 读回）
    let r3 = mgr.invoke(&id, "note.count", json!({}));
    show("note.count(2)", r3.ok, &r3.error);
    println!("note.count(2).data = {:?}", r3.data);

    // 4) audit log：应出现 fs.* 的 host_call（真走 host_call 的证据）
    let audit = dir.join("host-audit.log");
    let text = std::fs::read_to_string(&audit).unwrap_or_default();
    let fs_lines: Vec<&str> = text.lines().filter(|l| l.contains("method=fs.")).collect();
    println!("audit fs.* lines: {}", fs_lines.len());
    for l in fs_lines.iter().take(8) {
        println!("  {l}");
    }

    // 5) 数据落在 host 的 plugin data dir（host fs 的相对目录）
    let note_file = dir
        .join("plugin-data")
        .join(&id)
        .join("notes")
        .join("landc_note.json");
    match std::fs::read_to_string(&note_file) {
        Ok(t) => println!("note lib @ {} ({} B)", note_file.display(), t.len()),
        Err(e) => println!("note lib NOT at {}: {e}", note_file.display()),
    }

    let ok = r1.ok && r2.ok && r3.ok && !fs_lines.is_empty();
    println!("PROBE -> {}", if ok { "PASS" } else { "FAIL" });
    let _ = std::fs::remove_dir_all(&dir);
    if !ok {
        std::process::exit(1);
    }
}
