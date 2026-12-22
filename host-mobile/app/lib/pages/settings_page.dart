// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';

import '../app_info.dart';
import '../host_controller.dart';
import '../widgets/common.dart';

/// 设置页：外观、插件目录与清残留、授权记录（我同意过什么）、关于。
class SettingsPage extends StatefulWidget {
  const SettingsPage({super.key, required this.controller});

  final HostController controller;

  @override
  State<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends State<SettingsPage> {
  String? _residueMsg;
  bool _residueOk = true;

  HostController get c => widget.controller;

  void _clean() {
    final r = c.cleanResidue();
    if (r['ok'] != true) {
      setState(() {
        _residueOk = false;
        _residueMsg = c.describeFailure('清理失败', r);
      });
      return;
    }
    final removed = r['removed'];
    final n = removed is List ? removed.length : 0;
    setState(() {
      _residueOk = true;
      _residueMsg = n == 0 ? '没有需要清理的残留。' : '已清理 $n 个残留目录。';
    });
  }

  String _formatTime(Object? unixSec) {
    if (unixSec is! int || unixSec <= 0) return '—';
    final d = DateTime.fromMillisecondsSinceEpoch(unixSec * 1000);
    String two(int n) => n.toString().padLeft(2, '0');
    return '${d.year}-${two(d.month)}-${two(d.day)} ${two(d.hour)}:${two(d.minute)}';
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('设置')),
      body: ListenableBuilder(
        listenable: c,
        builder: (context, _) {
          final b = Theme.of(context).brightness;
          final mutedStyle = TextStyle(
            fontSize: InkTokens.captionSize,
            color: InkTheme.muted(b),
          );
          final grants = c.ready ? c.grants() : const <String, Object?>{};
          final grantsOk = grants['ok'] == true;
          final rawGrants = grantsOk && grants['grants'] is List
              ? grants['grants'] as List
              : const <Object?>[];
          final loadError = grants['loadError'];

          return ListView(
            padding: const EdgeInsets.only(top: 8, bottom: 24),
            children: [
              const InkSectionHeader(title: '外观'),
              PageCard(
                padding: const EdgeInsets.symmetric(vertical: 4),
                child: InkFieldRow(
                  label: '主题',
                  value: '跟随系统（浅色 / 深色自动切换）',
                ),
              ),
              const SizedBox(height: 8),
              const InkSectionHeader(title: '存储'),
              PageCard(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text('插件目录', style: mutedStyle),
                    const SizedBox(height: 4),
                    SelectableText(
                      c.pluginsRoot,
                      style: TextStyle(
                        fontSize: 13,
                        height: 1.5,
                        fontFamily: 'monospace',
                        color: InkTheme.text(b),
                      ),
                    ),
                    const Divider(height: 24),
                    Row(
                      children: [
                        InkButton(
                          label: '清理安装残留',
                          onPressed: c.ready ? _clean : null,
                        ),
                        const SizedBox(width: 10),
                        if (_residueMsg != null)
                          Expanded(
                            child: Text(
                              _residueMsg!,
                              style: TextStyle(
                                fontSize: InkTokens.captionSize,
                                color: _residueOk
                                    ? InkTheme.muted(b)
                                    : InkTheme.danger(b),
                              ),
                            ),
                          ),
                      ],
                    ),
                  ],
                ),
              ),
              const SizedBox(height: 8),
              const InkSectionHeader(title: '授权记录'),
              PageCard(
                child: !grantsOk
                    ? Text(
                        c.ready
                            ? '读取授权记录失败（code=${grants['code']}）${grants['message'] ?? ''}'
                            : '宿主核心未打开',
                        style: TextStyle(color: InkTheme.danger(b), fontSize: 13),
                      )
                    : Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          if (loadError != null)
                            Padding(
                              padding: const EdgeInsets.only(bottom: 8),
                              child: Text(
                                '记录文件有问题：$loadError\n损坏的记录已丢弃（不等于没授权过），下次装载会重新询问。',
                                style: TextStyle(
                                  color: InkTheme.danger(b),
                                  fontSize: InkTokens.captionSize,
                                  height: 1.5,
                                ),
                              ),
                            ),
                          if (rawGrants.isEmpty)
                            Text('还没有授权记录。', style: mutedStyle)
                          else
                            for (var i = 0; i < rawGrants.length; i++) ...[
                              if (i > 0) const Divider(height: 20),
                              _GrantRow(
                                grant: (rawGrants[i] as Map).cast<String, Object?>(),
                                time: _formatTime(
                                  rawGrants[i] is Map
                                      ? (rawGrants[i] as Map)['decidedAtUnix']
                                      : null,
                                ),
                                brightness: b,
                              ),
                            ],
                        ],
                      ),
              ),
              const SizedBox(height: 8),
              const InkSectionHeader(title: '关于'),
              PageCard(
                padding: const EdgeInsets.symmetric(vertical: 4),
                child: Column(
                  children: [
                    const InkFieldRow(label: '应用', value: 'XiAnHost 移动宿主 $kAppVersion'),
                    InkFieldRow(
                      label: '运行状态',
                      value: !c.ready
                          ? '核心未打开'
                          : (c.loadedAbi != 0 ? '已加载插件（ABI v${c.loadedAbi}）' : '核心已打开，当前没有插件在运行'),
                    ),
                  ],
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

class _GrantRow extends StatelessWidget {
  const _GrantRow({
    required this.grant,
    required this.time,
    required this.brightness,
  });

  final Map<String, Object?> grant;
  final String time;
  final Brightness brightness;

  @override
  Widget build(BuildContext context) {
    final granted = grant['granted'] == true;
    final id = '${grant['pluginId'] ?? ''}';
    final version = '${grant['version'] ?? ''}';
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.only(top: 4),
          child: InkStatusDot(
            status: granted ? InkStatus.success : InkStatus.danger,
            label: granted ? '已授权' : '已拒绝',
          ),
        ),
        const SizedBox(width: 10),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                id,
                style: TextStyle(
                  fontSize: InkTokens.bodySize,
                  fontWeight: FontWeight.w500,
                  color: InkTheme.text(brightness),
                ),
              ),
              const SizedBox(height: 2),
              Text(
                'v$version · $time',
                style: TextStyle(
                  fontSize: InkTokens.captionSize,
                  color: InkTheme.muted(brightness),
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }
}
