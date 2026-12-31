import { useEffect, useState, useCallback, useRef, type CSSProperties, type ReactNode } from 'react'
import { invoke } from '@tauri-apps/api/core'
import {
  api,
  type PluginSummary,
  type PluginDetail,
  type HostInfo,
  type Permissions,
  type ExportMethod,
  type DependencyInfo,
  type DependentInfo,
  type UiState,
  type ConsentState,
  type StatusBarItem,
  type Panel,
  type SidebarView,
  type ToolbarButton,
  type SettingView,
  type UiPrefs,
  type CloudConfigView,
  type CloudConfigPatch,
  type CloudUploadReport,
  type CloudSnapshot,
  type CloudRestoreReport,
  type WorkspaceState,
  type WorkspaceInfo,
  type FetchedPlugin,
  type HostUpdateInfo
} from './api'
import './styles.css'

type View =
  | { mode: 'list' }
  | { mode: 'embed'; pluginId: string }
  | { mode: 'detail'; pluginId: string }
  | { mode: 'plugin-settings'; pluginId: string; pluginName: string }
  | { mode: 'settings'; section: SettingsSection }

type SettingsSection = 'about' | 'cloud'

// 已打开的插件标签页（D173）：html 拉一次后常驻，切换只改可见性，iframe 不卸载
interface OpenTab {
  pluginId: string
  name: string
  html: string
}

// 权限命名空间标签
const NS_LABELS: Record<string, string> = {
  db: '数据库',
  fs: '文件系统',
  http: '网络',
  clipboard: '剪贴板',
  notify: '通知',
  kv: '键值存储',
  plugin: '跨插件调用'
}

// 授权状态标签（后端 state 是字符串，未知值原样显示，不吞）
const CONSENT_LABELS: Record<string, string> = {
  granted: '已授权',
  denied: '已拒绝',
  needed: '需要确认'
}

// 权限标签中文说明（own / own_data_dir / * 等特殊值）
function explainPerm(ns: string, perm: string): string {
  if (perm === 'own') return '本插件命名空间内'
  if (perm === 'own_data_dir') return '本插件数据目录'
  if (perm === '*') return '全部（任意）'
  if (ns === 'http') return perm // 域名/IP
  if (ns === 'plugin') return `目标插件：${perm}` // 插件 id
  return perm
}

// 判断 permissions 是否旧的数组格式
function isLegacyPerms(p: PluginSummary['manifest']['permissions']): p is string[] {
  return Array.isArray(p)
}

// 把权限对象整理成展示列表
function listPermissions(p: Permissions): Array<{ ns: string; perms: string[] }> {
  const out: Array<{ ns: string; perms: string[] }> = []
  const keys: Array<keyof Permissions> = ['db', 'fs', 'http', 'clipboard', 'notify', 'kv', 'plugin']
  for (const k of keys) {
    if (p[k] && p[k].length > 0) {
      out.push({ ns: k, perms: p[k] })
    }
  }
  return out
}

// 字节大小友好展示
function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(2)} MB`
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`
}

// 插件图标（D174）：清单 icon 目前都是 null；只有它真的是图片地址时才渲染 <img>，
// 否则退化成名称首字母的墨色字砖。「$(book)」这类主题符号不是图片，按没有图标处理。
function pluginIconUrl(icon: string | null | undefined): string | null {
  if (!icon) return null
  const v = icon.trim()
  if (!v) return null
  if (/^data:image\//i.test(v)) return v
  if (/^https?:\/\//i.test(v)) return v
  if (/^(?:\.{0,2}\/).+\.(?:png|jpe?g|svg|webp|ico)$/i.test(v)) return v
  return null
}

// 无图标时的字砖文字：去掉厂牌前缀 Landc 后取驼峰词首字母（LandcNote → N、LandcMcpManager → MM）
function pluginMonogram(name: string): string {
  const base = name.trim().replace(/^Landc/i, '') || name.trim()
  if (!base) return '?'
  const words = base.split(/(?=[A-Z])/).filter(Boolean)
  if (words.length >= 2) {
    return (words[0][0] + words[1][0]).toUpperCase()
  }
  return base.slice(0, 1).toUpperCase()
}

// 版本比较（D178）：与后端 semver_gte 同口径（三段数字，预发布后缀不参与）。
// 只用于界面判断「这是更新还是重装」——降级拒绝的判定在 host-core，不在这里。
function semverCompare(a: string, b: string): number {
  const parts = (s: string) => s.split('-')[0].split('.').map(x => parseInt(x, 10) || 0)
  const pa = parts(a)
  const pb = parts(b)
  for (let i = 0; i < 3; i++) {
    const x = pa[i] ?? 0
    const y = pb[i] ?? 0
    if (x !== y) return x > y ? 1 : -1
  }
  return 0
}

// 待确认的包是不是一次「更新」：同 id 已装有旧版本，且待装版本更高（D178）
function isUpdatePackage(p: FetchedPlugin | null): boolean {
  return !!p?.previous && semverCompare(p.version, p.previous.version) > 0
}

export default function App() {
  const [plugins, setPlugins] = useState<PluginSummary[]>([])
  const [hostInfo, setHostInfo] = useState<HostInfo | null>(null)
  const [embedLoadingId, setEmbedLoadingId] = useState<string | null>(null)
  const [detail, setDetail] = useState<PluginDetail | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [uiState, setUiState] = useState<UiState | null>(null)
  const [message, setMessage] = useState<{ text: string; kind: 'info' | 'error' | 'success' } | null>(null)
  const [view, setView] = useState<View>({ mode: 'list' })
  // 多插件标签（D173）：打开第二个插件时第一个不关闭，切回来时 iframe 还在原状态
  const [tabs, setTabs] = useState<OpenTab[]>([])
  const [activeTab, setActiveTab] = useState<string | null>(null)
  // 「更多」菜单当前展开的插件 id（D174）：同时只开一个，点外面或 Esc 关闭
  const [menuFor, setMenuFor] = useState<string | null>(null)
  // 从哪个视图进的设置页：返回时回到那里（而不是一律回插件列表）
  const lastViewRef = useRef<View>({ mode: 'list' })
  // ② 形态（D125）：有值 = 本 exe 是「该插件的应用」，外壳白标并直接打开它。
  // 判定在后端（内嵌 + manifest 声明 app），前端不重复推导。
  const [shell, setShell] = useState<string | null>(null)
  // 宿主界面偏好（D128）：面板高度/侧边栏宽度。存 ui-prefs.json，与插件无关。
  const [uiPrefs, setUiPrefs] = useState<UiPrefs | null>(null)
  const [sidebarWidth, setSidebarWidth] = useState<number>(240)
  const [sidebarDragging, setSidebarDragging] = useState(false)
  const sidebarWidthRef = useRef<number>(240)
  // 工作空间（D175）：目录型工作空间，宿主级概念。状态在 <data_dir>/workspaces.json。
  const [wsState, setWsState] = useState<WorkspaceState | null>(null)
  const [wsMenuOpen, setWsMenuOpen] = useState(false)
  const [wsMenuPos, setWsMenuPos] = useState<{ top: number; left: number }>({ top: 0, left: 0 })
  const [wsTrust, setWsTrust] = useState<WorkspaceInfo | null>(null)
  const [wsToast, setWsToast] = useState<{ text: string; kind: 'info' | 'error' | 'success' } | null>(null)
  const wsBtnRef = useRef<HTMLButtonElement | null>(null)
  // 安装弹窗（D176/D177）：单入口，input=填本地路径或下载地址，review=确认读出的清单
  const [installOpen, setInstallOpen] = useState(false)
  const [installStep, setInstallStep] = useState<'input' | 'review'>('input')
  const [installSource, setInstallSource] = useState('')
  const [installPicked, setInstallPicked] = useState<FetchedPlugin | null>(null)
  const [installBusy, setInstallBusy] = useState<'prepare' | 'install' | null>(null)
  const [installError, setInstallError] = useState<string | null>(null)
  const installInputRef = useRef<HTMLInputElement | null>(null)
  // 正在检查更新的插件 id（D178）：防止连点触发两次下载
  const [checkingUpdateId, setCheckingUpdateId] = useState<string | null>(null)

  const refresh = useCallback(async () => {
    setPlugins(await api.getPlugins())
    setHostInfo(await api.getHostInfo())
  }, [])

  useEffect(() => { refresh() }, [refresh])

  // 「更多」菜单（D174）：点菜单外任意处或按 Esc 收起
  useEffect(() => {
    if (!menuFor) return
    const onDown = (e: MouseEvent) => {
      const t = e.target as HTMLElement | null
      if (t && t.closest('.plugin-more')) return
      setMenuFor(null)
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenuFor(null)
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [menuFor])

  // 工作空间（D175）：启动读一次；读不到就按「全局」显示，不该因为登记表坏了起不来。
  useEffect(() => {
    let alive = true
    api.getWorkspaceState()
      .then(s => { if (alive) setWsState(s) })
      .catch(() => { if (alive) setWsState({ active: null, workspaces: [] }) })
    return () => { alive = false }
  }, [])

  // 工作空间菜单：点菜单外任意处或按 Esc 收起（与「更多」菜单同一套交互）
  useEffect(() => {
    if (!wsMenuOpen) return
    const onDown = (e: MouseEvent) => {
      const t = e.target as HTMLElement | null
      if (t && (t.closest('.ws-switcher') || t.closest('.ws-menu'))) return
      setWsMenuOpen(false)
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setWsMenuOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [wsMenuOpen])

  // 工作空间操作反馈：自动消失的浮层提示（消息可能是从任意视图触发的）
  useEffect(() => {
    if (!wsToast) return
    const id = window.setTimeout(() => setWsToast(null), 3500)
    return () => window.clearTimeout(id)
  }, [wsToast])

  // 界面偏好：启动读一次（D128）。读不到就用默认值，不该因为偏好文件坏了起不来。
  useEffect(() => {
    let alive = true
    api.getUiPrefs()
      .then(p => {
        if (!alive) return
        setUiPrefs(p)
        if (p.sidebarWidth) {
          setSidebarWidth(p.sidebarWidth)
          sidebarWidthRef.current = p.sidebarWidth
        }
      })
      .catch(() => { if (alive) setUiPrefs({}) })
    return () => { alive = false }
  }, [])

  // 宿主自更新（D179）：启动后静默检查一次 GitHub Release；有新版才提示，失败不打扰。
  useEffect(() => {
    let alive = true
    api.checkHostUpdate()
      .then(info => {
        if (!alive) return
        if (info.hasUpdate) {
          setMessage({
            text: `发现新版本 v${info.latestVersion}，可在 设置 → 软件信息 中更新`,
            kind: 'info'
          })
        }
      })
      .catch(() => {})
    return () => { alive = false }
  }, [])

  // 侧边栏拖宽：与面板同一套做法，拖完才落盘。
  useEffect(() => {
    if (!sidebarDragging) return
    const onMove = (e: MouseEvent) => {
      // 160 太窄放不下笔记本树的第一层缩进，480 再宽就喧宾夺主
      const next = Math.max(160, Math.min(e.clientX, 480))
      setSidebarWidth(next)
      sidebarWidthRef.current = next
    }
    const onUp = () => {
      setSidebarDragging(false)
      api.setUiPrefs({ sidebarWidth: sidebarWidthRef.current }).catch(() => {})
    }
    window.addEventListener('mousemove', onMove)
    window.addEventListener('mouseup', onUp)
    const prevSelect = document.body.style.userSelect
    document.body.style.userSelect = 'none'
    return () => {
      window.removeEventListener('mousemove', onMove)
      window.removeEventListener('mouseup', onUp)
      document.body.style.userSelect = prevSelect
    }
  }, [sidebarDragging])

  // ② 形态：白标 + 直接打开主插件（D125）。
  // 失败不静默：拿不到判定就按普通宿主走，用户仍能看到插件列表而不是白屏。
  useEffect(() => {
    let alive = true
    ;(async () => {
      try {
        const id = await api.getShellMode()
        if (!alive || !id) return
        setShell(id)
        const list = await api.getPlugins()
        const p = list.find(x => x.manifest.id === id)
        await handleEmbed(id, p?.manifest.name ?? id)
      } catch (e) {
        console.error('白标判定失败，按普通宿主运行', e)
      }
    })()
    return () => { alive = false }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // UI 扩展点 polling：1.5s 拉一次，状态栏项动态更新
  useEffect(() => {
    let active = true
    const poll = async () => {
      try {
        const s = await api.getUiState()
        if (active) setUiState(s)
      } catch (e) {
        // 静默忽略（命令未注册时不报错）
      }
    }
    poll()
    const id = window.setInterval(poll, 1500)
    return () => { active = false; window.clearInterval(id) }
  }, [])

  const handleStatusBarClick = useCallback(async (item: StatusBarItem) => {
    try {
      await api.statusItemClick(item.pluginId, item.itemId)
    } catch (e) {
      setMessage({ text: `状态栏项调用失败: ${e}`, kind: 'error' })
    }
  }, [])

  const handleToolbarClick = useCallback(async (btn: ToolbarButton) => {
    try {
      await api.toolbarClick(btn.pluginId, btn.buttonId)
    } catch (e) {
      setMessage({ text: `工具栏按钮调用失败: ${e}`, kind: 'error' })
    }
  }, [])

  // 嵌入模式 message 桥接：iframe 内的 window.host 通过 postMessage 发请求
  useEffect(() => {
    const handler = async (e: MessageEvent) => {
      const d = e.data
      if (!d || d.__host !== 'req') return
      const { id, api: apiName, pluginId, args } = d
      try {
        let result: unknown
        switch (apiName) {
          case 'plugin_invoke':
            result = await invoke('plugin_invoke', { pluginId, method: args.method, params: args.params })
            break
          case 'plugin_config_get':
            result = await invoke('plugin_config_get', { pluginId })
            break
          case 'plugin_config_set':
            result = await invoke('plugin_config_set', { pluginId, patch: args.patch })
            break
          case 'plugin_config_get_data_path':
            result = await invoke('plugin_config_get_data_path', { pluginId })
            break
          case 'notification_show':
            result = await invoke('notification_show', { title: args.title, body: args.body })
            break
          case 'host_get_host_info':
            result = await invoke('host_get_host_info')
            break
          default:
            throw new Error(`unknown api: ${apiName}`)
        }
        e.source?.postMessage({ __host: 'resp', id, ok: true, data: result }, { targetOrigin: '*' })
      } catch (err) {
        e.source?.postMessage({ __host: 'resp', id, ok: false, error: String(err) }, { targetOrigin: '*' })
      }
    }
    window.addEventListener('message', handler)
    return () => window.removeEventListener('message', handler)
  }, [])

  const closeInstall = () => {
    if (installBusy) return
    if (installPicked) {
      api.discardFetchedPlugin(installPicked.token).catch(() => {})
      setInstallPicked(null)
    }
    setInstallOpen(false)
    setInstallStep('input')
    setInstallError(null)
  }

  // 安装弹窗：Esc 关闭（进行中的处理/安装不允许中途关）
  useEffect(() => {
    if (!installOpen) return
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') closeInstall()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [installOpen, installBusy, installPicked])

  const openInstall = () => {
    setInstallOpen(true)
    setInstallStep('input')
    setInstallSource('')
    setInstallPicked(null)
    setInstallError(null)
  }

  // 文件夹图标：原生选文件，只把路径回填进输入框（不直接安装）
  const handlePickInstallFile = async () => {
    try {
      const path = await api.pickPluginFile()
      if (path) {
        setInstallSource(path)
        if (installError) setInstallError(null)
      }
    } catch (e) {
      setInstallError(String(e))
    }
  }

  const handlePrepareInstall = async () => {
    const source = installSource.trim()
    if (!source) {
      setInstallError('请输入本地路径或下载地址')
      return
    }
    setInstallBusy('prepare')
    setInstallError(null)
    try {
      const fetched = await api.preparePluginInstall(source)
      setInstallPicked(fetched)
      setInstallStep('review')
    } catch (e) {
      setInstallError(String(e))
    } finally {
      setInstallBusy(null)
    }
  }

  // 插件被卸载 / 覆盖安装（更新）后，它的嵌入标签必须撤掉（D178）：
  // 旧 iframe 要么指向已删目录，要么还是升级前那份 HTML，而后端实例已被停掉。
  // 卸载与更新共用这一份，避免两处各写一遍切邻居的逻辑。
  const dropPluginTab = (id: string) => {
    const idx = tabs.findIndex(t => t.pluginId === id)
    if (idx < 0) return
    const next = tabs.filter(t => t.pluginId !== id)
    setTabs(next)
    if (view.mode === 'embed' && view.pluginId === id) {
      const neighbor = next[idx] ?? next[idx - 1] ?? null
      if (neighbor) {
        setActiveTab(neighbor.pluginId)
        setView({ mode: 'embed', pluginId: neighbor.pluginId })
      } else {
        setActiveTab(null)
        setView({ mode: 'list' })
      }
    } else if (activeTab === id) {
      setActiveTab(null)
    }
  }

  const handleConfirmInstall = async () => {
    if (!installPicked) return
    const token = installPicked.token
    const pkg = installPicked
    const updating = isUpdatePackage(pkg)
    const fromVersion = pkg.previous?.version
    setInstallBusy('install')
    setInstallError(null)
    try {
      const result = await api.installFetchedPlugin(token)
      if (result.installed) {
        setInstallPicked(null)
        setInstallOpen(false)
        setInstallStep('input')
        setInstallSource('')
        // 覆盖安装（更新 / 重装 / 同 id）：旧实例已被后端停掉，旧标签不能留
        if (pkg.previous) dropPluginTab(pkg.id)
        setMessage({
          text: updating && fromVersion
            ? `已更新 ${pkg.name} v${fromVersion} → v${pkg.version}`
            : `已安装插件 ${result.id}`,
          kind: 'success'
        })
        await refresh()
        if (pkg.previous && view.mode === 'detail' && view.pluginId === pkg.id) {
          reloadDetail(pkg.id)
        }
      } else {
        // 后端失败时会删掉这份包（本地文件不动），回到输入步
        setInstallPicked(null)
        setInstallStep('input')
        setInstallError(result.message ?? '安装失败')
      }
    } catch (e) {
      setInstallPicked(null)
      setInstallStep('input')
      setInstallError(String(e))
    } finally {
      setInstallBusy(null)
    }
  }

  // 「检查更新」（D178）：按 manifest.updateUrl 下载最新包比版本；
  // 有新版直接进「更新插件」确认框（复用安装流程），否则给一句结论。
  const handleCheckUpdate = async (id: string) => {
    if (checkingUpdateId) return
    setMessage(null)
    setCheckingUpdateId(id)
    try {
      const r = await api.checkPluginUpdate(id)
      if (r.hasUpdate && r.package) {
        setInstallPicked(r.package)
        setInstallSource(r.package.source)
        setInstallError(null)
        setInstallStep('review')
        setInstallOpen(true)
      } else if (r.reason === '已是最新版本') {
        setMessage({ text: `${r.name} 已是最新版本（v${r.installedVersion}）`, kind: 'success' })
      } else {
        setMessage({ text: `${r.name}：${r.reason ?? '没有可用更新'}`, kind: 'info' })
      }
    } catch (e) {
      setMessage({ text: `检查更新失败：${e}`, kind: 'error' })
    } finally {
      setCheckingUpdateId(null)
    }
  }

  const handleOpenWindow = async (id: string) => {
    setMessage(null)
    try {
      const ok = await api.openPlugin(id)
      if (!ok) setMessage({ text: '无法打开插件', kind: 'error' })
    } catch (e) {
      setMessage({ text: String(e), kind: 'error' })
    }
  }

  const handleEmbed = async (id: string, name: string) => {
    setMessage(null)
    // 已打开的插件：只切激活标签，iframe 保持原样（不重新拉 html、不丢状态）
    if (tabs.some(t => t.pluginId === id)) {
      setActiveTab(id)
      setView({ mode: 'embed', pluginId: id })
      return
    }
    setEmbedLoadingId(id)
    try {
      const html = await invoke<string>('host_shell_get_plugin_embed_html', { id })
      setTabs(prev => (prev.some(t => t.pluginId === id) ? prev : [...prev, { pluginId: id, name, html }]))
      setActiveTab(id)
      setView({ mode: 'embed', pluginId: id })
    } catch (e) {
      setMessage({ text: `无法加载插件 UI: ${e}`, kind: 'error' })
    } finally {
      setEmbedLoadingId(cur => (cur === id ? null : cur))
    }
  }

  const activateTab = (id: string) => {
    if (!tabs.some(t => t.pluginId === id)) return
    setMessage(null)
    setActiveTab(id)
    setView({ mode: 'embed', pluginId: id })
  }

  // 关闭标签：如果关的是当前标签，优先切到右邻，没有就切左邻，都没有才回插件列表
  const closeTab = (id: string) => {
    const idx = tabs.findIndex(t => t.pluginId === id)
    if (idx < 0) return
    const next = tabs.filter(t => t.pluginId !== id)
    setTabs(next)
    if (view.mode === 'embed' && view.pluginId === id) {
      const neighbor = next[idx] ?? next[idx - 1] ?? null
      if (neighbor) {
        setActiveTab(neighbor.pluginId)
        setView({ mode: 'embed', pluginId: neighbor.pluginId })
      } else {
        setActiveTab(null)
        setView({ mode: 'list' })
      }
    } else if (activeTab === id) {
      setActiveTab(null)
    }
  }

  const openSettings = (section: SettingsSection) => {
    if (view.mode !== 'settings') lastViewRef.current = view
    setView({ mode: 'settings', section })
  }

  const closeSettings = () => {
    const prev = lastViewRef.current
    if (prev.mode === 'embed' && tabs.some(t => t.pluginId === prev.pluginId)) {
      setActiveTab(prev.pluginId)
      setView(prev)
    } else {
      setView({ mode: 'list' })
    }
  }

  const handleShowDetail = async (id: string) => {
    setMessage(null)
    setDetailLoading(true)
    setView({ mode: 'detail', pluginId: id })
    try {
      const d = await api.getPluginDetail(id)
      setDetail(d)
    } catch (e) {
      setMessage({ text: `加载详情失败: ${e}`, kind: 'error' })
      setDetail(null)
    } finally {
      setDetailLoading(false)
    }
  }

  // 授权变了之后重取详情：撤销授权会连带 unload，「运行状态」和「已加载」徽标
  // 都过期了。这里**不切 view、不置 detailLoading** —— 只换数据，
  // 否则用户点一下「撤销」整页先闪成「加载详情中…」。
  const reloadDetail = useCallback(async (id: string) => {
    try {
      setDetail(await api.getPluginDetail(id))
    } catch {
      // 取不到就留着旧数据：授权动作本身已经成功了，不该因为它报错
    }
  }, [])

  const handleUninstall = async (id: string) => {
    setMessage(null)
    try {
      const ok = await api.uninstallPlugin(id)
      if (ok) {
        setMessage({ text: '已卸载', kind: 'success' })
        await refresh()
        // 卸载的插件若开着标签，标签一并撤掉；当前正在看它则切到邻居或列表
        dropPluginTab(id)
        if (view.mode === 'detail' && view.pluginId === id) {
          setView({ mode: 'list' })
          setDetail(null)
        }
        if (view.mode === 'plugin-settings' && view.pluginId === id) {
          setView({ mode: 'list' })
        }
      }
    } catch (e) {
      setMessage({ text: String(e), kind: 'error' })
    }
  }

  // ---------- 工作空间（D175）----------
  // 打开/切换：含 `.landc` 且未信任的目录要弹一次「信任此工作空间」确认。
  const applyWorkspaceState = (s: WorkspaceState, promptTrust: boolean) => {
    setWsState(s)
    if (promptTrust && s.active && s.active.hasProjectConfig && !s.active.trusted) {
      setWsTrust(s.active)
    }
  }

  const toggleWsMenu = () => {
    if (wsMenuOpen) {
      setWsMenuOpen(false)
      return
    }
    const r = wsBtnRef.current?.getBoundingClientRect()
    if (r) setWsMenuPos({ top: Math.round(r.bottom + 6), left: Math.round(r.left) })
    setWsMenuOpen(true)
  }

  const handlePickWorkspace = async () => {
    setWsMenuOpen(false)
    try {
      const picked = await api.pickWorkspaceFolder()
      if (!picked) return
      const s = await api.openWorkspace(picked)
      applyWorkspaceState(s, true)
      setWsToast({ text: `已打开工作空间：${s.active?.name ?? picked}`, kind: 'success' })
    } catch (e) {
      setWsToast({ text: `打开工作空间失败：${e}`, kind: 'error' })
    }
  }

  const handleSwitchWorkspace = async (root: string) => {
    setWsMenuOpen(false)
    try {
      const s = await api.openWorkspace(root)
      applyWorkspaceState(s, true)
    } catch (e) {
      setWsToast({ text: `切换工作空间失败：${e}`, kind: 'error' })
    }
  }

  const handleCloseWorkspace = async () => {
    setWsMenuOpen(false)
    try {
      const s = await api.closeWorkspace()
      setWsState(s)
      setWsToast({ text: '已关闭工作空间，回到全局', kind: 'info' })
    } catch (e) {
      setWsToast({ text: `关闭工作空间失败：${e}`, kind: 'error' })
    }
  }

  const handleRemoveWorkspace = async (root: string) => {
    try {
      const s = await api.removeWorkspace(root)
      setWsState(s)
      if (wsTrust && wsTrust.root === root) setWsTrust(null)
    } catch (e) {
      setWsToast({ text: `移除工作空间失败：${e}`, kind: 'error' })
    }
  }

  const handleConfirmTrust = async () => {
    const target = wsTrust
    if (!target) return
    try {
      const s = await api.setWorkspaceTrust(target.root, true)
      setWsState(s)
      setWsTrust(null)
      setWsToast({ text: `已信任工作空间：${target.name}`, kind: 'success' })
    } catch (e) {
      setWsToast({ text: `设置信任失败：${e}`, kind: 'error' })
    }
  }

  return (
    <div className="app">
      {/* 白标（②形态）：整个侧边栏不渲染 —— 插件管理、宿主标识、版本号对
          「一个应用」都是噪音。隐藏不卸载，是为了③形态（独立程序+模块导出）
          还可能需要宿主 UI。 */}
      <aside
        className="sidebar"
        style={{
          ...(shell ? { display: 'none' } : {}),
          width: sidebarWidth
        }}
      >
        {/* 拖宽手柄：贴在侧边栏右缘，6px 命中区（视觉上只有 1px 亮线） */}
        {!shell && (
          <div
            className={`sidebar-resizer${sidebarDragging ? ' dragging' : ''}`}
            onMouseDown={e => { e.preventDefault(); setSidebarDragging(true) }}
            title="拖动调整宽度"
          />
        )}
        <div className="sidebar-logo">
          <img className="logo-mark" src="/app-icon.png" alt="" />
          <span>Landc XiAn</span>
        </div>
        {/* 工作空间（D175）：目录型工作空间切换器。
            未打开 = 全局（现状数据）；打开某个目录 = 项目级工作空间。
            项目级 MCP / 技能接入在后续版本，这一版只立概念、登记与信任。 */}
        <div className="ws-switcher">
          <button
            ref={wsBtnRef}
            className="ws-current-btn"
            aria-haspopup="menu"
            aria-expanded={wsMenuOpen}
            title={wsState?.active ? wsState.active.root : undefined}
            onClick={toggleWsMenu}
          >
            <span className="ws-current-icon" aria-hidden="true">
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.3">
                <path d="M1.8 4.2a1.2 1.2 0 0 1 1.2-1.2h3l1.4 1.6h5.6a1.2 1.2 0 0 1 1.2 1.2v5.8a1.2 1.2 0 0 1-1.2 1.2H3a1.2 1.2 0 0 1-1.2-1.2z" />
              </svg>
            </span>
            <span className="ws-current-meta">
              <span className="ws-current-caption">工作空间</span>
              <span className="ws-current-name">
                {wsState?.active ? wsState.active.name : '全局'}
              </span>
            </span>
            {wsState?.active && wsState.active.hasProjectConfig && !wsState.active.trusted && (
              <span className="ws-badge">未信任</span>
            )}
            <span className="ws-caret" aria-hidden="true">▾</span>
          </button>
        </div>
        {wsMenuOpen && wsState && (
          <div className="ws-menu" role="menu" style={{ top: wsMenuPos.top, left: wsMenuPos.left }}>
            {wsState.active ? (
              <div className="ws-menu-current">
                <div className="ws-menu-current-row">
                  <span className="ws-menu-name">{wsState.active.name}</span>
                  {wsState.active.hasProjectConfig && !wsState.active.trusted && (
                    <span className="ws-badge">未信任</span>
                  )}
                </div>
                <div className="ws-menu-path" title={wsState.active.root}>{wsState.active.root}</div>
                {wsState.active.hasProjectConfig && !wsState.active.trusted && (
                  <button
                    className="ws-trust-inline"
                    onClick={() => {
                      const target = wsState.active
                      setWsMenuOpen(false)
                      if (target) setWsTrust(target)
                    }}
                  >
                    信任此工作空间…
                  </button>
                )}
              </div>
            ) : (
              <div className="ws-menu-current">
                <div className="ws-menu-current-row">
                  <span className="ws-menu-name">全局</span>
                </div>
              </div>
            )}
            {wsState.workspaces.length > 0 && (
              <>
                <div className="ws-menu-sep" />
                <div className="ws-menu-section-title">最近工作空间</div>
                {wsState.workspaces.map(w => {
                  const isActive = wsState.active?.id === w.id
                  return (
                    <div key={w.id} className={`ws-menu-item${isActive ? ' active' : ''}`}>
                      <button
                        className="ws-menu-item-main"
                        onClick={() => handleSwitchWorkspace(w.root)}
                        title={w.root}
                      >
                        <span className="ws-menu-item-name">{w.name}</span>
                        <span className="ws-menu-item-path">{w.root}</span>
                      </button>
                      <button
                        className="ws-menu-remove"
                        title="从列表移除"
                        aria-label={`移除 ${w.name}`}
                        onClick={e => { e.stopPropagation(); handleRemoveWorkspace(w.root) }}
                      >
                        ×
                      </button>
                    </div>
                  )
                })}
              </>
            )}
            <div className="ws-menu-sep" />
            <button className="ws-menu-action" role="menuitem" onClick={handlePickWorkspace}>
              打开工作空间…
            </button>
            {wsState.active && (
              <button className="ws-menu-action" role="menuitem" onClick={handleCloseWorkspace}>
                关闭当前工作空间
              </button>
            )}
          </div>
        )}
        <nav className="sidebar-nav">
          <div
            className={`nav-item ${view.mode === 'list' || view.mode === 'detail' ? 'active' : ''}`}
            onClick={() => setView({ mode: 'list' })}
          >
            <span className="nav-icon" aria-hidden="true">
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.3">
                <rect x="2" y="2" width="5" height="5" rx="1.2" />
                <rect x="9" y="2" width="5" height="5" rx="1.2" />
                <rect x="2" y="9" width="5" height="5" rx="1.2" />
                <rect x="9" y="9" width="5" height="5" rx="1.2" />
              </svg>
            </span>
            插件管理
          </div>
          {tabs.length > 0 && (
            <>
              <div className="sidebar-section-title">已打开</div>
              {tabs.map(t => {
                const active = view.mode === 'embed' && view.pluginId === t.pluginId
                return (
                  <div
                    key={t.pluginId}
                    className={`open-tab ${active ? 'active' : ''}`}
                    onClick={() => activateTab(t.pluginId)}
                    title={t.name}
                  >
                    <span className="open-tab-dot" />
                    <span className="open-tab-name">{t.name}</span>
                    <button
                      className="open-tab-close"
                      title="关闭"
                      aria-label={`关闭 ${t.name}`}
                      onClick={e => { e.stopPropagation(); closeTab(t.pluginId) }}
                    >
                      ×
                    </button>
                  </div>
                )
              })}
            </>
          )}
        </nav>
        <SidebarActivity uiState={uiState} />
        <div className="sidebar-spacer" />
        <nav className="sidebar-nav sidebar-nav-bottom">
          <div
            className={`nav-item ${view.mode === 'settings' ? 'active' : ''}`}
            onClick={() => openSettings('about')}
          >
            <span className="nav-icon" aria-hidden="true">
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.3">
                <circle cx="8" cy="8" r="2.2" />
                <path d="M8 1.8v1.6M8 12.6v1.6M1.8 8h1.6M12.6 8h1.6M3.6 3.6l1.1 1.1M11.3 11.3l1.1 1.1M12.4 3.6l-1.1 1.1M4.7 11.3l-1.1 1.1" />
              </svg>
            </span>
            设置
          </div>
        </nav>
      </aside>

      <div className="main-wrap">
        {/* 白标（②形态）下侧边栏不渲染，于是「设置」失去了入口 ——
            独立应用恰恰必须能改设置。这里给一个浮动入口：不占布局、
            不改变插件 iframe 的可视区域，位置在右上角（窗口控制按钮左侧）。 */}
        {shell && view.mode === 'embed' && (
          <button
            className="btn"
            title="设置"
            onClick={() => openSettings('about')}
            style={{
              position: 'fixed',
              top: 6,
              right: 12,
              zIndex: 50,
              padding: '2px 8px',
              fontSize: 12,
              background: 'var(--panel, #fff)',
              opacity: 0.85
            }}
          >
            ⚙ 设置
          </button>
        )}
        <Toolbar uiState={uiState} onItemClick={handleToolbarClick} />
        <main className={`main ${uiState?.sidebar.active ? 'has-sidebar-view' : ''}`}>
          {uiState?.sidebar.active && <SidebarViewPane uiState={uiState} />}
          <div className="main-content">
          {view.mode === 'list' && (
            <>
              <div className="topbar">
                <h2>插件管理</h2>
                <div className="topbar-actions">
                  <button className="btn btn-primary" onClick={openInstall} disabled={installBusy !== null}>
                    安装
                  </button>
                  <button className="btn" onClick={refresh}>刷新</button>
                </div>
              </div>

              <div className="content">
                {message && (
                  <div className={`alert alert-${message.kind}`}>{message.text}</div>
                )}

                {plugins.length === 0 ? (
                  <div className="empty-state">
                    <div className="empty-state-icon">
                      <svg width="64" height="64" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.2">
                        <rect x="3" y="3" width="7" height="7" rx="1.5" />
                        <rect x="14" y="3" width="7" height="7" rx="1.5" />
                        <rect x="3" y="14" width="7" height="7" rx="1.5" />
                        <rect x="14" y="14" width="7" height="7" rx="1.5" />
                      </svg>
                    </div>
                    <p>还没有安装插件</p>
                    <p className="hint">点击右上角「安装」按钮选择插件包</p>
                  </div>
                ) : (
                  <div className="plugin-grid">
                    {plugins.map((p) => {
                      const iconUrl = pluginIconUrl(p.manifest.icon)
                      const hasSettings = (p.manifest.settings?.length ?? 0) > 0
                      const menuOpen = menuFor === p.manifest.id
                      return (
                        <div
                          key={p.manifest.id}
                          className={`plugin-card${menuOpen ? ' menu-open' : ''}`}
                        >
                          <div className="plugin-card-icon" aria-hidden="true">
                            {iconUrl ? (
                              <img src={iconUrl} alt="" />
                            ) : (
                              <span className="plugin-icon-mono">{pluginMonogram(p.manifest.name)}</span>
                            )}
                          </div>
                          <div className="plugin-card-info">
                            <div className="plugin-card-header">
                              <h3 title={p.manifest.id}>{p.manifest.name}</h3>
                              <span className="plugin-version">v{p.manifest.version}</span>
                              {p.loaded && <span className="badge badge-loaded">已加载</span>}
                              {p.running && <span className="badge badge-running">运行中</span>}
                            </div>
                            <p className="plugin-desc" title={p.manifest.description || '（无描述）'}>
                              {p.manifest.description || '（无描述）'}
                            </p>
                            <div className="plugin-meta">
                              <span>{p.manifest.id}</span>
                            </div>
                          </div>
                          <div className="plugin-card-actions">
                            <button
                              className="btn btn-primary"
                              onClick={() => {
                                setMenuFor(null)
                                handleEmbed(p.manifest.id, p.manifest.name)
                              }}
                              disabled={embedLoadingId === p.manifest.id}
                            >
                              {embedLoadingId === p.manifest.id ? '加载中…' : '打开'}
                            </button>
                            {/* 其余操作收进「更多」菜单（D174）：卡片只留 打开 + 更多，
                                避免每张卡挂两行按钮撑高布局 */}
                            <div className="plugin-more">
                              <button
                                className="btn btn-more"
                                aria-haspopup="menu"
                                aria-expanded={menuOpen}
                                onClick={() => setMenuFor(menuOpen ? null : p.manifest.id)}
                              >
                                更多<span className="caret">▾</span>
                              </button>
                              {menuOpen && (
                                <div className="plugin-more-menu" role="menu">
                                  <button
                                    role="menuitem"
                                    onClick={() => {
                                      setMenuFor(null)
                                      handleOpenWindow(p.manifest.id)
                                    }}
                                  >
                                    独立打开
                                  </button>
                                  <button
                                    role="menuitem"
                                    disabled={!p.manifest.updateUrl || checkingUpdateId === p.manifest.id}
                                    title={p.manifest.updateUrl ? undefined : '该插件未声明更新地址（updateUrl）'}
                                    onClick={() => {
                                      setMenuFor(null)
                                      if (p.manifest.updateUrl) handleCheckUpdate(p.manifest.id)
                                    }}
                                  >
                                    检查更新
                                  </button>
                                  <button
                                    role="menuitem"
                                    onClick={() => {
                                      setMenuFor(null)
                                      handleShowDetail(p.manifest.id)
                                    }}
                                  >
                                    详情
                                  </button>
                                  <button
                                    role="menuitem"
                                    disabled={!hasSettings}
                                    title={hasSettings ? undefined : '该插件没有声明设置项'}
                                    onClick={() => {
                                      if (!hasSettings) return
                                      setMenuFor(null)
                                      setView({
                                        mode: 'plugin-settings',
                                        pluginId: p.manifest.id,
                                        pluginName: p.manifest.name
                                      })
                                    }}
                                  >
                                    设置
                                  </button>
                                  <button
                                    role="menuitem"
                                    className="menu-danger"
                                    onClick={() => {
                                      setMenuFor(null)
                                      handleUninstall(p.manifest.id)
                                    }}
                                  >
                                    卸载
                                  </button>
                                </div>
                              )}
                            </div>
                          </div>
                        </div>
                      )
                    })}
                  </div>
                )}
              </div>
            </>
          )}

          {/* 多插件标签（D173）：所有已打开插件的 iframe 一直挂在这里，非当前标签只藏不卸载，
              切换插件不丢状态，打开另一个插件也不必先关掉当前插件 */}
          {tabs.length > 0 && (
            <div
              className="embed-host"
              style={{ display: view.mode === 'embed' ? 'flex' : 'none' }}
            >
              {view.mode === 'embed' && (() => {
                const tab = tabs.find(t => t.pluginId === view.pluginId)
                return (
                  <div className="topbar">
                    <div className="topbar-title-row">
                      <button className="btn topbar-back" onClick={() => setView({ mode: 'list' })}>
                        ← 返回
                      </button>
                      <h2>{tab?.name ?? view.pluginId}</h2>
                      <span className="plugin-version-inline">{view.pluginId}</span>
                    </div>
                  </div>
                )
              })()}
              <div className="embed-panes">
                {tabs.map(t => (
                  <div
                    key={t.pluginId}
                    className="embed-pane"
                    style={{ display: view.mode === 'embed' && view.pluginId === t.pluginId ? 'flex' : 'none' }}
                  >
                    <iframe
                      srcDoc={t.html}
                      className="embed-iframe"
                      title={t.name}
                      sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-popups"
                    />
                  </div>
                ))}
              </div>
            </div>
          )}

          {view.mode === 'plugin-settings' && (
            <PluginSettings
              pluginId={view.pluginId}
              pluginName={view.pluginName}
              onBack={() => setView({ mode: 'list' })}
            />
          )}

          {view.mode === 'settings' && (
            <HostSettings
              section={view.section}
              onSection={section => setView({ mode: 'settings', section })}
              onBack={closeSettings}
              hostInfo={hostInfo}
              plugins={plugins}
            />
          )}

          {view.mode === 'detail' && (
            <>
              <div className="topbar">
                <div className="topbar-title-row">
                  <button className="btn topbar-back" onClick={() => { setView({ mode: 'list' }); setDetail(null) }}>
                    ← 返回
                  </button>
                  <h2>
                    {detail ? detail.manifest.name : '加载中…'}
                  </h2>
                  {detail && (
                    <span className="plugin-version-inline">v{detail.manifest.version}</span>
                  )}
                </div>
                {detail && (
                  <div className="topbar-actions">
                    <button
                      className="btn btn-primary"
                      onClick={() => handleEmbed(detail.manifest.id, detail.manifest.name)}
                      disabled={embedLoadingId === detail.manifest.id}
                    >
                      {embedLoadingId === detail.manifest.id ? '加载中…' : '打开'}
                    </button>
                    <button className="btn" onClick={() => handleOpenWindow(detail.manifest.id)}>
                      独立打开
                    </button>
                    {/* 有依赖者时按钮直接说「强制卸载」：否则用户点「卸载」会
                        突然被问一句「仍要强制卸载吗」—— 那是两个不同的承诺，
                        按钮上的字得先说清楚。 */}
                    <button
                      className="btn btn-danger"
                      onClick={() => handleUninstall(detail.manifest.id)}
                      title={
                        detail.dependents.length > 0
                          ? `会被这些插件依赖：${detail.dependents.map((d) => d.name).join('、')}`
                          : undefined
                      }
                    >
                      {detail.dependents.length > 0 ? '强制卸载' : '卸载'}
                    </button>
                  </div>
                )}
              </div>
              <div className="content detail-content">
                {message && (
                  <div className={`alert alert-${message.kind}`}>{message.text}</div>
                )}

                {detailLoading && (
                  <div className="detail-loading">加载详情中…</div>
                )}

                {!detailLoading && detail && (
                  <PluginDetailView
                    detail={detail}
                    onEmbed={() => handleEmbed(detail.manifest.id, detail.manifest.name)}
                    onOpenWindow={() => handleOpenWindow(detail.manifest.id)}
                    onConsentChanged={() => reloadDetail(detail.manifest.id)}
                  />
                )}
              </div>
            </>
          )}
          </div>
        </main>

        {/* 白标（②形态）下不挂底部面板：主插件已经用 entry 占满整个窗口，
            它的 panel 再渲染一遍就是同一份界面显示两次（实测截图里看得清清楚楚）。
            状态栏保留 —— 插件用它显示状态是合理的，不占主区域。
            D156：非白标（①形态）下「嵌入打开」时也不挂底部面板 —— 否则同一份插件界面
            在嵌入区和底部 dock 各画一遍，且 dock 吃掉高度（1024×720 实测嵌入 iframe
            只有 381px，note 的 media query 退化成单栏）。返回列表后面板 dock 照常回来。 */}
        {!shell && view.mode !== 'embed' && (
          <PanelDock
            uiState={uiState}
            initialHeight={uiPrefs?.panelHeight ?? undefined}
            onHeightCommit={h => { api.setUiPrefs({ panelHeight: h }).catch(() => {}) }}
          />
        )}
        <StatusBar uiState={uiState} onItemClick={handleStatusBarClick} />
      </div>

      {/* 安装插件（D176/D177）：单个输入框，填本地路径或下载地址；右侧文件夹图标选文件回填 */}
      {installOpen && (
        <div className="modal-backdrop" onClick={closeInstall}>
          <div className="modal" role="dialog" aria-modal="true" onClick={e => e.stopPropagation()}>
            <div className="modal-title">
              {installStep === 'input' ? '安装插件' : isUpdatePackage(installPicked) ? '更新插件' : '确认安装'}
            </div>
            {installStep === 'input' ? (
              <>
                <div className="install-source-row">
                  <input
                    ref={installInputRef}
                    className="install-source-input"
                    type="text"
                    placeholder="本地路径或下载地址"
                    value={installSource}
                    autoFocus
                    disabled={installBusy === 'prepare'}
                    onChange={e => { setInstallSource(e.target.value); if (installError) setInstallError(null) }}
                    onKeyDown={e => { if (e.key === 'Enter' && !installBusy) handlePrepareInstall() }}
                  />
                  <button
                    type="button"
                    className="install-pick"
                    title="选择文件"
                    aria-label="选择文件"
                    onClick={handlePickInstallFile}
                    disabled={installBusy === 'prepare'}
                  >
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                      <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
                    </svg>
                  </button>
                </div>
                {installError && <div className="install-error">{installError}</div>}
                <div className="modal-actions">
                  <button className="btn" onClick={closeInstall} disabled={installBusy === 'prepare'}>取消</button>
                  <button className="btn btn-primary" onClick={handlePrepareInstall} disabled={installBusy === 'prepare'}>
                    {installBusy === 'prepare' ? '安装中…' : '安装'}
                  </button>
                </div>
              </>
            ) : installPicked && (
              <>
                <div className="install-preview">
                  <div className="install-row"><span>插件</span><b>{installPicked.name}</b></div>
                  <div className="install-row"><span>ID</span><code>{installPicked.id}</code></div>
                  <div className="install-row">
                    <span>版本</span>
                    {installPicked.previous ? (
                      <span className="install-version-change">
                        v{installPicked.previous.version}
                        <span className="install-version-arrow" aria-hidden="true">→</span>
                        v{installPicked.version}
                      </span>
                    ) : (
                      <span>v{installPicked.version}</span>
                    )}
                  </div>
                  <div className="install-row"><span>权限</span><span>{installPicked.permissions || '无'}</span></div>
                  <div className="install-row"><span>大小</span><span>{formatSize(installPicked.bytes)}</span></div>
                </div>
                {installPicked.previous && (
                  <div className="install-diff">
                    {installPicked.previous.addedPermissions.length > 0 && (
                      <div className="install-diff-line install-diff-added">
                        新增权限：{installPicked.previous.addedPermissions.join('、')}
                      </div>
                    )}
                    {installPicked.previous.removedPermissions.length > 0 && (
                      <div className="install-diff-line install-diff-removed">
                        移除权限：{installPicked.previous.removedPermissions.join('、')}
                      </div>
                    )}
                    {installPicked.previous.addedPermissions.length === 0 &&
                      installPicked.previous.removedPermissions.length === 0 && (
                        <div className="install-diff-line install-diff-same">权限无变化</div>
                      )}
                  </div>
                )}
                {installError && <div className="install-error">{installError}</div>}
                <div className="modal-actions">
                  <button className="btn" onClick={closeInstall} disabled={installBusy === 'install'}>取消</button>
                  <button className="btn btn-primary" onClick={handleConfirmInstall} disabled={installBusy === 'install'}>
                    {installBusy === 'install'
                      ? (isUpdatePackage(installPicked) ? '更新中…' : '安装中…')
                      : (isUpdatePackage(installPicked) ? '确认更新' : '确认安装')}
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}

      {/* 工作空间信任确认（D175）：含 .landc 的目录必须由用户明确信任，项目级配置才允许启用 */}
      {wsTrust && (
        <div className="ws-modal-backdrop" onClick={() => setWsTrust(null)}>
          <div className="ws-modal" role="dialog" aria-modal="true" onClick={e => e.stopPropagation()}>
            <div className="ws-modal-title">信任此工作空间？</div>
            <div className="ws-modal-path">{wsTrust.root}</div>
            <div className="ws-modal-actions">
              <button className="btn" onClick={() => setWsTrust(null)}>暂不信任</button>
              <button className="btn btn-primary" onClick={handleConfirmTrust}>信任并启用</button>
            </div>
          </div>
        </div>
      )}

      {/* 工作空间操作反馈（成功/失败都可能发生在任意视图下） */}
      {wsToast && (
        <div className={`app-toast app-toast-${wsToast.kind}`} role="status">{wsToast.text}</div>
      )}
    </div>
  )
}

// ===== 面板 dock 组件（UI 扩展点 - 阶段2） =====
// VSCode 风格底部 dock：tab 头 + iframe 内容区
function PanelDock({
  uiState,
  initialHeight,
  onHeightCommit
}: {
  uiState: UiState | null
  /** 上次存的偏好高度（D128）。没有就用面板声明的 defaultHeight。 */
  initialHeight?: number
  /** 拖拽结束才回调 —— 过程每帧写盘会在 SMB 上卡住界面 */
  onHeightCommit?: (h: number) => void
}) {
  const panels = uiState?.panels.panels ?? []
  const activeKey = uiState?.panels.active
  // 当前激活面板的 HTML（按 pluginId/panelId 缓存，切 tab 时拉取）
  const [panelHtml, setPanelHtml] = useState<Record<string, string>>({})
  const [loadingKey, setLoadingKey] = useState<string | null>(null)
  const [dockHeight, setDockHeight] = useState<number>(initialHeight ?? 280)
  // 拖拽过程中读不到最新 state（effect 闭包会捕获旧值），用 ref 给 mouseup 用
  const dockHeightRef = useRef<number>(initialHeight ?? 280)
  // 用户拖过之后就别再被 defaultHeight 覆盖 —— 否则一装新面板/一刷新，
  // 他刚调好的高度就跳回去了。
  const userResized = useRef(false)
  const [dragging, setDragging] = useState(false)

  // 取当前激活面板
  const activePanel: Panel | null = activeKey
    ? panels.find(p => p.pluginId === activeKey[0] && p.panelId === activeKey[1]) ?? null
    : panels.find(p => p.visible && !p.minimized) ?? null

  // 计算期望高度（取所有可见面板 defaultHeight 最大值）
  const desiredHeight = panels.length > 0
    ? Math.max(...panels.map(p => p.defaultHeight || 280), 200)
    : 280

  // 偏好是异步到货的：PanelDock 挂载时 initialHeight 往往还是 undefined，
  // 光靠 useState 初值会把 280 定死。到货后再应用一次。
  useEffect(() => {
    if (initialHeight && !userResized.current) {
      setDockHeight(initialHeight)
      dockHeightRef.current = initialHeight
    }
  }, [initialHeight])

  useEffect(() => {
    if (panels.length === 0) return
    if (userResized.current) return // 尊重用户拖出来的高度
    if (initialHeight) return // 有存过的偏好就按偏好，不按插件声明的 defaultHeight
    setDockHeight(desiredHeight)
  }, [desiredHeight, panels.length, initialHeight])

  // 拖拽调高：面板固定贴窗口底部，所以高度 = 窗口高 - 指针 Y。
  // 下限 120（再低连一行标题都放不下），上限 75% 窗口高（不能把主内容挤没）。
  useEffect(() => {
    if (!dragging) return
    const onMove = (e: MouseEvent) => {
      const h = window.innerHeight - e.clientY
      const max = Math.round(window.innerHeight * 0.75)
      const next = Math.max(120, Math.min(h, max))
      setDockHeight(next)
      dockHeightRef.current = next
      userResized.current = true
    }
    const onUp = () => {
      setDragging(false)
      // 拖完才落盘（D128）：过程写盘太频繁，中途高度也不值得存
      onHeightCommit?.(dockHeightRef.current)
    }
    window.addEventListener('mousemove', onMove)
    window.addEventListener('mouseup', onUp)
    // 拖拽时禁止选中文本，否则会整页泛蓝
    const prevSelect = document.body.style.userSelect
    document.body.style.userSelect = 'none'
    return () => {
      window.removeEventListener('mousemove', onMove)
      window.removeEventListener('mouseup', onUp)
      document.body.style.userSelect = prevSelect
    }
  }, [dragging])

  // 切 tab 时拉面板 HTML
  useEffect(() => {
    if (!activePanel) return
    const key = `${activePanel.pluginId}/${activePanel.panelId}`
    if (panelHtml[key] || loadingKey === key) return
    setLoadingKey(key)
    api.getPluginPanelHtml(activePanel.pluginId, activePanel.panelId)
      .then(html => {
        setPanelHtml(prev => ({ ...prev, [key]: html }))
      })
      .catch(err => {
        console.error(`面板 HTML 加载失败: ${key}`, err)
      })
      .finally(() => setLoadingKey(null))
  }, [activePanel, panelHtml, loadingKey])

  if (panels.length === 0) return null

  const activeKey2 = activePanel
    ? `${activePanel.pluginId}/${activePanel.panelId}`
    : null

  const handleTabClick = async (p: Panel) => {
    if (p.minimized) {
      // 最小化状态先展开再激活
      await api.panelAction(p.pluginId, p.panelId, 'activate')
    } else {
      await api.panelAction(p.pluginId, p.panelId, 'activate')
    }
  }

  const handleClose = async (p: Panel) => {
    if (!p.canClose) return
    await api.panelAction(p.pluginId, p.panelId, 'hide')
  }

  const handleMinimize = async (p: Panel) => {
    if (!p.canMinimize) return
    await api.panelAction(p.pluginId, p.panelId, 'minimize')
  }

  // 当前激活面板被最小化时，dock 高度收为 0（仅 tab 头可见）
  const contentVisible = activePanel && !activePanel.minimized
  const dockContentHeight = contentVisible ? dockHeight : 0

  return (
    <section className="panel-dock" style={{ height: 'auto' }}>
      {/* 拖拽条：体检发现 280 高只能显示约 3 条列表项，而「边看列表边写」
          恰恰是笔记类插件的日常 —— 高度必须由用户决定，不能只有声明值。 */}
      <div
        className={`panel-resizer${dragging ? ' dragging' : ''}`}
        onMouseDown={e => { e.preventDefault(); setDragging(true) }}
        title="拖动调整高度"
      />
      <div className="panel-dock-tabs">
        {panels.map(p => {
          const key = `${p.pluginId}/${p.panelId}`
          const isActive = activeKey2 === key
          return (
            <div
              key={key}
              className={`panel-tab ${isActive ? 'active' : ''} ${p.minimized ? 'minimized' : ''}`}
              onClick={() => handleTabClick(p)}
              role="tab"
            >
              <span className="panel-tab-icon">{renderIcon(p.icon)}</span>
              <span className="panel-tab-title">{p.title}</span>
              {p.canMinimize && isActive && (
                <button
                  className="panel-tab-btn"
                  title={p.minimized ? '展开' : '最小化'}
                  onClick={(e) => { e.stopPropagation(); handleMinimize(p) }}
                >
                  {p.minimized ? '▲' : '▼'}
                </button>
              )}
              {p.canClose && (
                <button
                  className="panel-tab-btn close"
                  title="关闭面板"
                  onClick={(e) => { e.stopPropagation(); handleClose(p) }}
                >
                  ×
                </button>
              )}
            </div>
          )
        })}
      </div>
      <div
        className="panel-dock-content"
        style={{ height: `${dockContentHeight}px` }}
      >
        {contentVisible && activePanel && (
          (() => {
            const key = `${activePanel.pluginId}/${activePanel.panelId}`
            const html = panelHtml[key]
            if (loadingKey === key && !html) {
              return <div className="panel-loading">加载面板中…</div>
            }
            if (!html) {
              return <div className="panel-loading">面板 HTML 准备中…</div>
            }
            return (
              <iframe
                key={key}
                srcDoc={html}
                className="panel-iframe"
                title={activePanel.title}
                sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-popups"
              />
            )
          })()
        )}
      </div>
    </section>
  )
}

// ===== 顶部工具栏组件（UI 扩展点 - 阶段4） =====
// VSCode 工具栏风格：插件在顶部注册按钮，左/右两区 + priority 排序
function Toolbar({
  uiState,
  onItemClick
}: {
  uiState: UiState | null
  onItemClick: (btn: ToolbarButton) => void
}) {
  const left = uiState?.toolbar.left ?? []
  const right = uiState?.toolbar.right ?? []
  if (left.length === 0 && right.length === 0) return null

  return (
    <div className="toolbar">
      <div className="toolbar-left">
        {left.map(btn => (
          <button
            key={`${btn.pluginId}/${btn.buttonId}`}
            className="toolbar-btn"
            title={btn.tooltip || btn.label}
            onClick={() => onItemClick(btn)}
          >
            {btn.icon && <span className="toolbar-btn-icon">{renderIcon(btn.icon)}</span>}
            {btn.label && <span className="toolbar-btn-label">{btn.label}</span>}
          </button>
        ))}
      </div>
      <div className="toolbar-right">
        {right.map(btn => (
          <button
            key={`${btn.pluginId}/${btn.buttonId}`}
            className="toolbar-btn"
            title={btn.tooltip || btn.label}
            onClick={() => onItemClick(btn)}
          >
            {btn.icon && <span className="toolbar-btn-icon">{renderIcon(btn.icon)}</span>}
            {btn.label && <span className="toolbar-btn-label">{btn.label}</span>}
          </button>
        ))}
      </div>
    </div>
  )
}

// 简单图标渲染（支持 "$(name) 标题" 格式）
function renderIcon(icon: string): React.ReactNode {
  if (!icon) return null
  const m = icon.match(/^\$\(([a-z-]+)\)/)
  if (m) {
    return <span>{ICON_MAP[m[1]] || '▸'}</span>
  }
  return <span>{icon}</span>
}

// ===== 活动栏插件视图入口（UI 扩展点 - 阶段3） =====
// VSCode 风格：sidebar 下方展示插件注册的视图入口图标
// 点击切换激活 → main 区左侧出现 SidebarViewPane 显示视图内容
function SidebarActivity({ uiState }: { uiState: UiState | null }) {
  const views = uiState?.sidebar.views ?? []
  const activeKey = uiState?.sidebar.active
  if (views.length === 0) return null

  const handleClick = async (v: SidebarView) => {
    const key = `${v.pluginId}/${v.viewId}`
    const isActive = activeKey && activeKey[0] === v.pluginId && activeKey[1] === v.viewId
    if (isActive) {
      // 再次点击激活的视图 → 取消激活（关闭侧边栏视图区）
      await api.sidebarAction(v.pluginId, v.viewId, 'deactivateView')
    } else {
      await api.sidebarAction(v.pluginId, v.viewId, 'activateView')
    }
  }

  return (
    <div className="sidebar-activity">
      <div className="sidebar-activity-section">插件视图</div>
      <div className="sidebar-activity-icons">
        {views.map(v => {
          const key = `${v.pluginId}/${v.viewId}`
          const isActive = activeKey && activeKey[0] === v.pluginId && activeKey[1] === v.viewId
          return (
            <button
              key={key}
              className={`activity-icon ${isActive ? 'active' : ''}`}
              title={v.title}
              onClick={() => handleClick(v)}
            >
              <span className="activity-icon-glyph">{renderIcon(v.icon) || '▸'}</span>
              {v.badge !== null && v.badge !== undefined && v.badge > 0 && (
                <span className="activity-badge">{v.badge > 99 ? '99+' : v.badge}</span>
              )}
            </button>
          )
        })}
      </div>
    </div>
  )
}

// ===== 侧边栏视图内容区（在 main 内左侧渲染） =====
function SidebarViewPane({ uiState }: { uiState: UiState | null }) {
  const views = uiState?.sidebar.views ?? []
  const activeKey = uiState?.sidebar.active
  const activeView = activeKey
    ? views.find(v => v.pluginId === activeKey[0] && v.viewId === activeKey[1]) ?? null
    : null

  const [viewHtml, setViewHtml] = useState<Record<string, string>>({})
  const [loadingKey, setLoadingKey] = useState<string | null>(null)

  useEffect(() => {
    if (!activeView) return
    const key = `${activeView.pluginId}/${activeView.viewId}`
    if (viewHtml[key] || loadingKey === key) return
    setLoadingKey(key)
    api.getSidebarViewHtml(activeView.pluginId, activeView.viewId)
      .then(html => setViewHtml(prev => ({ ...prev, [key]: html })))
      .catch(err => console.error('侧边栏视图 HTML 加载失败:', err))
      .finally(() => setLoadingKey(null))
  }, [activeView, viewHtml, loadingKey])

  if (!activeView) return null

  const key = `${activeView.pluginId}/${activeView.viewId}`
  const html = viewHtml[key]

  return (
    <aside className="sidebar-view-pane">
      <header className="sidebar-view-header">
        <span className="sidebar-view-icon">{renderIcon(activeView.icon) || '▸'}</span>
        <span className="sidebar-view-title">{activeView.title}</span>
        <button
          className="sidebar-view-close"
          title="关闭"
          onClick={() => api.sidebarAction(activeView.pluginId, activeView.viewId, 'deactivateView')}
        >
          ×
        </button>
      </header>
      <div className="sidebar-view-content">
        {loadingKey === key && !html ? (
          <div className="sidebar-view-loading">加载中…</div>
        ) : html ? (
          <iframe
            key={key}
            srcDoc={html}
            className="sidebar-view-iframe"
            title={activeView.title}
            sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-popups"
          />
        ) : (
          <div className="sidebar-view-loading">视图 HTML 准备中…</div>
        )}
      </div>
    </aside>
  )
}

// ===== 宿主设置页（D173）=====
// 侧边栏底部「设置」入口：软件信息（版本/平台/Tauri/插件计数）与上云都收在这里，
// 不再占左侧主导航。插件自己的设置仍走 PluginSettings（由插件清单声明驱动）。
// ===== 宿主自更新（D179） =====
// 更新源写死在宿主里（GitHub Release），这里只有「检查更新」和「下载并更新」两个按钮，
// 没有地址输入框 —— 用户不需要知道 release 在哪。
function HostUpdatePanel() {
  const [phase, setPhase] = useState<'checking' | 'done' | 'installing'>('checking')
  const [info, setInfo] = useState<HostUpdateInfo | null>(null)
  const [error, setError] = useState<string | null>(null)

  const check = async () => {
    setPhase('checking')
    setError(null)
    try {
      const r = await api.checkHostUpdate()
      setInfo(r)
      setError(null)
    } catch (e) {
      setInfo(null)
      setError(String(e))
    } finally {
      setPhase('done')
    }
  }

  // 进入「软件信息」就自动查一次
  useEffect(() => {
    void check()
  }, [])

  const install = async () => {
    setPhase('installing')
    setError(null)
    try {
      await api.installHostUpdate()
      // 成功后宿主会在片刻后退出、由助手覆盖 exe 并重启；界面上停留在「正在下载并安装…」
    } catch (e) {
      setError(String(e))
      setPhase('done')
    }
  }

  const status =
    phase === 'checking' ? (
      '正在检查更新…'
    ) : phase === 'installing' ? (
      '正在下载并安装更新，完成后宿主会自动重启…'
    ) : error ? (
      <span className="update-error">{error}</span>
    ) : info && !info.hasUpdate ? (
      `已是最新版本（v${info.currentVersion}）`
    ) : info && info.hasUpdate ? (
      `发现新版本 v${info.latestVersion}（当前 v${info.currentVersion}）`
    ) : (
      ''
    )

  return (
    <section className="settings-section">
      <div className="settings-section-title">更新</div>
      <div className="update-row">
        <div className="update-status">{status}</div>
        <div className="update-actions">
          {info?.hasUpdate && !error && (
            <button
              className="btn btn-primary"
              onClick={install}
              disabled={!info.canInstall || phase === 'installing'}
              title={info.canInstall ? undefined : (info.reason ?? undefined)}
            >
              {phase === 'installing' ? '更新中…' : '下载并更新'}
            </button>
          )}
          <button
            className="btn"
            onClick={check}
            disabled={phase === 'checking' || phase === 'installing'}
          >
            检查更新
          </button>
        </div>
      </div>
      {info?.hasUpdate && !error && info.reason && <div className="update-note">{info.reason}</div>}
      {info?.hasUpdate && !error && info.notes && <div className="update-notes">{info.notes}</div>}
    </section>
  )
}

function HostSettings({
  section,
  onSection,
  onBack,
  hostInfo,
  plugins
}: {
  section: SettingsSection
  onSection: (s: SettingsSection) => void
  onBack: () => void
  hostInfo: HostInfo | null
  plugins: PluginSummary[]
}) {
  const loaded = plugins.filter(p => p.loaded).length
  return (
    <>
      <div className="topbar">
        <div className="topbar-title-row">
          <button className="btn topbar-back" onClick={onBack}>← 返回</button>
          <h2>设置</h2>
        </div>
      </div>
      <div className="settings-layout">
        <nav className="settings-nav">
          <div
            className={`settings-nav-item ${section === 'about' ? 'active' : ''}`}
            onClick={() => onSection('about')}
          >
            软件信息
          </div>
          <div
            className={`settings-nav-item ${section === 'cloud' ? 'active' : ''}`}
            onClick={() => onSection('cloud')}
          >
            上云
          </div>
        </nav>
        <div className="settings-panel">
          {section === 'about' ? (
            <div className="settings-page" style={{ maxWidth: 640 }}>
              <div className="about-card">
                <img className="about-icon" src="/app-icon.png" alt="" />
                <div>
                  <div className="about-name">Landc XiAn Host</div>
                  <div className="about-desc">插件化工具箱宿主</div>
                  <div className="about-id">landc.xian.host</div>
                </div>
              </div>
              <section className="settings-section">
                <div className="settings-section-title">软件信息</div>
                <div className="detail-kv-list">
                  <KV label="版本" value={hostInfo ? `v${hostInfo.version}` : '加载中…'} mono />
                  <KV label="平台" value={hostInfo?.platform ?? '—'} mono />
                  <KV label="Tauri 版本" value={hostInfo ? `v${hostInfo.tauri}` : '—'} mono />
                  <KV label="插件总数" value={hostInfo ? `${hostInfo.pluginCount} 个` : '—'} />
                  <KV label="已加载插件" value={`${loaded} 个`} />
                </div>
              </section>
              <HostUpdatePanel />
            </div>
          ) : (
            <CloudSettings />
          )}
        </div>
      </div>
    </>
  )
}

// ===== 设置页（D125：插件只声明，控件与存储都在宿主） =====
// 为什么不做成"插件自己画设置界面"：独立应用里会同时出现宿主设置页与插件设置页 ——
// 两个入口、同一个配置项可能两边都能改。所以只让插件声明（key/title/type/范围），
// 宿主渲染、宿主校验、宿主存储。
function PluginSettings({
  pluginId,
  pluginName,
  onBack
}: {
  pluginId: string
  pluginName: string
  onBack: () => void
}) {
  const [items, setItems] = useState<SettingView[]>([])
  const [loading, setLoading] = useState(true)
  const [err, setErr] = useState<string | null>(null)
  const [savedKey, setSavedKey] = useState<string | null>(null)

  useEffect(() => {
    let alive = true
    setLoading(true)
    api.getPluginSettings(pluginId)
      .then(v => { if (alive) { setItems(v); setErr(null) } })
      .catch(e => { if (alive) setErr(String(e)) })
      .finally(() => { if (alive) setLoading(false) })
    return () => { alive = false }
  }, [pluginId])

  const save = async (key: string, value: unknown) => {
    try {
      const v = await api.setPluginSetting(pluginId, key, value)
      setItems(prev => prev.map(x => (x.item.key === key ? { ...x, value: v } : x)))
      setErr(null)
      setSavedKey(key)
      window.setTimeout(() => setSavedKey(k => (k === key ? null : k)), 1600)
    } catch (e) {
      // 校验在后端；这里原样显示它说的话，不另编一套措辞。
      // 同时清掉「已保存」——失败还挂着成功标记，等于告诉用户存进去了。
      setSavedKey(null)
      setErr(String(e))
    }
  }

  const renderControl = (it: SettingView) => {
    const { item, value } = it
    switch (item.type) {
      case 'boolean':
        return (
          <input
            type="checkbox"
            checked={Boolean(value)}
            onChange={e => save(item.key, e.target.checked)}
          />
        )
      case 'number':
        return (
          <input
            type="number"
            defaultValue={String(value ?? '')}
            min={item.min ?? undefined}
            max={item.max ?? undefined}
            style={{ width: 120 }}
            onBlur={e => {
              const raw = e.target.value.trim()
              if (raw === '') return
              const n = Number(raw)
              if (Number.isNaN(n)) { setErr(`「${item.title}」需要一个数字`); return }
              save(item.key, n)
            }}
          />
        )
      case 'select':
        return (
          <select
            value={String(value ?? '')}
            onChange={e => save(item.key, e.target.value)}
            style={{ minWidth: 160 }}
          >
            {item.options.map(o => (
              <option key={o.value} value={o.value}>{o.label}</option>
            ))}
          </select>
        )
      default:
        return (
          <input
            type="text"
            defaultValue={String(value ?? '')}
            style={{ width: 280 }}
            onBlur={e => save(item.key, e.target.value)}
          />
        )
    }
  }

  return (
    <>
      <div className="topbar">
        <div className="topbar-title-row">
          <button className="btn topbar-back" onClick={onBack}>← 返回</button>
          <h2>{pluginName} 的设置</h2>
        </div>
      </div>

      {err && <div className="message error">{err}</div>}

      {loading ? (
        <div className="empty">加载中…</div>
      ) : items.length === 0 ? (
        <div className="empty">
          这个插件没有声明设置项。
          <br />
          <span style={{ fontSize: 12, opacity: 0.7 }}>
            设置项由插件在 manifest 里声明，宿主负责渲染与保存。
          </span>
        </div>
      ) : (
        <div style={{ padding: '12px 20px', maxWidth: 720 }}>
          {items.map(it => (
            <div
              key={it.item.key}
              style={{
                display: 'flex',
                gap: 12,
                alignItems: 'flex-start',
                padding: '12px 0',
                borderBottom: '1px solid var(--line)'
              }}
            >
              <div style={{ flex: 1 }}>
                <div style={{ fontWeight: 600 }}>{it.item.title}</div>
                {it.item.description && (
                  <div style={{ fontSize: 12, opacity: 0.65, marginTop: 2 }}>
                    {it.item.description}
                  </div>
                )}
                <div
                  style={{
                    fontSize: 11,
                    opacity: 0.45,
                    marginTop: 3,
                    fontFamily: 'ui-monospace, monospace'
                  }}
                >
                  {it.item.key}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, paddingTop: 2 }}>
                {renderControl(it)}
                {savedKey === it.item.key && (
                  <span style={{ fontSize: 12, color: 'var(--accent, #3f6f6a)' }}>已保存</span>
                )}
              </div>
            </div>
          ))}
          <p style={{ fontSize: 12, opacity: 0.55, marginTop: 14 }}>
            值存在 <code>config.json</code>（宿主管），插件下次加载时读到。
          </p>
        </div>
      )}
    </>
  )
}

// ===== 上云（D158 / D159）=====
// 配置 + 测试连接 + 上传快照 + 自动上传 + 云端历史快照 + 校验后恢复。
// 失败不吞：保存/测试/上传/恢复的错误都原样显示；明细来自后端报告。
function CloudSettings() {
  const [endpoint, setEndpoint] = useState('')
  const [region, setRegion] = useState('')
  const [bucket, setBucket] = useState('')
  const [accessKeyId, setAccessKeyId] = useState('')
  const [secret, setSecret] = useState('')
  const [hasSecret, setHasSecret] = useState(false)
  const [prefix, setPrefix] = useState('')
  const [pathStyle, setPathStyle] = useState(true)
  const [autoUpload, setAutoUpload] = useState(false)
  const [autoInterval, setAutoInterval] = useState('30')
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState<'save' | 'test' | 'upload' | 'list' | 'restore' | null>(null)
  const [msg, setMsg] = useState<{ kind: 'info' | 'error' | 'success'; text: string } | null>(null)
  const [report, setReport] = useState<CloudUploadReport | null>(null)
  const [restoreReport, setRestoreReport] = useState<CloudRestoreReport | null>(null)
  const [snapshots, setSnapshots] = useState<CloudSnapshot[] | null>(null)
  const [snapshotKey, setSnapshotKey] = useState('')
  const [confirmRestore, setConfirmRestore] = useState(false)

  const applyView = (v: CloudConfigView) => {
    setEndpoint(v.endpoint)
    setRegion(v.region)
    setBucket(v.bucket)
    setAccessKeyId(v.accessKeyId)
    setHasSecret(v.hasSecret)
    setPrefix(v.prefix)
    setPathStyle(v.pathStyle)
    setAutoUpload(v.autoUpload)
    setAutoInterval(String(v.autoUploadIntervalMinutes))
    setSecret('')
  }

  useEffect(() => {
    let alive = true
    Promise.all([
      api.getCloudConfig(),
      api.getCloudState().catch(() => null),
      api.getCloudRestoreState().catch(() => null)
    ])
      .then(([v, s, rs]) => {
        if (!alive) return
        applyView(v)
        setReport(s)
        setRestoreReport(rs)
      })
      .catch(e => { if (alive) setMsg({ kind: 'error', text: String(e) }) })
      .finally(() => { if (alive) setLoading(false) })
    return () => { alive = false }
  }, [])

  // 自动上传线程在后台写 cloud-state.json：页面开着时每 5 秒取一次，atMs 变了才重绘。
  useEffect(() => {
    let alive = true
    const timer = window.setInterval(() => {
      api.getCloudState()
        .then(s => {
          if (!alive || !s) return
          setReport(prev => (!prev || prev.atMs !== s.atMs) ? s : prev)
        })
        .catch(() => {})
    }, 5000)
    return () => { alive = false; window.clearInterval(timer) }
  }, [])

  const persist = async (): Promise<boolean> => {
    try {
      const minutes = Math.max(1, Math.min(10080, Math.floor(Number(autoInterval) || 30)))
      setAutoInterval(String(minutes))
      const patch: CloudConfigPatch = {
        endpoint, region, bucket, accessKeyId, prefix, pathStyle,
        autoUpload, autoUploadIntervalMinutes: minutes
      }
      if (secret) patch.secretAccessKey = secret
      const v = await api.saveCloudConfig(patch)
      setHasSecret(v.hasSecret)
      setSecret('')
      setAutoUpload(v.autoUpload)
      setAutoInterval(String(v.autoUploadIntervalMinutes))
      return true
    } catch (e) {
      setMsg({ kind: 'error', text: String(e) })
      return false
    }
  }

  const onSave = async () => {
    setBusy('save')
    setMsg(null)
    try {
      if (await persist()) setMsg({ kind: 'success', text: '配置已保存到 cloud.json' })
    } finally {
      setBusy(null)
    }
  }

  const onTest = async () => {
    setBusy('test')
    setMsg(null)
    try {
      if (!(await persist())) return
      const r = await api.testCloud()
      setMsg({ kind: r.ok ? 'success' : 'error', text: r.message })
    } catch (e) {
      setMsg({ kind: 'error', text: String(e) })
    } finally {
      setBusy(null)
    }
  }

  const onUpload = async () => {
    setBusy('upload')
    setMsg(null)
    try {
      if (!(await persist())) return
      const r = await api.uploadCloud()
      setReport(r)
      setMsg({
        kind: r.ok ? 'success' : 'error',
        text: r.ok
          ? `上传完成：${r.uploaded} 个文件，${formatSize(r.bytes)}`
          : (r.error || '上传失败')
      })
      if (r.ok && snapshots !== null) {
        api.listCloudSnapshots().then(setSnapshots).catch(() => {})
      }
    } catch (e) {
      setMsg({ kind: 'error', text: String(e) })
    } finally {
      setBusy(null)
    }
  }

  const onListSnapshots = async () => {
    setBusy('list')
    setMsg(null)
    try {
      if (!(await persist())) return
      const list = await api.listCloudSnapshots()
      setSnapshots(list)
      if (snapshotKey && !list.some(s => s.key === snapshotKey)) setSnapshotKey('')
      setMsg({
        kind: 'info',
        text: list.length ? `找到 ${list.length} 个云端快照` : '云端还没有历史快照（先上传一次）'
      })
    } catch (e) {
      setMsg({ kind: 'error', text: String(e) })
    } finally {
      setBusy(null)
    }
  }

  const onAskRestore = async () => {
    setBusy('save')
    setMsg(null)
    try {
      if (await persist()) setConfirmRestore(true)
    } finally {
      setBusy(null)
    }
  }

  const onConfirmRestore = async () => {
    setConfirmRestore(false)
    setBusy('restore')
    setMsg(null)
    try {
      const r = await api.restoreCloud(snapshotKey || null)
      setRestoreReport(r)
      setMsg({
        kind: r.ok ? 'success' : 'error',
        text: r.ok
          ? `恢复完成：写回 ${r.restored} 个文件（未变 ${r.unchanged} 个）—— 请重启宿主`
          : (r.error || '恢复失败')
      })
    } catch (e) {
      setMsg({ kind: 'error', text: String(e) })
    } finally {
      setBusy(null)
    }
  }

  const inputStyle: CSSProperties = {
    width: '100%',
    padding: '7px 10px',
    border: '1px solid var(--line)',
    borderRadius: 'var(--radius-control)',
    background: 'var(--panel)',
    color: 'var(--text)',
    fontFamily: 'inherit',
    fontSize: 13
  }

  const row = (label: string, hint: string, control: ReactNode) => (
    <div
      style={{
        display: 'flex',
        gap: 16,
        alignItems: 'flex-start',
        padding: '12px 0',
        borderBottom: '1px solid var(--line)'
      }}
    >
      <div style={{ width: 148, flexShrink: 0 }}>
        <div style={{ fontWeight: 600 }}>{label}</div>
        {hint && <div style={{ fontSize: 12, opacity: 0.65, marginTop: 2 }}>{hint}</div>}
      </div>
      <div style={{ flex: 1, minWidth: 0 }}>{control}</div>
    </div>
  )

  const cardStyle: CSSProperties = {
    marginTop: 18,
    padding: '12px 14px',
    border: '1px solid var(--line)',
    borderRadius: 'var(--radius-card)',
    background: 'var(--panel)',
    fontSize: 13
  }

  const snapLabel = (s: CloudSnapshot) =>
    (s.uploadedAtMs > 0 ? new Date(s.uploadedAtMs).toLocaleString() : '时间未知') + ' · ' + s.key

  return (
    <div className="settings-page">
      <div className="settings-page-head">
        <h3>上云 · 对象存储备份</h3>
        <div className="settings-page-actions">
          <button className="btn" onClick={onSave} disabled={busy !== null || loading}>
            {busy === 'save' ? '保存中…' : '保存配置'}
          </button>
          <button className="btn" onClick={onTest} disabled={busy !== null || loading}>
            {busy === 'test' ? '测试中…' : '测试连接'}
          </button>
          <button className="btn btn-primary" onClick={onUpload} disabled={busy !== null || loading}>
            {busy === 'upload' ? '上传中…' : '上传到对象存储'}
          </button>
        </div>
      </div>

      {msg && <div className={`alert alert-${msg.kind}`}>{msg.text}</div>}

          <p style={{ fontSize: 13, opacity: 0.75, lineHeight: 1.7, marginBottom: 14 }}>
            把本机 <code>plugin-data/</code>（插件保存的用户数据：笔记、任务、插件偏好）快照上传到
            S3 兼容对象存储。文件按内容寻址写入 <code>&lt;prefix&gt;/objects/&lt;sha前2位&gt;/&lt;sha256&gt;</code>，
            每次成功上传另写历史快照 <code>&lt;prefix&gt;/manifests/&lt;时间&gt;.json</code> 与最新清单
            <code>backup-manifest.json</code>；不会覆盖云端旧快照，也不会删除旧快照。
            插件二进制、manifest、<code>cloud.json</code> 不上传；<code>.lock</code> / <code>.tmp</code> 跳过。
          </p>

          {loading ? (
            <div className="empty" style={{ padding: '20px 0', opacity: 0.7 }}>加载配置中…</div>
          ) : (
            <>
              {row(
                'Endpoint',
                '访问域名（不带路径）',
                <input
                  type="text"
                  value={endpoint}
                  onChange={e => setEndpoint(e.target.value)}
                  placeholder="https://cos.ap-shanghai.myqcloud.com / http://127.0.0.1:9000"
                  style={inputStyle}
                />
              )}
              {row(
                'Region',
                'AWS 如 us-east-1；R2 填 auto',
                <input
                  type="text"
                  value={region}
                  onChange={e => setRegion(e.target.value)}
                  placeholder="us-east-1"
                  style={inputStyle}
                />
              )}
              {row(
                'Bucket',
                '桶名',
                <input
                  type="text"
                  value={bucket}
                  onChange={e => setBucket(e.target.value)}
                  placeholder="my-bucket"
                  style={inputStyle}
                />
              )}
              {row(
                'Access Key ID',
                '',
                <input
                  type="text"
                  value={accessKeyId}
                  onChange={e => setAccessKeyId(e.target.value)}
                  autoComplete="off"
                  style={inputStyle}
                />
              )}
              {row(
                'Secret Access Key',
                hasSecret ? '已保存；留空不修改' : '尚未保存',
                <input
                  type="password"
                  value={secret}
                  onChange={e => setSecret(e.target.value)}
                  placeholder={hasSecret ? '已保存，留空表示不修改' : '请输入 Secret Access Key'}
                  autoComplete="new-password"
                  style={inputStyle}
                />
              )}
              {row(
                'Prefix',
                '对象键前缀（可留空）',
                <input
                  type="text"
                  value={prefix}
                  onChange={e => setPrefix(e.target.value)}
                  placeholder="landc-xian-host"
                  style={inputStyle}
                />
              )}
              {row(
                '寻址方式',
                '',
                <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
                  <input
                    type="checkbox"
                    checked={pathStyle}
                    onChange={e => setPathStyle(e.target.checked)}
                  />
                  Path-style（bucket 放在路径里；MinIO / R2 / COS 通常勾选）
                </label>
              )}
              {row(
                '自动上传',
                '宿主启动期间后台线程按间隔执行',
                <div style={{ display: 'flex', gap: 10, alignItems: 'center', flexWrap: 'wrap', fontSize: 13 }}>
                  <label style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <input
                      type="checkbox"
                      checked={autoUpload}
                      onChange={e => setAutoUpload(e.target.checked)}
                    />
                    开启自动上传
                  </label>
                  <span style={{ opacity: 0.7 }}>每</span>
                  <input
                    type="number"
                    min={1}
                    max={10080}
                    value={autoInterval}
                    disabled={!autoUpload}
                    onChange={e => setAutoInterval(e.target.value)}
                    style={{ ...inputStyle, width: 90 }}
                  />
                  <span style={{ opacity: 0.7 }}>分钟</span>
                </div>
              )}

              <p style={{ fontSize: 12, opacity: 0.6, lineHeight: 1.7, marginTop: 14 }}>
                凭证保存在本机数据目录的 <code>cloud.json</code>（明文，仅本机），不会上传到对象存储。
                自动上传按上次尝试记录（无论成败）到点才再跑，失败不会每 5 秒重试打爆端点。
              </p>

              {report && (
                <div style={cardStyle}>
                  <div style={{ fontWeight: 600, marginBottom: 6 }}>
                    上次上传：{report.ok ? '成功' : '失败'}
                    {report.trigger && (
                      <span style={{ fontWeight: 400, opacity: 0.65, marginLeft: 8 }}>
                        （{report.trigger === 'auto' ? '自动' : '手动'}）
                      </span>
                    )}
                  </div>
                  <div style={{ opacity: 0.8, lineHeight: 1.8 }}>
                    时间：{new Date(report.atMs).toLocaleString()}<br />
                    文件：{report.uploaded} 个成功 / {report.failed} 个失败，
                    共 {formatSize(report.bytes)}，耗时 {report.durationMs} ms
                    {report.snapshotKey && (
                      <>
                        <br />快照：<code>{report.snapshotKey}</code>
                      </>
                    )}
                    {report.manifestKey && (
                      <>
                        <br />最新清单：<code>{report.manifestKey}</code>
                      </>
                    )}
                  </div>
                  {report.error && (
                    <div style={{ color: 'var(--danger-text)', marginTop: 6 }}>{report.error}</div>
                  )}
                  {report.failures.length > 0 && (
                    <ul style={{ margin: '8px 0 0 18px', fontSize: 12, color: 'var(--danger-text)' }}>
                      {report.failures.slice(0, 10).map((f, i) => (
                        <li key={i}><code>{f.key}</code>：{f.error}</li>
                      ))}
                      {report.failures.length > 10 && (
                        <li>……另有 {report.failures.length - 10} 条失败未显示</li>
                      )}
                    </ul>
                  )}
                </div>
              )}

              <div style={{ ...cardStyle, marginTop: 20 }}>
                <div style={{ fontWeight: 600, marginBottom: 6 }}>从云端恢复</div>
                <p style={{ fontSize: 12, opacity: 0.72, lineHeight: 1.75, marginBottom: 10 }}>
                  先把清单里的文件全部下载到暂存区，逐个校验大小与 sha256；<b>任何一个不符就中止，本机数据一字不动</b>。
                  全部通过后，先把将被覆盖的现有文件复制到
                  <code> cloud-pre-restore-&lt;时间&gt;/</code> 留底，再原子写回。
                  不会删除备份里没有的本机文件；恢复后请重启宿主，避免运行中的插件用内存旧数据再覆盖回来。
                </p>
                <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
                  <select
                    value={snapshotKey}
                    onChange={e => setSnapshotKey(e.target.value)}
                    style={{ ...inputStyle, width: 'auto', flex: 1, minWidth: 260 }}
                  >
                    <option value="">最新（backup-manifest.json）</option>
                    {(snapshots ?? []).map(s => (
                      <option key={s.key} value={s.key}>{snapLabel(s)}</option>
                    ))}
                  </select>
                  <button className="btn" onClick={onListSnapshots} disabled={busy !== null}>
                    {busy === 'list' ? '获取中…' : '刷新快照列表'}
                  </button>
                  <button className="btn btn-danger" onClick={onAskRestore} disabled={busy !== null}>
                    {busy === 'restore' ? '恢复中…' : '从所选备份恢复…'}
                  </button>
                </div>
                {snapshots === null && (
                  <div style={{ fontSize: 12, opacity: 0.55, marginTop: 6 }}>
                    还没列过云端历史快照（列举需要 ListBucket 权限；直接「恢复最新」不需要先列）
                  </div>
                )}

                {confirmRestore && (
                  <div
                    style={{
                      marginTop: 10,
                      padding: '10px 12px',
                      border: '1px solid color-mix(in srgb, var(--danger) 40%, var(--line))',
                      borderRadius: 'var(--radius-control)',
                      background: 'color-mix(in srgb, var(--danger) 8%, var(--panel))'
                    }}
                  >
                    <div style={{ lineHeight: 1.7 }}>
                      将用 <code>{snapshotKey || '最新备份（backup-manifest.json）'}</code> 覆盖本机
                      <code> plugin-data/</code> 中同路径文件；覆盖前现有文件会先留底。确认恢复？
                    </div>
                    <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                      <button className="btn btn-danger" onClick={onConfirmRestore} disabled={busy !== null}>
                        确认恢复
                      </button>
                      <button className="btn" onClick={() => setConfirmRestore(false)} disabled={busy !== null}>
                        取消
                      </button>
                    </div>
                  </div>
                )}

                {restoreReport && (
                  <div style={{ ...cardStyle, marginTop: 12 }}>
                    <div style={{ fontWeight: 600, marginBottom: 6 }}>
                      上次恢复：{restoreReport.ok ? '成功' : '失败'}
                    </div>
                    <div style={{ opacity: 0.8, lineHeight: 1.8 }}>
                      时间：{new Date(restoreReport.atMs).toLocaleString()}<br />
                      清单：<code>{restoreReport.manifestKey}</code><br />
                      写回 {restoreReport.restored} 个 / 未变 {restoreReport.unchanged} 个 / 失败 {restoreReport.failed} 个，
                      共 {formatSize(restoreReport.bytes)}，耗时 {restoreReport.durationMs} ms
                      {restoreReport.backupDir && (
                        <>
                          <br />覆盖前留底：<code>{restoreReport.backupDir}</code>
                        </>
                      )}
                    </div>
                    {restoreReport.error && (
                      <div style={{ color: 'var(--danger-text)', marginTop: 6 }}>{restoreReport.error}</div>
                    )}
                    {restoreReport.failures.length > 0 && (
                      <ul style={{ margin: '8px 0 0 18px', fontSize: 12, color: 'var(--danger-text)' }}>
                        {restoreReport.failures.slice(0, 10).map((f, i) => (
                          <li key={i}><code>{f.path}</code>：{f.error}</li>
                        ))}
                        {restoreReport.failures.length > 10 && (
                          <li>……另有 {restoreReport.failures.length - 10} 条失败未显示</li>
                        )}
                      </ul>
                    )}
                  </div>
                )}
              </div>
            </>
          )}
    </div>
  )
}

// ===== 状态栏组件（UI 扩展点 - 阶段1） =====
// VSCode 风格底部状态栏：左/右两区，插件通过 host_call("ui.statusBar.create") 注册
function StatusBar({
  uiState,
  onItemClick
}: {
  uiState: UiState | null
  onItemClick: (item: StatusBarItem) => void
}) {
  const left = uiState?.statusBar.left ?? []
  const right = uiState?.statusBar.right ?? []
  if (left.length === 0 && right.length === 0) return null

  return (
    <footer className="status-bar">
      <div className="status-bar-left">
        {left.map((item) => (
          <span
            key={`${item.pluginId}/${item.itemId}`}
            className={`status-bar-item color-${item.color || 'default'}`}
            title={item.tooltip || ''}
            onClick={() => onItemClick(item)}
            role="button"
          >
            {renderStatusBarText(item.text)}
          </span>
        ))}
      </div>
      <div className="status-bar-right">
        {right.map((item) => (
          <span
            key={`${item.pluginId}/${item.itemId}`}
            className={`status-bar-item color-${item.color || 'default'}`}
            title={item.tooltip || ''}
            onClick={() => onItemClick(item)}
            role="button"
          >
            {renderStatusBarText(item.text)}
          </span>
        ))}
      </div>
    </footer>
  )
}

/// 状态栏文本支持简单图标语法 "$(icon-name)" 前缀
/// 阶段1 用 emoji/unicode 字符；阶段3 接入正式图标库
function renderStatusBarText(text: string): React.ReactNode {
  // 支持 "$(clipboard) 文本" 形式 → 图标 + 文本
  const m = text.match(/^\$\(([a-z-]+)\)\s*(.*)$/)
  if (m) {
    const icon = ICON_MAP[m[1]] || '•'
    return (
      <>
        <span className="sb-icon">{icon}</span>
        <span className="sb-text">{m[2]}</span>
      </>
    )
  }
  return text
}

const ICON_MAP: Record<string, string> = {
  'clipboard': '📋',
  'check': '✓',
  'info': 'ℹ',
  'warning': '⚠',
  'error': '✗',
  'git-branch': '⌥',
  'terminal': '>',
  'files': '☰',
  'plug': '⚡',
}

// ===== 详情页子组件 =====

function PluginDetailView({
  detail,
  onEmbed,
  onOpenWindow,
  onConsentChanged
}: {
  detail: PluginDetail
  onEmbed: () => void
  onOpenWindow: () => void
  onConsentChanged: () => void
}) {
  const m = detail.manifest

  // 权限解析：兼容旧数组和新结构
  const perms: Permissions = isLegacyPerms(m.permissions)
    ? { db: [], fs: [], http: [], clipboard: [], notify: [], kv: [], plugin: [] }
    : m.permissions as Permissions

  const permList = isLegacyPerms(m.permissions)
    ? []
    : listPermissions(perms)

  // autoLoad 状态：detail.effectiveAutoLoad 是当前生效值（user_override ?? manifest.autoLoad）
  // detail.userAutoLoad !== null 表示用户已覆盖
  const [autoLoadOn, setAutoLoadOn] = useState<boolean>(detail.effectiveAutoLoad)
  const [autoLoadSaving, setAutoLoadSaving] = useState(false)
  const [autoLoadMsg, setAutoLoadMsg] = useState<string | null>(null)

  // 切换 autoLoad：写 prefs + 立即生效（true→加载；false→卸载）
  const toggleAutoLoad = useCallback(async (next: boolean) => {
    setAutoLoadSaving(true)
    setAutoLoadMsg(null)
    try {
      await api.setPluginAutoload(m.id, next)
      setAutoLoadOn(next)
      setAutoLoadMsg(next ? '已开启，插件立即加载' : '已关闭，插件立即卸载')
    } catch (e) {
      setAutoLoadMsg(`切换失败: ${e}`)
    } finally {
      setAutoLoadSaving(false)
      setTimeout(() => setAutoLoadMsg(null), 3000)
    }
  }, [m.id])

  // ===== 授权 =====
  // 授权状态是**独立于 detail 的一次查询**：它由 grants.json 决定，而
  // detail 只描述磁盘上的 manifest。权限被改过之后两者会不一致，正是我们要显示的。
  const [consent, setConsent] = useState<ConsentState | null>(null)
  const [consentSaving, setConsentSaving] = useState(false)
  const [consentMsg, setConsentMsg] = useState<string | null>(null)

  const loadConsent = useCallback(async () => {
    try {
      setConsent(await api.getPluginConsent(m.id))
    } catch (e) {
      setConsentMsg(`读取授权状态失败: ${e}`)
    }
  }, [m.id])

  useEffect(() => { loadConsent() }, [loadConsent])

  const decideConsent = async (allow: boolean) => {
    setConsentSaving(true)
    setConsentMsg(null)
    try {
      const next = await api.setPluginConsent(m.id, allow)
      setConsent(next)
      setConsentMsg(
        allow
          ? '已记录同意。之后只有这份权限声明继续有效时才放行；权限一旦变动会重新问你。'
          : '已撤销授权：在你的同意之前它不会被装载（已加载的那份已经放掉）。'
      )
      onConsentChanged()
    } catch (e) {
      setConsentMsg(`操作失败: ${e}`)
    } finally {
      setConsentSaving(false)
    }
  }

  return (
    <div className="detail-root">
      {/* 概述卡片 */}
      <section className="detail-section">
        <div className="detail-section-title">概述</div>
        <div className="detail-overview">
          <div className="detail-overview-name">{m.name}</div>
          <div className="detail-overview-id">{m.id}</div>
          <p className="detail-overview-desc">{m.description || '（暂无描述）'}</p>
          {m.readme && (
            <div className="detail-readme">
              {m.readme.split('\n').map((line, i) => (
                <p key={i}>{line}</p>
              ))}
            </div>
          )}
        </div>
      </section>

      {/* 基本信息 */}
      <section className="detail-section">
        <div className="detail-section-title">基本信息</div>
        <div className="detail-kv-list">
          <KV label="版本" value={`v${m.version}`} mono />
          <KV label="ABI 版本" value={`v${m.abi}`} mono />
          <KV label="最低宿主版本" value={`v${m.minHostVersion}`} mono />
          <KV label="当前宿主版本" value={`v${detail.hostVersion}`} mono />
          <KV label="作者" value={m.author || '—'} />
          <KV label="许可证" value={m.license || '—'} />
          <KV label="支持平台" value={m.platforms.join(', ')} mono />
          <KV label="入口文件" value={m.entry} mono />
          {m.homepage && <KV label="主页" value={m.homepage} link={m.homepage} />}
          {m.repository && <KV label="仓库" value={m.repository} link={m.repository} />}
          {(m.categories.length > 0) && (
            <KV label="分类" value={m.categories.join(' / ')} />
          )}
          {(m.keywords.length > 0) && (
            <KV label="关键词" value={m.keywords.join(', ')} />
          )}
        </div>
      </section>

      {/* 自动加载配置（启动即加载 vs 按需加载） */}
      <section className="detail-section">
        <div className="detail-section-title">
          启动加载策略
          <span className="detail-section-subtitle">
            决定宿主启动时是否自动加载本插件
          </span>
        </div>
        <div className="detail-autoload">
          <div className="detail-autoload-row">
            <label className="toggle-switch">
              <input
                type="checkbox"
                checked={autoLoadOn}
                disabled={autoLoadSaving}
                onChange={(e) => toggleAutoLoad(e.target.checked)}
              />
              <span className="toggle-slider"></span>
            </label>
            <div className="detail-autoload-text">
              <div className="detail-autoload-title">
                {autoLoadOn ? '启动时自动加载' : '按需加载（手动触发）'}
              </div>
              <div className="detail-autoload-hint">
                插件默认值：{m.autoLoad ? '自动加载' : '按需加载'}
                {detail.userAutoLoad !== null && (
                  <span className="detail-autoload-override">
                    （已用户覆盖：{detail.userAutoLoad ? '开' : '关'}）
                  </span>
                )}
              </div>
            </div>
          </div>
          {autoLoadMsg && (
            <div className="detail-autoload-msg">{autoLoadMsg}</div>
          )}
          <p className="detail-autoload-note">
            关闭后插件仍可手动打开（嵌入打开 / 独立窗口）时按需加载，
            不影响功能，仅影响启动速度和内存占用。
          </p>
        </div>
      </section>

      {/* 授权：这份许可绑定权限指纹，不是版本号 */}
      <section className="detail-section">
        <div className="detail-section-title">
          授权
          <span className="detail-section-subtitle">
            记的是「你同意的是哪一组权限」——权限变一条就要重新确认，改版本号不算
          </span>
        </div>
        {!consent ? (
          <div className="detail-empty">{consentMsg ?? '读取授权状态…'}</div>
        ) : (
          <div className="consent-box">
            <div className="consent-row">
              <span className={`consent-badge consent-${consent.state}`}>
                {CONSENT_LABELS[consent.state] ?? consent.state}
              </span>
              <div className="consent-text">
                <div className="consent-title">{consent.message}</div>
                {consent.state === 'needed' && (consent.added.length > 0 || consent.removed.length > 0) && (
                  <div className="consent-diff">
                    {consent.added.length > 0 && (
                      <div className="consent-diff-line">
                        <span className="consent-diff-tag consent-diff-add">新增</span>
                        {consent.added.map((p, i) => (
                          <code key={i} className="consent-pill">{p}</code>
                        ))}
                      </div>
                    )}
                    {consent.removed.length > 0 && (
                      <div className="consent-diff-line">
                        <span className="consent-diff-tag consent-diff-del">移除</span>
                        {consent.removed.map((p, i) => (
                          <code key={i} className="consent-pill">{p}</code>
                        ))}
                      </div>
                    )}
                  </div>
                )}
                {consent.state === 'denied' && consent.decidedAtUnix > 0 && (
                  <div className="consent-when">
                    拒绝于 {new Date(consent.decidedAtUnix * 1000).toLocaleString()}
                  </div>
                )}
              </div>
            </div>
            <div className="consent-actions">
              {consent.state === 'granted' ? (
                <button
                  className="btn btn-danger"
                  disabled={consentSaving}
                  onClick={() => decideConsent(false)}
                >
                  {consentSaving ? '处理中…' : '撤销授权'}
                </button>
              ) : (
                <button
                  className="btn btn-primary"
                  disabled={consentSaving}
                  onClick={() => decideConsent(true)}
                >
                  {consentSaving ? '处理中…' : '同意这些权限'}
                </button>
              )}
            </div>
            {consentMsg && <div className="consent-note">{consentMsg}</div>}
          </div>
        )}
      </section>

      {/* 运行状态 */}
      <section className="detail-section">
        <div className="detail-section-title">运行状态</div>
        <div className="detail-status-row">
          <StatusBadge ok={detail.loaded} labelTrue="已加载" labelFalse="未加载" />
          <StatusBadge ok={detail.running} labelTrue="运行中" labelFalse="未在运行" />
        </div>
        <div className="detail-kv-list" style={{ marginTop: 12 }}>
          <KV label="安装路径" value={detail.installedPath} mono />
          <KV label="数据目录" value={detail.dataPath} mono />
          <KV label="数据大小" value={formatSize(detail.dataSize)} mono />
        </div>
      </section>

      {/* 对外暴露的接口（其他插件可调用） */}
      <section className="detail-section">
        <div className="detail-section-title">
          对外暴露的接口
          <span className="detail-section-subtitle">
            其他插件可通过 host_call("plugin.call", {`{id:"${m.id}", method, params}`}) 调用
          </span>
        </div>
        {m.exports.length === 0 ? (
          <div className="detail-empty">该插件未声明任何对外接口</div>
        ) : (
          <div className="detail-exports">
            {m.exports.map((e, i) => (
              <ExportCard key={i} method={e} />
            ))}
          </div>
        )}
      </section>

      {/* 需要的宿主接口（权限声明） */}
      <section className="detail-section">
        <div className="detail-section-title">
          需要的宿主接口
          <span className="detail-section-subtitle">manifest.permissions 声明的资源能力</span>
        </div>
        {isLegacyPerms(m.permissions) ? (
          <div className="detail-perms-legacy">
            {m.permissions.map((p, i) => (
              <span key={i} className="perm-pill perm-pill-legacy">{p}</span>
            ))}
          </div>
        ) : permList.length === 0 ? (
          <div className="detail-empty">该插件未声明任何宿主接口权限</div>
        ) : (
          <div className="detail-perms">
            {permList.map(({ ns, perms }) => (
              <div key={ns} className="perm-group">
                <div className="perm-group-ns">{NS_LABELS[ns] || ns}</div>
                <div className="perm-group-items">
                  {perms.map((p, i) => (
                    <span key={i} className="perm-pill">{explainPerm(ns, p)}</span>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      {/* 依赖关系 */}
      <section className="detail-section">
        <div className="detail-section-title">
          依赖关系
          <span className="detail-section-subtitle">
            本插件声明依赖 + 哪些插件依赖本插件
          </span>
        </div>

        <div className="detail-deps-sub">声明依赖（{detail.dependencies.length}）</div>
        {detail.dependencies.length === 0 ? (
          <div className="detail-empty">无依赖</div>
        ) : (
          <div className="detail-deps">
            {detail.dependencies.map((d, i) => (
              <DepCard key={i} dep={d} />
            ))}
          </div>
        )}

        <div className="detail-deps-sub" style={{ marginTop: 16 }}>
          被依赖（{detail.dependents.length}）
        </div>
        {detail.dependents.length === 0 ? (
          <div className="detail-empty">没有其他插件依赖本插件</div>
        ) : (
          <div className="detail-dependents">
            {detail.dependents.map((d, i) => (
              <span key={i} className="dep-chip" title={d.constraint}>
                {d.name} <span className="dep-chip-id">({d.id})</span>
              </span>
            ))}
          </div>
        )}
      </section>
    </div>
  )
}

function KV({ label, value, mono, link }: { label: string; value: string; mono?: boolean; link?: string }) {
  return (
    <div className="kv-row">
      <div className="kv-label">{label}</div>
      <div className={`kv-value ${mono ? 'mono' : ''}`}>
        {link ? (
          <a href={link} target="_blank" rel="noopener noreferrer">{value}</a>
        ) : (
          value
        )}
      </div>
    </div>
  )
}

function StatusBadge({ ok, labelTrue, labelFalse }: { ok: boolean; labelTrue: string; labelFalse: string }) {
  return (
    <span className={`status-badge ${ok ? 'status-ok' : 'status-off'}`}>
      <span className="status-dot"></span>
      {ok ? labelTrue : labelFalse}
    </span>
  )
}

function ExportCard({ method }: { method: ExportMethod }) {
  return (
    <div className="export-card">
      <div className="export-card-head">
        <code className="export-card-name">{method.name}</code>
      </div>
      {method.description && (
        <div className="export-card-desc">{method.description}</div>
      )}
      {(method.params || method.returns) && (
        <div className="export-card-io">
          {method.params && (
            <div className="io-line">
              <span className="io-label">参数</span>
              <code className="io-code">{method.params}</code>
            </div>
          )}
          {method.returns && (
            <code className="io-line">
              <span className="io-label">返回</span>
              <code className="io-code">{method.returns}</code>
            </code>
          )}
        </div>
      )}
    </div>
  )
}

function DepCard({ dep }: { dep: DependencyInfo }) {
  return (
    <div className={`dep-card ${dep.satisfied ? 'dep-ok' : 'dep-miss'}`}>
      <div className="dep-card-head">
        <code className="dep-card-id">{dep.id}</code>
        <span className={`dep-state ${dep.satisfied ? 'dep-state-ok' : 'dep-state-miss'}`}>
          {dep.satisfied ? '已满足' : (dep.installedVersion ? '版本不符' : '未安装')}
        </span>
      </div>
      <div className="dep-card-detail">
        <span className="kv-inline">约束：{dep.constraint}</span>
        {dep.installedVersion ? (
          <span className="kv-inline">实际：v{dep.installedVersion}</span>
        ) : null}
      </div>
    </div>
  )
}