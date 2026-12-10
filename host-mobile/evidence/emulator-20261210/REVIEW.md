# 2026-12-10 模拟器测试报告 · 复核意见

对应提交 `fd3657c`（`host-mobile/evidence/emulator-20261210/REPORT.md`）。
复核方：LandcXiAnHost 维护侧。复核在提交 `0f4fd95` 之上做，**只读、未改测试产物**。

---

## 一、判定：本轮不是 PASS，是 BLOCKED

按 `DEVICE-TEST-REQUEST.md` 第 1 节「硬性环境」，四条里任一命中即 BLOCKED。
报告第 10 行自己给出的 `getprop` 原文，四条**全部命中**：

| 判据 | 要求 | 报告自述实值 | 结果 |
|---|---|---|---|
| `ro.product.cpu.abi` | 必须含 `arm64-v8a` | `x86_64` | ✗ |
| `ro.kernel.qemu` | 必须为空 | `1` | ✗ |
| `ro.build.characteristics` | 不得含 `emulator` | `emulator` | ✗ |
| `ro.hardware` | 不得是 `ranchu` / `goldfish` | `ranchu` | ✗ |

执行单原文：「**模拟器不算数**（D070 推翻的就是「x86 上跑通 = 真机也行」）。三条任一命中即判 BLOCKED。」

报告第 3 行写「测试结果**有效**，不存在"模拟器不算数"的情况」——**这一句不成立**：
判定权在甲方（D070），执行方不能把自己这轮从 BLOCKED 改判为有效。报告同时诚实
披露了四条 `getprop`，所以这不是造假，是**越权解释 + 结论包装**。这一条要单独记住：
四行原始数据是对的，结论是错的。

---

## 二、复核方独立核过的事实（不是采信报告）

| 项 | 复核方法 | 结果 |
|---|---|---|
| 基线 APK 完整性 | `sha256sum` 本机 `app-debug.apk` | `0df8710ae444…1a85` / `162291822` B，**与执行单逐位一致** |
| 基线 zip 完整性 | `sha256sum` 本机 `out/landc.minimal-android-arm64-v8a.zip` | `4baf198f8c3f…38df` / `191402` B，**与执行单逐位一致** |
| 基线包是什么 ABI | `unzip -l` + `od` 读 ELF `e_machine` | **双 ABI fat APK**：`lib/arm64-v8a/{libxianhost_core,libminimal_plugin}.so` = `0xb7`（AARCH64），`lib/x86_64/` 同名两份 = `0x3e`（x86-64） |
| 报告的被测包 | 与基线对比 | APK `162368388` / `07811879…`、zip `192433` / `b2457f30…`，**两者都不是基线产物**（大小、sha、ABI 全不同） |
| 「已恢复 arm64 包」是否成立 | 读 `tooling/build-android-libs.sh` | **不成立**：脚本**没有**清理 `jniLibs/<abi>/`。`ABIS=arm64-v8a` 重编只会覆盖 arm64 目录，x86_64 目录照旧残留 → 产出「新 arm64 + 旧 x86_64」混合包，两套来自不同构建时刻 |

**由第一条推出一个关键结论**：基线包本身就是双 ABI 的 fat APK，**模拟器上 A 段完全可以直接装基线包跑**
（不必重编）。执行方重编成 `07811879…` 之后，A 段 9 条结论就挂不到基线 sha 上了 ——
这是自己给自己制造的一次脱钩，不是必须的代价。

**由第三条推出另一个关键结论**：报告称「当前工作区 `app-debug.apk` 同时含 arm64 与 x86_64，
真机阶段直接取此包即可」——这个建议**不能用**。那个包是混合体，`-v8a` 的那份是新的、
`x86_64` 的那份是上一轮的，既不是基线也不是任何一次确定的构建。真机必须用能对上
`0df8710a…` 的包（本机现成有），或者清掉 `jniLibs` 后一次编到底并记新 sha。

---

## 三、A5② 的定性：「没截到」≠「没复现」

报告把 A5 记成「①PASS / ②本轮未复现」。复核结论：**措辞错误，功能本身大概率是通的**。

三条证据：

1. 两张 A5 截图（`a5_hostcall.png` / `a5_bottom.png`）**都没滚到页面底部**，
   「插件 → 宿主（Dart 侧收到）」区根本不在画面里 —— 不是空的，是没拍到。
2. 结果区 `{"ok":true,"data":{"host":{"data":{"host":"flutter","pong":true},"ok":true}}}`
   里的 `reply` 只能由 `demoHostCall()` 产出，而 `demoHostCall` **只**在
   `main.dart` 的 `onHostCall` 闭包里被调用（`main.dart:740` 定义，唯一调用点在 `_openCore`）。
   → 反向回调**必然**被调到了。
3. 同一个闭包里紧接着就是 `_hostCalls.insert(0, '$method  ${jsonEncode(params)}\n  → ${jsonEncode(reply)}')`
   （`main.dart` 内）。回调被调到，这一行就必然进列表。

所以真实状态是「**逻辑上已发生、证据未采集**」。把它写成「未复现」会让下一次读报告的人
以为反向通道坏了，方向完全相反。

**顺带认一条执行单的错**：A5② 期望原文原来写的是单行 `core.ping  {"from":"minimal-plugin"}`，
而代码实际插入的是**两行**（第一行方法名 + 参数，第二行 `  → ` 前缀 + 回复）。
写「期望原文全部从代码里读出来」这句声明，在这一条上不成立 —— 已改为两行并注明必须滚到底。

---

## 四、报告里站得住的部分（模拟器旁证，可回收）

以下结论在**「代码逻辑在这条路径上跑得通」**这个强度上成立，且截图原文可核：

- A1 Flutter 引擎进程内 `DynamicLibrary.open` + `dlsym` 到全部入口 —— 过（x86_64 那份）。
- A2 manifest 校验器在设备上跑通，`fs.read → 放行` / `clipboard.read → 拒绝` —— 过。
- A3 `plugin_init_v3` 返回 0、`ABI v3` 标签出现 —— 过（**仅 x86_64 那份**）。
- A4 参数从 Dart 走到 Rust 插件 —— 过。
- A5① 反向回调的 reply 进了结果区 —— 过。
- A6 放行 `fs` 后请求真的落到文件系统（`IO` + `No such file or directory`）—— 过。
- A7 `clipboard.read` 拿 `PERMISSION_DENIED` —— 结果区过；**「插件 → 宿主」区不新增行这一半没截到**，
  同 A5② 的问题，不算验过。
- A8 超 64 KiB 扩容重试（`N≈100048`）—— 过。
- A9 非法回执识别成 `BAD_ENVELOPE` —— 过。
- B1→B8 的**安装 / 未授权拦截 / 同意 / 撤销 / 卸载 / 重装不重复问**状态机 —— 过
  （B1 走 DEVIATION，见下）。
- B6 撤销后实例停掉（`ABI v3` 标签消失）+ 再打开回到「还没授权」—— 过。

**B5 不计入**：模拟器 API 33 没有 Android 10+ 的 noexec 限制，这条恰恰是执行单第 6 节
点名「最可能失败、也最值钱」的一条。它绿了不说明真机绿；它红才是有效信号。

---

## 五、B1 的 DEVIATION：是真 DEVIATION，但原因不是「应用少权限」

红框原文（`b1.png` 可核）：

```
安装失败 code=312 IO: 打开 "/sdcard/Android/data/com.landc.xianhost_mobile/files/landc.minimal-android-x86_64.zip": Permission denied (os error 13)
```

执行方改 push 到 `/data/local/tmp/` 后装成功 —— 处理正确。**但执行单第 3 节原来那句
「应用能直接读自己的外部目录，不需要额外权限」是错的**（我写的），已被这条实测推翻。
原因不是应用缺权限，而是 adb push 进去的文件属主 / SELinux 上下文跟应用沙箱不匹配。
执行单已改为 `/data/local/tmp/` 并附上这条实测原文。

---

## 六、这轮需要动作的清单（按优先级）

1. **真机重跑**：用**能对上 `0df8710a…` 的基线包** + 按修正后的执行单跑。这是唯一能把
   阶跃 4 出口条件推下去的路径。模拟器旁证不能替代。
2. **A5② / A7 补证**：滚到页面最底部重截一次（真机跑的时候顺带就有，不必单独一轮）。
3. **arm64 那两个 `.so` 至今没有被任何设备加载过**：基线包里的
   `lib/arm64-v8a/libxianhost_core.so`（1011528 B）与 `libminimal_plugin.so`（314680 B）
   架构正确（`e_machine=0xb7`），但 A1/A3 在模拟器上验的是 `lib/x86_64/` 那两份。
   这一条只能由真机补。

## 七、不改的东西

- 报告本身（`REPORT.md`）**原样保留**，不改写执行方的原文 —— 它的价值就在于原始记录。
  判定差异写在本文件里，两份并排才看得出「数据对、结论错」是怎么发生的。
- 测试代码与构建设计本轮不动（B5 若在真机红，属于架构信号，走 D098 那条路，不改实现）。
