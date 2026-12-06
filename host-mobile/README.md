# host-mobile —— XiAnHost 的移动宿主（Flutter + Rust 核心）

## 这是什么

D070 拍定：移动端用 Flutter，**两端 UI 分开、核心一份**。这个目录是移动端那一半。

```
rust/host-core/        宿主核心：manifest 校验、依赖图、插件加载、缓冲区协议
rust/host-mobile-core/ 把核心包成 C ABI（xianhost_* 七个导出）
host-mobile/runtime/   Dart 侧：加载核心、把 host_call 落到 Dart（纯 Dart，可 dart test）
host-mobile/app/       Flutter 壳：打开核心 / 加载插件 / 调用 / 看反向调用日志
tooling/check-mobile-host.sh  一条命令跑完整闭环
```

桌面（`host-tauri`）与移动共用 `host-core`。差别只有一处：
**`host_call` 由谁实现** —— 桌面是 Rust 的 `host_call_trampoline`，
移动是 Dart 的 `NativeCallable`。

## 跑

```bash
bash tooling/check-mobile-host.sh
```

或分开跑：

```bash
cd rust && cargo build && cargo test          # 7 条：加载/回显/反向调用/扩容/错误码
cd host-mobile/runtime && dart pub get && dart test   # 11 条：Dart 当宿主
```

## 口径（别把绿当成「移动端能跑」）

| 已验 | 未验 |
| --- | --- |
| Windows 上 Dart VM 加载 `xianhost_core.dll` 并跑通 ABI v3 | **Android 上的 `dlopen`（D070 推翻条件 1）** |
| 插件反向调宿主，落到的是 Dart 实现 | **Flutter 引擎进程内的 ffi**（本机无 VS 工具链，见下） |
| 100 KB 结果触发扩容重试 | 多插件并发加载 |
| 加载失败的 3xx 码与 `lastError` | 权限模型在 Dart 侧的落地 |
| Flutter 壳 `analyze` 干净、widget test 过 | APK 打包（`.so` 还没进 jniLibs） |

**为什么「Flutter 引擎内」要单独一行**：`dart test` 跑的是 Dart VM，`flutter test
integration_test -d windows` 跑的是引擎进程，平台线程、CWD、符号可见性都可能不同。
本机 `flutter test integration_test -d windows` 直接报
`Unable to find suitable Visual Studio toolchain`（`flutter doctor` 的 VS 检查也被
沙箱拦了 `reg.exe`），所以**这条路本机走不通**，代码留在 `app/integration_test/`，
换一台有 VS 的机器能直接跑。

## 三个已经踩过的坑

1. **`String.length` 是 UTF-16 单元，不是字节数。** 写 ABI 缓冲区必须用
   `utf8.encode(...).length`。这个错误在纯 ASCII 测试里完全看不出来 ——
   第一版 11 条断言全绿，是变异测试 + 一条中文回调断言才把它钉住。
2. **`NativeCallable.isolateLocal` 的回调不能捕获**，只能是顶层函数。
   所以「当前 handler」只能放模块级 → **一个 isolate 只能有一个活跃 Runtime**。
3. **`exceptionalReturn: 0` 是必须的**：Rust 侧把 0 当合法的「写 0 字节」，
   Dart 的异常路径不能让 0 变成未定义值。

## 还没做

- Flutter app 壳（列表 / 启停 / 调用面板）
- Android 打包：`cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release`
- 权限：`manifest.permissions` 现在由宿主核心校验，但**执行**在各自宿主侧；
  移动端还没接
