// XiAnHost 移动宿主壳 —— 目标不是「好看」，是把 D074 那套核心在真 UI 里跑一遍：
// 打开核心 → 加载插件 → 调方法 → 插件反向调宿主 → 日志里出现这一行。
//
// 桌面端与移动端 UI 分开（D070）。这个页面不追求和 Tauri 版长得像，
// 它只要能让「核心一份」这件事在屏幕上可见。
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:material_ui/material_ui.dart';
import 'package:xianhost_runtime/xianhost_runtime.dart';

import 'plugin_webview.dart';

void main() {
  runApp(const XianHostApp());
}

class XianHostApp extends StatelessWidget {
  const XianHostApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'XiAnHost',
      debugShowCheckedModeBanner: false,
      theme: ThemeData(
        useMaterial3: true,
        brightness: Brightness.dark,
        colorSchemeSeed: const Color(0xFF4A6B63),
        scaffoldBackgroundColor: const Color(0xFF121514),
      ),
      home: const HostPage(),
    );
  }
}

class HostPage extends StatefulWidget {
  const HostPage({super.key});

  @override
  State<HostPage> createState() => _HostPageState();
}

class _HostPageState extends State<HostPage> {
  HostRuntime? _rt;
  late final TextEditingController _coreCtrl;
  late final TextEditingController _pluginCtrl;
  late final TextEditingController _manifestCtrl;
  late final TextEditingController _zipCtrl;
  late final TextEditingController _rootCtrl;
  final List<String> _hostCalls = [];
  String _result = '';
  String? _error;
  int _abi = 0;
  /// 刚装好、等用户决定的插件。安装与加载拆成两步就是为了中间这一步：
  /// 权限清单得先摆出来，用户点了同意才加载。
  String? _pendingId;
  String? _pendingDir;
  /// 最近一次读到的授权状态（`needed` / `granted` / `denied`）
  Map<String, Object?>? _consent;
  /// 「列出已装」之后记下来的 id：界面按 id 直接给按钮，省得用户手打
  List<String> _installedIds = const [];

  @override
  void initState() {
    super.initState();
    _coreCtrl = TextEditingController(text: _defaultCorePath());
    _pluginCtrl = TextEditingController(text: _defaultPluginPath());
    _manifestCtrl = TextEditingController(text: _defaultManifest());
    _zipCtrl = TextEditingController(text: Platform.environment['XIANHOST_ZIP'] ?? '');
    _rootCtrl = TextEditingController(
      text: '${Directory.systemTemp.path}${Platform.pathSeparator}xianhost-plugins',
    );
  }

  /// 开发期默认值：优先读环境变量（`flutter run -d windows` 时从 shell 拿），
  /// 否则用库的默认名（Android 上是 `libxianhost_core.so`，由 jniLibs 提供）。
  String _defaultCorePath() {
    final fromEnv = Platform.environment['XIANHOST_CORE'];
    if (fromEnv != null && fromEnv.isNotEmpty) return fromEnv;
    return HostRuntime.defaultLibraryName();
  }

  String _defaultPluginPath() {
    final fromEnv = Platform.environment['XIANHOST_PLUGIN'];
    if (fromEnv != null && fromEnv.isNotEmpty) return fromEnv;
    if (Platform.isAndroid) return 'libminimal_plugin.so';
    return 'minimal_plugin.dll';
  }

  /// 平台键必须与 Rust 的 `current_platform()` 一致，否则校验直接拒。
  String _platformKey() {
    if (Platform.isAndroid) return 'android';
    if (Platform.isIOS) return 'ios';
    if (Platform.isMacOS) return 'darwin';
    if (Platform.isWindows) return 'win32';
    return 'linux';
  }

  String _defaultManifest() {
    final p = _platformKey();
    final bin = _defaultPluginPath();
    return const JsonEncoder.withIndent('  ').convert(<String, Object?>{
      'id': 'landc.demo-echo',
      'name': 'Demo Echo',
      'version': '0.1.0',
      'platforms': [p],
      'entry': bin,
      'binary': {p: bin},
      // 只声明 fs 与 ui：这样 fs.read 放行、clipboard.read 被拒，
      // 权限层在屏幕上是可见的，不是「一装就全通」。
      'permissions': {
        'fs': ['own'],
        'ui': ['statusBar'],
      },
    });
  }

  /// 从 zip 安装：id / 版本 / 权限全部来自包里的 manifest，不手填。
  /// root 目前是手填的 —— 没有 path_provider 就拿不到 Android 的应用数据目录，
  /// 而在桌面壳里手填一个临时目录足够把这条链路走通。
  void _installZip() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final zip = _zipCtrl.text.trim();
    if (zip.isEmpty) {
      setState(() => _error = '填一个 .zip 路径');
      return;
    }
    final root = _rootCtrl.text.trim();
    final r = rt.install(zip, root);
    if (r['ok'] != true) {
      setState(() => _error = '安装失败 code=${r['code']}  ${r['message']}');
      return;
    }
    final id = r['id'] as String;
    _manifestCtrl.text = const JsonEncoder.withIndent('  ').convert(r['manifest']);
    // 装完**不加载**：先问用户。这一步以前是缺的 —— 桌面上有个确认框，
    // 移动端连问都没有就直接 dlopen 了。
    final c = rt.consent(root, id);
    setState(() {
      _pendingId = id;
      _pendingDir = r['dir'] as String;
      _consent = c;
      _pluginCtrl.text = r['binary'] as String;
      _error = null;
      _result = '已安装：$id v${r['version']}\n'
          '目录 ${r['dir']}\n'
          '${_consentLine(c)}\n'
          '—— 还没加载。确认权限后点「同意并加载」。';
    });
  }

  /// 把授权状态翻成一句人话。`needed` 时把新增/移除摆出来 —— 只说
  /// 「需要授权」的话，用户没有任何依据可以判断，只能闭眼点同意。
  String _consentLine(Map<String, Object?> c) {
    if (c['ok'] != true) {
      return '授权状态读不出来（code=${c['code']}）：${c['message']}';
    }
    final added = (c['added'] as List?) ?? const [];
    final removed = (c['removed'] as List?) ?? const [];
    switch (c['state']) {
      case 'granted':
        return '授权：已同意（这组权限你确认过）';
      case 'denied':
        return '授权：已拒绝 —— 在你重新同意前不会加载';
      default:
        final parts = <String>[];
        if (added.isNotEmpty) parts.add('新增 ${added.join('、')}');
        if (removed.isNotEmpty) parts.add('移除 ${removed.join('、')}');
        return '授权：需要你确认（${parts.isEmpty ? '权限有变化' : parts.join('；')}）';
    }
  }

  /// 记下用户的决定。同意之后才 setManifest + load —— 顺序不能反：
  /// 先加载再问，等于插件已经在跑了才问「可以吗」。
  void _decideConsent(bool allow) {
    final rt = _rt;
    final id = _pendingId;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    if (id == null) {
      setState(() => _error = '先装一个插件包');
      return;
    }
    final root = _rootCtrl.text.trim();
    final g = rt.grant(root, id, allow: allow);
    if (g['ok'] != true) {
      setState(() => _error = '记录授权失败 code=${g['code']}  ${g['message']}');
      return;
    }
    if (!allow) {
      setState(() {
        _consent = rt.consent(root, id);
        _error = null;
        _result = '已拒绝：$id 不会加载。\n${_consentLine(_consent!)}';
      });
      return;
    }
    final rc = rt.setManifest(_manifestCtrl.text.trim());
    final lrc = rc == 0
        ? rt.load(_pluginCtrl.text.trim(), dataDir: _pendingDir ?? '')
        : rc;
    setState(() {
      _abi = lrc == 0 ? rt.abi : 0;
      _consent = rt.consent(root, id);
      if (lrc == 0) {
        _error = null;
        _result = '已同意并加载：${jsonEncode(rt.pluginId)}\n'
            'fs.read → ${rt.allows('fs.read') ? '放行' : '拒绝'}\n'
            'clipboard.read → ${rt.allows('clipboard.read') ? '放行' : '拒绝'}';
      } else {
        _error = '已记录同意，但加载失败 rc=$lrc  ${jsonEncode(rt.lastError())}';
      }
    });
  }

  /// 「我同意过什么」。桌面那边读的是同一个 grants.json。
  void _showGrants() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final r = rt.grants(_rootCtrl.text.trim());
    setState(() {
      if (r['ok'] != true) {
        _error = '读授权记录失败 code=${r['code']}';
        return;
      }
      _error = null;
      final list = r['grants'] as List;
      final loadError = r['loadError'];
      _result = list.isEmpty
          ? '（没有授权记录）${loadError == null ? '' : '\n记录文件有问题：$loadError'}'
          : '${const JsonEncoder.withIndent('  ').convert(list)}'
              '${loadError == null ? '' : '\n记录文件有问题：$loadError'}';
    });
  }

  /// 打开一个**已经装在磁盘上**的插件。这是「重启之后怎么办」的答案：
  /// 没有它，关掉应用就再也打不开 —— 只能重新挑一次 zip。
  void _loadInstalled(String id) {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final root = _rootCtrl.text.trim();
    final rc = rt.loadInstalled(root, id);
    setState(() {
      _consent = rt.consent(root, id);
      if (rc == 0) {
        _abi = rt.abi;
        _error = null;
        _result = '已打开：${jsonEncode(rt.pluginId)}\n'
            'fs.read → ${rt.allows('fs.read') ? '放行' : '拒绝'}';
      } else if (rc == HostRuntime.codeNotGranted) {
        _abi = 0;
        _error = null;
        _result = '「$id」还没授权，装载被拦住了。\n${_consentLine(_consent!)}';
      } else {
        _abi = 0;
        _error = '装载失败 rc=$rc  ${jsonEncode(rt.lastError())}';
      }
    });
  }

  /// 撤销授权：留住插件、收回许可。
  /// 已加载的实例由 `rt.grant(allow: false)` 自己放掉 —— 这里不再手动
  /// `unload()`：那个顺序写在界面里，换一个调用方就会漏。
  void _revokeConsent(String id) {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final root = _rootCtrl.text.trim();
    final g = rt.grant(root, id, allow: false);
    if (g['ok'] != true) {
      setState(() => _error = '撤销失败 code=${g['code']}  ${g['message']}');
      return;
    }
    setState(() {
      _abi = 0;
      _consent = rt.consent(root, id);
      _error = null;
      _result = '已撤销授权：$id 在你重新同意之前不会装载。';
    });
  }

  /// 卸载一个已装插件。
  ///
  /// 两步走是**故意的**：先走安全那条（有依赖者会 314 被拒），被拒之后才问
  /// 「要不要强制」。反过来（一上来就问「强制吗」）会让每个卸载都像危险操作。
  /// 「正在跑的那个」由 `rt.uninstall` 自己停 —— 界面不手动 `unload()`，
  /// 与撤销授权同一条规矩：顺序写在界面里，第二个调用方就会漏。
  Future<void> _uninstall(String id) async {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final root = _rootCtrl.text.trim();
    var r = rt.uninstall(root, id);
    if (r['ok'] != true && r['code'] == 314) {
      final forced = await _confirm(
        '「$id」被其他插件依赖',
        '${r['message']}\n\n卸载后依赖它的插件会打不开。仍要强制卸载吗？',
        okText: '强制卸载',
      );
      if (forced != true) {
        setState(() => _error = null);
        return;
      }
      r = rt.uninstallForce(root, id);
    }
    if (r['ok'] != true) {
      setState(() => _error = '卸载失败 code=${r['code']}  ${r['message']}');
      return;
    }
    setState(() {
      _abi = rt.abi;
      _installedIds = [for (final x in _installedIds) if (x != id) x];
      _error = null;
      _result = '已卸载：$id；数据目录保留（重装后配置还在）。';
    });
  }

  Future<bool?> _confirm(String title, String body, {String okText = '确定'}) {
    return showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: Text(body),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('取消')),
          TextButton(onPressed: () => Navigator.pop(ctx, true), child: Text(okText)),
        ],
      ),
    );
  }

  void _listInstalled() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final r = rt.listInstalled(_rootCtrl.text.trim());
    setState(() {
      if (r['ok'] != true) {
        _error = '列目录失败 code=${r['code']}  ${r['message']}';
      } else {
        _error = null;
        final list = r['plugins'] as List;
        _installedIds = [
          for (final p in list)
            if (p is Map && p['id'] is String) p['id'] as String,
        ];
        _result = list.isEmpty
            ? '（${_rootCtrl.text.trim()} 下没有已安装插件）'
            : const JsonEncoder.withIndent('  ').convert(list);
      }
    });
  }

  void _cleanResidue() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final r = rt.cleanResidue(_rootCtrl.text.trim());
    setState(() {
      if (r['ok'] != true) {
        _error = '清残留失败 code=${r['code']}';
      } else {
        _error = null;
        _result = '清掉 ${(r['removed'] as List).length} 个中间目录：${jsonEncode(r['removed'])}';
      }
    });
  }

  void _setManifest() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final rc = rt.setManifest(_manifestCtrl.text.trim());
    setState(() {
      if (rc == 0) {
        _error = null;
        final id = rt.pluginId;
        _result = 'manifest 已通过：${jsonEncode(id)}\n'
            'fs.read → ${rt.allows('fs.read') ? '放行' : '拒绝'}\n'
            'clipboard.read → ${rt.allows('clipboard.read') ? '放行' : '拒绝'}';
      } else {
        _error = 'manifest 被拒 rc=$rc  ${jsonEncode(rt.lastError())}';
      }
    });
  }

  void _openCore() {
    try {
      _rt?.dispose();
      final lib = DynamicLibrary.open(_coreCtrl.text.trim());
      final rt = HostRuntime.create(
        library: lib,
        onHostCall: (method, params) {
          // 这一行就是「插件真的调到了 Dart」的证据：它只能由 Rust 插件经
          // 函数指针回调进来，宿主自己编不出来。
          final reply = demoHostCall(method, params);
          setState(() {
            _hostCalls.insert(0, '$method  ${jsonEncode(params)}\n  → ${jsonEncode(reply)}');
            if (_hostCalls.length > 30) _hostCalls.removeLast();
          });
          return reply;
        },
      );
      setState(() {
        _rt = rt;
        _abi = 0;
        _error = null;
        _result = '核心已打开：${_coreCtrl.text.trim()}';
      });
    } catch (e) {
      setState(() => _error = '打开核心失败：$e');
    }
  }

  /// 打开插件的界面（D130）。插件二进制在 `plugins/<id>/<binary>`，
  /// 所以它所在目录就是插件目录，界面在 `webui/index.html`。
  ///
  /// **没加载就先加载**：用户点「打开界面」的意思就是「我要用它」。
  /// 让他先去别处点一次「加载」是多余的一步；而权限没同意时 load 会被闸门拒，
  /// 那正是它该做的事 —— 拒的理由会显示出来，而不是我们替他绕过。
  void _openPluginUi() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final bin = _pluginCtrl.text.trim();
    if (bin.isEmpty) {
      setState(() => _error = '先填插件二进制路径（安装后会自己填）');
      return;
    }

    if (_abi == 0) {
      // 与「同意并加载」同一条路：先重设 manifest（权限可能刚变过），再 load。
      final manifest = _manifestCtrl.text.trim();
      if (manifest.isNotEmpty) rt.setManifest(manifest);
      final rc = rt.load(bin, dataDir: _pendingDir ?? '');
      if (rc != 0) {
        setState(() => _error =
            '加载失败 rc=$rc ${jsonEncode(rt.lastError())}\n'
            '若提示权限未授权，先在下方「用户授权」里同意。');
        return;
      }
      setState(() => _abi = rt.abi);
    }

    final dir = File(bin).parent.path;
    final id = dir.split(Platform.pathSeparator).last;
    Navigator.of(context).push(MaterialPageRoute(
      builder: (_) => PluginWebViewPage(
        runtime: rt,
        pluginId: id,
        pluginDir: dir,
        title: id,
      ),
    ));
  }

  void _loadPlugin() {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    final rc = rt.load(_pluginCtrl.text.trim());
    setState(() {
      if (rc == 0) {
        _abi = rt.abi;
        _error = null;
        _result = '插件已加载，ABI v$_abi';
      } else {
        _error = '加载失败 rc=$rc  ${jsonEncode(rt.lastError())}';
      }
    });
  }

  void _invoke(String method, [Map<String, Object?>? extra]) {
    final rt = _rt;
    if (rt == null) {
      setState(() => _error = '先打开核心');
      return;
    }
    try {
      final env = rt.invoke(method, {...{'from': 'flutter-ui'}, ...?extra});
      setState(() {
        _error = null;
        // 大结果只显示头尾，避免 100 KB 把屏幕刷爆
        final text = const JsonEncoder.withIndent('  ').convert(env);
        _result = text.length > 1200
            ? '${text.substring(0, 900)}\n…（共 ${text.length} 字符）…\n${text.substring(text.length - 200)}'
            : text;
      });
    } catch (e) {
      setState(() => _error = '$e');
    }
  }

  @override
  void dispose() {
    _rt?.dispose();
    _coreCtrl.dispose();
    _pluginCtrl.dispose();
    _manifestCtrl.dispose();
    _zipCtrl.dispose();
    _rootCtrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final ready = _rt != null;
    return Scaffold(
      appBar: AppBar(
        title: const Text('XiAnHost'),
        actions: [
          if (_abi > 0)
            Center(
              child: Padding(
                padding: const EdgeInsets.only(right: 16),
                child: Chip(
                  label: Text('ABI v$_abi'),
                  visualDensity: VisualDensity.compact,
                ),
              ),
            ),
        ],
      ),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          _section('核心'),
          _pathField(_coreCtrl, 'xianhost_core 路径', _openCore, '打开核心'),
          const SizedBox(height: 12),
          _section('插件'),
          _pathField(_zipCtrl, '插件包 .zip', _installZip, '安装并加载'),
          _pathField(_rootCtrl, '安装目录', _installZip, '装到这里'),
          _pathField(_pluginCtrl, '插件二进制路径（手填）', _loadPlugin, '加载'),
          const SizedBox(height: 8),
          // 用 WebView 打开插件自己的界面（D130）：插件包与桌面同一份，
          // 这里只是换了个「容器」—— Flutter 不能运行时加载 Dart 界面，
          // 但插件的界面本来就是 HTML。
          Align(
            alignment: Alignment.centerLeft,
            child: OutlinedButton.icon(
              onPressed: _openPluginUi,
              icon: const Icon(Icons.open_in_browser, size: 18),
              label: const Text('打开插件界面'),
            ),
          ),
          const SizedBox(height: 12),
          _section('用户授权'),
          // 面板只在装过/查过之后出现：没内容时摆两个按钮，用户不知道在回答什么。
          if (_consent != null) ...[
            Text(
              _consentLine(_consent!),
              style: const TextStyle(fontSize: 12, color: Color(0xFFC9D8D2)),
            ),
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [
                FilledButton(
                  onPressed: ready && _pendingId != null
                      ? () => _decideConsent(true)
                      : null,
                  child: const Text('同意并加载'),
                ),
                OutlinedButton(
                  onPressed: ready && _pendingId != null
                      ? () => _decideConsent(false)
                      : null,
                  child: const Text('拒绝'),
                ),
              ],
            ),
            const SizedBox(height: 12),
          ],
          _section('权限（manifest）'),
          TextField(
            controller: _manifestCtrl,
            maxLines: 12,
            style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
            decoration: const InputDecoration(
              border: OutlineInputBorder(),
              labelText: 'manifest.json',
              alignLabelWithHint: true,
            ),
          ),
          const SizedBox(height: 8),
          Align(
            alignment: Alignment.centerLeft,
            child: FilledButton(
              onPressed: ready ? _setManifest : null,
              child: const Text('设置 manifest'),
            ),
          ),
          const SizedBox(height: 12),
          _section('已装插件'),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              OutlinedButton(
                onPressed: ready ? _listInstalled : null,
                child: const Text('列出已装'),
              ),
              OutlinedButton(
                onPressed: ready ? _cleanResidue : null,
                child: const Text('清残留 .tmp/.trash'),
              ),
              OutlinedButton(
                onPressed: ready ? _showGrants : null,
                child: const Text('授权记录'),
              ),
            ],
          ),
          // 按 id 给按钮：插件就在磁盘上，用户不该为了打开它再挑一次 zip
          for (final id in _installedIds)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      id,
                      style: const TextStyle(fontSize: 12, color: Color(0xFFC9D8D2)),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  TextButton(
                    onPressed: ready ? () => _loadInstalled(id) : null,
                    child: const Text('打开'),
                  ),
                  TextButton(
                    onPressed: ready ? () => _revokeConsent(id) : null,
                    child: const Text('撤销授权'),
                  ),
                  TextButton(
                    onPressed: ready ? () => _uninstall(id) : null,
                    child: const Text('卸载'),
                  ),
                ],
              ),
            ),
          const SizedBox(height: 12),
          _section('调用'),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              _action('echo', ready, () => _invoke('echo')),
              _action('ping（反向调宿主）', ready, () => _invoke('ping')),
              _action('fs.read（已声明）', ready,
                  () => _invoke('relay:fs.read', {'path': 'demo.txt'})),
              _action('clipboard.read（未声明）', ready,
                  () => _invoke('relay:clipboard.read', {})),
              _action('big（100 KB）', ready, () => _invoke('big')),
              _action('badjson（应失败）', ready, () => _invoke('badjson')),
              // 验**真正的** Rust → Dart 反向通道。
              // `ping` 那条不能用：`core.ping` 是 always-allowed，且在 `CoreHost::dispatch`
              // 里被本地回答（ns == "core" 直接返回 pong），`LocalHosts` 的顺序是
              // core → fs → kv，第一步就 `Some(...)` 了，永远走不到 `None`
              // 那条 `dart_call` 分支。所以 `ping` 只能证明「插件调到了宿主」，
              // 证不了「宿主回调进了 Dart」—— 2026-12-10 真机那轮就是因此把 A5② 判成
              // FAIL 的（不是 bug，是判据选错了方法）。
              // `ui` 是核心三个 host（core/fs/kv）都不认识的命名空间，manifest 里又
              // 声明了 `ui: ['statusBar']` 过得了闸门 —— 于是必然落到 `dart_call`，
              // Dart 侧 `demoHostCall` 走 default 分支返回 NOT_IMPLEMENTED，但
              // `_hostCalls.insert(...)` 在 reply 之前就执行了，所以那一行**必然出现**。
              _action('relay:ui.statusBar（走 Dart 回调）', ready,
                  () => _invoke('relay:ui.statusBar', {'title': 'reload'})),
            ],
          ),
          if (_error != null) ...[
            const SizedBox(height: 16),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: const Color(0xFF3A1F1F),
                borderRadius: BorderRadius.circular(8),
              ),
              child: Text(_error!, style: const TextStyle(color: Color(0xFFF0B4B4))),
            ),
          ],
          if (_result.isNotEmpty) ...[
            const SizedBox(height: 16),
            _section('结果'),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: const Color(0xFF1A1F1D),
                borderRadius: BorderRadius.circular(8),
              ),
              child: SelectableText(
                _result,
                style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
              ),
            ),
          ],
          if (_hostCalls.isNotEmpty) ...[
            const SizedBox(height: 16),
            _section('插件 → 宿主（Dart 侧收到）'),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: const Color(0xFF16201D),
                borderRadius: BorderRadius.circular(8),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  for (final line in _hostCalls)
                    Padding(
                      padding: const EdgeInsets.symmetric(vertical: 2),
                      child: Text(
                        line,
                        style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
                      ),
                    ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }

  Widget _section(String text) => Padding(
        padding: const EdgeInsets.only(bottom: 8),
        child: Text(
          text,
          style: const TextStyle(fontSize: 13, letterSpacing: 1.2, color: Color(0xFF8FA8A1)),
        ),
      );

  Widget _pathField(
    TextEditingController ctrl,
    String label,
    VoidCallback onTap,
    String button,
  ) {
    return Row(
      children: [
        Expanded(
          child: TextField(
            controller: ctrl,
            decoration: InputDecoration(
              labelText: label,
              isDense: true,
              border: const OutlineInputBorder(),
            ),
            style: const TextStyle(fontSize: 12, fontFamily: 'monospace'),
          ),
        ),
        const SizedBox(width: 8),
        FilledButton(onPressed: onTap, child: Text(button)),
      ],
    );
  }

  Widget _action(String label, bool enabled, VoidCallback onTap) => OutlinedButton(
        onPressed: enabled ? onTap : null,
        child: Text(label),
      );
}


/// 这个 Flutter 壳的 `host_call` 实现 —— **只有三个只读方法，其余一律明确拒绝**。
///
/// 原来它对任何方法都回 `{'pong': true}`，于是插件调 `plugin.call` 会拿到
/// 「成功」，而目标插件一次都没被调用过。假实现比没有实现更坏：调用方拿着
/// 成功回执继续往下走，问题要到很久以后才以别的形状出现。
///
/// 回复形状与桌面宿主对齐成封套（`{"ok":true,"data":..}` /
/// `{"ok":false,"error":{"code":..,"message":..}}`）：两端同一个 `host_call`，
/// 返回值形状不一样的话，插件就得写两套解析。
///
/// 为什么 `plugin.call` 不是「暂时没接」而是不可用：移动端的 Runtime 一次只
/// 持有**一个** `PluginInstance`（`rt.plugin: Option<..>`），调另一个插件
/// 就意味着把当前这个换下去 —— 那不是「调一下」，是把宿主状态改了。
/// 要做跨插件调用得先有多实例 runtime，那是另一件事。
Map<String, Object?> demoHostCall(String method, Object? params) {
  switch (method) {
    case 'core.ping':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'pong': true, 'host': 'flutter'},
      };
    case 'core.version':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'core': '0.1.0', 'host': 'flutter'},
      };
    case 'core.log':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'logged': true},
      };
    case 'plugin.call':
      return <String, Object?>{
        'ok': false,
        'error': <String, Object?>{
          'code': 'NOT_SUPPORTED',
          'message': '移动端一次只持有一个插件实例，plugin.call 没有可用实现',
        },
      };
    default:
      return <String, Object?>{
        'ok': false,
        'error': <String, Object?>{
          'code': 'NOT_IMPLEMENTED',
          'message': '这个壳只实现 core.ping / core.version / core.log；$method 没有实现',
        },
      };
  }
}
