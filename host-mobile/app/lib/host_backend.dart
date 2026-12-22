import 'package:xianhost_runtime/xianhost_runtime.dart';

import 'host_call.dart';

/// 宿主后端的窄接口：与 `host-mobile-core` 的导出面一一对应，
/// 加上运行时的 `abi` / `pluginId` / `lastError` / `invoke`。
///
/// 真实实现只有 [RuntimeHostBackend] 一处（FFI 只在那里出现）；
/// widget 测试注入假实现，不碰 `.dll` / `.so`。
abstract class HostBackend {
  bool get isOpen;

  Future<void> open();

  void dispose();

  Map<String, Object?> listInstalled(String pluginsRoot);

  Map<String, Object?> install(String zipPath, String pluginsRoot);

  Map<String, Object?> consent(String pluginsRoot, String id);

  Map<String, Object?> grant(String pluginsRoot, String id, {required bool allow});

  int loadInstalled(String pluginsRoot, String id);

  Map<String, Object?> uninstall(String pluginsRoot, String id, {bool force = false});

  Map<String, Object?> cleanResidue(String pluginsRoot);

  Map<String, Object?> grants(String pluginsRoot);

  Map<String, Object?> invoke(String method, [Object? params]);

  Map<String, Object?> lastError();

  int get abi;

  Map<String, Object?> get pluginId;
}

/// 包着 [HostRuntime]（Rust 核心的 C ABI）。除了转发不做任何判定 ——
/// 权限、授权、依赖保护、降级拒绝的判据全在 Rust 里（与桌面同一份）。
class RuntimeHostBackend implements HostBackend {
  HostRuntime? _rt;

  @override
  bool get isOpen => _rt != null;

  HostRuntime get _runtime {
    final rt = _rt;
    if (rt == null) throw StateError('宿主核心未打开');
    return rt;
  }

  @override
  Future<void> open() async {
    _rt?.dispose();
    _rt = HostRuntime.create(onHostCall: demoHostCall);
  }

  @override
  void dispose() {
    _rt?.dispose();
    _rt = null;
  }

  @override
  Map<String, Object?> listInstalled(String pluginsRoot) =>
      _runtime.listInstalled(pluginsRoot);

  @override
  Map<String, Object?> install(String zipPath, String pluginsRoot) =>
      _runtime.install(zipPath, pluginsRoot);

  @override
  Map<String, Object?> consent(String pluginsRoot, String id) =>
      _runtime.consent(pluginsRoot, id);

  @override
  Map<String, Object?> grant(String pluginsRoot, String id, {required bool allow}) =>
      _runtime.grant(pluginsRoot, id, allow: allow);

  @override
  int loadInstalled(String pluginsRoot, String id) =>
      _runtime.loadInstalled(pluginsRoot, id);

  @override
  Map<String, Object?> uninstall(String pluginsRoot, String id, {bool force = false}) =>
      force ? _runtime.uninstallForce(pluginsRoot, id) : _runtime.uninstall(pluginsRoot, id);

  @override
  Map<String, Object?> cleanResidue(String pluginsRoot) =>
      _runtime.cleanResidue(pluginsRoot);

  @override
  Map<String, Object?> grants(String pluginsRoot) => _runtime.grants(pluginsRoot);

  @override
  Map<String, Object?> invoke(String method, [Object? params]) =>
      _runtime.invoke(method, params);

  @override
  Map<String, Object?> lastError() => isOpen ? _rt!.lastError() : const {};

  @override
  int get abi => isOpen ? _rt!.abi : 0;

  @override
  Map<String, Object?> get pluginId => isOpen ? _rt!.pluginId : const {};
}
