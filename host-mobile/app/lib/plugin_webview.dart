// 移动端插件界面容器（D130）：用 WebView 加载插件自己的 `webui/index.html`。
//
// # 为什么这条路能成立
//
// Flutter 的界面是 AOT 编译进 APK 的，运行时加载不了第三方 Dart 界面 —— 这是硬墙。
// 但插件的界面**本来就不是 Flutter**，是 HTML（桌面用 Tauri 的 WebView 加载它）。
// 移动端换成 `webview_flutter` 加载同一个文件，插件包一个字节都不用改。
//
// # 桥为什么前置进 HTML
//
// 插件脚本同步取 `var host = window.host`。`onPageStarted` 里再 `runJavaScript`
// 不保证早于文档脚本，晚一步就是 `host is undefined`、界面直接报「桥未注入」。
// 所以这里把桥 `<script>` 拼进 `<head>` 之后，再 `loadHtmlString`。
//
// # 一次一个插件
//
// 移动端 Runtime 只持有一个实例（`rt.invoke` 不带 pluginId，见 xianhost_runtime.dart），
// 所以本页只服务「当前已加载的那个插件」。跨插件调用在移动端仍不成立。

// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';
import 'package:webview_flutter/webview_flutter.dart';
import 'package:xianhost_runtime/xianhost_runtime.dart';

import 'host_controller.dart';

/// 把一个插件的 `webui/index.html` 放进 WebView，并接上 `window.host` 桥。
class PluginWebViewPage extends StatefulWidget {
  const PluginWebViewPage({
    super.key,
    required this.controller,
    required this.pluginId,
    required this.pluginDir,
    this.title,
  });

  final HostController controller;
  final String pluginId;

  /// 插件安装目录（`plugins/<id>`），里面应有 `webui/index.html`。
  final String pluginDir;
  final String? title;

  @override
  State<PluginWebViewPage> createState() => _PluginWebViewPageState();
}

class _PluginWebViewPageState extends State<PluginWebViewPage> {
  WebViewController? _controller;
  String? _error;

  @override
  void initState() {
    super.initState();
    _boot();
  }

  Future<void> _retry() async {
    setState(() {
      _error = null;
      _controller = null;
    });
    await _boot();
  }

  Future<void> _boot() async {
    final entry = File('${widget.pluginDir}/webui/index.html');
    if (!entry.existsSync()) {
      setState(() => _error = '插件没有界面：${entry.path} 不存在');
      return;
    }
    final String html;
    try {
      html = entry.readAsStringSync();
    } catch (e) {
      setState(() => _error = '读取插件界面失败：$e');
      return;
    }
    final controller = WebViewController()
      ..setJavaScriptMode(JavaScriptMode.unrestricted)
      ..setBackgroundColor(const Color(0x00000000))
      ..addJavaScriptChannel(
        kHostBridgeChannel,
        onMessageReceived: _onBridgeMessage,
      )
      ..setNavigationDelegate(NavigationDelegate(
        onWebResourceError: (e) {
          // 页面加载失败要说出来 —— 白屏看不出是桥坏了还是文件坏了
          if (mounted) setState(() => _error = '界面加载失败：${e.description}');
        },
      ));

    // **先放好 controller 再加载**：插件脚本一执行就会调 `plugin.invoke`，
    // 而回包要靠 controller.runJavaScript。等 loadHtmlString 返回再 setState，
    // 那些调用就全部无主（界面永远转圈）。这是第一版踩到的坑。
    if (mounted) setState(() => _controller = controller);

    await controller.loadHtmlString(
      _withBridge(html),
      baseUrl: 'file://${widget.pluginDir}/webui/',
    );
  }

  /// 把桥插到 `<head>` 之后（没有 head 就插最前），保证早于插件脚本。
  String _withBridge(String html) {
    final script = '<script>\n${hostBridgeScript(widget.pluginId)}\n</script>';
    final head = RegExp(r'<head[^>]*>', caseSensitive: false).firstMatch(html);
    if (head != null) {
      final at = head.end;
      return html.substring(0, at) + script + html.substring(at);
    }
    return script + html;
  }

  /// Dart 侧扮演「宿主」：收到 {id, method, params} → 调 Rust → 回 `__hostResolve`。
  Future<void> _onBridgeMessage(JavaScriptMessage message) async {
    final c = _controller;
    // controller 一定是先于加载放好的（见 _boot）；这里再判一次是为了
    // 页面销毁后的迟到消息不抛 null 异常。
    if (c == null) return;

    int? id;
    try {
      final raw = jsonDecode(message.message);
      if (raw is! Map) return;
      id = raw['id'] as int?;
      final method = raw['method'] as String?;
      if (id == null || method == null) return;

      // invoke 是同步的（FFI 直接返回）。放进 try 是为了让异常变成错误信封 ——
      // 否则界面会一直等一个永远不来的回包。
      Map<String, Object?> env;
      try {
        env = widget.controller.invoke(method, raw['params']);
      } catch (e) {
        env = {
          'ok': false,
          'error': {'code': 'HOST_EXCEPTION', 'message': e.toString()},
        };
      }
      // 外层再 encode 一次：桥那边是 JSON.parse(json)，所以要一个**字符串字面量**
      final payload = jsonEncode(jsonEncode(env));
      await c.runJavaScript('window.__hostResolve($id, $payload)');
    } catch (e) {
      if (id != null) {
        final payload = jsonEncode(jsonEncode({
          'ok': false,
          'error': {'code': 'BRIDGE_ERROR', 'message': e.toString()},
        }));
        await c.runJavaScript('window.__hostResolve($id, $payload)');
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: Text(widget.title ?? widget.pluginId)),
      body: _error != null
          ? InkEmptyState(
              icon: Icons.error_outline,
              title: '插件界面加载失败',
              hint: _error,
              action: InkButton(
                label: '重试',
                tone: InkButtonTone.primary,
                onPressed: _retry,
              ),
            )
          : _controller == null
              ? const Center(child: CircularProgressIndicator())
              : WebViewWidget(controller: _controller!),
    );
  }
}
