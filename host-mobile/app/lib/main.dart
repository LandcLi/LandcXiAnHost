// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';
import 'package:path_provider/path_provider.dart';

import 'file_picker.dart';
import 'home_shell.dart';
import 'host_backend.dart';
import 'host_controller.dart';

export 'host_call.dart' show demoHostCall;

/// 移动宿主壳入口。
///
/// 入口与「壳」分开：`main()` 负责拿应用数据目录、建控制器；`XiAnHostApp`
/// 只吃一个 [HostController]，widget 测试直接注入带假后端的控制器即可。
Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final support = await getApplicationSupportDirectory();
  final root = '${support.path}${Platform.pathSeparator}plugins';
  final controller = HostController(
    backend: RuntimeHostBackend(),
    pluginsRoot: root,
    pickZip: pickPluginZip,
  );
  runApp(XiAnHostApp(controller: controller));
}

class XiAnHostApp extends StatefulWidget {
  const XiAnHostApp({super.key, required this.controller});

  final HostController controller;

  @override
  State<XiAnHostApp> createState() => _XiAnHostAppState();
}

class _XiAnHostAppState extends State<XiAnHostApp> {
  @override
  void initState() {
    super.initState();
    unawaited(widget.controller.init());
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'XiAnHost',
      debugShowCheckedModeBanner: false,
      theme: InkTheme.build(Brightness.light),
      darkTheme: InkTheme.build(Brightness.dark),
      themeMode: ThemeMode.system,
      home: HomeShell(controller: widget.controller),
    );
  }
}
