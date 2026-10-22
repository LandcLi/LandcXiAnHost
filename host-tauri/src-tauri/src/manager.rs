// PluginManager：插件生命周期、安装/卸载、隔离存储、加载与调用
// 从 Electron 版 manager.ts 翻译，适配 Tauri 2 API
//
// 目录约定（appDataDir = %appdata%/landc.xian.host）：
//   plugins/{id}/          插件本体（manifest + webui + native）
//   plugin-data/{id}/      插件专属数据目录（config.json + 插件自建文件）
//   plugin-data/{id}/config.json   插件配置（宿主代管，plugin_init 时注入）

use crate::host_api::HostApi;
use crate::loader::{InvokeEnvelope, PluginLoader};
use crate::manifest::{current_platform, validate_manifest, ManifestError, PluginManifest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// 持锁阶段产出的窗口创建参数
/// 调用方拿到后必须先释放 state 锁，再调 free function create_plugin_window
pub struct PreparedWindow {
    pub label: String,
    pub title: String,
    pub init_script: String,
    pub plugin_id: String,
}

/// 同步版本：调用方必须确保已在主线程（setup / e2e 内部调用）
pub fn create_plugin_window_inline(
    app: &AppHandle,
    prepared: &PreparedWindow,
) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(&prepared.label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    // about:blank + init script 写入完整内联 HTML（绕过 plugin:// 协议 origin 问题）
    let url = WebviewUrl::External(
        tauri::Url::parse("about:blank")
            .map_err(|e| format!("解析 about:blank 失败: {e}"))?,
    );
    WebviewWindowBuilder::new(app, &prepared.label, url)
        .title(&prepared.title)
        .inner_size(1024.0, 720.0)
        .decorations(true)
        .closable(true)
        .initialization_script(&prepared.init_script)
        .build()
        .map_err(|e| format!("窗口创建失败: {e}"))?;
    Ok(())
}

/// command 入口：async + run_on_main_thread + channel 同步等待结果
/// 同步 command 阻塞主线程事件循环导致 run_on_main_thread 闭包无法执行，
/// 故 async；channel 让前端拿到真实成败而非"已调度"。
pub async fn create_plugin_window(
    app: &AppHandle,
    prepared: &PreparedWindow,
) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(&prepared.label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        eprintln!("[window] 复用已存在的窗口: {}", prepared.label);
        return Ok(());
    }

    let label = prepared.label.clone();
    let title = prepared.title.clone();
    let init_script = prepared.init_script.clone();
    let plugin_id = prepared.plugin_id.clone();
    let app_clone = app.clone();

    eprintln!("[window] 创建独立窗口 label={} plugin_id={} url=about:blank", label, plugin_id);

    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let tx = std::sync::Mutex::new(Some(tx));

    app.run_on_main_thread(move || {
        let url = match tauri::Url::parse("about:blank") {
            Ok(u) => u,
            Err(e) => {
                eprintln!("[window] URL 解析失败: {e}");
                if let Ok(mut g) = tx.lock() { if let Some(s) = g.take() { let _ = s.send(Err(format!("URL parse: {e}"))); } }
                return;
            }
        };
        let result = WebviewWindowBuilder::new(&app_clone, &label, WebviewUrl::External(url))
            .title(&title)
            .inner_size(1024.0, 720.0)
            .decorations(true)
            .closable(true)
            .initialization_script(&init_script)
            .build()
            .map(|_| {
                eprintln!("[window] 窗口构建成功: {}", label);
            })
            .map_err(|e| {
                eprintln!("[window] 窗口构建失败: {e}");
                format!("build: {e}")
            });
        if let Ok(mut g) = tx.lock() { if let Some(s) = g.take() { let _ = s.send(result); } }
    })
    .map_err(|e| format!("run_on_main_thread 调度失败: {e}"))?;

    rx.recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "窗口创建超时".to_string())?
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSummary {
    pub manifest: PluginManifest,
    pub installed_path: String,
    pub data_path: String,
    pub loaded: bool,
    pub running: bool,
}

/// 详情页用的依赖项解析结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyInfo {
    /// 依赖的插件 id
    pub id: String,
    /// 声明的 semver 约束字符串
    pub constraint: String,
    /// 依赖项实际安装版本（None 表示未安装）
    pub installed_version: Option<String>,
    /// 约束是否满足（installed_version 存在且 semver_match 通过）
    pub satisfied: bool,
}

/// 详情页用的「被依赖」关系（哪些插件依赖本插件）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependentInfo {
    /// 声明依赖的插件 id
    pub id: String,
    /// 声明的 semver 约束
    pub constraint: String,
    /// 该插件名称（便于展示）
    pub name: String,
}

/// 详情页完整数据：manifest + 运行状态 + 依赖关系 + 数据目录大小
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDetail {
    pub manifest: PluginManifest,
    pub installed_path: String,
    pub data_path: String,
    pub loaded: bool,
    pub running: bool,
    /// 本插件声明的依赖项解析结果
    pub dependencies: Vec<DependencyInfo>,
    /// 哪些已安装插件依赖本插件
    pub dependents: Vec<DependentInfo>,
    /// 数据目录大小（字节）
    pub data_size: u64,
    /// 宿主版本（用于详情页展示 minHostVersion 比对）
    pub host_version: String,
    /// 用户覆盖的「启动时自动加载」值（None 表示未覆盖，用 manifest.auto_load）
    pub user_auto_load: Option<bool>,
    /// 当前实际生效的「启动时自动加载」值（= user_auto_load ?? manifest.auto_load）
    pub effective_auto_load: bool,
}

pub struct PluginManager {
    app: AppHandle,
    plugins_root: PathBuf,
    data_root: PathBuf,
    /// 用户级插件偏好存储路径（<appDataDir>/plugin-prefs.json）
    /// 结构：{ "<plugin_id>": { "autoLoad": bool|null }, ... }
    /// autoLoad=null 表示未覆盖（用插件 manifest 的默认值）
    prefs_path: PathBuf,
    /// 内存缓存：prefs 解析后的 Map（首次访问懒加载）
    prefs_cache: Mutex<Option<HashMap<String, PluginPrefs>>>,
    loaders: Mutex<HashMap<String, PluginLoader>>,
    /// ABI v3 资源代管器：插件访问 DB/FS/HTTP/Clipboard 的唯一入口
    host_api: Arc<HostApi>,
}

/// 用户对单个插件的偏好覆盖（每个字段 Option，None 表示未覆盖用 manifest 默认）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrefs {
    /// 用户覆盖的「启动时自动加载」值
    /// Some(true/false) → 用此值；None → 用 manifest.auto_load
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_load: Option<bool>,
}

impl PluginManager {
    pub fn new(app: AppHandle) -> Self {
        let data_dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| dirs::data_dir().unwrap_or_default().join("landc-xian-host"));
        let plugins_root = data_dir.join("plugins");
        let data_root = data_dir.join("plugin-data");
        let prefs_path = data_dir.join("plugin-prefs.json");
        let _ = fs::create_dir_all(&plugins_root);
        let _ = fs::create_dir_all(&data_root);
        let host_api = Arc::new(HostApi::new(data_dir.clone()));
        Self {
            app,
            plugins_root,
            data_root,
            prefs_path,
            prefs_cache: Mutex::new(None),
            loaders: Mutex::new(HashMap::new()),
            host_api,
        }
    }

    pub fn host_version(&self) -> String {
        self.app.package_info().version.to_string()
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        self.plugins_root.join(id)
    }
    pub fn data_dir_of(&self, id: &str) -> PathBuf {
        self.data_root.join(id)
    }
    pub fn config_path(&self, id: &str) -> PathBuf {
        self.data_dir_of(id).join("config.json")
    }

    // ---------- 查询 ----------

    pub fn list_installed(&self) -> Vec<PluginSummary> {
        let mut result = Vec::new();
        let host_ver = self.host_version();
        let Ok(entries) = fs::read_dir(&self.plugins_root) else { return result };
        for entry in entries.flatten() {
            let dir = entry.path();
            let manifest_path = dir.join("manifest.json");
            if !manifest_path.exists() { continue; }
            let Ok(text) = fs::read_to_string(&manifest_path) else { continue };
            let Ok(raw) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
            match validate_manifest(&raw, &host_ver) {
                Ok(manifest) => {
                    let id = manifest.id.clone();
                    let loaded = self.loaders.lock().unwrap().contains_key(&id);
                    let running = self.is_running(&id);
                    result.push(PluginSummary {
                        manifest,
                        installed_path: dir.to_string_lossy().into_owned(),
                        data_path: self.data_dir_of(&id).to_string_lossy().into_owned(),
                        loaded,
                        running,
                    });
                }
                Err(_) => { /* 损坏/不兼容：跳过 */ }
            }
        }
        result.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        result
    }

    pub fn get_manifest(&self, id: &str) -> Result<PluginManifest, ManifestError> {
        let path = self.plugin_dir(id).join("manifest.json");
        if !path.exists() {
            return Err(ManifestError::new(format!("插件未安装: {id}")));
        }
        let text = fs::read_to_string(&path).map_err(|e| ManifestError::new(format!("读取 manifest 失败: {e}")))?;
        let raw: serde_json::Value = serde_json::from_str(&text).map_err(|e| ManifestError::new(format!("manifest 非法 JSON: {e}")))?;
        validate_manifest(&raw, &self.host_version())
    }

    /// 详情页：返回插件完整信息 + 依赖关系解析 + 数据目录大小
    pub fn get_detail(&self, id: &str) -> Result<PluginDetail, ManifestError> {
        let manifest = self.get_manifest(id)?;
        let installed_path = self.plugin_dir(id).to_string_lossy().into_owned();
        let data_path = self.data_dir_of(id).to_string_lossy().into_owned();
        let loaded = self.loaders.lock().unwrap().contains_key(id);
        let running = self.is_running(id);
        let host_version = self.host_version();

        // 收集所有已安装插件 manifest（id → manifest）用于解析依赖关系
        let all = self.collect_all_manifests();

        // 解析本插件声明的依赖
        let dependencies: Vec<DependencyInfo> = manifest.dependencies.iter()
            .map(|(dep_id, constraint)| {
                let installed_version = all.get(dep_id).map(|m| m.version.clone());
                let satisfied = match &installed_version {
                    Some(v) => crate::manifest::semver_match(constraint, v),
                    None => false,
                };
                DependencyInfo {
                    id: dep_id.clone(),
                    constraint: constraint.clone(),
                    installed_version,
                    satisfied,
                }
            })
            .collect();

        // 反查：哪些已安装插件依赖本插件
        let dependents: Vec<DependentInfo> = all.iter()
            .filter(|(other_id, _)| *other_id != id)
            .filter_map(|(other_id, m)| {
                m.dependencies.get(id).map(|constraint| DependentInfo {
                    id: other_id.clone(),
                    constraint: constraint.clone(),
                    name: m.name.clone(),
                })
            })
            .collect();

        // 数据目录大小
        let data_size = dir_size(&self.data_dir_of(id));

        // 用户覆盖的 autoLoad 值 + 当前生效值
        let user_auto_load = self.get_user_autoload(id);
        let effective_auto_load = self.get_effective_autoload(id);

        Ok(PluginDetail {
            manifest,
            installed_path,
            data_path,
            loaded,
            running,
            dependencies,
            dependents,
            data_size,
            host_version,
            user_auto_load,
            effective_auto_load,
        })
    }

    /// 给前端 polling 的 UI 扩展点快照（状态栏左右项等）
    pub fn get_ui_state(&self) -> crate::ui_extension::UiState {
        self.host_api.ui_registry().lock().unwrap().snapshot()
    }

    /// 暴露 UiRegistry 给 commands.rs 用于直接操作（panel_action 等需绕过 host_call）
    pub fn host_api_ui_registry(&self) -> std::sync::Arc<std::sync::Mutex<crate::ui_extension::UiRegistry>> {
        self.host_api.ui_registry()
    }

    // ---------- 用户级插件偏好（plugin-prefs.json）----------

    /// 懒加载 prefs：首次访问从磁盘读，后续走内存缓存
    /// 缓存 Mutex<Option<Map>>，None 表示未加载，Some(map) 表示已加载
    fn ensure_prefs_loaded(&self) {
        let mut cache = self.prefs_cache.lock().unwrap();
        if cache.is_some() { return; }
        let map: HashMap<String, PluginPrefs> = match fs::read_to_string(&self.prefs_path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => HashMap::new(),
        };
        *cache = Some(map);
    }

    /// 读取用户对该插件的 autoLoad 覆盖值
    /// 返回 None 表示未覆盖（应使用 manifest.auto_load）
    pub fn get_user_autoload(&self, id: &str) -> Option<bool> {
        self.ensure_prefs_loaded();
        let cache = self.prefs_cache.lock().unwrap();
        cache.as_ref()
            .and_then(|m| m.get(id))
            .and_then(|p| p.auto_load)
    }

    /// 计算当前生效的 autoLoad 值：user_override ?? manifest.auto_load
    /// 启动加载决策、详情页 effective 值展示都用此方法
    pub fn get_effective_autoload(&self, id: &str) -> bool {
        let manifest_auto = self.get_manifest(id).map(|m| m.auto_load).unwrap_or(false);
        self.get_user_autoload(id).unwrap_or(manifest_auto)
    }

    /// 设置用户对该插件的 autoLoad 覆盖值并持久化
    /// value=None 表示清除覆盖（回到 manifest 默认）
    /// 调用方负责立即生效（true → ensure_loaded；false → deactivate_force）
    pub fn set_user_autoload(&self, id: &str, value: Option<bool>) {
        self.ensure_prefs_loaded();
        let mut cache = self.prefs_cache.lock().unwrap();
        let map = cache.get_or_insert_with(HashMap::new);
        match map.get_mut(id) {
            Some(p) => { p.auto_load = value; }
            None => {
                map.insert(id.to_string(), PluginPrefs { auto_load: value });
            }
        }
        // 持久化到磁盘
        let json = serde_json::to_string_pretty(map).unwrap_or_else(|_| "{}".to_string());
        let _ = fs::write(&self.prefs_path, json);
        eprintln!("[manager] 用户偏好已保存：{} autoLoad={:?}", id, value);
    }

    /// 详情页切换 autoLoad 开关时调：写 prefs + 立即生效
    /// value=true  → ensure_loaded（加载并执行 plugin_init_v3）
    /// value=false → deactivate_force（卸载 + 清理 UiRegistry 元素）
    /// value=None → 计算回 manifest 默认值后按上述生效
    /// 返回 Ok(loaded_after) 表示生效后该插件是否仍处于已加载状态
    pub fn apply_autoload_change(&self, id: &str, value: Option<bool>) -> Result<bool, String> {
        // 先写入 prefs
        self.set_user_autoload(id, value);
        // 计算生效值
        let effective = value.unwrap_or_else(|| {
            self.get_manifest(id).map(|m| m.auto_load).unwrap_or(false)
        });
        if effective {
            // 需要 loaded：若已 loaded 直接返回 true，否则 ensure_loaded
            if self.loaders.lock().unwrap().contains_key(id) {
                return Ok(true);
            }
            self.ensure_loaded(id).map(|_| true)
        } else {
            // 需要 unloaded：deactivate_force 清理
            self.deactivate_force(id);
            Ok(false)
        }
    }

    // ---------- 安装 / 卸载 ----------

    pub fn peek_manifest_from_zip(&self, zip_path: &str) -> Result<PluginManifest, ManifestError> {
        let tmp = std::env::temp_dir().join(format!("xian-peek-{}", current_ts()));
        let _ = fs::create_dir_all(&tmp);
        if let Err(e) = extract_zip(zip_path, &tmp) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(ManifestError::new(format!("解压失败: {e}")));
        }
        let result = self.read_manifest_from_dir(&tmp);
        let _ = fs::remove_dir_all(&tmp);
        result
    }

    pub fn install_from_zip(&self, zip_path: &str) -> Result<PluginManifest, ManifestError> {
        let tmp = std::env::temp_dir().join(format!("xian-install-{}", current_ts()));
        let _ = fs::create_dir_all(&tmp);
        if let Err(e) = extract_zip(zip_path, &tmp) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(ManifestError::new(format!("解压失败: {e}")));
        }

        let manifest = self.read_manifest_from_dir(&tmp)?;
        let id = manifest.id.clone();

        // 覆盖安装：关窗 + 强制释放旧加载器（绕过依赖保护，因为即将重新加载）
        self.close_windows(&id);
        self.deactivate_force(&id);

        let target = self.plugin_dir(&id);
        let _ = fs::remove_dir_all(&target);
        let _ = fs::create_dir_all(&target);

        // 找到 manifest 所在目录，整体复制
        let source_dir = self.locate_manifest_dir(&tmp).unwrap_or(tmp.clone());
        copy_dir(&source_dir, &target).map_err(|e| ManifestError::new(format!("复制失败: {e}")))?;

        // 校验二进制存在
        let platform = current_platform();
        let bin_rel = manifest.binary.get(platform).cloned().unwrap_or_default();
        if !target.join(&bin_rel).exists() {
            let _ = fs::remove_dir_all(&target);
            return Err(ManifestError::new(format!("插件包缺少当前平台二进制: {bin_rel}")));
        }

        let _ = fs::remove_dir_all(&tmp);
        Ok(manifest)
    }

    pub fn uninstall(&self, id: &str, purge_data: bool) {
        self.close_windows(id);
        self.deactivate_force(id);
        let _ = fs::remove_dir_all(self.plugin_dir(id));
        if purge_data {
            let _ = fs::remove_dir_all(self.data_dir_of(id));
        }
    }

    fn read_manifest_from_dir(&self, dir: &Path) -> Result<PluginManifest, ManifestError> {
        let manifest_path = self.locate_manifest_dir(dir)
            .map(|d| d.join("manifest.json"))
            .ok_or_else(|| ManifestError::new("zip 中找不到 manifest.json（支持根目录或一级子目录）"))?;
        let text = fs::read_to_string(&manifest_path).map_err(|e| ManifestError::new(format!("读取 manifest 失败: {e}")))?;
        let raw: serde_json::Value = serde_json::from_str(&text).map_err(|e| ManifestError::new(format!("manifest 非法 JSON: {e}")))?;
        validate_manifest(&raw, &self.host_version())
    }

    fn locate_manifest_dir(&self, dir: &Path) -> Option<PathBuf> {
        if dir.join("manifest.json").exists() {
            return Some(dir.to_path_buf());
        }
        let Ok(entries) = fs::read_dir(dir) else { return None };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("manifest.json").exists() {
                return Some(p);
            }
        }
        None
    }

    // ---------- 加载 / 调用 ----------

    fn ensure_loaded(&self, id: &str) -> Result<(), String> {
        let mut loaders = self.loaders.lock().unwrap();
        if loaders.contains_key(id) { return Ok(()); }
        drop(loaders);

        let manifest = self.get_manifest(id).map_err(|e| e.message)?;

        // 递归加载所有依赖（先于本插件加载）
        for dep_id in manifest.dependencies.keys() {
            if let Err(e) = self.ensure_loaded(dep_id) {
                return Err(format!("加载依赖 {dep_id} 失败: {e}"));
            }
        }

        let platform = current_platform();
        let bin_rel = manifest.binary.get(platform).ok_or_else(|| format!("binary 缺少平台 {platform}"))?;
        let bin_path = self.plugin_dir(id).join(bin_rel);

        let _ = fs::create_dir_all(self.data_dir_of(id));
        let config = self.config_get(id);
        let config_json = serde_json::to_string(&config).unwrap_or_else(|_| "{}".into());

        // ABI v3：传 host_api + plugin_id + perms 给 loader，loader 决定 v3/v2
        let loader = PluginLoader::load(
            &bin_path.to_string_lossy(),
            &self.data_dir_of(id).to_string_lossy(),
            &config_json,
            id,
            self.host_api.clone(),
            manifest.permissions.clone(),
        )?;

        // 加载成功后注册跨插件调用路由（host_api.plugin_handlers 表）
        let fn_invoke_ptr = loader.fn_invoke_ptr();
        self.host_api.register_plugin_handler(id, fn_invoke_ptr);
        eprintln!("[manager] 插件 {} 已注册跨插件调用路由", id);

        // 静态声明的 UI 元素自动注册：
        // - manifest.panels：底部 dock 面板（VSCode 终端 / 输出 风格）
        // - manifest.sidebar_views：左侧活动栏视图入口（VSCode Explorer 风格）
        // 后续阶段：toolbar 等也在此自动注册
        let need_register = !manifest.panels.is_empty() || !manifest.sidebar_views.is_empty();
        if need_register {
            let registry = self.host_api.ui_registry();
            let mut reg = registry.lock().unwrap();
            for p in &manifest.panels {
                use crate::ui_extension::Panel;
                reg.panel_upsert(Panel {
                    plugin_id: id.to_string(),
                    panel_id: p.id.clone(),
                    title: p.title.clone(),
                    icon: p.icon.clone(),
                    entry: p.entry.clone(),
                    default_height: p.default_height,
                    can_close: p.can_close,
                    can_minimize: p.can_minimize,
                    // 静态声明的面板默认隐藏（visible=false），由插件或用户操作触发显示
                    visible: false,
                    minimized: false,
                    active: false,
                });
                eprintln!("[manager] 插件 {} 已注册面板 {}", id, p.id);
            }
            for v in &manifest.sidebar_views {
                use crate::ui_extension::SidebarView;
                reg.sidebar_upsert(SidebarView {
                    plugin_id: id.to_string(),
                    view_id: v.id.clone(),
                    title: v.title.clone(),
                    icon: v.icon.clone(),
                    entry: v.entry.clone(),
                    badge: None,
                    // 侧边栏视图默认可见（活动栏图标显示），但未激活
                    visible: true,
                    active: false,
                    priority: v.priority,
                });
                eprintln!("[manager] 插件 {} 已注册侧边栏视图 {}", id, v.id);
            }
        }

        self.loaders.lock().unwrap().insert(id.to_string(), loader);
        Ok(())
    }

    /// 启动时自动加载配置为 autoLoad=true 的插件：
    ///   1. 扫描 plugins 目录，收集所有校验通过的 manifest
    ///   2. 按用户偏好（plugin-prefs.json）覆盖 + manifest.auto_load 默认值
    ///      计算每个插件的 effective_auto_load（user_override ?? manifest.auto_load ?? false）
    ///   3. deps::topological_sort 算出加载顺序（依赖项在前）
    ///   4. 按序 ensure_loaded（失败只记日志不阻塞后续）
    ///   5. autoLoad=false 的插件不加载，保留在「已安装但未加载」状态
    ///      用户从详情页打开窗口/调 invoke 时会按需 ensure_loaded
    ///
    /// 设计目标：避免 VSCode 那种"一打开所有扩展都激活"导致越用越卡。
    /// 插件作者在 manifest 声明 autoLoad 控制初始行为（保守默认 false），
    /// 用户可在详情页覆盖此值（plugin-prefs.json 优先级最高）。
    ///
    /// 返回值：(成功数, 失败数, 跳过数, 失败详情列表)
    pub fn load_auto_activated(&self) -> (usize, usize, usize, Vec<(String, String)>) {
        let manifests = self.collect_all_manifests();
        if manifests.is_empty() {
            eprintln!("[manager] 启动自动加载：无已安装插件");
            return (0, 0, 0, Vec::new());
        }

        // 计算每个插件的 effective_auto_load（user_override ?? manifest.auto_load）
        let mut autoload_set: HashMap<String, bool> = HashMap::new();
        for (id, m) in &manifests {
            let user_override = self.get_user_autoload(id);
            let effective = user_override.unwrap_or(m.auto_load);
            autoload_set.insert(id.clone(), effective);
            eprintln!(
                "[manager] autoLoad 决策：{} manifest={} user={:?} effective={}",
                id, m.auto_load, user_override, effective
            );
        }

        // 只对 effective=true 的做拓扑排序（但被依赖的插件即便 effective=false 也得加载——
        // 因为加载 demo-deps(true) 时会递归 ensure_loaded 它依赖的 demo-echo）
        // 这里直接对全部 manifest 做拓扑排序，按序 ensure_loaded 时再按 effective 决定
        if let Err(errs) = crate::deps::validate_dependencies(&manifests) {
            for e in &errs {
                eprintln!("[manager] 依赖校验失败：{} ({})", e.message, e.code);
            }
        }

        let order = match crate::deps::topological_sort(&manifests) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("[manager] 拓扑排序失败：{} ({})", e.message, e.code);
                let mut ids: Vec<String> = manifests.keys().cloned().collect();
                ids.sort();
                ids
            }
        };

        // 过滤：只保留 effective=true 的插件进入加载列表
        // （ensure_loaded 内部递归加载依赖项时会自动加载 effective=false 的依赖）
        let to_load: Vec<String> = order.iter()
            .filter(|id| *autoload_set.get(*id).unwrap_or(&false))
            .cloned()
            .collect();

        eprintln!(
            "[manager] 启动自动加载列表（effective=true）：{:?}",
            to_load
        );

        let mut ok_count = 0usize;
        let mut fail_count = 0usize;
        let mut skip_count = 0usize;
        let mut failures: Vec<(String, String)> = Vec::new();

        for id in &order {
            let effective = *autoload_set.get(id).unwrap_or(&false);
            if !effective {
                skip_count += 1;
                eprintln!("[manager] 跳过（autoLoad=false）：{}", id);
                continue;
            }
            match self.ensure_loaded(id) {
                Ok(()) => {
                    ok_count += 1;
                    eprintln!("[manager] 自动加载成功：{}", id);
                }
                Err(e) => {
                    fail_count += 1;
                    failures.push((id.clone(), e.clone()));
                    eprintln!("[manager] 自动加载失败 {}：{}", id, e);
                }
            }
        }

        eprintln!(
            "[manager] 启动自动加载完成：成功 {}，失败 {}，跳过 {}",
            ok_count, fail_count, skip_count
        );
        (ok_count, fail_count, skip_count, failures)
    }

    fn deactivate(&self, id: &str) {
        // 卸载保护：检查是否还有插件依赖它（基于已安装的 manifest，而非已加载状态）
        // 若仍有依赖者，拒绝卸载
        if let Err(reason) = self.check_unload_safe(id) {
            eprintln!("[manager] 拒绝卸载 {}: {}", id, reason);
            return;
        }
        self.deactivate_force(id);
    }

    /// 强制卸载（绕过依赖保护）：覆盖安装 / uninstall 时用
    fn deactivate_force(&self, id: &str) {
        // 先注销跨插件路由（防止 plugin.call 还能命中已 dispose 的 dll）
        self.host_api.unregister_plugin_handler(id);
        // 清理插件在宿主 UI 上注册的所有元素（状态栏项等）
        self.host_api.ui_registry().lock().unwrap().clear_plugin(id);
        if let Some(mut loader) = self.loaders.lock().unwrap().remove(id) {
            loader.dispose();
        }
    }

    /// 检查卸载是否安全：没有任何已加载插件依赖它
    /// 注：基于全部已安装 manifest（不仅是已加载的）做静态检查，
    /// 因为依赖者即便未加载，下次激活时也会因依赖缺失而失败
    fn check_unload_safe(&self, id: &str) -> Result<(), String> {
        // 收集所有已安装插件 manifest
        let manifests = self.collect_all_manifests();
        for (other_id, m) in &manifests {
            if other_id == id { continue; }
            if m.dependencies.contains_key(id) {
                // 该插件依赖 id：如果它已加载，禁止卸载
                if self.loaders.lock().unwrap().contains_key(other_id) {
                    return Err(format!("插件 {other_id} 仍依赖 {id}（已加载）"));
                }
            }
        }
        Ok(())
    }

    /// 扫描 plugins 目录，读取所有已安装插件的 manifest（失败时跳过）
    pub fn collect_all_manifests(&self) -> HashMap<String, crate::manifest::PluginManifest> {
        let mut result = HashMap::new();
        let Ok(entries) = fs::read_dir(&self.plugins_root) else { return result };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() { continue; }
            let manifest_path = p.join("manifest.json");
            if !manifest_path.exists() { continue; }
            let Ok(text) = fs::read_to_string(&manifest_path) else { continue };
            let Ok(raw) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
            if let Ok(m) = validate_manifest(&raw, &self.host_version()) {
                result.insert(m.id.clone(), m);
            }
        }
        result
    }

    pub fn invoke(&self, id: &str, method: &str, params: serde_json::Value) -> InvokeEnvelope {
        if let Err(e) = self.ensure_loaded(id) {
            return InvokeEnvelope { ok: false, data: None, error: Some(crate::loader::InvokeError { code: "LOAD_ERROR".into(), message: e }) };
        }
        let mut loaders = self.loaders.lock().unwrap();
        match loaders.get_mut(id) {
            Some(loader) => loader.invoke(method, params),
            None => InvokeEnvelope { ok: false, data: None, error: Some(crate::loader::InvokeError { code: "LOAD_ERROR".into(), message: "加载器丢失".into() }) },
        }
    }

    // ---------- 配置 ----------

    pub fn config_get(&self, id: &str) -> serde_json::Value {
        let path = self.config_path(id);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or(serde_json::Value::Object(Default::default())),
            Err(_) => serde_json::Value::Object(Default::default()),
        }
    }

    pub fn config_set(&self, id: &str, patch: serde_json::Value) -> serde_json::Value {
        let mut current = self.config_get(id);
        if let (Some(cur_obj), Some(patch_obj)) = (current.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_obj {
                cur_obj.insert(k.clone(), v.clone());
            }
        }
        let _ = fs::create_dir_all(self.data_dir_of(id));
        let _ = fs::write(self.config_path(id), serde_json::to_string_pretty(&current).unwrap_or_default());
        current
    }

    pub fn get_data_path(&self, id: &str) -> String {
        let _ = fs::create_dir_all(self.data_dir_of(id));
        self.data_dir_of(id).to_string_lossy().into_owned()
    }

    // ---------- 插件窗口 ----------

    /// 持锁阶段：读 manifest + ensure_loaded + 准备窗口参数
    /// 调用方在拿到 PreparedWindow 后必须先释放 state 锁，再调 create_plugin_window
    pub fn prepare_open(&self, id: &str) -> Result<PreparedWindow, String> {
        let manifest = self.get_manifest(id).map_err(|e| e.message)?;
        // get_plugin_embed_html 内部会调 ensure_loaded，触发 monitor 启动
        let html = self.get_plugin_embed_html(id)?;
        let label = format!("plugin-{}", id.replace('.', "-"));
        let title = format!("{} — Landc XiAn Host", manifest.name);
        let init_script = build_plugin_init_script(id, &html);
        eprintln!("[window] prepare_open id={} html 大小={} 字节", id, html.len());
        Ok(PreparedWindow {
            label,
            title,
            init_script,
            plugin_id: id.to_string(),
        })
    }

    pub fn open(&self, id: &str) -> Result<(), String> {
        // 保留这个方法是给 e2e 或内部调用用的（已在主线程上下文，调同步 inline 版本）
        // command 路径走 async create_plugin_window
        let prepared = self.prepare_open(id)?;
        create_plugin_window_inline(&self.app, &prepared)
    }

    fn close_windows(&self, id: &str) {
        let label = format!("plugin-{}", id.replace('.', "-"));
        if let Some(win) = self.app.get_webview_window(&label) {
            let _ = win.destroy();
        }
    }

    fn is_running(&self, id: &str) -> bool {
        self.app.get_webview_window(&format!("plugin-{id}")).is_some()
    }

    // ---------- 嵌入视图：返回完整内联 HTML（绕过 iframe 跨域问题） ----------

    /// 生成嵌入模式 HTML：读 webui/index.html，把所有 `<link href>` 和 `<script src>`
    /// 内联成 `<style>` 和 `<script>` 块，再注入 postMessage 桥脚本。
    /// 返回的字符串塞到 iframe.srcdoc，inline script 在 about:srcdoc 上下文执行无限制。
    ///
    /// **关键**：同时调用 ensure_loaded，让插件 core 加载、后台 monitor 启动——
    /// 否则即 UI 显示了，剪贴板内容也不会被收录到 db，列表会是空的。
    pub fn get_plugin_embed_html(&self, id: &str) -> Result<String, String> {
        // 1. 先 ensure_loaded：触发 plugin_init_v3，启动后台 monitor
        if let Err(e) = self.ensure_loaded(id) {
            eprintln!("[embed] ensure_loaded 失败: {e}");
            return Err(format!("加载插件失败: {e}"));
        }
        eprintln!("[embed] 插件 {id} 已加载，开始生成内联 HTML");

        // 2. 读 webui/index.html
        let plugin_dir = self.installed_dir_of(id)
            .ok_or_else(|| format!("插件未安装: {id}"))?;
        let manifest = self.get_manifest(id).map_err(|e| e.message)?;
        let entry = manifest.entry;
        let index_path = plugin_dir.join(&entry);
        let html = fs::read_to_string(&index_path)
            .map_err(|e| {
                eprintln!("[embed] 读取 {} 失败: {e}", index_path.display());
                format!("读取 {} 失败: {e}", index_path.display())
            })?;
        eprintln!("[embed] index.html 读取成功，大小 {} 字节，开始内联资源", html.len());

        // 3. 内联 CSS/JS + 注入桥脚本
        //    相对路径基准是 index.html 所在目录（webui/），不是插件根目录
        let webui_dir = index_path.parent()
            .ok_or_else(|| "index.html 无父目录".to_string())?;
        eprintln!("[embed] webui_dir = {}", webui_dir.display());
        let inlined = inline_assets(&html, webui_dir, id);
        eprintln!("[embed] 内联完成，最终 HTML 大小 {} 字节", inlined.len());
        Ok(inlined)
    }

    /// 生成面板 dock 的 HTML：与 get_plugin_embed_html 同样的内联机制，
    /// 但读取的是 manifest.panels[id=panel_id].entry 文件（插件指定的 panel HTML）。
    ///
    /// 复用 inline_assets 函数，确保面板内的 link/script 也内联，window.host 桥注入。
    pub fn get_plugin_panel_html(&self, plugin_id: &str, panel_id: &str) -> Result<String, String> {
        // ensure_loaded 已经把 manifest.panels 注册到 UiRegistry，
        // 但面板 entry 路径还需读 manifest
        let manifest = self.get_manifest(plugin_id).map_err(|e| e.message)?;
        let panel = manifest.panels.iter().find(|p| p.id == panel_id)
            .ok_or_else(|| format!("插件 {plugin_id} 未声明面板 {panel_id}"))?;
        let plugin_dir = self.installed_dir_of(plugin_id)
            .ok_or_else(|| format!("插件未安装: {plugin_id}"))?;
        let entry_path = plugin_dir.join(&panel.entry);
        let html = fs::read_to_string(&entry_path)
            .map_err(|e| format!("读取 panel entry {} 失败: {e}", entry_path.display()))?;
        // 内联基准目录是 entry 文件所在目录
        let base_dir = entry_path.parent()
            .ok_or_else(|| "panel entry 无父目录".to_string())?;
        let inlined = inline_assets(&html, base_dir, plugin_id);
        eprintln!("[panel] 生成面板 HTML: {plugin_id}/{panel_id} 大小 {} 字节", inlined.len());
        Ok(inlined)
    }

    /// 生成侧边栏视图的 HTML：与面板/嵌入同机制，复用 inline_assets。
    pub fn get_plugin_sidebar_view_html(&self, plugin_id: &str, view_id: &str) -> Result<String, String> {
        let manifest = self.get_manifest(plugin_id).map_err(|e| e.message)?;
        let view = manifest.sidebar_views.iter().find(|v| v.id == view_id)
            .ok_or_else(|| format!("插件 {plugin_id} 未声明侧边栏视图 {view_id}"))?;
        let plugin_dir = self.installed_dir_of(plugin_id)
            .ok_or_else(|| format!("插件未安装: {plugin_id}"))?;
        let entry_path = plugin_dir.join(&view.entry);
        let html = fs::read_to_string(&entry_path)
            .map_err(|e| format!("读取 sidebar entry {} 失败: {e}", entry_path.display()))?;
        let base_dir = entry_path.parent()
            .ok_or_else(|| "sidebar entry 无父目录".to_string())?;
        let inlined = inline_assets(&html, base_dir, plugin_id);
        eprintln!("[sidebar] 生成视图 HTML: {plugin_id}/{view_id} 大小 {} 字节", inlined.len());
        Ok(inlined)
    }

    // ---------- 供 protocol.rs 查询 ----------

    pub fn is_installed(&self, id: &str) -> bool {
        self.plugin_dir(id).join("manifest.json").exists()
    }
    pub fn entry_of(&self, id: &str) -> Result<String, String> {
        self.get_manifest(id).map(|m| m.entry).map_err(|e| e.message)
    }
    pub fn installed_dir_of(&self, id: &str) -> Option<PathBuf> {
        if self.is_installed(id) {
            Some(self.plugin_dir(id))
        } else {
            None
        }
    }
}

/// 构造独立窗口的 init script：
///   1. 注册 message 监听器，转发到 `__TAURI_INTERNALS__.invoke`
///   2. document.write 写入完整内联 HTML（含 postMessage 桥）
///
/// 独立窗口加载 `about:blank`，init script 注入完整 HTML 和桥转发逻辑。
/// about:blank 继承 Tauri webview origin，`__TAURI_INTERNALS__` 一定可用。
fn build_plugin_init_script(plugin_id: &str, html: &str) -> String {
    let pid_json = serde_json::to_string(plugin_id).unwrap_or_else(|_| "\"\"".into());
    let html_json = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function() {{
  console.log('[window] init script 启动');
  // 1. 注册 message 转发器：iframe 内的 window.host 通过 postMessage 发请求，
  //    这里转发到 Tauri __TAURI_INTERNALS__.invoke，再把响应 postMessage 回去
  window.addEventListener('message', async function(e) {{
    var d = e.data;
    if (!d || d.__host !== 'req') return;
    var I = window.__TAURI_INTERNALS__;
    if (!I || typeof I.invoke !== 'function') {{
      console.error('[window] __TAURI_INTERNALS__ 不可用，无法转发 invoke 请求');
      if (e.source) e.source.postMessage({{ __host: 'resp', id: d.id, ok: false, error: '__TAURI_INTERNALS__ unavailable' }}, '*');
      return;
    }}
    try {{
      var result;
      switch (d.api) {{
        case 'plugin_invoke':
          result = await I.invoke('plugin_invoke', {{ pluginId: d.pluginId, method: d.args.method, params: d.args.params }});
          break;
        case 'plugin_config_get':
          result = await I.invoke('plugin_config_get', {{ pluginId: d.pluginId }});
          break;
        case 'plugin_config_set':
          result = await I.invoke('plugin_config_set', {{ pluginId: d.pluginId, patch: d.args.patch }});
          break;
        case 'plugin_config_get_data_path':
          result = await I.invoke('plugin_config_get_data_path', {{ pluginId: d.pluginId }});
          break;
        case 'notification_show':
          result = await I.invoke('notification_show', {{ title: d.args.title, body: d.args.body }});
          break;
        case 'host_get_host_info':
          result = await I.invoke('host_get_host_info');
          break;
        default:
          throw new Error('unknown api: ' + d.api);
      }}
      if (e.source) e.source.postMessage({{ __host: 'resp', id: d.id, ok: true, data: result }}, '*');
    }} catch (err) {{
      console.error('[window] invoke 失败:', err);
      if (e.source) e.source.postMessage({{ __host: 'resp', id: d.id, ok: false, error: String(err) }}, '*');
    }}
  }});
  console.log('[window] message 转发器已注册');
  // 2. document.write 写入完整内联 HTML
  //    about:blank 加载时 document 为空，document.write 把 HTML 写入并触发解析
  document.open();
  document.write({html});
  document.close();
  console.log('[window] HTML 已写入');
}})();
"#,
        html = html_json
    )
}

// ---------- 工具函数 ----------

fn current_ts() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn extract_zip(zip_path: &str, out_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("打开 zip 失败: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("读取 zip 失败: {e}"))?;
    archive.extract(out_dir).map_err(|e| format!("解压失败: {e}"))?;
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// 递归计算目录大小（字节）。失败时返回 0，不抛错。
fn dir_size(path: &Path) -> u64 {
    let mut total: u64 = 0;
    let Ok(entries) = fs::read_dir(path) else { return 0 };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size(&p);
        } else if let Ok(meta) = p.metadata() {
            total += meta.len();
        }
    }
    total
}

// ---------- 嵌入视图：HTML 资源内联 + postMessage 桥注入 ----------

/// 把 HTML 里所有 `<link href="x.css">` 和 `<script src="x.js">` 替换成内联块。
/// 同时注入 postMessage 桥脚本，让 iframe.srcdoc 上下文里的 window.host 通过
/// postMessage 跟父窗口（宿主外壳）通信。
pub(crate) fn inline_assets(html: &str, plugin_dir: &Path, plugin_id: &str) -> String {
    let mut out = html.to_string();

    // 1. 内联 <link rel="stylesheet" href="...">
    out = replace_stylesheets(&out, plugin_dir);

    // 2. 内联 <script src="...">（不内联已有 inline script）
    out = replace_scripts(&out, plugin_dir);

    // 3. 注入 postMessage 桥脚本到 </head> 或 <body> 后或末尾
    inject_postmessage_bridge(&mut out, plugin_id);
    out
}

fn replace_stylesheets(html: &str, dir: &Path) -> String {
    let mut result = String::with_capacity(html.len());
    let mut rest = html;
    let mut inlined_count = 0;
    let mut failed_count = 0;
    while let Some(start) = rest.find("<link") {
        result.push_str(&rest[..start]);
        let rest_after_link_start = &rest[start..];
        // 找到 link 标签结束位置（> 或 />）
        if let Some(end_off) = rest_after_link_start.find('>') {
            let tag = &rest_after_link_start[..end_off + 1];
            // 提取 href 属性值
            if let Some(href) = extract_attr(tag, "href") {
                let resolved = resolve_relative(dir, &href);
                match fs::read_to_string(&resolved) {
                    Ok(css) => {
                        eprintln!("[inline] 内联 CSS: {} ({} 字节)", href, css.len());
                        result.push_str(&format!("<style>\n{}\n</style>", css));
                        inlined_count += 1;
                    }
                    Err(e) => {
                        eprintln!("[inline] 读取 CSS 失败: {} -> {} ({})", href, resolved.display(), e);
                        // 读不到：保留原标签（开发期能看到 404）
                        result.push_str(tag);
                        failed_count += 1;
                    }
                }
            } else {
                result.push_str(tag);
            }
            rest = &rest_after_link_start[end_off + 1..];
        } else {
            result.push_str(rest_after_link_start);
            break;
        }
    }
    result.push_str(rest);
    eprintln!("[inline] CSS 内联完成：成功 {}, 失败 {}", inlined_count, failed_count);
    result
}

fn replace_scripts(html: &str, dir: &Path) -> String {
    // 匹配 <script src="..."></script>
    let mut result = String::with_capacity(html.len());
    let mut rest = html;
    let mut inlined_count = 0;
    while let Some(start) = rest.find("<script") {
        result.push_str(&rest[..start]);
        let rest_after = &rest[start..];
        if let Some(close_off) = rest_after.find('>') {
            let open_tag = &rest_after[..close_off + 1];
            // 找匹配的 </script>
            if let Some(end_close) = rest_after[close_off + 1..].find("</script>") {
                let inner = &rest_after[close_off + 1..close_off + 1 + end_close];
                if let Some(src) = extract_attr(open_tag, "src") {
                    let resolved = resolve_relative(dir, &src);
                    match fs::read_to_string(&resolved) {
                        Ok(js) => {
                            eprintln!("[inline] 内联 JS: {} ({} 字节)", src, js.len());
                            result.push_str(&format!("<script>\n{}\n</script>", js));
                            inlined_count += 1;
                        }
                        Err(e) => {
                            eprintln!("[inline] 读取 JS 失败: {} -> {} ({})", src, resolved.display(), e);
                            result.push_str(open_tag);
                            result.push_str(inner);
                            result.push_str("</script>");
                        }
                    }
                } else {
                    // inline script：原样保留
                    result.push_str(open_tag);
                    result.push_str(inner);
                    result.push_str("</script>");
                }
                rest = &rest_after[close_off + 1 + end_close + "</script>".len()..];
            } else {
                result.push_str(rest_after);
                break;
            }
        } else {
            result.push_str(rest_after);
            break;
        }
    }
    result.push_str(rest);
    eprintln!("[inline] JS 内联完成：成功 {}", inlined_count);
    result
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    // 在 tag 字符串里找 name="value" 或 name='value'
    let pat = format!("{name}=");
    let i = tag.find(&pat)?;
    let after = &tag[i + pat.len()..];
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' { return None; }
    let value_start = 1;
    let value_end = after[value_start..].find(quote)?;
    Some(after[value_start..value_start + value_end].to_string())
}

fn resolve_relative(dir: &Path, href: &str) -> PathBuf {
    // 去掉 query 和 fragment
    let cleaned = href.split(['?', '#']).next().unwrap_or(href);
    let p = std::path::Path::new(cleaned);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        canonicalize_join_local(dir, cleaned)
    }
}

/// manager 内部使用的路径规范化（与 protocol.rs 的 canonicalize_join 等价）
fn canonicalize_join_local(dir: &Path, rel: &str) -> PathBuf {
    let mut result = dir.to_path_buf();
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => { result.pop(); }
            p => result.push(p),
        }
    }
    result
}

fn inject_postmessage_bridge(html: &mut String, plugin_id: &str) {
    let pid_json = serde_json::to_string(plugin_id).unwrap_or_else(|_| "\"\"".into());
    let bridge = format!(
        r#"<script>
(function() {{
  var PID = {pid};
  var seq = 0;
  var pending = {{}};
  window.addEventListener('message', function(e) {{
    if (!e.data || e.data.__host !== 'resp') return;
    var p = pending[e.data.id];
    if (!p) return;
    delete pending[e.data.id];
    if (e.data.ok) p.resolve(e.data.data); else p.reject(new Error(e.data.error || 'invoke failed'));
  }});
  function call(api, args) {{
    return new Promise(function(resolve, reject) {{
      var id = ++seq;
      pending[id] = {{ resolve: resolve, reject: reject }};
      window.parent.postMessage({{ __host: 'req', id: id, api: api, pluginId: PID, args: args }}, '*');
    }});
  }}
  window.host = {{
    plugin: {{
      invoke: function(method, params) {{ return call('plugin_invoke', {{ method: method, params: params }}); }},
      getId: function() {{ return PID; }}
    }},
    config: {{
      get: function() {{ return call('plugin_config_get', {{}}); }},
      set: function(patch) {{ return call('plugin_config_set', {{ patch: patch }}); }},
      getDataPath: function() {{ return call('plugin_config_get_data_path', {{}}); }}
    }},
    notification: {{
      show: function(title, body) {{ return call('notification_show', {{ title: title, body: body }}); }}
    }},
    event: {{ on: function() {{ throw new Error('event bus 未实现'); }}, off: function() {{}} }},
    app: {{ getHostInfo: function() {{ return call('host_get_host_info', {{}}); }} }}
  }};
}})();
</script>"#,
        pid = pid_json
    );

    if let Some(pos) = html.find("</head>") {
        let mut s = String::with_capacity(html.len() + bridge.len());
        s.push_str(&html[..pos]);
        s.push_str(&bridge);
        s.push_str(&html[pos..]);
        *html = s;
    } else if let Some(pos) = html.find("<body>") {
        let mut s = String::with_capacity(html.len() + bridge.len());
        s.push_str(&html[..pos + 6]);
        s.push_str(&bridge);
        s.push_str(&html[pos + 6..]);
        *html = s;
    } else {
        html.push_str(&bridge);
    }
}
