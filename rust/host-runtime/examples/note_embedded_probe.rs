//! D148 验证：**embedded（编译期内嵌）形态**的 note 也走 host_call。
//!
//! 跑法：cargo run -p host-runtime --features embed-note --example note_embedded_probe --offline
//!
//! 期望：note.count ok；`host-audit.log` 有 `method=fs.*`（证明走 host_call，
//! 不是 fallback 到本地 fs）；磁盘上没有 note_plugin 的二进制（代码在 exe 里）。

use host_runtime::PluginManager;
use serde_json::json;

fn main() {
    let dir = std::env::temp_dir().join(format!("xianhost-note-embedded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时 dir");

    // headless（带 embedded_plugins::all()：--features embed-note 时 = note）
    let mgr = PluginManager::headless(dir.clone());
    let id = "landc.note";
    match mgr.get_manifest(id) {
        Ok(m) => println!("manifest: {} {}", m.id, m.version),
        Err(e) => {
            eprintln!("内嵌插件不在？{e}（要 --features embed-note）");
            std::process::exit(2);
        }
    }
    // 内嵌不是免检通道：授权闸门照走（同 form_probe）
    if let Err(e) = mgr.decide_consent(id, true) {
        eprintln!("consent: {e}");
        std::process::exit(1);
    }
    let r = mgr.invoke(id, "note.count", json!({}));
    match &r.error {
        Some(e) => println!("note.count -> ok={} err=({}, {})", r.ok, e.code, e.message),
        None => println!("note.count -> ok={} data={:?}", r.ok, r.data),
    }

    // audit log：应有 fs.* 的 host_call（真走 host_call 的证据）
    let audit = dir.join("host-audit.log");
    let text = std::fs::read_to_string(&audit).unwrap_or_default();
    let fs_lines: Vec<&str> = text.lines().filter(|l| l.contains("method=fs.")).collect();
    println!("audit fs.* lines: {}", fs_lines.len());
    for l in fs_lines.iter().take(6) {
        println!("  {l}");
    }

    // 形态分界：内嵌 = 磁盘上不该有 note_plugin 的二进制
    let bin_present = mgr
        .plugin_dir(id)
        .join(if cfg!(windows) { "note_plugin.dll" } else { "libnote_plugin.so" })
        .exists();
    println!("note_plugin binary on disk: {bin_present} (expected false)");

    let lib = dir.join("plugin-data").join(id).join("notes").join("landc_note.json");
    println!("note lib @ {} : {}", lib.display(), lib.exists());

    let ok = r.ok && !fs_lines.is_empty() && !bin_present;
    println!("PROBE -> {}", if ok { "PASS" } else { "FAIL" });
    let _ = std::fs::remove_dir_all(&dir);
    if !ok {
        std::process::exit(1);
    }
}
