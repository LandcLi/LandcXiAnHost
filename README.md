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
│   ├── host-runtime/          纳管运行时：安装/卸载/授权/自动加载/加载与调用 + 资源代管
│   │                          **不依赖 tauri**；桌面宿主与 CLI 共用（D123）
│   ├── host-cli/              命令行：插件纳管（list/info/install/uninstall/enable/consent/invoke/cloud）
│   ├── host-mobile-core/      把核心包成 C ABI（xianhost_* 导出），供 dart:ffi
│   └── minimal-plugin/        3 个符号的最小插件（测试夹具，含 relay 透传）
├── host-app/                  应用壳（D152）：把一个插件编成它自己的桌面应用（见 host-app/README.md）
├── host-tauri/                桌面端：Tauri 2 + Rust + React（见其 README）
│   ├── src/                   TS 外壳：App.tsx / api.ts / styles.css
│   └── src-tauri/src/         Rust 主进程：main / commands / window / protocol
│                              （manager 等已搬到 rust/host-runtime，这里只剩转发层）
├── host-mobile/               移动端：Dart/Flutter（见 host-mobile/README.md）
│   ├── runtime/               Dart 侧：加载核心、把 host_call 落到 Dart
│   ├── app/                   Flutter 壳：open/install/load/invoke/日志
│   └── evidence/              真机 / 模拟器验证存档（截图与日志，只读）
└── tooling/                   构建与自测：check-desktop-host / check-mobile-host / build-apk / build-artifacts
```

`rust/` 里另有两个测试夹具：`host-plugin-e2e/`（第三方 `.dll` 端到端）与 `perm-probe/`（权限探针插件）。

**插件源码不在本仓**（`plugins/` 在 24e4928 已删）：插件住在各自的产品仓，
例如 `../LandcNote/rust/note-plugin`、`../LandcClientPlugins/LandcMcpManager`。

生成物不入库、也不留在顶层：`host-tauri/dist`、`host-tauri/node_modules`、`host-app/dist|gen`、
各 Cargo `target/`、Flutter `build/`；根目录不再有 `dist/` `out/` `target/`（打包脚本按需重新生成）。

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

- 桌面：Node 20+（自带 npm）、Rust 1.77+（Windows 需 MSVC 链接器）、WebView2 运行时
- 移动：Flutter SDK + Android NDK（交叉编 `.so`，见 `host-mobile/README.md`）

## 常用命令

```bash
cd host-tauri && npm install    # 安装依赖（首次）

# 桌面（以下两条在 host-tauri/ 目录）
npm run tauri:dev               # 开发模式（HMR，弹 GUI 窗口）
npm run build                   # 只出前端 dist（webview 里那份界面）

# 以下回到仓库根目录
# 一条命令自检（Rust 全量 + 壳单测 + 50 条无头 e2e）
bash tooling/check-desktop-host.sh

# 桌面两种产物（插件包 / 插件自己的应用）—— 构建规则在契约仓
bash ../LandcClientFrame/tooling/build-artifacts.sh ../LandcNote/rust/note-plugin --release

# 移动端（Dart 那一半）
bash tooling/check-mobile-host.sh   # Rust + Dart 全链路
bash tooling/build-apk.sh           # 交叉编 .so → 打 APK
```

> 注意：在 WorkBuddy 沙箱中启动 GUI 进程会被杀（exit code -805306369），需在独立 PowerShell 运行 `npm run tauri:dev`（host-tauri 目录下）。

## 命令行：插件纳管（`rust/host-cli`）

不用开 GUI 也能管插件。它和桌面宿主**共用同一份纳管代码**（`rust/host-runtime`，D123），
差别只有两点：没有窗口（注入 `NoWindows`）、参数从 argv 来。所以 **CLI 装的东西双击宿主就能看到**，
宿主里改的授权 CLI 也读得到 —— 因为读写的是同一个 `%APPDATA%\landc.xian.host`。

```bash
cd rust
cargo build -p host-cli            # 产物 target/debug/landc-xian-cli（不依赖 tauri，Linux 也能编）

CLI=target/debug/landc-xian-cli
$CLI version                       # 宿主版本 + 数据目录
$CLI list                          # id / 版本 / 加载态 / 授权 / 自动加载
$CLI info landc.note               # manifest、依赖、被依赖、导出方法、目录大小
$CLI install <zip>
$CLI consent <id>                  # 看要授权什么（首装必过这道闸门）
$CLI consent <id> --grant          # 放行；未授权时 invoke 会被拒
$CLI invoke <id> <method> '{"k":1}'
$CLI enable <id> / disable <id>    # 启动时是否自动加载
$CLI uninstall <id> [--force] [--purge-data]
```

全局参数：`--data-dir <目录>`（默认就是桌面宿主那个）、`--json`（机器可读）。

**两条容易误解的地方**：

- `list` 里的 `加载/运行` 只反映**本次进程内**是否加载过。命令行是短命进程，
  上一个命令加载的实例已经随进程退出 —— 显示「否」不代表插件坏了。
- CLI 与宿主**不是常驻共享内存**：两边都能改库，但一方的内存实例另一方看不到。
  桌面宿主在运行时，CLI 改授权后要么等宿主下次加载，要么在宿主里刷新。

## 上云：对象存储备份（D158/D159）

宿主自带「设置 → 上云」页与 CLI 命令，把本机 `plugin-data/` 下的插件用户数据
（笔记、任务、插件偏好）快照上传到 **S3 兼容对象存储**（AWS S3 / Cloudflare R2 / MinIO /
腾讯云 COS / 阿里云 OSS 的 S3 端点）。协议面只做 PUT / GET / ListObjectsV2 与 SigV4，
不绑定任何厂商 SDK。功能：上传快照、测试连接、自动定时上传、历史快照列表、校验后恢复。

**上传范围与键布局**

- 只上传 `<data_dir>/plugin-data/**`；插件二进制、manifest、宿主自己的 `cloud.json`（含凭证）不上传。
- 跳过 `.lock` / `.tmp` 临时文件。
- **内容寻址对象**：`<prefix>/objects/<sha256 前 2 位>/<sha256>`。同内容跨快照共享一份，
  不同内容永不互相覆盖 —— 历史快照清单里的 `key` 始终指向当时的字节。
- 每次全部文件成功后，先写 **历史快照清单** `<prefix>/manifests/<UTC 时间>.json`，再写
  **最新清单** `<prefix>/backup-manifest.json`（两者内容相同：`schema=landc.xian.host.backup.v1`、
  `files[{key,path,size,sha256}]`）。有失败不写任何清单，避免「看起来完整、实则缺文件」。
- 不删除云端旧快照（要清理请用对象存储的生命周期规则，按需要配置）。

**配置与记录**

- `<data_dir>/cloud.json`：Endpoint / Region / Bucket / Access Key / Secret Key / Prefix / PathStyle /
  AutoUpload / AutoUploadIntervalMinutes（1–10080 分钟，默认 30）。凭证明文保存在本机，界面有提示；
  对外视图不返回 Secret（只回 `hasSecret`），留空保存不会清掉已存密钥。
- `<data_dir>/cloud-state.json`：上次上传报告（成功与否、手动/自动、文件数、字节数、耗时、失败对象及原因、
  快照键与最新清单键）。
- `<data_dir>/cloud-restore-state.json`：上次恢复报告（清单键、写回/未变/失败数、留底目录）。

**自动上传**：桌面宿主与应用壳启动时各起一个后台线程（`cloud::spawn_auto_uploader`）；开启后
每 5 秒检查一次，距上次尝试（无论成败，记在 `cloud-state.json`）达到间隔才执行下一次，
不会每 5 秒打爆端点。同进程内的上传/恢复由互斥锁串行。

**恢复（下载）**：

- 从所选历史快照或最新清单恢复；先全部下载到暂存区，逐个校验 `size` 与 `sha256`，
  **任何一个不符就中止且本机数据一字不动**。
- 全部通过后，先把将被覆盖且内容确有变化的现有文件复制到
  `<data_dir>/cloud-pre-restore-<时间>/plugin-data/...` 留底，再逐个原子写回（tmp + fsync + rename）。
- 只覆盖/补充清单里的文件，**不删除**本机多出来的文件；恢复后请重启宿主，避免运行中的插件用内存旧数据覆盖回来。
- 列举历史快照需要 ListBucket 权限；「恢复最新」与上传/测试不要求 ListBucket。

**界面**（`host-tauri` 侧边栏「上云」）：填配置 → 保存 → 测试连接 → 上传到对象存储；
测试连接是真的往桶里 PUT 一个探测对象（`.landc-probe.json`），只验上传用到的能力。
页面还提供自动上传开关/间隔、刷新快照列表、选择快照、确认条与「从所选备份恢复」、
上次上传/恢复报告（自动上传后台完成时 5 秒轮询刷新）。上传与恢复都在后台线程执行，不冻结窗口。

**CLI**（与桌面共用 `host-runtime::cloud`）：

```bash
CLI=target/debug/landc-xian-cli
$CLI cloud set --endpoint https://cos.ap-shanghai.myqcloud.com --region ap-shanghai \
  --bucket my-bucket --access-key AKID... --secret-key ... --prefix landc-xian-host \
  [--auto-upload --auto-interval 30] [--path-style|--no-path-style]
$CLI cloud show            # 配置（密钥打码）+ 上次上传/恢复结果
$CLI cloud test            # PUT 探测对象
$CLI cloud upload          # 上传 plugin-data/ 快照（快照清单 + 最新清单）
$CLI cloud list            # 列出云端历史快照（新→旧）
$CLI cloud restore         # 恢复最新清单（校验 sha256 后写回，先留底）
$CLI cloud restore --snapshot <prefix>/manifests/<时间>.json   # 恢复指定历史快照
```

**边界**：需要 S3 兼容端点与凭证；历史快照无限保留（列举上限 1000 个），清理交给桶的生命周期规则；
凭证在本机明文（Unix 上文件权限 0600，Windows 仍靠用户目录权限）；不做跨进程并发锁
（宿主运行时另开 CLI 同时写同一目录属于未支持用法）；恢复只做覆盖/补充，不是整目录镜像还原。

## 工作空间（D175，目录型）

工作空间 = 一个真实目录（项目级），与现有全局数据（插件安装、全局 MCP / Skill / Note）**叠加**而不是替换。
本轮只立概念（登记、入口、信任）：插件数据与权限仍走全局 `plugin-data/<id>`，两层合并在后续决策。

- 登记表 `<data_dir>/workspaces.json`（`activeId` + `workspaces[]`：root / name / trusted / 时间），
  纯逻辑在 `rust/host-runtime/src/workspace.rs`；同一目录重复打开不新增条目，最近打开的排前面。
- 展示名优先取工作空间目录的 `.landc/workspace.json` 的 `name`（缺失或目录名兜底）。
- 目录含 `.landc` 时必须先「信任此工作空间」；`trusted` 按工作空间落盘，未信任不影响打开与全局能力。
- 界面：侧栏 logo 下方的切换器 → 当前工作空间、最近工作空间（切换 / 移除）、打开工作空间…（原生选目录）、
  关闭当前工作空间；切换不重载插件、不关闭已打开标签。

## 试用一条插件

1. 出插件包：`bash ../LandcClientFrame/tooling/pack-plugin.sh ../LandcNote/rust/note-plugin --release`
2. 启动桌面宿主：`cd host-tauri && npm run tauri:dev`
3. 右上角「安装」→ 输入框填本地 zip 路径或 http/https 下载地址（右侧文件夹图标可选本地文件回填）→ 确认清单 → 安装
4. 插件卡片点「打开」→ 面板里调 `window.host` 协议

### 安装插件（D176/D177）

- 插件管理页只有一个「安装」按钮，弹窗里是单个输入框：既可填本地 zip 路径，也可填 `http` / `https` 地址；
  输入框右侧文件夹图标打开系统选文件框，选中路径回填到输入框。回车或点「安装」后先读 manifest，
  界面显示插件名 / ID / 版本 / 权限 / 大小，点「确认安装」才安装并落授权。
- 远程地址下载到系统临时目录（`<tmp>/landc-xian-host-downloads/`），取消、安装完成或出错都会删掉临时副本；
  本地路径只读，不复制、不删除。单包上限 **200 MB**，最多 5 次重定向，连接 10s / 整体 300s 超时。
- 下载与校验逻辑在 `rust/host-runtime/src/fetch.rs`（不依赖 Tauri）；命令是
  `host_shell_pick_plugin_file` / `host_shell_prepare_plugin_install` / `host_shell_install_fetched_plugin` /
  `host_shell_discard_fetched_plugin`，后两个用一次性 token 换取已就位的包（前端不能传任意本地路径给安装命令）。
- 边界：不验签、不做哈希白名单，只校验「是合法 zip 且 manifest 通过宿主校验」；
  本地与远程同一条信任口径（读清单 + 用户确认）；CLI 的 `install` 未接远程地址。

### 更新插件（D178）

- manifest 可声明 `updateUrl`（http/https，指向该插件的**最新版 zip**；其他写法在校验阶段直接拒）。
  不声明 = 宿主内不能检查更新，卡片「更多 → 检查更新」置灰并说明原因。
- 卡片「更多」菜单新增「检查更新」（顺序：独立打开 / 检查更新 / 详情 / 设置 / 卸载）：
  下载 `updateUrl` → 读包内 manifest → id 必须一致且版本严格更高才算有更新
  （`v旧 → v新` 按 `semver_gte` 偏序比较，与降级判据同口径）；否则提示「已是最新版本」或
  「更新源版本更旧」，并当场删除临时包。内嵌插件直接报错（代码在 exe 里，换 zip 不生效）。
- 有更新时进入确认弹窗：标题「更新插件」，版本显示 `v旧 → v新`，权限与已装版本逐条做差异
  （`新增权限：…` 用危险色，`移除权限：…` / `权限无变化`），确认才覆盖安装；取消即删临时副本。
- 手动「安装」同 id 的更高版本 zip 也按更新显示（旧版本与权限差异由后端 `previous` 字段给出）；
  同版本或更低版本仍是「确认安装」，降级在 `host-core::install` 被拒（错误码 315）。
- 更新成功后：沿用覆盖安装语义（关独立窗口 + 停旧实例 + 整目录替换），插件数据目录
  `plugin-data/<id>` 与授权记录按新声明更新；提示「已更新 名称 v旧 → v新」，
  该插件已打开的嵌入标签一并撤掉（旧 iframe 不能留）。
- 命令 `host_shell_check_plugin_update`。边界与安装相同：**不验签、不做哈希白名单**，
  更新源只是另一个 zip 来源；没有后台自动检查，需用户点「检查更新」。

### 更新宿主自身（D179）

- **更新源写死在宿主里**：GitHub Release（`LandcLi/LandcXiAnHost` 的 `releases/latest`），
  界面不提供地址输入。发布约定：tag 写语义化版本（`v0.2.0` 或 `0.2.0`），
  asset 名为 `landc-xian-host-windows-x64.zip`（含 `landc-xian-host.exe`，可再带 `WebView2Loader.dll`）。
- 设置 → 软件信息下方「更新」区：进入即自动检查，「检查更新」可手动重查；启动时也会静默检查一次，
  有新版才提示。有新版显示 `发现新版本 v新（当前 v旧）` 与 release 说明；没有匹配本平台的 zip 时
  「下载并更新」置灰并说明原因。
- 「下载并更新」：下载 zip 到 `%TEMP%\landc-xian-host-update\` → 只取其中的 `landc-xian-host.exe`
  （不按条目路径解压）→ 起一个隐藏的 PowerShell 助手等宿主退出后覆盖当前 exe，并用原参数重启
  （`--data-dir` 等保留，临时目录随之清理）。成功后宿主自动退出再回来。
- 命令 `host_update_check` / `host_update_install`（安装命令不带任何地址参数，URL 只来自检查结果）；
  逻辑在 `host-tauri/src-tauri/src/self_update.rs`。
- 边界：**不验签、无哈希白名单**；只替换 exe（不改 `WebView2Loader.dll`）；仅 Windows 能自助安装；
  无下载进度、不能中途取消；只认 `/releases/latest`（预发布版本不会提示）。
- 仓库已公开，首个 Release 是 **v0.2.0**（asset `landc-xian-host-windows-x64.zip`）。发新版本：
  1. 同步改 `host-tauri/src-tauri/tauri.conf.json`、`Cargo.toml`、`package.json` 的版本号并提交；
  2. `npx vite build --emptyOutDir false`（先确保 `dist/` 是真构建）→ `cargo build --release --offline --features custom-protocol`；
  3. 把 `target/release/landc-xian-host.exe`（可带 `WebView2Loader.dll`）打成 `landc-xian-host-windows-x64.zip`；
  4. `git tag vX.Y.Z && git push origin main vX.Y.Z`，用 `gh release create vX.Y.Z <zip> --latest --verify-tag` 上传。
- 若之后仓库改回私有：匿名请求 GitHub API 会 404（界面报「更新源不可达（HTTP 404）」），需运行时设环境变量
  `LANDCXIAN_GITHUB_TOKEN`（Bearer 认证 + API asset 下载）才查得到。测试 / 镜像用
  `LANDCXIAN_UPDATE_API` 覆盖 release JSON 地址（正常不设）。

移动端不同路：包要按平台键打（`pack-mobile-plugin.sh`），桌面 zip 里是 `note_plugin.dll`，
拿到 Android 上第一步就被拒 —— 这也是「两套语言」的代价之一，写在 `host-mobile/README.md`。

## 别把两套写混

三条判据，违反任一条就是又把两端当成一套：

1. **共享的只能是 Rust 核心**，不是 UI、不是布局、不是组件。
2. **插件 UI 分两类**：桌面 `webui/`（HTML/CSS），移动 Flutter 页。谁要求「一份 UI 两端跑」，先问它怎么处理 `host_call` 的实现差异。
3. **README/文档里不写「一套代码出五端」**。本仓能出的产物是：桌面两种产物（插件包 / 插件自己的应用）+ 移动 APK，一共两套构建链；没有「第三种形态」（D152/D153，旧独立程序/模块导出已删）。
