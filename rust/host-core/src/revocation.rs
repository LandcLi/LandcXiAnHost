//! 撤销表的**刷新**：`kit-ticket` 的 `FileRevocations` 是「读一次」的语义，
//! 那是给「每条命令建一次上下文」的 CLI 设计的；宿主是一个长期进程，
//! 启动时读一次就等于**票的 TTL 内撤销永远不生效**（D053 的边界，D102 决定补上）。
//!
//! 这里的做法不是「每次调用都重读文件」，也不是「定个 TTL 隔一会儿再看」：
//! 读文件的 `metadata`（mtime + 长度），变了才重读内容。一次 `stat` 是微秒级的，
//! 而「撤销表变了就立刻生效」这件事不需要等一个时间窗口。
//!
//! 代价与边界（写清楚，别当成零成本）：
//! - 每次带票的 `host_call` / `plugin_invoke` 会多一次 `stat`。本地盘可忽略；
//!   撤销表放在网络盘上会变成一次网络往返 —— 那种部署方式要自己掂量。
//! - 判据是 `(mtime, 长度)`。**同一时间刻度内、长度不变的内容替换**看不出来
//!   （删一行又加一行、字节数恰好相同）。所以撤销表的正确用法是**追加**：
//!   撤销一行加一行，长度只会变大。
//! - 文件读不出来（权限、被删、路径写错）一律按 `Err` 上报，调用方按
//!   fail-closed 处理 —— 「查不了撤销状态」不能等于「没被撤销」。

use kit_ticket::RevocationList;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 文件的一个快照：判据（mtime + 长度）+ 解析出来的 nonce 集合。
struct Snapshot {
    mtime: Option<SystemTime>,
    len: u64,
    nonces: HashSet<String>,
}

/// 会自己刷新的撤销表。实现 `RevocationList`，所以能直接喂给
/// `kit_ticket::AuthContext::from_ticket`，也能被 `perm::Caller` 在每次
/// 判定时调。
pub struct CachedRevocations {
    path: PathBuf,
    state: Mutex<Option<Snapshot>>,
}

impl CachedRevocations {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            state: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 与 `FileRevocations` 同一套格式：一行一个 nonce，空行与 `#` 开头是注释。
    /// 格式只有一处定义（在 kit 里），这里只是复制它的解析规则 ——
    /// 两份实现分叉的话，同一份文件在两个地方会给出不同答案。
    fn parse(text: &str) -> HashSet<String> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()
    }

    fn refresh(&self, meta: (Option<SystemTime>, u64)) -> Result<HashSet<String>, String> {
        let mut slot = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = slot.as_ref() {
            if s.mtime == meta.0 && s.len == meta.1 {
                return Ok(s.nonces.clone());
            }
        }
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("读不到撤销表 {}：{e}", self.path.display()))?;
        let nonces = Self::parse(&text);
        *slot = Some(Snapshot { mtime: meta.0, len: meta.1, nonces: nonces.clone() });
        Ok(nonces)
    }
}

impl RevocationList for CachedRevocations {
    fn is_revoked(&self, nonce: &str) -> Result<bool, String> {
        let md = std::fs::metadata(&self.path)
            .map_err(|e| format!("读不到撤销表 {}：{e}", self.path.display()))?;
        let nonces = self.refresh((md.modified().ok(), md.len()))?;
        Ok(nonces.contains(nonce))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "xianhost-revocation-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|x| x.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&d).expect("建临时目录");
        d.join("revoked.txt")
    }

    fn write(path: &Path, text: &str) {
        let mut f = std::fs::File::create(path).expect("写撤销表");
        f.write_all(text.as_bytes()).expect("写撤销表");
        f.sync_all().expect("落盘");
    }

    #[test]
    fn reads_format_and_ignores_comments() {
        let p = tmp("fmt");
        write(&p, "# 注释\n\nn-1\n  n-2  \n");
        let list = CachedRevocations::new(&p);
        assert!(list.is_revoked("n-1").unwrap());
        assert!(list.is_revoked("n-2").unwrap(), "两侧空白要去掉");
        assert!(!list.is_revoked("n-3").unwrap(), "正对照：不在表里就是没撤销");
        assert!(!list.is_revoked("# 注释").unwrap(), "注释不能当成 nonce");
    }

    #[test]
    fn picks_up_appended_revocations_without_restart() {
        let p = tmp("append");
        write(&p, "n-1\n");
        let list = CachedRevocations::new(&p);

        // 第一次读进缓存
        assert!(!list.is_revoked("n-2").unwrap(), "还没撤销");

        // 追加一行 —— 宿主不重启，下一次判定就要看到
        write(&p, "n-1\nn-2\n");
        assert!(
            list.is_revoked("n-2").unwrap(),
            "撤销表变了就必须立刻生效：只在启动读一次等于「TTL 内撤销无效」"
        );

        // 反向：把行删掉（长度变了）也要立刻反映 —— 说明不是「只认第一次的快照」
        write(&p, "n-1\n");
        assert!(!list.is_revoked("n-2").unwrap(), "删掉的 nonce 不该还算撤销");
    }

    #[test]
    fn unreachable_list_is_an_error_not_a_pass() {
        let p = tmp("missing");
        // 故意不创建
        let list = CachedRevocations::new(&p);
        let e = list.is_revoked("n-1").expect_err("读不到撤销表必须报错");
        assert!(
            e.contains("撤销表"),
            "错误要指出是撤销表的问题，实际：{e}"
        );
        assert!(!e.is_empty());
    }
}
