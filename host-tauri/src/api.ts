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
  /** 插件声明的设置项（D125）；宿主据此渲染设置页。可能缺省（旧 manifest） */
  settings?: SettingItem[]
  /** 编成独立应用时的外壳呈现（D125）：hosted | app */
  presentation?: 'hosted' | 'app'
  homepage: string | null
  /** 更新地址（D178）：指向最新版 zip 的 http(s) 地址；缺省/ null = 宿主内不能检查更新 */
  updateUrl?: string | null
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

// ---- 设置（D125：插件只声明，宿主渲染 + 存储） ----
// 类型的唯一来源是 manifest（kit-plugin），这里只是它的 TS 投影。
export type SettingKind = 'string' | 'number' | 'boolean' | 'select'

export interface SettingOption {
  value: string
  label: string
}

export interface SettingItem {
  key: string
  title: string
  description: string
  type: SettingKind
  default?: unknown
  min?: number | null
  max?: number | null
  options: SettingOption[]
}

export interface SettingView {
  item: SettingItem
  value: unknown
}

// ---- 宿主界面偏好（D128）：与插件无关，存 ui-prefs.json ----
// 注意：这是「宿主长什么样」，不是「插件怎么跑」（后者在 plugin-prefs.json，按插件 id 索引）。
export interface UiPrefs {
  panelHeight?: number | null
  sidebarWidth?: number | null
}

// ---- 上云（D158：插件数据快照 → S3 兼容对象存储） ----
export interface CloudConfigView {
  endpoint: string
  region: string
  bucket: string
  accessKeyId: string
  /** 密钥不回传明文，只告诉界面是否已经保存过 */
  hasSecret: boolean
  prefix: string
  pathStyle: boolean
  autoUpload: boolean
  autoUploadIntervalMinutes: number
}

export interface CloudConfigPatch {
  endpoint?: string
  region?: string
  bucket?: string
  accessKeyId?: string
  /** 留空表示不修改已保存的密钥 */
  secretAccessKey?: string
  prefix?: string
  pathStyle?: boolean
  autoUpload?: boolean
  autoUploadIntervalMinutes?: number
}

export interface CloudTestResult {
  ok: boolean
  status: number
  message: string
}

export interface CloudFailure {
  key: string
  error: string
}

export interface CloudUploadReport {
  ok: boolean
  atMs: number
  durationMs: number
  uploaded: number
  failed: number
  bytes: number
  manifestKey: string
  snapshotKey: string
  /** manual / auto */
  trigger: string
  error?: string | null
  failures: CloudFailure[]
}

export interface CloudSnapshot {
  key: string
  uploadedAtMs: number
}

export interface CloudRestoreFailure {
  path: string
  error: string
}

export interface CloudRestoreReport {
  ok: boolean
  atMs: number
  durationMs: number
  manifestKey: string
  filesTotal: number
  restored: number
  unchanged: number
  failed: number
  bytes: number
  backupDir?: string | null
  error?: string | null
  failures: CloudRestoreFailure[]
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

/** 已装同 id 的旧版本与权限差异（D178：更新确认框用） */
export interface PreviousVersion {
  version: string
  addedPermissions: string[]
  removedPermissions: string[]
}

/** 安装第一步（D176/D177）：包已就位（本地选中或下载到临时目录）、manifest 已读出，等用户确认再安装 */
export interface FetchedPlugin {
  token: string
  id: string
  name: string
  version: string
  permissions: string
  bytes: number
  /** 用户填的原始来源：本地路径或下载地址 */
  source: string
  /** 已装过同 id 时带旧版本与权限差异（D178）；首次安装为 null */
  previous?: PreviousVersion | null
}

/** 「检查更新」结果（D178）：hasUpdate 时 package 里带待确认的新包 token */
export interface UpdateCheck {
  hasUpdate: boolean
  id: string
  name: string
  installedVersion: string
  latestVersion: string
  package?: FetchedPlugin | null
  /** hasUpdate=false 时的原因（已是最新版本 / 更新源更旧） */
  reason?: string | null
}

// ---- 宿主自更新（D179）：更新源写死在宿主里（GitHub Release），界面不输入地址 ----
export interface HostUpdateInfo {
  currentVersion: string
  latestVersion: string
  hasUpdate: boolean
  /** GitHub Release 的说明（可能为空） */
  notes: string
  releaseUrl: string
  publishedAt: string | null
  assetName: string | null
  assetSize: number | null
  /** 有新版且能自助安装（有本平台更新包 + Windows） */
  canInstall: boolean
  /** 有新版但不能装的原因 */
  reason: string | null
}

/**
 * 授权状态（与 Rust 的 ConsentResult 对齐）。
 *
 * `state` 是字符串而不是联合枚举的反面：后端故意用字符串，前端也只做分支渲染，
 * 所以这里按 `'granted' | 'denied' | 'needed'` 声明、渲染时留一个兜底分支。
 */
export interface ConsentState {
  state: 'granted' | 'denied' | 'needed'
  /** `needed` 时是「这次比上次多要了什么」（形如 fs:write），首次询问是全量 */
  added: string[]
  /** `needed` 时是「这次不再要什么」 */
  removed: string[]
  decidedAtUnix: number
  /** 后端拼好的一句话，界面直接显示，避免两端各写一套措辞 */
  message: string
}

// ---- 工作空间（D175）：目录型工作空间，宿主级概念 ----
export interface WorkspaceInfo {
  id: string
  /** 规范化后的目录绝对路径 */
  root: string
  /** 展示名：优先 .landc/workspace.json 的 name，否则目录名 */
  name: string
  /** 是否已信任该项目目录的项目级配置 */
  trusted: boolean
  /** 目录里是否存在 .landc */
  hasProjectConfig: boolean
  addedAt: number
  lastOpenedAt: number
}

export interface WorkspaceState {
  active: WorkspaceInfo | null
  /** 最近打开的工作空间（按 lastOpenedAt 倒序） */
  workspaces: WorkspaceInfo[]
}

export const api = {
  getHostInfo: (): Promise<HostInfo> => invoke('host_get_host_info'),
  getPlugins: (): Promise<PluginSummary[]> => invoke('host_shell_get_plugins'),
  getPluginDetail: (id: string): Promise<PluginDetail> =>
    invoke('host_shell_get_plugin_detail', { id }),
  getUiState: (): Promise<UiState> => invoke('host_shell_get_ui_state'),
  /** ② 形态判定（D125）：有值 = 这个 exe 是「该插件的应用」，外壳要白标并直接打开它 */
  getShellMode: (): Promise<string | null> => invoke('host_shell_get_shell_mode'),
  /** 设置页：声明 + 当前生效值。校验在后端，前端不重复判断 */
  getPluginSettings: (id: string): Promise<SettingView[]> =>
    invoke('host_shell_get_plugin_settings', { id }),
  setPluginSetting: (id: string, key: string, value: unknown): Promise<unknown> =>
    invoke('host_shell_set_plugin_setting', { id, key, value }),
  /** 宿主界面偏好：启动时读一次，拖拽结束时写一次（拖的过程每帧写盘会卡） */
  getUiPrefs: (): Promise<UiPrefs> => invoke('host_shell_get_ui_prefs'),
  setUiPrefs: (patch: UiPrefs): Promise<UiPrefs> =>
    invoke('host_shell_set_ui_prefs', { patch }),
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
  /** 选本地插件包（文件对话框），只返回路径供输入框回填，不安装（D177） */
  pickPluginFile: (): Promise<string | null> => invoke('host_shell_pick_plugin_file'),
  /** 安装第一步：本地路径或 http(s) 地址 → 就位并解析 manifest，不安装（D177 合并入口） */
  preparePluginInstall: (source: string): Promise<FetchedPlugin> =>
    invoke('host_shell_prepare_plugin_install', { source }),
  /** 安装待确认的包（token 一次有效；用户已在界面上确认清单） */
  installFetchedPlugin: (token: string): Promise<InstallResult> =>
    invoke('host_shell_install_fetched_plugin', { token }),
  /** 放弃待确认的包（只删下载的临时副本，本地文件不动） */
  discardFetchedPlugin: (token: string): Promise<boolean> =>
    invoke('host_shell_discard_fetched_plugin', { token }),
  /** 检查更新（D178）：按插件 manifest 的 updateUrl 下载最新包比版本；有更新时带待确认的包 */
  checkPluginUpdate: (id: string): Promise<UpdateCheck> =>
    invoke('host_shell_check_plugin_update', { id }),
  // ---- 宿主自更新（D179）：不传地址，宿主自己查 GitHub Release ----
  checkHostUpdate: (): Promise<HostUpdateInfo> => invoke('host_update_check'),
  /** 下载并安装上一次检查到的更新；成功后宿主自动退出并由助手覆盖 exe 重启 */
  installHostUpdate: (): Promise<void> => invoke('host_update_install'),
  openPlugin: (id: string): Promise<boolean> => invoke('host_shell_open_plugin', { id }),
  /** `force=true` 才无视依赖者；默认走安全那条（有依赖者会被后端拒掉并弹错） */
  uninstallPlugin: (id: string, force?: boolean): Promise<boolean> =>
    invoke('host_shell_uninstall_plugin', { id, force }),
  /** 查授权状态；`needed` 表示没记录或权限变过，必须重新问 */
  getPluginConsent: (id: string): Promise<ConsentState> =>
    invoke('host_shell_get_plugin_consent', { id }),
  /**
   * 记录用户的决定。拒绝时后端会先 `unload` —— 用户说不许跑，
   * 就不能留着一个已加载的实例继续响应调用。
   */
  setPluginConsent: (id: string, allow: boolean): Promise<ConsentState> =>
    invoke('host_shell_set_plugin_consent', { id, allow }),
  /// 切换「启动时自动加载」开关：null 表示清除覆盖回到 manifest 默认值
  setPluginAutoload: (id: string, autoLoad: boolean | null): Promise<boolean> =>
    invoke('host_shell_set_plugin_autoload', { id, autoLoad }),
  // ---- 上云 ----
  getCloudConfig: (): Promise<CloudConfigView> => invoke('host_cloud_get_config'),
  saveCloudConfig: (patch: CloudConfigPatch): Promise<CloudConfigView> =>
    invoke('host_cloud_save_config', { patch }),
  getCloudState: (): Promise<CloudUploadReport | null> => invoke('host_cloud_get_state'),
  testCloud: (): Promise<CloudTestResult> => invoke('host_cloud_test'),
  uploadCloud: (): Promise<CloudUploadReport> => invoke('host_cloud_upload'),
  getCloudRestoreState: (): Promise<CloudRestoreReport | null> => invoke('host_cloud_get_restore_state'),
  listCloudSnapshots: (): Promise<CloudSnapshot[]> => invoke('host_cloud_list_snapshots'),
  /** manifestKey 为空表示恢复最新清单 */
  restoreCloud: (manifestKey?: string | null): Promise<CloudRestoreReport> =>
    invoke('host_cloud_restore', { manifestKey: manifestKey ?? null }),
  // ---- 工作空间（D175） ----
  getWorkspaceState: (): Promise<WorkspaceState> => invoke('host_workspace_get_state'),
  /** 弹原生文件夹选择框；取消返回 null */
  pickWorkspaceFolder: (): Promise<string | null> => invoke('host_workspace_pick_folder'),
  openWorkspace: (root: string): Promise<WorkspaceState> =>
    invoke('host_workspace_open', { root }),
  setWorkspaceTrust: (root: string, trusted: boolean): Promise<WorkspaceState> =>
    invoke('host_workspace_set_trust', { root, trusted }),
  closeWorkspace: (): Promise<WorkspaceState> => invoke('host_workspace_close'),
  removeWorkspace: (root: string): Promise<WorkspaceState> =>
    invoke('host_workspace_remove', { root })
}