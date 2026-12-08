//! 用户授权的契约测试。
//!
//! 这一层要钉住的是**「同意」这件事有没有被记住、记的是不是那次同意的东西**。
//! 每条「要重新问」都配一条「不用再问」：
//! 只验「权限变了会重问」的话，把 `consent` 写成恒 `Needed` 也能过 ——
//! 那不是安全，那是每次启动都骚扰用户（然后用户学会闭眼点同意）。

use host_core::grant::{fingerprint, Consent, Grant, GrantStore};
use host_core::install::uninstall;
use host_core::manifest::{Permissions, PluginManifest};
use std::path::{Path, PathBuf};

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "xianhost-grant-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).expect("建 tmpdir");
    d
}

/// 造一份能过 serde 的 manifest。权限部分用 JSON 片段给，方便逐条改。
fn manifest(id: &str, version: &str, perms: &str) -> PluginManifest {
    let text = format!(
        r#"{{
  "id": "{id}",
  "name": "T",
  "version": "{version}",
  "platforms": ["windows-x64"],
  "entry": "x.dll",
  "binary": {{ "windows-x64": "x.dll" }},
  "permissions": {perms}
}}"#
    );
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("夹具 manifest 不合法: {e}\n{text}"))
}

fn perms_of(perms: &str) -> Permissions {
    manifest("p", "1.0.0", perms).permissions
}

fn read_json(root: &Path) -> serde_json::Value {
    let t = std::fs::read_to_string(root.join("grants.json")).expect("读 grants.json");
    serde_json::from_str(&t).expect("grants.json 不是合法 JSON")
}

fn write_json(root: &Path, v: &serde_json::Value) {
    std::fs::write(
        root.join("grants.json"),
        serde_json::to_string_pretty(v).unwrap(),
    )
    .expect("写 grants.json");
}

// ---------- 询问与记住 ----------

#[test]
fn 没记录时要求询问_并给出全量声明() {
    let root = tmpdir("first");
    let store = GrantStore::load(&root);
    assert!(store.is_empty());
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    match store.consent(&m) {
        Consent::Needed { added, removed } => {
            assert_eq!(added, vec!["fs:read".to_string()]);
            assert!(removed.is_empty());
        }
        other => panic!("首次询问应为 Needed，实际 {other:?}"),
    }
}

#[test]
fn 同意之后放行_且落盘后仍然放行() {
    let root = tmpdir("grant");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    let g = store.grant(&m);
    assert!(g.granted);
    assert!(g.decided_at_unix > 0, "授权时间要落下来，否则审计没时间点");
    assert_eq!(store.consent(&m), Consent::Granted);
    store.save(&root).expect("保存");

    let again = GrantStore::load(&root);
    assert!(again.load_error.is_none(), "刚存的文件不该有读取问题");
    assert_eq!(again.consent(&m), Consent::Granted);
}

#[test]
fn 权限没变的升级不重复问() {
    let root = tmpdir("same-perms");
    let v1 = manifest("landc.demo", "1.0.0", r#"{"fs":["read"],"http":["*.github.com"]}"#);
    let v2 = manifest("landc.demo", "1.0.1", r#"{"fs":["read"],"http":["*.github.com"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&v1);
    assert_eq!(
        store.consent(&v2),
        Consent::Granted,
        "改 bug 的版本升级不该让用户重新点一遍同意"
    );
    // 记录里的版本是「同意时是哪个版本」，仅供展示，不参与判定
    assert_eq!(store.get("landc.demo").expect("有记录").version, "1.0.0");
}

#[test]
fn 升级新增权限必须重新询问_并列出新增项() {
    let root = tmpdir("escalate");
    let v1 = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let v2 = manifest("landc.demo", "1.0.1", r#"{"fs":["read","write"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&v1);
    match store.consent(&v2) {
        Consent::Needed { added, removed } => {
            assert_eq!(added, vec!["fs:write".to_string()], "新增项要能说清是哪个");
            assert!(removed.is_empty(), "没删东西就不该报删了东西");
        }
        other => panic!("权限变宽必须重问，实际 {other:?}"),
    }
}

#[test]
fn 升级删除权限也重新询问() {
    let root = tmpdir("shrink");
    let v1 = manifest("landc.demo", "1.0.0", r#"{"fs":["read","write"]}"#);
    let v2 = manifest("landc.demo", "1.0.1", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&v1);
    // 缩小权限在安全上是「变好」，但仍然要重问 —— 因为判定依据是「声明是否
    // 与用户看过的那份一致」。放宽这个口子就得判断「新集合是不是旧集合的子集」，
    // 而权限条目里有 own / * 这类宽匹配符，集合包含关系并不等于授权宽窄。
    match store.consent(&v2) {
        Consent::Needed { added, removed } => {
            assert!(added.is_empty());
            assert_eq!(removed, vec!["fs:write".to_string()]);
        }
        other => panic!("声明变了就要重问，实际 {other:?}"),
    }
}

#[test]
fn 声明顺序与重复条目不算变更() {
    let root = tmpdir("normalize");
    let a = manifest("landc.demo", "1.0.0", r#"{"fs":["read","write"]}"#);
    let b = manifest("landc.demo", "1.0.0", r#"{"fs":["write","read"]}"#);
    let c = manifest("landc.demo", "1.0.0", r#"{"fs":["read","read","write"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&a);
    assert_eq!(store.consent(&b), Consent::Granted, "顺序不是语义");
    assert_eq!(store.consent(&c), Consent::Granted, "重复项不是语义");
}

#[test]
fn 拒绝之后不再重复问_且重启后仍然是拒绝() {
    let root = tmpdir("deny");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    let g = store.deny(&m);
    assert!(!g.granted);
    match store.consent(&m) {
        Consent::Denied { decided_at_unix } => assert!(decided_at_unix > 0),
        other => panic!("拒绝也是一次决定，应记住，实际 {other:?}"),
    }
    store.save(&root).expect("保存");
    match GrantStore::load(&root).consent(&m) {
        Consent::Denied { .. } => {}
        other => panic!("重启后应仍是拒绝，实际 {other:?}"),
    }
}

#[test]
fn 拒绝之后权限变宽_会重新询问() {
    let root = tmpdir("deny-then-wider");
    let v1 = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let v2 = manifest("landc.demo", "1.0.1", r#"{"fs":["read","write"]}"#);
    let mut store = GrantStore::load(&root);
    store.deny(&v1);
    assert!(
        matches!(store.consent(&v2), Consent::Needed { .. }),
        "上次拒的是旧权限，新权限是新问题"
    );
}

// ---------- fail-closed ----------

#[test]
fn 坏授权文件当作没有任何记录() {
    let root = tmpdir("corrupt");
    std::fs::write(root.join("grants.json"), "{ 这不是 json").unwrap();
    let store = GrantStore::load(&root);
    assert!(store.is_empty(), "坏文件不能变成一张空白支票");
    assert!(store.load_error.is_some(), "要能解释「为什么又问我一遍」");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    assert!(matches!(store.consent(&m), Consent::Needed { .. }));
}

#[test]
fn 只改指纹一个字符就失效() {
    let root = tmpdir("tamper-fp");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).unwrap();

    let mut v = read_json(&root);
    let fp = v["grants"][0]["permsFingerprint"]
        .as_str()
        .expect("有指纹")
        .to_string();
    let flipped = if fp.ends_with('0') { "1" } else { "0" };
    v["grants"][0]["permsFingerprint"] = serde_json::json!(format!(
        "{}{}",
        &fp[..fp.len() - 1],
        flipped
    ));
    write_json(&root, &v);

    let after = GrantStore::load(&root);
    assert!(after.is_empty(), "指纹与权限对不上的记录必须丢掉");
    assert!(matches!(after.consent(&m), Consent::Needed { .. }));
}

#[test]
fn 只改权限原文也失效() {
    let root = tmpdir("tamper-declared");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).unwrap();

    let mut v = read_json(&root);
    v["grants"][0]["declared"]["fs"] = serde_json::json!(["read", "write"]);
    write_json(&root, &v);

    let after = GrantStore::load(&root);
    assert!(
        after.is_empty(),
        "两个字段互为校验：改任一一个（指纹没跟着改）就该失效"
    );
}

#[test]
fn 指纹稳定且能区分不同权限() {
    let a = perms_of(r#"{"fs":["read"]}"#);
    let b = perms_of(r#"{"fs":["read"]}"#);
    let c = perms_of(r#"{"fs":["read","write"]}"#);
    let empty = Permissions::default();
    assert_eq!(fingerprint(&a), fingerprint(&b), "同一份声明指纹必须一样");
    assert_ne!(fingerprint(&a), fingerprint(&c));
    assert_ne!(fingerprint(&empty), fingerprint(&a));
    // 格式钉住：存档里的值将来要和旧版本比对，长度/字符集变了就等于全部失效
    assert_eq!(fingerprint(&a).len(), 16);
    assert!(fingerprint(&a).chars().all(|ch| ch.is_ascii_hexdigit()));
}

// ---------- 记录的生命周期 ----------

#[test]
fn 忘掉记录后回到询问() {
    let root = tmpdir("forget");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    assert!(store.forget("landc.demo"));
    assert!(!store.forget("landc.demo"), "第二次忘掉应报「没有这条」");
    assert!(matches!(store.consent(&m), Consent::Needed { .. }));
}

#[test]
fn 卸载会连带清掉授权记录() {
    let root = tmpdir("uninstall");
    // 只造目录就够了：uninstall 判的是 `<root>/<id>` 是不是目录。
    std::fs::create_dir_all(root.join("landc.demo")).unwrap();
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).unwrap();

    uninstall(&root, "landc.demo").expect("卸载");

    let after = GrantStore::load(&root);
    assert!(after.is_empty(), "插件都不在了，授权不该还留着");
    assert!(matches!(after.consent(&m), Consent::Needed { .. }));
}

#[test]
fn 卸载失败时不碰授权记录() {
    let root = tmpdir("uninstall-fail");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).unwrap();

    assert!(uninstall(&root, "landc.demo").is_err(), "没装就应该报错");
    assert_eq!(
        GrantStore::load(&root).consent(&m),
        Consent::Granted,
        "删目录失败时不能顺手把授权清了 —— 那会把一个装着的插件锁死"
    );
}

#[test]
fn 保存是原子的_不留临时文件() {
    let root = tmpdir("atomic");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs":["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).expect("保存");
    store.save(&root).expect("再保存一次（覆盖）");

    let names: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names.iter().any(|n| n.contains(".tmp-")),
        "临时文件没清干净: {names:?}"
    );
    assert!(names.contains(&"grants.json".to_string()));
}

#[test]
fn 同一个_id_多条记录只认最后一条() {
    let root = tmpdir("dup");
    let p1 = perms_of(r#"{"fs":["read"]}"#);
    let p2 = perms_of(r#"{"fs":["write"]}"#);
    let mk = |perms: Permissions, fp: String, granted: bool| Grant {
        plugin_id: "landc.demo".into(),
        version: "1.0.0".into(),
        perms_fingerprint: fp,
        declared: perms,
        granted,
        decided_at_unix: 1,
    };
    let v = serde_json::json!({
        "grants": [
            mk(p1.clone(), fingerprint(&p1), true),
            mk(p2.clone(), fingerprint(&p2), false),
        ]
    });
    write_json(&root, &v);

    let store = GrantStore::load(&root);
    assert_eq!(store.grants.len(), 1, "同 id 只能留一条");
    assert!(!store.grants[0].granted, "留最后一条（文件里最后写的那条）");
}

/// 落盘走 `kit-store`：第二次保存必须留下**单代备份**，且不残留临时文件。
///
/// 这条断言钉的是「原子写只有一份」（D064）。本仓原先自己写着 tmp+rename：
/// 它能保住「要么旧要么新」，但**没有 `.bak`、没有 fsync、不清理上次的 `.tmp`**。
/// 若有人把那版加回来，`.bak` 不会出现 —— 这条会红。
#[test]
fn save_goes_through_kit_store() {
    let root = tmpdir("kitstore");
    let m = manifest("landc.demo", "1.0.0", r#"{"fs": ["read"]}"#);
    let mut store = GrantStore::load(&root);
    store.grant(&m);
    store.save(&root).expect("第一次保存");
    assert!(
        !root.join("grants.json.bak").exists(),
        "第一次没有旧文件，不该凭空造出备份"
    );

    store.grant(&m);
    store.save(&root).expect("第二次保存");
    assert!(
        root.join("grants.json.bak").exists(),
        "第二次保存必须把上一版轮换成 .bak —— 这是 kit-store 的行为，手写版没有"
    );

    let leftovers: Vec<String> = std::fs::read_dir(&root)
        .expect("读目录")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");

    // 备份要能真的读回来（不是空文件）
    let bak = std::fs::read_to_string(root.join("grants.json.bak")).expect("读备份");
    assert!(bak.contains("landc.demo"), "备份里应当有上一版记录");
}
