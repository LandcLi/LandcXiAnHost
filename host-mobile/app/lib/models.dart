/// 已安装插件的只读视图。字段来自 Rust `host_core::install::InstalledPlugin`，
/// 经 `xianhost_list` 回传；`problem` 为空表示目录健康（非空是三类不健康之一）。
class InstalledPlugin {
  const InstalledPlugin({
    required this.id,
    required this.version,
    required this.dir,
    required this.binary,
    this.problem,
  });

  final String id;
  final String version;
  final String dir;
  final String binary;
  final String? problem;

  bool get healthy => problem == null;

  factory InstalledPlugin.fromJson(Map<String, Object?> json) {
    String s(Object? v) => v == null ? '' : '$v';
    final p = json['problem'];
    return InstalledPlugin(
      id: s(json['id']),
      version: s(json['version']),
      dir: s(json['dir']),
      binary: s(json['binary']),
      problem: (p is String && p.isNotEmpty) ? p : null,
    );
  }
}
