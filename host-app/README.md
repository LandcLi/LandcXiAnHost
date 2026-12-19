# host-app —— 通用应用壳（D152）

把**一个插件**编译成它自己的桌面应用（如 `landc-note.exe`）。不是「宿主 + 内嵌插件」：

| | 旧 ②（已废弃，不再产出） | 本应用壳 |
|---|---|---|
| 产物 | `landc-xian-host.exe` | `<id 点转横>.exe`（如 `landc-note.exe`） |
| 身份 | 宿主名/图标/版本/identifier | 插件 manifest 的 `name` / `version` / `id` / 图标 / `window` |
| 界面 | 宿主 React 壳 + 白标 + iframe | **直接载入插件 `entry`**（webui），注入 `window.host` 桥 |
| 运行时 | 完整宿主（插件管理/安装/同意） | 只带内嵌插件（主插件 + `dependencies`）声明的 host_call 服务 |
| 数据目录 | `%APPDATA%/landc.xian.host` | **同一路径**（用户第 4 点：不另起目录） |

产物只有**两种**：① 插件包 `.zip`、② 插件自己的应用（没有第三种形态，`gen-standalone` 已删）。

## 生成 + 编译

```bash
# 1) 生成身份（host-app/tauri.conf.json + dist/）并生成内嵌位（主插件 + 依赖插件）
bash LandcClientFrame/tooling/gen-app.sh LandcNote/rust/note-plugin LandcXiAnHost

# 2) 编译（shared target 复用宿主已编好的 tauri 依赖）
cd host-app
CARGO_TARGET_DIR=../host-tauri/src-tauri/target cargo build --release --offline --features custom-protocol
# 产物 target/release/landc-app.exe → 按 manifest.id 改名（如 landc-note.exe）
```

日常用 `LandcClientFrame/tooling/build-artifacts.sh <插件目录> [--release] --out <目录>`：
② 一步就是本应用壳（gen-app + 编译 + `--self-test`）。

## 托管 UI（D152，manifest.hostedUi）

「宿主托管的页面/组件」在**作为插件时不显示、作为应用时显示**，位置由插件作者在
manifest 声明，插件代码**不写任何形态判断**：

```json
"hostedUi": [
  { "id": "settings", "kind": "settings", "placement": "top-right", "showIn": ["app"] }
]
```

- 应用壳在生成的 `dist/__landc_boot.js` 里注入桥 + 托管 UI 脚本（插件装进宿主时没有这段）；
- `kind: settings` 由应用壳从 `manifest.settings` + `config.json` 渲染（紧凑 ⚙ 齿轮 → 表单）；
- `placement`: `top-left` / `top-right` / `bottom-left` / `bottom-right`（默认落点；用户可**拖动**齿轮到任意位置，松开写入 localStorage 并按 `pluginId.entryId` 记住，下次启动还原 —— D152 补）；
- `showIn`: 默认 `["app"]`；写 `"plugin"` 表示只作插件时显示（留给宿主侧同一机制）；
- 不声明 `hostedUi` 但声明了 `settings` 的老插件：自动按 `settings / top-right / app` 合成。

## 依赖插件一并编译

`manifest.dependencies` 列出的插件由 `gen-embed.sh` 递归解析（`--dep id=目录` 可显式指定，
否则在仓库根扫 `*/rust/*/manifest.json` / `*/examples/*/manifest.json`），一起链入
`embed-plugin::all()`；应用启动时 `PluginManager::load_embedded()` **只加载内嵌插件**
（主插件 + 依赖），不会去加载共享数据目录里宿主装过的其他插件。

## 自检

`landc-note.exe --self-test --data-dir <目录>`：不建窗口；加载内嵌主插件、按
`manifest.exports` 逐条调用，断言全部路由到（`NO_METHOD` 算失败）+ 入口已铺到
`plugins/<id>/<entry>`，输出一行 JSON（`ok` / `exports` / `routed` / `entry`）。

窗口模式也接受 `--data-dir <目录>`（D154）：不传仍沿用 XiAnHost 路径，传了只给
端到端实测 / 隔离运行用 —— 同一份 exe、同一套逻辑，不碰真实笔记库。

## 已知边界

- 窗口由 `tauri.conf.json`（生成）声明；启动后 `clamp_window_to_work_area` 会按当前显示器
  工作区收敛（高 DPI 下 manifest 的 1280×820 可能超屏，否则底部 UI 会落到任务栏下面）。
- 「在沙箱 shell 里启动时 WebView2 renderer 起不来」是启动环境的 Job 限制（同一方式启动旧宿主
  也白屏）；用 Explorer 双击/外壳启动即可正常渲染（本项目实测截图即如此）。
- 依赖插件的静态链接需要插件 ABI 入口避免同名 `#[no_mangle]` 符号冲突（kit-plugin 计划
  提供导出宏）；多插件链接尚未在真实双插件上验证。
- 移动端应用壳（Android/iOS）未做；同一份 manifest/托管 UI 契约留给移动载体。
