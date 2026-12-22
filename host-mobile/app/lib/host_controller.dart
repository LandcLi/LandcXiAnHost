import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:xianhost_runtime/xianhost_runtime.dart';

import 'file_picker.dart';
import 'host_backend.dart';
import 'models.dart';

/// 宿主壳的状态与动作。UI 只读这里的字段、只调这里的方法。
///
/// 所有判定（授权、权限闸门、卸载依赖保护、降级拒绝）仍然只在 Rust 里做；
/// 这里只负责把结果转述给界面，不复制任何判据。
class HostController extends ChangeNotifier {
  HostController({
    required this.backend,
    required this.pluginsRoot,
    PickZip? pickZip,
  }) : _pickZip = pickZip ?? pickPluginZip;

  final HostBackend backend;

  /// 插件安装根目录（应用数据目录下的 `plugins/`，由 `path_provider` 给出）。
  final String pluginsRoot;

  final PickZip _pickZip;

  bool _opening = true;
  String? _openError;
  bool _initStarted = false;
  bool _disposed = false;

  /// 已装插件（来自 `xianhost_list`，顺序即 Rust 给的顺序）。
  List<InstalledPlugin> plugins = const [];

  /// 每插件的 manifest（读安装目录的 `manifest.json`；读不出为 null）。
  final Map<String, Map<String, Object?>?> manifests = {};

  /// 每插件的授权状态（`xianhost_consent` 的原样应答；失败时是 `{ok:false,...}`）。
  final Map<String, Map<String, Object?>> consents = {};

  /// 每插件是否有 `webui/index.html`（决定要不要给「打开界面」）。
  final Map<String, bool> webui = {};

  /// 当前实例在跑的那个插件（`abi != 0` 才算真的在跑 —— `pluginId` 读 manifest，
  /// 卸载/停掉之后它仍可能报旧 id）。
  int loadedAbi = 0;
  String? loadedId;

  bool get opening => _opening;
  String? get openError => _openError;
  bool get ready => backend.isOpen;

  /// 打开核心并加载一次列表。幂等（重复调用只做第一次）。
  Future<void> init() async {
    if (_initStarted) return;
    _initStarted = true;
    await _open();
  }

  Future<void> retryOpen() async {
    _initStarted = true;
    try {
      backend.dispose();
    } catch (_) {
      // 释放失败不影响重开：下面 open 会自己兜底
    }
    await _open();
  }

  Future<void> _open() async {
    _opening = true;
    _openError = null;
    _notify();
    try {
      await backend.open();
      final err = refresh();
      if (err != null) _openError = err;
    } catch (e) {
      _openError = '打开宿主核心失败：$e';
    } finally {
      _opening = false;
      _notify();
    }
  }

  /// 重读已装列表、各插件 manifest、授权状态与 WebUI 存在性。
  /// 返回错误文案；成功返回 null。
  String? refresh() {
    if (!backend.isOpen) {
      _notify();
      return '宿主核心未打开';
    }
    final r = backend.listInstalled(pluginsRoot);
    if (r['ok'] != true) {
      _notify();
      return describeFailure('读取插件列表失败', r);
    }
    final raw = r['plugins'];
    final list = <InstalledPlugin>[];
    if (raw is List) {
      for (final x in raw) {
        if (x is Map) list.add(InstalledPlugin.fromJson(x.cast<String, Object?>()));
      }
    }
    plugins = list;
    manifests.clear();
    consents.clear();
    webui.clear();
    for (final p in list) {
      manifests[p.id] = _readManifest(p.dir);
      consents[p.id] = backend.consent(pluginsRoot, p.id);
      webui[p.id] = _hasWebUi(p.dir);
    }
    _syncLoaded();
    _notify();
    return null;
  }

  Map<String, Object?>? _readManifest(String dir) {
    try {
      final f = File('$dir${Platform.pathSeparator}manifest.json');
      if (!f.existsSync()) return null;
      final decoded = jsonDecode(f.readAsStringSync());
      return decoded is Map ? decoded.cast<String, Object?>() : null;
    } catch (_) {
      return null;
    }
  }

  bool _hasWebUi(String dir) {
    try {
      final sep = Platform.pathSeparator;
      return File('$dir${sep}webui${sep}index.html').existsSync();
    } catch (_) {
      return false;
    }
  }

  void _syncLoaded() {
    try {
      loadedAbi = backend.isOpen ? backend.abi : 0;
      final id = backend.pluginId['id'];
      loadedId = loadedAbi != 0 && id is String ? id : null;
    } catch (_) {
      loadedAbi = 0;
      loadedId = null;
    }
  }

  /// 调系统文件选择器。取消返回 null；平台不支持/出错抛异常（UI 负责显示）。
  Future<String?> pickZip() => _pickZip();

  /// 装一个 zip。装完**不加载**（同意与否在确认页决定）。
  /// 成功后顺带刷新列表。
  Map<String, Object?> installZip(String zipPath) {
    final r = backend.install(zipPath, pluginsRoot);
    if (r['ok'] == true) refresh();
    return r;
  }

  Map<String, Object?> consentOf(String id) => backend.consent(pluginsRoot, id);

  /// 记录用户的同意/拒绝。`allow:false` 会由运行时自己停掉已加载实例。
  Map<String, Object?> grant(String id, {required bool allow}) {
    final r = backend.grant(pluginsRoot, id, allow: allow);
    refresh();
    return r;
  }

  /// 同意并加载（确认页与详情页共用）。同意成功但加载失败要分开报 ——
  /// 否则用户会以为两件事都没成。
  ({bool ok, int rc, String? error}) approveAndLoad(String id) {
    final g = backend.grant(pluginsRoot, id, allow: true);
    if (g['ok'] != true) {
      refresh();
      return (ok: false, rc: 0, error: describeFailure('记录授权失败', g));
    }
    final rc = backend.loadInstalled(pluginsRoot, id);
    refresh();
    if (rc == 0) return (ok: true, rc: 0, error: null);
    return (ok: true, rc: rc, error: loadErrorText(rc));
  }

  /// 装载一个已装插件（0 成功，3xx 失败）。
  int loadInstalled(String id) {
    final rc = backend.loadInstalled(pluginsRoot, id);
    refresh();
    return rc;
  }

  /// 打开界面前的装载：已经在跑的就是它 → 不重装；否则走 `loadInstalled`。
  /// 未授权会被 Rust 拒成 313，这里原样带回错误文案。
  ({int rc, String? error}) ensureLoaded(String id) {
    if (loadedAbi != 0 && loadedId == id) return (rc: 0, error: null);
    final rc = backend.loadInstalled(pluginsRoot, id);
    refresh();
    if (rc == 0) return (rc: 0, error: null);
    return (rc: rc, error: loadErrorText(rc));
  }

  String loadErrorText(int rc) {
    if (rc == HostRuntime.codeNotGranted) {
      return '插件还没有确认授权（code=$rc）。先同意这组权限，再打开。';
    }
    final le = backend.lastError();
    final detail = le.isEmpty ? '' : ' ${jsonEncode(le)}';
    return '加载失败（code=$rc）$detail';
  }

  /// 卸载。`force:false` 时被 314（有依赖者）拒绝，界面据此再问「强制卸载」。
  Map<String, Object?> uninstall(String id, {bool force = false}) {
    final r = backend.uninstall(pluginsRoot, id, force: force);
    refresh();
    return r;
  }

  Map<String, Object?> cleanResidue() {
    final r = backend.cleanResidue(pluginsRoot);
    refresh();
    return r;
  }

  Map<String, Object?> grants() => backend.grants(pluginsRoot);

  Map<String, Object?> invoke(String method, [Object? params]) =>
      backend.invoke(method, params);

  /// 插件显示名：manifest 的 `name`，读不出就用 id。
  String displayName(String id) {
    final n = manifests[id]?['name'];
    if (n is String && n.isNotEmpty) return n;
    return id;
  }

  String? descriptionOf(String id) {
    final d = manifests[id]?['description'];
    if (d is String && d.isNotEmpty) return d;
    return null;
  }

  /// 把一次失败应答拼成一句：错误码原样保留，不吞、不改写。
  String describeFailure(String prefix, Map<String, Object?> r) {
    final code = r['code'];
    final msg = r['message'];
    if (code != null) {
      return '$prefix（code=$code）${msg == null ? '' : ' $msg'}';
    }
    return msg == null ? prefix : '$prefix：$msg';
  }

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    super.dispose();
  }
}
