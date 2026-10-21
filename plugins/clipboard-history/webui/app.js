// 剪贴板历史 WebUI 逻辑
// 通过 window.host.plugin.invoke(method, params) 调 Rust core

const $ = (id) => document.getElementById(id);

const state = {
  typeFilter: '',
  searchQuery: '',
  page: 0,
  pageSize: 50,
  items: [],
};

// SVG 图标库（卡片操作）
const ICONS = {
  pin: `<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><path d="M16 12V4h1V2H7v2h1v8l-2 2v2h5.2v6h1.6v-6H18v-2l-2-2z"/></svg>`,
  pinOutlined: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"><path d="M16 12V4h1V2H7v2h1v8l-2 2v2h5.2v6h1.6v-6H18v-2l-2-2z"/></svg>`,
  copy: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg>`,
  trash: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M3 6h18M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/></svg>`,
};

// ---------- host 调用封装 ----------

async function invoke(method, params = {}) {
  if (!window.host || !window.host.plugin) {
    throw new Error('window.host 不可用（独立窗口需 init script 注入；嵌入窗口需 postMessage 桥）');
  }
  const env = await window.host.plugin.invoke(method, params);
  if (!env.ok) {
    const msg = env.error ? `${env.error.code}: ${env.error.message}` : 'unknown';
    throw new Error(msg);
  }
  return env.data;
}

// ---------- 列表加载 ----------

// 防并发：同一时刻只允许一个 loadList 在跑
let loadingInFlight = false;
let pendingRequest = false;

async function loadList(reset = true) {
  // 已有请求在飞，标记待重新加载（loadList 完成后会自动重跑一次拿最新数据）
  if (loadingInFlight) {
    pendingRequest = true;
    return;
  }
  loadingInFlight = true;
  try {
    if (reset) {
      state.page = 0;
      state.items = [];
    }
    let data;
    if (state.searchQuery) {
      data = await invoke('history.search', { query: state.searchQuery, limit: state.pageSize });
    } else {
      data = await invoke('history.list', {
        limit: state.pageSize,
        offset: state.page * state.pageSize,
        type: state.typeFilter === 'pinned' ? '' : state.typeFilter,
        pinned: state.typeFilter === 'pinned',
      });
    }
    const rows = (data.rows || []);
    if (reset) state.items = rows;
    else state.items = state.items.concat(rows);
    render();
    updateCount();
    $('status').textContent = state.items.length === 0 ? '空空如也' : `已加载 ${state.items.length} 条`;
  } catch (e) {
    showToast('加载失败: ' + e.message, 'error');
    $('status').textContent = '加载失败';
  } finally {
    loadingInFlight = false;
    // 如果在飞行期间又有刷新请求，自动重跑一次
    if (pendingRequest) {
      pendingRequest = false;
      // 不递归，避免深度调用栈
      setTimeout(() => loadList(true), 0);
    }
  }
}

// ---------- 渲染 ----------

function render() {
  const list = $('list');
  if (state.items.length === 0) {
    list.innerHTML = `
      <div class="empty">
        <div class="empty-icon">
          <svg width="72" height="72" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.4">
            <path d="M9 2h6a2 2 0 0 1 2 2v2h2a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h2V4a2 2 0 0 1 2-2z"/>
            <rect x="7" y="11" width="10" height="3" rx="1"/>
          </svg>
        </div>
        <p class="empty-title">${state.searchQuery ? '未找到匹配的历史' : '暂无剪贴板历史'}</p>
        <p class="empty-hint">${state.searchQuery ? '试试其他关键词' : '复制任意文本即可自动收录'}</p>
      </div>
    `;
    return;
  }
  list.innerHTML = state.items.map(renderCard).join('');
  list.querySelectorAll('[data-action]').forEach(btn => {
    btn.addEventListener('click', onCardAction);
  });
}

function renderCard(item) {
  const preview = (item.content || '').slice(0, 200);
  const hasMore = (item.content || '').length > 200;
  const time = formatTime(item.created_at);
  const ct = item.content_type || 'text';
  const tagLabel = item.pinned
    ? `<span class="tag pin">${ICONS.pin}${'置顶'}</span>`
    : `<span class="tag ${ct}">${ct}</span>`;
  const pinBtn = item.pinned
    ? `<button class="icon-btn pin active" data-action="unpin" data-id="${item.id}" title="取消置顶">${ICONS.pin}</button>`
    : `<button class="icon-btn pin" data-action="pin" data-id="${item.id}" title="置顶">${ICONS.pinOutlined}</button>`;
  return `
    <div class="card ${item.pinned ? 'pinned' : ''}">
      <div class="card-header">
        <div class="card-meta">${tagLabel}<span class="time">${time}</span></div>
        <div class="card-actions">
          ${pinBtn}
          <button class="icon-btn" data-action="copy" data-id="${item.id}" title="复制回填到剪贴板">${ICONS.copy}</button>
          <button class="icon-btn danger" data-action="delete" data-id="${item.id}" title="删除">${ICONS.trash}</button>
        </div>
      </div>
      <div class="card-content ${hasMore ? 'has-more' : ''}">${escapeHtml(preview)}</div>
    </div>
  `;
}

function escapeHtml(s) {
  return (s || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function formatTime(ts) {
  if (!ts) return '';
  const d = new Date(ts * 1000);
  const now = new Date();
  const diff = (now - d) / 1000;
  if (diff < 60) return '刚刚';
  if (diff < 3600) return Math.floor(diff / 60) + ' 分钟前';
  if (diff < 86400) return Math.floor(diff / 3600) + ' 小时前';
  if (diff < 86400 * 7) return Math.floor(diff / 86400) + ' 天前';
  const sameYear = d.getFullYear() === now.getFullYear();
  const fmt = sameYear
    ? { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }
    : { year: 'numeric', month: 'short', day: 'numeric' };
  return d.toLocaleString('zh-CN', fmt);
}

// ---------- 卡片操作 ----------

async function onCardAction(e) {
  const btn = e.currentTarget;
  const action = btn.dataset.action;
  const id = parseInt(btn.dataset.id, 10);
  try {
    if (action === 'pin') {
      await invoke('history.pin', { id });
      showToast('已置顶', 'success');
    } else if (action === 'unpin') {
      await invoke('history.unpin', { id });
      showToast('已取消置顶');
    } else if (action === 'copy') {
      await invoke('history.copyBack', { id });
      showToast('已回填到剪贴板', 'success');
    } else if (action === 'delete') {
      await invoke('history.delete', { id });
      showToast('已删除');
    }
    loadList(true);
  } catch (err) {
    showToast('操作失败: ' + err.message, 'error');
  }
}

// ---------- 全局操作 ----------

$('btn-refresh').addEventListener('click', () => loadList(true));

$('btn-clear').addEventListener('click', async () => {
  if (!confirm('清空所有非置顶历史？此操作不可撤销。')) return;
  try {
    await invoke('history.clear');
    showToast('已清空', 'success');
    loadList(true);
  } catch (e) {
    showToast('清空失败: ' + e.message, 'error');
  }
});

// ---------- 搜索 ----------

let searchTimer;
$('search').addEventListener('input', (e) => {
  const v = e.target.value.trim();
  $('search-clear').hidden = !v;
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    state.searchQuery = v;
    loadList(true);
  }, 200);
});

$('search-clear').addEventListener('click', () => {
  $('search').value = '';
  $('search-clear').hidden = true;
  state.searchQuery = '';
  loadList(true);
  $('search').focus();
});

// ---------- 类型 tabs ----------

$('tabs').addEventListener('click', (e) => {
  const tab = e.target.closest('.tab');
  if (!tab) return;
  document.querySelectorAll('.tab').forEach(t => t.classList.remove('active'));
  tab.classList.add('active');
  state.typeFilter = tab.dataset.type;
  loadList(true);
});

// ---------- 配置弹窗 ----------

$('btn-config').addEventListener('click', async () => {
  try {
    const r = await invoke('config.get', { key: 'maxKeep' });
    const v = (r.value && typeof r.value === 'number') ? r.value : 500;
    $('cfg-max-keep').value = v;
  } catch {
    $('cfg-max-keep').value = 500;
  }
  $('config-modal').hidden = false;
});

document.querySelectorAll('[data-close]').forEach(el => {
  el.addEventListener('click', () => { $('config-modal').hidden = true; });
});

$('cfg-save').addEventListener('click', async () => {
  const v = parseInt($('cfg-max-keep').value, 10);
  if (!v || v < 10 || v > 10000) {
    showToast('保留条数应在 10-10000 之间', 'error');
    return;
  }
  try {
    await invoke('config.set', { key: 'maxKeep', value: v });
    showToast('配置已保存', 'success');
    $('config-modal').hidden = true;
  } catch (e) {
    showToast('保存失败: ' + e.message, 'error');
  }
});

// ---------- 工具 ----------

async function updateCount() {
  try {
    const r = await invoke('history.count');
    $('count').textContent = r.count || 0;
  } catch {}
}

function showToast(msg, kind = 'info') {
  const t = document.createElement('div');
  t.className = `toast ${kind}`;
  t.textContent = msg;
  document.body.appendChild(t);
  setTimeout(() => {
    t.style.opacity = '0';
    t.style.transform = 'translate(-50%, 12px)';
    setTimeout(() => t.remove(), 200);
  }, 1800);
}

// ---------- 滚动加载更多 ----------

$('list').addEventListener('scroll', (e) => {
  const el = e.target;
  if (el.scrollHeight - el.scrollTop - el.clientHeight < 100) {
    if (state.items.length > 0 && !state.searchQuery) {
      state.page += 1;
      loadList(false);
    }
  }
});

// ---------- 启动 ----------

document.addEventListener('DOMContentLoaded', () => {
  loadList(true);
  // 每 1.2 秒自动刷新（仅在用户没操作的状态下：无搜索、在第一页）
  // 不限 typeFilter：用户在"文本/链接/代码/置顶"tab 下也能看到新内容
  setInterval(() => {
    // 搜索中：不刷新，避免覆盖用户输入的搜索结果
    if (state.searchQuery) return;
    // 滚动翻页中：不刷新，避免跳回第一页打断用户浏览
    if (state.page !== 0) return;
    // 没有进行中的操作：刷新
    loadList(true);
  }, 1200);
});
