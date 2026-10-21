//! CLI 验证器：不依赖宿主，直接调 C ABI 入口，验证 rust-core 业务与信封格式。

use std::ffi::{CStr, CString};
use std::os::raw::c_char;

// 引用 lib（rlib 形式），复用同一份实现
use demo_echo_core::{plugin_dispose, plugin_init, plugin_invoke};

fn invoke(method: &str, params: &str) -> String {
    let cm = CString::new(method).unwrap();
    let cp = CString::new(params).unwrap();
    // 第一次调用探长度，再分配缓冲区取结果（与宿主加载器相同的两段式调用）
    let needed = plugin_invoke(cm.as_ptr(), cp.as_ptr(), std::ptr::null_mut(), 0);
    let mut buf = vec![0u8; needed];
    // 同 crate 内调用导出函数无需 unsafe（koffi 侧才是真 FFI 边界）
    let written = plugin_invoke(cm.as_ptr(), cp.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len());
    assert_eq!(written, needed, "两段式调用长度不一致");
    let s = unsafe { CStr::from_bytes_with_nul(&buf) }
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    s.trim_end_matches('\0').to_string()
}

fn main() {
    let data_dir = std::env::temp_dir().join("demo-echo-cli");
    let c_data = CString::new(data_dir.to_string_lossy().as_bytes()).unwrap();
    let c_cfg = CString::new("{}").unwrap();
    let rc = plugin_init(c_data.as_ptr(), c_cfg.as_ptr());
    println!("plugin_init => {rc}");
    assert_eq!(rc, 0);

    for (m, p) in [
        ("echo", r#"{"message":"hello from cli"}"#),
        ("add", r#"{"a":40,"b":2}"#),
        ("hostInfo", "{}"),
        ("fail", r#"{"message":"演示错误"}"#),
        ("nope", "{}"),
    ] {
        println!("{m:12} => {}", invoke(m, p));
    }

    let rc = plugin_dispose();
    println!("plugin_dispose => {rc}");
}
