//! 路径包含判定（`fs.*` 的沙箱边界）。
//!
//! 只有一个问题要答：**目标路径在不在插件的数据目录里**。
//! 看起来是一行 `starts_with`，实际有一个必踩的坑 ——
//!
//! Windows 上 `canonicalize()` 成功时返回 verbatim 路径（`\\?\C:\...`），
//! 失败时（**文件还不存在**，也就是「写新文件」）只能回落到未规范化的路径。
//! 于是两边一个带前缀、一个不带，`starts_with` 永远为假：
//! 写新文件 100% 被拒，写已存在的文件却正常。这个不对称在纯逻辑测试里看不出来，
//! 是桌面 e2e 真跑一次才抓到的（见 D082）。
//!
//! 判定逻辑因此必须**先去掉前缀再比**，而不是指望两边都规范化成功。

use std::path::{Path, PathBuf};

/// 去掉 Windows 的 verbatim 前缀，只用于**比较**，不用于落盘。
///
/// - `\\?\C:\x` → `C:\x`
/// - `\\?\UNC\server\share\x` → `\\server\share\x`
/// - 其它原样返回（Linux/macOS 上永远是原样）
pub fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

/// `target` 是否落在 `root` 里（含 root 本身）。
///
/// 比较前两边都过 [strip_verbatim]：一边规范化成功、另一边回落未规范化时，
/// 前缀差异不能算成「越界」。
pub fn is_within(root: &Path, target: &Path) -> bool {
    strip_verbatim(target).starts_with(strip_verbatim(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 去掉_drive_前缀() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\a\b")),
            PathBuf::from(r"C:\a\b")
        );
    }

    #[test]
    fn 去掉_unc_前缀保留双斜杠() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\srv\share\x")),
            PathBuf::from(r"\\srv\share\x")
        );
    }

    #[test]
    fn 普通路径不动() {
        assert_eq!(
            strip_verbatim(Path::new(r"C:\a\b")),
            PathBuf::from(r"C:\a\b")
        );
    }

    #[test]
    fn 一边带前缀一边不带仍算包含() {
        // 这正是那条 bug 的形状：data_dir 规范化成功、目标文件不存在。
        let root = Path::new(r"C:\data\plugin-data\landc.x");
        let target = Path::new(r"C:\data\plugin-data\landc.x\new.txt");
        assert!(is_within(root, target));
        // rooted 的形式
        assert!(is_within(
            Path::new(r"\\?\C:\data\plugin-data\landc.x"),
            target
        ));
    }

    #[test]
    fn 越界与相似前缀都拒绝() {
        let root = Path::new(r"C:\data\plugin-data\landc.x");
        assert!(!is_within(root, Path::new(r"C:\data\plugin-data\landc.xy\a.txt")));
        assert!(!is_within(root, Path::new(r"C:\data\plugin-data\other\a.txt")));
        assert!(!is_within(root, Path::new(r"C:\windows\system32\a.dll")));
    }
}
