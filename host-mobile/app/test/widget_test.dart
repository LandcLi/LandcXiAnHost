// 壳的 widget 测试：不碰 .dll / .so / Android —— 用 [FakeHostBackend] 注入
// 假后端，验界面流程（空态、安装确认、授权/撤销、314 卸载、设置页）与
// demoHostCall 的契约。真正的端到端在 host-mobile/runtime/test 与真机上。
// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';
import 'package:xianhost_mobile/host_backend.dart';
import 'package:xianhost_mobile/host_controller.dart';
import 'package:xianhost_mobile/main.dart';
import 'package:xianhost_mobile/permissions.dart';

/// 假后端：所有判定结果都可以按测试需要摆好；它只记录调用，不做真实判定。
class FakeHostBackend implements HostBackend {
  bool _open = false;

  /// listInstalled 失败次数（>0 时每次调用返回失败并减一）。
  int failListCount = 0;

  List<Map<String, Object?>> installed = [];
  Map<String, Map<String, Object?>> consentState = {};
  Map<String, Object?> installResult = const {'ok': true};
  String? installDir;
  int loadRc = 0;
  Map<String, Object?>? grantsResponse;
  Map<String, Object?> cleanResult = const {'ok': true, 'removed': []};
  Set<String> dependentsOn = {};
  final List<String> calls = [];

  @override
  bool get isOpen => _open;

  @override
  Future<void> open() async {
    calls.add('open');
    _open = true;
  }

  @override
  void dispose() {
    calls.add('dispose');
    _open = false;
  }

  @override
  Map<String, Object?> listInstalled(String pluginsRoot) {
    if (!_open) return const {'ok': false, 'code': 1, 'message': '未打开'};
    if (failListCount > 0) {
      failListCount--;
      return const {'ok': false, 'code': 500, 'message': '假的核心故障'};
    }
    return {'ok': true, 'plugins': installed};
  }

  @override
  Map<String, Object?> install(String zipPath, String pluginsRoot) {
    calls.add('install:$zipPath');
    final r = installResult;
    if (r['ok'] == true) {
      installed.add({
        'id': r['id'],
        'version': r['version'],
        'dir': installDir ?? '',
        'binary': 'lib/x.so',
      });
      consentState['${r['id']}'] = {
        'ok': true,
        'state': 'needed',
        'pluginId': r['id'],
        'version': r['version'],
        'added': const <String>[],
        'removed': const <String>[],
      };
    }
    return r;
  }

  @override
  Map<String, Object?> consent(String pluginsRoot, String id) {
    final s = consentState[id];
    if (s == null) {
      return {'ok': false, 'code': 404, 'message': '没有 $id'};
    }
    return s;
  }

  @override
  Map<String, Object?> grant(String pluginsRoot, String id, {required bool allow}) {
    calls.add('grant:$id:$allow');
    consentState[id] = {
      ...consentState[id] ?? const <String, Object?>{},
      'ok': true,
      'state': allow ? 'granted' : 'denied',
    };
    // 与 Rust 运行时同语义：拒绝/撤销授权会停掉已加载的那一个实例。
    if (!allow && _loadedId == id) _loadedId = null;
    return {'ok': true, 'state': allow ? 'granted' : 'denied', 'pluginId': id};
  }

  @override
  int loadInstalled(String pluginsRoot, String id) {
    calls.add('load:$id');
    if (loadRc != 0) return loadRc;
    if (consentState[id]?['state'] != 'granted') return 313;
    _loadedId = id;
    return 0;
  }

  String? _loadedId;

  @override
  Map<String, Object?> uninstall(String pluginsRoot, String id, {bool force = false}) {
    calls.add('uninstall:$id:force=$force');
    if (!force && dependentsOn.contains(id)) {
      return {'ok': false, 'code': 314, 'message': '有插件依赖 $id'};
    }
    installed.removeWhere((p) => p['id'] == id);
    consentState.remove(id);
    if (_loadedId == id) _loadedId = null;
    return const {'ok': true};
  }

  @override
  Map<String, Object?> cleanResidue(String pluginsRoot) => cleanResult;

  @override
  Map<String, Object?> grants(String pluginsRoot) {
    if (grantsResponse != null) return grantsResponse!;
    final list = <Map<String, Object?>>[];
    consentState.forEach((id, m) {
      final st = m['state'];
      if (st == 'granted' || st == 'denied') {
        list.add({
          'pluginId': id,
          'version': m['version'] ?? '0.1.0',
          'granted': st == 'granted',
          'fingerprint': 'fp',
          'decidedAtUnix': m['decidedAtUnix'] ?? 1766400000,
          'declared': const <String>[],
        });
      }
    });
    return {'ok': true, 'grants': list};
  }

  @override
  Map<String, Object?> invoke(String method, [Object? params]) =>
      {'ok': false, 'error': {'code': 'NOT_IMPLEMENTED', 'message': method}};

  @override
  Map<String, Object?> lastError() => {'code': 'E_FAKE', 'message': '假错误'};

  @override
  int get abi => _loadedId == null ? 0 : 1;

  @override
  Map<String, Object?> get pluginId => {'id': _loadedId ?? ''};
}

late Directory tmpRoot;

String makePluginDir(
  String id, {
  Map<String, Object?>? manifest,
  bool webui = false,
}) {
  final dir = Directory('${tmpRoot.path}/$id')..createSync(recursive: true);
  if (manifest != null) {
    File('${dir.path}/manifest.json').writeAsStringSync(jsonEncode(manifest));
  }
  if (webui) {
    final w = Directory('${dir.path}/webui')..createSync();
    File('${w.path}/index.html').writeAsStringSync('<html></html>');
  }
  return dir.path;
}

Map<String, Object?> manifestOf(
  String id, {
  String name = '演示插件',
  String description = '演示用插件',
  Map<String, Object?>? permissions,
}) =>
    {
      'id': id,
      'name': name,
      'version': '0.1.0',
      'description': description,
      'permissions': ?permissions,
    };

FakeHostBackend backendWithPlugin(
  String id, {
  String version = '0.1.0',
  String state = 'needed',
  Map<String, Object?>? manifest,
  bool webui = true,
}) {
  final m = manifest ?? manifestOf(id);
  final dir = makePluginDir(id, manifest: m, webui: webui);
  final b = FakeHostBackend();
  b.installed.add({'id': id, 'version': version, 'dir': dir, 'binary': 'lib/x.so'});
  b.consentState[id] = {
    'ok': true,
    'state': state,
    'pluginId': id,
    'version': version,
    'added': const <String>[],
    'removed': const <String>[],
  };
  return b;
}

Future<HostController> pumpApp(
  WidgetTester tester,
  FakeHostBackend backend, {
  String? pickedZip,
  Future<String?> Function()? pick,
}) async {
  tester.view.physicalSize = const Size(1200, 2400);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final c = HostController(
    backend: backend,
    pluginsRoot: '${tmpRoot.path}/plugins',
    pickZip: pick ?? () async => pickedZip,
  );
  addTearDown(c.dispose);
  await tester.pumpWidget(XiAnHostApp(controller: c));
  await tester.pumpAndSettle();
  return c;
}

Future<void> openSettings(WidgetTester tester) async {
  await tester.tap(find.descendant(
    of: find.byType(NavigationBar),
    matching: find.text('设置'),
  ));
  await tester.pumpAndSettle();
}

void main() {
  setUp(() {
    tmpRoot = Directory.systemTemp.createTempSync('xianhost_widget_test_');
  });

  tearDown(() {
    try {
      if (tmpRoot.existsSync()) tmpRoot.deleteSync(recursive: true);
    } catch (_) {
      // 清理失败不影响断言结果
    }
  });

  // ---- 空态 / 设置页基础 ----
  testWidgets('空态：没有插件时展示引导，设置页可清理残留', (tester) async {
    final b = FakeHostBackend();
    await pumpApp(tester, b);

    expect(find.text('还没有安装插件'), findsOneWidget);
    expect(find.text('安装插件包'), findsOneWidget);

    await openSettings(tester);
    expect(find.text('插件目录'), findsOneWidget);
    expect(find.text('还没有授权记录。'), findsOneWidget);
    expect(find.text('核心已打开，当前没有插件在运行'), findsOneWidget);

    await tester.tap(find.text('清理安装残留'));
    await tester.pumpAndSettle();
    expect(find.text('没有需要清理的残留。'), findsOneWidget);
  });

  testWidgets('清理残留 N 个时显示清理数量', (tester) async {
    final b = FakeHostBackend();
    b.cleanResult = const {
      'ok': true,
      'removed': ['a.tmp', 'b.tmp'],
    };
    await pumpApp(tester, b);
    await openSettings(tester);
    await tester.tap(find.text('清理安装残留'));
    await tester.pumpAndSettle();
    expect(find.text('已清理 2 个残留目录。'), findsOneWidget);
  });

  // ---- 列表 / 详情 / 授权 ----
  testWidgets('列表显示名称与授权状态；详情页同意并加载、再撤销', (tester) async {
    final b = backendWithPlugin(
      'landc.echo',
      manifest: manifestOf(
        'landc.echo',
        name: '回声',
        permissions: {
          'fs': ['own'],
          'http': ['api.example.com'],
        },
      ),
    );
    await pumpApp(tester, b);

    expect(find.text('回声'), findsOneWidget);
    expect(find.text('landc.echo · v0.1.0'), findsOneWidget);
    expect(find.text('需确认'), findsOneWidget);

    await tester.tap(find.text('回声'));
    await tester.pumpAndSettle();

    expect(find.text('需要你确认这组权限。'), findsOneWidget);
    expect(find.text('文件'), findsOneWidget);
    expect(find.text('· 本插件命名空间内'), findsOneWidget);
    expect(find.text('网络'), findsOneWidget);
    expect(find.text('· api.example.com'), findsOneWidget);
    expect(find.text('打开界面'), findsOneWidget);

    await tester.tap(find.text('同意并加载'));
    await tester.pumpAndSettle();
    expect(b.calls, containsAllInOrder(['grant:landc.echo:true', 'load:landc.echo']));
    expect(find.text('已同意并加载。'), findsOneWidget);
    expect(find.text('运行中'), findsOneWidget);

    await tester.tap(find.text('撤销授权'));
    await tester.pumpAndSettle();
    expect(b.calls, contains('grant:landc.echo:false'));
    expect(
      find.text('已撤销授权：在你重新同意之前不会装载，已加载的实例已停掉。'),
      findsOneWidget,
    );
    expect(b.abi, 0, reason: '撤销后已加载实例应被停掉');
  });

  testWidgets('详情页 needed 时点拒绝：记录拒绝但不加载；无界面插件禁用打开', (tester) async {
    final b = backendWithPlugin('landc.plain', webui: false);
    await pumpApp(tester, b);
    await tester.tap(find.text('演示插件'));
    await tester.pumpAndSettle();

    expect(find.text('没有界面'), findsOneWidget);
    final openBtn = tester.widget<InkButton>(
      find.widgetWithText(InkButton, '没有界面'),
    );
    expect(openBtn.onPressed, isNull);
    expect(find.text('这个插件没有 webui/index.html，不能打开界面。'), findsOneWidget);

    await tester.tap(find.text('拒绝'));
    await tester.pumpAndSettle();
    expect(b.calls, contains('grant:landc.plain:false'));
    expect(b.calls.where((c) => c.startsWith('load:')), isEmpty,
        reason: '拒绝后不应装载');
    expect(find.text('已拒绝。'), findsOneWidget);
    expect(find.text('已拒绝：在你重新同意之前不会加载。'), findsOneWidget);
  });

  // ---- 安装流程 ----
  testWidgets('安装：选择 zip → 确认页显示权限 → 同意并加载 → 回列表运行中', (tester) async {
    final b = FakeHostBackend();
    final manifest = manifestOf(
      'landc.demo',
      name: '新插件',
      description: '刚装的',
      permissions: {
        'fs': ['own'],
      },
    );
    b.installResult = {
      'ok': true,
      'id': 'landc.demo',
      'version': '1.2.3',
      'manifest': manifest,
    };
    b.installDir = makePluginDir('landc.demo', manifest: manifest, webui: true);
    await pumpApp(tester, b, pickedZip: 'C:/fake/demo.zip');

    await tester.tap(find.text('安装插件'));
    await tester.pumpAndSettle();

    expect(b.calls, contains('install:C:/fake/demo.zip'));
    expect(find.text('确认安装'), findsOneWidget);
    expect(find.text('新插件'), findsOneWidget);
    expect(find.text('landc.demo · v1.2.3'), findsOneWidget);
    expect(find.text('文件'), findsOneWidget);
    expect(find.text('1 项'), findsOneWidget);

    await tester.tap(find.text('同意并加载'));
    await tester.pumpAndSettle();
    expect(find.text('确认安装'), findsNothing, reason: '同意后应回到列表');
    expect(find.text('新插件'), findsOneWidget);
    expect(find.text('运行中'), findsOneWidget);
  });

  testWidgets('安装确认页点拒绝：记录拒绝且不加载，回列表显示已拒绝', (tester) async {
    final b = FakeHostBackend();
    final manifest = manifestOf('landc.demo', name: '新插件');
    b.installResult = {
      'ok': true,
      'id': 'landc.demo',
      'version': '1.2.3',
      'manifest': manifest,
    };
    b.installDir = makePluginDir('landc.demo', manifest: manifest);
    await pumpApp(tester, b, pickedZip: 'C:/fake/demo.zip');

    await tester.tap(find.text('安装插件'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('拒绝'));
    await tester.pumpAndSettle();

    expect(b.calls, contains('grant:landc.demo:false'));
    expect(b.calls.where((c) => c.startsWith('load:')), isEmpty);
    expect(find.text('确认安装'), findsNothing);
    expect(find.text('已拒绝'), findsOneWidget);
  });

  testWidgets('同意成功但加载失败（313）：停在确认页并显示「已同意，但…」', (tester) async {
    final b = FakeHostBackend();
    b.loadRc = 313;
    final manifest = manifestOf('landc.demo', name: '新插件');
    b.installResult = {
      'ok': true,
      'id': 'landc.demo',
      'version': '1.2.3',
      'manifest': manifest,
    };
    b.installDir = makePluginDir('landc.demo', manifest: manifest);
    await pumpApp(tester, b, pickedZip: 'C:/fake/demo.zip');

    await tester.tap(find.text('安装插件'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('同意并加载'));
    await tester.pumpAndSettle();

    expect(find.text('确认安装'), findsOneWidget);
    expect(find.textContaining('已同意，但插件还没有确认授权（code=313）'), findsOneWidget);
  });

  testWidgets('安装失败（zip 坏）：留在列表并提示错误码', (tester) async {
    final b = FakeHostBackend();
    b.installResult = const {'ok': false, 'code': 205, 'message': 'zip 损坏'};
    await pumpApp(tester, b, pickedZip: 'C:/fake/bad.zip');

    await tester.tap(find.text('安装插件'));
    await tester.pumpAndSettle();

    expect(find.text('确认安装'), findsNothing);
    expect(find.textContaining('安装失败（code=205） zip 损坏'), findsOneWidget);
  });

  testWidgets('取消选择 zip：不调 install、不报错', (tester) async {
    final b = FakeHostBackend();
    await pumpApp(tester, b, pick: () async => null);

    await tester.tap(find.text('安装插件'));
    await tester.pumpAndSettle();
    expect(b.calls.where((c) => c.startsWith('install:')), isEmpty);
    expect(find.text('确认安装'), findsNothing);
  });

  // ---- 卸载 314 ----
  testWidgets('卸载被依赖（314）：弹窗说明，取消则不动，确认后强制卸载', (tester) async {
    final b = backendWithPlugin('landc.base', state: 'granted');
    b.dependentsOn.add('landc.base');
    await pumpApp(tester, b);
    await tester.tap(find.text('演示插件'));
    await tester.pumpAndSettle();

    await tester.tap(find.text('卸载'));
    await tester.pumpAndSettle();
    expect(find.text('「landc.base」被其他插件依赖'), findsOneWidget);

    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(b.calls, contains('uninstall:landc.base:force=false'));
    expect(find.text('演示插件'), findsWidgets, reason: '取消后仍留在详情页');

    await tester.tap(find.text('卸载'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('强制卸载'));
    await tester.pumpAndSettle();
    expect(b.calls, contains('uninstall:landc.base:force=true'));
    expect(find.text('还没有安装插件'), findsOneWidget);
  });

  // ---- 设置页授权记录 ----
  testWidgets('设置页：授权记录列出已授权/已拒绝，损坏记录给出提示', (tester) async {
    final b = backendWithPlugin('landc.a', state: 'granted');
    b.installed.add({
      'id': 'landc.b',
      'version': '2.0.0',
      'dir': makePluginDir('landc.b', manifest: manifestOf('landc.b')),
      'binary': 'lib/x.so',
    });
    b.consentState['landc.b'] = {
      'ok': true,
      'state': 'denied',
      'pluginId': 'landc.b',
      'version': '2.0.0',
      'added': const <String>[],
      'removed': const <String>[],
    };
    final c = await pumpApp(tester, b);
    await openSettings(tester);

    expect(find.text('landc.a'), findsOneWidget);
    expect(find.text('landc.b'), findsOneWidget);
    expect(find.text('已授权'), findsOneWidget);
    expect(find.text('已拒绝'), findsOneWidget);
    expect(find.textContaining('v2.0.0 · '), findsOneWidget);

    b.grantsResponse = const {
      'ok': true,
      'grants': [
        {'pluginId': 'landc.a', 'version': '1.0.0', 'granted': true, 'decidedAtUnix': 1766400000},
      ],
      'loadError': '第 3 行不是 JSON',
    };
    // 触发重建：刷新一次授权记录
    c.refresh();
    await tester.pumpAndSettle();
    expect(find.textContaining('记录文件有问题：第 3 行不是 JSON'), findsOneWidget);
  });

  // ---- 核心打开失败 ----
  testWidgets('核心打开失败：显示错误与重试，重试成功后回到正常列表', (tester) async {
    final b = FakeHostBackend();
    b.failListCount = 1;
    await pumpApp(tester, b);

    expect(find.text('宿主核心没有打开'), findsOneWidget);
    expect(find.textContaining('读取插件列表失败（code=500）'), findsOneWidget);

    await tester.tap(find.text('重试'));
    await tester.pumpAndSettle();
    expect(find.text('宿主核心没有打开'), findsNothing);
    expect(find.text('还没有安装插件'), findsOneWidget);
  });

  // ---- permissions 纯函数 ----
  group('permissions', () {
    test('按固定命名空间顺序分组；未知命名空间不吞', () {
      final g = permissionGroupsFromManifest({
        'permissions': {
          'http': ['a.example.com'],
          'fs': ['own'],
          'zzz': ['x'],
        },
      });
      expect(g.map((e) => e.ns).toList(), ['fs', 'http', 'zzz']);
      expect(g.first.items, ['own']);
    });

    test('describePermissionToken 保留原 token 并给中文说明', () {
      expect(describePermissionToken('fs:own'), 'fs:own（文件 · 本插件命名空间内）');
      expect(describePermissionToken('plugin:landc.a'), 'plugin:landc.a（跨插件调用 · 目标插件：landc.a）');
    });
  });

  // ---- demoHostCall：壳的 host_call 不许对没实现的方法回「成功」 ----
  group('demoHostCall', () {
    test('core.ping 回放行封套', () {
      final r = demoHostCall('core.ping', null);
      expect(r['ok'], true);
      expect((r['data'] as Map)['pong'], true);
    });

    test('plugin.call 明确拒绝，而不是假装调用成功', () {
      final r = demoHostCall('plugin.call', {'id': 'landc.other', 'method': 'x'});
      expect(r['ok'], false, reason: '移动端没有多实例 runtime，这个调用不可能成功');
      expect((r['error'] as Map)['code'], 'NOT_SUPPORTED');
    });

    test('没实现的方法一律 ok=false，并带上方法名', () {
      final r = demoHostCall('fs.write', {'path': 'a', 'text': 'b'});
      expect(r['ok'], false);
      final err = r['error'] as Map;
      expect(err['code'], 'NOT_IMPLEMENTED');
      expect('${err['message']}', contains('fs.write'));
    });

    test('回执形状是封套（ok + data/error），插件只写一套解析', () {
      for (final m in ['core.ping', 'core.version', 'core.log', 'nope.nope']) {
        final r = demoHostCall(m, null);
        expect(r.containsKey('ok'), true, reason: '$m 的回执缺 ok，插件没法判成败');
        expect(
          r['ok'] == true ? r.containsKey('data') : r.containsKey('error'),
          true,
          reason: '$m 的成功/失败封套字段不对',
        );
      }
    });
  });
}
