//! 票探针：**同一张票**分别喂给 CLI 与插件，两条路径对同一个业务动作必须同结论。
//!
//! # 为什么要有这个入口
//!
//! 「命令 → 能力」这件事现在有**三张表**：`note-cli::requirements()`、
//! 插件 `manifest.requires`、宿主 `perm::action_of`。前两张说的是同一件事。
//! 2026-12-09（D104）就因为第一版把任务类方法写成 `note:*`（CLI 那张是 `task:*`）
//! 出过「同一份授权、两条路径两个答案」，而当时只靠人逐条对了一遍 ——
//! `05-protocol-v1.md` 待复核第 4 条至今写着「**仍没有自动比对**，改一边要看另一边」。
//!
//! 逐表比对在本项目里做不成：CLI 那张是「命令 → `Gate`（资源集合 × 动作）、
//! 认 5 个资源（note/notebook/folder/task/task_list）」，插件那张是
//! 「方法 → 单个 `资源:动作`、只有 2 个」，粒度和命名空间都不同。硬要比，
//! 就得再造一张「方法 ↔ 命令」的映射表 —— **那就是第四张会漂移的表**，
//! 而漂移正是要防的东西。
//!
//! 所以判据换个对象：**不比表，比行为**。同一张票 + 同一个业务效果，
//! CLI 与插件必须给出同一个结论。三张表里任何一张写错，行为就会分叉。
//! 这个入口提供插件那一半；CLI 那一半由 `note-cli --ticket` 自己给。
//! 两边串起来的是 `tooling/check-ticket-parity.sh`。
//!
//! # 它不做什么
//!
//! - **不装包、不同意授权**：那些由 `--e2e-installed` 那一步做完（探针假设插件已装、
//!   用户已同意）。consent 不是 `Granted` 就直接退出 2 —— 否则 `313` 会冒充票的结论，
//!   而「未授权」和「票不够」是完全不同的两件事，混在一起这条判据就没意义了。
//! - **不猜身份**：票由 `caller_from_args` 拿（与真实启动同一段代码），
//!   这里只负责「带着这个身份去调一次方法」。

use crate::manager::PluginManager;
use serde_json::{json, Value};
use std::path::Path;

/// 放行。
pub const EXIT_ALLOWED: i32 = 0;
/// 拒绝（票不够 / 方法没声明 / 闸门拒）—— 这是**有效结论**，不是探针出错。
pub const EXIT_DENIED: i32 = 1;
/// 用法或环境问题（没装、没同意、缺参数）—— 结论无效。
pub const EXIT_USAGE: i32 = 2;

/// `--<name> <value>` 的值。
fn arg_after<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    argv.iter()
        .position(|a| a == name)
        .and_then(|i| argv.get(i + 1))
        .map(String::as_str)
}

fn usage(msg: &str) -> i32 {
    println!(
        "{}",
        json!({"ok": false, "error": {"code": "PROBE_USAGE", "message": msg}})
    );
    EXIT_USAGE
}

/// 跑一次。`caller` 由调用方从 `caller_from_args` 拿到 —— 身份必须在进这里之前就定了。
///
/// ```text
/// landc-xian-host --ticket-probe note.task.add --plugin landc.note \
///     --data-dir <目录> --json '{"title":"x"}' \
///     --ticket <票> --pubkey <公钥> --revocations <撤销表>
/// ```
pub fn run(argv: &[String], caller: host_core::perm::Caller) -> i32 {
    let Some(method) = arg_after(argv, "--ticket-probe") else {
        return usage("--ticket-probe 需要一个方法名");
    };
    // 值缺了的时候 argv 里下一项可能是别的开关 —— 那种情况当「没给」。
    if method.starts_with("--") {
        return usage("--ticket-probe 需要一个方法名，而不是另一个开关");
    }
    let Some(dir) = arg_after(argv, "--data-dir") else {
        return usage("--ticket-probe 需要 --data-dir（插件装在哪，与 CLI 指同一个库）");
    };
    if dir.starts_with("--") {
        return usage("--data-dir 缺值");
    }

    let mgr = PluginManager::headless_plain(Path::new(dir).to_path_buf());

    // 插件 id：显式给了就用，否则要求「恰好只装了一个」—— 多于一个时自动挑
    // 会挑错，而挑错了会以「票不够」的形状出现，很难看出来。
    let id = match arg_after(argv, "--plugin") {
        Some(v) if !v.starts_with("--") => v.to_string(),
        _ => {
            let installed: Vec<String> = mgr
                .list_installed()
                .into_iter()
                .map(|s| s.manifest.id)
                .collect();
            match installed.len() {
                1 => installed[0].clone(),
                0 => return usage(&format!("{} 里没有已安装插件", dir)),
                _ => {
                    return usage(&format!(
                        "装了 {} 个插件，请用 --plugin 指定：{}",
                        installed.len(),
                        installed.join(", ")
                    ))
                }
            }
        }
    };

    if !mgr.is_installed(&id) {
        return usage(&format!("插件 {id} 没装在这个数据目录里"));
    }

    // 授权不是 `Granted` 时退出 2：`313`（未授权）与票的结论是两件事，
    // 混进判据就会把「用户还没点同意」读成「票没覆盖」。
    match mgr.consent_of(&id) {
        Ok(host_core::grant::Consent::Granted) => {}
        Ok(other) => {
            return usage(&format!(
                "插件 {id} 的授权状态是 {other:?}，票探针只在 Granted 下有意义"
            ))
        }
        Err(e) => return usage(&format!("读 {id} 的授权状态失败：{e:?}")),
    }

    mgr.set_caller(caller);

    let params = match arg_after(argv, "--json") {
        Some(raw) if !raw.starts_with("--") => match serde_json::from_str::<Value>(raw) {
            Ok(v) => v,
            Err(e) => return usage(&format!("--json 不是合法 JSON：{e}")),
        },
        _ => Value::Null,
    };

    let env = mgr.invoke(&id, method, params);
    let code = env.error.as_ref().map(|e| e.code.clone());
    println!(
        "{}",
        json!({
            "plugin": id,
            "method": method,
            "ok": env.ok,
            "code": code,
            "data": env.data,
            "error": env.error,
        })
    );
    if env.ok {
        EXIT_ALLOWED
    } else {
        EXIT_DENIED
    }
}
