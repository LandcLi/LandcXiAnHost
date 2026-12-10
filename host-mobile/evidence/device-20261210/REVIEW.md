# 真机轮次复核（2026-12-10，`device-20261210`）

复核对象：`f60672f`「test: 移动端真机A/B段测试(A5②FAIL,B5 dlopen通过)与证据」。
复核方式：独立验证，不采信报告结论；代码路径、字节数、哈希全部自己查一遍。

## 判定：**有效真机轮次**

四条硬性判据全部合规——与 1210 模拟器那轮不同，这轮**不需要**降级成旁证：

```
ro.product.cpu.abi        = arm64-v8a
ro.kernel.qemu            = (空)
ro.build.characteristics  = nosdcard
ro.hardware               = qcom
设备 REDMI K80 Pro (24122RKC7C) / Android 17 / API 37
```

## 采信与不采信

| 项 | 处理 |
|---|---|
| A1/A2/A3/A4/A6/A7/A8/A9 | **采信**。屏幕原文与截图逐条对得上 |
| B1(B1 DEVIATION→PASS)/B2/B3/B4/B6/B7/B8 | **采信** |
| **B5** | **采信，且是本轮最有价值的一条**（见下） |
| A5② 的判定 | **FAIL 成立**，但定性要改：判据错，不是实现错 |
| 「插件 zip 内容确实不同」 | 结论成立，但它引用的基线字节数**是错的**（见下） |

## B5：推翻了执行单第 6 节的预期

第 6 节原话是「Android 10 起应用不能执行自己数据目录里的文件，`dlopen` **很可能被拒**」，
并点名 B5「最可能红、也最值钱」。**真机 Android 17 实测通过**：

```
/data/user/0/com.landc.xianhost_mobile/code_cache/xianhost-plugins/landc.demo-echo/libminimal_plugin.so
→ 已打开：{"id":"landc.demo-echo","version":"0.1.0"} / fs.read → 放行 / 顶部 ABI v3
a.log / b.log 中 not accessible for the namespace / Permission denied 零命中
```

**为什么它是通过而不是侥幸**：Android 从 API 29 起限制的是 **exec**（把文件当程序
fork+exec 起来），`dlopen` 走的是 mmap + `PROT_EXEC`，两者不是同一条策略；而
`code_cache/` 恰好是系统允许放 `.so` 的位置。执行单把「不能 exec」写成了「不能 dlopen」，
属于**推断压过了机制**。

**这条改变取舍依据**：D098 里「插件能装进来但跑不起来」曾是支持「编译期内嵌」的主要理由。
现在这条理由在 dlopen 路径上不成立 —— 运行时装载这条路是真机能跑通的。

## A5②：判据错了，通道没坏

报告的代码证据**是对的**，我按它指的位置逐行核过：

```rust
// rust/host-core/src/hostcall.rs
CoreHost::dispatch:   if ns != "core" { return None; }
                      "ping" => json!({ "pong": true, "host": self.host })   // 本地直接回答

LocalHosts::dispatch: CoreHost → FsHost → KvHost   // 顺序试，core.ping 第一步就 Some(...)
```

`core.ping` 于是永远走不到 `None` 分支；而移动端只有 `None` 才 `dart_call` 回调进 Dart
（`rust/host-mobile-core/src/lib.rs::host_call_local` 第 127-133 行）。所以：

- `_hostCalls` 为空、页面底部「插件 → 宿主」区不渲染，**是正确结果**；
- 「插件 → 宿主」这条用例**证明不了**「宿主回调进 Dart」——它只证明了插件能调到宿主。

**这是我写执行单时的错**：把「插件反向调宿主」与「宿主回调 Dart」当成一回事。

### 我上一轮的复核也是错的

上一轮（模拟器）我判「A5② 不是未复现，是没截到」，理由是「`reply` 只能由
`demoHostCall()` 产出 ⇒ 回调必然发生」。**这个论证不成立**：
`CoreHost::new(self.host)` 里 `host` 就是 `"flutter"`，核心本地回答时写的也是 `"flutter"`。
**同一个值有两个来源，就不能用它反推走了哪条路。** 把「值相同」当成「唯一来源」，
是这轮最该记住的错误形状。

## 报告的另一个数字错误（不影响结论）

报告称「复核记的基线 `libminimal_plugin.so` = 314680 B」。**实测基线是 467032 B**
（我解开本机 `out/landc.minimal-android-arm64-v8a.zip` 看的）。它重建的是 445008 B。

所以「zip 内容确实不同」这个结论**仍然成立**（467032 ≠ 445008），但依据的数字是错的。
这正是执行单里那句「插件 zip 可复现」的问题：时间戳固定只保证**同一套工具链**上一致，
换 NDK 版本 `.so` 本身就会变。执行单已按实测改写。

## 已落地（`f60672f` 之后）

1. **`main.dart` 加 A10 按钮** `relay:ui.statusBar（走 Dart 回调）`。`ui` 不在
   core/fs/kv 任何 host 范围内，manifest 又声明了 `ui: ['statusBar']` 过得了闸门
   —— 必然落到 `dart_call`，Dart 侧 `_hostCalls.insert` 在 reply 之前执行，那一行必然出现。
   **这才是验反向通道的用例**，A5② 降级为「不该出现」。
2. **两条前提测试**（`rust/host-core/tests/core_host.rs`）：
   - `core_ping_never_falls_through_to_dart` —— core.ping 必须被本地接住；
   - `ui_reaches_dart_because_no_core_host_claims_it` —— ui 必须无人接住。
   变异验证：给 `FsHost::dispatch` 加 `&& ns != "ui"` 后，第二条**确实变红**
   （`ui 被核心接住了 —— 移动端 A10 再也到不了 Dart 回调`），已还原。
3. 执行单：A5② 改写并附原因、新增 A10、A 段 9 步→10 步、截图清单加 A10、
   「zip 可复现」按实测改写、**基线不再钉 sha**（每推一次就过期，这轮已因此误导）。

## 遗留

- **A10 还没在真机上跑过**。需要重编一版 APK 补跑这一条 —— 其余 9 条已验过，不必重跑。
- 移动端「Rust → Dart 反向通道」**至今没有真机证据**，A10 是第一个会产出它的用例。
