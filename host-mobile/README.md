# host-mobile —— XiAnHost 的移动宿主（Flutter + Rust 核心）

## 这是什么

D070 拍定：移动端用 Flutter，**两端 UI 分开、核心一份**。这个目录是移动端那一半。

```
rust/host-core/        宿主核心：manifest 校验、依赖图、权限闸门、插件加载、缓冲区协议
rust/host-mobile-core/ 把核心包成 C ABI（xianhost_* 十四个导出）
rust/minimal-plugin/   3 个符号的最小插件（测试夹具，含 relay: 透传）
host-mobile/runtime/   Dart 侧：加载核心、把 host_call 落到 Dart（纯 Dart，可 dart test）
host-mobile/app/       Flutter 壳：打开核心 / 设 manifest / 加载插件 / 调用 / 看日志
tooling/check-mobile-host.sh  一条命令跑完整闭环
```

桌面（`host-tauri`）与移动共用 `host-core`。差别只有一处：
**`host_call` 由谁实现** —— 桌面是 Rust 的 `host_call_trampoline`，
移动是 Dart 的 `NativeCallable`。权限判定不是差别：两端都调
`host_core::perm::check`。

## 跑

```bash
bash tooling/check-mobile-host.sh   # Rust + Dart 全链路
bash tooling/build-apk.sh           # 交叉编译 .so → 打 APK → 断言包里有货
```

或分开跑：

```bash
cd rust && cargo build && cargo test                 # 55 条（闭环 7 / manifest 13 / 闸门 13 / C ABI 6 / 安装与生命周期 16）
cd host-mobile/runtime && dart pub get && dart test   # 22 条：Dart 当宿主 + 权限闸门 + 安装 + 生命周期
```

## 权限怎么落地的

```
插件调 host_call("fs.read", {...})
      ↓  C ABI（Dart 的 NativeCallable）
Dart _dispatchHostCall
      ↓  xianhost_gate(method, params)   ← 不在这里判断，只转述
host_core::perm::check                 ← 唯一的判据（桌面调同一个函数）
      ↓  拒绝 → {"ok":false,"error":{"code":..}} 直接写回插件，**handler 不会被调**
      ↓  放行 → 应用自己的 onHostCall
```

三层判定，顺序不能换：

1. **无需声明**：`core.ping` / `core.log` / `core.version`（方法级白名单，`core.*` 不整段放行）
2. **方法级**：`fs.read` 的 `fs`/`read` 是否在 `permissions.fs` 里
3. **参数级**：`http` 的 url 是否命中域名白名单（取 host 比，不是拿域名比完整 URL）、
   `plugin.call` 的目标是否声明、`ui.*` 的组件类型是否声明

失败方向一律 **fail-closed**：没 manifest → 除上面三个方法外全拒（`NO_MANIFEST`）；
运行时没就绪 / 缓冲区协议异常 → 拒（`NO_RUNTIME` / `BAD_GATE`）。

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
xianhost_uninstall(root, id)     → {ok} / {ok:false,code:312,message}
xianhost_cleanup(root)           → {ok, removed:[名字]}
```

`problem` 非空表示这个目录**不健康**，三种情况各有各的话：没有 manifest、
manifest 说得出但没有那份二进制、目录名与 `manifest.id` 不一致。
第三种尤其要标出来 —— `uninstall(id)` 是按目录名找的，这种目录删不掉。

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
| 权限闸门：拒绝发生在 handler 之前、拒绝理由带声明列表 | 权限的**授权流程**（用户点同意/拒绝那一层，还没有） |
| Flutter 壳 `analyze` 干净、widget test 过 | 插件的安装/解压/目录布局（路径还是手填的） |
| 安装：合法包装得上、装完能 dlopen、坏包零落地、zip-slip 被拦 | 安装**在真机上**的行为（同一份代码，路径未验） |
| 生命周期：列出（含三种不健康）、卸载、清残留、穿越 id 被拒 | 卸载后**重新安装同版本**的完整回归（没验过组合路径） |
| 交叉编译 arm64-v8a / x86_64，14+3 个导出符号齐 | |
| APK 里两个 ABI 都有 `.so`，`kernel_blob` 含 `relay:fs.read` 与 `xianhost_gate` | |

**为什么「Flutter 引擎内」要单独一行**：`dart test` 跑的是 Dart VM，`flutter test
integration_test -d windows` 跑的是引擎进程，平台线程、CWD、符号可见性都可能不同。
本机 `flutter test integration_test -d windows` 直接报
`Unable to find suitable Visual Studio toolchain`（`flutter doctor` 的 VS 检查也被
沙箱拦了 `reg.exe`），所以**这条路本机走不通**，代码留在 `app/integration_test/`，
换一台有 VS 的机器能直接跑。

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
7. **Windows 上已 `dlopen` 的 DLL 删不掉**（`OS Error: 拒绝访问`）。临时目录清理
   必须先 `unload` 再删，删不掉也别让清理失败盖住断言结果。

## 还没做

- 真机：`adb install app-debug.apk` → 打开核心 → 加载插件 → 看日志里出现
  `core.ping`。这一步只能由持有设备的人做。
- 授权流程：现在权限来自 manifest 的声明，用户没有「同意/拒绝」这一步。
- **升级/降级的策略**：重装同 id 是整目录替换，没有版本比较（装一个更旧的版本
  现在会成功），也没有回滚保留。这是策略问题，得先定「允许降级吗」。
