/// 这个 Flutter 壳的 `host_call` 实现 —— **只有三个只读方法，其余一律明确拒绝**。
///
/// 原来它对任何方法都回 `{'pong': true}`，于是插件调 `plugin.call` 会拿到
/// 「成功」，而目标插件一次都没被调用过。假实现比没有实现更坏：调用方拿着
/// 成功回执继续往下走，问题要到很久以后才以别的形状出现。
///
/// 回复形状与桌面宿主对齐成封套（`{"ok":true,"data":..}` /
/// `{"ok":false,"error":{"code":..,"message":..}}`）：两端同一个 `host_call`，
/// 返回值形状不一样的话，插件就得写两套解析。
///
/// 为什么 `plugin.call` 不是「暂时没接」而是不可用：移动端的 Runtime 一次只
/// 持有**一个** `PluginInstance`（`rt.plugin: Option<..>`），调另一个插件
/// 就意味着把当前这个换下去 —— 那不是「调一下」，是把宿主状态改了。
/// 要做跨插件调用得先有多实例 runtime，那是另一件事。
Map<String, Object?> demoHostCall(String method, Object? params) {
  switch (method) {
    case 'core.ping':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'pong': true, 'host': 'flutter'},
      };
    case 'core.version':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'core': '0.1.0', 'host': 'flutter'},
      };
    case 'core.log':
      return <String, Object?>{
        'ok': true,
        'data': <String, Object?>{'logged': true},
      };
    case 'plugin.call':
      return <String, Object?>{
        'ok': false,
        'error': <String, Object?>{
          'code': 'NOT_SUPPORTED',
          'message': '移动端一次只持有一个插件实例，plugin.call 没有可用实现',
        },
      };
    default:
      return <String, Object?>{
        'ok': false,
        'error': <String, Object?>{
          'code': 'NOT_IMPLEMENTED',
          'message': '这个壳只实现 core.ping / core.version / core.log；$method 没有实现',
        },
      };
  }
}
