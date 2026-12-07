// 壳的 smoke test：不依赖 .dll，只验「页面能起来 + 没打开核心时调用是禁用的」。
// 真正的端到端在 host-mobile/runtime/test（dart test）与本机 `flutter run` 里。
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:xianhost_mobile/main.dart';

void main() {
  testWidgets('壳能起来，未打开核心时调用按钮不可用', (tester) async {
    // 页面是 ListView，靠屏幕高度惰性构建。加了 manifest 面板之后默认
    // 800 高不够，「调用」区根本不会被 build，find 就报 No element ——
    // 那不是壳坏了，是测试在依赖「窗口够高」。给一块大屏，让整页都建出来。
    tester.view.physicalSize = const Size(1200, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(const XianHostApp());

    expect(find.text('XiAnHost'), findsOneWidget);
    expect(find.text('打开核心'), findsOneWidget);

    final echo = tester.widget<OutlinedButton>(
      find.widgetWithText(OutlinedButton, 'echo'),
    );
    expect(echo.onPressed, isNull, reason: '核心没打开时不该能调插件');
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
