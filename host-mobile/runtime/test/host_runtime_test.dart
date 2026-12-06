// Dart 能不能当「移动端宿主」？—— 不是 Dart 会不会写 ffi，是这一整套
// 「加载 Rust 核心 → 插件回调宿主 → 宿主处理 → 结果回到调用方」在 Dart 里
// 跑不跑得通。
//
// 跑法（在 host-mobile/runtime 下）：
//   dart pub get
//   dart test
//
// 前置：先在仓库根的 rust/ 里 `cargo build`（产出 xianhost_core.dll 与
// minimal_plugin.dll）。这一步不跑 Gradle、不连设备 —— 验的是 Dart 宿主
// 闭环，Android 上的 dlopen 仍是未验项（D070 推翻条件 1）。

import 'dart:ffi';
import 'dart:io';

import 'package:test/test.dart';
import 'package:xianhost_runtime/xianhost_runtime.dart';

String _debugLib(String name) {
  final root = Directory.current.path;
  return File('$root/../../rust/target/debug/$name').absolute.path;
}

void main() {
  late DynamicLibrary coreLib;
  late HostRuntime rt;
  late List<(String, Object?)> seen;
  var handlerValue = <String, Object?>{'pong': true, 'host': 'dart'};

  setUpAll(() {
    coreLib = DynamicLibrary.open(_debugLib('xianhost_core.dll'));
  });

  setUp(() {
    seen = [];
    hostCallCount = 0;
    handlerValue = {'pong': true, 'host': 'dart'};
    rt = HostRuntime.create(
      library: coreLib,
      onHostCall: (method, params) {
        seen.add((method, params));
        return handlerValue;
      },
    );
  });

  tearDown(() => rt.dispose());

  test('导出面七个符号都在（少一个会在加载期就炸）', () {
    final b = CoreBinding(coreLib);
    expect(b.runtimeNew, isNotNull);
    expect(CoreBinding.expectedSymbols.length, 7);
  });

  test('加载最小插件走 ABI v3', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3, reason: '导出 plugin_init_v3 就该是 v3');
  });

  test('参数与结果都能跨语言往返（含中文）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    final env = rt.invoke('echo', {'n': 42, 's': '中文内容'});
    expect(env['ok'], true, reason: '$env');
    final echo = env['data'] as Map<String, Object?>;
    expect((echo['echo'] as Map)['n'], 42);
    // 中文这条是 UTF-16 长度的探针：Dart 若按 String.length 写 buffer，
    // 这里会解码失败或值被截断。
    expect((echo['echo'] as Map)['s'], '中文内容');
  });

  test('插件反向调宿主，走的是 Dart 的实现', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    final env = rt.invoke('host.ping');
    expect(env['ok'], true, reason: '$env');

    // 宿主侧确实被调到了，且看到的是插件传来的方法名与参数
    expect(hostCallCount, 1);
    expect(seen.single.$1, 'host.ping');
    expect((seen.single.$2 as Map)['from'], 'minimal-plugin');

    // 插件把宿主的答复原样塞进了信封 —— host:'dart' 只可能来自这里，
    // Rust 核心不知道这个字符串。
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['pong'], true);
    expect(host['host'], 'dart');
  });

  test('宿主自定义返回值会到插件手里（换一个值，结果跟着变）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    handlerValue = {'pong': false, 'host': 'dart', 'extra': 7};
    final env = rt.invoke('host.ping');
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['pong'], false);
    expect(host['extra'], 7);
  });

  // 上一条只覆盖了 ASCII：`{'pong':true}` 的 UTF-16 长度恰好等于 UTF-8 字节数，
  // 所以「用 String.length 当字节数」的错误写法也能过。这条专门喂中文，
  // 把 `_writeJson` 的字节数计算单独钉住。
  test('宿主回复含中文时按 UTF-8 字节数写回', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    handlerValue = {'pong': true, 'msg': '宿主返回的中文'};
    final env = rt.invoke('host.ping');
    expect(env['ok'], true, reason: '$env');
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['msg'], '宿主返回的中文');
  });

  test('超过初始缓冲会扩容并拿全', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    final env = rt.invoke('big');
    expect(env['ok'], true, reason: '${env['error']}');
    final blob = (env['data'] as Map)['blob'] as String;
    expect(blob.length, 100000);
    expect(blob.split('').every((c) => c == 'x'), true);
  });

  test('插件错误原样上浮，不被宿主吞掉', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);

    final bad = rt.invoke('badjson');
    expect(bad['ok'], false);
    expect((bad['error'] as Map)['code'], 'BAD_ENVELOPE');

    final empty = rt.invoke('empty');
    expect(empty['ok'], false);
    expect((empty['error'] as Map)['code'], 'EMPTY_RESULT');

    final unknown = rt.invoke('no.such.method');
    expect(unknown['ok'], false);
    expect((unknown['error'] as Map)['code'], 'NO_METHOD');
  });

  test('加载失败给 3xx 码，不是一句字符串', () {
    final rc = rt.load(_debugLib('no_such_plugin.dll'));
    expect(rc, 301);
    final e = rt.lastError();
    expect(e['code'], 301);
    expect(e['name'], 'DLOPEN_FAILED');
    expect((e['message'] as String).isNotEmpty, true);
  });

  test('卸载后再调是 NOT_LOADED，不是崩溃', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    rt.unload();
    expect(rt.abi, 0);
    final env = rt.invoke('echo', {});
    expect(env['ok'], false);
    expect((env['error'] as Map)['code'], 'NOT_LOADED');
  });

  test('没有加载就调，同样是结构化错误', () {
    final env = rt.invoke('echo', {});
    expect(env['ok'], false);
    expect((env['error'] as Map)['code'], 'NOT_LOADED');
  });
}
