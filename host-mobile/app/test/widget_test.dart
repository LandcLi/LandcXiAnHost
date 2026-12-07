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
}
