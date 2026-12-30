//! 用户授权：把「给他看过了」变成「他同意过，且同意的是这一组权限」。
//!
//! 在此之前，桌面宿主装插件时会弹一个权限确认框（`format_perms_summary`），
//! 点完「确定」什么也不留 —— 于是三个问题都答不上来：
//!
//! 1. 这个插件是我同意过的吗？（重启后只能再弹一次，或者默认信任）
//! 2. 我同意的时候它要的是哪些权限？（升级后权限变宽了，谁也没发现）
//! 3. 我说过「不给」吗？（拒绝只让当次安装失败，下次再问一遍）
//!
//! 这件事故意做成**纯数据 + 一个文件**，不放进桌面宿主的 `manager.rs`：
//! 授权是用户与插件之间的契约，不是某个载体的界面状态。移动端没有确认框，
//! 但它同样需要「上次同意的是这组权限」这个事实，否则「权限」在手机上
//! 只能是「manifest 写了什么就信什么」。
//!
//! ## 为什么绑定的是**权限指纹**而不是插件版本
//!
//! 按版本记（`id@1.2.0 已授权`）挡不住最常见的那种提权：发一个 1.2.1，
//! 权限从 `fs: ["read"]` 变成 `fs: ["read","write"]`，版本号变了但用户
//! 看到的是「正常升级」。按权限指纹记，任何一条声明的增删都要求重新同意；
//! 权限没变的升级（改 bug、改界面）不会重复打扰。
//!
//! 指纹只覆盖**权限声明**，不覆盖行为 —— 权限模型管的是 `host_call` 能做什么，
//! 不是「这个插件有没有干坏事」。过了闸门之后插件的自由度仍然很大，所以
//! 同意也不等于信任，这一点必须写在这里，否则下一个人会以为它是个沙箱。
//!
//! ## fail-closed 的三个位置
//!
//! - 文件读不了 / 不是合法 JSON → 当**没有任何记录**（全部重新问），
//!   而不是「先信任着」。坏文件不能变成一张空白支票。
//! - 记录自相矛盾（指纹与其存的权限对不上）→ 丢掉这条记录。两个字段互为
//!   校验，手改其中任何一个都会让它失效。
//! - `Consent::Needed` 是默认态。只有明确 `granted: true` 且指纹一致才放行。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{Permissions, PluginManifest};

/// 授权记录文件名。放在 `plugins_root` 下而不是别处：两端宿主都只把
/// 这一个目录传给 core（C ABI 也是），授权与它管的插件必须待在一起，
/// 否则「插件目录换了、授权还在」会出现一批指向不存在插件的孤儿记录。
pub const GRANTS_FILE: &str = "grants.json";

/// 一条授权记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub plugin_id: String,
    /// 授权时的版本，仅用于展示（「你同意的是 1.2.0」）。**不参与判定**——
    /// 按版本判会让「改了权限的小版本升级」蒙过去。
    #[serde(default)]
    pub version: String,
    /// `declared` 的指纹。判定只看它。
    pub perms_fingerprint: String,
    /// 授权时刻的权限原文。存下来是为了两件事：算出「这次新增了什么」，
    /// 以及和 `perms_fingerprint` 互相校验（被人只改一个字段就失效）。
    #[serde(default)]
    pub declared: Permissions,
    /// 用户的决定。`false` 也是决定 —— 记下来才能「不再重复问同一个问题」。
    pub granted: bool,
    /// Unix 秒。给界面显示「什么时候同意的」，不参与判定。
    #[serde(default)]
    pub decided_at_unix: u64,
}

/// 宿主该拿这个插件怎么办。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consent {
    /// 有记录、用户允许、权限指纹一致 → 可以加载
    Granted,
    /// 有记录、用户明确拒绝、权限指纹一致 → 不加载，也别再问
    Denied { decided_at_unix: u64 },
    /// 没记录，或记录里的权限与当前声明不一致 → 必须问一次
    ///
    /// `added` / `removed` 是给人看的差异（形如 `fs:write`），已经排序。
    /// 没记录时 `added` 就是全量声明 —— 那就是「首次询问」要展示的列表。
    Needed {
        added: Vec<String>,
        removed: Vec<String>,
    },
}

/// 「人还没答应」的错误码。与 311（manifest 被拒）、312（安装失败）分开：
/// 前者要用户改包/重打包，这条要用户点一下同意。
///
/// 放在 core 里而不是各端各写一个常量：Dart 的 `HostRuntime.codeNotGranted`
/// 与这里的值必须是同一个，`uninstall` 的 314 也是同一套分段。
pub const CODE_NOT_GRANTED: u32 = 313;

/// 授权记录集合。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GrantStore {
    #[serde(default)]
    pub grants: Vec<Grant>,
    /// 上一次 `load` 遇到的问题。不写进文件（`skip`），只给界面/日志看：
    /// 「为什么又问我一遍」的答案常常在这里（文件坏了/被手改过）。
    #[serde(skip)]
    pub load_error: Option<String>,
}

impl GrantStore {
    pub fn path(plugins_root: &Path) -> PathBuf {
        plugins_root.join(GRANTS_FILE)
    }

    /// 读授权记录。任何问题都退化成「空库 + load_error」，绝不 panic、
    /// 也绝不把坏文件当成「全部已授权」。
    pub fn load(plugins_root: &Path) -> Self {
        let path = Self::path(plugins_root);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                return Self {
                    grants: Vec::new(),
                    load_error: Some(format!("读 {path:?}: {e}")),
                }
            }
        };
        let mut store: Self = match serde_json::from_str(&text) {
            Ok(s) => s,
            Err(e) => {
                return Self {
                    grants: Vec::new(),
                    load_error: Some(format!("{GRANTS_FILE} 不是合法 JSON: {e}")),
                }
            }
        };
        // 自洽性：指纹必须等于它自己存的权限算出来的指纹。
        // 只改 `granted` 或只改 `declared` 都会让这条记录失效 —— 记录是一份
        // 供审计的凭据，不是一份可以被「微调」的配置。
        let before = store.grants.len();
        store.grants.retain(|g| {
            !g.plugin_id.is_empty() && fingerprint(&g.declared) == g.perms_fingerprint
        });
        if store.grants.len() != before {
            store.load_error = Some(format!(
                "{} 条授权记录的指纹与权限对不上，已丢弃（当作未授权）",
                before - store.grants.len()
            ));
        }
        // 同一个 id 多条记录时保留最后一条（文件被手工追加过）
        let mut seen = std::collections::HashSet::new();
        store.grants.reverse();
        store.grants.retain(|g| seen.insert(g.plugin_id.clone()));
        store.grants.reverse();
        store
    }

    pub fn get(&self, plugin_id: &str) -> Option<&Grant> {
        self.grants.iter().find(|g| g.plugin_id == plugin_id)
    }

    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// 这个插件现在能不能加载 —— 判定只看这里。
    pub fn consent(&self, m: &PluginManifest) -> Consent {
        let now = fingerprint(&m.permissions);
        match self.get(&m.id) {
            Some(g) if g.perms_fingerprint == now => {
                if g.granted {
                    Consent::Granted
                } else {
                    Consent::Denied {
                        decided_at_unix: g.decided_at_unix,
                    }
                }
            }
            Some(g) => {
                let (added, removed) = diff(&g.declared, &m.permissions);
                Consent::Needed { added, removed }
            }
            None => Consent::Needed {
                added: flatten(&m.permissions).0,
                removed: Vec::new(),
            },
        }
    }

    /// 记录「用户同意」。指纹取自**当前** manifest，所以同意永远对应当前这份声明。
    pub fn grant(&mut self, m: &PluginManifest) -> Grant {
        self.decide(m, true)
    }

    /// 记录「用户拒绝」。与 `grant` 的唯一差别是 `granted` 的值。
    pub fn deny(&mut self, m: &PluginManifest) -> Grant {
        self.decide(m, false)
    }

    fn decide(&mut self, m: &PluginManifest, granted: bool) -> Grant {
        let g = Grant {
            plugin_id: m.id.clone(),
            version: m.version.clone(),
            perms_fingerprint: fingerprint(&m.permissions),
            declared: m.permissions.clone(),
            granted,
            decided_at_unix: now_unix(),
        };
        self.grants.retain(|x| x.plugin_id != g.plugin_id);
        self.grants.push(g.clone());
        self.grants.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        g
    }

    /// 删掉某插件的记录（卸载时用）。返回是否删掉了东西。
    pub fn forget(&mut self, plugin_id: &str) -> bool {
        let before = self.grants.len();
        self.grants.retain(|g| g.plugin_id != plugin_id);
        self.grants.len() != before
    }

    /// 原子落盘 —— **实现来自 `kit-store`**（D064）。
    ///
    /// 这里原先自己写了一份「tmp + rename」：够挡进程崩溃，**挡不住断电**
    /// （没有 fsync，rename 完了文件内容还可能在页缓存里），也没有 `.bak`
    /// 与 `.tmp` 残留清理。kit 那份是踩过这些坑之后长出来的，`write_atomic`
    /// 开头就删上一次留下的 `.tmp`，因为实测过「磁盘满 → 0 字节 `.tmp` →
    /// 腾出空间后连 O_TRUNC 都被拒（EACCES）」，那份库会变成**永久只读**。
    ///
    /// 语义没变：仍然是「写不进去就报错、不留下半截文件」，仍然按
    /// fail-closed 处理（调用方失败就当作没授权）。
    ///
    /// 新增的副作用（都是想要的）：同目录多一个 `grants.json.bak`（单代备份）
    /// 与写入期间的 `grants.lock`（自动释放）。插件列表只认目录、且跳过 `.`
    /// 开头，两者都不会被当成插件。
    pub fn save(&self, plugins_root: &Path) -> Result<(), String> {
        fs::create_dir_all(plugins_root).map_err(|e| format!("建 {plugins_root:?}: {e}"))?;
        let path = Self::path(plugins_root);
        kit_store::save(&path, self).map_err(|e| format!("写 {path:?}: {e}"))
    }
}

/// `kit-store` 的落盘契约：怎么建、载入后怎么修。
///
/// `normalize` 是空的**不是偷懒**：本文件的修复逻辑（指纹自洽性、同 id 去重）
/// 长在 [`GrantStore::load`] 里，因为它要产出 `load_error` 给人看 ——
/// 「为什么又问我一遍」的答案必须能显示出来，而 `normalize(&mut self)` 没有出口。
/// 也就是说这里只借 kit 的**写**这一半，读那一半保持本应用自己的语义。
impl kit_store::PersistStore for GrantStore {
    fn bootstrap() -> Self {
        Self::default()
    }
    fn normalize(&mut self) {}

    fn trace_summary(&self) -> String {
        format!("grants={}", self.grants.len())
    }
}

/// 卸载时连带清掉授权记录。
///
/// 顺序要紧：**先删目录，删成功了再清记录**。反过来的话，「删目录失败」
/// 会留下一个装着插件却没有授权的目录 —— 那个目录下次启动会要求重新授权，
/// 而用户上次明明已经同意了。宁可保留记录（下次装回来直接可用），
/// 也不要留一个「装在那里但被自己锁住」的插件。
///
/// 返回值要能报错但不能改变卸载的结果：目录已经删了，这时报「卸载失败」
/// 只会让界面显示一个不存在的插件。所以调用方是「记录失败、结果照旧」。
pub fn forget_after_uninstall(plugins_root: &Path, plugin_id: &str) -> Result<bool, String> {
    let mut store = GrantStore::load(plugins_root);
    if store.forget(plugin_id) {
        store.save(plugins_root)?;
        return Ok(true);
    }
    Ok(false)
}

/// 权限声明的指纹：稳定、可跨进程、可跨编译。
///
/// 用 FNV-1a 而不是 `DefaultHasher`：后者没有跨版本稳定性承诺，
/// 换个 Rust 版本所有指纹就对不上 —— 表现是「升级宿主之后所有插件
/// 一起要求重新授权」。那不是安全，是噪音，而噪音会训练用户闭眼点同意。
pub fn fingerprint(perms: &Permissions) -> String {
    format!("{:016x}", fnv1a64(&canonical(perms)))
}

/// 规范化：命名空间固定顺序、每项列表排序去重、空列表略过。
///
/// 排序和去重在语义上是无操作（`allows` 是 `any()`，顺序无关；重复项等价），
/// 所以它们只消除「同一份声明换了写法」造成的假变更。**不做 trim**：
/// `" read"` 在 `allows` 里匹配不上任何东西，与 `"read"` 不是同一份声明，
/// 把它归一化等于替作者猜意图。
fn canonical(perms: &Permissions) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (ns, list) in groups(perms) {
        if list.is_empty() {
            continue;
        }
        let mut items: Vec<&str> = list.iter().map(|s| s.as_str()).collect();
        items.sort_unstable();
        items.dedup();
        parts.push(format!("{ns}={}", items.join(",")));
    }
    parts.join("|")
}

fn groups(p: &Permissions) -> [(&'static str, &Vec<String>); 8] {
    [
        ("db", &p.db),
        ("fs", &p.fs),
        ("http", &p.http),
        ("clipboard", &p.clipboard),
        ("notify", &p.notify),
        ("kv", &p.kv),
        ("plugin", &p.plugin),
        ("ui", &p.ui),
    ]
}

/// 摊平成人能读的条目（`fs:write`），已排序。返回值第二项是命名空间列表，
/// 目前用不到，但调用方以后要分组展示时不必再写一遍。
fn flatten(p: &Permissions) -> (Vec<String>, Vec<String>) {
    let mut items = Vec::new();
    let mut namespaces = Vec::new();
    for (ns, list) in groups(p) {
        if list.is_empty() {
            continue;
        }
        namespaces.push(ns.to_string());
        for it in list {
            items.push(format!("{ns}:{it}"));
        }
    }
    items.sort();
    items.dedup();
    (items, namespaces)
}

/// 两份权限声明的差异，形如 `fs:write`，已排序：返回 `(新增, 移除)`。
///
/// 与 `Consent::Needed` 里的差异是**同一个函数**算的 —— 更新确认框要展示
/// 「这次多了 / 少了哪些权限」，界面不能自己再比一遍：否则会出现
/// 「确认框说没变、授权判定却要求重新同意」（或反过来）。
pub fn permission_diff(old: &Permissions, new: &Permissions) -> (Vec<String>, Vec<String>) {
    diff(old, new)
}

fn diff(old: &Permissions, new: &Permissions) -> (Vec<String>, Vec<String>) {
    let (a, _) = flatten(old);
    let (b, _) = flatten(new);
    let added = b.iter().filter(|x| !a.contains(x)).cloned().collect();
    let removed = a.iter().filter(|x| !b.contains(x)).cloned().collect();
    (added, removed)
}

fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
