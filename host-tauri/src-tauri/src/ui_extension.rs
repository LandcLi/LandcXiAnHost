// ui_extension.rs — 宿主 UI 扩展点注册表
//
// 设计目标：插件可以通过 host_call("ui.<component>.<action>", params) 在宿主 UI 上
// 注册常驻元素（状态栏项 / 面板 / 侧边栏视图 / 工具栏按钮），宿主统一渲染，
// 插件代码最小化、UI 风格统一、扩展性强。
//
// 数据流：
//   1. 插件 plugin_init_v3 后调 host_call("ui.statusBar.create", {...})
//   2. host_api::ui_op 写入 UiRegistry（Mutex 保护）
//   3. 前端通过 Tauri command host_shell_get_ui_state polling 拉取快照
//   4. 前端渲染状态栏项
//   5. 用户点击 → 前端调 host_shell_status_bar_click(plugin_id, item_id)
//      → 宿主 plugin_invoke(plugin_id, item.command, {})
//
// 鲁棒性：
//   - 插件卸载/deactivate 时调 clear_plugin(plugin_id) 清理所有 UI 元素
//   - 同插件同 id 的 create 等同 update（幂等）
//   - command 字段是插件方法名，路由到 plugin_invoke；方法不存在则静默忽略 + 记日志

use serde::{Deserialize, Serialize};

/// 状态栏项（VSCode 风格）
/// 一行一字符 / 短文本，左/右两区，按 priority 排序（越大越靠近中心）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusBarItem {
    /// 注册者插件 id（宿主填充，插件 create 时无需传）
    pub plugin_id: String,
    /// 插件自定义 id（同 plugin 内唯一即可）
    pub item_id: String,
    /// "left" | "right"
    pub alignment: String,
    /// 优先级，越大越靠近中心。默认 0
    pub priority: i32,
    /// 显示文本。支持简单图标语法 "$(icon-name)"（前端解析）
    pub text: String,
    /// 鼠标悬停提示
    pub tooltip: String,
    /// 点击时调用的插件方法名（路由到 plugin_invoke）
    pub command: String,
    /// 颜色风格："default" | "info" | "warning" | "error"
    pub color: String,
    /// 是否可见
    pub visible: bool,
}

/// 底部面板 dock 项（VSCode 终端 / 输出 / 问题 风格）
///
/// 插件在底部区域注册一个面板，宿主以 tab 形式渲染头部，
/// 内容区为 iframe（srcdoc 代理 panel entry HTML）。
///
/// 数据流：
///   1. 插件 manifest 静态声明 panels 数组 → 加载时自动注册
///   2. 或运行时 host_call("ui.panel.create", {...}) 动态注册
///   3. 前端 polling UiState → 渲染 tab 头 + iframe
///   4. 用户点 tab → 前端调 host_shell_get_plugin_panel_html 取 srcdoc → 切 iframe
///   5. 用户点关闭/最小化 → 前端调 host_shell_panel_action → 路由 plugin_invoke
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Panel {
    pub plugin_id: String,
    pub panel_id: String,
    /// tab 标题
    pub title: String,
    /// tab 图标（支持 $(icon-name) 语法，阶段 2 用 emoji）
    pub icon: String,
    /// 面板内容 HTML 的相对路径（相对插件 webui 目录）
    /// 宿主读取 + 代理内联（同嵌入打开机制）
    pub entry: String,
    /// 默认高度（px），dock 高度按所有面板最大值决定
    pub default_height: u32,
    /// 是否允许用户关闭（隐藏到 tab 头消失）
    pub can_close: bool,
    /// 是否允许最小化（高度收为 0）
    pub can_minimize: bool,
    /// 是否可见（tab 头是否显示）
    pub visible: bool,
    /// 是否最小化（dock 区域高度为 0，但 tab 头还在）
    pub minimized: bool,
    /// 当前是否激活（dock 同时只能激活一个面板）
    pub active: bool,
}

/// 整个 UI 扩展点注册表
/// 后续阶段会扩展 sideBars / toolBars 字段
pub struct UiRegistry {
    pub status_bar: Vec<StatusBarItem>,
    pub panels: Vec<Panel>,
}

impl UiRegistry {
    pub fn new() -> Self {
        Self { status_bar: Vec::new(), panels: Vec::new() }
    }

    /// 创建/更新状态栏项（按 plugin_id + item_id 幂等）
    pub fn status_bar_upsert(&mut self, item: StatusBarItem) {
        if let Some(existing) = self.status_bar.iter_mut().find(|i| i.plugin_id == item.plugin_id && i.item_id == item.item_id) {
            *existing = item;
        } else {
            self.status_bar.push(item);
        }
    }

    /// 更新部分字段（只传哪几个改哪几个）
    pub fn status_bar_patch(
        &mut self,
        plugin_id: &str,
        item_id: &str,
        text: Option<String>,
        tooltip: Option<String>,
        color: Option<String>,
        visible: Option<bool>,
        priority: Option<i32>,
        alignment: Option<String>,
    ) -> bool {
        let Some(item) = self.status_bar.iter_mut().find(|i| i.plugin_id == plugin_id && i.item_id == item_id) else {
            return false;
        };
        if let Some(t) = text { item.text = t; }
        if let Some(t) = tooltip { item.tooltip = t; }
        if let Some(c) = color { item.color = c; }
        if let Some(v) = visible { item.visible = v; }
        if let Some(p) = priority { item.priority = p; }
        if let Some(a) = alignment { item.alignment = a; }
        true
    }

    /// 删除一个状态栏项
    pub fn status_bar_remove(&mut self, plugin_id: &str, item_id: &str) -> bool {
        let before = self.status_bar.len();
        self.status_bar.retain(|i| !(i.plugin_id == plugin_id && i.item_id == item_id));
        self.status_bar.len() < before
    }

    /// 清理某插件注册的所有 UI 元素（deactivate / uninstall 时调）
    pub fn clear_plugin(&mut self, plugin_id: &str) {
        self.status_bar.retain(|i| i.plugin_id != plugin_id);
        self.panels.retain(|i| i.plugin_id != plugin_id);
    }

    // ---------- Panel ----------

    /// 创建/更新面板（按 plugin_id + panel_id 幂等）
    pub fn panel_upsert(&mut self, panel: Panel) {
        if let Some(existing) = self.panels.iter_mut().find(|p| p.plugin_id == panel.plugin_id && p.panel_id == panel.panel_id) {
            // 保留 active 状态（避免重新注册覆盖当前激活）
            let was_active = existing.active;
            *existing = panel;
            existing.active = was_active;
        } else {
            // 新建的面板默认非激活（除非明确要求）
            self.panels.push(panel);
        }
    }

    /// 更新部分字段
    pub fn panel_patch(
        &mut self,
        plugin_id: &str,
        panel_id: &str,
        title: Option<String>,
        icon: Option<String>,
        visible: Option<bool>,
        minimized: Option<bool>,
        default_height: Option<u32>,
    ) -> bool {
        let Some(p) = self.panels.iter_mut().find(|p| p.plugin_id == plugin_id && p.panel_id == panel_id) else {
            return false;
        };
        if let Some(t) = title { p.title = t; }
        if let Some(i) = icon { p.icon = i; }
        if let Some(v) = visible { p.visible = v; }
        if let Some(m) = minimized { p.minimized = m; }
        if let Some(h) = default_height { p.default_height = h; }
        true
    }

    /// 显示面板（tab 出现 + 激活为当前 + 取消最小化）
    /// 会先把其他面板的 active 置为 false
    pub fn panel_show(&mut self, plugin_id: &str, panel_id: &str) -> bool {
        let mut found = false;
        for p in self.panels.iter_mut() {
            if p.plugin_id == plugin_id && p.panel_id == panel_id {
                p.visible = true;
                p.minimized = false;
                p.active = true;
                found = true;
            } else {
                p.active = false;
            }
        }
        found
    }

    /// 隐藏面板（tab 消失 + 取消激活）
    pub fn panel_hide(&mut self, plugin_id: &str, panel_id: &str) -> bool {
        let mut found = false;
        for p in self.panels.iter_mut() {
            if p.plugin_id == plugin_id && p.panel_id == panel_id {
                p.visible = false;
                p.active = false;
                found = true;
            }
        }
        // 如果隐藏的是当前激活，自动激活下一个可见的
        if found {
            if !self.panels.iter().any(|p| p.active && p.visible) {
                if let Some(next) = self.panels.iter_mut().find(|p| p.visible) {
                    next.active = true;
                }
            }
        }
        found
    }

    /// 切换激活（点击 tab 头时调）
    pub fn panel_activate(&mut self, plugin_id: &str, panel_id: &str) -> bool {
        let mut found = false;
        for p in self.panels.iter_mut() {
            if p.plugin_id == plugin_id && p.panel_id == panel_id && p.visible {
                p.active = true;
                p.minimized = false;
                found = true;
            } else {
                p.active = false;
            }
        }
        found
    }

    /// 最小化（高度收为 0，tab 头保留，激活状态保留）
    pub fn panel_minimize(&mut self, plugin_id: &str, panel_id: &str) -> bool {
        for p in self.panels.iter_mut() {
            if p.plugin_id == plugin_id && p.panel_id == panel_id {
                p.minimized = true;
                return true;
            }
        }
        false
    }

    /// 删除面板
    pub fn panel_remove(&mut self, plugin_id: &str, panel_id: &str) -> bool {
        let before = self.panels.len();
        self.panels.retain(|p| !(p.plugin_id == plugin_id && p.panel_id == panel_id));
        let removed = self.panels.len() < before;
        // 如果删除的是当前激活，自动激活下一个
        if removed && !self.panels.iter().any(|p| p.active && p.visible) {
            if let Some(next) = self.panels.iter_mut().find(|p| p.visible) {
                next.active = true;
            }
        }
        removed
    }

    /// 状态栏快照（按 alignment 分组 + priority 降序排序）
    pub fn status_bar_snapshot(&self) -> StatusBarSnapshot {
        let mut left: Vec<StatusBarItem> = Vec::new();
        let mut right: Vec<StatusBarItem> = Vec::new();
        for item in &self.status_bar {
            if !item.visible { continue; }
            if item.alignment == "right" {
                right.push(item.clone());
            } else {
                left.push(item.clone());
            }
        }
        // left: priority 大的靠右（靠近中心）；right: priority 大的靠左（靠近中心）
        left.sort_by(|a, b| b.priority.cmp(&a.priority));
        right.sort_by(|a, b| b.priority.cmp(&a.priority));
        StatusBarSnapshot { left, right }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusBarSnapshot {
    pub left: Vec<StatusBarItem>,
    pub right: Vec<StatusBarItem>,
}

/// 给前端的 Panel 快照（只暴露 visible 的，按注册顺序）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelSnapshot {
    pub panels: Vec<Panel>,
    /// 当前激活的 panel（plugin_id, panel_id）
    pub active: Option<(String, String)>,
    /// 是否有面板处于最小化状态
    pub has_minimized: bool,
}

/// 给前端的完整 UI 快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiState {
    pub status_bar: StatusBarSnapshot,
    pub panels: PanelSnapshot,
}

impl UiRegistry {
    pub fn snapshot(&self) -> UiState {
        let visible: Vec<Panel> = self.panels.iter()
            .filter(|p| p.visible)
            .cloned()
            .collect();
        let active = visible.iter().find(|p| p.active)
            .map(|p| (p.plugin_id.clone(), p.panel_id.clone()));
        let has_minimized = visible.iter().any(|p| p.minimized);
        UiState {
            status_bar: self.status_bar_snapshot(),
            panels: PanelSnapshot { panels: visible, active, has_minimized },
        }
    }
}
