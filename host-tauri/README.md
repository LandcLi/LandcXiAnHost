# Landc XiAn Host — Tauri 2 版宿主

插件化工具箱宿主，Tauri 2 + Rust + React。一套 Rust 代码编译到 Win/Mac/Linux/Android/iOS 五端。

## 工程结构

```
host-tauri/
├── package.json              # 前端依赖 + tauri-cli
├── vite.config.ts            # Vite 构建配置
├── index.html                # 前端入口
├── src/                      # React 外壳 UI
│   ├── main.tsx              # React 入口
│   ├── App.tsx               # 外壳：插件列表/安装/打开/卸载
│   ├── api.ts                # Tauri commands 封装（替代 window.hostShell）
│   └── styles.css
└── src-tauri/                # Rust 宿主核心
    ├── Cargo.toml
    ├── tauri.conf.json        # Tauri 配置（窗口/协议/打包）
    ├── build.rs
    ├── capabilities/
    │   └── default.json       # 权限声明
    ├── icons/
    │   └── icon.ico           # 占位 icon（正式版需替换）
    └── src/
        ├── main.rs            # 入口：Builder + plugins + --e2e
        ├── manifest.rs        # manifest 类型 + 校验
        ├── loader.rs          # libloading 通用加载器（直连 C ABI）
        ├── manager.rs         # 插件管理器（安装/卸载/生命周期/窗口）
        ├── protocol.rs        # plugin:// 自定义协议
        └── commands.rs        # Tauri commands（外壳 + 插件 Bridge）
```

## 快速开始

### 前置要求
- Rust 1.77+（`rustup default stable`）
- Node.js 20+
- pnpm 10+
- Windows: WebView2 运行时（Win11 自带，Win10 随 Edge 更新）

### 安装依赖
```bash
cd host-tauri
pnpm install
```

### 开发模式（启动 GUI 窗口）
```bash
pnpm tauri:dev
# 或从根目录：
# pnpm dev:tauri
```

### 端到端自测（不开 GUI，验证全链路后退出）
```bash
cd src-tauri
cargo build && ./target/debug/landc-xian-host.exe --e2e
```

### 前端独立构建
```bash
pnpm build
```

### 打包发布
```bash
pnpm tauri:build
# 产物在 src-tauri/target/release/bundle/
```

## 架构要点

- **统一 C ABI**（v2.1，缓冲区模式）：`plugin_init` / `plugin_invoke(method, params, out, out_len)` / `plugin_dispose`。宿主提供缓冲区，跨边界零内存所有权转移。
- **libloading 直连**：宿主直接 dlopen 插件 cdylib 调 C ABI，无中间层。
- **plugin:// 自定义协议**：安全加载插件 webui 静态资源，防路径逃逸。
- **双面桥**：init script 注入 `window.host` → `__TAURI_INTERNALS__.invoke`。
- **异步窗口创建**：同步 command 阻塞主线程事件循环，`host_shell_open_plugin` 用 async + `run_on_main_thread` + channel 同步等待结果。

### ABI（v2.1，缓冲区模式）

```c
int    plugin_init(const char *data_dir, const char *config_json);
size_t plugin_invoke(const char *method, const char *params_json, char *out, size_t out_len);
int    plugin_dispose();
```

## 验证记录

- CLI 验证 rust-core 业务 ✅
- `--e2e` 端到端 12/12 ✅（plugin:// 协议 → Tauri commands → libloading → rust-core）

## 踩坑记录

- **icon.ico 必需**：tauri-build 在 Windows 上要求 `icons/icon.ico` 用于生成 .rc 资源文件，即使 debug build 也需要。缺失会导致 build script 失败。
- **`tauri::http` 不存在**：用 `http = "1"` crate 而非 `tauri::http` re-export。
- **`DialogExt` 只有 `dialog()` 方法**：`app.dialog().file()` 和 `app.dialog().message()`，不是 `app.file()` / `app.message()`。
- **`app.handle()` 返回引用**：`PluginManager::new(app.handle().clone())` 需要 clone。
- **`*mut u8` ≠ `*mut c_char`**：`buf.as_mut_ptr() as *mut c_char` 需要显式转换。
- **async command 返回 Result**：Tauri 2 要求 `async fn` command 返回 `Result`。同步 dialog 方法改为同步 fn 更简单。
