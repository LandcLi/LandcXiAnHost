//! 能在核心里直接答的 `host_call` 命名空间（目前只有 `fs`）。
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
//! 沙箱边界复用 [`crate::path::is_within`]：`..` 一律拒（不做规范化后再判，
//! 那种写法在「文件还不存在」时会回落成未规范化路径，从而误判，见 D082）。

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
    /// 两道：`..` 直接拒（不靠 canonicalize 善后 —— 目标文件可能还不存在，
    /// canonicalize 会失败并退回未规范化的路径，两边前缀不一致就会误判），
    /// 以及规范化后必须落在数据目录里（防符号链接逃逸）。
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
        let canon_data = self
            .data_dir
            .canonicalize()
            .unwrap_or_else(|_| self.data_dir.clone());
        let canon_abs = abs.canonicalize().unwrap_or_else(|_| abs.clone());
        if !crate::path::is_within(&canon_data, &canon_abs) {
            return Err(HostCallError::new("PATH_FORBIDDEN", "path 超出插件数据目录"));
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
                if let Some(p) = abs.parent() {
                    std::fs::create_dir_all(p)
                        .map_err(|e| HostCallError::new("IO", format!("建目录: {e}")))?;
                }
                std::fs::write(&abs, text)
                    .map_err(|e| HostCallError::new("IO", format!("write: {e}")))?;
                Ok(json!({ "written": true, "size": text.len() }))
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
                Ok(json!({ "entries": entries }))
            }
            "stat" => {
                let abs = self.resolve(path_of("path")?)?;
                let meta = std::fs::metadata(&abs);
                Ok(json!({
                    "exists": meta.is_ok(),
                    "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                    "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                }))
            }
            _ => Err(HostCallError::new("UNKNOWN_OP", format!("未知 fs 操作: {op}"))),
        }
    }
}
