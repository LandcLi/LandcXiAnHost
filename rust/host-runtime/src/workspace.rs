//! 工作空间（D175）：**目录型**工作空间，宿主级概念。
//!
//! 这一版只立概念与登记：工作空间 = 一个真实目录 + 信任状态，注册表落在
//! `<data_dir>/workspaces.json`。**不接插件数据、不扩权限面**——插件仍用全局的
//! `plugin-data/<id>`；「全局 + 项目级」的 MCP / 技能合并与 fs 闸门放宽在后续决策里。
//!
//! 两层模型（与 VSCode 的用户设置 / 工作空间设置对齐）：
//! - 全局层：`<data_dir>` 下现有数据，永远生效；
//! - 项目级层：工作空间目录里的 `.landc/workspace.json`（名字、描述）。含 `.landc` 的
//!   目录必须先被用户「信任」，项目级配置才允许启用；信任状态按工作空间持久化。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const REGISTRY_FILE: &str = "workspaces.json";
pub const PROJECT_DIR: &str = ".landc";
pub const PROJECT_FILE: &str = "workspace.json";

/// 一个工作空间对外展示的形态（前端直接渲染）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub id: String,
    /// 规范化后的目录绝对路径（展示用；Windows 下不带 `\\?\` 前缀）
    pub root: String,
    /// 展示名：优先 `.landc/workspace.json` 的 name，否则目录名
    pub name: String,
    /// 用户是否已信任该工作空间的项目级配置（无 `.landc` 时无意义，恒 false）
    pub trusted: bool,
    /// 目录里是否存在 `.landc`（有项目级配置）
    pub has_project_config: bool,
    pub added_at: u64,
    pub last_opened_at: u64,
}

/// 宿主侧完整状态：当前激活的工作空间 + 最近工作空间列表（按最近打开倒序）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceState {
    pub active: Option<WorkspaceInfo>,
    pub workspaces: Vec<WorkspaceInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WorkspaceEntry {
    id: String,
    root: String,
    /// 打开时的目录名缓存：目录消失/不可读时还能显示一个名字
    #[serde(default)]
    name: String,
    #[serde(default)]
    trusted: bool,
    #[serde(default)]
    added_at: u64,
    #[serde(default)]
    last_opened_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Registry {
    #[serde(default)]
    active_id: Option<String>,
    #[serde(default)]
    workspaces: Vec<WorkspaceEntry>,
}

/// `.landc/workspace.json` 里目前只认 name/description（未知字段忽略）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ProjectConfig {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn registry_path(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_FILE)
}

fn load_registry(data_dir: &Path) -> Registry {
    // 文件不存在 / 解析失败都当空：登记表坏了不该让宿主起不来，下次打开会重写
    fs::read_to_string(registry_path(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_registry(data_dir: &Path, reg: &Registry) -> Result<(), String> {
    let text = serde_json::to_string_pretty(reg)
        .map_err(|e| format!("序列化工作空间失败：{e}"))?;
    fs::create_dir_all(data_dir).map_err(|e| format!("建数据目录失败：{e}"))?;
    kit_store::write_text_atomic(&registry_path(data_dir), &text)
        .map_err(|e| format!("保存工作空间失败：{e}"))
}

/// Windows 的 `canonicalize` 返回 `\\?\C:\...` / `\\?\UNC\...`：展示与登记都去掉前缀。
fn display_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    s
}

/// 校验并规范化工作空间目录。不存在 / 不是目录都拒绝（不替用户创建一个空壳目录）。
fn normalize_root(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("目录不能为空".to_string());
    }
    let p = Path::new(raw);
    if !p.exists() {
        return Err(format!("目录不存在：{raw}"));
    }
    if !p.is_dir() {
        return Err(format!("不是目录：{raw}"));
    }
    let canon = fs::canonicalize(p).map_err(|e| format!("无法解析目录 {raw}：{e}"))?;
    Ok(display_path(&canon))
}

/// 路径同一性：Windows 大小写不敏感；其它平台按原样（大小写敏感文件系统）。
fn same_root(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.to_lowercase() == b.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

fn basename(root: &str) -> String {
    Path::new(root)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| root.to_string())
}

fn project_dir(root: &str) -> PathBuf {
    Path::new(root).join(PROJECT_DIR)
}

fn has_project_config(root: &str) -> bool {
    project_dir(root).is_dir()
}

fn project_config(root: &str) -> Option<ProjectConfig> {
    let text = fs::read_to_string(project_dir(root).join(PROJECT_FILE)).ok()?;
    serde_json::from_str::<ProjectConfig>(&text).ok()
}

fn project_name(root: &str) -> Option<String> {
    project_config(root)
        .and_then(|c| c.name)
        .map(|n| truncate_chars(n.trim(), 80))
        .filter(|n| !n.is_empty())
}

fn display_name(root: &str, cached: &str) -> String {
    if let Some(n) = project_name(root) {
        return n;
    }
    if !root.is_empty() {
        let b = basename(root);
        if !b.trim().is_empty() {
            return truncate_chars(&b, 80);
        }
    }
    if !cached.is_empty() {
        return cached.to_string();
    }
    root.to_string()
}

/// 稳定 id：FNV-1a 64（不依赖 `std::hash::DefaultHasher`，它不保证跨 Rust 版本稳定）。
fn workspace_id(root: &str) -> String {
    #[cfg(windows)]
    let key = root.to_lowercase();
    #[cfg(not(windows))]
    let key = root.to_string();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("ws-{h:016x}")
}

fn info_of(e: &WorkspaceEntry) -> WorkspaceInfo {
    WorkspaceInfo {
        id: e.id.clone(),
        root: e.root.clone(),
        name: display_name(&e.root, &e.name),
        trusted: e.trusted,
        has_project_config: has_project_config(&e.root),
        added_at: e.added_at,
        last_opened_at: e.last_opened_at,
    }
}

/// 当前状态。每次实时读 `.landc`：目录里后来才加的 `.landc` 也要被发现。
pub fn state(data_dir: &Path) -> WorkspaceState {
    let reg = load_registry(data_dir);
    let mut workspaces: Vec<WorkspaceInfo> = reg.workspaces.iter().map(info_of).collect();
    workspaces.sort_by(|a, b| {
        b.last_opened_at
            .cmp(&a.last_opened_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    let active = reg
        .active_id
        .as_ref()
        .and_then(|id| reg.workspaces.iter().find(|e| &e.id == id))
        .map(info_of);
    WorkspaceState { active, workspaces }
}

/// 打开一个目录作为工作空间（不存在登记表里就追加），并设为当前激活。
pub fn open(data_dir: &Path, root_input: &str) -> Result<WorkspaceState, String> {
    let root = normalize_root(root_input)?;
    let mut reg = load_registry(data_dir);
    let now = now_ms();
    if let Some(e) = reg.workspaces.iter_mut().find(|e| same_root(&e.root, &root)) {
        e.last_opened_at = now;
        // 刷新缓存名（目录名；项目配置里的名字由 state() 实时读）
        e.name = basename(&root);
        reg.active_id = Some(e.id.clone());
    } else {
        let id = workspace_id(&root);
        reg.workspaces.push(WorkspaceEntry {
            id: id.clone(),
            root: root.clone(),
            name: basename(&root),
            trusted: false,
            added_at: now,
            last_opened_at: now,
        });
        reg.active_id = Some(id);
    }
    save_registry(data_dir, &reg)?;
    Ok(state(data_dir))
}

/// 关闭当前工作空间（回到全局），登记表里保留条目与最近记录。
pub fn close(data_dir: &Path) -> Result<WorkspaceState, String> {
    let mut reg = load_registry(data_dir);
    reg.active_id = None;
    save_registry(data_dir, &reg)?;
    Ok(state(data_dir))
}

/// 设置信任状态。只有已打开过的目录才能被信任（拒绝无登记的路径）。
pub fn set_trust(data_dir: &Path, root_input: &str, trusted: bool) -> Result<WorkspaceState, String> {
    let root = normalize_root(root_input)?;
    let mut reg = load_registry(data_dir);
    let entry = reg
        .workspaces
        .iter_mut()
        .find(|e| same_root(&e.root, &root))
        .ok_or_else(|| format!("该工作空间还未打开过：{root}"))?;
    entry.trusted = trusted;
    save_registry(data_dir, &reg)?;
    Ok(state(data_dir))
}

/// 从最近列表移除（目录本身不动）。若它正是当前工作空间，同时关闭回到全局。
pub fn remove(data_dir: &Path, root_input: &str) -> Result<WorkspaceState, String> {
    let raw = root_input.trim();
    if raw.is_empty() {
        return Err("目录不能为空".to_string());
    }
    // 目录可能已被删除：不做存在性校验，按原样或规范化后的两种形态去匹配登记项。
    let normalized = normalize_root(root_input).ok();
    let mut reg = load_registry(data_dir);
    let removed_ids: Vec<String> = reg
        .workspaces
        .iter()
        .filter(|e| {
            same_root(&e.root, raw)
                || normalized
                    .as_deref()
                    .map(|n| same_root(&e.root, n))
                    .unwrap_or(false)
        })
        .map(|e| e.id.clone())
        .collect();
    if removed_ids.is_empty() {
        return Ok(state(data_dir));
    }
    reg.workspaces.retain(|e| !removed_ids.contains(&e.id));
    if let Some(aid) = reg.active_id.clone() {
        if removed_ids.contains(&aid) {
            reg.active_id = None;
        }
    }
    save_registry(data_dir, &reg)?;
    Ok(state(data_dir))
}

#[cfg(test)]
mod tests {
    //! D175：工作空间登记与信任。
    //!
    //! 要钉的事：目录校验、名称来源（`.landc/workspace.json` > 目录名）、同一目录重复打开不
    //! 新增条目、信任状态持久化、关闭/移除的 active 归零、坏登记表不崩、列表按最近打开倒序。

    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    fn setup(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("hr-ws-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data = base.join("data");
        let dir = base.join("dir");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&dir).unwrap();
        (data, dir)
    }

    fn write_project(dir: &Path, body: &str) {
        let p = dir.join(".landc");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("workspace.json"), body).unwrap();
    }

    #[test]
    fn open_plain_dir_uses_basename_and_persists() {
        let (data, dir) = setup("plain");
        let root = dir.to_string_lossy().into_owned();
        let st = open(&data, &root).expect("普通目录可以打开");
        let active = st.active.expect("open 后应有 active");
        assert_eq!(active.name, dir.file_name().unwrap().to_string_lossy());
        assert!(!active.has_project_config);
        assert!(!active.trusted);
        assert_eq!(st.workspaces.len(), 1);
        // 落盘：新进程/新读一次仍能看到
        let again = state(&data);
        assert_eq!(again.active.unwrap().root, active.root);
        // 文件真的写了
        assert!(registry_path(&data).is_file());
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn project_config_name_and_trust_persist() {
        let (data, dir) = setup("proj");
        write_project(&dir, r#"{"name":"我的项目","description":"demo"}"#);
        let root = dir.to_string_lossy().into_owned();

        let st = open(&data, &root).unwrap();
        let a = st.active.clone().unwrap();
        assert_eq!(a.name, "我的项目", "name 优先取 .landc/workspace.json");
        assert!(a.has_project_config, "有 .landc 目录即视为存在项目配置");
        assert!(!a.trusted, "首次打开默认不信任");

        let st2 = set_trust(&data, &root, true).expect("可以信任");
        assert!(st2.active.as_ref().unwrap().trusted);
        // 重新读：信任状态必须落盘，不是内存
        let fresh = state(&data);
        assert!(fresh.active.unwrap().trusted);

        // 撤销信任也能落盘
        let st3 = set_trust(&data, &root, false).unwrap();
        assert!(!st3.active.unwrap().trusted);
        assert!(!state(&data).active.unwrap().trusted);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn invalid_roots_are_rejected() {
        let (data, dir) = setup("bad");
        assert!(open(&data, "  ").is_err(), "空路径拒绝");
        let missing = dir.join("nope");
        let err = open(&data, &missing.to_string_lossy()).unwrap_err();
        assert!(err.contains("目录不存在"), "错误要说清原因：{err}");
        let file = dir.join("a.txt");
        fs::write(&file, "x").unwrap();
        assert!(open(&data, &file.to_string_lossy()).is_err(), "文件不是目录");
        assert_eq!(state(&data).workspaces.len(), 0, "失败的打开不能留登记");
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn reopening_same_path_reuses_entry() {
        let (data, dir) = setup("reuse");
        let root = dir.to_string_lossy().into_owned();
        let st1 = open(&data, &root).unwrap();
        let id1 = st1.active.unwrap().id.clone();
        // 带尾部分隔符的同一条路径：规范化后应当匹配已有条目，不新增
        let with_sep = format!("{root}{}", std::path::MAIN_SEPARATOR);
        let st2 = open(&data, &with_sep).unwrap();
        assert_eq!(st2.workspaces.len(), 1, "同一目录不能登记两次");
        assert_eq!(st2.active.unwrap().id, id1);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn switch_close_and_sort_recent_first() {
        let (data, a) = setup("switch");
        let b = a.parent().unwrap().join("dir-b");
        fs::create_dir_all(&b).unwrap();
        let ar = a.to_string_lossy().into_owned();
        let br = b.to_string_lossy().into_owned();

        open(&data, &ar).unwrap();
        sleep(Duration::from_millis(5));
        let st = open(&data, &br).unwrap();
        assert_eq!(st.active.as_ref().unwrap().root, normalize_root(&br).unwrap());
        assert_eq!(st.workspaces.len(), 2);
        assert_eq!(st.workspaces[0].root, normalize_root(&br).unwrap(), "最近打开的排最前");

        let closed = close(&data).unwrap();
        assert!(closed.active.is_none(), "关闭后回到全局");
        assert_eq!(closed.workspaces.len(), 2, "关闭不清登记表");

        sleep(Duration::from_millis(5));
        let st2 = open(&data, &ar).unwrap();
        assert_eq!(st2.active.as_ref().unwrap().root, normalize_root(&ar).unwrap());
        assert_eq!(st2.workspaces[0].root, normalize_root(&ar).unwrap(), "重新打开后置顶");
        let _ = fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn remove_active_clears_active_and_keeps_others() {
        let (data, a) = setup("remove");
        let b = a.parent().unwrap().join("dir-b");
        fs::create_dir_all(&b).unwrap();
        let ar = a.to_string_lossy().into_owned();
        let br = b.to_string_lossy().into_owned();
        open(&data, &ar).unwrap();
        open(&data, &br).unwrap();

        // 移除当前激活的 b
        let st = remove(&data, &br).unwrap();
        assert!(st.active.is_none(), "移除当前工作空间后应回到全局");
        assert_eq!(st.workspaces.len(), 1);
        assert_eq!(st.workspaces[0].root, normalize_root(&ar).unwrap());

        // 移除不存在的路径：幂等，不报错不改变状态
        let st2 = remove(&data, &ar).unwrap();
        assert_eq!(st2.workspaces.len(), 0);
        let st3 = remove(&data, &ar).unwrap();
        assert_eq!(st3.workspaces.len(), 0);
        let _ = fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn remove_still_works_after_directory_deleted() {
        let (data, a) = setup("gone");
        let ar = a.to_string_lossy().into_owned();
        open(&data, &ar).unwrap();
        fs::remove_dir_all(&a).unwrap();
        let st = remove(&data, &ar).unwrap();
        assert_eq!(st.workspaces.len(), 0, "目录已删除也能从列表移除");
        assert!(st.active.is_none());
        let _ = fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn corrupt_registry_falls_back_and_recovers() {
        let (data, dir) = setup("corrupt");
        fs::write(registry_path(&data), "{not json").unwrap();
        let st = state(&data);
        assert!(st.active.is_none());
        assert!(st.workspaces.is_empty(), "坏登记表当空，不崩");
        let root = dir.to_string_lossy().into_owned();
        let st2 = open(&data, &root).unwrap();
        assert_eq!(st2.workspaces.len(), 1, "坏文件被一次新的打开覆盖");
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn id_is_stable_and_distinct() {
        let a = workspace_id("C:/projects/a");
        let b = workspace_id("C:/projects/b");
        assert_eq!(a, workspace_id("C:/projects/a"), "同一路径的 id 必须可复现");
        assert_ne!(a, b);
        assert!(a.starts_with("ws-") && a.len() == 19);
    }

    #[test]
    fn trust_unknown_workspace_is_rejected() {
        let (data, dir) = setup("trust-unknown");
        let root = dir.to_string_lossy().into_owned();
        assert!(set_trust(&data, &root, true).is_err(), "没登记过的目录不能被信任");
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }
}
