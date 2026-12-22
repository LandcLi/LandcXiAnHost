// ignore_for_file: deprecated_member_use
// D163：壳统一用 flutter/material（landc_kit_ui 基于它），不引 material_ui。
import 'package:flutter/material.dart';
import 'package:landc_kit_ui/landc_kit_ui.dart';

import '../permissions.dart';

enum NoticeTone { danger, success, neutral }

/// 页面里的卡片：左右留 16 边距，其余交给 InkSurface（12 圆角 + 1px 线）。
class PageCard extends StatelessWidget {
  const PageCard({
    super.key,
    required this.child,
    this.padding = const EdgeInsets.all(12),
    this.onTap,
  });

  final Widget child;
  final EdgeInsetsGeometry padding;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16),
      child: InkSurface(padding: padding, onTap: onTap, child: child),
    );
  }
}

/// 页内提示横幅。颜色只用 token 的语义色（danger / success / muted），
/// 不接收任意颜色 —— 「接任意色值就等于没有语义」。
class NoticeBanner extends StatelessWidget {
  const NoticeBanner({
    super.key,
    required this.text,
    this.title,
    this.tone = NoticeTone.danger,
  });

  final String text;
  final String? title;
  final NoticeTone tone;

  @override
  Widget build(BuildContext context) {
    final b = Theme.of(context).brightness;
    final Color color;
    switch (tone) {
      case NoticeTone.danger:
        color = InkTheme.danger(b);
      case NoticeTone.success:
        color = InkTheme.success(b);
      case NoticeTone.neutral:
        color = InkTheme.accent(b);
    }
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: InkTheme.panel(b),
        borderRadius: BorderRadius.circular(InkTokens.radiusCard),
        border: Border.all(color: color.withValues(alpha: 0.55)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (title != null) ...[
            Text(
              title!,
              style: TextStyle(
                fontSize: InkTokens.bodySize,
                fontWeight: FontWeight.w600,
                color: color,
              ),
            ),
            const SizedBox(height: 4),
          ],
          Text(
            text,
            style: TextStyle(
              fontSize: 13,
              height: 1.5,
              color: InkTheme.text(b),
            ),
          ),
        ],
      ),
    );
  }
}

/// 权限清单（安装确认页与详情页共用）：按命名空间分组，项内是中文说明。
class PermissionGroupsView extends StatelessWidget {
  const PermissionGroupsView({super.key, required this.groups});

  final List<PermissionGroup> groups;

  @override
  Widget build(BuildContext context) {
    final b = Theme.of(context).brightness;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (var i = 0; i < groups.length; i++) ...[
          if (i > 0) const Divider(height: 20),
          Row(
            children: [
              Expanded(
                child: Text(
                  permissionNsLabel(groups[i].ns),
                  style: TextStyle(
                    fontSize: InkTokens.bodySize,
                    fontWeight: FontWeight.w600,
                    color: InkTheme.text(b),
                  ),
                ),
              ),
              InkBadge(label: '${groups[i].items.length} 项'),
            ],
          ),
          const SizedBox(height: 4),
          for (final item in groups[i].items)
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Text(
                '· ${explainPermission(groups[i].ns, item)}',
                style: TextStyle(
                  fontSize: InkTokens.bodySize,
                  height: InkTokens.bodyHeight,
                  color: InkTheme.text(b),
                ),
              ),
            ),
        ],
      ],
    );
  }
}

/// 授权三态 → 状态语义色。未知值原样按 neutral，不吞。
InkStatus consentStatus(String? state) {
  switch (state) {
    case 'granted':
      return InkStatus.success;
    case 'denied':
      return InkStatus.danger;
    case 'needed':
      return InkStatus.warn;
    default:
      return InkStatus.neutral;
  }
}

String consentLabel(String? state) {
  switch (state) {
    case 'granted':
      return '已授权';
    case 'denied':
      return '已拒绝';
    case 'needed':
      return '需确认';
    default:
      return '状态未知';
  }
}
