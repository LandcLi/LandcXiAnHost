// 应用壳的托管 UI（D152）：宿主托管的页面/组件，由载体按形态渲染。
//
// 这段脚本只在**应用壳**（landc-app）里注入 —— 作为插件装进别人宿主时，这段脚本
// 不存在（不带入 dist），宿主自己有它的设置入口。所以插件作者**不写任何
// 「当前是插件还是应用」的代码**：只靠在 manifest 里声明 hostedUi
// （kind / placement / showIn）。
//
// 呈现：
//   - 每个托管项一个紧凑「⚙」按钮，默认落在 manifest 声明的 corner（placement）；
//   - **可拖动**到任意位置，松手记住（localStorage，按 pluginId + entry id），下次启动还原
//     —— 这就是「用户自定义显示位置」；
//   - 点击（未拖动）打开托管表单（内容全部来自 hosted_ui_state：manifest.settings +
//     config.json 当前值），保存走 hosted_ui_set_setting（按声明校验）。
(function () {
  var I = window.__TAURI_INTERNALS__;
  if (!I || typeof I.invoke !== 'function') return;

  function ready(fn) {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fn);
    else fn();
  }

  var CSS = [
    ':host { all: initial; }',
    '.bar { position: fixed; z-index: 2147483000; display: flex; gap: 4px; pointer-events: auto; }',
    '.bar-top-right { top: 6px; right: 8px; }',
    '.bar-top-left { top: 6px; left: 8px; }',
    '.bar-bottom-right { bottom: 8px; right: 8px; }',
    '.bar-bottom-left { bottom: 8px; left: 8px; }',
    '.btn { width: 26px; height: 26px; padding: 0; margin: 0; display: flex; align-items: center;',
    '  justify-content: center; border: 1px solid rgba(0,0,0,.16); border-radius: 7px;',
    '  background: rgba(255,255,255,.88); color: #555; font: 15px/1 system-ui, "Segoe UI", "Microsoft YaHei", sans-serif;',
    '  box-shadow: 0 1px 3px rgba(0,0,0,.14); opacity: .72; cursor: grab;',
    '  touch-action: none; user-select: none; -webkit-user-select: none; }',
    '.btn:hover { opacity: 1; background: #fff; color: #222; }',
    '.bar.dragging .btn { cursor: grabbing; opacity: 1; }',
    '.mask { position: fixed; inset: 0; z-index: 2147483001; background: rgba(0,0,0,.35);',
    '  display: flex; align-items: center; justify-content: center; pointer-events: auto; }',
    '.panel { width: 420px; max-width: calc(100vw - 40px); max-height: calc(100vh - 60px);',
    '  overflow: auto; background: #fff; color: #222; border-radius: 10px; padding: 16px 18px;',
    '  font: 13px/1.5 system-ui, "Segoe UI", "Microsoft YaHei", sans-serif;',
    '  box-shadow: 0 10px 30px rgba(0,0,0,.25); }',
    '.title { font-size: 15px; font-weight: 600; margin: 0 0 10px; display: flex; justify-content: space-between; align-items: center; }',
    '.close { border: none; background: none; font-size: 16px; cursor: pointer; color: #666; }',
    '.group { border-top: 1px solid #eee; padding-top: 10px; margin-top: 10px; }',
    '.group:first-of-type { border-top: none; margin-top: 0; padding-top: 0; }',
    '.gname { font-weight: 600; margin-bottom: 6px; }',
    '.row { margin: 8px 0; }',
    '.row label { display: block; margin-bottom: 3px; }',
    '.desc { color: #777; font-size: 12px; margin-top: 2px; }',
    'input[type=text], input[type=number], select { width: 100%; box-sizing: border-box; padding: 5px 7px;',
    '  border: 1px solid #ccc; border-radius: 5px; font: inherit; background: #fff; color: #222; }',
    '.actions { margin-top: 14px; display: flex; justify-content: flex-end; gap: 8px; align-items: center; }',
    '.btn2 { padding: 5px 12px; border: 1px solid #ccc; border-radius: 6px; background: #fff; cursor: pointer; font: inherit; }',
    '.primary { background: #2f6f5e; color: #fff; border-color: #2f6f5e; }',
    '.msg { color: #2f6f5e; font-size: 12px; margin-right: auto; }'
  ].join('\n');

  function make(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    return n;
  }

  function posKey(en) {
    return 'landc.hostedUi.pos.' + en.pluginId + '.' + en.id;
  }

  function placeAt(bar, x, y) {
    var w = bar.offsetWidth || 26;
    var h = bar.offsetHeight || 26;
    x = Math.max(4, Math.min(Math.max(4, window.innerWidth - w - 4), x));
    y = Math.max(4, Math.min(Math.max(4, window.innerHeight - h - 4), y));
    bar.style.position = 'fixed';
    bar.style.left = x + 'px';
    bar.style.top = y + 'px';
    bar.style.right = 'auto';
    bar.style.bottom = 'auto';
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

    // 按 placement 分组（hostedUi[].placement；每个组可整组拖动）
    var groups = {};
    entries.forEach(function (en) {
      var p = en.placement || 'top-right';
      (groups[p] = groups[p] || []).push(en);
    });

    Object.keys(groups).forEach(function (p) {
      var list = groups[p];
      var bar = make('div', 'bar bar-' + p);
      list.forEach(function (en) {
        var btn = make('button', 'btn', '⚙');
        btn.type = 'button';
        btn.title = (en.pluginName || '') + ' · ' + (en.id === 'settings' ? '设置' : en.id) + '（拖动可移动位置）';
        btn.setAttribute('aria-label', btn.title);

        var drag = null;
        btn.addEventListener('pointerdown', function (ev) {
          if (ev.button !== 0) return;
          var r = bar.getBoundingClientRect();
          drag = { sx: ev.clientX, sy: ev.clientY, ox: ev.clientX - r.left, oy: ev.clientY - r.top, moved: false };
          try { btn.setPointerCapture(ev.pointerId); } catch (e) {}
          ev.preventDefault();
        });
        btn.addEventListener('pointermove', function (ev) {
          if (!drag) return;
          var dx = ev.clientX - drag.sx;
          var dy = ev.clientY - drag.sy;
          if (!drag.moved && Math.abs(dx) + Math.abs(dy) < 3) return;
          drag.moved = true;
          bar.classList.add('dragging');
          placeAt(bar, ev.clientX - drag.ox, ev.clientY - drag.oy);
        });
        function finish(ev, cancelled) {
          if (!drag) return;
          var moved = drag.moved;
          drag = null;
          bar.classList.remove('dragging');
          try { btn.releasePointerCapture(ev.pointerId); } catch (e) {}
          if (moved) {
            var r = bar.getBoundingClientRect();
            var pos = JSON.stringify({ left: Math.round(r.left), top: Math.round(r.top) });
            try {
              list.forEach(function (x) { localStorage.setItem(posKey(x), pos); });
            } catch (e) {}
          } else if (!cancelled) {
            // D154：打开前重取一次托管状态。启动时那一份里动态选项（optionsFrom，
            // 如「默认笔记本」）是旧快照 —— 运行期新建的笔记本不会出现在下拉里，
            // 得重启才看得到。取不到就退回旧快照，不要把设置入口弄没。
            I.invoke('hosted_ui_state').then(function (fresh) {
              openDialog(shadow, (fresh && fresh.entries) || entries);
            }).catch(function () {
              openDialog(shadow, entries);
            });
          }
        }
        btn.addEventListener('pointerup', function (ev) { finish(ev, false); });
        btn.addEventListener('pointercancel', function (ev) { finish(ev, true); });
        bar.appendChild(btn);
      });
      shadow.appendChild(bar);

      // 恢复上次拖到的位置（用户自定义位置，记住）
      try {
        for (var i = 0; i < list.length; i++) {
          var saved = JSON.parse(localStorage.getItem(posKey(list[i])) || 'null');
          if (saved && typeof saved.left === 'number' && typeof saved.top === 'number') {
            placeAt(bar, saved.left, saved.top);
            break;
          }
        }
      } catch (e) {}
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
    var old = shadow.querySelector('.mask');
    if (old) old.remove();
    var mask = make('div', 'mask');
    var panel = make('div', 'panel');
    panel.setAttribute('role', 'dialog');
    panel.setAttribute('aria-label', '设置');

    var head = make('div', 'title');
    head.appendChild(make('span', '', '设置'));
    var close = make('button', 'close', '✕');
    close.type = 'button';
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
    var cancel = make('button', 'btn2', '取消');
    cancel.type = 'button';
    cancel.addEventListener('click', function () { mask.remove(); });
    var save = make('button', 'btn2 primary', '保存');
    save.type = 'button';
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
