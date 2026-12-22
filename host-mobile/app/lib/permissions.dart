/// 权限展示用的纯函数：只做文案映射，**不做任何授权判断** ——
/// 判据在 Rust `host_core::perm` / `grant`，这里改文案不会改变放行结果。
library;

class PermissionGroup {
  const PermissionGroup(this.ns, this.items);
  final String ns;
  final List<String> items;
}

const List<String> kPermissionNsOrder = [
  'db',
  'fs',
  'http',
  'clipboard',
  'notify',
  'kv',
  'plugin',
  'ui',
];

String permissionNsLabel(String ns) {
  switch (ns) {
    case 'db':
      return '数据库';
    case 'fs':
      return '文件';
    case 'http':
      return '网络';
    case 'clipboard':
      return '剪贴板';
    case 'notify':
      return '通知';
    case 'kv':
      return '键值存储';
    case 'plugin':
      return '跨插件调用';
    case 'ui':
      return '界面扩展';
    default:
      return ns;
  }
}

/// 与桌面 `explainPerm` 同一口径：`own` / `own_data_dir` / `*` 是特殊值，
/// `http` 的项是域名，`plugin` 的项是目标插件 id。
String explainPermission(String ns, String perm) {
  if (perm == 'own') return '本插件命名空间内';
  if (perm == 'own_data_dir') return '本插件数据目录';
  if (perm == '*') return '全部（任意）';
  if (ns == 'plugin') return '目标插件：$perm';
  return perm;
}

/// 从 manifest（`install` 回传的 map 或读回的 `manifest.json`）整理出非空权限组。
/// 未知命名空间不吞：manifest 若多出键，照原样列出来让用户看见。
List<PermissionGroup> permissionGroupsFromManifest(Map<String, Object?>? manifest) {
  if (manifest == null) return const [];
  final perms = manifest['permissions'];
  if (perms is! Map) return const [];
  final out = <PermissionGroup>[];
  for (final ns in kPermissionNsOrder) {
    final raw = perms[ns];
    if (raw is List && raw.isNotEmpty) {
      out.add(PermissionGroup(ns, [for (final x in raw) '$x']));
    }
  }
  for (final e in perms.entries) {
    final ns = '${e.key}';
    if (kPermissionNsOrder.contains(ns)) continue;
    final raw = e.value;
    if (raw is List && raw.isNotEmpty) {
      out.add(PermissionGroup(ns, [for (final x in raw) '$x']));
    }
  }
  return out;
}

/// 把授权差异项（Rust 给的 `fs:own` 形状）翻成可读文案；**原样保留 token**，
/// 让用户/排查者能对回 manifest 里的那一行。
String describePermissionToken(String token) {
  final i = token.indexOf(':');
  if (i <= 0) return token;
  final ns = token.substring(0, i);
  final perm = token.substring(i + 1);
  return '$token（${permissionNsLabel(ns)} · ${explainPermission(ns, perm)}）';
}
