// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';

import '../host_controller.dart';
import '../models.dart';
import '../widgets/common.dart';
import 'install_review_page.dart';
import 'plugin_detail_page.dart';

/// 首页：已装插件列表 + 安装入口。
///
/// 没有手填路径、没有 JSON 文本框、没有调试按钮 —— 那些是 D163 之前的调试壳。
class PluginsPage extends StatefulWidget {
  const PluginsPage({super.key, required this.controller});

  final HostController controller;

  @override
  State<PluginsPage> createState() => _PluginsPageState();
}

class _PluginsPageState extends State<PluginsPage> {
  bool _installing = false;

  HostController get c => widget.controller;

  void _showError(String text) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(text)));
  }

  Future<void> _install() async {
    if (_installing || !c.ready) return;
    setState(() => _installing = true);
    try {
      final String? path;
      try {
        path = await c.pickZip();
      } catch (e) {
        _showError('选择文件失败：$e');
        return;
      }
      if (path == null) return; // 用户取消，不算错误
      final r = c.installZip(path);
      if (r['ok'] != true) {
        _showError(c.describeFailure('安装失败', r));
        return;
      }
      if (!mounted) return;
      final manifest = r['manifest'];
      await Navigator.of(context).push(MaterialPageRoute<void>(
        builder: (_) => InstallReviewPage(
          controller: c,
          pluginId: '${r['id']}',
          version: '${r['version']}',
          manifest: manifest is Map ? manifest.cast<String, Object?>() : null,
        ),
      ));
    } finally {
      if (mounted) setState(() => _installing = false);
    }
  }

  void _refreshNow() {
    final err = c.refresh();
    if (err != null) _showError(err);
  }

  @override
  Widget build(BuildContext context) {
    final b = Theme.of(context).brightness;
    return Scaffold(
      appBar: AppBar(
        title: const Text('插件'),
        actions: [
          IconButton(
            tooltip: '刷新',
            onPressed: c.ready ? _refreshNow : null,
            icon: const Icon(Icons.refresh, size: 20),
          ),
          Padding(
            padding: const EdgeInsets.only(right: 12),
            child: Center(
              child: InkButton(
                label: _installing ? '选择中…' : '安装插件',
                tone: InkButtonTone.primary,
                leading: const Icon(Icons.add, size: 16),
                onPressed: c.ready && !_installing ? _install : null,
              ),
            ),
          ),
        ],
      ),
      body: ListenableBuilder(
        listenable: c,
        builder: (context, _) {
          if (c.opening) {
            return const Center(child: CircularProgressIndicator());
          }
          if (c.openError != null) {
            return InkEmptyState(
              icon: Icons.error_outline,
              title: '宿主核心没有打开',
              hint: c.openError,
              action: InkButton(
                label: '重试',
                tone: InkButtonTone.primary,
                onPressed: c.retryOpen,
              ),
            );
          }
          if (c.plugins.isEmpty) {
            return InkEmptyState(
              icon: Icons.extension_outlined,
              title: '还没有安装插件',
              hint: '安装一个 .zip 插件包，确认权限后即可使用',
              action: InkButton(
                label: '安装插件包',
                tone: InkButtonTone.primary,
                onPressed: _installing ? null : _install,
              ),
            );
          }
          return RefreshIndicator(
            onRefresh: () async => _refreshNow(),
            child: ListView.separated(
              physics: const AlwaysScrollableScrollPhysics(),
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 24),
              itemCount: c.plugins.length,
              separatorBuilder: (_, _) => const SizedBox(height: 12),
              itemBuilder: (context, i) {
                final p = c.plugins[i];
                return _PluginCard(controller: c, plugin: p, brightness: b);
              },
            ),
          );
        },
      ),
    );
  }
}

class _PluginCard extends StatelessWidget {
  const _PluginCard({
    required this.controller,
    required this.plugin,
    required this.brightness,
  });

  final HostController controller;
  final InstalledPlugin plugin;
  final Brightness brightness;

  @override
  Widget build(BuildContext context) {
    final c = controller;
    final name = c.displayName(plugin.id);
    final consent = c.consents[plugin.id];
    final state = consent?['ok'] == true ? '${consent?['state']}' : null;
    final loaded = c.loadedAbi != 0 && c.loadedId == plugin.id;

    final InkStatus status;
    final String label;
    if (!plugin.healthy) {
      status = InkStatus.danger;
      label = '不健康';
    } else if (loaded) {
      status = InkStatus.success;
      label = '运行中';
    } else {
      status = consentStatus(state);
      label = consentLabel(state);
    }

    return InkSurface(
      onTap: () => Navigator.of(context).push(MaterialPageRoute<void>(
        builder: (_) => PluginDetailPage(controller: c, pluginId: plugin.id),
      )),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      child: Row(
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: InkTokens.bodySize,
                    fontWeight: FontWeight.w600,
                    color: InkTheme.text(brightness),
                  ),
                ),
                const SizedBox(height: 3),
                Text(
                  '${plugin.id} · v${plugin.version}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: InkTokens.captionSize,
                    color: InkTheme.muted(brightness),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          InkStatusDot(status: status, label: label),
          const SizedBox(width: 2),
          Icon(Icons.chevron_right, size: 18, color: InkTheme.muted(brightness)),
        ],
      ),
    );
  }
}
