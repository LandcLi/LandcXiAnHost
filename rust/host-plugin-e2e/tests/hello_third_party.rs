//! 端到端验证：**真宿主核心**加载一个只依赖 `kit-plugin` 的第三方插件。
//!
//! 这不是单元测试，是把 hello-plugin.dll 当成真实插件、用 host-core 真实的
//! `PluginInstance::load`（dlopen + ABI v3 初始化 + 缓冲区协议）加载并调用。
//!
//! 为什么要单独一个 crate 跑：hello-plugin 是独立 workspace（模拟用户工程），
//! 不属于 host-core 的测试目标。这里用一次性的验证 crate 把两边接起来 ——
//! 「插件作者只碰 kit-plugin」与「宿主只碰 host-core」在源码上确实互不认识，
//! 只有运行期在 ABI 边界上相遇。这正是 D068 要证的那件事。

use host_core::plugin::{HostBridge, PluginInstance};
use serde_json::json;

/// 宿主注入给插件的 host_call —— 本样本不反向调宿主，返回 0 表示「没写」。
unsafe extern "C" fn noop_host_call(
    _ctx: *mut std::os::raw::c_void,
    _method: *const std::os::raw::c_char,
    _params: *const std::os::raw::c_char,
    _out: *mut std::os::raw::c_char,
    _out_len: usize,
) -> usize {
    0
}

#[test]
fn real_host_loads_third_party_plugin() {
    // 允许用环境变量指定 dll 路径（CI / 本机 debug/release 产物路径不同）。
    let dll = std::env::var("HELLO_PLUGIN_DLL").unwrap_or_else(|_| {
        // 默认：本 crate 在 LandcXiAnHost/rust/host-plugin-e2e，
        // 插件在 LandcClientFrame/examples/hello-plugin（跨仓兄弟目录）。
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        here.join("../../../LandcClientFrame/examples/hello-plugin/target/debug/hello_plugin.dll")
            .to_string_lossy()
            .into_owned()
    });
    assert!(
        std::path::Path::new(&dll).exists(),
        "找不到插件产物：{dll}\n先跑 `cargo build` in examples/hello-plugin"
    );

    // 临时数据目录（插件契约要求接住 data_dir）。
    let data_dir = std::env::temp_dir().join("hello-plugin-e2e");
    std::fs::create_dir_all(&data_dir).unwrap();

    let bridge = HostBridge { ctx: 0, call: noop_host_call };
    let mut inst = PluginInstance::load(&dll, &data_dir.to_string_lossy(), "{}", bridge)
        .expect("真宿主应能加载只依赖 kit-plugin 的插件");

    assert_eq!(inst.abi, 3, "应当识别为 ABI v3");

    // 调一个纯函数：证明插件业务在真宿主里真的跑起来了。
    let env = inst.invoke("hello.greet", json!({ "name": "世界" }));
    assert!(env.ok, "hello.greet 应当成功：{:?}", env);
    let data = env.data.unwrap();
    assert_eq!(data["greeting"], "你好，世界", "中文参数与返回都要按字节正确往返");

    // 回显：证明参数 JSON 从宿主走到了插件。
    let env2 = inst.invoke("hello.echo", json!({ "x": 42 }));
    assert!(env2.ok);
    assert_eq!(env2.data.unwrap()["echo"]["x"], 42);

    // 未知方法：证明错误信封形状被宿主正确解析（不是崩溃、不是静默成功）。
    let env3 = inst.invoke("hello.nope", json!({}));
    assert!(!env3.ok, "未知方法应返回失败信封");

    inst.dispose();
}
