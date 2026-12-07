//! C ABI 层的权限闸门测试（不经 Dart）。
//!
//! 为什么要在 Rust 侧也测一遍：Dart 测试只能跑在有 Dart 的机器上，
//! 而 `xianhost_set_manifest` / `xianhost_gate` 的字符串与缓冲区协议是
//! C 边界上的东西 —— 越界、返回 0、内存没清，都是这一层的错。
//! 这一层在 `cargo test` 里能跑，包括交叉编译后在 Android 上跑的那天。

use std::ffi::CString;

use xianhost_core::{
    xianhost_gate, xianhost_last_error, xianhost_plugin_id, xianhost_runtime_free,
    xianhost_runtime_new, xianhost_set_manifest,
};

const BUF: usize = 8192;

fn read_buf(buf: &[u8], n: usize) -> String {
    assert!(n > 0 && n <= buf.len(), "写回长度越界: {n}");
    let end = if buf[n - 1] == 0 { n - 1 } else { n };
    String::from_utf8(buf[..end].to_vec()).expect("写回内容必须是 UTF-8")
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn gate(rt: *mut xianhost_core::Runtime, method: &str, params: &str) -> String {
    let m = c(method);
    let p = c(params);
    let mut buf = vec![0u8; BUF];
    let n = unsafe {
        xianhost_gate(
            rt,
            m.as_ptr(),
            p.as_ptr(),
            buf.as_mut_ptr() as *mut std::os::raw::c_char,
            buf.len(),
        )
    };
    read_buf(&buf, n)
}

fn set_manifest(rt: *mut xianhost_core::Runtime, json: &str) -> u32 {
    let m = c(json);
    let v = c("0.1.0");
    unsafe { xianhost_set_manifest(rt, m.as_ptr(), v.as_ptr()) }
}

fn manifest_with_perms(perms: &str) -> String {
    format!(
        r#"{{
          "id": "landc.demo-echo",
          "name": "Demo Echo",
          "version": "0.1.0",
          "platforms": ["{}"],
          "entry": "plugin.dll",
          "binary": {{ "{}": "plugin.dll" }},
          "permissions": {perms}
        }}"#,
        platform(),
        platform()
    )
}

fn platform() -> &'static str {
    xianhost_core::manifest::current_platform()
}

#[test]
fn 没设_manifest_时只放行_core_只读方法() {
    let rt = unsafe { xianhost_runtime_new(None, std::ptr::null_mut()) };
    assert!(!rt.is_null());

    let a = gate(rt, "core.ping", "{}");
    assert!(a.contains(r#""allow":true"#), "core.ping 该放行: {a}");

    let d = gate(rt, "fs.read", r#"{"path":"/etc/passwd"}"#);
    assert!(d.contains(r#""allow":false"#), "没 manifest 不该放行 fs.read: {d}");
    assert!(d.contains("NO_MANIFEST"), "拒绝理由要能区分「没设 manifest」: {d}");

    unsafe { xianhost_runtime_free(rt) };
}

#[test]
fn 坏_manifest_给_311_并留下原因() {
    let rt = unsafe { xianhost_runtime_new(None, std::ptr::null_mut()) };

    let rc = set_manifest(rt, "{ not json");
    assert_eq!(rc, 311, "非法 JSON 该报 311");

    let mut buf = vec![0u8; 1024];
    let n = unsafe {
        xianhost_last_error(rt, buf.as_mut_ptr() as *mut std::os::raw::c_char, buf.len())
    };
    let e = read_buf(&buf, n);
    assert!(e.contains("311"), "lastError 要带码: {e}");
    assert!(e.contains("MANIFEST_REJECTED"), "要带稳定的名字: {e}");

    // 缺必填字段也必须是 311（而不是 panic 或 0）
    assert_eq!(set_manifest(rt, r#"{"id":"landc.x"}"#), 311);

    unsafe { xianhost_runtime_free(rt) };
}

#[test]
fn 设了_manifest_后按声明放行_按声明拒绝() {
    let rt = unsafe { xianhost_runtime_new(None, std::ptr::null_mut()) };
    let m = manifest_with_perms(r#"{ "fs": ["own"], "ui": ["statusBar"] }"#);
    assert_eq!(set_manifest(rt, &m), 0, "合法 manifest 应当通过");

    // 正对照两对：声明过的过、没声明的拒，且判据是同一份 manifest
    assert!(gate(rt, "fs.read", r#"{"path":"a.txt"}"#).contains(r#""allow":true"#));
    assert!(gate(rt, "ui.statusBar.show", "{}").contains(r#""allow":true"#));
    assert!(gate(rt, "http.get", r#"{"url":"https://evil.com"}"#).contains(r#""allow":false"#));
    assert!(gate(rt, "ui.panel.create", "{}").contains(r#""allow":false"#));
    assert!(gate(rt, "clipboard.read", "{}").contains(r#""allow":false"#));

    // 拒绝理由里要带上声明列表，否则插件作者不知道自己少写了什么
    let d = gate(rt, "clipboard.read", "{}");
    assert!(d.contains("permissions.clipboard"), "拒绝要说清是哪个声明缺了: {d}");

    unsafe { xianhost_runtime_free(rt) };
}

#[test]
fn plugin_id_来自_manifest_而不是插件自报() {
    let rt = unsafe { xianhost_runtime_new(None, std::ptr::null_mut()) };
    let mut buf = vec![0u8; 1024];
    let n = unsafe { xianhost_plugin_id(rt, buf.as_mut_ptr() as *mut std::os::raw::c_char, buf.len()) };
    assert_eq!(read_buf(&buf, n), "{}", "没 manifest 时是空对象");

    let m = manifest_with_perms("{}");
    assert_eq!(set_manifest(rt, &m), 0);
    let n = unsafe { xianhost_plugin_id(rt, buf.as_mut_ptr() as *mut std::os::raw::c_char, buf.len()) };
    let id = read_buf(&buf, n);
    assert!(id.contains("landc.demo-echo"), "id 该来自 manifest: {id}");
    assert!(id.contains("0.1.0"), "版本也该来自 manifest: {id}");

    unsafe { xianhost_runtime_free(rt) };
}

#[test]
fn 空间不够时只回报所需长度不写越界() {
    let rt = unsafe { xianhost_runtime_new(None, std::ptr::null_mut()) };
    let m = c("core.ping");
    let p = c("{}");
    let mut small = vec![0u8; 4];
    let need = unsafe {
        xianhost_gate(
            rt,
            m.as_ptr(),
            p.as_ptr(),
            small.as_mut_ptr() as *mut std::os::raw::c_char,
            small.len(),
        )
    };
    assert!(need > small.len(), "应答放不下时该报所需长度: {need}");
    assert_eq!(small, vec![0u8; 4], "放不下就不许写，一个字节都不行");

    // 扩到刚好够，再调一次必须写全
    let mut ok = vec![0u8; need];
    let n = unsafe {
        xianhost_gate(
            rt,
            m.as_ptr(),
            p.as_ptr(),
            ok.as_mut_ptr() as *mut std::os::raw::c_char,
            ok.len(),
        )
    };
    assert_eq!(n, need);
    assert!(read_buf(&ok, n).contains(r#""allow":true"#));

    unsafe { xianhost_runtime_free(rt) };
}

#[test]
fn 空指针不会崩() {
    // 加载失败路径全在 C 边界上，这些指针任何一个为 NULL 都不该段错误
    assert_eq!(unsafe { xianhost_set_manifest(std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) }, 311);
    let mut buf = vec![0u8; 64];
    let n = unsafe { xianhost_gate(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), buf.as_mut_ptr() as *mut std::os::raw::c_char, buf.len()) };
    assert!(read_buf(&buf, n).contains("NO_RUNTIME"), "空运行时该报 NO_RUNTIME");
    unsafe { xianhost_runtime_free(std::ptr::null_mut()) };
}
