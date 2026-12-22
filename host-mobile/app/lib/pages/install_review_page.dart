// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';

import '../host_controller.dart';
import '../permissions.dart';
import '../widgets/common.dart';

/// 安装确认页：zip 已经落地（`install` 成功），但**还没加载**。
/// 把 manifest 里的名称/版本/权限摆出来，用户点「同意并加载」才 `grant` + `loadInstalled`。
/// 返回不选 = 保持 `needed`，列表里显示「需确认」，不 `dlopen`。
class InstallReviewPage extends StatefulWidget {
  const InstallReviewPage({
    super.key,
    required this.controller,
    required this.pluginId,
    required this.version,
    this.manifest,
  });

  final HostController controller;
  final String pluginId;
  final String version;
  final Map<String, Object?>? manifest;

  @override
  State<InstallReviewPage> createState() => _InstallReviewPageState();
}

class _InstallReviewPageState extends State<InstallReviewPage> {
  bool _busy = false;
  String? _error;

  HostController get c => widget.controller;

  void _approve() {
    setState(() {
      _busy = true;
      _error = null;
    });
    final r = c.approveAndLoad(widget.pluginId);
    if (!r.ok) {
      setState(() {
        _busy = false;
        _error = r.error ?? '记录授权失败';
      });
      return;
    }
    if (r.rc != 0) {
      // 同意记录已写入，但加载失败：不能假装都成了，也不能把「已同意」撤回。
      setState(() {
        _busy = false;
        _error = '已同意，但${r.error ?? '加载失败（code=${r.rc}）'}';
      });
      return;
    }
    Navigator.of(context).popUntil((route) => route.isFirst);
  }

  void _deny() {
    final g = c.grant(widget.pluginId, allow: false);
    if (g['ok'] != true) {
      setState(() => _error = c.describeFailure('记录拒绝失败', g));
      return;
    }
    Navigator.of(context).popUntil((route) => route.isFirst);
  }

  @override
  Widget build(BuildContext context) {
    final b = Theme.of(context).brightness;
    final manifest = widget.manifest;
    final name = (manifest?['name'] is String && '${manifest!['name']}'.isNotEmpty)
        ? '${manifest['name']}'
        : widget.pluginId;
    final desc = manifest?['description'];
    final groups = permissionGroupsFromManifest(manifest);

    return Scaffold(
      appBar: AppBar(title: const Text('确认安装')),
      body: ListView(
        padding: const EdgeInsets.only(top: 12, bottom: 24),
        children: [
          PageCard(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  name,
                  style: TextStyle(
                    fontSize: InkTokens.titleSm,
                    fontWeight: FontWeight.w600,
                    color: InkTheme.text(b),
                  ),
                ),
                const SizedBox(height: 3),
                Text(
                  '${widget.pluginId} · v${widget.version}',
                  style: TextStyle(
                    fontSize: InkTokens.captionSize,
                    color: InkTheme.muted(b),
                  ),
                ),
                if (desc is String && desc.isNotEmpty) ...[
                  const SizedBox(height: 8),
                  Text(
                    desc,
                    style: TextStyle(
                      fontSize: InkTokens.bodySize,
                      height: InkTokens.bodyHeight,
                      color: InkTheme.text(b),
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 12),
          const Padding(
            padding: EdgeInsets.symmetric(horizontal: 16),
            child: NoticeBanner(
              tone: NoticeTone.neutral,
              text: '安装不等于运行：同意这组权限之后才会加载；拒绝则不会运行。'
                  '以后权限有增删时会重新询问。',
            ),
          ),
          const SizedBox(height: 8),
          const InkSectionHeader(title: '需要的权限'),
          if (groups.isEmpty)
            const PageCard(child: Text('这个插件没有声明任何权限。'))
          else
            PageCard(child: PermissionGroupsView(groups: groups)),
          if (_error != null) ...[
            const SizedBox(height: 12),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16),
              child: NoticeBanner(title: '出错了', text: _error!),
            ),
          ],
        ],
      ),
      bottomNavigationBar: SafeArea(
        minimum: const EdgeInsets.fromLTRB(16, 8, 16, 12),
        child: Row(
          children: [
            Expanded(
              child: InkButton(
                label: '拒绝',
                tone: InkButtonTone.danger,
                expand: true,
                onPressed: _busy ? null : _deny,
              ),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: InkButton(
                label: '同意并加载',
                tone: InkButtonTone.primary,
                expand: true,
                onPressed: _busy ? null : _approve,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
