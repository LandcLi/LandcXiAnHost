/// XiAnHost 的移动端宿主运行时。
///
/// 分工（D070/D073 定的形）：
///   - 插件的发现、加载、缓冲区协议 → **Rust**（`xianhost_core`，与桌面同一份）
///   - `host_call` 的实现（权限、日志、剪贴板、网络…） → **Dart**
///   - UI → Flutter
///
/// 这里只做「Dart 这一侧」：把 `NativeCallable` 交给 Rust，把返回的信封
/// 解成 Map。**不在这里做 manifest 校验或权限判断** —— 那是对 Rust 核心的
/// 第二份描述，两边迟早会分叉。判定统一走 `xianhost_gate`
/// （`host_core::perm`，桌面宿主调的是同一个函数）。
library;

import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

import 'src/native.dart';

export 'src/native.dart' show CoreBinding, NativeHostCall;
// 插件界面容器要用桥脚本（D130）。它是 runtime 的公开面：任何承载插件 WebView 的
// 壳都该用**同一份**桥，否则「同名 window.host」这句话就没有保证。
export 'src/host_bridge_js.dart' show kHostBridgeChannel, hostBridgeScript;

/// 宿主对插件请求的处理函数。`method` 是插件传来的方法名（如 `log.info`），
/// `params` 是已解码的 JSON（可能是 null）。返回值会被编码成 JSON 写回插件。
typedef HostCallHandler = Object? Function(String method, Object? params);

/// 加载失败。`code` 是 Rust 侧的 3xx 宿主错误码，`name` 是稳定标识。
class HostLoadException implements Exception {
  HostLoadException(this.code, this.name, this.message);

  final int code;
  final String name;
  final String message;

  @override
  String toString() => 'HostLoadException($code $name): $message';
}

/// `NativeCallable.isolateLocal` 的回调不能捕获：它必须是顶层函数，
/// 于是「当前 handler」只能放在模块级。**因此一个 isolate 只能有一个
/// 活跃的 HostRuntime** —— 这是 isolateLocal 的硬限制，不是设计选择。
HostCallHandler? _activeHandler;

/// 闸门要用到的两样东西。跟 `_activeHandler` 一样只能放模块级，
/// 原因同上：回调不能捕获上下文。
CoreBinding? _activeCore;
Pointer<Void> _activeRt = nullptr;

/// 反向调用的次数。测试用它证明「插件真的调到了 Dart」，而不是宿主自己
/// 编了一个看起来像的返回值。
int hostCallCount = 0;

/// 初始缓冲区大小。放在文件级而不是类里：闸门（`gateRaw`）是顶层函数，
/// 看不到类静态成员，而两边用不同常量就会出现「invoke 够、gate 不够」的怪事。
const int _initialBuf = 64 * 1024;

/// 被闸门拒掉的次数。与 `hostCallCount` 分开：前者说「通道通」，
/// 后者说「判据起作用了」。合成一个数字会让「全拒」看起来像「全通」。
int hostDeniedCount = 0;

int _dispatchHostCall(
  Pointer<Void> ctx,
  Pointer<Utf8> method,
  Pointer<Utf8> params,
  Pointer<Uint8> out,
  int outLen,
) {
  hostCallCount++;
  final m = method.toDartString();
  Object? decoded;
  final raw = params.toDartString();
  if (raw.isNotEmpty) {
    try {
      decoded = jsonDecode(raw);
    } catch (_) {
      decoded = raw; // 插件传了非 JSON：如实交给宿主，由宿主决定
    }
  }

  // 先过闸门，再交给应用。顺序不能反：给了 handler 再拒绝，等于插件已经
  // 拿到了它不该拿的东西（handler 里可能已经读了文件/发了网络）。
  final denial = _gateEnvelope(m, raw);
  if (denial != null) {
    hostDeniedCount++;
    return _writeJson(out, outLen, denial);
  }

  final h = _activeHandler;
  if (h == null) {
    return _writeJson(out, outLen, <String, Object?>{
      'ok': false,
      'error': <String, Object?>{'code': 'NO_HANDLER', 'message': '宿主没有设置 handler'},
    });
  }
  Object? result;
  try {
    result = h(m, decoded);
  } catch (e) {
    // handler 抛异常也必须给插件一个**信封**（而不是穿出去或回平铺的 error）：
    // 插件只写一套解析，形状不一致就得写两套。
    return _writeJson(out, outLen, <String, Object?>{
      'ok': false,
      'error': <String, Object?>{'code': 'HOST_ERROR', 'message': e.toString()},
    });
  }
  return _writeJson(out, outLen, _asEnvelope(result));
}

/// 把 handler 的返回值归一成信封 `{ok, data}` / `{ok, error}`。
///
/// 为什么在运行时里做、而不是要求每个 handler 自觉：桌面宿主的回复永远带
/// 信封（`write_envelope`），而 Dart 侧原来把 handler 的返回值**原样**写回
/// 插件 —— handler 回一个平铺对象，同一个插件在手机上就和在桌面上看到两种
/// 形状。归一化放在唯一出口，才不会随某个 handler 的写法漂移（D086 的意图）。
Map<String, Object?> _asEnvelope(Object? result) {
  if (result is Map && result['ok'] is bool) {
    return result.map((k, v) => MapEntry('$k', v));
  }
  return <String, Object?>{'ok': true, 'data': result};
}

/// 调 Rust 的闸门。放行返回 null；拒绝返回给插件看的信封。
///
/// 失败方向：拿不到判据（运行时没就绪、缓冲区协议异常）一律**拒绝**。
/// 权限层不能有「读不到规则就放行」的分支 —— 那种分支只有在出事时才会被走到。
Map<String, Object?>? _gateEnvelope(String method, String paramsJson) {
  final reply = gateRaw(method, paramsJson);
  if (reply['allow'] == true) return null;
  return <String, Object?>{
    'ok': false,
    'error': <String, Object?>{
      'code': reply['code'] ?? 'GATE_UNAVAILABLE',
      'message': reply['message'] ?? '权限闸门未返回结果，按拒绝处理',
    },
  };
}

/// 直接问闸门 `{"allow":bool,...}`。运行时没就绪时返回结构化拒绝，
/// 而不是抛异常 —— 这个函数可能在 ffi 回调里被调用，抛出去会穿到 C 边界。
Map<String, Object?> gateRaw(String method, String paramsJson) {
  final b = _activeCore;
  final rt = _activeRt;
  if (b == null || rt.address == 0) {
    return <String, Object?>{
      'allow': false,
      'code': 'NO_RUNTIME',
      'message': '宿主运行时未就绪',
    };
  }
  final m = method.toNativeUtf8();
  final p = paramsJson.toNativeUtf8();
  var buf = malloc.allocate<Uint8>(_initialBuf);
  try {
    var need = b.gate(rt, m, p, buf, _initialBuf);
    if (need > _initialBuf) {
      malloc.free(buf);
      buf = malloc.allocate<Uint8>(need);
      need = b.gate(rt, m, p, buf, need);
    }
    if (need == 0) {
      return <String, Object?>{'allow': false, 'code': 'EMPTY_GATE', 'message': '闸门返回 0 字节'};
    }
    final end = buf[need - 1] == 0 ? need - 1 : need;
    final decoded = jsonDecode(utf8.decode(buf.asTypedList(end)));
    return decoded is Map<String, Object?>
        ? decoded
        : <String, Object?>{'allow': false, 'code': 'BAD_GATE', 'message': '闸门返回的不是对象'};
  } catch (e) {
    return <String, Object?>{'allow': false, 'code': 'BAD_GATE', 'message': e.toString()};
  } finally {
    malloc.free(m);
    malloc.free(p);
    malloc.free(buf);
  }
}

/// 按协议写回：够就写 + NUL + 返回含 NUL 字节数；不够只返回所需字节数。
///
/// 这里用 `utf8.encode(...).length` 而不是 `String.length` —— 后者是 UTF-16
/// 单元数，中文会算成一半，Dart 侧只写一半字节、插件读到截断的 JSON。
int _writeJson(Pointer<Uint8> out, int outLen, Object? value) {
  final bytes = utf8.encode(jsonEncode(value));
  final need = bytes.length + 1;
  if (out.address == 0 || outLen < need) {
    return need;
  }
  final view = out.asTypedList(need);
  view.setRange(0, bytes.length, bytes);
  view[bytes.length] = 0;
  return need;
}

class HostRuntime {
  HostRuntime._(this._b, this._rt, this._callable);

  final CoreBinding _b;
  final Pointer<Void> _rt;
  final NativeCallable<NativeHostCall> _callable;
  bool _disposed = false;

  /// 打开运行时。`library` 不传时按平台找默认名。
  factory HostRuntime.create({
    required HostCallHandler onHostCall,
    DynamicLibrary? library,
  }) {
    final lib = library ?? DynamicLibrary.open(defaultLibraryName());
    final b = CoreBinding(lib);
    // exceptionalReturn: 0 —— Rust 侧把 0 当合法（「写 0 字节」），
    // 不能让 Dart 的异常路径把 0 变成「未定义返回值」。
    final callable = NativeCallable<NativeHostCall>.isolateLocal(
      _dispatchHostCall,
      exceptionalReturn: 0,
    );
    final rt = b.runtimeNew(callable.nativeFunction.cast<Void>(), nullptr);
    if (rt.address == 0) {
      callable.close();
      throw StateError('xianhost_runtime_new 返回空指针');
    }
    _activeHandler = onHostCall;
    _activeCore = b;
    _activeRt = rt;
    return HostRuntime._(b, rt, callable);
  }

  /// 各平台的库名。Android 的 `.so` 由 gradle 打进 APK 的 jniLibs，
  /// 名字必须以 `lib` 开头，否则 System.loadLibrary 找不到。
  static String defaultLibraryName() {
    if (Platform.isAndroid) return 'libxianhost_core.so';
    if (Platform.isIOS || Platform.isMacOS) return 'libxianhost_core.dylib';
    if (Platform.isWindows) return 'xianhost_core.dll';
    return 'libxianhost_core.so';
  }

  /// 读缓冲区的通用形状：调用方给的 `invoke` 只负责调导出，扩容/解码在这里。
  /// 三个「读 JSON」的导出用同一个，免得每加一个导出就把扩容逻辑抄一遍
  /// （抄错一处就是「只有某条路径拿不全」）。
  Map<String, Object?> _readJsonBuf(int Function(Pointer<Uint8>, int) invoke) {
    var buf = malloc.allocate<Uint8>(_initialBuf);
    try {
      var need = invoke(buf, _initialBuf);
      if (need > _initialBuf) {
        malloc.free(buf);
        buf = malloc.allocate<Uint8>(need);
        need = invoke(buf, need);
      }
      if (need == 0) return const {'ok': false, 'code': 312, 'message': '导出返回 0 字节'};
      final end = buf[need - 1] == 0 ? need - 1 : need;
      final decoded = jsonDecode(utf8.decode(buf.asTypedList(end)));
      return decoded is Map<String, Object?>
          ? decoded
          : const {'ok': false, 'code': 312, 'message': '导出返回的不是对象'};
    } finally {
      malloc.free(buf);
    }
  }

  /// 已安装插件列表。每项含 `id`/`version`/`dir`/`binary`/`problem`；
  /// `problem` 非空表示这个目录不健康（manifest 缺失、二进制不在、目录名与 id 不符）。
  Map<String, Object?> listInstalled(String pluginsRoot) {
    _ensureAlive();
    final r = pluginsRoot.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => _b.list(r, buf, len));
    } finally {
      malloc.free(r);
    }
  }

  /// 卸载。`id` 是不可信输入（可能来自界面或另一个插件），核心里有三道校验。
  ///
  /// **还有插件依赖它时会拒绝**（314，message 里带依赖者 id）——
  /// 删了之后依赖者下次打开会因为缺依赖而失败，而用户当时的动作
  /// 看起来只是「卸载一个插件」。确实要删就用 [uninstallForce]。
  Map<String, Object?> uninstall(String pluginsRoot, String id) =>
      _uninstall(pluginsRoot, id, force: false);

  /// 强制卸载：无视依赖关系。名字里带 force 是有意的 —— 调用点必须自己
  /// 承认「我知道会连累谁」。
  Map<String, Object?> uninstallForce(String pluginsRoot, String id) =>
      _uninstall(pluginsRoot, id, force: true);

  /// 卸载的两次尝试，顺序是有讲究的。
  ///
  /// 第一次**不动实例**：314（还有插件依赖它）是纯策略判断，删除根本没发生 ——
  /// 如果一上来就 unload，用户点一下「卸载」被拒，插件却已经被停了，
  /// 而拒的理由是「你不能卸」。被拒的操作不该有副作用。
  ///
  /// 删成了之后如果实例还在（Android 上 `unlink` 一个已被映射的 `.so` 是允许的，
  /// Windows 上则直接 `拒绝访问`），必须放掉实例：留着的话「已卸载」的插件还在
  /// 继续响应 invoke，而宿主这边认为它已经不在了。
  ///
  /// 所以：成功 → 停实例；314 → 原样返回；其它失败且这实例正开着 → 停掉重试
  /// （Windows 的 DLL 被映射属于这一类）。返回值以最后一次为准，失败原因不被吞。
  Map<String, Object?> _uninstall(String pluginsRoot, String id,
      {required bool force}) {
    _ensureAlive();
    final first = _uninstallOnce(pluginsRoot, id, force: force);
    if (first['ok'] == true) {
      if (_isThisOneLoaded(id)) {
        unload();
      }
      return first;
    }
    // 314 = 还有依赖者。这是「不许删」，不是「删不动」。
    if (first['code'] == 314 || !_isThisOneLoaded(id)) {
      return first;
    }
    unload();
    return _uninstallOnce(pluginsRoot, id, force: force);
  }

  Map<String, Object?> _uninstallOnce(String pluginsRoot, String id,
      {required bool force}) {
    final r = pluginsRoot.toNativeUtf8();
    final i = id.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => force
          ? _b.uninstallForce(r, i, buf, len)
          : _b.uninstall(r, i, buf, len));
    } finally {
      malloc.free(r);
      malloc.free(i);
    }
  }

  /// 清掉安装器留下的 `.tmp-*` / `.trash-*`。返回 `{ok, removed:[名字]}`。
  Map<String, Object?> cleanResidue(String pluginsRoot) {
    _ensureAlive();
    final r = pluginsRoot.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => _b.cleanup(r, buf, len));
    } finally {
      malloc.free(r);
    }
  }

  // ---------- 用户授权 ----------
  //
  // 判定（「权限变了要不要重问」）全在 Rust 的 host-core::grant 里，
  // 这里只是把状态转交给界面、把决定写回去。桌面宿主调的是同一个函数，
  // 所以两端不会出现「桌面认为已同意、手机认为没问过」。

  /// 查授权状态。返回 `{ok, state, pluginId, version, added, removed, decidedAtUnix}`，
  /// `state` ∈ `granted` / `denied` / `needed`。读不出 manifest 时 `ok:false`、`code:313`。
  ///
  /// `needed` 时 `added` 就是「该给用户看的清单」：首次安装是全量声明，
  /// 升级后只剩新增项。
  Map<String, Object?> consent(String pluginsRoot, String id) {
    _ensureAlive();
    final r = pluginsRoot.toNativeUtf8();
    final i = id.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => _b.consent(r, i, buf, len));
    } finally {
      malloc.free(r);
      malloc.free(i);
    }
  }

  /// 记录用户的决定。`allow: false` 同样要记 —— 否则下次启动会再问一遍，
  /// 而「用户已经说过不给」和「还没问过」是两件事。
  ///
  /// **`allow: false` 会先把已加载的那份放掉。** 只写记录不够：`loadInstalled`
  /// 见「已经在内存里」就不会再问授权，于是记录写着「已拒绝」、插件仍在响应
  /// invoke —— 界面说撤销了，事实是它还在跑。这条规则原来写在界面里
  /// （`_revokeConsent` 手动 `unload()`），第二个调用方一定会忘，所以收进这里。
  ///
  /// 只有当前装着的**正是这个 id** 时才放：运行时装的是别的插件时不能顺手杀掉它。
  Map<String, Object?> grant(String pluginsRoot, String id, {required bool allow}) {
    _ensureAlive();
    if (!allow && _isThisOneLoaded(id)) {
      unload();
    }
    final r = pluginsRoot.toNativeUtf8();
    final i = id.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => _b.grant(r, i, allow ? 1 : 0, buf, len));
    } finally {
      malloc.free(r);
      malloc.free(i);
    }
  }

  /// 现在内存里装着的，是不是这个 id。
  ///
  /// 两个条件都要：`abi != 0` 说明**确实有实例**（`pluginId` 读的是 manifest，
  /// `unload()` 之后 manifest 还在，只看 id 会把「没装」当成「装着」）；
  /// id 相等说明装的就是它（运行时装的是别的插件时，撤销这个 id 不能顺手杀掉那个）。
  bool _isThisOneLoaded(String id) {
    final cur = pluginId['id'];
    return abi != 0 && cur == id;
  }

  /// 全部授权记录（设置页「我同意过什么」）。返回 `{ok, grants:[...], loadError}`。
  /// `loadError` 非空说明记录文件本身有问题 —— 那种情况下空表与「从没同意过」
  /// 长得一样，必须单独显示。
  Map<String, Object?> grants(String pluginsRoot) {
    _ensureAlive();
    final r = pluginsRoot.toNativeUtf8();
    try {
      return _readJsonBuf((buf, len) => _b.grants(r, buf, len));
    } finally {
      malloc.free(r);
    }
  }

  /// 未授权时 `installAndLoad` / [loadInstalled] 返回的码。
  ///
  /// 与 311（manifest 被拒）、312（安装失败）分开：这条不是「包有问题」，
  /// 是「人还没答应」。混在一起会让用户去重新打包。
  static const int codeNotGranted = 313;

  /// 从 zip 安装插件到 [pluginsRoot]。返回的 Map 里：
  /// `ok` / `id` / `version` / `dir` / `binary` / `manifest`，失败时 `code` 与 `message`。
  ///
  /// 安装与加载是两件事：安装只看包里的 manifest 与二进制在不在，
  /// 加载才会 `dlopen`。分开的好处是「装上了但跑不起来」与「包本身就不对」
  /// 能区分开。
  Map<String, Object?> install(String zipPath, String pluginsRoot) {
    _ensureAlive();
    final z = zipPath.toNativeUtf8();
    final r = pluginsRoot.toNativeUtf8();
    var buf = malloc.allocate<Uint8>(_initialBuf);
    try {
      var need = _b.install(z, r, buf, _initialBuf);
      if (need > _initialBuf) {
        malloc.free(buf);
        buf = malloc.allocate<Uint8>(need);
        need = _b.install(z, r, buf, need);
      }
      if (need == 0) {
        return <String, Object?>{'ok': false, 'code': 312, 'message': '安装器返回 0 字节'};
      }
      final end = buf[need - 1] == 0 ? need - 1 : need;
      final decoded = jsonDecode(utf8.decode(buf.asTypedList(end)));
      return decoded is Map<String, Object?>
          ? decoded
          : <String, Object?>{'ok': false, 'code': 312, 'message': '安装器返回的不是对象'};
    } finally {
      malloc.free(z);
      malloc.free(r);
      malloc.free(buf);
    }
  }

  /// 安装并在同一步里设好 manifest、加载二进制。返回 0 或 3xx。
  ///
  /// 这是移动端的正常路径：id / 版本 / 权限全部来自包里的 manifest，
  /// 不让调用方手填。
  ///
  /// `dataDir` 用 ABI 回的 `dataDir`（`<plugins_root>/.data/<id>`），**不是**
  /// 安装目录。这条以前写的是「用安装目录，与桌面按 plugin_id 分目录效果一致」——
  /// 效果并不一致：安装目录在换版本时被整目录替换，插件的数据与库会跟着消失，
  /// 而且没有报错（插件只是失忆）。
  ///
  /// **加载前必查授权。** 首次安装一定返回 [codeNotGranted]：包里的权限用户
  /// 还没看过，宿主不能替他说同意。调用方应当先 `install` 拿到 manifest、
  /// 把权限摆给用户看、`grant(allow: true)` 之后再调这里（重装一次是幂等的）。
  int installAndLoad(String zipPath, String pluginsRoot) {
    _ensureAlive();
    final r = install(zipPath, pluginsRoot);
    if (r['ok'] != true) {
      final code = r['code'];
      return code is int ? code : 312;
    }
    final id = r['id'] as String;
    if (!_isGranted(pluginsRoot, id)) return codeNotGranted;
    final rc = setManifest(jsonEncode(r['manifest']));
    if (rc != 0) return rc;
    return load(r['binary'] as String,
        dataDir: (r['dataDir'] as String?) ?? (r['dir'] as String));
  }

  /// 只认 `granted` 一个状态：`needed`（没问过 / 权限变了）与 `denied`
  /// 都不许加载。读不出状态（313）同样按不许可处理 —— 这是权限相关的判定，
  /// 失败方向只能是「不许」。
  bool _isGranted(String pluginsRoot, String id) {
    final s = consent(pluginsRoot, id);
    return s['ok'] == true && s['state'] == 'granted';
  }

  /// 装载一个**已经装在磁盘上**的插件。返回 0 / 311 / 312 / 313 / 3xx。
  ///
  /// 这是「宿主重启后重新打开」的入口：`installAndLoad` 每次都要一个 zip，
  /// 而重启之后用户手里没有 zip —— 插件明明还在磁盘上，却没有任何办法打开。
  ///
  /// 判据（校验 manifest、查授权、dlopen）全在 Rust 的 `xianhost_load_installed` 里，
  /// 与桌面共用同一份：授权检查也在那边，所以「Dart 忘了查」不会变成放行。
  int loadInstalled(String pluginsRoot, String id) {
    _ensureAlive();
    final r = pluginsRoot.toNativeUtf8();
    final i = id.toNativeUtf8();
    try {
      return _b.loadInstalled(_rt, r, i);
    } finally {
      malloc.free(r);
      malloc.free(i);
    }
  }

  /// 设置并校验 manifest。返回 0 成功，非 0 是 311，详情在 [lastError]。
  ///
  /// **不设 manifest 就没有权限**：闸门对 `core.*` 以外的一切返回
  /// `NO_MANIFEST`。这是刻意的失败方向 —— 忘了设不能等于全放行。
  int setManifest(String manifestJson, {String hostVersion = '0.1.0'}) {
    _ensureAlive();
    final m = manifestJson.toNativeUtf8();
    final v = hostVersion.toNativeUtf8();
    try {
      return _b.setManifest(_rt, m, v);
    } finally {
      malloc.free(m);
      malloc.free(v);
    }
  }

  /// 已校验 manifest 的 id 与 version（没设时是空 Map）。
  Map<String, Object?> get pluginId {
    _ensureAlive();
    final buf = malloc.allocate<Uint8>(4096);
    try {
      final need = _b.pluginId(_rt, buf, 4096);
      if (need == 0) return const {};
      final end = buf[need - 1] == 0 ? need - 1 : need;
      final decoded = jsonDecode(utf8.decode(buf.asTypedList(end)));
      return decoded is Map<String, Object?> ? decoded : const {};
    } finally {
      malloc.free(buf);
    }
  }

  /// 问闸门这个调用会不会被放行。UI 用它提前禁用按钮，
  /// 免得用户点了才看到「未授权」。判定仍然只有一份（在 Rust 里）。
  bool allows(String method, [Object? params]) {
    final r = gateRaw(method, jsonEncode(params ?? const <String, Object?>{}));
    return r['allow'] == true;
  }

  /// 闸门的原始答复，带上拒绝码与声明列表 —— 报错时能告诉用户少写了哪条权限。
  Map<String, Object?> gate(String method, [Object? params]) =>
      gateRaw(method, jsonEncode(params ?? const <String, Object?>{}));

  /// 加载插件。成功返回 0，失败返回 3xx 并可用 [lastError] 取详情。
  int load(String path, {String dataDir = '.', String config = '{}'}) {
    _ensureAlive();
    final p = path.toNativeUtf8();
    final d = dataDir.toNativeUtf8();
    final c = config.toNativeUtf8();
    try {
      return _b.load(_rt, p, d, c);
    } finally {
      malloc.free(p);
      malloc.free(d);
      malloc.free(c);
    }
  }

  /// 调插件。失败时返回信封里的 `ok:false`（不抛异常）—— 插件错误是数据，
  /// 不是宿主异常；把两者混在一起会让调用方分不清「插件拒绝了」和「插件坏了」。
  Map<String, Object?> invoke(String method, [Object? params]) {
    _ensureAlive();
    final m = method.toNativeUtf8();
    final p = jsonEncode(params ?? const <String, Object?>{}).toNativeUtf8();
    var buf = malloc.allocate<Uint8>(_initialBuf);
    try {
      var need = _b.invoke(_rt, m, p, buf, _initialBuf);
      if (need > _initialBuf) {
        // 协议：不足时只返回所需字节数，宿主扩容重试一次
        malloc.free(buf);
        buf = malloc.allocate<Uint8>(need);
        need = _b.invoke(_rt, m, p, buf, need);
      }
      if (need == 0) {
        throw StateError('xianhost_invoke 返回 0 字节（协议要求至少一个信封）');
      }
      final end = buf[need - 1] == 0 ? need - 1 : need;
      final text = utf8.decode(buf.asTypedList(end));
      final decoded = jsonDecode(text);
      if (decoded is! Map<String, Object?>) {
        throw StateError('信封不是对象: $text');
      }
      return decoded;
    } finally {
      malloc.free(m);
      malloc.free(p);
      malloc.free(buf);
    }
  }

  /// 最近一次加载失败的结构化信息。成功过则为空 Map。
  Map<String, Object?> lastError() {
    _ensureAlive();
    final buf = malloc.allocate<Uint8>(4096);
    try {
      final need = _b.lastError(_rt, buf, 4096);
      if (need == 0) return const {};
      final end = buf[need - 1] == 0 ? need - 1 : need;
      final decoded = jsonDecode(utf8.decode(buf.asTypedList(end)));
      return decoded is Map<String, Object?> ? decoded : const {};
    } finally {
      malloc.free(buf);
    }
  }

  /// 已加载插件的 ABI 版本（2 或 3），未加载为 0。
  int get abi {
    _ensureAlive();
    return _b.abi(_rt);
  }

  void unload() {
    _ensureAlive();
    _b.unload(_rt);
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _b.unload(_rt);
    _b.runtimeFree(_rt);
    _callable.close();
    // 注意：_activeCore/_activeRt 在这里清，但 _initialBuf 是编译期常量，
    // 与实例无关
    _activeHandler = null;
    _activeCore = null;
    _activeRt = nullptr;
  }

  void _ensureAlive() {
    if (_disposed) throw StateError('HostRuntime 已释放');
  }
}
