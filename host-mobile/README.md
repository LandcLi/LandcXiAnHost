# host-mobile —— XiAnHost 的移动宿主（Flutter + Rust 核心）

## 这是什么

D070 拍定：移动端用 Flutter，**两端 UI 分开、核心一份**。这个目录是移动端那一半。

```
rust/host-core/        宿主核心：manifest 校验、依赖图、权限闸门、插件加载、缓冲区协议
rust/host-mobile-core/ 把核心包成 C ABI（xianhost_* 十九个导出）
rust/minimal-plugin/   3 个符号的最小插件（测试夹具，含 relay: 透传）
host-mobile/runtime/   Dart 侧：加载核心、把 host_call 落到 Dart（纯 Dart，可 dart test）
host-mobile/app/       Flutter 壳（D163）：插件列表/详情/授权/安装确认/WebView/设置（水墨丹青 + landc_kit_ui）
tooling/check-mobile-host.sh  一条命令跑完整闭环
```

桌面（`host-tauri`）与移动共用 `host-core`。差别只有一处：
**`host_call` 由谁实现** —— 桌面是 Rust 的 `host_call_trampoline`，
移动是 Dart 的 `NativeCallable`。权限判定不是差别：两端都调
`host_core::perm::Caller::authorize`。

## 跑

```bash
bash tooling/check-mobile-host.sh   # Rust + Dart 全链路（含 18 条 Flutter widget 测试）
bash tooling/build-apk.sh           # 交叉编译 .so → 打 APK → 断言包里有货
```

> **Flutter 壳的 path 依赖需要兄弟仓 `LandcClientFrame`**（D163）：
> `host-mobile/app/pubspec.yaml` 里 `landc_kit_ui` 指 `../../../LandcClientFrame/dart`。
> 因此移动端**不再是「只 clone 这一个仓就够」** —— 构建 APK / 跑 widget test 前，
> 需把 `LandcClientFrame` clone 到本仓同级目录（CI 移动 job 已钉 `370f198`）。

或分开跑：

```bash
cd rust && cargo build && cargo test                 # 整仓 141 条（2026-12-09）
#   这一行以前写「55 条（闭环 7 / manifest 13 / 闸门 13 / C ABI 6 / 安装与生命周期 16）」，
#   那是某个子集的旧数。现在 host-core 与移动共用同一份核心，（D147：票/撤销/requires 已清），
#   所以报整仓的总数（`cargo test --workspace` 的通过条数），不再按子集拆 —— 拆了必然过期。
cd host-mobile/runtime && dart pub get && dart test   # 41 条：Dart 当宿主 + 权限闸门 + 安装 + 生命周期 + 用户授权 + 依赖保护 + 重启重开
cd host-mobile/app && flutter test                     # 18 条：壳流程（假后端）+ demoHostCall 契约
```

## 壳（D163）：产品化的移动端界面

2026-12-22 把原来 845 行的调试壳（手填路径、原始 JSON 文本框、调试按钮）重写成
两端口径一致的**产品壳**；视觉与 LandcNote 移动端同一套（水墨丹青 + `landc_kit_ui`，
`themeMode: ThemeMode.system`）。

信息架构（底部导航两个 tab）：

- **插件**：列表卡片（名称、`id · v版本`、状态点：不健康 / 运行中 / 需确认 / 已授权 /
  已拒绝 / 状态未知）+ 刷新 + 「安装插件」；空态引导安装；打开核心失败显示原因与「重试」。
- **安装流程**：系统文件选择器挑 `.zip` → `install`（**装完不加载**）→ 确认页列权限组
  （中文分组 + `InkBadge` 计数）→「同意并加载」或「拒绝」。同意但加载失败（如 313）分开
  报「已同意，但…」，不假装两件事都成了。
- **详情页**：授权摘要与差异（`added` / `removed` 用 `describePermissionToken` 原样保留
  token）、同意并加载 / 拒绝 / 撤销授权、权限清单、打开界面（仅当存在 `webui/index.html`，
  否则按钮禁用并说明）、卸载（314 被依赖时弹窗说明，再点「强制卸载」）。
- **设置**：主题（跟随系统）、插件目录（只读展示，来自 `path_provider`，不再手填）、
  清理安装残留、授权记录（损坏记录给 `loadError` 提示）、应用与运行状态。

实现约束：

- `HostBackend` 是唯一的 FFI 接触面（`RuntimeHostBackend` 转发 `HostRuntime`）；`HostController`
  只管状态与动作，授权/权限闸门/依赖保护/降级拒绝**仍只在 Rust 判**，UI 不复制判据。
- `permissions.dart` 只做文案映射（`fs:own` → `文件 · 本插件命名空间内`），不做授权判断。
- Android 的 zip 选择走本仓 `MainActivity` 的 `MethodChannel('landc.xianhost/file_picker')`
  （`OpenDocument` 选完复制到 `cacheDir/picked/<name>.zip` 再把路径给 Rust），不引第三方
  file_picker 包；iOS 未实现（调用会抛 `UnsupportedError`）。
- 依赖：`landc_kit_ui`（兄弟仓 path，见上）+ `path_provider`；移除了 `material_ui`。
  Flutter 3.50 把 `package:flutter/material.dart` 标成 deprecated（建议 `material_ui`），
  但 `landc_kit_ui` 的类型基于 flutter/material，两者混用会撞类型，故壳统一用
  `package:flutter/material.dart`，9 个文件以 `// ignore_for_file: deprecated_member_use`
  注明 D163（推翻条件见 D163）。
- 测试：`test/widget_test.dart` 18 条，用 `FakeHostBackend` + 假 `PickZip` 注入，不碰
  `.dll` / `.so`：空态、清理残留、列表/详情、同意加载与撤销、needed 拒绝、无界面禁用、
  安装确认同意/拒绝/313/安装失败/取消选择、314 取消与强制、授权记录与损坏记录、核心
  打开失败重试、`permissions` 纯函数 2 条、`demoHostCall` 4 条。`flutter analyze lib test`
  零 issue；关键变异（把 `grant` 的 `allow` 写死为 true）实测 3 条用例变红。

## 权限怎么落地的

```
插件调 host_call("fs.read", {...})
      ↓  C ABI（Dart 的 NativeCallable）
Dart _dispatchHostCall
      ↓  xianhost_gate(method, params)   ← 不在这里判断，只转述
host_core::perm::Caller::authorize     ← 唯一的判据（能力 → 身份；桌面调同一个）
      ↓  拒绝 → {"ok":false,"error":{"code":..}} 直接写回插件，**handler 不会被调**
      ↓  放行 → 应用自己的 onHostCall
```

三层判定，顺序不能换：

1. **无需声明**：`core.ping` / `core.log` / `core.version`（方法级白名单，`core.*` 不整段放行；
   这三个也不进票那一段 —— 它们不读用户数据）
2. **方法级**：`fs.read` 的 `fs`/`read` 是否在 `permissions.fs` 里
3. **参数级**：`http` 的 url 是否命中域名白名单（取 host 比，不是拿域名比完整 URL）、
   `plugin.call` 的目标是否声明、`ui.*` 的组件类型是否声明

失败方向一律 **fail-closed**：没 manifest → 除上面三个方法外全拒（`NO_MANIFEST`）；
运行时没就绪 / 缓冲区协议异常 → 拒（`NO_RUNTIME` / `BAD_GATE`）。

## 授权：声明不等于同意

上面那三层判的是「manifest 里写了什么」，还差一句「用户答没答应」。落地在
`host-core::grant`，桌面与移动共用一份 `grants.json`：

```
install(zip)  →  装完不加载
      ↓
consent(root,id)  →  {state: granted|denied|needed, added:[..], removed:[..]}
      ↓  needed 时把 added/removed 摆给用户看
grant(root,id,allow)  →  落盘 {pluginId, granted, permsFingerprint, declared, decidedAt}
      ↓
installAndLoad()  →  只认 granted，其余一律 313（codeNotGranted）
```

两条规矩：

- **绑指纹，不绑版本**：权限没变的升级不重复问；任一声明增删都重问，并指出
  具体是哪几条（`added` / `removed`）。
- **坏记录 = 没记录**：`grants.json` 坏了、或记录里的指纹与它自己存下的权限对不上，
  一律丢弃并报 `loadError` —— 「读不出来」不能等于「已同意」。

## 安装：一个 zip 换掉「手填路径」

```
xianhost_install(zip, plugins_root)          → {ok, id, version, dir, binary, manifest}
      ↓ 包里取出 manifest.json，走与 setManifest 完全相同的校验
再解压到 <plugins_root>/<id>/                  → 先解到 .tmp-*，再整体换名
      ↓
xianhost_set_manifest(manifest) → xianhost_load(binary)   ← Dart 的 installAndLoad 一步做完
```

判据落在两处，都做了：

- **坏包一个字节都不落地**：先校验全部条目名（`..`、绝对路径、盘符一律拒），
  **再**解压。不是「跳过可疑条目」—— 那样会给出一个半好的包。测试里连
  「坏包是否创建了目标目录」都要断言，否则两层校验删了一层也测不出来。
- **装完的二进制真的能加载**：断言不是「目录存在」，而是 `dlopen` + `invoke` 通。

## 装完之后：列出 / 卸载 / 清残留

```
xianhost_list(root)              → {ok, plugins:[{id,version,dir,binary,problem}]}
xianhost_uninstall(root, id)     → {ok} / {ok:false,code:312|314,message}
xianhost_uninstall_force(root,id)→ 同上，但忽略依赖关系
xianhost_cleanup(root)           → {ok, removed:[名字]}
```

`problem` 非空表示这个目录**不健康**，三种情况各有各的话：没有 manifest、
manifest 说得出但没有那份二进制、目录名与 `manifest.id` 不一致。
第三种尤其要标出来 —— `uninstall(id)` 是按目录名找的，这种目录删不掉。

**重启之后怎么重新打开**：`xianhost_load_installed(root, id)` —— 读 manifest →
校验 → 查授权 → dlopen，四步全在 Rust（与桌面共用）。没有它，用户关掉应用就
再也打不开已经装好的插件，只能重新挑一次 zip；这是移动端原来真实存在的洞，
而它与「装上就能用」的体验差得很远。

**默认卸载会拒绝「还有插件依赖它」的那个（314）**，`message` 里带依赖者 id。
判据是 `host_core::install::dependents_of`：只看磁盘上的 manifest，不看加载状态 ——
依赖者此刻没加载，不代表下次打开时不缺东西。解析刻意宽松（只取 `dependencies`
的键名），因为「依赖者自己不健康」不等于「它没声明过这层依赖」。
确实要删就调 `uninstall_force`：名字里带 force 是有意的，调用点必须先承认
「我知道会连累谁」。桌面上原本有个 `check_unload_safe` 干这事，但它只在
「依赖者已加载」时才拦，而且调它的 `deactivate` 从没人调 —— **零引用的假保护
比没有保护更坏**，所以整段删掉，判据搬进 core 由两端共用。

`uninstall` 把 `id` 当不可信输入：`safe_rel` + 单段 + 非点开头，三道都用上。
**这三道互相兜底，删掉任何一道另外两道仍然拦得住**，所以「单道被删」这种变异
不会红 —— 变异要么删掉全部三道（行为变了，红），要么证明不了什么。
这不是断言弱，是叠加防御的固有性质，写在这里免得上当。

## 口径（别把绿当成「移动端能跑」）

| 已验 | 未验 |
| --- | --- |
| Windows 上 Dart VM 加载 `xianhost_core.dll` 并跑通 ABI v3 | **Android 上的 `dlopen`（D070 推翻条件 1，要真机）** |
| 插件反向调宿主，落到的是 Dart 实现 | **Flutter 引擎进程内的 ffi**（本机无 VS 工具链，见下） |
| 100 KB 结果触发扩容重试 | 多插件并发加载 |
| 加载失败的 3xx 码与 `lastError` | 真机上权限闸门的行为（同一份代码，路径未验） |
| 权限闸门：拒绝发生在 handler 之前、拒绝理由带声明列表 | **真机上的授权交互**（同一份代码，路径未验） |
| Flutter 壳 `analyze` 干净、18 条 widget test 过（假后端，不碰 `.dll`） | **真机上的壳全流程**（系统选择器选 zip / 授权交互 / WebView / 打开界面 / 卸载）一次人工点击都没有；Android `OpenDocument` 通道只有代码与假 `PickZip` |
| 安装：合法包装得上、装完能 dlopen、坏包零落地、zip-slip 被拦 | 安装**在真机上**的行为（同一份代码，路径未验） |
| 生命周期：列出（含三种不健康）、卸载、清残留、穿越 id 被拒 | 卸载后**重新安装同版本**的完整回归（没验过组合路径） |
| 用户授权：同意/拒绝落盘、权限一变就重问、坏记录按没问过处理 | 真机上**撤销**的交互（同一份代码，路径未验） |
| 撤销授权 = 收回许可 **并停掉已加载实例**（不靠界面记得 `unload`） | |
| 数据目录 `.data/<id>` 与安装目录分开：覆盖安装不动插件数据 | 真机上「升级后插件还记得自己的库」这条路径 |
| 壳的 `host_call` 只回**明确实现**的三个只读方法，其余 `ok:false`（含 `plugin.call`） | 跨插件调用在移动端**不可用**（runtime 单实例），不是「没接好」 |
| 依赖保护：有插件依赖时拒绝卸载（314 且带依赖者 id），`_force` 才删 | |
| 卸载正在跑的那个：先停实例再删（Windows 上 DLL 映射着时删不掉）；被 314 拒绝时**不**停实例 | Android 上「`unlink` 成功但实例还活着」那条分支（Windows 上第一次尝试必失败，走不到） |
| 升级正在跑的那个：装得进去、装完还能调（覆盖安装靠 `rename` 挪开旧目录，不是先删） | 跑的是**新二进制**这一点（夹具只有一份二进制，`pluginId` 读 manifest，证不了 dlopen 的是新文件） |
| 降级被拒（`315`）且已装的那份一个字节没动；同版本与升级允许（变异去掉判据会红） | 真机上的降级提示（同一份代码，路径未验） |
| `fs` 在核心里：`relay:fs.write` 真的写进 `.data/<id>`，未声明的 `read` 被拒（`PERMISSION_DENIED`），`..` 被拒（`PATH_FORBIDDEN`）且外面没有落文件 | 真机上的文件权限（同一份代码，路径未验） |
| `kv` 在核心里：`relay:kv.set` 后读得回来、值落盘到 `.data/<id>/kv.json`、没存过的键给 `null` | 真机上的持久化（同一份代码，路径未验） |
| 回复形状在运行时归一：handler 回平铺对象→插件收到信封、回信封→原样、抛异常→`HOST_ERROR` 信封 | 真机上第三方 handler 的写法（同一份代码，路径未验） |
| 重启后重新打开：`loadInstalled` 读回 manifest+binary，未授权仍 313 | |
| 交叉编译 arm64-v8a / x86_64，19+3 个导出符号齐 | |
| APK 里两个 ABI 都有 `.so`，`kernel_blob` 含 `relay:fs.read` 与 `xianhost_gate` | |

**为什么「Flutter 引擎内」要单独一行**：`dart test` 跑的是 Dart VM，`flutter test
integration_test -d windows` 跑的是引擎进程，平台线程、CWD、符号可见性都可能不同。
本机 `flutter test integration_test -d windows` 直接报
`Unable to find suitable Visual Studio toolchain`（`flutter doctor` 的 VS 检查也被
沙箱拦了 `reg.exe`），所以**这条路本机走不通**，代码留在 `app/integration_test/`，
换一台有 VS 的机器能直接跑。

## host_call 现在分两层

| 层 | 谁实现 | 有哪些 |
| --- | --- | --- |
| 核心（`host_core::hostcall`） | 两端同一份 Rust | `fs`（read/write/list/stat + 沙箱）、`kv`（get/set/delete，落 `kv.json`） |
| 注入（`HostBridge`） | 桌面 `host_api` / 移动 Dart 壳 | `db` `http` `clipboard` `notify` `kv` `ui` `plugin` `core` |

移动端的 `xianhost_load` 给插件的**不是** Dart 的 `(ctx, fn)`，而是核心里那层
转发（`LocalHost`）：先过 `perm::Caller::authorize`（本地身份，无票），
再看是不是核心里能答的，剩下才转给 Dart。
闸门放在这里是因为 Dart 忘调一次 `xianhost_gate` 就是全放行，而那种「忘调」
不会有任何报错。

**为什么 `fs` 要进核心**：它原来只长在桌面壳里（约 80 行私有方法）。移动端因此
完全没有 `fs` —— 声明了 `permissions.fs` 的插件调 `fs.read` 会一路落到 Dart 壳，
拿到 `NOT_IMPLEMENTED`。同一件事两种实现，其中一种不存在。

## 已经踩过的坑

1. **`String.length` 是 UTF-16 单元，不是字节数。** 写 ABI 缓冲区必须用
   `utf8.encode(...).length`。这个错误在纯 ASCII 测试里完全看不出来 ——
   第一版 11 条断言全绿，是变异测试 + 一条中文回调断言才把它钉住。
2. **`NativeCallable.isolateLocal` 的回调不能捕获**，只能是顶层函数。
   所以「当前 handler」「当前 runtime」只能放模块级 → **一个 isolate 只能有一个活跃 Runtime**。
3. **`exceptionalReturn: 0` 是必须的**：Rust 侧把 0 当合法的「写 0 字节」，
   Dart 的异常路径不能让 0 变成未定义值。
4. **`permissions.http` 的白名单是域名，不是操作名。** 原来 `allows("http","get")`
   拿 `get` 去比 `*.github.com`，恒假 → 声明了域名也永远拒。现在方法级只看列表非空，
   url 维度在参数级按 host 比（`http_allowed`）。
5. **测试夹具的方法名会骗人。** 原来反向调用用 `host.ping`，而 `host` 根本不是权限
   命名空间 —— 那条断言验的是「通道通」，一旦接上闸门就变成在验「拒绝路径」。
   改成 `core.ping`，并给夹具加 `relay:<method>` 以便按需触发任意方法。
6. **`ListView` 惰性构建会让 widget test 报 `No element`。** 加了 manifest 面板后
   默认 800 高不够，「调用」区根本没 build。测试要自己给一块大屏，别默认窗口够高。
7. **授权要绑「权限指纹」，不能绑版本号。** 绑版本会逼用户为每次小版本升级重新
   确认（很快就变成闭眼点同意）；绑权限则能精确到「这次多了 `fs:write`」。
   反过来，只看「有没有同意过」就会让升级悄悄扩权 —— 界面看起来只是一次正常升级。
8. **Windows 上已 `dlopen` 的 DLL 删不掉**（`OS Error: 拒绝访问`）。临时目录清理
   必须先 `unload` 再删，删不掉也别让清理失败盖住断言结果。
9. **`pluginId` 读的是 manifest，不是「装了没有」。** `unload()` 之后 manifest 还在，
   所以撤销后 `pluginId['id']` 照样报那个 id。判「实例还在不在」只能用 `abi != 0`。
   这一条是先写错了断言才发现的（写的是 `expect(pluginId['id'], isNull)`，红得莫明）。
   同理，「撤销谁的许可」也只能在 `abi != 0 && pluginId['id'] == id` 时才 `unload()`：
   运行时一次只装一个插件，无脑 unload 会把当前这个也停掉。
10. **`dart test` 跑的是 `rust/target/debug` 里的构建产物，不是源码。** 这轮 `loadInstalled`
   的用例突然报「未授权也能装载」，源码里那段检查明明在 —— 根因是 dll 比源码旧
   （`ls -la` 一比就清楚）。判据：`grep -a 关键错误文案 target/debug/xianhost_core.dll`
   命不中就是产物旧，先 `cargo build -p xianhost-core` 再怀疑逻辑。
11. **数据目录不能等于安装目录。** 原来 `installAndLoad` 把 `r['dir']` 当 `dataDir`
   传给插件，而覆盖安装是**整目录替换**（旧目录挪到 `.trash-*` 再删）——
   于是「升一次级，插件的库和文件全没了」，且插件的反应只是「失忆」，
   宿主一行报错都没有。现在数据在 `<plugins_root>/.data/<id>`（点开头，
   `list_installed` 已跳过点目录），ABI 的 `install` 应答多一个 `dataDir`。
   桌面一直是分开的（`<app_data>/plugin-data/<id>`）—— 又是一次「两件事两种实现」。
12. **演示壳的 `host_call` 原来对任何方法都回 `{"pong": true}`。** 也就是插件调
    `plugin.call`、`fs.write` 都会拿到「成功」，而目标的那个插件一次都没被调用、
    文件一个字节都没写。**假实现比没有实现更坏**：调用方拿成功回执继续往下走，
    问题很久以后才以别的形状出现。现在只认三个只读方法（`core.ping` /
    `core.version` / `core.log`），其余一律 `{"ok":false,"error":{"code":"NOT_IMPLEMENTED"}}`，
    `plugin.call` 单独给 `NOT_SUPPORTED` 并在消息里说明原因（单实例 runtime）。
    回执形状与桌面宿主对齐成封套 —— 同一个 `host_call`，两端形状不同就得两套解析。
    `demoHostCall` 是顶层纯函数，所以 `flutter test` 能直接钉它（4 条，变异 4/4 红）。
13. **不带 `PUB_HOSTED_URL` 跑 `dart test` 会卡在 pub 上。** 仓库的 `pubspec.lock`
   写的是 `pub.flutter-io.cn` 镜像，直连 `pub.dev` 会挂到被 shell 杀掉（症状是
   空输出 + SIGTERM，看着像测试崩了）。跑之前 `export PUB_HOSTED_URL=https://pub.flutter-io.cn`。
15. **`pluginId` 第三次骗人：它读 `rt.manifest`，不是「实例在跑什么」。** 想验
    「升级之后跑的是新版本」，用 `expect(pluginId['version'], '0.1.3')` 是自欺 ——
    `installAndLoad` 在 `load` 之前先 `setManifest`，manifest 早就换成新的了。
    把 `load` 改成「已加载就直接 return 0」（旧实例继续跑）这条断言照样绿。
    所以那条用例改名叫「升级正在跑的那个：装得进去，装完还能调」，只钉它会失败/
    会坏的那一半，并在注释里写明不验什么。**真正能拦住的是把「挪开旧目录」改成
    「先删旧目录」**（Windows 上删不掉映射中的 DLL，升级直接 312）。
16. **卸载之后 `pluginId` 仍然报那个 id。** `xianhost_uninstall` 的 ABI 只拿
    `plugins_root` 与 `id`，**没有 `rt`**，所以它清不掉 `Runtime.manifest`；
    而 `xianhost_plugin_id` 读的就是 `rt.manifest`。判「装了没有」只能看
    `listInstalled` 或目录在不在，不能看 `pluginId`。要根治得给卸载加 `rt`
    参数（改 ABI），眼下不值得 —— 先用文档把这条钉住。
14. **卸载一个正在跑的插件：删不动，而且「先删后停」在 Android 上是错的。**
    Windows 上 `LoadLibrary` 映射着 DLL，删目录直接 `拒绝访问 (os error 5)` ——
    所以必须先 `unload()`。但**不能无脑先停**：314（有依赖者）是纯策略判断，
    删除根本没发生，一上来就停会让「点了个不能点的按钮」把插件停掉。
    现在 `HostRuntime._uninstall` 是「先不动实例试一次 → 成功则停实例 →
    314 原样返回 → 其它失败且实例开着才停掉重试」。两个方向各一条用例
    （`卸载正在跑的那个` / `被依赖的插件正在跑`），变异 2/2 红。
    **没验到的分支**：Android 上 `unlink` 一个映射中的 `.so` 是允许的，于是
    「第一次就成功、实例还活着」这条路只在真机上才会走到 —— Windows 上第一次
    必然失败，本机走不到那一段。代码里有（成功分支里显式 `unload()`），但没有证据。
17. **D163：Flutter 3.50 的 `material.dart` 已标 deprecated，但不能直接换 `material_ui`。**
    `landc_kit_ui`（共享 UI 层）的 `ThemeData`/`InkTheme.build` 基于 `package:flutter/material.dart`，
    `material_ui` 是另一套类型；壳里混用会在主题与组件参数上撞类型。所以壳统一用
    flutter/material，并在每个文件用 `// ignore_for_file: deprecated_member_use` 注明 D163
    （9 处，全部是这一条 import 弃用）。若共享层整体迁到 `material_ui`，这 9 处及
    `landc_kit_ui` 要一起迁 —— 这是 D163 的推翻条件。
18. **加了 `landc_kit_ui` 的 path 依赖后，「只 clone 一个仓」不再成立。** `pubspec.yaml`
    指 `../../../LandcClientFrame/dart`，CI 钉的 Frame sha 从 `649779d`（无 `dart/`）
    升到 `370f198`；`tooling/build-apk.sh` 拷到本地盘时也把 `LandcClientFrame/dart`
    按同级布局一起拷（否则副本里解析不到）。本机 `flutter pub get` 曾因 pub 网络 000
    改用 `--offline`（本机缓存已有 `path_provider` 及其传递依赖 `jni`）；Windows 上
    `.plugin_symlinks\jni` 创建报 `ERROR_ACCESS_DENIED` 但退出码 0、解析与测试不受影响。

## 真机测试请求（给持有设备的人）

`DEVICE-TEST-REQUEST.md` 是一份可直接执行的执行单：基线提交 / APK 与插件包的 sha256 /
逐条判据的**期望原文** / 证据格式 / 判定口径。两块：A 内置插件（验引擎内 ffi、真机
`dlopen`、反向回调、闸门），B 从 zip 安装（验安装、授权、重启重开、卸载）。

配套的 `tooling/pack-mobile-plugin.sh` 打的是**移动端装得进去**的那个包 ——
桌面 zip 里是 `note_plugin.dll`（平台键 `win32`），拿到 Android 上第一步就被
`manifest.binary 没有 android` 拒掉，所以「真机上装一个插件」以前没有可操作的输入。

**B5 可能失败，那是有用的结果**：Android 10+ 不允许执行应用数据目录里的文件，
从那里 `dlopen` 插件很可能被命名空间/SELinux 拒。看到那种原文就照抄交回，
不要改代码 —— 那是要拍板的架构问题（内嵌 vs 从 APK lib 目录装载），不是执行失误。

## 还没做

- 真机：见上面那份执行单。这一步只能由持有设备的人做。
- 授权的**撤销**：两端都有入口了 —— 移动端壳里是「撤销授权」，桌面端在插件详情页
  的「授权」区块。**「拒绝就停实例」这条规则已经下沉到唯一入口**
  （Dart 侧在 `HostRuntime.grant(allow: false)`、桌面侧在 `Manager::decide_consent`），
  界面只负责显示状态。两端界面**真机**合计 0 次人工点击：移动端只有 widget test
  （18 条、假后端，D163 后不再有手填路径/调试按钮），桌面端只有 `tsc --noEmit` +
  `vite build`（本机起不了 WebView2）。
- **升级/降级**：**升级与同版本重装允许，降级拒绝**（D105，`code=315 DOWNGRADE`）。
  回滚的正确姿势是「先卸载再装旧版」—— 卸载不删 `.data/<id>`，插件数据还在。
  为什么拒绝而不是「通知一下」：降级会把新版写过的字段丢在旧版读不懂的地方，
  而那种丢数据的表现是「插件失忆」，不是报错。同版本允许是因为覆盖安装是幂等操作。
- **`db` / `http` / `clipboard` / `notify` / `ui` / `plugin` 在移动端不可用**：
  它们要么依赖平台（剪贴板、通知、窗口），要么依赖重库（sqlite、TLS 栈）。
  `core` / `fs` / `kv` 已经在核心里（两端同一份），其余仍然只有桌面有实现 ——
  插件调到这些命名空间会拿到明确的 `NOT_IMPLEMENTED`，不是假成功（D086）。
  **已定：不补**（D105 之四）—— `db`/`http` 各要 +约 2 MB 且多一条攻击面，
  而核心已经给了沙箱化的 `fs`/`kv`；`clipboard`/`notify`/`ui` 要走 Dart 通道，
  但目前没有插件在移动端真的调它们。补的方向是 **Dart 侧 handler**（核心不认识就转给
  Dart，这条路本来就有），不是往核心里塞 Rust 重依赖。
- **跨插件调用（`plugin.call`）在移动端不可用**：Runtime 一次只持有**一个**
  `PluginInstance`，调另一个就得把当前这个换下去 —— 那不是「调一下」，是改宿主状态。
  要做得多实例 runtime，属于新能力，不是补个分支。
- **卸载入口**：移动端壳里已有（安全那条被 314 拒了会问「要不要强制」），
  桌面端在列表页/详情页。两端都只过静态检查，没在真机/窗口里点过。
- **卸载要不要删 `.data/<id>`**：现在**不删**（与桌面一致，重装后配置与数据还在）。
  反面理由是隐私：用户点了卸载，插件的库还留在磁盘上。这条是产品决定，
  已记进决策等拍板；`clean_residue` 只清安装中间目录，不碰 `.data`。
- **D163 之后真机执行单需要重出**：`DEVICE-TEST-REQUEST.md` 写的是 2026-12-09 的旧调试壳
  （「打开核心」「设置 manifest」「echo」「插件包 .zip 框」这些在新壳里都不存在了），
  且对应旧基线 APK；新壳 APK 尚未重编（本机仍无法出包）、也未在真机上点过。
  新执行单要按新壳重新写（旧单顶部已加失效声明，别照着旧单点新包）。

## 插件界面（D130）

移动端现在能显示**插件自己的界面**了 —— 不是重写一份 Flutter UI，而是用 WebView
加载插件包里的 `webui/index.html`（与桌面同一个文件，**插件零改动**）。

```
plugin_webview.dart   WebViewController 加载 html；桥插进 <head>；JSChannel → rt.invoke
runtime/host_bridge_js.dart   注入 window.host（与桌面 build_plugin_bridge_script 逐项对齐）
```

三个必须知道的事实：

- **桥要前置**。插件脚本同步取 `var host = window.host`，`onPageStarted` 里再注入不保证更早；
  晚一步界面就报「桥未注入」。所以宿主把桥拼进 html 再 `loadHtmlString`。
- **controller 必须先于加载放好**。页面一执行就会 `invoke`，回包靠 `runJavaScript`；
  等加载返回再赋值，首轮调用全部无主，界面永远转圈。
- **iOS 只能显示界面，加载不了 `.so`**（App Store 不允许加载第三方可执行代码）。
  安卓两端对等；iOS 要宿主能力只能做纯 JS 插件或白标单应用。

界面这一环之外，「装包 → 落盘 → 加载代码」两端走的是同一套：安卓能 `dlopen` `.so`。

### 打 APK 的两个环境坑（本机现状）

| 方向 | 结果 |
|---|---|
| `LOCAL_DISK_DIR` 指 C 盘 | 沙箱拦 flutter 进程写 C 盘（bash 的 `cp` 能写，flutter 不能），报 `.flutter-plugins-dependencies` 写失败 |
| 直接在 Z 盘工作区 `flutter build apk` | 撞 D060：Gradle 9 的隐式依赖错误（网络盘 depfile 塌陷） |

结论：**本机当前无法出 APK**，不是代码问题。要出包，需要放开 flutter 对本地盘的写权限
（沙箱设置），或者在有本地盘的环境/CI 上跑 `tooling/build-apk.sh`。
