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

### 三种产物：一条命令

```bash
bash ../tooling/build-artifacts.sh /tmp/out            # debug（构建快）
bash ../tooling/build-artifacts.sh /tmp/out --release  # 能发出去的那一份
# → landc.note.zip / landc-xian-host(.exe) + WebView2Loader.dll / standalone(.exe)
#   + ARTIFACTS.md
```

三份分别是：插件包（宿主 dlopen）、**独立桌面程序**（插件代码链接在 exe 里）、
独立程序 + 模块导出（`rlib` 编进普通 exe，可走 C ABI 也可
`use note_plugin::api::NoteApi` —— 那个 API **不依赖进程全局**，不必先
`plugin_init_v3`）。脚本**只构建、不断言**；三份行为等价的判据只有一处：
`../tooling/equiv-note-plugin.sh`（38 项，四种入口喂同一个判据文件）。

两个已踩过的坑，脚本里都留了代码：

- **`WebView2Loader.dll` 必须与 exe 同目录**：Tauri 的 Windows 构建动态链接它，
  只拷 exe 出去会得到 `error while loading shared libraries` + 退出码 127 ——
  而 127 不是我们的程序说的，任何断言都不会因此变红。
- **`[ -x foo ] || FOO=foo.exe` 在 MSYS 上永远走第二条分支**（`test` 透明匹配
  `.exe`），于是清单里会写一个盘上不存在的文件名。改用「先试 `.exe`」的 `pick`。

脚本最后一步会**自己跑一遍** `--e2e-embedded`：刚编出来的那份跑不起来就直接失败。

### 编译期内嵌插件（`--features embed-note`）

同一条插件工程要能出三种产物：**插件 zip**、**独立桌面程序**、**独立程序 + 模块导出**
（D068「换个链接目标」）。第一种是默认形态；第二种的宿主侧在这里：

```bash
cd src-tauri && cargo build --features embed-note
./target/debug/landc-xian-host --e2e-embedded --data-dir /tmp/embedded
```

编出来的 exe 里**没有** `note_plugin.dll`：插件代码是链接进来的，函数指针从
`host_core::PluginInstance::from_static` 进来，之后与 dlopen 那条路完全同一条：
授权闸门、面板注册、跨插件路由、`invoke` 信封一份代码。`dlopen` 与内嵌**唯一**
允许分叉的地方是「`Library` 要不要保活」。

- 默认不编这个 feature：产品形态是「用户装插件」，内嵌只是一种发行方式。
- 内嵌插件的 **manifest 用 `include_str!` 取 LandcNote 仓里那一份**，与
  `pack-plugin.sh` 打进 zip 的是同一个文件 —— 两份一分叉，「同一个插件工程」就没了。
- **二进制故意不落盘**：落一份出来，下次就可能被 `dlopen` 抢走，
  「代码真的在 exe 里」就再没人证得清。资源（manifest / 面板页）由
  `host_core::embedded::materialize` 每次启动覆盖铺进插件目录。
- 内嵌插件**不能**在应用内卸载（代码在 exe 里）：`uninstall` 直接拒绝并说明
  「要移掉得换个不带 `embed-note` 的构建」，而不是删掉目录等它下次启动复活。
- 变异开关 `mutant-dlopen` 强行让内嵌插件走 `dlopen`：判据是「同一个探针必须变红，
  且红的理由是 `dlopen` 失败」。探针在变异下照样绿，只说明它没验到「代码在 exe 里」。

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
可能没有运行时）、**更新通道与崩溃日志**（`eprintln` 在 release 的 GUI 进程里等于丢进黑洞）。

### 在 Linux 上构建（服务器是 Linux 时）
```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libsoup-3.0-dev \
                 librsvg2-dev libayatana-appindicator3-dev
npm install && npm run build      # 先出 dist，否则 exe 里没有界面
cargo build --release --features embed-external,custom-protocol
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

## 调用方身份：`--ticket`（D100 / D101）

不带票启动 = 本地系统身份，`manifest.permissions` 说了算（D017）。带票启动：

```bash
landc-xian-host --ticket @ticket.txt --pubkey "$(cat pub.hex)" --revocations revoked.txt
```

`--revocations` 的值是**路径**（不像 `--ticket` / `--pubkey` 那样支持 `@文件` ——
写 `@` 会把文件名当内容读，报「卷标语法不正确」，与撤销毫无关系）。表格式一行一个 nonce，
`#` 注释；不给就是「不查撤销」，
给了就必须读得出来（启动即失败，别让它变成「跑起来之后每次调用都拒」）。
带票的每次判定都查一次，按 `(mtime, 长度)` 缓存 —— 表变了立刻生效，
代价是每次多一次 `stat`。

票**只能收窄**能力，永远不能扩。两条闸门，一个入口（`perm::Caller::authorize`）：

| 闸门 | 管什么 | 拒绝码 |
|---|---|---|
| 能力 | `manifest.permissions` 声明了没有 | `PERMISSION_DENIED` |
| 身份 | 撤销表里有这张票的 nonce 吗 | `TICKET_REVOKED` / `TICKET_UNAVAILABLE` |
| 身份 | 调用方的票覆盖了没有 | `TICKET_NOT_COVERED` |

顺序不能换：能力不过就不读票 —— 报「票没覆盖」会把排查引到控制平面，而真因在 manifest。

**插件业务方法（`note.add` 这类）也过身份闸门**，靠 manifest 的 `requires`：

```json
"requires": { "note.add": "note:write", "note.list": "note:read" }
```

带票的调用方调一个**没声明**的方法 → `TICKET_UNMAPPED`（fail-closed）。
宿主不猜「`note.add` 大概算写」—— 猜错的方向要么是只读票能写，要么是只读方法在
只读票下也挂。不带票的本地宿主根本不看这张表。

配置错（带票没给公钥、公钥不合法、票验不过）**直接退出**：带着「以为带了票」
启动比不带票更危险。`Caller` 的 `Debug` 隐去票内容 —— 票是 bearer 凭据。

**查它认不认**：`landc-xian-host --check-identity [--ticket … --pubkey … --revocations …]`
不开窗口，把同一段 `caller_from_args` 跑一遍，打印
`{identity, subject, owner, capabilities, revoked}` 后退出。退出码 0 = 票读得懂；
`revoked` 单独一个字段（`null` = 没配撤销表，与 `false` = 查过没撤销分开）。
`tooling/check-identity-cli.sh` 用它跑真 ed25519 的 16 项判据
（`LandcNote` 的 `ticket-issue` 签发，换把公钥/改一个字节/撤销/路径写错各一条）。

## 验证记录

- CLI 验证 rust-core 业务 ✅
- 单元/集成测试 **16 条** ✅（2026-12-09）：2 条走 `HostApi::call` 验「票拦住 manifest
  允许的写、而且被拒的写真的没落盘」；1 条走 `mgr.invoke` 验业务方法
  （`TICKET_NOT_COVERED` / `TICKET_UNMAPPED` / 放行三个方向）；1 条用**桩函数指针**
  验跨插件 `plugin.call` 叠加被调方 `requires`；5 条验命令行 → 身份（不带票 = system /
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
- 三种产物等价 **38 项** ✅（2026-12-09，`../tooling/equiv-note-plugin.sh`）：同一条命令
  出 zip / 独立桌面程序 / 独立程序三份，业务判据是**一个文件**
  （`../tooling/check-form-parity.py`，5 条），喂给**四个入口**：装进来的 zip（dlopen）/
  桌面内嵌 / 独立程序 / 其中的模块 API —— 不是三套脚本各写一遍。
  另有形态自身判据（内嵌「dll 不许落盘」、装进来的「dll 必须在盘上」—— 两条互斥，
  混进共同判据就会互相冒充）+ 模块导出的 2 条（不必先 init / 两个出口同一个库）
  + 1 条变异（`mutant-dlopen` 下探针必须红且理由是 `dlopen`）。

## 踩坑记录

- **icon.ico 必需**：tauri-build 在 Windows 上要求 `icons/icon.ico` 用于生成 .rc 资源文件，即使 debug build 也需要。缺失会导致 build script 失败。
- **`tauri::http` 不存在**：用 `http = "1"` crate 而非 `tauri::http` re-export。
- **`DialogExt` 只有 `dialog()` 方法**：`app.dialog().file()` 和 `app.dialog().message()`，不是 `app.file()` / `app.message()`。
- **`app.handle()` 返回引用**：`PluginManager::new(app.handle().clone())` 需要 clone。
- **`*mut u8` ≠ `*mut c_char`**：`buf.as_mut_ptr() as *mut c_char` 需要显式转换。
- **async command 返回 Result**：Tauri 2 要求 `async fn` command 返回 `Result`。同步 dialog 方法改为同步 fn 更简单。
