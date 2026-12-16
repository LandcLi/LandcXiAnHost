//! 能在核心里直接答的 `host_call` 命名空间：`core`、`fs`、`kv`。
//!
//! 为什么要搬进来：`fs` 是**纯 std** 的一段（读/写/列/stat + 沙箱边界），
//! 而它原来只长在桌面壳里（`host-tauri` 的 `host_api::fs_op`）。移动端因此
//! 完全没有 `fs`：插件调 `fs.read` 会一路落到 Dart 的壳里，拿到
//! `NOT_IMPLEMENTED` —— 声明了 `permissions.fs` 却什么也做不了。
//!
//! 这正是蓝图里反复出现的那个形状：**同一件事两种实现，其中一种不存在**。
//! 判据应该只有一份，而「有没有实现」也不该按平台分叉。
//!
//! 边界（别越界）：
//! - 这里**不做**权限判定。`perm::check` 是闸门，必须先过它；
//!   本模块只回答「在这个数据目录里，这个操作的结果是什么」。
//! - 只有 `fs`。`db`/`http`/`clipboard`/`notify`/`ui`/`plugin` 要么依赖平台，
//!   要么依赖宿主 UI，继续由各自的壳实现（注入式 `HostBridge` 仍然是对的形状）。
//!
//! 沙箱边界复用 [`crate::path::is_within`]：`..` 一律拒（**不**靠规范化善后 ——
//! 目标文件可能还不存在，那种写法会回落成未规范化路径，从而误判，见 D082），
//! 再用 [`crate::path::real_path`] 把两边落到同一个形态后比较。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// `host_call` 的错误：码 + 人话。与桌面壳的 `HostError` 同形，但不依赖它
/// （core 不认 tauri，也不认任何 UI 框架）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCallError {
    pub code: &'static str,
    pub message: String,
}

impl HostCallError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 一个插件的数据目录。`fs.*` 的所有相对路径都相对它解析。
pub struct FsHost {
    data_dir: PathBuf,
}

impl FsHost {
    /// `data_dir` 不存在时会**建出来**：插件第一次 `fs.write` 就该能成功，
    /// 而不是让每个调用方记得先建目录。
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref().to_path_buf();
        let _ = std::fs::create_dir_all(&data_dir);
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 相对路径 → 绝对路径，越界就拒。
    ///
    /// 两道：`..` 直接拒（不靠规范化善后 —— 目标文件可能还不存在，
    /// `canonicalize` 会失败并退回未规范化的路径），以及按 [`crate::path::real_path`]
    /// 解析后必须落在数据目录里（防符号链接 / junction 逃逸）。
    /// 目标不存在时 `real_path` 会拼回已存在祖先的真实路径 + 剩余尾部，
    /// 所以「写新文件」和「改已有文件」走的是同一套前缀。
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, HostCallError> {
        if rel.contains("..") {
            return Err(HostCallError::new("PATH_FORBIDDEN", "路径不得包含 .."));
        }
        // 绝对路径根本不该出现：插件只知道相对路径。这里显式拒，
        // 因为 `Path::join` 遇到绝对路径会**整个替换掉** base —— 不拒就等于
        // 「路径里带个盘符就能读写任意位置」。
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            return Err(HostCallError::new("PATH_FORBIDDEN", "path 必须是相对路径"));
        }
        let abs = self.data_dir.join(rel_path);
        // 两边都按同一规则落到真实路径（含还不存在的尾部），见 `path::real_path`：
        // 只拿 `canonicalize()` 直接比，数据目录里有 symlink/junction 时
        // 「写新文件」会被判成越界 —— 2026-12-08 CI 的 fs_host 四条红就是它。
        let real_data = crate::path::real_path(&self.data_dir);
        let real_abs = crate::path::real_path(&abs);
        if !crate::path::is_within(&real_data, &real_abs) {
            return Err(HostCallError::new(
                "PATH_FORBIDDEN",
                format!(
                    "path 超出插件数据目录: {} 不在 {} 内",
                    real_abs.display(),
                    real_data.display()
                ),
            ));
        }
        Ok(abs)
    }

    /// 处理 `fs.<op>`。返回 `None` 表示「这不是 fs 的方法」，调用方继续往下走。
    pub fn dispatch(&self, ns: &str, op: &str, params: &Value) -> Option<Result<Value, HostCallError>> {
        if ns != "fs" {
            return None;
        }
        Some(self.op(op, params))
    }

    fn op(&self, op: &str, params: &Value) -> Result<Value, HostCallError> {
        let path_of = |key: &str| -> Result<&str, HostCallError> {
            params
                .get(key)
                .and_then(|v| v.as_str())
                .ok_or_else(|| HostCallError::new("BAD_PARAMS", format!("缺 {key}")))
        };
        match op {
            "read" => {
                let abs = self.resolve(path_of("path")?)?;
                let text = std::fs::read_to_string(&abs)
                    .map_err(|e| HostCallError::new("IO", format!("read: {e}")))?;
                // size 用字节数不是字符数：中文路径/内容下 `text.len()` 是 UTF-8 字节，
                // 这里保持与桌面壳一致（原来就是字节数），别一边改一边不改。
                Ok(json!({ "text": text, "size": text.len() }))
            }
            "write" => {
                let abs = self.resolve(path_of("path")?)?;
                let text = params
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| HostCallError::new("BAD_PARAMS", "缺 text"))?;
                // D144：原子写（tmp → fsync → rename → sync_dir）。D148：`backup: true` 时
                // 写前轮换 `<名>.bak`（同 kit 的 write_atomic 规则）—— note 的库要恢复用；
                // 通用 fs 默认不带。实现只有一份，在 kit-store。
                let backup = params.get("backup").and_then(|v| v.as_bool()).unwrap_or(false);
                let r = if backup {
                    kit_store::write_text_atomic_backup(&abs, text)
                } else {
                    kit_store::write_text_atomic(&abs, text)
                };
                r.map_err(|e| HostCallError::new("IO", format!("write: {e}")))?;
                Ok(json!({ "written": true, "size": text.len() }))
            }
            // D148：跨 host_call 的文件锁（O_EXCL `<名>.lock`；不持 guard —— 插件显式 unlock）。
            // 实现 = kit-store 的 lock_file（与本地 WriteLock 同一份：stale 10s 回收 + 2s 重试）。
            "lock" => {
                let abs = self.resolve(path_of("path")?)?;
                kit_store::lock_file(&abs).map_err(|e| HostCallError::new("LOCK_TIMEOUT", format!("lock: {e}")))?;
                Ok(json!({ "locked": true }))
            }
            "unlock" => {
                let abs = self.resolve(path_of("path")?)?;
                kit_store::unlock_file(&abs);
                Ok(json!({ "unlocked": true }))
            }
            "list" => {
                // 不给 path 就是数据目录根（插件列自己的文件不该还要写 "."）。
                let rel = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let abs = self.resolve(rel)?;
                let mut entries = Vec::new();
                if abs.is_dir() {
                    for e in std::fs::read_dir(&abs)
                        .map_err(|e| HostCallError::new("IO", format!("list: {e}")))?
                    {
                        let e = e.map_err(|e| HostCallError::new("IO", format!("entry: {e}")))?;
                        let meta = e.metadata().ok();
                        entries.push(json!({
                            "name": e.file_name().to_string_lossy(),
                            "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                            "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                            "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                        }));
                    }
                }
                // 按名字排序：`read_dir` 的顺序是文件系统给的（不保证稳定），
                // 插件拿到的文件列表会「每次都不一样」—— 那种不稳定最难查。
                entries.sort_by(|a, b| {
                    a["name"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["name"].as_str().unwrap_or(""))
                });
                Ok(json!({ "entries": entries }))
            }
            "stat" => {
                let abs = self.resolve(path_of("path")?)?;
                let meta = std::fs::metadata(&abs);
                // D145：加 mtimeMs —— 插件判断「库有没有被别的进程改过」要 (size, mtime)
                // 两个维度（只看 size 会漏掉同长度改动，refresh 就永远不触发）。
                let mtime_ms = meta
                    .as_ref()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                Ok(json!({
                    "exists": meta.is_ok(),
                    "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                    "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    "mtimeMs": mtime_ms,
                }))
            }
            _ => Err(HostCallError::new("UNKNOWN_OP", format!("未知 fs 操作: {op}"))),
        }
    }
}

/// 插件自己的键值存储：`<data_dir>/kv.json`（一个对象）。
///
/// 为什么进 core：桌面原来有一份（带进程内缓存的 `kv_cache`），移动端没有 ——
/// 于是「插件存点配置」这件事在手机上根本不可能。缓存也是坑：同一份文件、
/// 两个宿主、两份缓存，谁先写谁后写全凭运气。这里**不做缓存**，
/// 每次读-改-写，落盘交给 `kit-store`（原子写 + fsync + 备份）。
pub struct KvHost {
    path: PathBuf,
}

/// `kv.json` 的落盘外壳。
///
/// 存在理由只有一条：`kit_store::PersistStore` 是本地 trait，而 `Value` 是
/// serde_json 的外部类型 —— 孤儿规则不允许给它实现。包一层之后，kit 只需知道
/// 「有个东西能被序列化」，**它仍然不认识 `kv` 这个业务名字**。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct KvDoc(Value);

impl kit_store::PersistStore for KvDoc {
    fn bootstrap() -> Self {
        KvDoc(Value::Object(serde_json::Map::new()))
    }
    fn normalize(&mut self) {
        // 顶层必须是对象：被手改成数组/字符串时退回空对象，
        // 与 `load()` 的「不是对象就当空」同一口径。
        if !self.0.is_object() {
            self.0 = Value::Object(serde_json::Map::new());
        }
    }
}

impl KvHost {
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            path: data_dir.as_ref().join("kv.json"),
        }
    }

    /// 读成对象。文件不存在、内容坏掉、不是对象 —— 一律当空对象。
    ///
    /// 「坏文件当空」是有意的：kv 里装的是插件的偏好设置，为它拒绝整个
    /// 插件的调用不值得；但**也不能悄悄覆盖掉**，所以 `set` 会整体重写、
    /// 坏内容在那里丢了 —— 这一点写在这里，免得以后有人以为它无损。
    fn load(&self) -> serde_json::Map<String, Value> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn save(&self, obj: &serde_json::Map<String, Value>) -> Result<(), HostCallError> {
        if let Some(p) = self.path.parent() {
            std::fs::create_dir_all(p)
                .map_err(|e| HostCallError::new("IO", format!("kv 建目录: {e}")))?;
        }
        // 落盘走 `kit-store`（D064）：原来这里自己写了一份「tmp + rename」，
        // 只挡进程崩溃、不挡断电（没有 fsync），也没有 `.bak` 与 `.tmp` 残留清理。
        // 包一层 `KvDoc` 是因为 `PersistStore` 是本地 trait、`Value` 是外部类型，
        // 直接实现违反孤儿规则；这一层的存在本身就是「kit 不认识任何应用的数据形状」。
        kit_store::save(&self.path, &KvDoc(Value::Object(obj.clone())))
            .map_err(|e| HostCallError::new("IO", format!("kv 写: {e}")))
    }

    pub fn dispatch(&self, ns: &str, op: &str, params: &Value) -> Option<Result<Value, HostCallError>> {
        if ns != "kv" {
            return None;
        }
        Some(self.op(op, params))
    }

    fn op(&self, op: &str, params: &Value) -> Result<Value, HostCallError> {
        let key = params
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| HostCallError::new("BAD_PARAMS", "缺 key"))?
            .to_string();
        match op {
            "get" => {
                let obj = self.load();
                Ok(json!({ "value": obj.get(&key).cloned().unwrap_or(Value::Null) }))
            }
            "set" => {
                if key.is_empty() {
                    return Err(HostCallError::new("BAD_PARAMS", "key 不能为空"));
                }
                let value = params.get("value").cloned().unwrap_or(Value::Null);
                let mut obj = self.load();
                // D144：给了 `base` 就做三向合并（base=上次读到的值；磁盘现值=current；mine=value）。
                // 不给 base = 老语义：直接覆盖（对「重设一个标量」仍正确）。
                if let Some(base) = params.get("base") {
                    let current = obj.get(&key).cloned().unwrap_or(Value::Null);
                    let (merged, report) = kit_store::merge_stores::<Value>(base, &value, &current)
                        .map_err(|e| HostCallError::new("IO", format!("kv 合并: {e}")))?;
                    obj.insert(key, merged);
                    self.save(&obj)?;
                    return Ok(json!({
                        "set": true,
                        "merged": true,
                        "conflicts": report.conflicts.len(),
                        "added": report.added,
                        "removed": report.removed,
                    }));
                }
                obj.insert(key, value);
                self.save(&obj)?;
                Ok(json!({ "set": true }))
            }
            "delete" => {
                if key.is_empty() {
                    return Err(HostCallError::new("BAD_PARAMS", "key 不能为空"));
                }
                let mut obj = self.load();
                let removed = obj.remove(&key).is_some();
                if removed {
                    self.save(&obj)?;
                }
                Ok(json!({ "deleted": removed }))
            }
            _ => Err(HostCallError::new("UNKNOWN_OP", format!("未知 kv 操作: {op}"))),
        }
    }
}

/// 宿主把 `host_call` 交给它时的那一个入口：`fs` / `kv` 归核心，
/// 其余返回 `None` 由各自的壳接着做。
///
/// 两个结构体各自持有数据目录，但**宿主只该看到这一个类型** —— 否则
/// 「哪些命名空间归核心」这件事会漏到每个宿主里各写一份 if。
pub struct LocalHosts {
    data_dir: PathBuf,
    host: &'static str,
}

impl LocalHosts {
    /// `host`：`"tauri"` / `"flutter"` 这类宿主标识，只出现在 `core.ping` 的回复里。
    pub fn new(data_dir: impl AsRef<Path>, host: &'static str) -> Self {
        Self {
            data_dir: data_dir.as_ref().to_path_buf(),
            host,
        }
    }

    pub fn dispatch(&self, ns: &str, op: &str, params: &Value) -> Option<Result<Value, HostCallError>> {
        if let Some(r) = CoreHost::new(self.host).dispatch(ns, op, params) {
            return Some(r);
        }
        if let Some(r) = FsHost::new(&self.data_dir).dispatch(ns, op, params) {
            return Some(r);
        }
        KvHost::new(&self.data_dir).dispatch(ns, op, params)
    }
}

/// `core.*`：协议自带的三个只读方法，**不需要声明权限**（`ALWAYS_ALLOWED`）。
///
/// 为什么也放进 core：桌面壳的 `call()` 里 `match ns` 没有 `core` 这一支 ——
/// 于是 `core.ping` 过得了闸门（它是 always-allowed），却在分派时落到
/// `_ => UNKNOWN_NS`。插件拿到的是一句「未知命名空间」，而 e2e 只断言了外层
/// `ok=true`（插件把宿主回复塞进 `data.host`，外层永远是成功），所以一直没人发现。
///
/// 换句话说：**「不需要权限」不等于「有人实现」**。
pub struct CoreHost {
    host: &'static str,
}

impl CoreHost {
    /// `host` 是宿主标识（`"tauri"` / `"flutter"`）。放进回复里，是为了让插件
    /// 在日志里能分辨自己跑在哪个宿主上 —— 这不是必须的，但排障时省事。
    pub fn new(host: &'static str) -> Self {
        Self { host }
    }

    pub fn dispatch(&self, ns: &str, op: &str, _params: &Value) -> Option<Result<Value, HostCallError>> {
        if ns != "core" {
            return None;
        }
        let v = match op {
            "ping" => json!({ "pong": true, "host": self.host }),
            "version" => json!({
                "core": env!("CARGO_PKG_VERSION"),
                "host": self.host,
            }),
            // 宿主侧的审计日志：core 里没有落盘通道（各宿主自己决定记哪），
            // 所以只回执「收到了」。别回 `ok:false` —— 那会让插件以为这条路不通，
            // 而「日志没落地」是宿主的事，不该由插件承担。
            "log" => json!({ "logged": true }),
            other => {
                return Some(Err(HostCallError::new(
                    "UNKNOWN_OP",
                    format!("未知 core 操作: {other}"),
                )))
            }
        };
        Some(Ok(v))
    }
}
