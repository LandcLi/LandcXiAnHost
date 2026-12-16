//! `host_core::hostcall::FsHost` 的契约。
//!
//! 这一段原来是桌面壳里的私有方法（约 80 行），移动端没有 —— 所以同一句
//! `fs.read` 在桌面能读、在手机是 `NOT_IMPLEMENTED`。搬进 core 之后，
//! 这些断言就是两端的共同判据。

use host_core::hostcall::{FsHost, HostCallError};
use serde_json::json;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("xh-fshost-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("建临时目录");
    d
}

fn ok(r: Option<Result<serde_json::Value, HostCallError>>) -> serde_json::Value {
    match r {
        Some(Ok(v)) => v,
        Some(Err(e)) => panic!("本该成功，实际 {}: {}", e.code, e.message),
        None => panic!("dispatch 说这不是 fs 的方法"),
    }
}

fn err(r: Option<Result<serde_json::Value, HostCallError>>) -> HostCallError {
    match r {
        Some(Err(e)) => e,
        Some(Ok(v)) => panic!("本该被拒，实际成功: {v}"),
        None => panic!("dispatch 说这不是 fs 的方法"),
    }
}

/// 建一个目录链接：Linux 用 symlink，Windows 用 junction（不需要管理员）。
/// 返回是否成功 —— 建不出来时调用方必须**说出来**，不能静默当成验过。
fn make_dir_link(link: &std::path::Path, target: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (link, target);
        false
    }
}

#[test]
fn data_dir_through_dir_link_can_still_write_new_files() {
    // 2026-12-08 CI 的四条红就是这个形状：数据目录本身经 symlink/junction
    // 指向真实目录时，root 被 canonicalize 解析成真实路径，而**还不存在的
    // 目标文件**只能回落成带链接名的原路径 —— 两个前缀对不上，
    // 「写新文件」全被判 PATH_FORBIDDEN，而「改已有文件」正常。
    //
    // 这不是测试环境的怪癖：Linux 上把 ~/.local/share 链到别的盘、
    // macOS 的 /var → /private/var、Windows 上用 junction 把数据目录
    // 重定向到数据盘，都会让插件彻底不能建文件。
    let real = tmp("link-real");
    let link = real
        .parent()
        .unwrap()
        .join(format!("xh-fshost-link-{}", std::process::id()));
    let _ = std::fs::remove_file(&link);
    let _ = std::fs::remove_dir_all(&link);

    if !make_dir_link(&link, &real) {
        eprintln!("跳过：本机无法创建目录链接（symlink/junction），本条未验证");
        let _ = std::fs::remove_dir_all(&real);
        return;
    }

    let h = FsHost::new(&link);
    let r = ok(h.dispatch("fs", "write", &json!({"path": "new/x.txt", "text": "hi"})));
    assert_eq!(r["written"], true, "{r}");
    assert!(
        real.join("new/x.txt").exists(),
        "文件该落在链接指向的真实目录里"
    );

    // 正对照：先有链接、再写已存在文件，也必须成功（不能只顾新文件）
    let r2 = ok(h.dispatch("fs", "write", &json!({"path": "new/x.txt", "text": "hi2"})));
    assert_eq!(r2["written"], true, "{r2}");

    // 反面对照：有链接不等于放行外面。`..` 仍拒，
    let e = err(h.dispatch("fs", "write", &json!({"path": "../escaped.txt", "text": "x"})));
    assert_eq!(e.code, "PATH_FORBIDDEN");

    let _ = std::fs::remove_file(&link);
    let _ = std::fs::remove_dir_all(&link);
    let _ = std::fs::remove_dir_all(&real);
}

#[test]
fn write_new_file_including_missing_subdirs() {
    // 这条钉的是 D082 那个形状：数据目录 canonicalize 成功（带 \\?\），
    // 目标文件还不存在、canonicalize 失败（回落不带前缀）—— 两个前缀不一致，
    // 只写 `starts_with` 的话「写新文件」100% 被拒，而「写已有文件」正常。
    let d = tmp("write-new");
    let h = FsHost::new(&d);

    let r = ok(h.dispatch("fs", "write", &json!({"path": "a/b/c.txt", "text": "你好"})));
    assert_eq!(r["written"], true, "{r}");
    assert_eq!(r["size"], "你好".len(), "size 是字节数不是字符数: {r}");
    assert_eq!(
        std::fs::read_to_string(d.join("a/b/c.txt")).expect("文件该真的写下去"),
        "你好"
    );

    let back = ok(h.dispatch("fs", "read", &json!({"path": "a/b/c.txt"})));
    assert_eq!(back["text"], "你好");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn dotdot_is_rejected_and_nothing_lands_outside() {
    let d = tmp("escape");
    let outside = d.parent().unwrap().join("xh-fshost-escaped.txt");
    let _ = std::fs::remove_file(&outside);
    let h = FsHost::new(d.join("inner"));

    let e = err(h.dispatch("fs", "write", &json!({"path": "../xh-fshost-escaped.txt", "text": "x"})));
    assert_eq!(e.code, "PATH_FORBIDDEN");
    // 正对照：被拒之后外面那个文件不能存在（只验「返回了错误」不够，
    // 先写后判的实现照样返回错误）
    assert!(!outside.exists(), "拒绝之前已经把文件写出去了");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn absolute_path_is_rejected() {
    let d = tmp("absolute");
    let h = FsHost::new(&d);
    let target = if cfg!(windows) {
        r"C:\Windows\win.ini"
    } else {
        "/etc/passwd"
    };
    let e = err(h.dispatch("fs", "read", &json!({"path": target})));
    assert_eq!(e.code, "PATH_FORBIDDEN");
    assert!(e.message.contains("相对路径"), "{}", e.message);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn list_without_path_means_data_dir_root() {
    let d = tmp("list");
    let h = FsHost::new(&d);
    ok(h.dispatch("fs", "write", &json!({"path": "one.txt", "text": "a"})));
    std::fs::create_dir_all(d.join("sub")).unwrap();

    let r = ok(h.dispatch("fs", "list", &json!({})));
    let entries = r["entries"].as_array().expect("entries");
    let names: Vec<&str> = entries.iter().filter_map(|e| e["name"].as_str()).collect();
    assert!(names.contains(&"one.txt"), "{names:?}");
    assert!(names.contains(&"sub"), "{names:?}");
    let one = entries.iter().find(|e| e["name"] == "one.txt").unwrap();
    assert_eq!(one["isFile"], true);
    assert_eq!(one["size"], 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn list_is_sorted_by_name() {
    // `read_dir` 的顺序不保证稳定；插件拿到来回跳的文件列表最难查。
    //
    // **本机（NTFS）钉不住「有没有排序」**：它的目录索引本来按名字返回，
    // 所以「去掉排序」这个变异在这里不红（试过）。这条只能钉住「不是乱序/
    // 不是倒序」—— 而 Android 的 ext4 是按 hash 真正乱序的，那条路走的就是
    // 这里。**变异不红要说出来，不能当成验过了。**
    let d = tmp("listorder");
    let h = FsHost::new(&d);
    for n in ["c.txt", "a.txt", "b.txt"] {
        ok(h.dispatch("fs", "write", &json!({"path": n, "text": "x"})));
    }
    let r = ok(h.dispatch("fs", "list", &json!({})));
    let names: Vec<&str> = r["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert_eq!(names, vec!["a.txt", "b.txt", "c.txt"], "{names:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn stat_missing_is_exists_false_not_error() {
    let d = tmp("stat");
    let h = FsHost::new(&d);
    let r = ok(h.dispatch("fs", "stat", &json!({"path": "nope.txt"})));
    assert_eq!(r["exists"], false, "{r}");
    // 正对照：写下去之后就 true
    ok(h.dispatch("fs", "write", &json!({"path": "nope.txt", "text": ""})));
    let r2 = ok(h.dispatch("fs", "stat", &json!({"path": "nope.txt"})));
    assert_eq!(r2["exists"], true);
    assert_eq!(r2["isFile"], true);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn missing_params_vs_unknown_op() {
    let d = tmp("params");
    let h = FsHost::new(&d);
    let e = err(h.dispatch("fs", "read", &json!({})));
    assert_eq!(e.code, "BAD_PARAMS");
    let e2 = err(h.dispatch("fs", "chmod", &json!({"path": "a"})));
    assert_eq!(e2.code, "UNKNOWN_OP");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn non_fs_methods_are_left_to_the_caller() {
    let d = tmp("notmine");
    let h = FsHost::new(&d);
    assert!(h.dispatch("kv", "get", &json!({"key": "a"})).is_none());
    assert!(h.dispatch("db", "query", &json!({})).is_none());
    // fs 自己则一定有人接
    assert!(h.dispatch("fs", "list", &json!({})).is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// D144：fs.write 是原子写（tmp → fsync → rename），且不产生 .bak（备份是库级语义）。
#[test]
fn write_is_atomic_and_leaves_no_tmp_or_bak() {
    let d = tmp("write-atomic");
    let h = FsHost::new(&d);
    ok(h.dispatch("fs", "write", &json!({"path": "a.txt", "text": "one"})));
    ok(h.dispatch("fs", "write", &json!({"path": "a.txt", "text": "two"})));
    assert_eq!(
        std::fs::read_to_string(d.join("a.txt")).expect("文件该在"),
        "two"
    );
    let names: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|n| !n.ends_with(".tmp")),
        "残留 tmp：{names:?}"
    );
    assert!(
        names.iter().all(|n| !n.ends_with(".bak")),
        "fs.write 不该留 .bak：{names:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// D145：`fs.stat` 带 `mtimeMs` —— 插件判断「库被别的进程改过没有」要 (size, mtime) 两个维度。
#[test]
fn stat_has_mtime_ms_and_missing_is_zero() {
    let d = tmp("stat-mtime");
    let h = FsHost::new(&d);
    ok(h.dispatch("fs", "write", &json!({"path": "m.txt", "text": "a"})));
    let s = ok(h.dispatch("fs", "stat", &json!({"path": "m.txt"})));
    assert!(s["exists"].as_bool().unwrap());
    assert!(
        s["mtimeMs"].as_i64().unwrap_or(0) > 0,
        "stat 要有 mtimeMs：{s}"
    );
    let s0 = ok(h.dispatch("fs", "stat", &json!({"path": "nope.txt"})));
    assert_eq!(s0["exists"], false);
    assert_eq!(s0["mtimeMs"], 0, "不存在时 mtimeMs = 0（不报错）");
    let _ = std::fs::remove_dir_all(&d);
}

/// D148：`fs.lock` / `fs.unlock`（O_EXCL `<名>.lock`）+ `write` 的 `backup: true`（轮换 `.bak`）。
#[test]
fn lock_unlock_and_backup_write() {
    let d = tmp("lock-backup");
    let h = FsHost::new(&d);

    // write backup：第二次写把上一版轮换进 `.bak`
    ok(h.dispatch("fs", "write", &json!({"path": "a.txt", "text": "v1"})));
    ok(h.dispatch("fs", "write", &json!({"path": "a.txt", "text": "v2", "backup": true})));
    assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "v2");
    assert_eq!(std::fs::read_to_string(d.join("a.txt.bak")).unwrap(), "v1");
    // 不带 backup 的写不产生 .bak
    ok(h.dispatch("fs", "write", &json!({"path": "b.txt", "text": "x"})));
    ok(h.dispatch("fs", "write", &json!({"path": "b.txt", "text": "y"})));
    assert!(!d.join("b.txt.bak").exists(), "默认 fs.write 不该产生 .bak");

    // lock：同一路径第二次应失败；unlock 后能再拿
    ok(h.dispatch("fs", "lock", &json!({"path": "a.txt"})));
    let e = err(h.dispatch("fs", "lock", &json!({"path": "a.txt"})));
    assert_eq!(e.code, "LOCK_TIMEOUT", "{}", e.message);
    ok(h.dispatch("fs", "unlock", &json!({"path": "a.txt"})));
    ok(h.dispatch("fs", "lock", &json!({"path": "a.txt"})));
    ok(h.dispatch("fs", "unlock", &json!({"path": "a.txt"})));
    let _ = std::fs::remove_dir_all(&d);
}
