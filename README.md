# Landc XiAn Host

插件化工具箱宿主 + 插件 monorepo。基于 **Tauri 2**（一套 Rust 代码出桌面端+移动端）。需求与架构见 `docs/需求文档/Landc-XiAn-Host.md`（v3）。

## 结构

```
LandcXiAnHost/
├── host-tauri/                Tauri 2 宿主
│   ├── src/                    React 外壳 UI（Vite）
│   │   ├── App.tsx            主布局：侧边栏 + 插件网格
│   │   ├── api.ts             invoke 封装
│   │   └── styles.css
│   └── src-tauri/src/          Rust 主进程
│       ├── main.rs            入口：builder + plugin:// 协议 + command 注册
│       ├── manager.rs        PluginManager：生命周期 / 加载 / 窗口创建
│       ├── loader.rs          libloading 通用加载器（直连 C ABI）
│       ├── manifest.rs        manifest 校验
│       ├── protocol.rs        plugin:// 处理器：安全加载插件 webui 静态资源
│       └── commands.rs         Tauri commands（外壳 UI + 插件 invoke）
└── plugins/demo-echo/         最小验证插件
    ├── manifest.json
    ├── webui/                  插件 UI（静态页）
    ├── rust-core/              统一 C ABI 实现（cdylib + CLI 验证器）
    └── scripts/build-plugin.mjs   一键 cargo build + 打 zip
```

## 关键设计

- **统一 C ABI**（v2.1，调用方缓冲区模式）：`plugin_init` / `plugin_invoke(method, params, out, out_len)` / `plugin_dispose`。宿主提供缓冲区，跨边界零内存所有权转移。
- **通用加载器**：宿主用 [libloading](https://docs.rs/libloading) 直接 dlopen 任意插件 cdylib 并调 C ABI，**每个插件不需要自己编译 .node**。
- **plugin:// 自定义协议**：安全加载插件 webui 静态资源，防路径逃逸。
- **双面桥**：`WebviewWindowBuilder::initialization_script` 注入 `window.host` → `__TAURI_INTERNALS__.invoke`。
- **异步窗口创建**：Tauri 2 同步 command 阻塞主线程事件循环，`host_shell_open_plugin` 用 async + `run_on_main_thread` + channel 同步等待结果。

## 环境要求

- Node 20+、pnpm 10+
- Rust toolchain（Windows 需 MSVC 链接器，随 Visual Studio Build Tools 安装）
- Windows 上 WebView2 运行时（Tauri 自动引导安装）

## 常用命令

```bash
pnpm install             # 安装依赖（首次）

# 插件
pnpm build:plugin         # 编译 rust-core 并打 zip → plugins/demo-echo/dist/*.zip

# 宿主
pnpm dev                 # 开发模式（HMR，弹出 GUI 窗口）

# 端到端自测（不开 GUI，自动跑完整链路后退出）
pnpm e2e
```

> 注意：在 WorkBuddy 沙箱中启动 GUI 进程会被杀（exit code -805306369），需在独立 PowerShell 运行 `pnpm dev`。

## 验证插件试用流程

1. `pnpm build:plugin` 生成 `plugins/demo-echo/dist/demo-echo-win32-v0.1.0.zip`
2. `pnpm dev` 启动宿主
3. 右上角「从 zip 安装」→ 选 zip → 权限确认 → 安装
4. 插件卡片点「打开」→ 在弹出的插件窗口里调用 window.host 协议

或直接 `pnpm e2e` 自测（已预装 demo 插件时 12/12 全过）。