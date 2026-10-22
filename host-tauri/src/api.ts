import { invoke } from '@tauri-apps/api/core'

// 详情页：结构化权限（与 Rust Permissions 对齐）
export interface Permissions {
  db: string[]
  fs: string[]
  http: string[]
  clipboard: string[]
  notify: string[]
  kv: string[]
  plugin: string[]
}

// 详情页：对外暴露的方法
export interface ExportMethod {
  name: string
  description: string
  params: string
  returns: string
}

// 宿主外壳 API：直接调 Tauri commands（替代 Electron 版的 window.hostShell）
export interface PluginManifest {
  id: string
  name: string
  version: string
  description: string
  author: string
  icon: string | null
  // 兼容：旧 manifest 用数组格式时，host_shell_get_plugins 这里返回旧数组；
  // 新 manifest 用结构化对象，前端字段直接对齐 Rust Permissions
  permissions: string[] | Permissions
  platforms: string[]
  minHostVersion: string
  abi: number
  entry: string
  binary: Record<string, string>
  dependencies: Record<string, string>
  // 新增详情字段（v3 后）
  exports: ExportMethod[]
  homepage: string | null
  repository: string | null
  license: string | null
  keywords: string[]
  categories: string[]
  readme: string | null
  // 插件作者声明的「建议启动时自动加载」默认值（保守默认 false）
  // 用户可在详情页覆盖此值（plugin-prefs.json 优先级最高）
  autoLoad: boolean
}

export interface PluginSummary {
  manifest: PluginManifest
  installedPath: string
  dataPath: string
  loaded: boolean
  running: boolean
}

// 详情页：依赖项解析
export interface DependencyInfo {
  id: string
  constraint: string
  installedVersion: string | null
  satisfied: boolean
}

// 详情页：被依赖关系
export interface DependentInfo {
  id: string
  constraint: string
  name: string
}

// 详情页完整数据
export interface PluginDetail {
  manifest: PluginManifest
  installedPath: string
  dataPath: string
  loaded: boolean
  running: boolean
  dependencies: DependencyInfo[]
  dependents: DependentInfo[]
  dataSize: number
  hostVersion: string
  /// 用户覆盖的 autoLoad 值（null 表示未覆盖，用 manifest.autoLoad）
  userAutoLoad: boolean | null
  /// 当前生效的 autoLoad 值（= userAutoLoad ?? manifest.autoLoad）
  effectiveAutoLoad: boolean
}

// ===== UI 扩展点（v3.1） =====
export interface StatusBarItem {
  pluginId: string
  itemId: string
  alignment: 'left' | 'right'
  priority: number
  text: string
  tooltip: string
  command: string
  color: 'default' | 'info' | 'warning' | 'error' | string
  visible: boolean
}

export interface StatusBarSnapshot {
  left: StatusBarItem[]
  right: StatusBarItem[]
}

// 底部面板 dock 项
export interface Panel {
  pluginId: string
  panelId: string
  title: string
  icon: string
  entry: string
  defaultHeight: number
  canClose: boolean
  canMinimize: boolean
  visible: boolean
  minimized: boolean
  active: boolean
}

export interface PanelSnapshot {
  panels: Panel[]
  active: [string, string] | null
  hasMinimized: boolean
}

// 侧边栏视图入口
export interface SidebarView {
  pluginId: string
  viewId: string
  title: string
  icon: string
  entry: string
  badge: number | null
  visible: boolean
  active: boolean
  priority: number
}

export interface SidebarSnapshot {
  views: SidebarView[]
  active: [string, string] | null
}

// 顶部工具栏按钮
export interface ToolbarButton {
  pluginId: string
  buttonId: string
  label: string
  icon: string
  tooltip: string
  command: string
  alignment: 'left' | 'right'
  priority: number
  visible: boolean
}

export interface ToolbarSnapshot {
  left: ToolbarButton[]
  right: ToolbarButton[]
}

export interface UiState {
  statusBar: StatusBarSnapshot
  panels: PanelSnapshot
  sidebar: SidebarSnapshot
  toolbar: ToolbarSnapshot
}

export interface HostInfo {
  version: string
  platform: string
  tauri: string
  pluginCount: number
}

export interface InstallResult {
  installed: boolean
  id?: string
  message?: string
}

export const api = {
  getHostInfo: (): Promise<HostInfo> => invoke('host_get_host_info'),
  getPlugins: (): Promise<PluginSummary[]> => invoke('host_shell_get_plugins'),
  getPluginDetail: (id: string): Promise<PluginDetail> =>
    invoke('host_shell_get_plugin_detail', { id }),
  getUiState: (): Promise<UiState> => invoke('host_shell_get_ui_state'),
  statusItemClick: (pluginId: string, itemId: string): Promise<unknown> =>
    invoke('host_shell_status_bar_click', { pluginId, itemId }),
  getPluginPanelHtml: (pluginId: string, panelId: string): Promise<string> =>
    invoke('host_shell_get_plugin_panel_html', { pluginId, panelId }),
  panelAction: (pluginId: string, panelId: string, action: 'activate' | 'hide' | 'minimize'): Promise<boolean> =>
    invoke('host_shell_panel_action', { pluginId, panelId, action }),
  getSidebarViewHtml: (pluginId: string, viewId: string): Promise<string> =>
    invoke('host_shell_get_plugin_sidebar_view_html', { pluginId, viewId }),
  sidebarAction: (pluginId: string, viewId: string, action: 'activateView' | 'deactivateView'): Promise<boolean> =>
    invoke('host_shell_sidebar_action', { pluginId, viewId, action }),
  toolbarClick: (pluginId: string, buttonId: string): Promise<unknown> =>
    invoke('host_shell_toolbar_click', { pluginId, buttonId }),
  installPluginZip: (): Promise<InstallResult> => invoke('host_shell_install_plugin_zip'),
  openPlugin: (id: string): Promise<boolean> => invoke('host_shell_open_plugin', { id }),
  uninstallPlugin: (id: string): Promise<boolean> => invoke('host_shell_uninstall_plugin', { id }),
  /// 切换「启动时自动加载」开关：null 表示清除覆盖回到 manifest 默认值
  setPluginAutoload: (id: string, autoLoad: boolean | null): Promise<boolean> =>
    invoke('host_shell_set_plugin_autoload', { id, autoLoad })
}