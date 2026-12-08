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
//!
//! 第二个坑（2026-12-08 CI 抓到的）：`canonicalize()` 会**解析符号链接**。
//! 数据目录里只要有一层 symlink / junction（Linux 上 `~/.local/share` 链到
//! 别的盘、macOS 的 `/var` → `/private/var`、Windows 上用 junction 把数据
//! 目录重定向），root 会解析成真实目录，而**还不存在的目标**只能回落成
//! 带链接名的原始路径 —— 两边又对不上，于是「写新文件」全被拒、「改已有
//! 文件」却正常。所以不能只比 canonicalize 的结果，要按 [real_path]
//! 的规则把两边都落到同一形态。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 把路径解析成「真实路径」，**包括还不存在的尾部**。
///
/// 做法：从整条路径开始，逐级往上找第一个 `canonicalize()` 成功的祖先
/// （即最深的已存在目录），把它的真实路径与剩余未存在的尾部拼回去。
///
/// 为什么不是「失败就回落原路径」：那样 root 与目标会一个解析过、一个没解析，
/// 前缀差一层链接就永远对不上（见文件头第二个坑）。
///
/// 安全性：符号链接逃逸仍然测得出来 —— 链接本身是**已存在**的祖先，
/// 会被解析到它指向的真实位置；那个位置在 root 之外，比较就不通过。
pub fn real_path(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(real) = cur.canonicalize() {
            let mut out = real;
            for name in tail.iter().rev() {
                out.push(name);
            }
            return out;
        }
        // 还没命中：把最后一段挪进 tail，继续往上看。
        // `file_name()` 在 `..` / 根目录上给 None，此时没有可退的层，原样返回。
        let name = match cur.file_name() {
            Some(n) => n.to_os_string(),
            None => return p.to_path_buf(),
        };
        let parent = match cur.parent() {
            Some(par) if par != cur => par.to_path_buf(),
            _ => return p.to_path_buf(),
        };
        tail.push(name);
        cur = parent;
    }
}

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

    // 下面两条只能用 Windows 字面量：它们测的是 verbatim 前缀（`\\?\`）与
    // 反斜杠分隔的组件关系。**在 Linux 上 `r"C:\data\a"` 整串只是一个组件**，
    // 于是「带前缀」那条必然失败，「只断言不包含」那条必然恒真（空过）。
    // 2026-12-08 ubuntu job 就是这样：一条红、一条绿得毫无意义。
    // 平台无关的那半改用真实临时目录测，见 `相似前缀在真实路径上不算包含`。

    #[test]
    #[cfg(windows)]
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
    #[cfg(windows)]
    fn 越界与相似前缀都拒绝() {
        let root = Path::new(r"C:\data\plugin-data\landc.x");
        assert!(!is_within(root, Path::new(r"C:\data\plugin-data\landc.xy\a.txt")));
        assert!(!is_within(root, Path::new(r"C:\data\plugin-data\other\a.txt")));
        assert!(!is_within(root, Path::new(r"C:\windows\system32\a.dll")));
    }

    #[test]
    fn 相似前缀在真实路径上不算包含() {
        // 平台无关版：全部用真实目录，不写字面量。
        // 正对照是必须的 —— 只验「不该包含的没包含」，`is_within` 恒 false
        // 也能全绿（那正是 Linux 上旧写法的问题）。
        let base = std::env::temp_dir().join(format!("xh-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("data")).expect("建临时目录");
        std::fs::write(base.join("data/x.txt"), "x").expect("写对照文件");

        let root = real_path(&base.join("data"));
        assert!(
            is_within(&root, &real_path(&base.join("data/x.txt"))),
            "数据目录里的文件必须算包含（正对照）"
        );
        // 相似前缀：`data` 与 `data2` 是不同组件
        assert!(!is_within(&root, &real_path(&base.join("data2/x.txt"))));
        // 完全在外面
        assert!(!is_within(&root, &real_path(&base)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_path_保留还不存在的尾部() {
        // 目标文件不存在时必须仍落在 root 之下 —— 否则「写新文件」会被判越界
        // （D082 的老形状）。这里用真实临时目录，因为要看的是 canonicalize
        // 成功/失败的不对称，纯字符串构造测不出来。
        let base = std::env::temp_dir().join(format!("xh-realpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("data")).expect("建临时目录");

        let root = base.join("data");
        let missing = root.join("a").join("b.txt");
        let real_root = real_path(&root);
        let real_missing = real_path(&missing);
        assert_eq!(real_missing, real_root.join("a").join("b.txt"));
        assert!(is_within(&real_root, &real_missing), "{real_missing:?}");

        // 正对照：已经存在的文件走同一条路，结果一致
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/b.txt"), "x").unwrap();
        assert_eq!(real_path(&missing), real_missing);
        assert!(is_within(&real_root, &real_path(&missing)));

        // 反面对照：外面的路径必须仍被拒（别把闸门改成「谁都放行」）
        assert!(!is_within(&real_root, &real_path(&base.join("outside.txt"))));
        let _ = std::fs::remove_dir_all(&base);
    }
}
