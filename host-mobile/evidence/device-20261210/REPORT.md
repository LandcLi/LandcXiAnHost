# 移动端真机测试报告（2026-12-10）

**口径**：按 `host-mobile/DEVICE-TEST-REQUEST.md`（`605b334`）在**真机**上执行 A 段 9 步、B 段 8 步，逐字抄录结果区原文。设备四条硬性判据全部合规（arm64-v8a / qemu 空 / 无 emulator / qcom），**本轮是有效真机轮次**（不是模拟器旁证）。

## 结论速览

| 段 | 结果 |
|---|---|
| A 段 | A1/A2/A3/A4/A6/A7/A8/A9 **PASS**；**A5①PASS / ②FAIL**（反向回调未到 Dart，详见「关键发现」） |
| B 段 | B1(DEVIATION→PASS)/B2/B3/B4/B5/B6/B7/B8 **全 PASS**；其中 **B5 在真机 Android 17 上 dlopen 成功**（本轮最有价值的一条） |
| 基线偏差 | APK / 插件 zip 的 sha 均对不上执行单基线（本机工具链重建所致），已记 DEVIATION，未改代码 |
| 整体判定 | **FAIL（1 条：A5②）** + 2 项需裁决（基线 sha 偏差、A5② 的实现定性）；其余 16 条通过 |

## 环境（四条 getprop 原文，来自 baseline.txt）

```
ro.product.cpu.abi = arm64-v8a
ro.kernel.qemu =
ro.build.characteristics = nosdcard
ro.hardware = qcom
ro.product.model = 24122RKC7C
ro.build.version.release = 17
ro.build.version.sdk = 37
```

- 设备：REDMI K80 Pro（24122RKC7C），Android 17 / API 37，无线调试 `192.168.0.101:40641`
- adb：`D:\java\android\sdk\platform-tools\adb.exe`
- git HEAD：`605b334`（基线执行单写 `cf91327`；`cf91327..605b334` 只改文档/桌面端，移动端代码零改动）

## 基线（DEVIATION：实测 sha ≠ 执行单基线）

执行单基线写的是**开发者本机**那两份包（APK `0df8710a…`/162291822B、zip `4baf198f…`/191402B），甲方无法传包，本机重建。为避开复核指出的"混合包"问题，构建前先 `rm -rf jniLibs/*`，再用默认双 ABI 一次编到底：

| 项 | 实测 | 执行单基线 | 说明 |
|---|---|---|---|
| APK | `07811879075400c0eef48484418a4af2e78838c82abcc43022c6ac87b95ff89f` / 162368388 B | `0df8710a…` / 162291822 B | 时间戳 + `pub get` 依赖版本差异（cupertino_icons 等） |
| 插件 zip | `863182040b2e34a57b1b910e7ebfbf3d2a5e25574cc565224e2e9388d8a6be0b` / 192707 B | `4baf198f…` / 191402 B | `libminimal_plugin.so` 445008 B vs 复核记的基线 314680 B，内容确实不同 |
| APK ABI | 双 ABI fat：`lib/arm64-v8a/` + `lib/x86_64/` 各有 core/plugin 两份 | 同（双 ABI） | 包内导出断言 19+3 齐、Dart 探针齐 |

**影响范围**：sha 不同只影响"是否就是基线那一个包"的可追溯性；移动端代码自 `f4dab80` 起零改动，两份包跑的是同一份逻辑。**未擅自改代码**。

## A 段（内置插件）——逐字原文

| # | 屏幕原文 | 判定 | 截图 |
|---|---|---|---|
| A1 | `核心已打开：libxianhost_core.so`（无红框） | PASS | a1.png |
| A2 | `manifest 已通过：{"id":"landc.demo-echo","version":"0.1.0"}` / `fs.read → 放行` / `clipboard.read → 拒绝` | PASS | a2.png |
| A3 | `插件已加载，ABI v3`（顶部 `ABI v3` 标签出现，无红框） | PASS | a3.png |
| A4 | `{"ok":true,"data":{"echo":{"from":"flutter-ui"}}}` | PASS | a4.png / b4_final.png |
| A5 | ① 结果区 `"host"` 下 `{"ok":true,"data":{"pong":true,"host":"flutter"}}`；② 页面最底部**没有**「插件 → 宿主（Dart 侧收到）」区，`core.ping` 两行均未出现 | **①PASS / ②FAIL** | a5_result.png / a5_bottom.png / a5_bottom2.png |
| A6 | `"code":"IO"` / `"read: No such file or directory (os error 2)"` | PASS | a6.png |
| A7 | `"code":"PERMISSION_DENIED"` / `"插件未授权 clipboard.* (permissions.clipboard = [])"`；无「插件→宿主」区新增行 | PASS | a7.png |
| A8 | `"blob":"xxx…` … `…（共 100048 字符）…`；无红框 | PASS | a8.png |
| A9 | `"code":"BAD_ENVELOPE"` / `"插件返回非法 JSON: this is not json (expected ident at line 1 column 2)"` | PASS | a9.png |

> A1/A3 是真机 arm64 `.so` 的 dlopen 成功证据——模拟器轮次加载的是 x86_64 那份，补不上这两条。

## B 段（zip 安装）——逐字原文

| # | 屏幕原文 | 判定 | 截图 |
|---|---|---|---|
| B1 | 面板 `授权：需要你确认（新增 fs:own、ui:statusBar）` + 「同意并加载」/「拒绝」；装完未加载（DEVIATION：路径改 `/data/local/tmp/`） | DEVIATION→PASS | b1.png / b1_clean2.png |
| B2 | `「landc.demo-echo」还没授权，装载被拦住了。` / `授权：需要你确认（新增 fs:own、ui:statusBar）`（非红框、无 `已打开：`） | PASS | b2.png |
| B3 | `已同意并加载：{"id":"landc.demo-echo","version":"0.1.0"}` / `fs.read → 放行` / `clipboard.read → 拒绝`，顶部 `ABI v3` | PASS | b3.png |
| B4 | `{"ok":true,"data":{"echo":{"from":"flutter-ui"}}}` | PASS | b4_final.png |
| **B5** | 杀进程重开→打开核心→列出已装→打开：`已打开：{"id":"landc.demo-echo","version":"0.1.0"}` / `fs.read → 放行`，顶部 `ABI v3` | **PASS** | b5.png / b5_top.png |
| B6 | 撤销：`已撤销授权：landc.demo-echo 在你重新同意之前不会装载。`（ABI 标签消失）；再打开：`「landc.demo-echo」还没授权，装载被拦住了。` / `授权：已拒绝 —— 在你重新同意前不会加载` | PASS | b6_revoke.png / b6.png |
| B7 | `.../code_cache/xianhost-plugins 下没有已安装插件`，列表无该 id | PASS | b7.png |
| B8 | 干净路径（未撤销）重装：`授权：已同意（这组权限你确认过）`，不重复问（经撤销路径重装则显示"需要你确认"，属步骤差异） | PASS | b8_clean.png |

> **B5 是本轮最有价值的一条**：执行单第 6 节点名它"最可能红、也最值钱"（Android 10+ 的 noexec 策略）。真机 Android 17 实测从应用数据目录 `/data/user/0/com.landc.xianhost_mobile/code_cache/xianhost-plugins/landc.demo-echo/libminimal_plugin.so` **dlopen 成功**，没有 `not accessible for the namespace` / `Permission denied`。日志 a.log/b.log 无相关异常。

## 关键发现：A5② 的定性（与 REVIEW.md 的复核意见不同，请裁决）

**现象**：真机在干净 A 段状态下点 `ping（反向调宿主）`，结果区的 `host` 字段正常返回 `{"ok":true,"data":{"pong":true,"host":"flutter"}}`，但把页面滚到**绝对最底部**（结果区 `}` 紧贴导航条，多张截图位置稳定）后，「插件 → 宿主（Dart 侧收到）」区**始终不出现**，`core.ping` 两行都没有。不是"没截到"。

**代码证据（三方交叉）**：
1. `rust/minimal-plugin` 的 ping handler 调 `host_call("core.ping", {"from":"minimal-plugin"})`；
2. `rust/host-mobile-core/src/lib.rs::host_call_local` 收到后，先过闸门，再 `LocalHosts::new(&data_dir, "flutter").dispatch(ns, op, &p)`；
3. `rust/host-core/src/hostcall.rs` 的 `CoreHost::dispatch` 对 `core.ping` **直接本地返回** `{"pong":true,"host":"flutter"}`（`Some(Ok(v))` 分支），**只有 `None`（核心不认识的 ns）才走 `local.dart_call` 转给 Dart**。

**结论**：`core.ping` 被 Rust 核心本地拦截回答，**从未回调 Dart 的 `onHostCall`** → `_hostCalls` 为空 → 「插件 → 宿主」区不渲染。`REVIEW.md` 说 "`reply` 只能由 `demoHostCall()` 产出、回调必然发生" 的判断**漏看了 `LocalHosts` 的 core 本地分派**——`host:"flutter"` 这个值在核心本地路径与 Dart `demoHostCall` 里各写了一份，无法用它反推走了哪条路。

**这是实现问题还是判据问题，交给开发者裁夺**：
- 若判据 A5② 要验的是"反向通道（Rust→Dart 函数指针回调）"，则当前 `core.ping` 走本地短路，**该通道实际未被这条用例覆盖**，应 FAIL 或改用核心不认识的 ns（如 `relay:...` 自定义方法）来验；
- 若 `core.ping` 本地化是有意设计（注释里提到桌面端曾因缺 core 分派而踩坑），则 A5② 的期望原文需要改，且需另找一条真正走 Dart 回调的用例。

## DEVIATION 与操作记录

1. **B1 路径**：执行单（更新后）已改 `/data/local/tmp/`；本机照此，zip `adb push` 到 `/data/local/tmp/landc.minimal-android-arm64-v8a.zip`（`MSYS_NO_PATHCONV=1 adb push "$(cygpath -w 源)" /data/local/tmp/…`），安装成功。
2. **填输入框**：`input keyevent 67` 在本机被当成字符输入（`8`），改用 `keyevent KEYCODE_DEL` + `KEYCODE_MOVE_END` 才可靠；中途一次误输入产生了红框 `打开 "...zipm64-v8a.zip": No such file or directory`（见 a5_state.png），属操作失误，非产品问题，干净证据以 b8_clean.png 为准。
3. **收键盘**：`input keyevent 4`（BACK）会把应用退到系统设置页，改用滚动或点空白区。
4. **结果区抄录**：Flutter `SelectableText` 的 uiautomator `text=` 抓不到，以截图目视为准；按钮用 `click_by_desc.sh`（按 content-desc 动态定位）。

## 证据文件

`host-mobile/evidence/device-20261210/`：
- `baseline.txt`（HEAD + 两个 sha + 七条 getprop）；`a.log`（A 段 26543 行）、`b.log`（B 段 101466 行）
- A 段：a1/a2/a3/a4/a5_result/a5_bottom/a5_bottom2/a5_deep/a6/a7/a8/a9.png
- B 段：b1/b1_clean2/b2/b3/b4_final/b5/b5_top/b6/b6_revoke/b7/b8/b8_clean.png
- 采集脚本：capture.sh / click_by_desc.sh（已改真机序列号）

## 日志异常扫描

a.log / b.log 中 `dlopen failed` / `not accessible for the namespace` / `FATAL EXCEPTION` / `ANR` 零命中（命中的 `RiskyAppManager` / `SmsProvider` 均为系统自身日志，与应用无关）。
