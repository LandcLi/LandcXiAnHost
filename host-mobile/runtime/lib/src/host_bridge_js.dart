/// 移动端宿主桥（D130）：给插件界面注入与**桌面同名**的 `window.host`。
///
/// # 为什么是「同名」而不是「另设计一套」
///
/// 插件的 `webui/index.html` 里写的是 `window.host.plugin.invoke(method, params)`，
/// 它不知道底下是 Tauri 的 `__TAURI_INTERNALS__` 还是 Flutter 的 `JavaScriptChannel`。
/// 那行代码两端一字不改 —— 这就是「一个包双端」的全部内容（D125 的形态题）。
///
/// # 为什么桥要前置进 HTML，而不是等页面开始加载再注入
///
/// 插件脚本是同步取 `var host = window.host` 的（在 DOMContentLoaded 之前）。
/// `webview_flutter` 的 `onPageStarted` + `runJavaScript` 不保证早于文档里的脚本，
/// 一旦晚到就是 `host` 为 undefined、界面直接报「桥未注入」。
/// 所以由宿主把桥 `<script>` 拼到 HTML 最前面再 `loadHtmlString` —— 时序上必然先到。
///
/// # 通道协议
///
/// JS → Dart：`HostBridge.postMessage(JSON.stringify({id, method, params}))`
/// Dart → JS：`window.__hostResolve(id, JSON.stringify(envelope))`
///
/// `id` 是必要的：`JavaScriptChannel` 是单向的，没有 id 就没法把回包配回各自的 Promise。
library;

/// 默认通道名。Dart 侧 `JavaScriptChannel(name: kHostBridgeChannel)` 必须同名。
const String kHostBridgeChannel = 'HostBridge';

/// 注入用的桥脚本。`pluginId` 目前不参与前端逻辑（后端按 Dart 侧传入的 id 路由），
/// 保留成参数是为了与桌面 `build_plugin_bridge_script(plugin_id)` 的形状一致。
String hostBridgeScript(String pluginId) {
  final pid = pluginId.replaceAll(r'\', r'\\').replaceAll("'", r"\'");
  return '''
(function () {
  if (window.host && window.host.plugin) return;   // 宿主可能已经注入过（重载场景）
  var pluginId = '$pid';
  var pending = {};
  var seq = 0;

  function rejectNoChannel() {
    return Promise.reject(new Error('宿主通道不可用：window.$kHostBridgeChannel.postMessage 缺失'));
  }

  function send(method, params) {
    var ch = window.$kHostBridgeChannel;
    if (!ch || typeof ch.postMessage !== 'function') return rejectNoChannel();
    return new Promise(function (resolve, reject) {
      var id = ++seq;
      pending[id] = { resolve: resolve, reject: reject };
      try {
        ch.postMessage(JSON.stringify({ id: id, method: method, params: params || {} }));
      } catch (e) {
        delete pending[id];
        reject(e);
      }
    });
  }

  // Dart 侧处理完必须回调这个；不回就是界面永远转圈。
  window.__hostResolve = function (id, json) {
    var p = pending[id];
    if (!p) return;
    delete pending[id];
    try { p.resolve(JSON.parse(json)); } catch (e) { p.reject(e); }
  };

  // 与桌面 `build_plugin_bridge_script` 逐字段对齐：plugin / config / app。
  // config 与 app 在移动端尚无对应实现，**返回错误的信封**而不是 reject ——
  // 插件的 `call()` 认信封形状，reject 会让它走 catch 分支、丢掉错误码。
  function notImplemented(what) {
    return Promise.resolve({
      ok: false,
      error: { code: 'NOT_IMPLEMENTED', message: what + ' 在移动端尚未实现' }
    });
  }

  window.host = {
    plugin: {
      invoke: function (method, params) { return send(method, params); }
    },
    config: {
      get: function () { return notImplemented('config.get'); },
      set: function () { return notImplemented('config.set'); },
      getDataPath: function () { return notImplemented('config.getDataPath'); }
    },
    app: {
      getHostInfo: function () { return notImplemented('app.getHostInfo'); }
    },
    // 便于探针断言「这次是移动端桥」而非桌面桥
    __bridge: 'flutter-webview',
    __pluginId: pluginId
  };
})();
''';
}
