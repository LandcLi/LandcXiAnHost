# Landc XiAn Host — 桌面端（Tauri 2）

插件化工具箱宿主的**桌面端**：Tauri 2 + Rust 主进程 + React/TypeScript 外壳（跑在 webview 里）。

**移动端不是这一套。** 移动端是 Dart/Flutter，在 `../host-mobile`；两端只共享 `../rust/host-core`
这一份 Rust 核心（甲方 2026-12-06 定，D070）。Tauri 2 自己确实能编 Android/iOS，但本项目
**不用它做移动端**：移动的 `host_call` 由 Dart 的 `NativeCallable` 实现，桌面的由 Rust 的
`host_call_trampoline` 实现 —— 这一处差别让 UI 层契约必然分叉，插件也随之分两类
（桌面 `webui/` 的 HTML 面板 ↔ 移动 Flutter 页）。所以本文件描述的是**桌面那一半**，
它不承诺「一套代码出五端」。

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
    ├── icons/                # 应用图标（水墨 enso：多尺寸 icon.ico + png，D173 起替换占位）
    │   └── icon.ico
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
- Node.js 20+（自带 npm）
- Windows: WebView2 运行时（Win11 自带，Win10 随 Edge 更新）

### 安装依赖
```bash
cd host-tauri
npm install
```

### 开发模式（启动 GUI 窗口）
```bash
npm run tauri:dev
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

**窗口模式接受 `--data-dir <目录>`**（D155）：不传仍用 `%APPDATA%\landc.xian.host`；
传了就和 `host-cli` / 应用壳一致，端到端实测可在隔离目录里安装/授权/写数据，
不碰用户的真实插件与授权。

### 两种产物：一条命令

```bash
bash ../tooling/build-artifacts.sh /tmp/out            # debug（构建快）
bash ../tooling/build-artifacts.sh /tmp/out --release  # 能发出去的那一份
# → landc.note-0.1.0.zip（① 插件包）
#   landc-note.exe + WebView2Loader.dll + landc.note-0.1.0.zip（② 插件自己的应用）
```

两种产物（D152/D153，没有第三种形态）：

- **① 插件包**（本宿主 dlopen）：用户把 zip 装进 `landc-xian-host` 使用。日常构建
  `bash ../tooling/build-artifacts.sh /tmp/out [--release]`，规则在契约仓
  `LandcClientFrame/tooling/build-artifacts.sh`。
- **② 插件自己的应用**（应用壳 `host-app`）：主插件 + `manifest.dependencies` 静态链进
  独立 exe，app 名称/图标/窗口/身份来自 manifest。生成与编译见 `../host-app/README.md`；
  `build-artifacts.sh` 会一步出两形态并各自自检（① 装进来的 dlopen 路径、② 应用壳 `--self-test`）。

**本 crate（`host-tauri`）只做 ① 的宿主**：不再内嵌插件。旧的 `embed-note` /
`embed-external` feature 转发、`--e2e-embedded*` / `--e2e-installed` 形态探针与
「三种产物等价」脚本（`equiv-note-plugin.sh` / `check-form-parity.py`）已在 D160 清掉；
内嵌只剩应用壳那一条路。

两个已踩过的坑（构建脚本里都留了代码）：

- **`WebView2Loader.dll` 必须与 exe 同目录**：Tauri 的 Windows 构建动态链接它，
  只拷 exe 出去会得到 `error while loading shared libraries` + 退出码 127 ——
  而 127 不是我们的程序说的，任何断言都不会因此变红。
- **`[ -x foo ] || FOO=foo.exe` 在 MSYS 上永远走第二条分支**（`test` 透明匹配
  `.exe`），于是清单里会写一个盘上不存在的文件名。改用「先试 `.exe`」的 `pick`。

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

### 上云（对象存储备份，D158 / D159）
侧边栏「上云」页管理 S3 兼容对象存储配置（Endpoint / Region / Bucket / Access Key / Secret /
Prefix / PathStyle / AutoUpload / AutoUploadIntervalMinutes），并执行「测试连接」「上传到对象存储」、
「刷新快照列表」「从所选备份恢复」。实现全部在 `rust/host-runtime/src/cloud.rs`（SigV4 纯 Rust、
内容寻址对象、快照清单、校验后恢复、自动上传线程）；这里只是命令与表单转发：

- `host_cloud_get_config` / `host_cloud_save_config`（Secret 不回显明文，留空不覆盖）
- `host_cloud_get_state`（上次上传报告；页面每 5 秒轮询，自动上传有变化时刷新）
- `host_cloud_test`（真 PUT 探测对象）/ `host_cloud_upload`（`spawn_blocking`，不冻结窗口）
- `host_cloud_list_snapshots`（ListObjectsV2 列 `manifests/`）
- `host_cloud_restore`（`manifestKey` 为空恢复最新；下载校验 sha256 → 留底 → 原子写回）
- `host_cloud_get_restore_state`（上次恢复报告）
- 启动时在 `setup` 里调用 `cloud::spawn_auto_uploader(data_dir)` 起自动上传后台线程

CLI 有同一套 `cloud show|set|test|upload|list|restore`，用于无窗口验证。上传范围、键布局、
恢复语义与边界见根 README。

### 工作空间（D175，目录型概念）

侧栏 logo 下方的切换器 + 浮层菜单：当前工作空间（未打开显示「全局」；含 `.landc` 且未信任时带
「未信任」徽标与「信任此工作空间…」入口）、最近工作空间（按最近打开倒序，点击切换，× 移除）、
「打开工作空间…」（`blocking_pick_folder`）、「关闭当前工作空间」；含 `.landc` 的目录打开/切换时弹
「信任此工作空间？」确认。状态与信任模型在 `rust/host-runtime/src/workspace.rs`（登记表
`<data_dir>/workspaces.json`），Tauri 命令 `host_workspace_get_state|pick_folder|open|set_trust|close|remove`。
本轮只做登记与信任：插件数据根 / 权限闸门 / 全局+项目级合并均未动。

### 安装插件用（D176/D177）

插件管理页工具栏只有「安装」：弹窗内单个输入框，可填本地 zip 路径或 http/https 地址；右侧文件夹图标
调系统选文件框，选中路径回填输入框（不直接安装）。提交后读 manifest → 弹窗显示插件名 / ID / 版本 /
权限 / 大小 → 「确认安装」才安装并落授权。远程地址在阻塞线程池下载到系统临时目录
（`<tmp>/landc-xian-host-downloads/`），取消/安装完/出错即删；本地路径只读不删。下载与校验的唯一实现
在 `rust/host-runtime/src/fetch.rs`；命令 `host_shell_pick_plugin_file`、
`host_shell_prepare_plugin_install`（异步，返回清单 + 一次性 token）、`host_shell_install_fetched_plugin`、
`host_shell_discard_fetched_plugin`。

### 检查更新（D178）

卡片「更多」菜单新增「检查更新」：按 manifest 的 `updateUrl`（http/https，指向最新 zip；非 http(s)
校验即拒）下载并读包内 manifest，id 必须一致且版本严格更高才算有更新，否则提示「已是最新版本」/
「更新源版本更旧」并删临时包；未声明 `updateUrl` 时菜单项置灰，内嵌插件直接报错。有更新时确认弹窗
标题为「更新插件」，显示 `v旧 → v新` 与权限差异（新增/移除/无变化，差异来自
`host_core::grant::permission_diff`，与授权判定同一个函数），确认后走原有覆盖安装路径
（停旧实例、整目录替换、`plugin-data/<id>` 不动），成功提示「已更新 名称 v旧 → v新」并撤掉该插件的
旧嵌入标签。手动安装同 id 的更高版本也按更新显示。命令 `host_shell_check_plugin_update`；
边界同安装：**不验签、不做哈希白名单**，无后台自动检查。

### 宿主自更新（D179）

更新**宿主自己**：更新源写死在 `self_update.rs`（`LandcLi/LandcXiAnHost` 的 GitHub Release
`releases/latest`），界面不输入地址。设置 → 软件信息下方「更新」区进入即自动检查、可手动重查；
启动时静默检查一次，有新版才提示。发布约定：tag 为语义化版本（`v0.2.0`），asset 名
`landc-xian-host-windows-x64.zip`，内含 `landc-xian-host.exe`。

「下载并更新」→ 下 zip 到 `%TEMP%\landc-xian-host-update\` → 只取 `landc-xian-host.exe`
（不按条目路径解压）→ 隐藏 PowerShell 助手等宿主退出后覆盖当前 exe 并按原参数重启（临时目录自清）。
命令 `host_update_check` / `host_update_install`（安装不带地址参数，URL 只来自检查结果）。
边界：**不验签**；仅替换 exe（`WebView2Loader.dll` 不动）；仅 Windows 自助安装；无进度 / 不可取消。
仓库已公开，首个 Release 为 v0.2.0；发新版本按根 README「更新宿主自身」四步走（改版本号 → 真 dist +
release 构建 → 打包 `landc-xian-host-windows-x64.zip` → tag + `gh release create --latest`）。
仓库若改回私有：匿名 404 → 设 `LANDCXIAN_GITHUB_TOKEN`（Bearer + API asset）或改回公开；
测试 / 镜像用 `LANDCXIAN_UPDATE_API` 指向本地 release JSON。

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

**「能编出来」不等于「能发」**（D120）。自己用 `cargo build` 出单文件时，三条缺一不可：

1. **前端必须是真构建的产物**。`dist/` 是 gitignore 的，仓库里不带；工作区里那个
   42 字节的 `<title>placeholder</title>` 会让 exe **双击空白、退出码 0**
   （`cargo build` 不会跑 vite）。`LandcClientFrame/tooling/build-artifacts.sh` 的 ②
   已带守卫：发现占位页会自己 `npm run build` 一次。
2. **`--release`**。debug 产物 336 MB 且带调试期开关（`LANDCXIAN_BROWSER_ARGS`、
   DevTools 端口），那是给验证用的，不是给用户的；release 约 6.5 MB。
3. **`--features custom-protocol`**。这是 `tauri build` 的生产形态；少了它就不是
   同一种东西（资源解析走开发服务器那一套）。

仍未做：**安装器与代码签名**（`bundle.targets = "all"` 从没跑过，未签名 exe 会被
SmartScreen 拦）、**WebView2 运行时**（`WebView2Loader.dll` 只是加载器，Win10 老机器
可能没有运行时）、**更新签名与崩溃日志**（D179 的自更新不验签；`eprintln` 在 release 的 GUI 进程里等于丢进黑洞）。

### 在 Linux 上构建（服务器是 Linux 时）
```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libsoup-3.0-dev \
                 librsvg2-dev libayatana-appindicator3-dev
npm install && npm run build      # 先出 dist，否则 exe 里没有界面
cargo build --release --features custom-protocol
```
**不能从 Windows 交叉编**（要 webkit2gtk 的原生库）；服务器没有图形会话时只能构建、
不能运行 —— 验界面必须在有桌面的机器上做。`.exe` 与 `WebView2Loader.dll` 在 Linux 上
一个都用不上。

## 架构要点

- **`fs` 在核心里**（`host_core::hostcall`，D089）：`host_api::fs_op` 只负责
  把「数据目录在哪」告诉它。原来这段（resolve + read/write/list/stat，约 80 行）
  是桌面独有的私有实现，移动端因此完全没有 `fs` —— 插件调 `fs.read` 拿到
  `NOT_IMPLEMENTED`，而界面上一个报错都没有。
- **统一 C ABI**（v3，缓冲区模式）：`plugin_init_v3(ctx, host_call, data_dir, config)` /
  `plugin_invoke(method, params, out, out_len)` / `plugin_dispose`。宿主给缓冲区，跨边界零内存
  所有权转移；契约签名只在 `LandcClientFrame/rust/kit-plugin` 实现一份。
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

## 调用方身份（D141：票已清）

个人工作台无授权票：宿主只有本地系统身份，`manifest.permissions` 说了算（D017）。
`--ticket` / `--pubkey` / `--revocations` / `--check-identity` / `--ticket-probe` 与
`kit-ticket` 依赖、`perm` 的票闸门、撤销表（revocation.rs）已全部删除。

## 验证记录

- CLI 验证 rust-core 业务 ✅
- 单元/集成测试 **16 条** ✅（2026-12-09）：2 条走 `HostApi::call` 验「票拦住 manifest
  允许的写、而且被拒的写真的没落盘」；1 条走 `mgr.invoke` 验业务方法
  （`TICKET_NOT_COVERED` / `TICKET_UNMAPPED` / 放行三个方向）；1 条用**桩函数指针**
  验跨插件 `plugin.call` 叠加被调方 `requires`（D147：票/requires 已删）；5 条验命令行 → 身份（不带票 = system /
  带票没公钥 / 空票 / 公钥非法 / `@文件` 读不到）；其余是卸载提示文案与入口文案。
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
- 两产物（① 插件包 / ② 插件应用）由 `../tooling/build-artifacts.sh` 产出并各自自检：
  ① 装进宿主的 zip 走 dlopen；② 应用壳 `--self-test` 按 `manifest.exports` 逐条路由
  （D152/D153；旧「三种产物等价 38 项」及其 `equiv-note-plugin.sh` 已在 D160 清掉）。

## 踩坑记录

- **icon.ico 必需**：tauri-build 在 Windows 上要求 `icons/icon.ico` 用于生成 .rc 资源文件，即使 debug build 也需要。缺失会导致 build script 失败。
- **`tauri::http` 不存在**：用 `http = "1"` crate 而非 `tauri::http` re-export。
- **`DialogExt` 只有 `dialog()` 方法**：`app.dialog().file()` 和 `app.dialog().message()`，不是 `app.file()` / `app.message()`。
- **`app.handle()` 返回引用**：`PluginManager::new(app.handle().clone())` 需要 clone。
- **`*mut u8` ≠ `*mut c_char`**：`buf.as_mut_ptr() as *mut c_char` 需要显式转换。
- **async command 返回 Result**：Tauri 2 要求 `async fn` command 返回 `Result`。同步 dialog 方法改为同步 fn 更简单。
