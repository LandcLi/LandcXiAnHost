// 应用壳的托管 UI（D152）：宿主托管的页面/组件，由载体按形态渲染。
//
// 这段脚本只在**应用壳**（landc-app）里注入 —— 作为插件装进别人宿主时，这段脚本
// 不存在，宿主自己有它的设置入口。所以插件作者**不写任何「当前是插件还是应用」的代码**：
// 只靠在 manifest 里声明 hostedUi（kind / placement / showIn）。
//
// 渲染内容全部来自 Rust 命令 hosted_ui_state（manifest.settings + config.json 当前值）；
// 保存走 hosted_ui_set_setting（按 manifest 声明校验）。
(function () {
  var I = window.__TAURI_INTERNALS__;
  if (!I || typeof I.invoke !== 'function') return;

  function ready(fn) {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fn);
    else fn();
  }

  var CSS = [
    ':host { all: initial; }',
    '.bar { position: fixed; z-index: 2147483000; display: flex; gap: 6px; pointer-events: auto; }',
    '.bar-top-right { top: 8px; right: 12px; }',
    '.bar-top-left { top: 8px; left: 12px; }',
    '.bar-bottom-right { bottom: 12px; right: 12px; }',
    '.bar-bottom-left { bottom: 12px; left: 12px; }',
    '.btn { font: 12px/1.4 system-ui, "Segoe UI", "Microsoft YaHei", sans-serif; padding: 4px 10px;',
    '  border: 1px solid rgba(0,0,0,.18); border-radius: 6px; background: rgba(255,255,255,.92);',
    '  color: #222; cursor: pointer; box-shadow: 0 1px 3px rgba(0,0,0,.12); }',
    '.btn:hover { background: #fff; }',
    '.mask { position: fixed; inset: 0; z-index: 2147483001; background: rgba(0,0,0,.35);',
    '  display: flex; align-items: center; justify-content: center; pointer-events: auto; }',
    '.panel { width: 420px; max-width: calc(100vw - 40px); max-height: calc(100vh - 60px);',
    '  overflow: auto; background: #fff; color: #222; border-radius: 10px; padding: 16px 18px;',
    '  font: 13px/1.5 system-ui, "Segoe UI", "Microsoft YaHei", sans-serif;',
    '  box-shadow: 0 10px 30px rgba(0,0,0,.25); }',
    '.title { font-size: 15px; font-weight: 600; margin: 0 0 10px; display: flex; justify-content: space-between; }',
    '.close { border: none; background: none; font-size: 16px; cursor: pointer; color: #666; }',
    '.group { border-top: 1px solid #eee; padding-top: 10px; margin-top: 10px; }',
    '.group:first-of-type { border-top: none; margin-top: 0; padding-top: 0; }',
    '.gname { font-weight: 600; margin-bottom: 6px; }',
    '.row { margin: 8px 0; }',
    '.row label { display: block; margin-bottom: 3px; }',
    '.desc { color: #777; font-size: 12px; margin-top: 2px; }',
    'input[type=text], input[type=number], select { width: 100%; box-sizing: border-box; padding: 5px 7px;',
    '  border: 1px solid #ccc; border-radius: 5px; font: inherit; }',
    '.actions { margin-top: 14px; display: flex; justify-content: flex-end; gap: 8px; }',
    '.primary { background: #2f6f5e; color: #fff; border-color: #2f6f5e; }',
    '.msg { color: #2f6f5e; font-size: 12px; margin-right: auto; align-self: center; }'
  ].join('\n');

  function make(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    return n;
  }

  ready(function () {
    I.invoke('hosted_ui_state').then(function (state) {
      var entries = (state && state.entries) || [];
      if (!entries.length) return;
      init(entries);
    }).catch(function (e) {
      console.error('[hosted-ui] 读取托管 UI 失败：', e);
    });
  });

  function init(entries) {
    var host = document.createElement('div');
    host.id = '__landc_hosted_ui__';
    (document.documentElement || document.body).appendChild(host);
    var shadow = host.attachShadow({ mode: 'open' });
    var style = document.createElement('style');
    style.textContent = CSS;
    shadow.appendChild(style);

    // 按 placement 分组（hostedUi[].placement；默认右上角）
    var groups = {};
    entries.forEach(function (en) {
      var p = en.placement || 'top-right';
      (groups[p] = groups[p] || []).push(en);
    });
    Object.keys(groups).forEach(function (p) {
      var bar = make('div', 'bar bar-' + p);
      groups[p].forEach(function (en) {
        var btn = make('button', 'btn', '⚙ ' + (en.pluginName || en.pluginId || '设置'));
        btn.title = (en.pluginName || '') + ' · 设置';
        btn.addEventListener('click', function () { openDialog(shadow, entries); });
        bar.appendChild(btn);
      });
      shadow.appendChild(bar);
    });
  }

  function valueOfField(item, value) {
    var t = item.type;
    if (t === 'boolean') return !!value;
    if (t === 'number') {
      var n = Number(value);
      return isNaN(n) ? 0 : n;
    }
    return value === undefined || value === null ? '' : String(value);
  }

  function openDialog(shadow, entries) {
    var mask = make('div', 'mask');
    var panel = make('div', 'panel');
    var head = make('div', 'title');
    head.appendChild(make('span', '', '设置'));
    var close = make('button', 'close', '✕');
    close.addEventListener('click', function () { mask.remove(); });
    head.appendChild(close);
    panel.appendChild(head);

    var inputs = [];
    entries.forEach(function (en) {
      var settings = en.settings || [];
      if (!settings.length) return;
      var group = make('div', 'group');
      group.appendChild(make('div', 'gname', en.pluginName || en.pluginId));
      settings.forEach(function (sv) {
        var item = sv.item || {};
        var row = make('div', 'row');
        var id = 'hui-' + en.id + '-' + en.pluginId + '-' + item.key;
        var label = make('label', '', item.title || item.key);
        label.setAttribute('for', id);
        row.appendChild(label);

        var cur = sv.value;
        if (item.type === 'select') {
          var sel = document.createElement('select');
          sel.id = id;
          (item.options || []).forEach(function (o) {
            var opt = document.createElement('option');
            opt.value = o.value;
            opt.textContent = o.label || o.value;
            sel.appendChild(opt);
          });
          sel.value = cur === undefined || cur === null ? '' : String(cur);
          row.appendChild(sel);
          inputs.push({ pluginId: en.pluginId, key: item.key, el: sel, kind: 'select' });
        } else if (item.type === 'boolean') {
          var cb = document.createElement('input');
          cb.type = 'checkbox';
          cb.id = id;
          cb.checked = valueOfField(item, cur);
          row.appendChild(cb);
          inputs.push({ pluginId: en.pluginId, key: item.key, el: cb, kind: 'boolean' });
        } else if (item.type === 'number') {
          var num = document.createElement('input');
          num.type = 'number';
          num.id = id;
          if (item.min !== undefined && item.min !== null) num.min = item.min;
          if (item.max !== undefined && item.max !== null) num.max = item.max;
          num.value = valueOfField(item, cur);
          row.appendChild(num);
          inputs.push({ pluginId: en.pluginId, key: item.key, el: num, kind: 'number' });
        } else {
          var txt = document.createElement('input');
          txt.type = 'text';
          txt.id = id;
          txt.value = valueOfField(item, cur);
          row.appendChild(txt);
          inputs.push({ pluginId: en.pluginId, key: item.key, el: txt, kind: 'string' });
        }
        if (item.description) row.appendChild(make('div', 'desc', item.description));
        group.appendChild(row);
      });
      panel.appendChild(group);
    });

    var actions = make('div', 'actions');
    var msg = make('span', 'msg', '');
    actions.appendChild(msg);
    var cancel = make('button', 'btn', '取消');
    cancel.addEventListener('click', function () { mask.remove(); });
    var save = make('button', 'btn primary', '保存');
    save.addEventListener('click', function () {
      msg.textContent = '保存中…';
      var jobs = inputs.map(function (f) {
        var v;
        if (f.kind === 'boolean') v = !!f.el.checked;
        else if (f.kind === 'number') { v = Number(f.el.value); if (isNaN(v)) v = 0; }
        else v = f.el.value;
        return I.invoke('hosted_ui_set_setting', { pluginId: f.pluginId, key: f.key, value: v });
      });
      Promise.all(jobs).then(function () {
        msg.textContent = '已保存（下次打开界面生效）';
        setTimeout(function () { mask.remove(); }, 500);
      }).catch(function (e) {
        msg.textContent = '保存失败：' + (e && e.message ? e.message : e);
      });
    });
    actions.appendChild(cancel);
    actions.appendChild(save);
    panel.appendChild(actions);

    mask.appendChild(panel);
    shadow.appendChild(mask);
    mask.addEventListener('click', function (ev) { if (ev.target === mask) mask.remove(); });
  }
})();
