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

import 'dart:convert';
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
String _zipPlugin(Directory dir,
    {bool withBinary = true,
    String id = 'landc.demo-echo',
    String version = '0.1.2',
    String permsJson = '{"fs": ["own"], "ui": ["statusBar"]}',
    Map<String, String>? deps}) {
  final ver = Process.runSync('python', ['--version']);
  if (ver.exitCode != 0) {
    fail('这条测试需要 python 来打包：${ver.stderr}');
  }
  // 文件名带 id：一个用例里要装两个插件时，共用 plugin.zip 会互相覆盖，
  // 而第二个「装到的」其实是第一个包 —— 看起来完全正常。
  final zip = '${dir.path}${Platform.pathSeparator}$id.zip';
  final bin = _debugLib('minimal_plugin.dll');
  final binName = Platform.isWindows ? 'minimal_plugin.dll' : 'libminimal_plugin.so';
  final script = r'''
import zipfile, json, sys
zp, binpath, binname, platform, with_bin, perms_json, pid, pver, deps_json = sys.argv[1:10]
m = {
  "id": pid,
  "name": pid,
  "version": pver,
  "platforms": [platform],
  "entry": binname,
  "binary": {platform: binname},
  "permissions": json.loads(perms_json),
}
if deps_json:
    m["dependencies"] = json.loads(deps_json)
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
    permsJson,
    id,
    version,
    deps == null ? '' : jsonEncode(deps),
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
  var handlerThrows = false;

  setUpAll(() {
    coreLib = DynamicLibrary.open(_debugLib('xianhost_core.dll'));
  });

  setUp(() {
    seen = [];
    hostCallCount = 0;
    hostDeniedCount = 0;
    handlerValue = {'pong': true, 'host': 'dart'};
    handlerThrows = false;
    rt = HostRuntime.create(
      library: coreLib,
      onHostCall: (method, params) {
        seen.add((method, params));
        if (handlerThrows) throw StateError('handler 自己炸了');
        return handlerValue;
      },
    );
  });

  tearDown(() => rt.dispose());

  test('导出面十九个符号都在（少一个会在加载期就炸）', () {
    final b = CoreBinding(coreLib);
    expect(b.runtimeNew, isNotNull);
    expect(CoreBinding.expectedSymbols.length, 19);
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
    // 用 `clipboard` 而不是 `ping`：`core.*` 现在由**核心**回答（D091），
    // 根本到不了 Dart 壳 —— 拿它验「反向通道通不通」会验成「核心答了」。
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    expect(env['ok'], true, reason: '$env');

    // 宿主侧确实被调到了，且看到的是插件传来的方法名与参数
    expect(hostCallCount, 1);
    expect(seen.single.$1, 'clipboard.copy');
    expect((seen.single.$2 as Map)['text'], 'x');

    // 插件把宿主的答复原样塞进了信封 —— host:'dart' 只可能来自这里，
    // Rust 核心不知道这个字符串。
    final host = (env['data'] as Map)['host'] as Map;
    // 运行时把 handler 的平铺返回值包成信封（`_asEnvelope`），所以业务字段
    // 在 `data` 下面 —— 与桌面宿主同一个形状。
    final data = host['data'] as Map;
    expect(data['pong'], true);
    expect(data['host'], 'dart');
  });

  // ---------- 回复形状 ----------
  //
  // 同一个 `host_call`，两端给插件的形状必须一致：桌面宿主永远回
  // `{ok,data}` / `{ok,error}`。Dart 侧原来把 handler 的返回值**原样**写回，
  // handler 回平铺对象，插件在手机上就和桌面上看到两种形状。

  test('handler 回平铺对象时，插件收到的是信封（不是平铺）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    handlerValue = {'pong': true, 'host': 'dart'}; // 故意不带 ok
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['ok'], true, reason: '平铺对象该被包成信封: $host');
    expect((host['data'] as Map)['pong'], true);
  });

  test('handler 自己回信封时原样透传（不双重包装）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    handlerValue = {
      'ok': false,
      'error': {'code': 'SOMETHING', 'message': '宿主自己判的'},
    };
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['ok'], false, reason: '被包了两层就会变成 ok=true: $host');
    expect((host['error'] as Map)['code'], 'SOMETHING');
  });

  test('handler 抛异常时给插件 HOST_ERROR 信封，而不是把异常穿出去', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    handlerThrows = true;
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    // 插件这边不能崩：外层还是它自己的信封
    expect(env['ok'], true, reason: '插件方法本身没失败: $env');
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['ok'], false, reason: '$host');
    expect((host['error'] as Map)['code'], 'HOST_ERROR');
    expect('${(host['error'] as Map)['message']}', contains('handler 自己炸了'));
  });

  test('core.* 由核心回答，Dart 壳根本没被调到', () {
    // 这条钉的是 D091 修的那个洞：`core.*` 不需要声明权限，于是**过得了闸门**，
    // 但桌面壳的分派里原来没有 core 这一支 —— 过闸门之后落到 UNKNOWN_NS。
    // 「不需要权限」不等于「有人实现」。
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    final env = rt.invoke('ping'); // 插件内部调 core.ping
    final host = (env['data'] as Map)['host'] as Map;
    expect(host['ok'], true, reason: '插件拿到的不是成功: $host');
    expect(host['data']?['pong'], true);
    expect(host['data']?['host'], 'flutter', reason: '宿主标识该由核心带出来');
    // 正对照：同一次加载里，clipboard 仍然要麻烦 Dart（否则上面那条
    // 「没到 Dart」也可能是因为整条反向通道坏了）
    expect(hostCallCount, 0, reason: 'core.ping 不该走到 Dart 壳');
  });

  test('宿主自定义返回值会到插件手里（换一个值，结果跟着变）', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    handlerValue = {'pong': false, 'host': 'dart', 'extra': 7};
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    final host = (env['data'] as Map)['host'] as Map;
    final data = host['data'] as Map;
    expect(data['pong'], false);
    expect(data['extra'], 7);
  });

  // 上一条只覆盖了 ASCII：`{'pong':true}` 的 UTF-16 长度恰好等于 UTF-8 字节数，
  // 所以「用 String.length 当字节数」的错误写法也能过。这条专门喂中文，
  // 把 `_writeJson` 的字节数计算单独钉住。
  test('宿主回复含中文时按 UTF-8 字节数写回', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);
    handlerValue = {'pong': true, 'msg': '宿主返回的中文'};
    final env = rt.invoke('relay:clipboard.copy', {'text': 'x'});
    expect(env['ok'], true, reason: '$env');
    final host = (env['data'] as Map)['host'] as Map;
    expect((host['data'] as Map)['msg'], '宿主返回的中文');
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

    // 正对照：同一个插件的 ping 仍然通（只读方法不需要声明）。
    // 注意它现在由**核心**回答，所以 `seen` 里不该有东西。
    final ping = rt.invoke('ping');
    // 核心回的是**信封**（`{ok,data}`），而测试里那个 Dart handler 回的是
    // 平铺的对象 —— 两种形状并存正是 D086 想消掉的东西，这里先按实际取。
    final pong = ((ping['data'] as Map)['host'] as Map)['data'] as Map;
    expect(pong['pong'], true);
    expect(seen, isEmpty, reason: 'core.ping 由核心回答，不该走 Dart');

    // 反向：同一个插件改调 fs.read，闸门在 handler 之前就拦住
    final env = rt.invoke('relay:fs.read', {'path': '/etc/passwd'});
    final denied = (env['data'] as Map)['host'] as Map;
    expect(denied['ok'], false, reason: '$denied');
    expect((denied['error'] as Map)['code'], 'NO_MANIFEST');
    expect(denied.toString(), contains('manifest'));

    // 关键：应用层一次都没被调到 —— 拒绝必须发生在 handler 之前，
    // 否则 handler 里可能已经读了文件才被拒。
    // 而且 `hostDeniedCount` 是 0：闸门在**核心里**（host_call 转发的第一层），
    // Dart 的 `_dispatchHostCall` 根本没进去。比原来更强的断言。
    expect(seen, isEmpty, reason: 'fs.read 不该走到应用 handler: $seen');
    expect(hostDeniedCount, 0, reason: '拒绝该发生在核心里，不是 Dart 那层');
  });

  // 这里用 `clipboard` 而不是 `fs`：`fs` 现在由**核心**实现（`host_core::hostcall`），
  // 根本不会走到应用层 —— 用 `fs` 验「参数原样到应用层」会验成「核心自己处理了」。
  // clipboard 仍然是注入的，正好用来验「闸门放行 + 参数原样送达」。
  test('声明了 clipboard.own 后同一个调用变成放行，且参数原样到应用层', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0, reason: '${rt.lastError()}');

    final env = rt.invoke('relay:clipboard.copy', {'text': '你好'});
    final got = (env['data'] as Map)['host'] as Map;
    expect((got['data'] as Map)['pong'], true, reason: '声明过就该放行: $got');

    expect(seen.single.$1, 'clipboard.copy');
    expect((seen.single.$2 as Map)['text'], '你好');
    expect(hostDeniedCount, 0);
  });

  test('声明之外的命名空间仍然拒，且理由里带声明列表', () {
    expect(rt.load(_debugLib('minimal_plugin.dll')), 0);
    expect(rt.setManifest(_manifest('{"clipboard": ["own"]}')), 0);

    final env = rt.invoke('relay:db.query', {});
    final denied = (env['data'] as Map)['host'] as Map;
    expect(denied['ok'], false);
    expect((denied['error'] as Map)['code'], 'PERMISSION_DENIED');
    expect(denied.toString(), contains('permissions.db'));
    expect(seen, isEmpty);

    // 同一份 manifest 下 clipboard 仍然是通的（不是整体变成拒绝）
    rt.invoke('relay:clipboard.read', {});
    expect(seen.single.$1, 'clipboard.read');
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
    final plugins = '${root.path}${Platform.pathSeparator}plugins';

    // 首次安装不许直接加载：这份权限用户还没看过，宿主不能替他说同意。
    expect(rt.installAndLoad(zip, plugins), HostRuntime.codeNotGranted);
    expect(rt.abi, 0, reason: '拒绝授权时不该已经加载');

    final ins = rt.install(zip, plugins);
    expect(ins['ok'], true, reason: '$ins');
    final g = rt.grant(plugins, ins['id'] as String, allow: true);
    expect(g['ok'], true, reason: '$g');

    final rc = rt.installAndLoad(zip, plugins);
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

  test('覆盖安装不动插件数据（dataDir 与安装目录分开）', () {
    final root = Directory.systemTemp.createTempSync('xh-datadir');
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
    final ins = rt.install(zip, plugins);
    expect(ins['ok'], true, reason: '$ins');
    final dataDir = ins['dataDir'] as String;
    expect(dataDir, isNotEmpty, reason: 'ABI 必须回 dataDir —— 只回 dir 的话调用方只能猜');
    expect(dataDir, isNot(ins['dir']), reason: '数据目录不能等于安装目录（换版本会连数据一起删）');

    final marker = File('$dataDir${Platform.pathSeparator}state.json');
    marker.createSync(recursive: true);
    marker.writeAsStringSync('{"n":1}');

    // 覆盖安装（同 id、同版本也是「换一次目录」）
    final again = rt.install(zip, plugins);
    expect(again['ok'], true, reason: '$again');
    expect(marker.existsSync(), true, reason: '覆盖安装把插件数据删了');
    expect(marker.readAsStringSync(), '{"n":1}');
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
    final ins = rt.install(zip, plugins);
    expect(ins['ok'], true, reason: '$ins');
    rt.grant(plugins, ins['id'] as String, allow: true);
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
    final ins = rt.install(_zipPlugin(root), plugins);
    expect(ins['ok'], true, reason: '$ins');
    rt.grant(plugins, ins['id'] as String, allow: true);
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

  // ---------- 用户授权 ----------
  //
  // 这一组要钉住的是：手机上「权限」不能是「manifest 写了什么就信什么」。
  // 判定全在 Rust 的 host-core::grant（与桌面同一个函数），这里验的是
  // —— 状态能读出来、决定能写进去、写进去之后加载才放行、升级改权限会重问。

  test('授权：首次是 needed，且列出全量声明；同意后才放行', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-ok');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    expect(ins['ok'], true, reason: '$ins');
    final id = ins['id'] as String;

    final c1 = rt.consent(plugins, id);
    expect(c1['ok'], true, reason: '$c1');
    expect(c1['state'], 'needed');
    // 首次询问要展示全量声明 —— 空列表等于「什么都没告诉用户就问他同不同意」
    expect((c1['added'] as List), contains('fs:own'));

    // 同意之前不能加载
    expect(rt.installAndLoad(_zipPlugin(root), plugins), HostRuntime.codeNotGranted);

    final g = rt.grant(plugins, id, allow: true);
    expect(g['ok'], true, reason: '$g');
    expect(g['state'], 'granted');
    expect((g['fingerprint'] as String).length, 16, reason: '指纹格式是落盘契约');

    expect(rt.consent(plugins, id)['state'], 'granted');
    expect(rt.installAndLoad(_zipPlugin(root), plugins), 0, reason: '${rt.lastError()}');
  });

  test('授权：拒绝之后不加载，也不重复问', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-deny');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: false)['state'], 'denied');

    final c = rt.consent(plugins, id);
    expect(c['state'], 'denied');
    expect(c['decidedAtUnix'], greaterThan(0), reason: '拒绝也要留时间点，否则审计不上');
    expect(rt.installAndLoad(_zipPlugin(root), plugins), HostRuntime.codeNotGranted);
  });

  test('撤销授权会把已加载的实例放掉（不靠调用方记得 unload）', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-revoke-live');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    expect(ins['ok'], true, reason: '$ins');
    final id = ins['id'] as String;

    expect(rt.grant(plugins, id, allow: true)['state'], 'granted');
    expect(rt.installAndLoad(_zipPlugin(root), plugins), 0, reason: '${rt.lastError()}');

    // 前提：确实加载了、确实调得动。没有这两条，下面的「被拒」
    // 也可能是它从来没跑起来过 —— 那种绿是假的。
    expect(rt.abi, 3);
    expect(rt.invoke('echo', {'message': 'before'})['ok'], true);

    // 撤销：**只调 grant，故意不手动 unload()**（界面也不再手动调了）。
    final g = rt.grant(plugins, id, allow: false);
    expect(g['ok'], true, reason: '$g');
    expect(g['state'], 'denied');
    // 用 abi 判「实例还在不在」：`pluginId` 读的是 manifest，`unload()` 之后
    // 它照样报这个 id —— 拿它当「已加载」会把没装看成装着。
    expect(rt.abi, 0, reason: '撤销后内存里不该还留着这份实例');

    final after = rt.invoke('echo', {'message': 'after'});
    expect(after['ok'], false,
        reason: '记录说已拒绝，却还能调 —— 界面显示撤销了，事实是它还在跑: $after');

    // 正对照：重新同意后又跑得起来。少了这条，「被拒」也可能是插件坏了。
    expect(rt.grant(plugins, id, allow: true)['state'], 'granted');
    expect(rt.loadInstalled(plugins, id), 0, reason: '${rt.lastError()}');
    expect(rt.invoke('echo', {'message': 'again'})['ok'], true);
  });

  test('撤销授权不会顺手杀掉别的插件', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-revoke-other');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    final id = ins['id'] as String;

    expect(rt.grant(plugins, id, allow: true)['state'], 'granted');
    expect(rt.installAndLoad(_zipPlugin(root), plugins), 0, reason: '${rt.lastError()}');

    // 对一个**根本没装**的 id 说不：已加载的那个不能被牵连。
    // 这条防的是「撤销谁都是 unload() 一下」那种写法 —— 运行时一次只装一个插件，
    // 无脑 unload 会把当前这个也停掉，而调用方只会觉得「撤销别的插件，这个坏了」。
    final other = rt.grant(plugins, 'landc.not-installed', allow: false);
    expect(other['ok'], false, reason: '不存在的插件不该被写进记录: $other');
    expect(rt.abi, 3, reason: '撤销别的插件把当前这个停掉了');
    expect(rt.invoke('echo', {'message': 'still'})['ok'], true);
  });

  test('授权：升级改了权限就重新变 needed，并指出新增项', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-upgrade');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['state'], 'granted');

    // 模拟一次「发了新版本、悄悄加了权限」：只改磁盘上的 manifest
    final mp = File('$plugins${Platform.pathSeparator}$id${Platform.pathSeparator}manifest.json');
    final m = _manifest('{"fs": ["own", "write"], "ui": ["statusBar"]}');
    mp.writeAsStringSync(m);

    final c = rt.consent(plugins, id);
    expect(c['state'], 'needed', reason: '权限变宽必须重问: $c');
    expect((c['added'] as List), contains('fs:write'));
    expect((c['added'] as List), isNot(contains('fs:own')), reason: '只说新增的，原有权重要滤掉');
    // 拿「新版本、多了 fs:write」的包去装并加载：必须停在 313。
    // 注意不能用原包 —— 原包会把磁盘上的 manifest 改回旧权限，
    // 旧权限的指纹对得上，测试就变成了在验一个不存在的场景。
    final widened = _zipPlugin(root,
        permsJson: '{"fs": ["own", "write"], "ui": ["statusBar"]}');
    expect(rt.installAndLoad(widened, plugins), HostRuntime.codeNotGranted,
        reason: '权限变宽后不能凭旧授权加载');
  });

  test('授权：坏记录文件当作没问过，且把原因报出来', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-bad');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    final id = ins['id'] as String;
    rt.grant(plugins, id, allow: true);

    File('$plugins${Platform.pathSeparator}grants.json').writeAsStringSync('{ 坏掉了');
    expect(rt.consent(plugins, id)['state'], 'needed', reason: '坏文件不能等于已授权');

    final all = rt.grants(plugins);
    expect(all['ok'], true, reason: '$all');
    expect(all['grants'], isEmpty);
    expect(all['loadError'], isNotNull, reason: '要能解释为什么又要问一遍');
  });

  test('授权：grants() 列得出来，卸载后记录跟着消失', () {
    final root = Directory.systemTemp.createTempSync('xh-grant-list');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    final id = ins['id'] as String;
    rt.grant(plugins, id, allow: true);

    final all = rt.grants(plugins);
    final list = all['grants'] as List;
    expect(list, hasLength(1), reason: '$all');
    expect(list.single['pluginId'], id);
    expect(list.single['granted'], true);
    expect((list.single['declared'] as Map)['fs'], contains('own'));

    rt.unload();
    expect(rt.uninstall(plugins, id)['ok'], true);
    expect(rt.grants(plugins)['grants'], isEmpty, reason: '插件不在了，授权不该留着');
  });

  // ---------- 依赖保护 ----------
  //
  // 判据在 host-core::install（桌面走同一个函数），这里验的是「移动端
  // 拿得到 314、拿得到依赖者名字、并且默认那条路真的不动磁盘」。

  test('卸载：有插件依赖它时拒绝（314），强制卸载才删得掉', () {
    final root = Directory.systemTemp.createTempSync('xh-deps');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    expect(ins['ok'], true, reason: '$ins');
    final id = ins['id'] as String;

    // 造一个依赖者：只声明依赖，别的一概不需要（判据只看 dependencies）
    final consumer = Directory('$plugins${Platform.pathSeparator}landc.consumer')
      ..createSync(recursive: true);
    File('${consumer.path}${Platform.pathSeparator}manifest.json').writeAsStringSync(
        '{"id":"landc.consumer","name":"Consumer","version":"1.0.0",'
        '"dependencies":{"$id":">=0.1.2"}}');

    final r = rt.uninstall(plugins, id);
    expect(r['ok'], false, reason: '有依赖者不能静默删掉: $r');
    expect(r['code'], 314, reason: '要与「包坏了」分开，用户才知道去处理依赖');
    expect('${r['message']}', contains('landc.consumer'), reason: '得说清是谁依赖: $r');
    expect(Directory('$plugins${Platform.pathSeparator}$id').existsSync(), true,
        reason: '拒绝时不能已经删了');

    final f = rt.uninstallForce(plugins, id);
    expect(f['ok'], true, reason: '$f');
    expect(Directory('$plugins${Platform.pathSeparator}$id').existsSync(), false);
    expect(Directory(consumer.path).existsSync(), true, reason: '不该顺手删依赖者');
  });

  // ---------- 卸载正在跑的那个 ----------
  //
  // 两件事必须同时成立：①删得掉（Windows 上 DLL 被映射时删不掉，得先停实例）；
  // ②被拒的卸载不能有副作用（314 是「不许删」，不是「删不动」，插件还得在跑）。
  // 这两条方向相反，所以分成两个用例 —— 一个用例里验两件事，红的时候说不清是哪件。

  test('卸载正在跑的那个：实例先停，目录才删得掉', () {
    final root = Directory.systemTemp.createTempSync('xh-unload-del');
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
    final ins = rt.install(zip, plugins);
    expect(ins['ok'], true, reason: '$ins');
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['ok'], true);
    expect(rt.installAndLoad(zip, plugins), 0, reason: '${rt.lastError()}');

    // 前提：它真的在跑。没有这一条，「卸载成功」也可能只是卸了个没起来的。
    expect(rt.abi, 3);
    expect(rt.invoke('echo', {'s': 'before'})['ok'], true);

    final r = rt.uninstall(plugins, id);
    expect(r['ok'], true,
        reason: '已加载的插件也要卸得掉（DLL 还映射着时删不动，必须先停）: $r');
    expect(rt.abi, 0, reason: '卸完不该还留一个实例在响应 invoke');
    expect(
      Directory('$plugins${Platform.pathSeparator}$id').existsSync(),
      false,
      reason: '报告成功但目录还在',
    );
    final listed = rt.listInstalled(plugins);
    final ids = ((listed['plugins'] as List?) ?? [])
        .map((p) => (p as Map)['id'])
        .toList();
    expect(ids, isNot(contains(id)), reason: '卸载后还在列表里: $ids');
  });

  test('被依赖的插件正在跑：卸载被拒，但插件不能被顺手停掉', () {
    final root = Directory.systemTemp.createTempSync('xh-reject-keep');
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
    final ins = rt.install(zip, plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['ok'], true);
    expect(rt.installAndLoad(zip, plugins), 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3);

    // 依赖者只需一个目录 + manifest：判据只看 dependencies
    final consumer = Directory('$plugins${Platform.pathSeparator}landc.consumer')
      ..createSync(recursive: true);
    File('${consumer.path}${Platform.pathSeparator}manifest.json').writeAsStringSync(
        '{"id":"landc.consumer","name":"Consumer","version":"1.0.0",'
        '"dependencies":{"$id":">=0.1.2"}}');

    final r = rt.uninstall(plugins, id);
    expect(r['ok'], false, reason: '$r');
    expect(r['code'], 314);
    expect(rt.abi, 3,
        reason: '被拒的卸载把正在跑的插件停了 —— 用户只是点了个不能点的按钮');
    expect(rt.invoke('echo', {'s': 'still'})['ok'], true,
        reason: '实例还得真能响应，不只是 abi 字段没清');
  });

  // 这条钉的是「**升级一个正在跑的插件不会失败**」，不是「跑的是新二进制」。
  // 两者的区别很重要：夹具只有一份二进制，版本差异只写在 manifest 里，而
  // `pluginId` 读的就是 rt.manifest（`setManifest` 写的），所以
  // `expect(pluginId['version'], '0.1.3')` 只能证明 manifest 换了，
  // 证明不了 dlopen 的是新文件 —— 这一点先在别的用例上栽过一次（见 D084）。
  // 真正会被这条拦下的是：把「挪开旧目录」改成「先删旧目录」——
  // Windows 上删不掉映射中的 DLL，升级就会直接失败。
  test('升级正在跑的那个：装得进去，装完还能调', () {
    final root = Directory.systemTemp.createTempSync('xh-upgrade-live');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final v1 = _zipPlugin(root, version: '0.1.2');
    final ins = rt.install(v1, plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['ok'], true);
    expect(rt.installAndLoad(v1, plugins), 0, reason: '${rt.lastError()}');
    expect(rt.pluginId['version'], '0.1.2');

    // 同 id、新版本：覆盖安装发生在**它正跑着**的时候
    final v2 = _zipPlugin(root, version: '0.1.3');
    final rc = rt.installAndLoad(v2, plugins);
    expect(rc, 0, reason: '升级正在跑的插件失败: ${rt.lastError()}');
    // manifest 层面的版本确实换了（详情页显示的就是它）——但它**不**能证明
    // 跑的是新文件，理由见上面那段注释。
    expect(rt.pluginId['version'], '0.1.3');
    expect(rt.abi, 3, reason: '升级完实例没了？');
    expect(rt.invoke('echo', {'s': 'v2'})['ok'], true,
        reason: '升级完调不动了 —— 那用户看到的就是「升完就坏」');
  });

  // ---------- fs 落在核心里 ----------
  //
  // 这一段以前在移动端是空的：插件调 `fs.write` 会一路落到 Dart 壳，
  // 拿到 `NOT_IMPLEMENTED` —— 声明了 `permissions.fs` 却什么也做不了。
  // 现在 `fs` 在 `host_core::hostcall`（桌面与手机同一份），核心里那层转发
  // 先过闸门再分派。下面的断言都是「插件视角」：只调 relay，不碰内部 API。

  test('fs 在核心里：relay:fs.write 真的写进 .data，越界与非声明都被拒', () {
    final root = Directory.systemTemp.createTempSync('xh-fs');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    // 只声明 write：read 必须被拦，这样同一条用例能验闸门的两个方向
    final zip = _zipPlugin(root, permsJson: '{"fs": ["write"]}');
    final ins = rt.install(zip, plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['ok'], true);
    expect(rt.installAndLoad(zip, plugins), 0, reason: '${rt.lastError()}');

    Map<String, Object?> host(Map<String, Object?> env) =>
        ((env['data'] as Map)['host'] as Map).cast<String, Object?>();
    Map<String, Object?> innerErr(Map<String, Object?> env) =>
        (host(env)['error'] as Map).cast<String, Object?>();

    final w = rt.invoke('relay:fs.write', {'path': 'note.txt', 'text': '你好'});
    expect(host(w)['ok'], true, reason: '核心里该有 fs.write 了: $w');
    final dataDir = ins['dataDir'] as String;
    final f = File('$dataDir${Platform.pathSeparator}note.txt');
    expect(f.existsSync(), true, reason: '报告成功但文件不在 $dataDir');
    expect(f.readAsStringSync(), '你好');

    // 拒绝方向：只声明了 write
    final r = rt.invoke('relay:fs.read', {'path': 'note.txt'});
    expect(host(r)['ok'], false, reason: '没声明 read 却放行了: $r');
    expect(innerErr(r)['code'], 'PERMISSION_DENIED');

    // 沙箱：`..` 一律拒（这条判据在 host-core，两端共用）
    final esc = rt.invoke('relay:fs.write', {'path': '../escaped.txt', 'text': 'x'});
    expect(host(esc)['ok'], false, reason: '越界写放行了: $esc');
    expect(innerErr(esc)['code'], 'PATH_FORBIDDEN');
    expect(File('${root.path}${Platform.pathSeparator}escaped.txt').existsSync(), false,
        reason: '拒绝之前已经把文件写出去了');
  });

  test('kv 在核心里：relay:kv.set 后拿得到，且落盘到 .data/<id>/kv.json', () {
    final root = Directory.systemTemp.createTempSync('xh-kv');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final zip = _zipPlugin(root, permsJson: '{"kv": ["own"]}');
    final ins = rt.install(zip, plugins);
    final id = ins['id'] as String;
    expect(rt.grant(plugins, id, allow: true)['ok'], true);
    expect(rt.installAndLoad(zip, plugins), 0, reason: '${rt.lastError()}');

    Map<String, Object?> host(Map<String, Object?> env) =>
        ((env['data'] as Map)['host'] as Map).cast<String, Object?>();

    final w = rt.invoke('relay:kv.set', {'key': 'theme', 'value': 'dark'});
    expect(host(w)['ok'], true, reason: '核心里该有 kv.set 了: $w');

    final r = rt.invoke('relay:kv.get', {'key': 'theme'});
    final got = (host(r)['data'] as Map)['value'];
    expect(got, 'dark', reason: '存了却读不出来: $r');

    // 落盘：不是活在内存里（换宿主/重启要还在）
    final kvFile = File('${ins['dataDir']}${Platform.pathSeparator}kv.json');
    expect(kvFile.existsSync(), true, reason: 'kv 没落盘');
    expect(kvFile.readAsStringSync(), contains('dark'));

    // 没存过的键：null，而不是报错（插件第一次读配置就是这个形状）
    final miss = rt.invoke('relay:kv.get', {'key': 'nope'});
    expect(host(miss)['ok'], true);
    expect((host(miss)['data'] as Map)['value'], isNull);
  });

  // ---------- 重启后重新打开 ----------
  //
  // 移动端原来只有「装 + 立刻加载」：应用一重启，插件还在磁盘上，却没有任何
  // 入口能把它打开 —— 用户只能再挑一次 zip。这一组钉住那个入口，
  // 以及「授权没同意就装载不进来」这条判据在 Rust 侧（不是 Dart 侧）。

  test('重启后能重新打开已装插件（loadInstalled 只认 granted）', () {
    final root = Directory.systemTemp.createTempSync('xh-reload');
    final plugins = '${root.path}${Platform.pathSeparator}plugins';
    addTearDown(() {
      try {
        rt.unload();
      } catch (_) {}
      try {
        root.deleteSync(recursive: true);
      } catch (_) {}
    });
    final ins = rt.install(_zipPlugin(root), plugins);
    expect(ins['ok'], true, reason: '$ins');
    final id = ins['id'] as String;

    // 没授权：装载不许进来，而且不能先 dlopen 再报错
    expect(rt.loadInstalled(plugins, id), HostRuntime.codeNotGranted);
    expect(rt.abi, 0, reason: '被拒时不该已经加载');

    rt.grant(plugins, id, allow: true);
    expect(rt.loadInstalled(plugins, id), 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3);

    // 模拟一次重启：卸掉内存里的那份，磁盘上的一个字节都不动
    rt.unload();
    expect(rt.abi, 0);
    expect(rt.loadInstalled(plugins, id), 0, reason: '${rt.lastError()}');
    expect(rt.abi, 3);

    // 不存在的 id 是 312，不是「装作成功」
    expect(rt.loadInstalled(plugins, 'landc.nope'), 312);
  });
}
