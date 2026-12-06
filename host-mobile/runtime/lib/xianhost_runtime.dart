/// XiAnHost 的移动端宿主运行时。
///
/// 分工（D070/D073 定的形）：
///   - 插件的发现、加载、缓冲区协议 → **Rust**（`xianhost_core`，与桌面同一份）
///   - `host_call` 的实现（权限、日志、剪贴板、网络…） → **Dart**
///   - UI → Flutter
///
/// 这里只做「Dart 这一侧」：把 `NativeCallable` 交给 Rust，把返回的信封
/// 解成 Map。**不在这里做 manifest 校验或权限判断** —— 那是对 Rust 核心的
/// 第二份描述，两边迟早会分叉。
library;

import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

import 'src/native.dart';

export 'src/native.dart' show CoreBinding, NativeHostCall;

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

/// 反向调用的次数。测试用它证明「插件真的调到了 Dart」，而不是宿主自己
/// 编了一个看起来像的返回值。
int hostCallCount = 0;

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

  Object? result;
  try {
    final h = _activeHandler;
    result = h == null ? <String, Object?>{'error': 'no host handler'} : h(m, decoded);
  } catch (e) {
    result = <String, Object?>{'error': e.toString()};
  }
  return _writeJson(out, outLen, result ?? const <String, Object?>{});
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
    _activeHandler = null;
  }

  void _ensureAlive() {
    if (_disposed) throw StateError('HostRuntime 已释放');
  }

  static const _initialBuf = 64 * 1024;
}
