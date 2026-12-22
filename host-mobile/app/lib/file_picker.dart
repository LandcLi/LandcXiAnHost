import 'dart:io';

import 'package:flutter/services.dart';

/// 选一个插件包（zip），返回本地可读的绝对路径；用户取消返回 null。
typedef PickZip = Future<String?> Function();

/// Android 侧在 `MainActivity.kt` 注册的通道（方法 `pickZip`）：
/// 系统文档选择器选 zip → 复制到应用 cache → 返回本地路径。
/// Rust 的 `install` 只吃文件路径，所以复制这一步必须在平台侧做。
const MethodChannel kFilePickerChannel = MethodChannel('landc.xianhost/file_picker');

Future<String?> pickPluginZip() async {
  if (!Platform.isAndroid) {
    throw UnsupportedError('当前平台没有系统文件选择器（移动宿主以 Android 为目标）');
  }
  try {
    return await kFilePickerChannel.invokeMethod<String>('pickZip');
  } on PlatformException catch (e) {
    throw StateError(e.message ?? '文件选择失败（code=${e.code}）');
  } on MissingPluginException {
    throw StateError('文件选择通道未注册');
  }
}
