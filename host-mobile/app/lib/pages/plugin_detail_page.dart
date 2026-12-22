// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';

import '../host_controller.dart';
import '../models.dart';
import '../permissions.dart';
import '../plugin_webview.dart';
import '../widgets/common.dart';

/// 插件详情页：授权状态、权限清单、打开界面、撤销授权、卸载（314 两步强制）。
class PluginDetailPage extends StatefulWidget {
  const PluginDetailPage({super.key, required this.controller, required this.pluginId});

  final HostController controller;
  final String pluginId;

  @override
  State<PluginDetailPage> createState() => _PluginDetailPageState();
}

class _PluginDetailPageState extends State<PluginDetailPage> {
  String? _error;
  String? _notice;

  HostController get c => widget.controller;

  InstalledPlugin? _find() {
    for (final p in c.plugins) {
      if (p.id == widget.pluginId) return p;
    }
    return null;
  }

  void _showError(String s) => setState(() {
        _error = s;
        _notice = null;
      });

  void _showNotice(String s) => setState(() {
        _notice = s;
        _error = null;
      });

  void _approve() {
    final r = c.approveAndLoad(widget.pluginId);
    if (!r.ok) {
      _showError(r.error ?? '记录授权失败');
      return;
    }
    if (r.rc != 0) {
      _showError('已同意，但${r.error ?? '加载失败（code=${r.rc}）'}');
      return;
    }
    _showNotice('已同意并加载。');
  }

  void _deny() {
    final g = c.grant(widget.pluginId, allow: false);
    if (g['ok'] != true) {
      _showError(c.describeFailure('记录拒绝失败', g));
      return;
    }
    _showNotice('已拒绝。');
  }

  void _revoke() {
    final g = c.grant(widget.pluginId, allow: false);
    if (g['ok'] != true) {
      _showError(c.describeFailure('撤销授权失败', g));
      return;
    }
    _showNotice('已撤销授权：在你重新同意之前不会装载，已加载的实例已停掉。');
  }

  void _openUi() {
    final p = _find();
    if (p == null) {
      _showError('插件不在列表里');
      return;
    }
    final r = c.ensureLoaded(p.id);
    if (r.error != null) {
      _showError(r.error!);
      return;
    }
    setState(() {
      _error = null;
      _notice = null;
    });
    Navigator.of(context).push(MaterialPageRoute<void>(
      builder: (_) => PluginWebViewPage(
        controller: c,
        pluginId: p.id,
        pluginDir: p.dir,
        title: c.displayName(p.id),
      ),
    ));
  }

  Future<void> _uninstall() async {
    final id = widget.pluginId;
    var r = c.uninstall(id);
    if (r['ok'] != true && r['code'] == 314) {
      if (!mounted) return;
      final forced = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: Text('「$id」被其他插件依赖'),
          content: Text('${r['message'] ?? ''}\n\n卸载后依赖它的插件会打不开。仍要强制卸载吗？'),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('取消'),
            ),
            TextButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: const Text('强制卸载'),
            ),
          ],
        ),
      );
      if (forced != true) return;
      r = c.uninstall(id, force: true);
    }
    if (r['ok'] != true) {
      _showError(c.describeFailure('卸载失败', r));
      return;
    }
    if (!mounted) return;
    Navigator.of(context).pop();
  }

  String _consentSummary(Map<String, Object?>? consent, String? state) {
    if (consent == null || consent['ok'] != true) {
      final code = consent?['code'];
      final msg = consent?['message'];
      return '读取授权状态失败${code == null ? '' : '（code=$code）'}${msg == null ? '' : ' $msg'}';
    }
    switch (state) {
      case 'granted':
        return '已同意：这组权限你确认过；权限有增删时会重新询问。';
      case 'denied':
        return '已拒绝：在你重新同意之前不会加载。';
      case 'needed':
        return '需要你确认这组权限。';
      default:
        return '授权状态：$state';
    }
  }

  List<String> _tokens(Object? v) =>
      v is List ? [for (final x in v) '$x'] : const <String>[];

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: c,
      builder: (context, _) {
        final b = Theme.of(context).brightness;
        final p = _find();
        if (p == null) {
          return Scaffold(
            appBar: AppBar(title: const Text('插件详情')),
            body: InkEmptyState(
              icon: Icons.extension_off_outlined,
              title: '插件已经不在列表里',
              hint: '它可能已经被卸载。',
              action: InkButton(
                label: '返回',
                tone: InkButtonTone.primary,
                onPressed: () => Navigator.of(context).maybePop(),
              ),
            ),
          );
        }

        final name = c.displayName(p.id);
        final desc = c.descriptionOf(p.id);
        final manifest = c.manifests[p.id];
        final consent = c.consents[p.id];
        final consentOk = consent?['ok'] == true;
        final state = consentOk ? '${consent?['state']}' : null;
        final loaded = c.loadedAbi != 0 && c.loadedId == p.id;
        final groups = permissionGroupsFromManifest(manifest);
        final hasWebui = c.webui[p.id] == true;
        final added = _tokens(consent?['added']);
        final removed = _tokens(consent?['removed']);

        return Scaffold(
          appBar: AppBar(title: Text(name)),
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
                      '${p.id} · v${p.version}',
                      style: TextStyle(
                        fontSize: InkTokens.captionSize,
                        color: InkTheme.muted(b),
                      ),
                    ),
                    if (desc != null) ...[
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
                    const SizedBox(height: 10),
                    Row(
                      children: [
                        InkStatusDot(
                          status: loaded ? InkStatus.success : InkStatus.neutral,
                          label: loaded ? '运行中' : '未运行',
                        ),
                        const SizedBox(width: 14),
                        InkStatusDot(
                          status: !p.healthy ? InkStatus.danger : consentStatus(state),
                          label: !p.healthy ? '不健康' : consentLabel(state),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
              if (!p.healthy) ...[
                const SizedBox(height: 12),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: NoticeBanner(title: '目录不健康', text: p.problem!),
                ),
              ],
              if (_error != null) ...[
                const SizedBox(height: 12),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: NoticeBanner(title: '出错了', text: _error!),
                ),
              ],
              if (_notice != null) ...[
                const SizedBox(height: 12),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: NoticeBanner(title: '提示', text: _notice!, tone: NoticeTone.success),
                ),
              ],
              const SizedBox(height: 8),
              const InkSectionHeader(title: '授权'),
              PageCard(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      _consentSummary(consent, state),
                      style: TextStyle(
                        fontSize: InkTokens.bodySize,
                        height: InkTokens.bodyHeight,
                        color: InkTheme.text(b),
                      ),
                    ),
                    if (state == 'needed') ...[
                      for (final t in added)
                        Padding(
                          padding: const EdgeInsets.only(top: 4),
                          child: Text(
                            '新增：${describePermissionToken(t)}',
                            style: TextStyle(
                              fontSize: 13,
                              height: 1.5,
                              color: InkTheme.warn(b),
                            ),
                          ),
                        ),
                      for (final t in removed)
                        Padding(
                          padding: const EdgeInsets.only(top: 4),
                          child: Text(
                            '移除：${describePermissionToken(t)}',
                            style: TextStyle(
                              fontSize: 13,
                              height: 1.5,
                              color: InkTheme.muted(b),
                            ),
                          ),
                        ),
                    ],
                    if (consentOk) ...[
                      const SizedBox(height: 12),
                      Wrap(
                        spacing: 8,
                        runSpacing: 8,
                        children: [
                          if (state != 'granted')
                            InkButton(
                              label: '同意并加载',
                              tone: InkButtonTone.primary,
                              onPressed: _approve,
                            ),
                          if (state == 'needed')
                            InkButton(label: '拒绝', onPressed: _deny),
                          if (state == 'granted')
                            InkButton(
                              label: '撤销授权',
                              tone: InkButtonTone.danger,
                              onPressed: _revoke,
                            ),
                        ],
                      ),
                    ],
                  ],
                ),
              ),
              const SizedBox(height: 8),
              const InkSectionHeader(title: '权限'),
              if (groups.isEmpty)
                const PageCard(child: Text('这个插件没有声明任何权限。'))
              else
                PageCard(child: PermissionGroupsView(groups: groups)),
              const SizedBox(height: 8),
              const InkSectionHeader(title: '操作'),
              PageCard(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: InkButton(
                            label: hasWebui ? '打开界面' : '没有界面',
                            tone: hasWebui ? InkButtonTone.primary : InkButtonTone.plain,
                            expand: true,
                            onPressed: hasWebui ? _openUi : null,
                          ),
                        ),
                        const SizedBox(width: 12),
                        Expanded(
                          child: InkButton(
                            label: '卸载',
                            tone: InkButtonTone.danger,
                            expand: true,
                            onPressed: _uninstall,
                          ),
                        ),
                      ],
                    ),
                    if (!hasWebui)
                      Padding(
                        padding: const EdgeInsets.only(top: 8),
                        child: Text(
                          '这个插件没有 webui/index.html，不能打开界面。',
                          style: TextStyle(
                            fontSize: InkTokens.captionSize,
                            color: InkTheme.muted(b),
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            ],
          ),
        );
      },
    );
  }
}
