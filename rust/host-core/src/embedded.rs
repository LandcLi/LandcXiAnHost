//! 编译期内嵌插件：代码进可执行文件，资源首次启动铺到插件目录。
//!
//! 「独立桌面程序」与「装好的宿主 + 插件 zip」差在哪？只差插件的**代码**从哪儿加载：
//! 前者是链接进 exe 的符号，后者是 `dlopen` 一个 dll。差别到此为止 ——
//! manifest 校验、权限闸门、面板注册、`invoke` 信封，全都还是同一份代码。
//!
//! 所以本模块只做一件事：**把内嵌插件随 exe 带走的那部分资源铺到插件目录**，
//! 让上面那些共用路径一行都不用改。二进制**故意不落盘**：落一份 dll 出来，
//! 下次就可能被 `dlopen` 抢走，那「代码真的在 exe 里」这件事就再没人证得清了。
//!
//! 取舍：资源随 exe 走、每次启动覆盖。用户对 `webui/panel.html` 的本地改动会被覆盖 ——
//! 那本来就不是用户的文件，是插件构建产物的一部分。

use crate::plugin::StaticAbi;
use std::path::{Path, PathBuf};

/// 一个内嵌插件：manifest 文本 + 随包资源 + ABI 面。
pub struct EmbeddedPlugin {
    /// 必须与将来 `plugins/<id>/manifest.json` 逐字一致的那份。
    pub manifest_json: &'static str,
    /// 相对路径 → 文件内容。`webui/panel.html` 这类。
    pub files: &'static [(&'static str, &'static str)],
    pub abi: StaticAbi,
}

/// 从 manifest 里取 id。内嵌资源是 `&'static str`，解析失败属于构建期错误，
/// 但在运行期不能 panic（用户看到的是「闪退」），所以返回 Result。
pub fn id_of(manifest_json: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(manifest_json).map_err(|e| format!("内嵌 manifest 非法 JSON：{e}"))?;
    let id = v
        .get("id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| "内嵌 manifest 缺 id".to_string())?;
    // id 会拼进路径。带分隔符或 `..` 的 id 能写到插件目录外面 ——
    // 内嵌资源是编译进来的，但仍然要拦：判据不能依赖「我们的数据是可信的」。
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(format!("内嵌 manifest 的 id 不能当目录名：{id}"));
    }
    Ok(id.to_string())
}

/// 一个内嵌插件铺到磁盘要写的全部 (相对路径, 内容)。
fn payload(p: &EmbeddedPlugin) -> Vec<(String, &'static str)> {
    let mut out = vec![("manifest.json".to_string(), p.manifest_json)];
    for (rel, text) in p.files {
        out.push((rel.to_string(), text));
    }
    out
}

/// 把内嵌插件铺到 `plugins_root/<id>/`。返回每个插件的 (id, 结果)。
///
/// 幂等：每次启动都覆盖，因为这是构建产物；**不删**目录里别的东西 ——
/// 用户的数据在 `plugin-data/<id>/`，与本目录无关。
pub fn materialize(plugins_root: &Path, list: &[EmbeddedPlugin]) -> Vec<(String, Result<(), String>)> {
    list.iter()
        .map(|p| {
            let id = match id_of(p.manifest_json) {
                Ok(id) => id,
                Err(e) => return ("<未知>".to_string(), Err(e)),
            };
            let dir = plugins_root.join(&id);
            let r = (|| -> Result<(), String> {
                std::fs::create_dir_all(&dir).map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
                for (rel, text) in payload(p) {
                    let target = safe_join(&dir, &rel)
                        .ok_or_else(|| format!("内嵌资源路径越界：{rel}"))?;
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
                    }
                    std::fs::write(&target, text)
                        .map_err(|e| format!("写 {} 失败：{e}", target.display()))?;
                }
                Ok(())
            })();
            (id, r)
        })
        .collect()
}

/// 只接受「一级级向下的普通名字」：拒绝绝对路径、`..`、盘符。
fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

/// 按 id 找内嵌插件。找到就说明这个插件**不该**走 dlopen。
pub fn find<'a>(list: &'a [EmbeddedPlugin], id: &str) -> Option<&'a EmbeddedPlugin> {
    list.iter().find(|p| id_of(p.manifest_json).as_deref() == Ok(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::HostErrorCode;

    fn abi() -> StaticAbi {
        unsafe extern "C" fn no_init(
            _c: *mut std::os::raw::c_void,
            _f: crate::plugin::HostCallFn,
            _d: *const std::os::raw::c_char,
            _j: *const std::os::raw::c_char,
        ) -> std::os::raw::c_int {
            0
        }
        unsafe extern "C" fn no_invoke(
            _m: *const std::os::raw::c_char,
            _p: *const std::os::raw::c_char,
            _o: *mut std::os::raw::c_char,
            _l: usize,
        ) -> usize {
            0
        }
        unsafe extern "C" fn no_dispose() -> std::os::raw::c_int {
            0
        }
        StaticAbi::v3(no_init, no_invoke, no_dispose)
    }

    fn sample() -> EmbeddedPlugin {
        EmbeddedPlugin {
            manifest_json: r#"{"id":"demo.plugin","version":"1.0.0"}"#,
            files: &[("webui/panel.html", "<html>面板</html>")],
            abi: abi(),
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hostcore-embedded-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn materialize_writes_manifest_and_assets() {
        let root = tmp("ok");
        let out = materialize(&root, &[sample()]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "demo.plugin");
        assert!(out[0].1.is_ok(), "铺设失败：{:?}", out[0].1);
        let panel = root.join("demo.plugin").join("webui").join("panel.html");
        assert_eq!(std::fs::read_to_string(&panel).unwrap(), "<html>面板</html>");
        // 二进制不该被铺出来 —— 这一条是「代码真的在 exe 里」的前提
        assert!(!root.join("demo.plugin").join("demo_plugin.dll").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn materialize_is_idempotent_and_overwrites() {
        let root = tmp("idem");
        let _ = materialize(&root, &[sample()]);
        // 手改资源后再次启动：必须被构建产物覆盖回来
        std::fs::write(root.join("demo.plugin").join("webui").join("panel.html"), "被改坏了").unwrap();
        let out = materialize(&root, &[sample()]);
        assert!(out[0].1.is_ok());
        let text = std::fs::read_to_string(root.join("demo.plugin").join("webui").join("panel.html")).unwrap();
        assert_eq!(text, "<html>面板</html>", "第二次启动没有把资源覆盖回来");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn id_with_path_separator_is_rejected() {
        let root = tmp("bad");
        let evil = EmbeddedPlugin {
            manifest_json: r#"{"id":"../../escape"}"#,
            files: &[],
            abi: abi(),
        };
        let out = materialize(&root, &[evil]);
        assert!(out[0].1.is_err());
        assert!(!root.parent().unwrap().join("escape").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_matches_only_declared_id() {
        let list = vec![sample()];
        assert!(find(&list, "demo.plugin").is_some());
        // 负对照：别的 id 不能命中，否则「内嵌优先」会把别人的代码顶上去
        assert!(find(&list, "other.plugin").is_none());
    }

    unsafe extern "C" fn no_call(
        _c: *mut std::os::raw::c_void,
        _m: *const std::os::raw::c_char,
        _p: *const std::os::raw::c_char,
        _o: *mut std::os::raw::c_char,
        _l: usize,
    ) -> usize {
        0
    }

    #[test]
    fn static_abi_mismatch_is_rejected() {
        let mut a = abi();
        a.init_v3 = None; // 声明 abi=3 却没有 init_v3
        let e = crate::plugin::PluginInstance::from_static(
            a,
            "d",
            "{}",
            crate::plugin::HostBridge { ctx: 0, call: no_call },
        )
        .err()
        .expect("声明与符号不符却加载成功了");
        assert_eq!(e.code, HostErrorCode::MissingInit);
        assert!(e.message.contains("plugin_init_v3"), "拒绝理由要能指路：{}", e.message);
    }
}
