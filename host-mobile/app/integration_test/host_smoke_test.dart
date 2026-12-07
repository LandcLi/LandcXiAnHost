// 真 Flutter 引擎里的端到端 —— 与 host-mobile/runtime/test 的 dart test 不同：
// 那次跑在 Dart VM 里，这次跑在 Flutter 的引擎进程里（Windows desktop runner）。
// 两者都可能不一致（平台线程、符号可见性、CWD），所以分开验。
//
// 跑法（需要 Visual Studio C++ 工具链）：
//   XIANHOST_CORE=Z:/.../rust/target/debug/xianhost_core.dll \
//   XIANHOST_PLUGIN=Z:/.../rust/target/debug/minimal_plugin.dll \
//   flutter test integration_test -d windows
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:xianhost_runtime/xianhost_runtime.dart';

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('Flutter 引擎里：核心加载插件、插件回调 Dart 宿主', (tester) async {
    final core = Platform.environment['XIANHOST_CORE'] ?? '';
    final plugin = Platform.environment['XIANHOST_PLUGIN'] ?? '';
    expect(core, isNotEmpty, reason: '要给 XIANHOST_CORE');
    expect(plugin, isNotEmpty, reason: '要给 XIANHOST_PLUGIN');

    hostCallCount = 0;
    final rt = HostRuntime.create(
      library: DynamicLibrary.open(core),
      onHostCall: (method, params) => <String, Object?>{'pong': true, 'host': 'flutter-engine'},
    );
    addTearDown(rt.dispose);

    expect(rt.load(plugin), 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3);

    final echo = rt.invoke('echo', {'s': '引擎里'});
    expect(echo['ok'], true, reason: '$echo');
    expect((echo['data'] as Map)['echo']['s'], '引擎里');

    final ping = rt.invoke('ping');
    expect(ping['ok'], true, reason: '$ping');
    // 这条只能来自 Dart 的 handler：Rust 核心不认识这个字符串
    expect((ping['data'] as Map)['host']['host'], 'flutter-engine');
    expect(hostCallCount, 1);

    // 权限层也要在引擎里过一遍：没 manifest 时 fs.read 必须被挡在 handler 之前
    final denied = rt.invoke('relay:fs.read', {'path': 'x'});
    expect(((denied['data'] as Map)['host'] as Map)['error']['code'], 'NO_MANIFEST');
    expect(hostCallCount, 1, reason: '被拒的调用不该进 handler');

    // 设上 manifest 后同一个调用变成放行 —— 正对照
    final platform = Platform.isAndroid
        ? 'android'
        : (Platform.isWindows ? 'win32' : 'linux');
    final manifest = jsonEncode({
      'id': 'landc.demo-echo',
      'name': 'Demo Echo',
      'version': '0.1.0',
      'platforms': [platform],
      'entry': 'minimal_plugin.dll',
      'binary': {platform: 'minimal_plugin.dll'},
      'permissions': {
        'fs': ['own'],
        'ui': ['statusBar'],
      },
    });
    expect(rt.setManifest(manifest), 0, reason: '${rt.lastError()}');
    expect(rt.pluginId['id'], 'landc.demo-echo');
    expect(rt.allows('fs.read'), true);
    expect(rt.allows('clipboard.read'), false);

    rt.invoke('relay:fs.read', {'path': 'ok.txt'});
    expect(hostCallCount, 2, reason: '声明过就该进 handler');
  });
}
