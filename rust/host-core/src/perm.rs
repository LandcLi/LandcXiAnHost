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

use kit_ticket::{verify_ticket, Action, Resource, SignatureVerifier, VerifiedTicket};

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
    /// 能力过了，但调用方的**票**没覆盖这一动作（D095 的第二条闸门）。
    /// `request` 是 `fs:write` 这种形状；`detail` 是验签器给的原话（含 `request_id`，
    /// 两端日志靠它对齐）。不含任何票内容。
    TicketNotCovered { request: String, detail: String },
    /// 票在撤销表里（D102）。
    TicketRevoked,
    /// 撤销表读不出来 —— fail-closed，但可重试（表可能只是暂时不可达）。
    TicketUnavailable { detail: String },
    /// 带票的调用方要调一个插件业务方法，而 manifest 没声明它的票要求。
    /// fail-closed：不猜「大概算读吧」—— 猜错的表现是「只读票能写」。
    TicketUnmapped { method: String },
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
            Denial::TicketNotCovered { .. } => "TICKET_NOT_COVERED",
            Denial::TicketUnmapped { .. } => "TICKET_UNMAPPED",
            Denial::TicketRevoked => "TICKET_REVOKED",
            Denial::TicketUnavailable { .. } => "TICKET_UNAVAILABLE",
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
            Denial::TicketNotCovered { request, detail } => format!(
                "票不覆盖 {request} —— manifest 允许了，是**调用方身份**不够：{detail}"
            ),
            Denial::TicketRevoked => {
                "这张票已被撤销（该重签；本地缓存不影响判定 —— 撤销表变了立刻生效）".to_string()
            }
            Denial::TicketUnavailable { detail } => format!(
                "查不了撤销状态，按拒绝处理（可重试）：{detail}"
            ),
            Denial::TicketUnmapped { method } => format!(
                "插件没声明 {method} 的票要求（manifest.requires[\"{method}\"] = \"资源:动作\"）；\
                 带票的调用方不能调它 —— 要么补声明，要么不带票"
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

// ---------------------------------------------------------------------------
// 第二条闸门：调用方身份（票）
// ---------------------------------------------------------------------------

/// 一次 `host_call` 的方法 → 票上的动作。
///
/// 为什么需要这张表：票是按 `资源:动作` 授的（`note:read` / `fs:write`），
/// 而 `host_call` 给的是一个方法名。不做这个翻译，票就只能比方法名 ——
/// 那是另一种协议，等于让每个宿主自己发明一遍。
///
/// **认不出的 `op` 一律按 `Write`**：票上只有 `read` 时，未知动作会被拒。
/// 反过来（认不出就当 Read）是 fail-open —— 加一个写动作忘了登记，
/// 所有只读票突然能写，而且没有任何报错。
///
/// 命名空间集合与 [`NAMESPACES`] 一致；`core.*` 走不到这里（见 `Caller::authorize`）。
pub fn action_of(ns: &str, op: &str) -> Action {
    let read_only = match ns {
        "db" => matches!(op, "read" | "query" | "get" | "list"),
        "fs" => matches!(op, "read" | "list" | "stat"),
        "kv" => matches!(op, "get" | "list"),
        "http" => matches!(op, "get" | "head"),
        "clipboard" => matches!(op, "read" | "get"),
        // notify / plugin / ui：都是「让别的东西发生变化」。`plugin.call` 尤其
        // 不能算 read —— 被调的那个插件照样会写。
        _ => false,
    };
    if read_only {
        Action::Read
    } else {
        Action::Write
    }
}

/// 调用方是谁 —— 决定**票那一条闸门**开不开。
///
/// 两种身份，与 D017 一致：
///
/// - [`Caller::system`]：本地宿主（桌面/手机本体）代表自己，无票、全权。
/// - 带票：跨进程调用方（agent、带 `--ticket` 的 CLI、代用户干活的程序）。
///   票**只能收窄** `manifest.permissions`，永远不能扩（顺序见 `authorize`）。
///
/// 宿主只许用 [`Caller::authorize`]，别直接调 [`check`] —— 后者只是第一步，
/// 少了票那一段，带票的调用会被当成全权，而**不会有任何报错**。
#[derive(Clone)]
pub struct Caller {
    ticket: Option<VerifiedTicket>,
    /// 撤销表（可选）。有票时才用它；没有票的 system 身份不看。
    ///
    /// 为什么放在 `Caller` 而不是构造时判一次：宿主是**长期进程**，
    /// 「启动时判一次」等于「票的 TTL 内撤销永远不生效」。这里每次判定都问一遍，
    /// 实现自己按 `mtime + 长度` 缓存（见 `revocation::CachedRevocations`）。
    revocations: Option<std::sync::Arc<dyn kit_ticket::RevocationList + Send + Sync>>,
}

impl Caller {
    /// 本地系统身份：没有票，`manifest.permissions` 说了算。
    pub fn system() -> Self {
        Self { ticket: None, revocations: None }
    }

    pub fn with_ticket(ticket: VerifiedTicket) -> Self {
        Self { ticket: Some(ticket), revocations: None }
    }

    /// 挂一张撤销表。带票的判定会先问它，再判能力覆盖。
    pub fn with_revocations(
        mut self,
        list: std::sync::Arc<dyn kit_ticket::RevocationList + Send + Sync>,
    ) -> Self {
        self.revocations = Some(list);
        self
    }

    /// 解析 + 验签。`now` 由调用方给（不经这里取时钟，测试才能造过期票）。
    ///
    /// 错误文本直接来自 `kit-ticket` 的 `Denied`：它带 `request_id`，
    /// 两端日志靠这个对齐。**不含票内容**，可以原样给插件/用户看。
    pub fn from_ticket(
        raw: &str,
        verifier: &dyn SignatureVerifier,
        now: i64,
    ) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("票是空的".into());
        }
        verify_ticket(raw, verifier, now)
            .map(Self::with_ticket)
            .map_err(|d| d.to_string())
    }

    pub fn ticket(&self) -> Option<&VerifiedTicket> {
        self.ticket.as_ref()
    }

    /// 这张票在撤销表里吗？`None` = 没有票，或没配撤销表（= 不查）。
    ///
    /// 单独给一个方法，是因为「验一下这张票现在还算不算数」是一个**独立动作**：
    /// `--check-identity` 要它，运维排查要它，而它不该顺手改掉 `authorize`
    /// 的任何语义（那里只关心放不放行）。
    pub fn revocation_status(&self) -> Result<Option<bool>, String> {
        match (&self.ticket, &self.revocations) {
            (Some(t), Some(l)) => l.is_revoked(t.nonce()).map(Some),
            _ => Ok(None),
        }
    }

    /// 放行判定的**唯一入口**：能力 → 身份。
    ///
    /// 顺序不能换：能力不过就**不读票**。报「票没覆盖」会把排查方向引到控制平面，
    /// 而真因在 manifest 里。反过来票先判也不行 —— 票上没有的条目，能力闸门
    /// 反而会给出「插件未授权 fs.*」这种误导性的解释。
    pub fn authorize<'a>(
        &self,
        perms: &Permissions,
        method: &'a str,
        params: &Value,
    ) -> Result<(&'a str, &'a str), Denial> {
        let (ns, op) = check(perms, method, params)?;

        // 无需声明的方法（`core.ping` / `core.log` / `core.version`）不进票段：
        // 它们不读用户数据。让票管它们只会得到「带票就 ping 不通」，
        // 而排查时所有人都会先怀疑票，实际是这里多管了一步。
        if ALWAYS_ALLOWED.contains(&method) {
            return Ok((ns, op));
        }

        if let Some(t) = &self.ticket {
            self.check_ticket(t, ns, action_of(ns, op))?;
        }
        Ok((ns, op))
    }

    /// 票的三件事，顺序固定：**撤销 → 覆盖 → （由调用方决定放行）**。
    ///
    /// 撤销放最前面：一张已被撤销的票，报「没覆盖这个动作」会把人引到权限配置上，
    /// 而真正该做的是重签一张。撤销表不可达按拒绝处理（D053 的 fail-closed）。
    fn check_ticket(&self, t: &VerifiedTicket, resource: &str, action: Action) -> Result<(), Denial> {
        if let Some(list) = &self.revocations {
            match list.is_revoked(t.nonce()) {
                Ok(false) => {}
                Ok(true) => return Err(Denial::TicketRevoked),
                Err(detail) => return Err(Denial::TicketUnavailable { detail }),
            }
        }
        t.allows(Resource::new(resource), action).map_err(|d| Denial::TicketNotCovered {
            request: format!("{resource}:{}", action.as_str()),
            detail: d.to_string(),
        })
    }
}

/// 刻意**不打印票内容**：票是 bearer 凭据，进了日志就等于泄了。
/// 这里只区分「有没有票」，够定位问题，也够防止有人顺手 `dbg!` 出来。
impl std::fmt::Debug for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.ticket {
            None => f.write_str("Caller::system"),
            Some(_) => f.write_str("Caller::ticket(<已隐去>)"),
        }
    }
}

/// 插件**业务方法**的身份闸门（`note.add` 这类，不走 `host_call`）。
///
/// 为什么需要单独一条：`host_call` 的方法能按命名空间翻译成票上的动作，但
/// `note.add` 动的是哪个资源、算读还是写，**只有插件知道** —— 宿主认识的只有
/// manifest 里那张 `requires` 表。缺了这一步，一张只读票照样能 `note.add`，
/// 而且不会有任何报错（票只在 host_call 上判）。
///
/// 三种情况：
/// - 不带票（本地宿主，D017）→ 放行，`requires` 根本不看；
/// - 带票且声明了 → 票必须覆盖，否则 `TICKET_NOT_COVERED`；
/// - 带票但没声明 → `TICKET_UNMAPPED`（fail-closed，不猜）。
pub fn gate_plugin_invoke(
    caller: &Caller,
    requires: &std::collections::BTreeMap<String, String>,
    method: &str,
) -> Result<(), Denial> {
    let Some(ticket) = caller.ticket() else {
        return Ok(());
    };
    let Some(spec) = requires.get(method) else {
        return Err(Denial::TicketUnmapped { method: method.to_string() });
    };
    // 能在 manifest 校验里过关的 spec 一定是 `资源:动作`；这里仍然不 unwrap ——
    // `requires` 也可能来自旧版本写下的文件（校验过、但格式约定变了）。
    let (resource, action) = spec
        .split_once(':')
        .ok_or_else(|| Denial::TicketUnmapped { method: method.to_string() })?;
    let action = match action {
        "read" => Action::Read,
        _ => Action::Write,
    };
    // 撤销与覆盖的判法必须与 `host_call` 那条完全一致 —— 否则「业务方法”与
    // 「资源方法」对同一张票给出两个答案，那种不一致只有攻击者会先发现。
    caller.check_ticket(ticket, resource, action)
}
