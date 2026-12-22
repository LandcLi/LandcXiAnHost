# 移动端真机测试请求（2026-12-09）

> ## ⚠️ 已失效（2026-12-22，D163 之后别再按本单点新包）
>
> 移动宿主壳在 D163 被重写成产品界面：**手填路径框、原始 JSON、调试按钮
> （「打开核心」「设置 manifest」「加载」「echo」等）全部不存在**，插件根目录改为
> 应用数据目录（`path_provider`），安装改为系统文件选择器 → 权限确认页 → 同意并加载。
> 因此本单 A 段 10 步、B 段 8 步的按钮与判据文本只对 **2026-12-09 的旧基线 APK**
> 有意义（第 1 节那个 `0df8710a…` 的包）；新壳 APK 尚未重编，也还没在真机上点过。
> **本单是历史记录，新壳的真机执行单要在新 APK 重编后另出**（口径参照 `host-mobile/README.md`
> 的 D163 一节）。下文的「只 clone 这一个仓就够」也不再成立（新壳 path 依赖兄弟仓
> `LandcClientFrame/dart`）。
>
> **这份是给「执行方」的单，不是给自己看的笔记。** 读它的人（或 agent）可以完全
> 没有上下文：先看「最短路径」，口径看第 5 节、风险看第 6 节，不需要回读代码。
>
> 写这份单的那一侧能做的都做完了：APK 与插件包都构建并自检过，判据的**期望原文**
> 全部从代码里读出来（不是复述）。剩下的在物理设备上。
>
> **最短路径**：拿到 APK 与插件 zip → `adb install -r` → A 段 10 步 → B 段 8 步 →
> 按第 4 节交证据。**仓库里没有这两个文件**（它们是构建产物，APK 还超 GitHub 单文件上限）：
> 要么让甲方给，要么自己 build —— 只需 clone 这一个仓，约 15 分钟，见 0.1 的 B。
> 别在仓库里找 `.apk`。`adb devices` 看不到设备就先解决那个，后面的步骤全都依赖它。

## 0. 一句话

装上 `app-debug.apk`，按 A 段 10 步、B 段 8 步点一遍，**把屏幕上的原文抄回来**。
**两块都失败也算结果** —— 失败的理由（逐字）比「过了」更值钱，见第 6 节。

## 0.1 如果你是**新 clone 下来**执行这份单的（先读这段）

**仓库里没有 APK，也没有插件 zip。** 两个都是构建产物，`.gitignore` 挡掉了
（`out/` 与 `host-mobile/app/build/`）；APK 还有 162 MB，超过 GitHub 单文件上限，
**不可能**进 git。所以按下面二选一拿到它们，再往下走：

**A. 让甲方把两份文件给你**（最省事）—— 要的就是第 1 节表里那两个路径，
附带的 sha256 对得上即可直接用，第 1 节不用改。

**B. 你自己在本机构建**（要工具链，约 15 分钟）：

**只 clone 这一个仓就够，不需要兄弟仓。** 移动端这条链是自包含的：`rust/` 三个 crate
（`host-core` / `minimal-plugin` / `host-mobile-core`）全在仓内，Flutter 的
`xianhost_runtime` 是仓内 `host-mobile/runtime` 的 path 依赖，`rust/Cargo.lock` 与
`host-mobile/app/pubspec.lock` 都进了库 —— 跟桌面端那套「要先取 LandcKit」不一样。
（已核：`grep 'path = "../'` 在全部 Cargo.toml 里零命中。）

构建前先自检这四样，**缺任何一个就判 BLOCKED，别硬编**：

```bash
cargo ndk --version    # 交叉编译要用；缺了就 cargo install cargo-ndk
flutter --version      # 要能直接执行（或设 FLUTTER_ROOT）
echo "$ANDROID_HOME"   # 要有 NDK，即 $ANDROID_HOME/ndk/<ver>/ 存在
adb version
```

然后：

```bash
bash tooling/build-apk.sh      # 默认 ABIS="arm64-v8a x86_64"，真机/模拟器通用
                               # → host-mobile/app/build/app/outputs/flutter-apk/app-debug.apk
bash tooling/pack-mobile-plugin.sh            # → out/landc.minimal-android-arm64-v8a.zip
```

**构建会占 C 盘约 5 GB**：脚本默认把工作副本复制到 `C:\xianhost-build` 再编（网络盘上
第二次构建必挂，D060，所以这是故意的）。目标盘余量不够就换：

```bash
LOCAL_DISK_DIR='D:\xh-build' bash tooling/build-apk.sh
```

**重编前先清旧 ABI，否则出混合包**（见第 1 节那条注）：

```bash
rm -rf host-mobile/app/android/app/src/main/jniLibs/*
```

**自己构建的话 sha256 会变**（APK 里有时间戳）。这时：

- **以你实际构建出的 sha256 为准**，第 1 节的数字作废重记；
- 插件 zip 的 sha256 **不能假定一定等于** `4baf198f…`：时间戳固定只保证
  **同一台机器、同一套 NDK/工具链**上重复打包一致。换构建环境，`.so` 本身就会变
  （2026-12-10 实测：基线里 `libminimal_plugin.so` = 467032 B，执行方重建 = 445008 B，
  zip 191402 → 192707 B）。**sha 变了不等于源码变了**：报上来，并附
  `unzip -l` 里 `.so` 的字节数，两个数字一起交，别只交 sha。
- 报告里必须写：`git rev-parse HEAD`、实测 apk sha256、下面四条 `getprop` 的原文。

**设备侧前置**（做不到就 `BLOCKED`，不要猜）：开发者选项里打开 **USB 调试**，
插上后手机上会弹「允许这台电脑的 RSA 指纹」—— 那一步通常要**人点**，脚本过不去。
`adb devices` 里看到 `device`（不是 `unauthorized` / `offline`）才算就绪。

**两样都拿不到**（没有工具链、甲方也联系不上）→ 直接判 `BLOCKED`，别自己造包。
用别的版本编出来的包测出来的结论**不适用于**第 1 节那个基线。

## 1. 基线（这些数字错了就整轮不算）

| 项 | 值 |
|---|---|
| 仓库 / 提交 | `LandcXiAnHost` @ `main`（**不钉 sha**：执行时 `git rev-parse HEAD` 原文抄回即可。钉死会随每次推送过期，2026-12-10 已因此误导过一轮） |
| 与基线包的关系 | 基线 APK 是在 `f4dab80` 上构建的。`f4dab80..cf91327` 之间**移动端代码零改动**（改的只有文档、证据截图、桌面端 `host-tauri`、`tooling`；`host-mobile/app/lib`、`rust/host-mobile-core`、`rust/minimal-plugin` 一个字节没动，可 `git diff --stat f4dab80..cf91327` 自核）。所以**基线包仍代表当前代码**，自己重编只是 sha 变（时间戳），不是代码变 |
| APK | `host-mobile/app/build/app/outputs/flutter-apk/app-debug.apk` |
| APK 大小 / sha256 | `162291822` bytes / `0df8710ae444e474fc77f0c92cc443ef8e5c5032902dfdfb70af79fdc81b1a85` |
| 包名 | `com.landc.xianhost_mobile`（debug 签名） |
| ABI | **双 ABI 的 fat APK**：`lib/arm64-v8a/` 与 `lib/x86_64/` 下各有 `libxianhost_core.so` + `libminimal_plugin.so`（2026-12-10 从包内实测 ELF `e_machine` = `0xb7` AARCH64 / `0x3e` x86-64） |
| 插件包（B 段用） | `out/landc.minimal-android-arm64-v8a.zip` / `191402` bytes / sha256 `4baf198f8c3fd1d5a9283e431346b660e52dd434227db57c9a72b6a069e038df` |

重新构建的命令（APK 每次重编 sha 都会变 —— 报告里写实际那个；**插件包的 sha 是稳定的**，
时间戳固定过，同样的代码重打两次一样，所以它变了就说明内容真的变了）：

```bash
cd repos/LandcXiAnHost && bash tooling/build-apk.sh       # 默认 ABIS="arm64-v8a x86_64"，与基线包一致
cd repos/LandcXiAnHost && bash tooling/pack-mobile-plugin.sh     # 出 B 段那个 zip
```

> **别用 `ABIS=arm64-v8a` 重编后声称「就是基线那个包」。** `build-android-libs.sh` **不清理**
> `jniLibs/<abi>/`，换 ABI 重编会把上一轮的目录留着 —— 产出的是「新编的 arm64 + 上一轮的
> x86_64」混合包，两套来自不同构建时刻，sha 与内容都无法对应任何一次确定的构建。
> 2026-12-10 那轮就踩了这个（报告称「已恢复」，但 `ABIS=arm64-v8a` 编不出含 x86_64 的包，
> 那句话本身不成立）。要重编就先 `rm -rf host-mobile/app/android/app/src/main/jniLibs/*`。

### 硬性环境

```bash
adb shell getprop ro.product.cpu.abi    # 必须含 arm64-v8a
adb shell getprop ro.kernel.qemu        # 必须为空；=1 就是模拟器，本轮作废
adb shell getprop ro.build.characteristics   # 不得含 emulator
adb shell getprop ro.hardware           # 不得是 ranchu / goldfish
```

**模拟器不算数**（D070 推翻的就是「x86 上跑通 = 真机也行」）。三条任一命中即判 BLOCKED。

### 手上只有模拟器时，本单怎么交（2026-12-10 补，别再自行解释）

照跑 A/B 段没问题，**结论口径不是 PASS**：

- 判 **`BLOCKED`**（设备不合规，附四条 `getprop` 原文），另交一份 **`模拟器旁证`** ——
  把 A/B 段逐条原文抄回来、截图给全，但**不许**写「模拟器结果有效」或「不存在模拟器不算数的情况」。
  那是甲方（D070）才有的判定权，执行方写这句就是越权。
- 模拟器旁证**只能支撑「代码逻辑在这条路径上跑得通」**，不能支撑这三件事：
  1. 基线包里 **arm64** 的那两个 `.so` 能 dlopen —— 模拟器加载的是 x86_64 那份，
     两个文件不同（`lib/arm64-v8a/libxianhost_core.so` 与 `lib/x86_64/` 那份大小都不一样）；
  2. **B5**（应用数据目录里 dlopen）在真机上成立 —— Android 10+ 的 noexec 策略模拟器上没有，
     这条恰恰是本单最可能红、也最值钱的一条（见第 6 节）；
  3. 跨系统版本（模拟器 API 33 vs 真机 Android 17）的存储权限行为。
- 截图**必须滚到页面最底部**：A7 与 A10 的「插件 → 宿主」区都在「结果」区下方。
  **两个方向都得靠滚到底才看得准**：A7 要求「没有新增行」，A10 要求「出现两行」。
  A5② 同理 —— 但它的正确结果是**没有** `core.ping` 行（见 A 段末尾的注）。

## 2. A 段：内置插件（验 flutter 引擎里的 ffi + 真机 dlopen）

装包：

```bash
adb install -r host-mobile/app/build/app/outputs/flutter-apk/app-debug.apk
adb logcat -c && adb logcat > a.log &     # 先清再抓，别让旧日志混进来
```

打开应用，按顺序点，**每点一次就把「结果」区（可长按复制）的原文抄下来**：

| # | 操作 | 通过条件（原文，逐字） | 说明它验了什么 |
|---|---|---|---|
| **A1** | 点「打开核心」（路径保持默认 `libxianhost_core.so`） | 结果区出现 `核心已打开：libxianhost_core.so`；顶部**没有**红框 | Dart 在 **Flutter 引擎进程里**用 `DynamicLibrary.open` 打开 arm64 的 `.so` 并 `dlsym` 到全部入口。这条在 Windows 的 Dart VM 上过过，在引擎里没过过 |
| **A2** | 点「设置 manifest」（默认 JSON 不动） | 结果区三行：`manifest 已通过：{"id":"landc.demo-echo","version":"0.1.0"}` / `fs.read → 放行` / `clipboard.read → 拒绝` | 校验器在设备上跑通，且权限表按声明判 |
| **A3** | 点「加载」（路径保持默认 `libminimal_plugin.so`） | 结果区 `插件已加载，ABI v3`，并且**顶部出现 `ABI v3` 小标签** | **本轮的核心判据**：从 APK 的 lib 目录 `dlopen` 插件、`plugin_init_v3` 返回 0 |
| **A4** | 点 `echo` | 结果区 JSON 里 `"data"` 下有 `"echo": {"from": "flutter-ui"}` | 参数真的从 Dart 走到了 Rust 插件 |
| **A5** | 点 `ping（反向调宿主）` | ① 结果区 `"host"` 下是 `{"ok": true, "data": {"pong": true, "host": "flutter"}}`；② 页面最底部「插件 → 宿主（Dart 侧收到）」区**不该出现 `core.ping` 行** —— **不出现是正确结果，不是失败**（原因见下方注） | 验「插件能反向调宿主」：`host` 字段有值就说明插件经函数指针调到了宿主。**但它证不了「宿主回调进 Dart」** —— 那条由 **A10** 验 |
| **A6** | 点 `fs.read（已声明）` | 错误码是 **`IO`**（消息含 `No such file or directory`），**不是** `PERMISSION_DENIED` | 闸门放行了 `fs`（声明过 `own`），请求真的落到了文件系统。文件不存在是预期的 —— 这条验的是「没被拦」 |
| **A7** | 点 `clipboard.read（未声明）` | 返回 `"code": "PERMISSION_DENIED"`；**且「插件 → 宿主」区不新增任何一行** | 拒绝发生在 handler 之前。新增了行就说明闸门在事后才判 |
| **A8** | 点 `big（100 KB）` | 结果区出现 `"blob": "xxx…`，末尾有 `…（共 N 字符）…`；`N` 在 100000 上下；顶部没有红框 | 超过 64 KiB 初始缓冲时的扩容重试协议 |
| **A9** | 点 `badjson（应失败）` | 返回 `"code": "BAD_ENVELOPE"` | 非法回执被宿主识别，不是原样透传给上层 |
| **A10** | 点 `relay:ui.statusBar（走 Dart 回调）` | 结果区是 `"ok":false` + `NOT_IMPLEMENTED`（**预期**，壳本来没实现 ui）；**页面最底部**「插件 → 宿主（Dart 侧收到）」区出现**两行**：第一行 `ui.statusBar  {"title":"reload"}`，第二行 `  → {"ok":false,...NOT_IMPLEMENTED...}` | **真正验反向通道（Rust → Dart 函数指针）的一条**。`ui` 是 core/fs/kv 三个 host 都不认识的命名空间；manifest 声明了 `ui: ['statusBar']`，过得了闸门；于是 `LocalHosts` 三个都返回 `None`，必然落到 `dart_call`。Dart 侧 `_hostCalls.insert(...)` 在 reply 之前执行，所以那行**必然出现** —— 不出现才是回调断了。**必须放在 A7 之后点**：A7 要验「没有新增行」，先点 A10 会污染那个基线 |

A10 之后把 logcat 停掉一并交回。**红框（页面上的红底错误条）出现即记录原文**，别只看逻辑。

> **A5② 为什么要求「不该出现」（2026-12-10 真机轮次修正，上一版写错了）**
>
> 上一版执行单写的是「底部出现两行 `core.ping … → …`」。这条在移动端**永远不可能成立**，
> 依据是代码不是推断：
> - `rust/host-core/src/hostcall.rs::CoreHost::dispatch` 第一行 `if ns != "core" { return None; }`，
>   `"ping" => json!({ "pong": true, "host": self.host })` —— **本地直接回答**；
> - `LocalHosts::dispatch` 的分派顺序是 `CoreHost → FsHost → KvHost`，第一步就 `Some(...)`；
> - 所以走不到 `None` 那条 `dart_call` 分支，Dart 的 `onHostCall` 不触发，`_hostCalls` 为空。
>
> **顶层的 `host:"flutter"` 不能用来反推走的是哪条路** —— `CoreHost::new(self.host)` 里
> 也写了一份同样的 `"flutter"`。上一轮复核就是在这里错的（把「值相同」当成「唯一来源」）。
>
> **别把 A5② 记成 FAIL 然后去修通道**：那条通道没坏，是判据选错了方法。验通道走 A10。


## 3. B 段：从 zip 安装（验安装 / 授权 / 重启重开 / 卸载）

```bash
# push 到 /data/local/tmp（应用可读）。**不要** push 到 /sdcard/Android/data/<pkg>/files：
# 2026-12-10 实测（Android 13 模拟器）应用打开那里的文件被拒 ——
#   code=312 IO: 打开 "/sdcard/Android/data/com.landc.xianhost_mobile/files/....zip": Permission denied (os error 13)
# 原因是 adb push 进去的文件属主/SELinux 上下文与应用的沙箱不匹配，不是应用少权限。
adb push out/landc.minimal-android-arm64-v8a.zip /data/local/tmp/
```

| # | 操作 | 通过条件 | 说明 |
|---|---|---|---|
| **B1** | 在「插件包 .zip」框里填 `/data/local/tmp/landc.minimal-android-arm64-v8a.zip`，点「安装并加载」 | 结果区 `已安装：landc.demo-echo v0.1.0`；下一行 `授权：需要你确认（新增 fs:own、ui:statusBar）`；末行 `—— 还没加载。确认权限后点「同意并加载」。`；把「安装目录」框里的路径原文抄下来 | 装完**不加载**：先摆权限给用户看 |
| **B2** | 先别点同意：点「列出已装」，再点该 id 的「打开」 | 结果区 `「landc.demo-echo」还没授权，装载被拦住了。`（**不是**红框、不是 `rc=313`）；**不得**出现 `已打开：` | 未授权一律拦下，且判定在 Rust 里（Dart 忘了查也不会放行） |
| **B3** | 点「同意并加载」 | 结果区含「已同意」，随后 `插件已加载，ABI v3`，顶部出现 `ABI v3` 标签 | 同意后才 `setManifest` + `load`，顺序不能反 |
| **B4** | 点 `echo` | 同 A4（`"from": "flutter-ui"`） | 装进来的那份也能调 |
| **B5** | 杀掉应用（最近任务里划掉）→ 重开 → 「打开核心」→「列出已装」→ 点该 id 的「打开」 | 列表里有 `landc.demo-echo`；点「打开」后结果区首行 `已打开：{"id":"landc.demo-echo","version":"0.1.0"}`、次行 `fs.read → 放行`，顶部出现 `ABI v3` | **真机上 dlopen 一个写在应用数据目录里的 `.so`** —— 这条最可能失败，见第 6 节 |
| **B6** | 点「撤销授权」→ 再点「打开」 | 撤销后实例停掉（`ABI v3` 标签消失）；再「打开」得**同 B2** 那句「还没授权」 | 撤销 = 收回许可 + 停实例，不靠界面记得 unload |
| **B7** | 点「卸载」→ 再「列出已装」 | 列表里不再有该 id | 卸载真的删目录 |
| **B8** | 再「安装并加载」一次同一个 zip | 能装上；B1 之后那次授权状态是「已同意」（权限没变就不重复问） | 绑权限指纹，不绑版本 |

## 4. 证据怎么交

- **A/B 每一条一个文本块**：`编号 | 操作 | 屏幕原文 | 截图文件名`。屏幕原文从「结果」区复制，**不要复述**（比如不要写「返回成功」）。
- 截图至少 6 张：A1、A3（要能看见 `ABI v3` 标签）、**A10（滚到最底部，要能看见那两行）**、B1（权限清单）、B5。A7 也要一张能看见「插件 → 宿主」区**没有**新增行的图。
- `a.log` 全量交回（`adb logcat -d > a.log`）。
- 设备信息四条命令的输出原文。

## 5. 判定口径

| 结果 | 含义 |
|---|---|
| **PASS** | 全部通过条件逐字命中 |
| **FAIL** | 跑到了但输出不符 —— 交原文即可，不用自己解释原因 |
| **BLOCKED** | 装不上、应用起不来、设备不合规。附 `adb install` 或 logcat 的原文 |
| **DEVIATION** | 步骤必须改（比如路径读不到要换目录），写清改了什么、为什么 |

**不许**把「Windows 上 `dart test` 全绿」写成真机证据；**不许**把没跑的写成 `NOT_RUN` 却记成 PASS。

## 6. 已知风险：B5 可能失败，那是有用的结果

Android 10（API 29）起，**应用不能执行自己数据目录里的文件**。`dlopen`
一个装在 `<root>/<id>/libminimal_plugin.so` 的 `.so` 很可能被拒，两种典型原文：

- `dlopen failed: library "...libminimal_plugin.so" is not accessible for the namespace`
- `Permission denied`

**A 段不受影响**：它按 soname 加载 APK 里的 lib 目录，那是允许的。
所以 A 绿、B5 红是一个**完全合理**的结果，而且它把问题定性了：

> 「插件可以装进来但跑不起来」不是 bug，是 Android 的装载策略 ——
> 出路只有两条：插件随 APK 编译期内嵌（D098 那条路），或者改从 APK lib 目录装载。

看到这两种原文就**照抄交回，不要改代码、不要自己重打包**。这属于「需要拍板的架构问题」，
不是「执行方没弄对」。

## 7. 这轮**不**验的

- 真机上的**升级/降级**：策略已定（D105，升级与同版本允许、降级拒 `315`、回滚走
  「卸载再装」），判据在 `host-core` 的 install 契约测试里（走真路径、变异会红）。
  真机不重复验 —— 同一份代码、同一条路径，重复只会增加一次手工成本。
- `db` / `http` / `clipboard` / `notify` / `plugin.call` —— 移动端本来就只实现 `core` / `fs` / `kv`，
  调到这些会拿到明确的 `NOT_IMPLEMENTED`，不是这轮要证的东西。
- 从**文件选择器**挑 zip：旧壳（本单对应的 2026-12-09 基线）里还是手填路径；D163 新壳
  已实现（Android `MethodChannel landc.xianhost/file_picker` + `OpenDocument`），但只过了
  widget test（假 `PickZip`）与 `flutter analyze`，**真机未验** —— 归入新执行单，不再属于「不做」。
