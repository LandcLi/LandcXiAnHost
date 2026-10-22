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
#[serde(rename_all = "camelCase")]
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
#[serde(rename_all = "camelCase")]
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

/// 侧边栏视图入口（VSCode Explorer / Search / Git 风格）
///
/// 插件在宿主侧边栏注册一个视图入口，宿主以图标按钮形式展示在活动栏，
/// 点击后切换到该视图的 iframe srcdoc 内容。
///
/// 与面板 dock 的差异：
///   - 面板 dock：底部常驻，多面板 tab 切换；适合命令行/输出/通知类
///   - 侧边栏视图：左侧常驻视图切换，单视图独占侧边栏区域；适合文件树/搜索/资源管理
///
/// 数据流：
///   1. 插件 manifest 静态声明 sidebarViews 数组 → 加载时自动注册
///   2. 或运行时 host_call("ui.sidebar.registerView", {...}) 动态注册
///   3. 前端 polling UiState → 活动栏渲染视图入口图标
///   4. 用户点图标 → 前端调 host_shell_sidebar_action(activateView) →
///      UiRegistry.sidebar_activate（激活该视图 + 取消其他）
///   5. 前端拉 host_shell_get_plugin_sidebar_view_html → iframe srcdoc 渲染
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarView {
    pub plugin_id: String,
    pub view_id: String,
    /// 视图标题（侧边栏顶部显示）
    pub title: String,
    /// 活动栏图标（支持 $(icon-name) 语法）
    pub icon: String,
    /// 视图内容 HTML 文件相对路径（相对插件 webui 目录）
    pub entry: String,
    /// 徽章数字（如未读数 / 文件数），None 不显示
    pub badge: Option<u32>,
    /// 是否可见（活动栏图标是否显示）
    pub visible: bool,
    /// 当前是否激活
    pub active: bool,
    /// 显示顺序（按 priority 升序，活动栏从上到下）
    pub priority: i32,
}

/// 顶部工具栏按钮（VSCode 工具栏风格）
///
/// 插件在宿主顶部工具栏注册一个按钮，宿主以图标按钮形式展示，
/// 点击触发插件指定的 command 方法。
///
/// 与状态栏的差异化定位：
///   - 状态栏：底部一行短文本，常驻信息展示
///   - 工具栏：顶部图标按钮区，常驻操作触发
///
/// 数据流：
///   1. 插件通过 host_call("ui.toolbar.addButton", {...) 注册按钮
///   2. 前端 polling UiState → 顶部工具栏渲染按钮
///   3. 用户点按钮 → 前端调 host_shell_toolbar_click → plugin_invoke(command)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolbarButton {
    pub plugin_id: String,
    pub button_id: String,
    /// 按钮文字（与 icon 二选一或同时显示）
    pub label: String,
    /// 按钮图标（支持 $(icon-name) 语法）
    pub icon: String,
    /// 鼠标悬停提示
    pub tooltip: String,
    /// 点击时调用的插件方法名
    pub command: String,
    /// "left" | "right"，left 靠近主标题，right 靠近操作按钮
    pub alignment: String,
    /// 优先级，越大越靠近中心。默认 0
    pub priority: i32,
    /// 是否可见
    pub visible: bool,
}

/// 整个 UI 扩展点注册表
pub struct UiRegistry {
    pub status_bar: Vec<StatusBarItem>,
    pub panels: Vec<Panel>,
    pub sidebar_views: Vec<SidebarView>,
    pub toolbar_buttons: Vec<ToolbarButton>,
}

impl UiRegistry {
    pub fn new() -> Self {
        Self {
            status_bar: Vec::new(),
            panels: Vec::new(),
            sidebar_views: Vec::new(),
            toolbar_buttons: Vec::new(),
        }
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
        self.sidebar_views.retain(|i| i.plugin_id != plugin_id);
        self.toolbar_buttons.retain(|i| i.plugin_id != plugin_id);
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

    // ---------- SidebarView ----------

    /// 创建/更新侧边栏视图（按 plugin_id + view_id 幂等）
    pub fn sidebar_upsert(&mut self, view: SidebarView) {
        if let Some(existing) = self.sidebar_views.iter_mut().find(|v| v.plugin_id == view.plugin_id && v.view_id == view.view_id) {
            let was_active = existing.active;
            *existing = view;
            existing.active = was_active;
        } else {
            self.sidebar_views.push(view);
        }
    }

    /// 更新部分字段（badge / title / icon / visible / priority）
    pub fn sidebar_patch(
        &mut self,
        plugin_id: &str,
        view_id: &str,
        title: Option<String>,
        icon: Option<String>,
        badge: Option<Option<u32>>,
        visible: Option<bool>,
        priority: Option<i32>,
    ) -> bool {
        let Some(v) = self.sidebar_views.iter_mut().find(|v| v.plugin_id == plugin_id && v.view_id == view_id) else {
            return false;
        };
        if let Some(t) = title { v.title = t; }
        if let Some(i) = icon { v.icon = i; }
        // badge=Some(None) 表示清空徽章，badge=Some(Some(n)) 表示设置
        if let Some(b) = badge { v.badge = b; }
        if let Some(vis) = visible { v.visible = vis; }
        if let Some(p) = priority { v.priority = p; }
        true
    }

    /// 激活侧边栏视图（取消其他视图的 active 状态）
    pub fn sidebar_activate(&mut self, plugin_id: &str, view_id: &str) -> bool {
        let mut found = false;
        for v in self.sidebar_views.iter_mut() {
            if v.plugin_id == plugin_id && v.view_id == view_id && v.visible {
                v.active = true;
                found = true;
            } else {
                v.active = false;
            }
        }
        found
    }

    /// 取消激活（关闭侧边栏视图）
    pub fn sidebar_deactivate(&mut self, plugin_id: &str, view_id: &str) -> bool {
        for v in self.sidebar_views.iter_mut() {
            if v.plugin_id == plugin_id && v.view_id == view_id {
                v.active = false;
                return true;
            }
        }
        false
    }

    /// 删除侧边栏视图
    pub fn sidebar_remove(&mut self, plugin_id: &str, view_id: &str) -> bool {
        let before = self.sidebar_views.len();
        self.sidebar_views.retain(|v| !(v.plugin_id == plugin_id && v.view_id == view_id));
        let removed = self.sidebar_views.len() < before;
        if removed && !self.sidebar_views.iter().any(|v| v.active) {
            // 自动激活下一个可见视图
            if let Some(next) = self.sidebar_views.iter_mut().find(|v| v.visible) {
                next.active = true;
            }
        }
        removed
    }

    // ---------- ToolbarButton ----------

    /// 创建/更新工具栏按钮（按 plugin_id + button_id 幂等）
    pub fn toolbar_upsert(&mut self, btn: ToolbarButton) {
        if let Some(existing) = self.toolbar_buttons.iter_mut().find(|b| b.plugin_id == btn.plugin_id && b.button_id == btn.button_id) {
            *existing = btn;
        } else {
            self.toolbar_buttons.push(btn);
        }
    }

    /// 更新部分字段
    pub fn toolbar_patch(
        &mut self,
        plugin_id: &str,
        button_id: &str,
        label: Option<String>,
        icon: Option<String>,
        tooltip: Option<String>,
        visible: Option<bool>,
        priority: Option<i32>,
        alignment: Option<String>,
    ) -> bool {
        let Some(b) = self.toolbar_buttons.iter_mut().find(|b| b.plugin_id == plugin_id && b.button_id == button_id) else {
            return false;
        };
        if let Some(l) = label { b.label = l; }
        if let Some(i) = icon { b.icon = i; }
        if let Some(t) = tooltip { b.tooltip = t; }
        if let Some(v) = visible { b.visible = v; }
        if let Some(p) = priority { b.priority = p; }
        if let Some(a) = alignment { b.alignment = a; }
        true
    }

    /// 删除工具栏按钮
    pub fn toolbar_remove(&mut self, plugin_id: &str, button_id: &str) -> bool {
        let before = self.toolbar_buttons.len();
        self.toolbar_buttons.retain(|b| !(b.plugin_id == plugin_id && b.button_id == button_id));
        self.toolbar_buttons.len() < before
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
#[serde(rename_all = "camelCase")]
pub struct StatusBarSnapshot {
    pub left: Vec<StatusBarItem>,
    pub right: Vec<StatusBarItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSnapshot {
    pub panels: Vec<Panel>,
    /// 当前激活的 panel（plugin_id, panel_id）
    pub active: Option<(String, String)>,
    /// 是否有面板处于最小化状态
    pub has_minimized: bool,
}

/// 给前端的 SidebarView 快照（按 priority 升序排序，visible 过滤）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarSnapshot {
    pub views: Vec<SidebarView>,
    /// 当前激活的视图（plugin_id, view_id）
    pub active: Option<(String, String)>,
}

/// 给前端的工具栏按钮快照（按 alignment 分组 + priority 降序排序）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolbarSnapshot {
    pub left: Vec<ToolbarButton>,
    pub right: Vec<ToolbarButton>,
}

/// 给前端的完整 UI 快照
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub status_bar: StatusBarSnapshot,
    pub panels: PanelSnapshot,
    pub sidebar: SidebarSnapshot,
    pub toolbar: ToolbarSnapshot,
}

impl UiRegistry {
    pub fn snapshot(&self) -> UiState {
        let panels_visible: Vec<Panel> = self.panels.iter()
            .filter(|p| p.visible)
            .cloned()
            .collect();
        let panel_active = panels_visible.iter().find(|p| p.active)
            .map(|p| (p.plugin_id.clone(), p.panel_id.clone()));
        let panel_has_minimized = panels_visible.iter().any(|p| p.minimized);

        let mut sidebar_visible: Vec<SidebarView> = self.sidebar_views.iter()
            .filter(|v| v.visible)
            .cloned()
            .collect();
        sidebar_visible.sort_by(|a, b| a.priority.cmp(&b.priority));
        let sidebar_active = sidebar_visible.iter().find(|v| v.active)
            .map(|v| (v.plugin_id.clone(), v.view_id.clone()));

        let mut toolbar_left: Vec<ToolbarButton> = Vec::new();
        let mut toolbar_right: Vec<ToolbarButton> = Vec::new();
        for btn in &self.toolbar_buttons {
            if !btn.visible { continue; }
            if btn.alignment == "right" {
                toolbar_right.push(btn.clone());
            } else {
                toolbar_left.push(btn.clone());
            }
        }
        toolbar_left.sort_by(|a, b| b.priority.cmp(&a.priority));
        toolbar_right.sort_by(|a, b| b.priority.cmp(&a.priority));

        UiState {
            status_bar: self.status_bar_snapshot(),
            panels: PanelSnapshot {
                panels: panels_visible,
                active: panel_active,
                has_minimized: panel_has_minimized,
            },
            sidebar: SidebarSnapshot {
                views: sidebar_visible,
                active: sidebar_active,
            },
            toolbar: ToolbarSnapshot { left: toolbar_left, right: toolbar_right },
        }
    }
}
