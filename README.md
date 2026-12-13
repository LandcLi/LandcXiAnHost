# Landc XiAn Host

插件化工具箱宿主。**桌面端和移动端是两套语言、两套 UI，只共享一份 Rust 核心**（甲方 2026-12-06 定，D070）：

| | 桌面端 | 移动端 |
|---|---|---|
| UI 语言 | **TypeScript**（React，跑在 webview 里） | **Dart**（Flutter 自绘） |
| 载体 | `host-tauri/`：Tauri 2 + Rust 主进程 + `src/*.tsx` | `host-mobile/`：`runtime/`（纯 Dart，可 `dart test`）+ `app/`（Flutter 壳） |
| `host_call` 由谁实现 | Rust 的 `host_call_trampoline` | Dart 的 `NativeCallable` |
| 共享的那一份 | `rust/host-core`（manifest / 依赖图 / 权限闸门 / 缓冲区协议 / `hostcall` 的 fs·kv） | 同一份，经 `rust/host-mobile-core` 的 C ABI（`xianhost_*`）由 `dart:ffi` 加载 |

**这不是「一套代码出五端」。** Tauri 2 自己确实能编 Android/iOS，但我们**不用它做移动端**：
移动端是 Flutter。上面那行 `host_call` 的差别决定了 UI 层契约必然分叉（D070），
所以**插件也分两类** —— 桌面插件带 `webui/`（HTML 面板），移动插件是 Flutter 页。
想让两端长得一样，只会得到两套都别扭的界面。

需求与架构见 `docs/需求文档/Landc-XiAn-Host.md`（v3）。

## 结构

```
LandcXiAnHost/
├── rust/
│   ├── host-core/             两端共用的宿主核心（唯一一份）
│   ├── host-mobile-core/      把核心包成 C ABI（xianhost_* 导出），供 dart:ffi
│   └── minimal-plugin/        3 个符号的最小插件（测试夹具，含 relay 透传）
├── host-tauri/                桌面端：Tauri 2 + Rust + React（见其 README）
│   ├── src/                   TS 外壳：App.tsx / api.ts / styles.css
│   └── src-tauri/src/         Rust 主进程：main / manager / loader / protocol / commands
├── host-mobile/               移动端：Dart/Flutter（见 host-mobile/README.md）
│   ├── runtime/               Dart 侧：加载核心、把 host_call 落到 Dart
│   └── app/                   Flutter 壳：open/install/load/invoke/日志
└── tooling/                   构建与自测：check-desktop-host / check-mobile-host / build-apk / build-artifacts
```

**插件源码不在本仓**（`plugins/` 在 24e4928 已删）：插件住在各自的产品仓，
例如 `../LandcNote/rust/note-plugin`、`../LandcClientPlugins/LandcMcpManager`。

## 关键设计

- **统一 C ABI**（v3，调用方缓冲区模式）：`plugin_init_v3` / `plugin_invoke` / `plugin_dispose`。
  宿主给缓冲区，跨边界零内存所有权转移。契约只在一处实现：`LandcClientFrame/rust/kit-plugin`。
- **通用加载器**：桌面用 [libloading](https://docs.rs/libloading) 直接 dlopen 任意插件 cdylib；
  移动用 `dart:ffi` 加载同一份 `.so`。**每个插件不需要自己编 .node / .dart**。
- **权限判定不是两端差别**：桌面和移动都调 `host_core::perm::Caller::authorize`（D089），
  差别只在「`host_call` 由谁接」。
- **`plugin://` 自定义协议**：安全加载插件 `webui/` 静态资源，防路径逃逸（桌面）。
- **双面桥**：`WebviewWindowBuilder::initialization_script` 注入 `window.host` → `__TAURI_INTERNALS__.invoke`。

## 环境要求

- 桌面：Node 20+、pnpm 10+、Rust 1.77+（Windows 需 MSVC 链接器）、WebView2 运行时
- 移动：Flutter SDK + Android NDK（交叉编 `.so`，见 `host-mobile/README.md`）

## 常用命令

```bash
pnpm install                    # 安装依赖（首次）

# 桌面
pnpm dev                        # 开发模式（HMR，弹 GUI 窗口）
pnpm build:web                  # 只出前端 dist（webview 里那份界面）
pnpm e2e                        # 无头自测：不开 GUI，跑完整链路

# 桌面产物（插件包 / 独立桌面程序 / 独立程序+模块导出）—— 构建规则在契约仓
bash ../LandcClientFrame/tooling/build-artifacts.sh ../LandcNote/rust/note-plugin --release

# 移动端（Dart 那一半）
bash tooling/check-mobile-host.sh   # Rust + Dart 全链路
bash tooling/build-apk.sh           # 交叉编 .so → 打 APK
```

> 注意：在 WorkBuddy 沙箱中启动 GUI 进程会被杀（exit code -805306369），需在独立 PowerShell 运行 `pnpm dev`。

## 试用一条插件

1. 出插件包：`bash ../LandcClientFrame/tooling/pack-plugin.sh ../LandcNote/rust/note-plugin --release`
2. `pnpm dev` 启动桌面宿主
3. 右上角「从 zip 安装」→ 选 zip → 权限确认 → 安装
4. 插件卡片点「打开」→ 面板里调 `window.host` 协议

移动端不同路：包要按平台键打（`pack-mobile-plugin.sh`），桌面 zip 里是 `note_plugin.dll`，
拿到 Android 上第一步就被拒 —— 这也是「两套语言」的代价之一，写在 `host-mobile/README.md`。

## 别把两套写混

三条判据，违反任一条就是又把两端当成一套：

1. **共享的只能是 Rust 核心**，不是 UI、不是布局、不是组件。
2. **插件 UI 分两类**：桌面 `webui/`（HTML/CSS），移动 Flutter 页。谁要求「一份 UI 两端跑」，先问它怎么处理 `host_call` 的实现差异。
3. **README/文档里不写「一套代码出五端」**。本仓能出的产物是：桌面三形态（插件包 / 独立桌面程序 / 独立程序+模块导出）+ 移动 APK，一共两套构建链。
