(function () {
  console.log('[window] bridge script 启动 pluginId=__PLUGIN_ID__');
  var I = window.__TAURI_INTERNALS__;
  if (!I || typeof I.invoke !== 'function') {
    console.error('[window] __TAURI_INTERNALS__ 不可用，window.host 桥无法建立');
    return;
  }
  var pluginId = __PLUGIN_ID_JSON__;
  window.host = {
    plugin: {
      invoke: function(method, params) {
        return I.invoke('plugin_invoke', { pluginId: pluginId, method: method, params: params });
      }
    },
    config: {
      get: function() {
        return I.invoke('plugin_config_get', { pluginId: pluginId });
      },
      set: function(patch) {
        return I.invoke('plugin_config_set', { pluginId: pluginId, patch: patch });
      },
      getDataPath: function() {
        return I.invoke('plugin_config_get_data_path', { pluginId: pluginId });
      }
    },
    app: {
      getHostInfo: function() {
        return I.invoke('host_get_host_info');
      }
    },
    notification: {
      show: function(title, body) {
        return I.invoke('notification_show', { title: title, body: body });
      }
    }
  };
  console.log('[window] window.host 桥已就绪 pluginId=' + pluginId);
})();
