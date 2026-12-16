//! 权限闸门：`host_call` 该不该放行的**唯一**判定处。
//!
//! 为什么单独一个模块、而不是留在各自宿主里：桌面宿主和移动宿主如果各写一份，
//! 两边迟早给出不同答案（桌面拒的移动放、或反之）。判据一旦分叉，插件就会
//! 「在桌面上跑得通、装到手机上 401」，而且没人知道是谁的不对。
//!
//! 这里的 `check` 是纯函数：不打开文件、不发网络、不碰平台。所以它能在
//! `cargo test` 里被穷举，也能被 C ABI 原样导出给 Dart 用。
//!
//! 判定分两层，顺序不能换：
//!
//! 1. **方法级** —— `fs.read` 的 `fs`/`read` 是否在 `permissions.fs` 里；
//! 2. **参数级** —— `http.get` 的 url 是否命中通配、`plugin.call` 的目标是否在
//!    白名单、`ui.*` 的组件类型是否被声明。方法级过了不代表参数级过：
//!    `permissions.http: ["*.github.com"]` 只授权了域名维度，不是「所有 http」。

use serde_json::Value;


use crate::manifest::{http_allowed, Permissions};

/// 不声明权限也能调用的方法白名单。
///
/// 只收「只读、无副作用、不含用户数据」的三个。刻意是**方法级**而不是
/// 命名空间级：`core.ping` 放行不等于 `core.*` 放行，否则一个 `core.secret`
/// 就能绕过整套权限。之前的测试夹具用 `host.ping` 反向调用，而 `host` 根本
/// 不是权限命名空间 —— 那条断言验的是「通道通」，不是「权限对」。
pub const ALWAYS_ALLOWED: &[&str] = &["core.ping", "core.log", "core.version"];

/// 已知的权限命名空间。`core` 不在里面：它不需要声明，靠 `ALWAYS_ALLOWED` 放行。
pub const NAMESPACES: &[&str] = &[
    "db", "fs", "http", "clipboard", "notify", "kv", "plugin", "ui",
];

/// 拒绝理由。带着「声明了什么」一起返回 —— 报错只说「没授权」的话，
/// 插件作者没法知道自己少写了哪一条，只能去翻宿主源码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    /// 方法名没有 `.` 分隔，或命名空间为空
    BadMethod(String),
    /// 未知命名空间（拼错、或用了 `core` 以外的保留名）
    UnknownNs(String),
    /// 该命名空间/资源未声明
    NotAllowed { ns: String, declared: Vec<String> },
    /// `ui.*` 的组件类型没声明
    UiComponent { component: String, declared: Vec<String> },
    /// `http.*` 的目标 URL 没命中白名单
    HttpUrl { url: String, declared: Vec<String> },
    /// `plugin.call` 的目标插件没声明
    PluginTarget { target: String, declared: Vec<String> },
}

impl Denial {
    /// 给插件看的稳定码。沿用桌面宿主既有的码：
    /// `http` 的 url 不匹配一直是 `URL_NOT_ALLOWED`，不趁重构改名 ——
    /// 已有插件可能按它分支。
    pub fn code(&self) -> &'static str {
        match self {
            Denial::BadMethod(_) => "BAD_METHOD",
            Denial::UnknownNs(_) => "UNKNOWN_NS",
            Denial::HttpUrl { .. } => "URL_NOT_ALLOWED",
            _ => "PERMISSION_DENIED",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Denial::BadMethod(m) => format!("method 缺 . 分隔: {m}"),
            Denial::UnknownNs(ns) => format!("未知命名空间: {ns}（已知: {}）", NAMESPACES.join("/")),
            Denial::NotAllowed { ns, declared } => format!(
                "插件未授权 {ns}.*（permissions.{ns} = {declared:?}）"
            ),
            Denial::UiComponent { component, declared } => format!(
                "插件未授权 ui 组件 {component}（permissions.ui = {declared:?}）"
            ),
            Denial::HttpUrl { url, declared } => format!(
                "url 不在白名单: {url}（permissions.http = {declared:?}）"
            ),
            Denial::PluginTarget { target, declared } => format!(
                "未声明可调用 {target}（permissions.plugin = {declared:?}）"
            ),
        }
    }
}

/// `fs.read` → `("fs", "read")`。只切第一个 `.`：
/// `http.get` 的 op 就是 `get`，而 `statusBar.create` 的 op 里还带点。
pub fn split_method(method: &str) -> Result<(&str, &str), Denial> {
    match method.split_once('.') {
        Some((ns, op)) if !ns.is_empty() && !op.is_empty() => Ok((ns, op)),
        _ => Err(Denial::BadMethod(method.to_string())),
    }
}

/// 判定一次 `host_call` 是否放行。通过则返回 `(ns, op)` 供调用方分发。
pub fn check<'a>(
    perms: &Permissions,
    method: &'a str,
    params: &Value,
) -> Result<(&'a str, &'a str), Denial> {
    let (ns, op) = split_method(method)?;

    // 1. 无需声明的只读方法
    if ALWAYS_ALLOWED.contains(&method) {
        return Ok((ns, op));
    }

    // 2. 命名空间必须是已知的。`core` 已在上面放行，走到这里说明是 core.other，
    //    按未知命名空间拒 —— 不能因为前缀是 core 就整段放行。
    if !NAMESPACES.contains(&ns) {
        return Err(Denial::UnknownNs(ns.to_string()));
    }

    // 3. 方法级
    if !perms.allows(ns, op) {
        return Err(Denial::NotAllowed {
            ns: ns.to_string(),
            declared: declared_for(perms, ns),
        });
    }

    // 4. 参数级
    match ns {
        "ui" => {
            // op = "statusBar.create" → component = "statusBar"
            let component = op.split_once('.').map(|(c, _)| c).unwrap_or(op);
            if !perms.allows_ui_component(component) {
                return Err(Denial::UiComponent {
                    component: component.to_string(),
                    declared: perms.ui.clone(),
                });
            }
        }
        "http" => {
            let url = params.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if !http_allowed(&perms.http, url) {
                return Err(Denial::HttpUrl {
                    url: url.to_string(),
                    declared: perms.http.clone(),
                });
            }
        }
        "plugin" => {
            let target = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if !perms.plugin.iter().any(|p| p == "*" || p == target) {
                return Err(Denial::PluginTarget {
                    target: target.to_string(),
                    declared: perms.plugin.clone(),
                });
            }
        }
        _ => {}
    }

    Ok((ns, op))
}

fn declared_for(perms: &Permissions, ns: &str) -> Vec<String> {
    match ns {
        "db" => perms.db.clone(),
        "fs" => perms.fs.clone(),
        "http" => perms.http.clone(),
        "clipboard" => perms.clipboard.clone(),
        "notify" => perms.notify.clone(),
        "kv" => perms.kv.clone(),
        "plugin" => perms.plugin.clone(),
        "ui" => perms.ui.clone(),
        _ => Vec::new(),
    }
}

/// 调用方（D141）：个人工作台里只有**本地系统身份**（授权票已清）。
///
/// 保留这个类型是为了 `authorize` 的签名不变（各处 `Caller::system()` 不用改）。
#[derive(Clone)]
pub struct Caller;

impl Caller {
    /// 本地系统身份：`manifest.permissions` 说了算。
    pub fn system() -> Self {
        Caller
    }

    /// 放行的唯一入口：`manifest.permissions` 的能力判定（方法级 + 参数级）。
    ///
    /// 无需声明的方法白名单（`core.ping` 等）照旧放行。
    pub fn authorize<'a>(
        &self,
        perms: &Permissions,
        method: &'a str,
        params: &Value,
    ) -> Result<(&'a str, &'a str), Denial> {
        check(perms, method, params)
    }
}
