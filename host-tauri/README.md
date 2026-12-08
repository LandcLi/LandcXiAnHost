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

### 无头自测（不建窗口，验宿主契约）
```bash
bash ../tooling/check-desktop-host.sh      # 一条命令：Rust 全量 + 无头 e2e
# 或只跑自测：
cd src-tauri && cargo build && ./target/debug/landc-xian-host.exe --e2e
```

`--e2e` **自己造夹具**：用 `rust/minimal-plugin` 编出的 dll + 一份生成的
manifest 拼成一个 zip，走 `install_from_zip` 装进去。它不读仓库里的 `plugins/`
（那个目录在 24e4928 被删了：宿主仓库不承载插件源码）。

断言是宿主自己的契约，不是某个 demo 插件的业务行为：安装 → 未授权不许加载 →
同意后加载 → `echo`/`ping` → `relay:fs.write` 内层放行、`relay:fs.read` 内层
`PERMISSION_DENIED` → 插件自报错误码原样带出 → 依赖者存在时拒绝卸载 →
kv 落盘与读回 → 升级把权限变宽 → 旧授权不顶用（必须重新确认）→ 强制卸载 →
授权记录跟着清掉（50 条）。

### 窗口级验证（建真窗口，看界面）

`--e2e` 是**无头**的：它不建窗，所以「界面上到底画没画出来」不在它的判据里。
那一半由 `../tooling/window-verify.mjs` 补：

```bash
LANDC_WINDOW_VERIFY=1 bash ../tooling/check-desktop-host.sh
# 或只跑窗口那一段（需要 ../LandcNote 的 note 插件产物）：
node ../tooling/window-verify.mjs
```

它起真进程 → 连 WebView2 的 DevTools 端口 → **走用户真的会点的路**
（详情页 → 同意权限 → 切到「笔记」面板）→ 读 `iframe.contentDocument.body.innerText`
判断有没有那两条笔记。31 条断言，外加两个变异（不写夹具 / 面板不调 `note.list`）
用来证明这套断言不是空转。

两个前提，缺一个就跑不起来：**能渲染的桌面**（CI 会话里 WebView2 建不出来）、
**`--no-sandbox`**（本机这个 agent 会话里渲染进程不带它就一起就崩，脚本里已默认加）。

数据目录用临时目录，跑完删掉 —— 自测会安装、卸载、写授权，不能落在用户那套里。

### 界面上的授权（插件详情页）
装完不等于能跑：`ensure_loaded` 前面有授权闸门（D079）。所以详情页必须给出入口，
并把人需要判断的东西摆出来 —— 否则用户只会看到「安装成功」紧接着「权限尚未授权」，无处可点。

- 状态三态：已授权 / 已拒绝 / 需要确认；`needed` 时把**这次多要了什么、不再要什么**
  列出来（首次询问就是全量）。这些字符串由后端给（`fs:write` 这种），界面只渲染。
- 动作两个：`granted` 时只能「撤销授权」，否则只能「同意这些权限」。
- **撤销 = 停实例**：`setPluginConsent(id, false)` → `Manager::decide_consent` 内部
  先 `deactivate_force` 再落盘。界面**不**自己 unload —— 那条顺序写在调用方，
  第二个调用方（`--e2e`、以后的 CLI）就会漏。
- 权限文本（安装确认框那句「所需权限：fs:{read,write}」）由 `host_core` 的
  `Permissions::summary()` 生成，桌面与 C ABI 共用一个实现。

### 卸载：有依赖者时不给你死路
原来的流程是「先按安全那条卸 → 314 报错 → 弹一句『有依赖者』」，
而界面上**没有强制卸载的入口**（后端 `uninstall(.., force)` 一直在那儿闲着）。
用户看到一句「卸不掉」就到此为止了，唯一出路是去命令行。

现在改为：先查依赖者，再决定问什么。

- 依赖者非空 → 按钮文案直接是「强制卸载」（`title` 里列出是谁），
  弹框点名依赖者 + 说清后果，确认后**真走强制那条**（`force = true`）。
- 依赖者为空 → 普通确认框，`force` 保持调用方给的值。
- 这段判断抽成纯函数 `uninstall_prompt(name, dependents, force) -> (title, body, force)`：
  原来它散在命令里，而命令要真的 `AppHandle` 才能弹框 —— 无头环境一行都验不到。
  4 条单测钉住「标题变强制 / 正文点名 / 确认后真强制 / 没依赖者不问强制」。

没有做「递归卸载依赖者」：那是替用户决定删掉一串别的东西，代价比「删了之后
依赖者打不开（详情页会标缺失依赖）」大。也**没有**从报错文本里解析「是不是依赖者」
来判断 —— 那太脆。

### 前端独立构建
```bash
npm install     # 首次：仓库里没有 node_modules，也没有 package-lock
npm run build   # 产物在 dist/（tauri dev / build 会自己调它）
npm exec tsc -- --noEmit   # 只做类型检查，不起窗口也能验
```

### 打包发布
```bash
npm run tauri:build
# 产物在 src-tauri/target/release/bundle/
```

## 架构要点

- **`fs` 在核心里**（`host_core::hostcall`，D089）：`host_api::fs_op` 只负责
  把「数据目录在哪」告诉它。原来这段（resolve + read/write/list/stat，约 80 行）
  是桌面独有的私有实现，移动端因此完全没有 `fs` —— 插件调 `fs.read` 拿到
  `NOT_IMPLEMENTED`，而界面上一个报错都没有。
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
- `--e2e` 无头自测 **50/50** ✅（install → 授权闸门 → libloading → host_call 反向链路 →
  撤销即停实例 → kv 落盘/读回 → 升级变宽权限后旧授权不顶用 → 依赖保护 → 卸载清记录）。
  这一行以前写的是「12/12」，而实际从 `plugins/` 被删那天起就是 0/45 —— 断言数对不上是因为
  它压根没跑过。这也是为什么现在把「自测跑得起来」本身当成一条判据。
- 窗口级验证 **31/31** ✅（2026-12-09，`tooling/window-verify.mjs`）：真窗口里插件卡片 →
  详情页「需要确认」→ 点同意 → 徽标转「已授权」→ 面板 tab 自己出现 → 面板里画出
  CLI 写进库的两条笔记、计数「2 条」、另一个库里的标题不出现 → 点「嵌入打开」时
  明确说「没有嵌入页，去底部「笔记」标签」而不是给个白页面。变异 `no-fixture` /
  `broken-panel` 各让 3 条断言变红；手工变异「去掉 `ensure_web_entry`」让 2 条**文案**
  断言变红（「有没有报错」那条仍是绿的 —— 读 dll 失败也会报错，所以文案必须单独断言）。

## 踩坑记录

- **icon.ico 必需**：tauri-build 在 Windows 上要求 `icons/icon.ico` 用于生成 .rc 资源文件，即使 debug build 也需要。缺失会导致 build script 失败。
- **`tauri::http` 不存在**：用 `http = "1"` crate 而非 `tauri::http` re-export。
- **`DialogExt` 只有 `dialog()` 方法**：`app.dialog().file()` 和 `app.dialog().message()`，不是 `app.file()` / `app.message()`。
- **`app.handle()` 返回引用**：`PluginManager::new(app.handle().clone())` 需要 clone。
- **`*mut u8` ≠ `*mut c_char`**：`buf.as_mut_ptr() as *mut c_char` 需要显式转换。
- **async command 返回 Result**：Tauri 2 要求 `async fn` command 返回 `Result`。同步 dialog 方法改为同步 fn 更简单。
