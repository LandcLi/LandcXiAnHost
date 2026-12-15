// PluginManager：插件生命周期、安装/卸载、隔离存储、加载与调用
//
// 这一层**不依赖 UI 框架**（D123）：窗口能力通过 `WindowOps` 注入，桌面宿主实现它，
// CLI 用空实现。这样「安装/卸载/授权/自动加载/调用」只有一份实现，GUI 与 CLI 共用。
//
// 目录约定（data_dir = %appdata%/landc.xian.host）：
//   plugins/{id}/          插件本体（manifest + webui + native）
//   plugin-data/{id}/      插件专属数据目录（config.json + 插件自建文件）
//   plugin-data/{id}/config.json   插件配置（宿主代管，plugin_init 时注入）

use crate::host_api::HostApi;
use crate::loader::{InvokeEnvelope, PluginLoader};
use host_core::manifest::{
    current_platform, validate_manifest, ManifestError, PluginManifest, Presentation, SettingItem,
    SettingKind, SettingOption,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 运行时对「窗口」的全部要求。**只这两件事**，因为运行时只关心：
/// 卸载/覆盖安装时要关掉旧窗口，详情页要显示「运行中」。
///
/// 桌面宿主用 AppHandle 实现（`host-tauri` 的 `TauriWindows`）；
/// CLI 用 `NoWindows`（永远 false / no-op）—— 于是同一份 manager 在没有 GUI 的
/// 环境里也能完整跑通纳管流程，不需要把 tauri 拖进来。
pub trait WindowOps: Send + Sync {
    fn close(&self, label: &str);
    fn is_open(&self, label: &str) -> bool;
}

/// 没有窗口的宿主（CLI、测试、移动端形态）。
pub struct NoWindows;

impl WindowOps for NoWindows {
    fn close(&self, _label: &str) {}
    fn is_open(&self, _label: &str) -> bool {
        false
    }
}

/// 持锁阶段产出的窗口创建参数
/// 调用方拿到后必须先释放 state 锁，再调 free function create_plugin_window
pub struct PreparedWindow {
    pub label: String,
    pub title: String,
    pub init_script: String,
    pub plugin_id: String,
    /// 窗口默认尺寸：manifest 的 `window`，没声明就是历史默认 1024×720（D127）。
    pub width: f64,
    pub height: f64,
}

// `create_plugin_window` 已移到 `host-tauri/src/window.rs`（D123）：
// 建窗是宿主的事，运行时只产出 `PreparedWindow`（纯数据）。
// 这样这个 crate 不依赖 tauri，CLI 能在无图形会话的机器上编、跑。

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

/// 设置页的一项：声明（来自 manifest，插件写）+ 当前生效值（config.json，宿主管）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingView {
    pub item: SettingItem,
    pub value: serde_json::Value,
}

/// 把 `optionsFrom` 的返回（`{items:[{value,label}]}`）填进 `item.options`（D139）。
///
/// 纯函数：形状不对 / 空都**不动**（保留静态兜底）—— 动态选项失败不该让
/// 设置页打不开，最差是退回到声明里写的静态选项。label 缺省用 value。
fn apply_options_from(item: &mut SettingItem, data: Option<&serde_json::Value>) {
    let Some(items) = data
        .and_then(|d| d.get("items"))
        .and_then(|x| x.as_array())
    else {
        return;
    };
    let opts: Vec<SettingOption> = items
        .iter()
        .filter_map(|it| {
            let value = it.get("value")?.as_str()?.to_string();
            let label = it
                .get("label")
                .and_then(|x| x.as_str())
                .unwrap_or(value.as_str())
                .to_string();
            Some(SettingOption { value, label })
        })
        .collect();
    if !opts.is_empty() {
        item.options = opts;
    }
}

/// 用户没改过、插件也没写 default 时，宿主该显示什么。
/// 不返回 `null`：控件需要一个可显示的值，`null` 会让输入框空着而看起来像"没保存"。
fn effective_default(item: &SettingItem) -> serde_json::Value {
    if !item.default.is_null() {
        return item.default.clone();
    }
    match item.kind {
        SettingKind::String => serde_json::Value::String(String::new()),
        SettingKind::Boolean => serde_json::Value::Bool(false),
        SettingKind::Number => serde_json::json!(item.min.unwrap_or(0.0)),
        SettingKind::Select => item
            .options
            .first()
            .map(|o| serde_json::Value::String(o.value.clone()))
            .unwrap_or_else(|| serde_json::Value::String(String::new())),
    }
}

/// 写入前的类型与范围校验。错误信息要能直接给用户看（前端原样显示）。
fn validate_setting_value(item: &SettingItem, v: &serde_json::Value) -> Result<(), String> {
    match item.kind {
        SettingKind::String => {
            if !v.is_string() {
                return Err(format!("「{}」需要一段文字", item.title));
            }
        }
        SettingKind::Boolean => {
            if !v.is_boolean() {
                return Err(format!("「{}」只能是开或关", item.title));
            }
        }
        SettingKind::Number => {
            let n = v
                .as_f64()
                .ok_or_else(|| format!("「{}」需要一个数字", item.title))?;
            if let Some(lo) = item.min {
                if n < lo {
                    return Err(format!("「{}」不能小于 {lo}", item.title));
                }
            }
            if let Some(hi) = item.max {
                if n > hi {
                    return Err(format!("「{}」不能大于 {hi}", item.title));
                }
            }
        }
        SettingKind::Select => {
            let s = v
                .as_str()
                .ok_or_else(|| format!("「{}」需要一个选项值", item.title))?;
            if !item.options.iter().any(|o| o.value == s) {
                let allowed: Vec<&str> = item.options.iter().map(|o| o.value.as_str()).collect();
                return Err(format!("「{}」只能是 {}", item.title, allowed.join(" / ")));
            }
        }
    }
    Ok(())
}

pub struct PluginManager {
    /// `None` = 没有窗口能力（`--e2e`、CLI）。窗口相关操作变成空操作，
    /// 其余路径（安装 / 授权 / 加载 / invoke / 卸载）完全相同。
    /// 做成 Option 而不是另写一个 manager：自测与 CLI 要验的正是这几条共用的代码。
    windows: Option<Box<dyn WindowOps>>,
    plugins_root: PathBuf,
    data_root: PathBuf,
    /// 用户级插件偏好存储路径（<appDataDir>/plugin-prefs.json）
    /// 结构：{ "<plugin_id>": { "autoLoad": bool|null }, ... }
    /// autoLoad=null 表示未覆盖（用插件 manifest 的默认值）
    prefs_path: PathBuf,
    /// 内存缓存：prefs 解析后的 Map（首次访问懒加载）
    prefs_cache: Mutex<Option<HashMap<String, PluginPrefs>>>,
    loaders: Mutex<HashMap<String, PluginLoader>>,
    /// 编译期内嵌的插件（默认空，`--features embed-note` 才有）。
    ///
    /// 它们与装进来的插件**共用** manifest 校验、授权闸门、面板注册与 invoke 路径，
    /// 唯一的差别在 `ensure_loaded`：`dlopen` 换成取函数指针。
    embedded: Vec<host_core::EmbeddedPlugin>,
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

/// 宿主自己的界面偏好（D128）：面板高度、侧边栏宽度。
///
/// 为什么不塞进 `plugin-prefs.json`：那份是「**每个插件**怎么跑」（autoLoad），按插件 id 索引；
/// 这份是「**宿主**长什么样」，与插件无关。混在一起会出现
/// 「删掉这个插件，我的面板高度也跟着没了」。
///
/// 存原始值不存"夹过的值"：窗口大小会变，今天合法的 600 明天可能超出小窗口，
/// 由前端应用时按当前窗口再夹一次才是对的。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u32>,
}

/// 独立窗口 / 嵌入打开都要求 `manifest.entry` 是**能被浏览器当页面打开**的文件。
///
/// 同一个字段在不同地方被当成两样东西：`plugin://` 协议与嵌入打开把它当 HTML 入口，
/// 而安装与加载看的是 `binary[平台]`。对只有面板的插件（LandcNote），entry 写的是
/// 二进制名 —— 于是「嵌入打开」读到的是一份 dll 内容，界面白掉，用户分不清是
/// 插件不支持还是宿主坏了。
///
/// 判据：**入口不存在就明说，并且告诉他该去哪**。
fn ensure_web_entry(m: &PluginManifest) -> Result<(), String> {
    let e = m.entry.to_lowercase();
    if e.ends_with(".html") || e.ends_with(".htm") {
        return Ok(());
    }
    let hint = if m.panels.is_empty() {
        "它也没有声明面板，所以没有可打开的界面（服务端型插件，用 invoke 调）".to_string()
    } else {
        let names: Vec<&str> = m.panels.iter().map(|p| p.title.as_str()).collect();
        format!("它是面板型插件：从底部「{}」标签打开", names.join("」「"))
    };
    Err(format!(
        "插件 {} 没有嵌入页（manifest.entry = {}，不是 HTML）。{hint}。",
        m.name, m.entry
    ))
}

impl PluginManager {
    /// 带窗口能力的构造：桌面宿主传 `TauriWindows`，CLI 传 `NoWindows`。
    /// `data_dir` 由调用方给（桌面取 app_data_dir，CLI 可以指别处），
    /// 而**不是**由运行时自己去问 tauri —— 那样这个 crate 就离不开 tauri 了。
    pub fn new(windows: Box<dyn WindowOps>, data_dir: PathBuf) -> Self {
        Self::with_root(Some(windows), data_dir, crate::embedded_plugins::all())
    }

    /// 无头构造：没有窗口能力，供 `--e2e` 与 CLI 在**不建窗口**的前提下跑同一套代码。
    /// 这条路径能存在，才是「自测与 CLI 跑得起来」的前提 —— 之前它挂在 setup 里，
    /// 而非交互会话里连窗口都建不出来，于是自测一步都走不到。
    pub fn headless(data_dir: PathBuf) -> Self {
        Self::with_root(None, data_dir, crate::embedded_plugins::all())
    }

    /// 无头 + **不带内嵌插件**。
    ///
    /// 存在的理由只有一个：验「装进来的 zip」那一种产物时，内嵌插件会顶掉同 id 的
    /// 安装品（内置优先是产品语义），那样验的就不是 dlopen 那条路了。
    /// 这不是测试专用开关，而是把「内嵌表从哪来」提成参数 —— 同一个构造函数。
    pub fn headless_plain(data_dir: PathBuf) -> Self {
        Self::with_root(None, data_dir, Vec::new())
    }

    fn with_root(
        windows: Option<Box<dyn WindowOps>>,
        data_dir: PathBuf,
        embedded: Vec<host_core::EmbeddedPlugin>,
    ) -> Self {
        let plugins_root = data_dir.join("plugins");
        let data_root = data_dir.join("plugin-data");
        let prefs_path = data_dir.join("plugin-prefs.json");
        let _ = fs::create_dir_all(&plugins_root);
        let _ = fs::create_dir_all(&data_root);
        let host_api = Arc::new(HostApi::new(data_dir.clone()));

        // 内嵌插件：把随 exe 带走的 manifest / 面板页铺到插件目录，**不铺二进制**。
        // 铺完之后，下面所有「按目录扫 manifest」的路径（列表/详情/面板/授权指纹）
        // 对它和对装进来的插件完全一样 —— 这是「换个链接目标」不换行为的前提。
        if !embedded.is_empty() {
            for (id, r) in host_core::materialize_embedded(&plugins_root, &embedded) {
                match r {
                    Ok(()) => eprintln!("[manager] 内嵌插件 {id} 的资源已铺到插件目录（二进制不落盘）"),
                    Err(e) => eprintln!("[manager] 内嵌插件 {id} 铺设失败：{e}"),
                }
            }
        }

        Self {
            windows,
            plugins_root,
            data_root,
            prefs_path,
            prefs_cache: Mutex::new(None),
            loaders: Mutex::new(HashMap::new()),
            embedded,
            host_api,
        }
    }

    pub fn host_version(&self) -> String {
        // 原来取的是 tauri 的 `package_info().version`。搬进 host-runtime 后没有 tauri，
        // 统一用 crate 版本 —— 两者同源（都来自 Cargo.toml / tauri.conf.json 的 0.1.0），
        // 而 CLI 也必须能回答「宿主版本」，否则 manifest 的 minHostVersion 校验没人做。
        env!("CARGO_PKG_VERSION").to_string()
    }

    /// ② 形态判定（D125）：**内嵌**进来的插件里，有没有一个声明了 `presentation: app`。
    ///
    /// 有 → 这个 exe 就是「那个插件的应用」，外壳应当白标（隐藏插件管理/安装入口/宿主标识），
    /// 前端拿这个 id 直接打开它。
    ///
    /// 为什么要「内嵌」且「声明 app」两条同时成立：
    /// - 只看声明：用户把 note 装进自己的宿主（① 形态），宿主就白标了，别人的插件全看不见；
    /// - 只看内嵌：hello-plugin 之类被内嵌做验证的插件也会把宿主变成应用。
    ///
    /// 装进来的插件**永远不算** —— 那还是宿主，用户要看的是插件列表。
    pub fn app_shell(&self) -> Option<String> {
        for e in &self.embedded {
            if let Ok(m) = serde_json::from_str::<PluginManifest>(e.manifest_json) {
                if m.presentation == Presentation::App {
                    return Some(m.id);
                }
            }
        }
        None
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
                    Some(v) => host_core::manifest::semver_match(constraint, v),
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

    /// 这个宿主实例代表谁（D100）。只在启动时设一次，且必须在 `load_auto_activated`
    /// **之前** —— 否则 autoLoad 的插件会先在无票状态下跑一段。
    pub fn set_caller(&self, caller: host_core::perm::Caller) {
        self.host_api.set_caller(caller);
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

    /// 只看包里要什么权限，不落地任何文件。
    ///
    /// 顺序很重要：先问「要什么权限」再弹确认框。先解压再问，等于已经在
    /// 磁盘上摊开了一个用户还没同意的插件。
    pub fn peek_manifest_from_zip(&self, zip_path: &str) -> Result<PluginManifest, ManifestError> {
        host_core::install::read_manifest_from_zip(Path::new(zip_path))
            .map_err(|e| ManifestError::new(e.to_string()))
    }

    pub fn install_from_zip(&self, zip_path: &str) -> Result<PluginManifest, ManifestError> {
        // 先 peek 出 id：覆盖安装要先关窗 + 放掉旧加载器，
        // 否则 Windows 上那份 .dll 还开着，替换会失败。
        let peeked = self.peek_manifest_from_zip(zip_path)?;
        let id = peeked.id.clone();

        // 内嵌插件不能靠 zip 覆盖：`ensure_loaded` 里 `embedded::find` 优先于磁盘，
        // 所以装进去的 dll 永远不会被加载 —— 而界面读的是磁盘上的 manifest，
        // 会显示「已安装 新版本」。用户看到版本变了、行为没变，比直接拒绝坏得多。
        // 卸载那条路已经这么挡了（见 `uninstall`），安装这条路原先漏了。
        if host_core::embedded::find(&self.embedded, &id).is_some() {
            return Err(ManifestError::new(format!(
                "插件 {id} 是编译进宿主的内嵌插件，装同 id 的 zip 不会生效：\
                 加载时优先用 exe 里那一份（代码在二进制里，不读磁盘）。\
                 要换版本，得换一个内嵌了该版本的构建。"
            )));
        }

        self.close_windows(&id);
        self.deactivate_force(&id);

        // 落盘交给 core —— 与移动端是**同一份**实现：先校验全部条目名，
        // 再解到 .tmp-*，最后整体换名。桌面这套原来是自己的 extract + copy，
        // 两份实现迟早给出两种行为。
        host_core::install::install_zip(Path::new(zip_path), &self.plugins_root)
            .map(|got| got.manifest)
            .map_err(|e| ManifestError::new(e.to_string()))
    }

    /// 卸载。`force=false` 时若还有插件依赖它，**返回 Err 且什么都不动**
    /// （不关窗、不卸载加载器）—— 用户点一下「卸载」不该产生任何副作用。
    ///
    /// 这里以前是 `fn uninstall(...)`，core 的拒绝被 `eprintln` 吞掉，
    /// 命令照样 `return true`：用户看到「已卸载」，插件还在。
    pub fn uninstall(&self, id: &str, purge_data: bool, force: bool) -> Result<(), String> {
        // 内嵌插件的「卸载」是不可能实现的：代码在 exe 里。删掉目录只会让它在
        // 下次启动时原地复活 —— 那样用户看到「卸载成功」，重启后又回来了，
        // 比直接拒绝坏得多。
        if host_core::embedded::find(&self.embedded, id).is_some() {
            return Err(format!(
                "插件 {id} 是编译进宿主的内嵌插件，不能在应用内卸载。要移掉它，得换一个不带 embed-note 的构建。"
            ));
        }
        // 先在磁盘上判（core 的同一个函数），再动加载器：
        // 反过来的话，拒绝卸载会顺手把插件从内存里踢掉，形成一次「没卸载但停止运行」。
        if !force {
            let deps = host_core::install::dependents_of(&self.plugins_root, id);
            if !deps.is_empty() {
                return Err(format!(
                    "插件 {id} 还有插件依赖它：{}。先卸载它们，或强制卸载。",
                    deps.join("、")
                ));
            }
        }
        self.close_windows(id);
        self.deactivate_force(id);
        // 目录删除走 core：id 是不可信输入（它来自前端 invoke 参数），
        // 直接 `plugins_root.join(id)` 会让 `..` 删到 plugins 目录外面去。
        let del = if force {
            host_core::install::uninstall_force(&self.plugins_root, id)
        } else {
            host_core::install::uninstall(&self.plugins_root, id)
        };
        del.map_err(|e| e.to_string())?;
        if purge_data {
            let _ = fs::remove_dir_all(self.data_dir_of(id));
        }
        Ok(())
    }

    // ---------- 用户授权（grants.json，判定在 host-core）----------
    //
    // 这里只做两件事：把 core 的判定喂给调用方、把用户的决定写回磁盘。
    // 「权限变了要不要重问」那套规则一条都不许写在载体层 —— 移动端没有这些
    // 代码，规则写在桌面就等于手机上永远「已授权」。

    pub fn grants(&self) -> host_core::grant::GrantStore {
        host_core::grant::GrantStore::load(&self.plugins_root)
    }

    /// 当前这个插件的授权状态。插件没装/ manifest 坏了返回 Err。
    pub fn consent_of(&self, id: &str) -> Result<host_core::grant::Consent, ManifestError> {
        let m = self.get_manifest(id)?;
        Ok(self.grants().consent(&m))
    }

    /// 记录用户的决定（同意/拒绝）并返回记录之后的状态。
    ///
    /// **拒绝 = 不许跑，所以这里必须顺手把已加载的那份放掉。**
    /// 只落盘不卸载是不够的：`ensure_loaded` 在「已经在 loaders 里」时直接
    /// 返回 Ok，于是记录写着「已拒绝」、插件仍在内存里响应 invoke ——
    /// 界面显示「已撤销」而它还在跑，这是最坏的那种不一致。
    ///
    /// 顺序是「先停实例，再落盘」：万一写盘失败，代价是「用户得再点一次」，
    /// 而不是「记录说拒绝了、它还在跑」。
    ///
    /// 放在这个方法里而不是各个调用点：调用点现在有两个（命令、e2e），
    /// 以后还会有更多；把顺序写在调用方，迟早有一处忘掉。
    pub fn decide_consent(
        &self,
        id: &str,
        allow: bool,
    ) -> Result<host_core::grant::Consent, ManifestError> {
        let m = self.get_manifest(id)?;
        if !allow {
            self.deactivate_force(id);
        }
        let consent = {
            let mut store = self.grants();
            if allow {
                store.grant(&m);
            } else {
                store.deny(&m);
            }
            store
                .save(&self.plugins_root)
                .map_err(|e| ManifestError::new(format!("保存授权记录: {e}")))?;
            store.consent(&m)
        };

        // 同意之后**接着把自己加载起来**，前提是这个插件本来就该在启动时跑
        // （`effective_auto_load`，即用户覆盖值 ?? manifest.autoLoad）。
        //
        // 为什么必须有这一步：启动自加载会撞上「还没授权」而被闸门挡住，
        // 之后用户在详情页点了同意，插件却要等下一次启动才会加载 —— 面板型插件
        // （如 LandcNote）表现为「同意了，面板还是不出现」，用户只能再点一次别的
        // 按钮去触发。授权与加载是两件事，但用户的一次点击应当同时完成它们。
        //
        // 只重试 effective_auto_load 的插件：autoLoad=false 的插件本来就等按需加载，
        // 在这里顺手拉起来等于把「保守默认」改了。
        if allow && self.get_effective_autoload(id) {
            match self.ensure_loaded(id) {
                Ok(()) => eprintln!("[manager] 授权后已加载 {id}"),
                Err(e) => eprintln!("[manager] 授权后加载 {id} 失败（等下次触发）：{e}"),
            }
        }
        Ok(consent)
    }

    /// 加载被拒绝时给用户看的那句话。
    ///
    /// 三种状态三种说法：没问过 → 去详情页确认；问过被拒 → 明确说被拒过；
    /// 权限变了 → 把新增/移除摆出来，否则用户只会看到「又要我确认一次」。
    fn consent_error(&self, id: &str, c: &host_core::grant::Consent) -> Option<String> {
        use host_core::grant::Consent;
        match c {
            Consent::Granted => None,
            Consent::Denied { .. } => Some(format!(
                "插件 {id} 的权限曾被拒绝，需在插件详情页重新授权后才会加载"
            )),
            Consent::Needed { added, removed } => {
                let mut why = Vec::new();
                if !added.is_empty() {
                    why.push(format!("新增 {}", added.join("、")));
                }
                if !removed.is_empty() {
                    why.push(format!("移除 {}", removed.join("、")));
                }
                let detail = if why.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", why.join("；"))
                };
                Some(format!(
                    "插件 {id} 的权限尚未授权{detail}，请在插件详情页确认后加载"
                ))
            }
        }
    }

    // ---------- 加载 / 调用 ----------

    fn ensure_loaded(&self, id: &str) -> Result<(), String> {
        let loaders = self.loaders.lock().unwrap();
        if loaders.contains_key(id) { return Ok(()); }
        drop(loaders);

        let manifest = self.get_manifest(id).map_err(|e| e.message)?;

        // 权限没被同意过就不加载。**闸门放在这里**：这是唯一会让插件代码
        // 跑起来的入口（打开窗口、invoke、autoLoad、递归依赖都汇到这里），
        // 放在「打开窗口时」的话，一次 invoke 就能绕过。
        let consent = self.grants().consent(&manifest);
        if let Some(msg) = self.consent_error(id, &consent) {
            return Err(msg);
        }

        // 递归加载所有依赖（先于本插件加载）
        for dep_id in manifest.dependencies.keys() {
            if let Err(e) = self.ensure_loaded(dep_id) {
                return Err(format!("加载依赖 {dep_id} 失败: {e}"));
            }
        }

        let platform = current_platform();
        let _ = fs::create_dir_all(self.data_dir_of(id));
        let config = self.config_get(id);
        let config_json = serde_json::to_string(&config).unwrap_or_else(|_| "{}".into());

        // 内嵌插件的代码在 exe 里：不去找 `binary[平台]`，也不检查它存在。
        //
        // `mutant-dlopen` 是判据用的变异：把这条分支关掉之后，同一个探针必须变红。
        // 「探针在变异下也绿」只有一个解释 —— 它验的不是「代码在 exe 里」。
        let spec = if cfg!(feature = "mutant-dlopen") {
            None
        } else {
            host_core::embedded::find(&self.embedded, id)
        };
        let loader = if let Some(spec) = spec {
            PluginLoader::load_static(
                spec.abi,
                &self.data_dir_of(id).to_string_lossy(),
                &config_json,
                id,
                self.host_api.clone(),
                manifest.permissions.clone(),
            )?
        } else {
            let bin_rel = manifest.binary.get(platform).ok_or_else(|| format!("binary 缺少平台 {platform}"))?;
            let bin_path = self.plugin_dir(id).join(bin_rel);
            // ABI v3：传 host_api + plugin_id + perms 给 loader，loader 决定 v3/v2
            PluginLoader::load(
                &bin_path.to_string_lossy(),
                &self.data_dir_of(id).to_string_lossy(),
                &config_json,
                id,
                self.host_api.clone(),
                manifest.permissions.clone(),
            )?
        };

        // 加载成功后注册跨插件调用路由（host_api.plugin_handlers 表）
        let fn_invoke_ptr = loader.fn_invoke_ptr();
        self.host_api
            .register_plugin_handler(id, fn_invoke_ptr, manifest.requires.clone());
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
                    // 静态声明的面板默认隐藏，除非 manifest 明确写了 `defaultVisible`。
                    // 隐藏那条路要插件在运行时用 `ui.panel.show` 打开 —— 但插件 init
                    // 时静态面板还没注册完，见 `ManifestPanel::default_visible` 的说明。
                    visible: p.default_visible,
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
        if let Err(errs) = host_core::deps::validate_dependencies(&manifests) {
            for e in &errs {
                eprintln!("[manager] 依赖校验失败：{} ({})", e.message, e.code);
            }
        }

        let order = match host_core::deps::topological_sort(&manifests) {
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

    /// 卸载插件代码（dispose）。覆盖安装 / 卸载 / 撤销授权 时用。
    ///
    /// **依赖保护不在这里**：那条判据在 `host_core::install::uninstall`
    /// （两端同一份）。这里原来还有个 `deactivate` + `check_unload_safe`，
    /// 只在「依赖者已加载」时才拦，而且根本没被调用 —— 零引用的假保护
    /// 比没有保护更坏，所以删掉而不是修好。
    /// 这个插件的 dll 现在是不是在内存里。
    ///
    /// 与 `running` 的区别：`running` 问的是「插件自己说在跑吗」（要调进去），
    /// 这个只看宿主有没有持有加载器 —— 「撤销授权后实例真的被放掉了」这类断言
    /// 只能用它，因为一调 `running` 就等于又把插件调起来了。
    pub fn is_loaded(&self, id: &str) -> bool {
        self.loaders.lock().unwrap().contains_key(id)
    }

    pub(crate) fn deactivate_force(&self, id: &str) {
        // 先注销跨插件路由（防止 plugin.call 还能命中已 dispose 的 dll）
        self.host_api.unregister_plugin_handler(id);
        // 清理插件在宿主 UI 上注册的所有元素（状态栏项等）
        self.host_api.ui_registry().lock().unwrap().clear_plugin(id);
        if let Some(mut loader) = self.loaders.lock().unwrap().remove(id) {
            loader.dispose();
        }
    }

    /// 扫描 plugins 目录，读取所有已安装插件的 manifest（失败时跳过）
    pub fn collect_all_manifests(&self) -> HashMap<String, host_core::manifest::PluginManifest> {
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
        // 身份闸门（D101）：插件**业务方法**不走 `host_call`，所以票在那儿判不到。
        // 不收这一道，一张只读票照样能 `note.add` —— 而整个「带票」的意义就没了。
        // 读 manifest 失败不该拦住调用（那是另一条链路的错误），所以只在读得到时判。
        if let Ok(m) = self.get_manifest(id) {
            let caller = self.host_api.caller();
            if let Err(d) = host_core::perm::gate_plugin_invoke(&caller, &m.requires, method) {
                eprintln!("[invoke] 被身份闸门拒：{id}.{method} → {}", d.code());
                return InvokeEnvelope {
                    ok: false,
                    data: None,
                    error: Some(crate::loader::InvokeError {
                        code: d.code().into(),
                        message: d.message(),
                    }),
                };
            }
        }
        let mut loaders = self.loaders.lock().unwrap();
        match loaders.get_mut(id) {
            Some(loader) => loader.invoke(method, params),
            None => InvokeEnvelope { ok: false, data: None, error: Some(crate::loader::InvokeError { code: "LOAD_ERROR".into(), message: "加载器丢失".into() }) },
        }
    }

    // ---------- 宿主的界面偏好（ui-prefs.json，D128） ----------

    fn ui_prefs_path(&self) -> PathBuf {
        self.data_root.join("ui-prefs.json")
    }

    /// 读界面偏好。文件不存在或坏了都当空 —— 偏好丢了不该让宿主起不来。
    pub fn ui_prefs(&self) -> UiPrefs {
        fs::read_to_string(self.ui_prefs_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// 写（合并）。只校验给出的字段，没给的保持原值。
    ///
    /// 范围在这里卡死，前端拖拽时的 `Math.max/min` 只是"手感"（不让指针拖到负数），
    /// 真正的边界属于宿主 —— 否则一个坏前端就能把这个值写成 100000。
    pub fn set_ui_prefs(&self, patch: UiPrefs) -> Result<UiPrefs, String> {
        if let Some(h) = patch.panel_height {
            if !(120..=2000).contains(&h) {
                return Err(format!("面板高度 {h} 超出 120..2000"));
            }
        }
        if let Some(w) = patch.sidebar_width {
            if !(160..=800).contains(&w) {
                return Err(format!("侧边栏宽度 {w} 超出 160..800"));
            }
        }
        let mut cur = self.ui_prefs();
        if patch.panel_height.is_some() {
            cur.panel_height = patch.panel_height;
        }
        if patch.sidebar_width.is_some() {
            cur.sidebar_width = patch.sidebar_width;
        }
        let json = serde_json::to_string_pretty(&cur).unwrap_or_else(|_| "{}".to_string());
        let _ = fs::write(self.ui_prefs_path(), json);
        eprintln!("[manager] 界面偏好已保存：{:?}", cur);
        Ok(cur)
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

    // ---------- 设置（D125：宿主渲染 + 宿主存储，插件只声明） ----------

    /// 设置页要的一份数据：**声明 + 当前生效值**。
    ///
    /// 当前值优先取 `config.json`，没有就落到声明的 `default` 再落到类型零值 ——
    /// 这样「用户没改过」和「插件没写 default」不需要两种分支去表达。
    pub fn settings_of(&self, id: &str) -> Result<Vec<SettingView>, String> {
        let m = self.get_manifest(id).map_err(|e| e.message)?;
        let cfg = self.config_get(id);
        Ok(m.settings
            .iter()
            .map(|item| {
                // D139：动态选项 —— `optionsFrom` 给一个插件方法名，调它取
                // `{items:[{value,label}]}` 替换静态 options。失败（未加载/报错/空）
                // 保留静态兜底（可能为空）—— 设置页不该因为选项拉不到就整个打不开。
                let mut item = item.clone();
                if let Some(from) = item.options_from.as_deref() {
                    if !from.trim().is_empty() {
                        let env = self.invoke(id, from, serde_json::json!({}));
                        if env.ok {
                            apply_options_from(&mut item, env.data.as_ref());
                        }
                    }
                }
                let value = cfg
                    .get(&item.key)
                    .cloned()
                    .unwrap_or_else(|| effective_default(&item));
                SettingView { item, value }
            })
            .collect())
    }

    /// 写一个设置项。**按声明校验**，不因为前端传了字符串就存字符串 ——
    /// 存进去的值之后会被插件直接当真值用（比如 `autoSaveMs` 当延迟），
    /// 类型错了会在插件里炸，而那时已经看不出是设置页的锅。
    pub fn set_setting(
        &self,
        id: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let m = self.get_manifest(id).map_err(|e| e.message)?;
        let item = m
            .settings
            .iter()
            .find(|s| s.key == key)
            .ok_or_else(|| format!("插件 {id} 没有声明设置项 {key}"))?;
        validate_setting_value(item, &value)?;

        let mut patch = serde_json::Map::new();
        patch.insert(key.to_string(), value.clone());
        self.config_set(id, serde_json::Value::Object(patch));
        Ok(value)
    }

    // ---------- 插件窗口 ----------

    /// 持锁阶段：读 manifest + ensure_loaded + 准备窗口参数
    /// 调用方在拿到 PreparedWindow 后必须先释放 state 锁，再调 create_plugin_window
    pub fn prepare_open(&self, id: &str) -> Result<PreparedWindow, String> {
        let manifest = self.get_manifest(id).map_err(|e| e.message)?;
        // 先问「有没有可打开的界面」。没有就明说，而不是建一个白窗口 ——
        // 用户看到白屏只会以为宿主坏了。
        ensure_web_entry(&manifest)?;
        // ensure_loaded 触发 plugin_init_v3，启动后台 monitor / 注册 UI 扩展点
        if let Err(e) = self.ensure_loaded(id) {
            eprintln!("[window] ensure_loaded 失败: {e}");
            return Err(format!("加载插件失败: {e}"));
        }
        let label = format!("plugin-{}", id.replace('.', "-"));
        let title = format!("{} — Landc XiAn Host", manifest.name);
        // 桥脚本只注入 window.host（直接调 __TAURI_INTERNALS__.invoke）
        // HTML 由 WebView 通过 plugin:// 协议自动加载，无需 document.write
        let init_script = build_plugin_bridge_script(id);
        // 窗口尺寸（D127）：manifest 声明优先，不声明退回历史默认 1024×720。
        // 范围已在 validate_manifest 里卡过（320..4096 / 200..4096），这里不再夹。
        let (width, height) = manifest
            .window
            .map(|w| (w.width, w.height))
            .unwrap_or((1024.0, 720.0));
        eprintln!("[window] prepare_open id={} (URL=plugin://localhost/{}/)", id, id);
        Ok(PreparedWindow {
            label,
            title,
            init_script,
            plugin_id: id.to_string(),
            width,
            height,
        })
    }

    fn close_windows(&self, id: &str) {
        let label = format!("plugin-{}", id.replace('.', "-"));
        if let Some(w) = &self.windows {
            w.close(&label);
        }
    }

    fn is_running(&self, id: &str) -> bool {
        // 注意 label 的拼法必须与 close_windows/prepare_open 一致：
        // 这里原来写的是 `plugin-{id}`（没替换点），而另两处是 `plugin-{id-with-dashes}`。
        // Linux 上恰好对不上的概率更高（id 含点），与「运行中」徽章不符。
        let label = format!("plugin-{}", id.replace('.', "-"));
        self.windows
            .as_ref()
            .map(|w| w.is_open(&label))
            .unwrap_or(false)
    }
    // ---------- 嵌入视图：返回完整内联 HTML（绕过 iframe 跨域问题） ----------

    /// 生成嵌入模式 HTML：读 webui/index.html，把所有 `<link href>` 和 `<script src>`
    /// 内联成 `<style>` 和 `<script>` 块，再注入 postMessage 桥脚本。
    /// 返回的字符串塞到 iframe.srcdoc，inline script 在 about:srcdoc 上下文执行无限制。
    ///
    /// **关键**：同时调用 ensure_loaded，让插件 core 加载、后台 monitor 启动——
    /// 否则即 UI 显示了，剪贴板内容也不会被收录到 db，列表会是空的。
    pub fn get_plugin_embed_html(&self, id: &str) -> Result<String, String> {
        let manifest = self.get_manifest(id).map_err(|e| e.message)?;
        ensure_web_entry(&manifest)?;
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

/// 构造独立窗口的桥脚本：
///   - 独立窗口没有 iframe，插件 webui 直接调用 window.host
///   - 桥脚本把 window.host 的方法映射到 __TAURI_INTERNALS__.invoke
///   - HTML 由 WebView 通过 plugin:// 协议自动加载（protocol handler 读 manifest.entry）
///
/// 关于 origin：plugin:// 在 Windows WebView2 上重写为 http://plugin.localhost/，
/// 这是 Tauri webview origin，__TAURI_INTERNALS__ 一定可用。
fn build_plugin_bridge_script(plugin_id: &str) -> String {
    let pid_json = serde_json::to_string(plugin_id).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function() {{
  console.log('[window] bridge script 启动 pluginId={pid});
  var I = window.__TAURI_INTERNALS__;
  if (!I || typeof I.invoke !== 'function') {{
    console.error('[window] __TAURI_INTERNALS__ 不可用，window.host 桥无法建立');
    return;
  }}
  var pluginId = {pid};
  window.host = {{
    plugin: {{
      invoke: function(method, params) {{
        return I.invoke('plugin_invoke', {{ pluginId: pluginId, method: method, params: params }});
      }}
    }},
    config: {{
      get: function() {{
        return I.invoke('plugin_config_get', {{ pluginId: pluginId }});
      }},
      set: function(patch) {{
        return I.invoke('plugin_config_set', {{ pluginId: pluginId, patch: patch }});
      }},
      getDataPath: function() {{
        return I.invoke('plugin_config_get_data_path', {{ pluginId: pluginId }});
      }}
    }},
    app: {{
      getHostInfo: function() {{
        return I.invoke('host_get_host_info');
      }}
    }},
    notification: {{
      show: function(title, body) {{
        return I.invoke('notification_show', {{ title: title, body: body }});
      }}
    }}
  }};
  console.log('[window] window.host 桥已就绪 pluginId=' + pluginId);
}})();
"#,
        pid = pid_json
    )
}

// ---------- 工具函数 ----------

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
    // **两层 ok 不能混用**：`e.data.ok` 是 postMessage 这一层的（传没传到），
    // 恒为 true；`plugin_invoke` 的业务信封还包了一层 {{ok,data,error}}，
    // 它在 `e.data.data` 里。不分开判，插件 UI 拿到的永远是整个信封，
    // 于是 `resp.serving` 这类字段全是 undefined —— 表现为「界面能画、点了没反应」。
    if (!e.data.ok) {{ p.reject(new Error(e.data.error || 'invoke failed')); return; }}
    var payload = e.data.data;
    if (p.api === 'plugin_invoke' && payload && typeof payload === 'object' && 'ok' in payload) {{
      if (payload.ok === false) {{
        var err = payload.error || {{}};
        p.reject(new Error((err.code ? err.code + ': ' : '') + (err.message || 'invoke failed')));
        return;
      }}
      p.resolve('data' in payload ? payload.data : null);
      return;
    }}
    p.resolve(payload);
  }});
  function call(api, args) {{
    return new Promise(function(resolve, reject) {{
      var id = ++seq;
      pending[id] = {{ resolve: resolve, reject: reject, api: api }};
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

#[cfg(test)]
mod settings_tests {
    //! D125 的判据：**设置项由插件声明、宿主渲染与存储**。
    //!
    //! 三条要钉住：没改过时显示声明的默认值、写进去要按声明校验、写完能读回来。
    //! 第三条尤其重要 —— 值写进 `config.json` 之后会被插件直接当真值用
    //! （`autoSaveMs` 就是保存延迟），所以「写进去但读不回」等于设置页在骗人。

    use super::{apply_options_from, PluginManager, SettingItem, SettingKind, SettingOption};

    fn manifest() -> serde_json::Value {
        serde_json::json!({
            "id": "landc.demo",
            "name": "Demo",
            "version": "1.0.0",
            "platforms": ["win32"],
            "entry": "webui/index.html",
            "binary": { "win32": "demo.dll" },
            "settings": [
                { "key": "autoSaveMs", "title": "自动保存延迟", "type": "number",
                  "default": 550, "min": 100, "max": 5000 },
                { "key": "mode", "title": "默认视图", "type": "select", "default": "notes",
                  "options": [ {"value":"notes","label":"笔记"}, {"value":"tasks","label":"待办"} ] },
                { "key": "confirm", "title": "删除前确认", "type": "boolean", "default": true }
            ]
        })
    }

    fn setup(tag: &str) -> (std::path::PathBuf, PluginManager) {
        let dir = std::env::temp_dir().join(format!("hr-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pdir = dir.join("plugins").join("landc.demo");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest()).unwrap(),
        )
        .unwrap();
        let mgr = PluginManager::headless_plain(dir.clone()); // 不铺内嵌，别盖掉手写的 manifest
        (dir, mgr)
    }

    #[test]
    fn shows_declared_defaults_before_any_change() {
        let (dir, mgr) = setup("defaults");
        let items = mgr.settings_of("landc.demo").expect("应当能读设置");
        assert_eq!(items.len(), 3);

        let get = |k: &str| {
            items
                .iter()
                .find(|x| x.item.key == k)
                .map(|x| x.value.clone())
                .unwrap()
        };
        assert_eq!(get("autoSaveMs"), serde_json::json!(550));
        assert_eq!(get("mode"), serde_json::json!("notes"));
        assert_eq!(get("confirm"), serde_json::json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn value_must_match_declared_type_and_range() {
        let (dir, mgr) = setup("validate");

        // 类型不对
        assert!(mgr
            .set_setting("landc.demo", "autoSaveMs", serde_json::json!("很快"))
            .is_err());
        // 小于 min（100）
        let e = mgr
            .set_setting("landc.demo", "autoSaveMs", serde_json::json!(99))
            .expect_err("99 小于 min=100，必须拒");
        assert!(e.contains("不能小于"), "错误要说清边界：{e}");
        // select 不在选项里
        assert!(mgr
            .set_setting("landc.demo", "mode", serde_json::json!("calendar"))
            .is_err());
        // 没声明的 key
        assert!(mgr
            .set_setting("landc.demo", "nope", serde_json::json!(1))
            .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn written_value_survives_and_reloads_from_config() {
        let (dir, mgr) = setup("roundtrip");
        mgr.set_setting("landc.demo", "autoSaveMs", serde_json::json!(1200))
            .expect("1200 在 100..5000 内");
        mgr.set_setting("landc.demo", "mode", serde_json::json!("tasks"))
            .expect("tasks 是合法选项");

        let reread = |k: &str| {
            mgr.settings_of("landc.demo")
                .unwrap()
                .into_iter()
                .find(|x| x.item.key == k)
                .map(|x| x.value)
                .unwrap()
        };
        assert_eq!(reread("autoSaveMs"), serde_json::json!(1200));
        assert_eq!(reread("mode"), serde_json::json!("tasks"));

        // 落盘了：新开一个 manager（等同重启宿主）也要读到
        let mgr2 = PluginManager::headless_plain(dir.clone());
        let v = mgr2
            .settings_of("landc.demo")
            .unwrap()
            .into_iter()
            .find(|x| x.item.key == "autoSaveMs")
            .map(|x| x.value)
            .unwrap();
        assert_eq!(v, serde_json::json!(1200), "设置必须落盘，否则重启就丢");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D139：动态选项的填充规则（纯函数）：正常替换、空/坏形状保留兜底、label 缺省用 value。
    #[test]
    fn options_from_replaces_options_only_with_valid_items() {
        let mut item = SettingItem {
            key: "nb".into(),
            title: "默认笔记本".into(),
            description: String::new(),
            kind: SettingKind::Select,
            default: serde_json::Value::Null,
            min: None,
            max: None,
            options: vec![SettingOption { value: "a".into(), label: "A".into() }],
            options_from: Some("note.notebook.options".into()),
        };

        let data = serde_json::json!({ "items": [
            { "value": "nb1", "label": "工作" },
            { "value": "nb2", "label": "生活" }
        ]});
        apply_options_from(&mut item, Some(&data));
        assert_eq!(item.options.len(), 2);
        assert_eq!(item.options[0].value, "nb1");
        assert_eq!(item.options[0].label, "工作");

        // 空 / 坏形状 / None → 都不动（保留兜底）
        apply_options_from(&mut item, Some(&serde_json::json!({ "items": [] })));
        assert_eq!(item.options.len(), 2, "空 items 不该清掉选项");
        apply_options_from(&mut item, Some(&serde_json::json!({ "items": "x" })));
        assert_eq!(item.options.len(), 2);
        apply_options_from(&mut item, None);
        assert_eq!(item.options.len(), 2);

        // label 缺省用 value
        let mut i2 = item.clone();
        i2.options.clear();
        apply_options_from(&mut i2, Some(&serde_json::json!({ "items": [{ "value": "v1" }] })));
        assert_eq!(i2.options[0].label, "v1");
    }

    /// D139：插件没加载时 optionsFrom 调不到 → 设置页仍能打开（降级保留静态兜底）。
    #[test]
    fn options_from_degrades_when_plugin_not_loaded() {
        let dir = std::env::temp_dir().join(format!("hr-optsfrom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pdir = dir.join("plugins").join("landc.demo2");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("manifest.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "id": "landc.demo2", "name": "Demo2", "version": "1.0.0",
                "platforms": ["win32"], "entry": "webui/index.html",
                "binary": { "win32": "demo2.dll" },
                "settings": [
                    { "key": "nb", "title": "默认笔记本", "type": "select",
                      "optionsFrom": "note.notebook.options",
                      "options": [{ "value": "fallback", "label": "兜底" }] }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let mgr = PluginManager::headless_plain(dir.clone());
        let items = mgr.settings_of("landc.demo2").expect("插件没加载也要能读设置");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item.options.len(), 1, "保留静态兜底");
        assert_eq!(items[0].item.options[0].value, "fallback");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod ui_prefs_tests {
    //! D128：界面偏好（面板高度 / 侧边栏宽度）。
    //!
    //! 要钉三件事：默认是空（前端自己定默认值）、写了能读回（重启不丢）、
    //! 越界要拒（真正的边界在宿主，不在前端的 Math.min）。

    use super::{PluginManager, UiPrefs};

    fn setup(tag: &str) -> (std::path::PathBuf, PluginManager) {
        let dir = std::env::temp_dir().join(format!("hr-uiprefs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mgr = PluginManager::headless_plain(dir.clone());
        (dir, mgr)
    }

    #[test]
    fn empty_by_default() {
        let (dir, mgr) = setup("empty");
        let p = mgr.ui_prefs();
        assert_eq!(p.panel_height, None, "没存过就不该替用户决定高度");
        assert_eq!(p.sidebar_width, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_merge_and_survive_restart() {
        let (dir, mgr) = setup("roundtrip");
        mgr.set_ui_prefs(UiPrefs { panel_height: Some(520), sidebar_width: None })
            .expect("520 在 120..2000 内");
        // 只写另一个字段：前面那个不能被抹掉（合并语义）
        mgr.set_ui_prefs(UiPrefs { panel_height: None, sidebar_width: Some(300) })
            .expect("300 在 160..800 内");

        let p = mgr.ui_prefs();
        assert_eq!(p.panel_height, Some(520), "只写 sidebar 不该清掉 panel");
        assert_eq!(p.sidebar_width, Some(300));

        // 重启宿主 = 新 manager 读同一个目录
        let mgr2 = PluginManager::headless_plain(dir.clone());
        let p2 = mgr2.ui_prefs();
        assert_eq!(p2.panel_height, Some(520), "偏好必须落盘");
        assert_eq!(p2.sidebar_width, Some(300));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_range_is_rejected() {
        let (dir, mgr) = setup("range");
        assert!(
            mgr.set_ui_prefs(UiPrefs { panel_height: Some(50), sidebar_width: None }).is_err(),
            "50 太矮，必须拒（前端的夹取只是手感）"
        );
        assert!(
            mgr.set_ui_prefs(UiPrefs { panel_height: None, sidebar_width: Some(2000) }).is_err(),
            "2000 太宽"
        );
        // 被拒的写入不该留痕
        assert_eq!(mgr.ui_prefs().panel_height, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod window_ops_tests {
    //! D123 的解耦判据：**没有窗口能力时，运行时照样完整**。
    //!
    //! 这条单测守的是「CLI 能不能用同一份 manager」：
    //! 如果 `is_running` / `close_windows` 在 `windows=None` 时 panic 或返回 true，
    //! CLI 一装上插件就会炸（或谎报「运行中」）。而这类问题在 GUI 侧永远看不到。

    use super::{NoWindows, PluginManager, WindowOps};

    #[test]
    fn no_windows_never_reports_open_and_close_is_noop() {
        let w = NoWindows;
        assert!(!w.is_open("plugin-landc-note"));
        // close 不该 panic：CLI 卸载/覆盖安装时会走到它。
        w.close("plugin-landc-note");
        assert!(!w.is_open("plugin-landc-note"));
    }

    #[test]
    fn headless_manager_without_windows_keeps_working() {
        let dir = std::env::temp_dir().join(format!("host-runtime-nowin-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mgr = PluginManager::headless_plain(dir.clone());
        // 没有窗口 → 恒「没在跑」，而不是 panic。
        assert!(!mgr.is_running("landc.note"));
        // 版本仍能回答（manifest 的 minHostVersion 校验要用它）。
        assert_eq!(mgr.host_version(), env!("CARGO_PKG_VERSION"));
        // 列出空库不报错。
        assert!(mgr.list_installed().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod web_entry_tests {
    //! `ensure_web_entry` 的两条判据：**能打开的放行**、**不能打开的说明白去哪**。
    //!
    //! 为什么要有单测：这个函数守的是「点了按钮不要白屏」，而白屏只有真窗口里才看得见
    //! （窗口级验证在 `tooling/window-verify.mjs`，CI 上跑不了）。文案本身可以在这里钉 ——
    //! 窗口脚本验的是「界面里出现了这句话」，这里验的是「这句话说的是对的」。

    use super::ensure_web_entry;
    use host_core::manifest::{current_platform, validate_manifest, PluginManifest};

    fn man(entry: &str, panels_json: &str) -> PluginManifest {
        let p = current_platform();
        let json = format!(
            r#"{{ "id":"landc.note","name":"LandcNote","version":"0.1.0",
                   "platforms":["{p}"],"entry":"{entry}",
                   "binary":{{"{p}":"note_plugin.dll"}}{panels_json} }}"#
        );
        let v: serde_json::Value = serde_json::from_str(&json).expect("夹具 JSON 要合法");
        validate_manifest(&v, "9.9.9").expect("夹具要过 manifest 校验")
    }

    #[test]
    fn html_入口放行() {
        assert!(ensure_web_entry(&man("webui/index.html", "")).is_ok());
        assert!(ensure_web_entry(&man("index.HTM", "")).is_ok(), "后缀大小写不该影响判断");
    }

    #[test]
    fn 二进制入口被拒并点名面板() {
        let panels = r#","panels":[{"id":"notes","title":"笔记","entry":"webui/panel.html"}]"#;
        let e = ensure_web_entry(&man("note_plugin.dll", panels)).unwrap_err();
        assert!(e.contains("没有嵌入页"), "要说清是哪种问题：{e}");
        assert!(e.contains("note_plugin.dll"), "要把 manifest.entry 原样带出来：{e}");
        assert!(e.contains("笔记"), "要指出该去哪：{e}");
    }

    #[test]
    fn 没有面板时说法不同() {
        let e = ensure_web_entry(&man("svc.node", "")).unwrap_err();
        assert!(e.contains("服务端型插件"), "没有面板的插件要按服务端型解释：{e}");
        assert!(!e.contains("底部"), "没有面板却说「去底部」，会让用户找不到东西：{e}");
    }
}
