// Dart 能不能当「移动端宿主」？—— 不是 Dart 会不会写 ffi，是这一整套
// 「加载 Rust 核心 → 插件回调宿主 → 宿主判权限 → 处理 → 结果回到调用方」
// 在 Dart 里跑不跑得通。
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

/// manifest 里的平台键必须与 Rust 的 `current_platform()` 一致，
/// 写死 "win32" 会让这套测试只能在 Windows 上跑。
String _platform() {
  if (Platform.isWindows) return 'win32';
  if (Platform.isMacOS) return 'darwin';
  if (Platform.isAndroid) return 'android';
  if (Platform.isIOS) return 'ios';
  return 'linux';
}

String _manifest(String permissionsJson) => '''
{
  "id": "landc.demo-echo",
  "name": "Demo Echo",
  "version": "0.1.0",
  "platforms": ["${_platform()}"],
  "entry": "minimal_plugin.dll",
  "binary": { "${_platform()}": "minimal_plugin.dll" },
  "permissions": $permissionsJson
}''';

/// 造一个插件包。用 python 的 zipfile 而不是自己写 ZIP 字节：
/// 压缩格式的边角（目录条目、压缩方法）不值得在测试里重新实现一遍。
/// 代价是这套测试要求机器上有 python —— 本仓库的 tooling 本来就依赖它。
String _zipPlugin(Directory dir, {bool withBinary = true}) {
  final ver = Process.runSync('python', ['--version']);
  if (ver.exitCode != 0) {
    fail('这条测试需要 python 来打包：${ver.stderr}');
  }
  final zip = '${dir.path}${Platform.pathSeparator}plugin.zip';
  final bin = _debugLib('minimal_plugin.dll');
  final binName = Platform.isWindows ? 'minimal_plugin.dll' : 'libminimal_plugin.so';
  final script = r'''
import zipfile, json, sys
zp, binpath, binname, platform, with_bin = sys.argv[1:6]
m = {
  "id": "landc.demo-echo",
  "name": "Demo Echo",
  "version": "0.1.2",
  "platforms": [platform],
  "entry": binname,
  "binary": {platform: binname},
  "permissions": {"fs": ["own"], "ui": ["statusBar"]},
}
with zipfile.ZipFile(zp, "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr("manifest.json", json.dumps(m, ensure_ascii=False))
    if with_bin == "1":
        z.write(binpath, binname)
print(zp)
''';
  final r = Process.runSync('python', [
    '-c',
    script,
    zip,
    bin,
    binName,
    _platform(),
    withBinary ? '1' : '0',
  ]);
  if (r.exitCode != 0) {
    fail('打包失败: ${r.stdout}\n${r.stderr}');
  }
  return zip;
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
    hostDeniedCount = 0;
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

  test('导出面十四个符号都在（少一个会在加载期就炸）', () {
    final b = CoreBinding(coreLib);
    expect(b.runtimeNew, isNotNull);
    expect(CoreBinding.expectedSymbols.length, 14);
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
    final env = rt.invoke('ping');
    expect(env['ok'], true, reason: '$env');

    // 宿主侧确实被调到了，且看到的是插件传来的方法名与参数
    expect(hostCallCount, 1);
    expect(seen.single.$1, 'core.ping');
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
    final env = rt.invoke('ping');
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
    final env = rt.invoke('ping');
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

  // ---------- 权限闸门 ----------
  //
  // 这一组每条都成对：既要验「该拒的拒了」，也要验「该放的放了」。
  // 只验拒绝的话，把闸门写成常量拒绝也能全绿。

  test('没设 manifest：core.ping 通，fs.read 被拒且应用 handler 没被调', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);

    // 正对照：同一个插件的 ping 仍然通（只读方法不需要声明）
    final ping = rt.invoke('ping');
    expect(((ping['data'] as Map)['host'] as Map)['pong'], true);
    expect(seen.length, 1);

    // 反向：同一个插件改调 fs.read，闸门在 handler 之前就拦住
    final env = rt.invoke('relay:fs.read', {'path': '/etc/passwd'});
    final denied = (env['data'] as Map)['host'] as Map;
    expect(denied['ok'], false, reason: '$denied');
    expect((denied['error'] as Map)['code'], 'NO_MANIFEST');
    expect(denied.toString(), contains('manifest'));

    // 关键：应用层一次都没被调到 —— 拒绝必须发生在 handler 之前，
    // 否则 handler 里可能已经读了文件才被拒
    expect(seen.length, 1, reason: 'fs.read 不该走到应用 handler: $seen');
    expect(hostDeniedCount, 1);
  });

  test('声明了 fs.own 后同一个调用变成放行，且参数原样到应用层', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"fs": ["own"]}')), 0, reason: '${rt.lastError()}');

    final env = rt.invoke('relay:fs.read', {'path': '/data/plugin/a.txt'});
    final got = (env['data'] as Map)['host'] as Map;
    expect(got['pong'], true, reason: '声明过就该放行: $got');

    expect(seen.single.$1, 'fs.read');
    expect((seen.single.$2 as Map)['path'], '/data/plugin/a.txt');
    expect(hostDeniedCount, 0);
  });

  test('声明之外的命名空间仍然拒，且理由里带声明列表', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"fs": ["own"]}')), 0);

    final env = rt.invoke('relay:clipboard.read', {});
    final denied = (env['data'] as Map)['host'] as Map;
    expect(denied['ok'], false);
    expect((denied['error'] as Map)['code'], 'PERMISSION_DENIED');
    expect(denied.toString(), contains('permissions.clipboard'));
    expect(seen, isEmpty);

    // 同一份 manifest 下 fs.read 仍然是通的（不是整体变成拒绝）
    rt.invoke('relay:fs.read', {'path': 'x'});
    expect(seen.single.$1, 'fs.read');
  });

  test('http 按域名白名单判，路径里的域名骗不过去', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"http": ["*.github.com"]}')), 0);

    rt.invoke('relay:http.get', {'url': 'https://api.github.com/user'});
    expect(seen.single.$1, 'http.get', reason: '声明过的域名该放行');

    seen.clear();
    final env = rt.invoke('relay:http.get', {'url': 'https://github.com.evil.com/x'});
    final denied = (env['data'] as Map)['host'] as Map;
    expect(denied['ok'], false, reason: 'api.github.com.evil.com 不该被当成 github.com: $denied');
    expect((denied['error'] as Map)['code'], 'URL_NOT_ALLOWED');
    expect(seen, isEmpty);
  });

  test('坏 manifest 返回 311，且之后仍按「无 manifest」处理（不放行）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    // 两种坏法走的是**两条不同的分支**，只测一条就会漏：
    //   ① 根本不是 JSON（serde 层拒绝）
    //   ② 是 JSON 但字段不全（validate_manifest 拒绝）
    expect(rt.setManifest('{ not json'), 311);
    expect((rt.lastError()['message'] as String).isNotEmpty, true);
    expect(rt.setManifest('{"id":"landc.half"}'), 311, reason: '缺必填字段必须拒');
    // 不绑死具体字段名：校验顺序会变，绑死了就是给未来的自己埋一条假失败。
    // 要钉的是「走的是字段校验分支，不是解析分支」。
    final msg = rt.lastError()['message'] as String;
    expect(msg.isNotEmpty, true);
    expect(msg, isNot(contains('不是合法 JSON')), reason: '这条应当走 validate 分支: $msg');
    expect(rt.pluginId, isEmpty, reason: '校验没过就不能留下半个 manifest');

    // 失败不能变成「全放行」：仍然只有 core.* 可用
    final env = rt.invoke('relay:fs.read', {'path': 'x'});
    final denied = (env['data'] as Map)['host'] as Map;
    expect((denied['error'] as Map)['code'], 'NO_MANIFEST');
    expect(seen, isEmpty);
  });

  // 这条钉的是「拿不到判据」时的方向。M3 变异（把 NO_RUNTIME 改成 allow:true）
  // 一开始没红 —— 因为测试里运行时总是就绪，那条分支根本走不到。
  // 断言存在但走不到 = 没有断言，所以专门造一次「运行时已释放」。
  test('运行时释放后闸门返回 NO_RUNTIME，方向是拒绝不是放行', () {
    expect(rt.allows('core.ping'), true, reason: '正对照：释放前该放行');
    rt.dispose();
    final r = rt.gate('core.ping');
    expect(r['allow'], false, reason: '没有判据时必须拒绝: $r');
    expect(r['code'], 'NO_RUNTIME');
  });

  // ---------- 安装 ----------
  //
  // 安装这一步的意义：把「手填二进制路径 + 手填 manifest」换成「一个包」。
  // 所以断言的重点不是「解压成功」，是「装完的 id/权限来自包里，且能直接加载」。

  test('从 zip 装完就能加载：id 与权限都来自包里的 manifest', () {
    final root = Directory.systemTemp.createTempSync('xh-install-ok');
    // Windows 上「已 dlopen 的 DLL 删不掉」：先卸载再删，删不掉也不让清理
    // 失败盖住真正的断言结果。
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final zip = _zipPlugin(root);

    final rc = rt.installAndLoad(zip, '${root.path}${Platform.pathSeparator}plugins');
    expect(rc, 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3);

    // id 与版本是包里的，不是手填的
    expect(rt.pluginId['id'], 'landc.demo-echo');
    expect(rt.pluginId['version'], '0.1.2');
    // 权限也是包里的：fs 声明了、clipboard 没声明
    expect(rt.allows('fs.read'), true);
    expect(rt.allows('clipboard.read'), false);

    // 真的能调 —— 装完的二进制是好的，不只是目录里有个文件
    final env = rt.invoke('echo', {'s': '装完就能用'});
    expect(env['ok'], true, reason: '$env');
    expect((env['data'] as Map)['echo']['s'], '装完就能用');
  });

  test('包里缺二进制：安装 312，且没有半装好的目录', () {
    final root = Directory.systemTemp.createTempSync('xh-install-bad');
    addTearDown(() {
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final zip = _zipPlugin(root, withBinary: false);
    final plugins = '${root.path}${Platform.pathSeparator}plugins';

    final r = rt.install(zip, plugins);
    expect(r['ok'], false, reason: '$r');
    expect(r['code'], 312);
    expect((r['message'] as String).isNotEmpty, true);

    final dir = Directory('$plugins${Platform.pathSeparator}landc.demo-echo');
    expect(dir.existsSync(), false, reason: '装失败不许留下安装目录');
  });

  test('装完能列出来、残留能清掉、卸载后列表空', () {
    final root = Directory.systemTemp.createTempSync('xh-life');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final zip = _zipPlugin(root);
    expect(rt.installAndLoad(zip, plugins), 0, reason: '${rt.lastError()}');

    final l = rt.listInstalled(plugins);
    expect(l['ok'], true, reason: '$l');
    final list = l['plugins'] as List;
    expect(list.length, 1, reason: '$list');
    expect(list.single['id'], 'landc.demo-echo');
    expect(list.single['version'], '0.1.2');
    expect(list.single['problem'], isNull, reason: '健康条目不该带 problem');
    expect((list.single['binary'] as String).isNotEmpty, true);

    // 造一个中间目录，cleanResidue 要删掉它但不碰插件
    final residue = Directory('$plugins${Platform.pathSeparator}.tmp-demo-1')..createSync();
    final c = rt.cleanResidue(plugins);
    expect(c['ok'], true, reason: '$c');
    expect((c['removed'] as List).length, 1);
    expect(residue.existsSync(), false);
    expect(rt.listInstalled(plugins)['plugins'], hasLength(1), reason: '插件不该被清残留删掉');

    // 卸载：先放掉 DLL，否则 Windows 上删不掉
    rt.unload();
    final u = rt.uninstall(plugins, 'landc.demo-echo');
    expect(u['ok'], true, reason: '$u');
    expect(rt.listInstalled(plugins)['plugins'], isEmpty);
  });

  test('卸载拒绝穿越 id，且不碰父目录', () {
    final root = Directory.systemTemp.createTempSync('xh-uninstall-bad');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    _zipPlugin(root);
    expect(rt.installAndLoad(_zipPlugin(root), plugins), 0, reason: '${rt.lastError()}');
    rt.unload();

    for (final bad in ['..', '../..', 'landc.demo-echo/..']) {
      final r = rt.uninstall(plugins, bad);
      expect(r['ok'], false, reason: '$bad 该被拒: $r');
      expect(r['code'], 312);
    }
    expect(root.existsSync(), true, reason: '父目录不该被删');
    expect(rt.listInstalled(plugins)['plugins'], hasLength(1), reason: '被拒的卸载不该动到插件');
  });

  test('allows() 与应用实际遭遇一致', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"fs": ["own"], "ui": ["statusBar"]}')), 0);

    expect(rt.allows('fs.read'), true);
    expect(rt.allows('ui.statusBar.show'), true);
    expect(rt.allows('clipboard.read'), false);
    expect(rt.allows('ui.panel.create'), false);
    // 闸门与 dispatch 用的是同一个函数，所以这两个结论必然一致
    expect(rt.gate('clipboard.read')['code'], 'PERMISSION_DENIED');
    expect(rt.pluginId['id'], 'landc.demo-echo');
  });
}
