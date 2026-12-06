// 真 Flutter 引擎里的端到端 —— 与 host-mobile/runtime/test 的 dart test 不同：
// 那次跑在 Dart VM 里，这次跑在 Flutter 的引擎进程里（Windows desktop runner）。
// 两者都可能不一致（平台线程、符号可见性、CWD），所以分开验。
//
// 跑法（需要 Visual Studio C++ 工具链）：
//   XIANHOST_CORE=Z:/.../rust/target/debug/xianhost_core.dll \
//   XIANHOST_PLUGIN=Z:/.../rust/target/debug/minimal_plugin.dll \
//   flutter test integration_test -d windows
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

    final ping = rt.invoke('host.ping');
    expect(ping['ok'], true, reason: '$ping');
    // 这条只能来自 Dart 的 handler：Rust 核心不认识这个字符串
    expect((ping['data'] as Map)['host']['host'], 'flutter-engine');
    expect(hostCallCount, 1);
  });
}
