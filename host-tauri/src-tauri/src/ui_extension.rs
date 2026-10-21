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

/// 整个 UI 扩展点注册表
/// 后续阶段会扩展 panels / sideBars / toolBars 字段
pub struct UiRegistry {
    pub status_bar: Vec<StatusBarItem>,
}

impl UiRegistry {
    pub fn new() -> Self {
        Self { status_bar: Vec::new() }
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

/// 给前端的完整 UI 快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiState {
    pub status_bar: StatusBarSnapshot,
}

impl UiRegistry {
    pub fn snapshot(&self) -> UiState {
        UiState { status_bar: self.status_bar_snapshot() }
    }
}
