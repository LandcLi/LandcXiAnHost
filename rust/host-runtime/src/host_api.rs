// host_api.rs — ABI v3 资源代管层
//
// 宿主是插件访问系统资源的唯一入口：插件不直接 link rusqlite/reqwest/arboard，
// 而是通过 plugin_init_v3 拿到 host_call_fn 函数指针，调 host_call(ctx, method, params, out, len)
// 走宿主路由。宿主按 manifest.permissions 校验（own/whitelist 两级），通过则执行，拒绝则返回错误。
//
// 设计要点：
//   1. HostCallCtx 是每个插件一个的"上下文盒"，含 plugin_id + Arc<HostApi> + Permissions 副本。
//      Box::leak 成 'static，指针通过 plugin_init_v3 传给插件，插件任意线程调 host_call 时原样传回。
//   2. host_call_fn 是 C ABI 函数指针，trampoline 函数把 ctx cast 回 HostCallCtx 引用，调 host_api.call()。
//   3. 响应统一用 InvokeEnvelope 格式：成功 {"ok":true,"data":...}，失败 {"ok":false,"error":{code,message}}。
//   4. 缓冲区模式同 plugin_invoke：out 不够返回所需字节数，宿主不扩容（由插件自己重试或报错）。

use host_core::manifest::Permissions;
use crate::ui_extension::{Panel, SidebarView, StatusBarItem, ToolbarButton, UiRegistry};
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// 宿主错误（与 InvokeError 风格一致）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostError {
    pub code: String,
    pub message: String,
}

impl HostError {
    fn new(code: &str, msg: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: msg.into() }
    }
}

/// 跨插件调用函数指针（与 loader::FnInvoke 一致）
pub type PluginInvokeFn = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_char, usize) -> usize;

/// 注册到 host_api 的插件调用句柄（plugin.call 路由用）
pub struct PluginHandler {
    pub fn_invoke: PluginInvokeFn,
    pub buf: Mutex<Vec<u8>>,
    /// **被调方**的票要求（`manifest.requires`）。注册时抄一份，因为
    /// `plugin_op` 在插件线程里跑，不该再回头读磁盘上的 manifest。
    pub requires: std::collections::BTreeMap<String, String>,
}

impl PluginHandler {
    fn new(fn_invoke: PluginInvokeFn, requires: std::collections::BTreeMap<String, String>) -> Self {
        Self {
            fn_invoke,
            buf: Mutex::new(vec![0u8; 64 * 1024]),
            requires,
        }
    }

    /// 调用插件的方法
    pub fn invoke(&self, method: &str, params: &str) -> Result<Value, HostError> {
        let c_method = CString::new(method).map_err(|_| HostError::new("BAD_METHOD", "method 含 NUL"))?;
        let c_params = CString::new(params).map_err(|_| HostError::new("BAD_PARAMS", "params 含 NUL"))?;
        let mut buf = self.buf.lock().unwrap();
        let needed = unsafe {
            (self.fn_invoke)(c_method.as_ptr(), c_params.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len())
        };
        if needed > buf.len() {
            if needed > 256 * 1024 * 1024 {
                return Err(HostError::new("RESULT_TOO_LARGE", format!("结果需要 {needed} 字节，超过上限")));
            }
            buf.resize(needed, 0);
            let needed2 = unsafe {
                (self.fn_invoke)(c_method.as_ptr(), c_params.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len())
            };
            if needed2 > buf.len() {
                return Err(HostError::new("UNSTABLE_SIZE", "插件返回结果大小不稳定"));
            }
            return self.decode_buf(&buf, needed2);
        }
        self.decode_buf(&buf, needed)
    }

    /// 从已持有的 buf 解析结果（避免再次 lock 同一 Mutex 触发死锁）
    fn decode_buf(&self, buf: &[u8], needed: usize) -> Result<Value, HostError> {
        if needed == 0 {
            return Err(HostError::new("EMPTY_RESULT", "插件返回空结果"));
        }
        let end = if needed > 0 && buf[needed - 1] == 0 { needed - 1 } else { needed };
        let text = std::str::from_utf8(&buf[..end])
            .map_err(|_| HostError::new("BAD_UTF8", "插件返回非 UTF-8"))?;
        let env: Value = serde_json::from_str(text)
            .map_err(|e| HostError::new("BAD_ENVELOPE", format!("插件返回非 JSON: {e}")))?;
        let ok = env.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if !ok {
            let err = env.get("error").cloned().unwrap_or(Value::Null);
            return Err(HostError::new(
                "PLUGIN_ERROR",
                err.get("message").and_then(|v| v.as_str()).unwrap_or("未知错误").to_string(),
            ));
        }
        Ok(env.get("data").cloned().unwrap_or(Value::Null))
    }
}

/// 插件调用宿主的上下文。每个插件加载时由 manager 创建一个，
/// 通过 plugin_init_v3 传给插件，插件调 host_call 时原样传回。
/// 任意线程都能用（ctx 指针永久有效，直到插件卸载时由 loader 释放）。
pub struct HostCallCtx {
    pub plugin_id: String,
    pub host_api: Arc<HostApi>,
    pub perms: Permissions,
}

/// host_call_fn C 函数签名（ABI v3）。
///
/// **不再在这里定义** —— 契约（含这个签名）只有一份，在
/// `LandcClientFrame/rust/kit-plugin`（D118），经 `host-core` 再导出。
/// 以前这里、`host-core/plugin.rs`、`note-plugin/lib.rs` 各写一份 `HostCallFn`，
/// 三份一旦各自漂移，插件与宿主就按不同签名调用而**不会报错**。
pub use host_core::HostCallFn;

/// 宿主资源代管器：所有插件的资源访问都从这里走
pub struct HostApi {
    app_data_dir: PathBuf,
    /// 每个插件一个 SQLite 连接（plugin.db 在插件数据目录下）
    /// Arc<Mutex<Connection>> 让并发查询不阻塞 HashMap 锁
    db_conns: Mutex<HashMap<String, Arc<Mutex<Connection>>>>,
    /// HTTP 客户端（ureq，Send+Sync，无内部状态）
    http_agent: ureq::Agent,
    /// KV 存储：每个插件一个 JSON 文件，内存缓存
    /// 审计日志路径
    audit_log_path: PathBuf,
    /// 跨插件调用路由表：plugin_id → PluginHandler（含 fn_invoke 函数指针 + 独立 buffer）
    /// PluginManager 加载插件时 register_plugin_handler 注册，卸载时 unregister_plugin_handler 注销
    plugin_handlers: Mutex<HashMap<String, Arc<PluginHandler>>>,
    /// UI 扩展点注册表：插件通过 host_call("ui.<component>.<action>") 注册的常驻 UI 元素
    /// 前端通过 host_shell_get_ui_state polling 拉取 snapshot
    ui_registry: Arc<Mutex<UiRegistry>>,
    /// **调用方身份**：这个宿主实例代表谁在跑（D100）。
    /// 不带 `--ticket` 就是本地系统身份（全权，D017）；带了票，票只能**收窄**
    /// 插件的能力，不能扩。放一个 RwLock 是因为桌面宿主只在启动时设一次，
    /// 但 `call` 在插件线程里读，读写不能抢同一把锁。
    caller: std::sync::RwLock<host_core::perm::Caller>,
}

impl HostApi {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let audit_log = app_data_dir.join("host-audit.log");
        let http_agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("LandcXiAnHost/0.1")
            .build();
        Self {
            app_data_dir,
            db_conns: Mutex::new(HashMap::new()),
            http_agent,
            audit_log_path: audit_log,
            plugin_handlers: Mutex::new(HashMap::new()),
            ui_registry: Arc::new(Mutex::new(UiRegistry::new())),
            caller: std::sync::RwLock::new(host_core::perm::Caller::system()),
        }
    }

    /// 设定这个宿主实例代表的调用方。启动时调一次，之后不再变。
    pub fn set_caller(&self, caller: host_core::perm::Caller) {
        *self.caller.write().unwrap() = caller;
    }

    /// 取一份快照给闸门用（`Caller` 里只有一个可选的已验证票，克隆很便宜）。
    /// 不返回引用是为了不把锁带进 `call` 的整个执行期 —— 闸门里还要读文件。
    pub fn caller(&self) -> host_core::perm::Caller {
        self.caller.read().unwrap().clone()
    }

    /// 暴露 ui_registry 给 PluginManager 用于 deactivate 清理 + 前端 polling
    pub fn ui_registry(&self) -> Arc<Mutex<UiRegistry>> {
        self.ui_registry.clone()
    }

    /// 注册跨插件调用句柄（PluginManager.ensure_loaded 成功后调）。
    /// `requires` 是被调方的票要求 —— 传进来而不是回头读：这条路径在插件线程里跑。
    pub fn register_plugin_handler(
        &self,
        plugin_id: &str,
        fn_invoke: PluginInvokeFn,
        requires: std::collections::BTreeMap<String, String>,
    ) {
        let handler = Arc::new(PluginHandler::new(fn_invoke, requires));
        self.plugin_handlers.lock().unwrap().insert(plugin_id.to_string(), handler);
    }

    /// 注销跨插件调用句柄（卸载/重新加载前调）
    pub fn unregister_plugin_handler(&self, plugin_id: &str) {
        self.plugin_handlers.lock().unwrap().remove(plugin_id);
    }

    /// 主入口：插件调 host_call 时路由到这里
    pub fn call(
        &self,
        plugin_id: &str,
        method: &str,
        params: &str,
        perms: &Permissions,
    ) -> Result<Value, HostError> {
        let params_val: Value = serde_json::from_str(params).unwrap_or(Value::Null);
        // 判定只有一份，在 host_core::perm::Caller::authorize —— 两步：能力 → 身份。
        // 移动宿主调的是同一个函数（那边传 system 身份）。这里再写一遍 if，
        // 就等于给「桌面放行、手机拒绝」留了个口子。
        let caller = self.caller();
        let (ns, op) = match caller.authorize(perms, method, &params_val) {
            Ok(v) => v,
            Err(d) => {
                self.audit(plugin_id, method, params, "DENIED");
                return Err(HostError::new(d.code(), d.message()));
            }
        };
        self.audit(plugin_id, method, params, "ALLOWED");
        // `core` / `fs` / `kv` 在核心里实现（D089/D090/D091）。这里**先问它**，
        // 剩下的命名空间才走下面的分派 —— 否则 `core.ping` 会落到
        // `_ => UNKNOWN_NS`（它过得了闸门，因为是不用声明的 always-allowed）。
        if let Some(r) = host_core::hostcall::LocalHosts::new(
            self.plugin_data_dir(plugin_id),
            "tauri",
        )
        .dispatch(ns, op, &params_val)
        {
            return r.map_err(|e| HostError::new(e.code, e.message));
        }
        match ns {
            "db" => self.db_op(plugin_id, op, params_val),
            "http" => self.http_op(op, params_val),
            "clipboard" => self.clipboard_op(op, params_val),
            "notify" => self.notify_op(params_val),
            "plugin" => self.plugin_op(plugin_id, op, params_val),
            "ui" => self.ui_op(plugin_id, op, params_val),
            _ => Err(HostError::new("UNKNOWN_NS", format!("未知命名空间: {ns}"))),
        }
    }

    fn audit(&self, plugin_id: &str, method: &str, params: &str, decision: &str) {
        // 截断 params 防 log 爆炸
        let p = if params.len() > 200 { &params[..200] } else { params };
        let line = format!(
            "[{}] plugin={} method={} params={} decision={}\n",
            ts(), plugin_id, method, p, decision
        );
        let _ = std::fs::OpenOptions::new()
            .create(true).append(true)
            .open(&self.audit_log_path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
    }

    // ---------- DB ----------
    fn get_db_conn(&self, plugin_id: &str) -> Result<Arc<Mutex<Connection>>, HostError> {
        let mut conns = self.db_conns.lock().unwrap();
        if let Some(c) = conns.get(plugin_id) {
            return Ok(c.clone());
        }
        let db_path = self
            .app_data_dir
            .join("plugin-data")
            .join(plugin_id)
            .join("plugin.db");
        if let Some(p) = db_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let conn = Connection::open(&db_path)
            .map_err(|e| HostError::new("DB_OPEN", format!("打开 plugin.db 失败: {e}")))?;
        // 启用 WAL 模式，并发读写性能更好
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let arc = Arc::new(Mutex::new(conn));
        conns.insert(plugin_id.to_string(), arc.clone());
        Ok(arc)
    }

    fn db_op(&self, plugin_id: &str, op: &str, params: Value) -> Result<Value, HostError> {
        let conn_arc = self.get_db_conn(plugin_id)?;
        let conn = conn_arc.lock().unwrap();

        let sql = params
            .get("sql")
            .and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 sql 参数"))?;
        let args: Vec<Value> = params
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| a.clone())
            .unwrap_or_default();
        let sql_args: Vec<SqlValue> = args.iter().map(json_to_sqlite).collect();

        match op {
            "query" => {
                let mut stmt = conn
                    .prepare(sql)
                    .map_err(|e| HostError::new("DB_ERROR", format!("prepare: {e}")))?;
                let col_count = stmt.column_count();
                let col_names: Vec<String> = (0..col_count)
                    .map(|i| stmt.column_name(i).unwrap_or("").to_string())
                    .collect();
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(sql_args.iter()), |row| {
                        let mut obj = serde_json::Map::new();
                        for i in 0..col_count {
                            let val: SqlValue = row.get(i).unwrap_or(SqlValue::Null);
                            obj.insert(col_names[i].clone(), sqlite_to_json(val));
                        }
                        Ok(Value::Object(obj))
                    })
                    .map_err(|e| HostError::new("DB_ERROR", format!("query: {e}")))?;
                let mut result = Vec::new();
                for row in rows {
                    result.push(row.map_err(|e| HostError::new("DB_ERROR", format!("row: {e}")))?);
                }
                Ok(serde_json::json!({ "rows": result, "affected": 0 }))
            }
            "exec" => {
                let affected = conn
                    .execute(sql, rusqlite::params_from_iter(sql_args.iter()))
                    .map_err(|e| HostError::new("DB_ERROR", format!("exec: {e}")))?;
                Ok(serde_json::json!({ "rows": [], "affected": affected }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 db 操作: {op}"))),
        }
    }

    // ---------- FS ----------
    /// 把相对路径解析为绝对路径，校验仍在插件数据目录内
    /// 桌面这边的插件数据目录：`<app_data>/plugin-data/<id>`。
    fn plugin_data_dir(&self, plugin_id: &str) -> PathBuf {
        self.app_data_dir.join("plugin-data").join(plugin_id)
    }

    // ---------- HTTP ----------
    fn http_op(&self, op: &str, params: Value) -> Result<Value, HostError> {
        let url = params.get("url").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 url"))?;
        // url 白名单已在闸门里判过（perm::check 的 http 分支），这里只管发请求

        match op {
            "get" => {
                let resp = self.http_agent.get(url).call()
                    .map_err(|e| HostError::new("HTTP", format!("get: {e}")))?;
                self.http_response_to_json(resp)
            }
            "post" => {
                let body = params.get("body").and_then(|v| v.as_str()).unwrap_or("");
                let resp = self.http_agent.post(url)
                    .set("content-type", "application/json")
                    .send_string(body)
                    .map_err(|e| HostError::new("HTTP", format!("post: {e}")))?;
                self.http_response_to_json(resp)
            }
            "request" => {
                let method = params.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
                let mut req = self.http_agent.request(method, url);
                if let Some(h) = params.get("headers").and_then(|v| v.as_object()) {
                    for (k, v) in h {
                        if let Some(s) = v.as_str() {
                            req = req.set(k, s);
                        }
                    }
                }
                let resp = if let Some(b) = params.get("body").and_then(|v| v.as_str()) {
                    req.send_string(b)
                } else {
                    req.call()
                }.map_err(|e| HostError::new("HTTP", format!("request: {e}")))?;
                self.http_response_to_json(resp)
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 http 操作: {op}"))),
        }
    }

    fn http_response_to_json(&self, resp: ureq::Response) -> Result<Value, HostError> {
        let status = resp.status();
        let content_type = resp.header("content-type").unwrap_or("").to_string();
        let text = resp.into_string()
            .map_err(|e| HostError::new("HTTP", format!("read body: {e}")))?;
        Ok(serde_json::json!({
            "status": status,
            "contentType": content_type,
            "body": text,
        }))
    }

    // ---------- Clipboard ----------
    fn clipboard_op(&self, op: &str, params: Value) -> Result<Value, HostError> {
        let mut cb = arboard::Clipboard::new()
            .map_err(|e| HostError::new("CLIPBOARD", format!("初始化剪贴板失败: {e}")))?;
        match op {
            "read" => {
                let text = cb.get_text()
                    .map_err(|e| HostError::new("CLIPBOARD", format!("read: {e}")))?;
                Ok(serde_json::json!({ "text": text }))
            }
            "write" => {
                let text = params.get("text").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 text"))?;
                cb.set_text(text)
                    .map_err(|e| HostError::new("CLIPBOARD", format!("write: {e}")))?;
                Ok(serde_json::json!({ "written": true }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 clipboard 操作: {op}"))),
        }
    }

    // ---------- Notify ----------
    fn notify_op(&self, _params: Value) -> Result<Value, HostError> {
        // notification 走 Tauri command 更合适（要 AppHandle），这里返回未实现
        // 实际由插件走 window.host.notification.show() 链路
        Err(HostError::new("NOT_SUPPORTED", "notify 请走 window.host.notification"))
    }

    // ---------- Plugin（跨插件调用）----------
    /// host_call("plugin.call", {id:"landc.crypto", method:"hash", params:{...}})
    /// perms.plugin: ["landc.crypto"] 校验调用方有权调目标插件
    fn plugin_op(&self, caller_id: &str, op: &str, params: Value) -> Result<Value, HostError> {
        match op {
            "call" => {
                let target_id = params.get("id").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（目标插件 id）"))?;
                let method = params.get("method").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 method"))?;
                let inner_params = params.get("params").cloned().unwrap_or(Value::Null);

                eprintln!("[plugin_op] caller={caller_id} target={target_id} method={method}");

                // target_id 白名单已在闸门里判过（perm::check 的 plugin 分支）
                let handler = {
                    let handlers = self.plugin_handlers.lock().unwrap();
                    match handlers.get(target_id) {
                        Some(h) => h.clone(),
                        None => {
                            eprintln!("[plugin_op] 目标 {target_id} 未在 plugin_handlers");
                            return Err(HostError::new(
                                "TARGET_NOT_LOADED",
                                format!("目标插件 {target_id} 未加载"),
                            ));
                        }
                    }
                };
                // 被调方的票要求也要过（D101 的「没做的」补齐）：`plugin.call` 走的是
                // `host_call`，闸门对**调用方**的 `plugin:write` 判过了，但被调方
                // `note.add` 这类业务方法的要求没人查 —— 一张只读票可以通过 A 去让 B 写。
                // 两份要求都满足才放行（这是叠加，不是替代）。
                {
                    let caller = self.caller();
                    if let Err(d) = host_core::perm::gate_plugin_invoke(&caller, &handler.requires, method) {
                        self.audit(caller_id, &format!("plugin.call→{target_id}"), "", "DENIED");
                        return Err(HostError::new(d.code(), d.message()));
                    }
                }
                eprintln!("[plugin_op] 已取 handler，开始调 handler.invoke");
                let params_str = if inner_params.is_null() { "{}".to_string() } else { inner_params.to_string() };
                let result = handler.invoke(method, &params_str)?;
                eprintln!("[plugin_op] handler.invoke 成功");
                self.audit(caller_id, &format!("plugin.call→{} ok", target_id), "", "ALLOWED");
                Ok(result)
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 plugin 操作: {op}"))),
        }
    }

    // ---------- UI 扩展点（状态栏 / 面板 / 侧边栏 / 工具栏）----------
    /// host_call("ui.statusBar.create", {id, alignment, priority, text, tooltip, command, color, visible})
    /// host_call("ui.statusBar.update", {id, text?, tooltip?, color?, visible?, priority?, alignment?})
    /// host_call("ui.statusBar.remove", {id})
    ///
    /// host_call("ui.panel.create", {id, title, icon, entry, defaultHeight, canClose, canMinimize})
    /// host_call("ui.panel.update", {id, title?, icon?, visible?, minimized?, defaultHeight?})
    /// host_call("ui.panel.show", {id})           ← 显示并激活
    /// host_call("ui.panel.hide", {id})           ← 隐藏到 tab 消失
    /// host_call("ui.panel.minimize", {id})       ← 收起高度
    /// host_call("ui.panel.remove", {id})
    ///
    /// host_call("ui.sidebar.registerView", {id, title, icon, entry, priority})
    /// host_call("ui.sidebar.updateView", {id, title?, icon?, badge?, visible?, priority?})
    /// host_call("ui.sidebar.activateView", {id})  ← 激活该视图（取消其他）
    /// host_call("ui.sidebar.removeView", {id})
    ///
    /// host_call("ui.toolbar.addButton", {id, label, icon, tooltip, command, alignment, priority})
    /// host_call("ui.toolbar.updateButton", {id, label?, icon?, tooltip?, visible?, priority?, alignment?})
    /// host_call("ui.toolbar.removeButton", {id})
    ///
    /// op 形如 "statusBar.create" / "panel.show" / "sidebar.activateView" / "toolbar.addButton"
    /// 分割 op 第二层 → component + action
    fn ui_op(&self, plugin_id: &str, op: &str, params: Value) -> Result<Value, HostError> {
        // 解析二级 op：op = "statusBar.create" → (component="statusBar", action="create")
        let (component, action) = match op.split_once('.') {
            Some((c, a)) => (c, a),
            None => return Err(HostError::new("BAD_OP", format!("ui op 缺二级分割: {op}"))),
        };
        // 组件级校验已在闸门里判过（perm::check 的 ui 分支），这里只做分发
        match component {
            "statusBar" => self.ui_status_bar_op(plugin_id, action, params),
            "panel" => self.ui_panel_op(plugin_id, action, params),
            "sidebar" => self.ui_sidebar_op(plugin_id, action, params),
            "toolbar" => self.ui_toolbar_op(plugin_id, action, params),
            _ => Err(HostError::new("UNKNOWN_UI_COMPONENT", format!("未知 UI 组件: {component}"))),
        }
    }

    fn ui_status_bar_op(&self, plugin_id: &str, action: &str, params: Value) -> Result<Value, HostError> {
        let item_id = params.get("id").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（状态栏项 id，同 plugin 内唯一）"))?
            .to_string();
        let mut reg = self.ui_registry.lock().unwrap();

        match action {
            "create" => {
                let item = StatusBarItem {
                    plugin_id: plugin_id.to_string(),
                    item_id: item_id.clone(),
                    alignment: params.get("alignment").and_then(|v| v.as_str()).unwrap_or("left").to_string(),
                    priority: params.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    text: params.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    tooltip: params.get("tooltip").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    command: params.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    color: params.get("color").and_then(|v| v.as_str()).unwrap_or("default").to_string(),
                    visible: params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true),
                };
                reg.status_bar_upsert(item);
                Ok(serde_json::json!({ "created": true, "id": item_id }))
            }
            "update" => {
                let updated = reg.status_bar_patch(
                    plugin_id,
                    &item_id,
                    params.get("text").and_then(|v| v.as_str()).map(String::from),
                    params.get("tooltip").and_then(|v| v.as_str()).map(String::from),
                    params.get("color").and_then(|v| v.as_str()).map(String::from),
                    params.get("visible").and_then(|v| v.as_bool()),
                    params.get("priority").and_then(|v| v.as_i64()).map(|n| n as i32),
                    params.get("alignment").and_then(|v| v.as_str()).map(String::from),
                );
                Ok(serde_json::json!({ "updated": updated, "id": item_id }))
            }
            "remove" => {
                let removed = reg.status_bar_remove(plugin_id, &item_id);
                Ok(serde_json::json!({ "removed": removed, "id": item_id }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 ui.statusBar 操作: {action}"))),
        }
    }

    /// 处理 ui.panel.* 操作
    fn ui_panel_op(&self, plugin_id: &str, action: &str, params: Value) -> Result<Value, HostError> {
        let panel_id = params.get("id").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（面板 id，同 plugin 内唯一）"))?
            .to_string();
        let mut reg = self.ui_registry.lock().unwrap();

        match action {
            "create" => {
                let panel = Panel {
                    plugin_id: plugin_id.to_string(),
                    panel_id: panel_id.clone(),
                    title: params.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    icon: params.get("icon").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    entry: params.get("entry").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    default_height: params.get("defaultHeight").and_then(|v| v.as_i64()).unwrap_or(280) as u32,
                    can_close: params.get("canClose").and_then(|v| v.as_bool()).unwrap_or(true),
                    can_minimize: params.get("canMinimize").and_then(|v| v.as_bool()).unwrap_or(true),
                    visible: params.get("visible").and_then(|v| v.as_bool()).unwrap_or(false),
                    minimized: false,
                    active: false,
                };
                reg.panel_upsert(panel);
                Ok(serde_json::json!({ "created": true, "id": panel_id }))
            }
            "update" => {
                let updated = reg.panel_patch(
                    plugin_id,
                    &panel_id,
                    params.get("title").and_then(|v| v.as_str()).map(String::from),
                    params.get("icon").and_then(|v| v.as_str()).map(String::from),
                    params.get("visible").and_then(|v| v.as_bool()),
                    params.get("minimized").and_then(|v| v.as_bool()),
                    params.get("defaultHeight").and_then(|v| v.as_i64()).map(|n| n as u32),
                );
                Ok(serde_json::json!({ "updated": updated, "id": panel_id }))
            }
            "show" => {
                let ok = reg.panel_show(plugin_id, &panel_id);
                Ok(serde_json::json!({ "shown": ok, "id": panel_id }))
            }
            "hide" => {
                let ok = reg.panel_hide(plugin_id, &panel_id);
                Ok(serde_json::json!({ "hidden": ok, "id": panel_id }))
            }
            "minimize" => {
                let ok = reg.panel_minimize(plugin_id, &panel_id);
                Ok(serde_json::json!({ "minimized": ok, "id": panel_id }))
            }
            "remove" => {
                let removed = reg.panel_remove(plugin_id, &panel_id);
                Ok(serde_json::json!({ "removed": removed, "id": panel_id }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 ui.panel 操作: {action}"))),
        }
    }

    /// 处理 ui.sidebar.* 操作
    fn ui_sidebar_op(&self, plugin_id: &str, action: &str, params: Value) -> Result<Value, HostError> {
        let view_id = params.get("id").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（视图 id，同 plugin 内唯一）"))?
            .to_string();
        let mut reg = self.ui_registry.lock().unwrap();

        match action {
            "registerView" => {
                let view = SidebarView {
                    plugin_id: plugin_id.to_string(),
                    view_id: view_id.clone(),
                    title: params.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    icon: params.get("icon").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    entry: params.get("entry").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    badge: params.get("badge").and_then(|v| v.as_i64()).map(|n| n as u32),
                    visible: params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true),
                    active: false,
                    priority: params.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                };
                reg.sidebar_upsert(view);
                Ok(serde_json::json!({ "registered": true, "id": view_id }))
            }
            "updateView" => {
                // badge 字段特殊处理：null 表示清空，number 表示设置
                let badge_field = params.get("badge");
                let badge: Option<Option<u32>> = if badge_field.is_none() {
                    None
                } else if badge_field.unwrap().is_null() {
                    Some(None)
                } else {
                    Some(badge_field.unwrap().as_i64().map(|n| n as u32))
                };
                let updated = reg.sidebar_patch(
                    plugin_id,
                    &view_id,
                    params.get("title").and_then(|v| v.as_str()).map(String::from),
                    params.get("icon").and_then(|v| v.as_str()).map(String::from),
                    badge,
                    params.get("visible").and_then(|v| v.as_bool()),
                    params.get("priority").and_then(|v| v.as_i64()).map(|n| n as i32),
                );
                Ok(serde_json::json!({ "updated": updated, "id": view_id }))
            }
            "activateView" => {
                let ok = reg.sidebar_activate(plugin_id, &view_id);
                Ok(serde_json::json!({ "activated": ok, "id": view_id }))
            }
            "removeView" => {
                let removed = reg.sidebar_remove(plugin_id, &view_id);
                Ok(serde_json::json!({ "removed": removed, "id": view_id }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 ui.sidebar 操作: {action}"))),
        }
    }

    /// 处理 ui.toolbar.* 操作
    fn ui_toolbar_op(&self, plugin_id: &str, action: &str, params: Value) -> Result<Value, HostError> {
        let button_id = params.get("id").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（按钮 id，同 plugin 内唯一）"))?
            .to_string();
        let mut reg = self.ui_registry.lock().unwrap();

        match action {
            "addButton" => {
                let btn = ToolbarButton {
                    plugin_id: plugin_id.to_string(),
                    button_id: button_id.clone(),
                    label: params.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    icon: params.get("icon").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    tooltip: params.get("tooltip").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    command: params.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    alignment: params.get("alignment").and_then(|v| v.as_str()).unwrap_or("left").to_string(),
                    priority: params.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    visible: params.get("visible").and_then(|v| v.as_bool()).unwrap_or(true),
                };
                reg.toolbar_upsert(btn);
                Ok(serde_json::json!({ "added": true, "id": button_id }))
            }
            "updateButton" => {
                let updated = reg.toolbar_patch(
                    plugin_id,
                    &button_id,
                    params.get("label").and_then(|v| v.as_str()).map(String::from),
                    params.get("icon").and_then(|v| v.as_str()).map(String::from),
                    params.get("tooltip").and_then(|v| v.as_str()).map(String::from),
                    params.get("visible").and_then(|v| v.as_bool()),
                    params.get("priority").and_then(|v| v.as_i64()).map(|n| n as i32),
                    params.get("alignment").and_then(|v| v.as_str()).map(String::from),
                );
                Ok(serde_json::json!({ "updated": updated, "id": button_id }))
            }
            "removeButton" => {
                let removed = reg.toolbar_remove(plugin_id, &button_id);
                Ok(serde_json::json!({ "removed": removed, "id": button_id }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 ui.toolbar 操作: {action}"))),
        }
    }
}

// ---------- C trampoline ----------

/// 给插件用的 host_call 实现：C ABI extern fn，cast ctx 调 host_api.call()
///
/// 缓冲区模式同 plugin_invoke：
///   - 成功写入 → 返回写入字节数（含 NUL）
///   - 缓冲区不足 → 不写入，返回所需字节数（含 NUL），插件应自行扩容重试
pub extern "C" fn host_call_trampoline(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    if ctx.is_null() {
        return write_envelope(out, out_len, Err(&HostError::new("BAD_CTX", "ctx is null")));
    }
    let ctx = unsafe { &*(ctx as *const HostCallCtx) };
    let method = unsafe { cstr(method) };
    let params = unsafe { cstr(params) };

    let result = ctx.host_api.call(&ctx.plugin_id, method, params, &ctx.perms);
    write_envelope(out, out_len, result.as_ref().map_err(|e| e))
}

// ---------- 工具函数 ----------

unsafe fn cstr<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() {
        ""
    } else {
        CStr::from_ptr(ptr).to_str().unwrap_or("")
    }
}

/// 把成功/失败结果写成 InvokeEnvelope 格式写入 out 缓冲区
/// 返回写入字节数（含 NUL）；缓冲区不足时返回所需字节数（含 NUL）
fn write_envelope(out: *mut c_char, out_len: usize, result: Result<&Value, &HostError>) -> usize {
    let json = match result {
        Ok(data) => serde_json::json!({ "ok": true, "data": data }).to_string(),
        Err(e) => serde_json::json!({ "ok": false, "error": { "code": e.code, "message": e.message } }).to_string(),
    };
    let bytes = json.as_bytes();
    let needed = bytes.len() + 1; // 含 NUL
    if out.is_null() || out_len < needed {
        return needed;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    needed
}

/// JSON → SQLite 类型映射
fn json_to_sqlite(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(*b as i64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::Integer(i)
            } else if let Some(f) = n.as_f64() {
                SqlValue::Real(f)
            } else {
                SqlValue::Null
            }
        }
        Value::String(s) => SqlValue::Text(s.clone()),
        // 数组/对象序列化成 JSON 字符串存
        Value::Array(_) | Value::Object(_) => {
            SqlValue::Text(serde_json::to_string(v).unwrap_or_default())
        }
    }
}

/// SQLite → JSON 类型映射
fn sqlite_to_json(v: SqlValue) -> Value {
    match v {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => Value::Number(i.into()),
        SqlValue::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        SqlValue::Text(s) => Value::String(s),
        SqlValue::Blob(b) => Value::String(format!("<blob {} bytes>", b.len())),
    }
}

fn ts() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{ms}")
}

#[cfg(test)]
mod ticket_tests {
    //! 「票真的在拦」这件事必须在**分派器**上验，而不是只验闸门函数。
    //!
    //! 只验 `perm::Caller::authorize` 的话，`HostApi::call` 仍然可能调的是
    //! `perm::check`（漏了票那一段），而所有测试照绿 —— 这正是 D095 那版
    //! 「参照实现写在测试里」的毛病。这里走的是真正的 `call()`。
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use kit_ticket::{
        Action, Capability, Resource, SignatureVerifier, Subject, SubjectKind, Ticket,
    };

    struct ToySigner;
    impl SignatureVerifier for ToySigner {
        fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
            signature == b"toy-signature" && !message.is_empty()
        }
    }

    fn read_only_ticket(now: i64) -> String {
        let t = Ticket {
            subject: Subject {
                kind: SubjectKind::User,
                id: "u-1".into(),
                on_behalf_of: None,
            },
            capabilities: vec![Capability {
                resource: Resource::new("fs"),
                actions: vec![Action::Read],
                constraints: None,
            }],
            issued_at: now - 5,
            expires_at: None,
            nonce: "n-host".into(),
        };
        let payload = serde_json::to_vec(&t).expect("序列化票");
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload),
            URL_SAFE_NO_PAD.encode(b"toy-signature")
        )
    }

    fn fs_own() -> Permissions {
        serde_json::from_value(serde_json::json!({ "fs": ["own"] })).expect("权限 JSON")
    }

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "xianhost-ticket-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|x| x.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn ticket_stops_a_write_that_manifest_allows() {
        let root = tmp_root("write");
        let api = HostApi::new(root.clone());
        let perms = fs_own();
        let body = r#"{"path":"a.txt","text":"hello"}"#;

        // 正对照：system 身份下这条是通的。少了它，「带票被拒」可能只是
        // 「fs.write 本来就不通」。
        api.call("p", "fs.write", body, &perms)
            .expect("system 身份应当能写（manifest 声明了 fs:own）");

        api.set_caller(
            host_core::perm::Caller::from_ticket(&read_only_ticket(1_764_600_000), &ToySigner, 1_764_600_000)
                .expect("票应当验得过"),
        );
        let err = api
            .call("p", "fs.write", r#"{"path":"b.txt","text":"nope"}"#, &perms)
            .expect_err("票上只有 fs:read");
        assert_eq!(err.code, "TICKET_NOT_COVERED", "拒因要指向身份，不是 manifest");

        // 拒绝要真的没落文件 —— 只断言错误码的话，先写后报错也能过。
        let data_dir = api.plugin_data_dir("p");
        assert!(
            !data_dir.join("b.txt").exists(),
            "被拒的写不该落盘：{}",
            data_dir.join("b.txt").display()
        );

        // 票上有的动作仍然通（正对照）
        api.call("p", "fs.read", r#"{"path":"a.txt"}"#, &perms)
            .expect("fs:read 在票上");
    }

    /// 多能力票：`plugin.call` 这条链上要同时满足**调用方**的 `plugin:write`
    /// 与被调方的 `requires`，所以测试得能造「一部分覆盖」的票。
    fn ticket_caps(caps: &[(&str, Action)], nonce: &str) -> String {
        let t = Ticket {
            subject: Subject {
                kind: SubjectKind::User,
                id: "u-1".into(),
                on_behalf_of: None,
            },
            capabilities: caps
                .iter()
                .map(|(r, a)| Capability {
                    resource: Resource::new(*r),
                    actions: vec![*a],
                    constraints: None,
                })
                .collect(),
            issued_at: 1_764_600_000 - 5,
            expires_at: None,
            nonce: nonce.into(),
        };
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&t).expect("序列化票")),
            URL_SAFE_NO_PAD.encode(b"toy-signature")
        )
    }

    /// 一个不加载 dll 也能当「被调插件」的桩：只认 C ABI 的写入协议。
    unsafe extern "C" fn stub_invoke(
        _m: *const c_char,
        _p: *const c_char,
        out: *mut c_char,
        out_len: usize,
    ) -> usize {
        let body = br#"{"ok":true,"data":{"from":"stub"}}"#;
        let need = body.len() + 1;
        if out_len < need {
            return need;
        }
        std::ptr::copy_nonoverlapping(body.as_ptr(), out as *mut u8, body.len());
        *out.add(body.len()) = 0;
        need
    }

    #[test]
    fn plugin_call_checks_the_callee_requirements_too() {
        let root = tmp_root("cross");
        let api = HostApi::new(root.clone());
        // 被调方：`secret.write` 要求 `note:write`
        let mut req = std::collections::BTreeMap::new();
        req.insert("secret.write".to_string(), "note:write".to_string());
        api.register_plugin_handler("landc.target", stub_invoke, req);

        // 调用方只声明了「能调 landc.target」
        let perms: Permissions = serde_json::from_value(serde_json::json!({
            "plugin": ["landc.target"]
        }))
        .expect("权限 JSON");
        let body = r#"{"id":"landc.target","method":"secret.write","params":{}}"#;

        // 正对照：system 身份下通
        api.call("caller", "plugin.call", body, &perms)
            .expect("system 身份应当能跨插件调用");

        // 票里有 plugin:write（够过 host_call 那道），但没有 note:write
        api.set_caller(
            host_core::perm::Caller::from_ticket(
                &ticket_caps(&[("plugin", Action::Write)], "n-cross-1"),
                &ToySigner,
                1_764_600_000,
            )
            .expect("票应当验得过"),
        );
        let err = api
            .call("caller", "plugin.call", body, &perms)
            .expect_err("被调方的 note:write 没覆盖");
        assert_eq!(
            err.code, "TICKET_NOT_COVERED",
            "拒因要指向被调方的资源，不是「调用方不能调插件」：{:?}",
            err.message
        );

        // 被调方没声明的要求 → fail-closed
        let unmapped = r#"{"id":"landc.target","method":"secret.read","params":{}}"#;
        let e2 = api
            .call("caller", "plugin.call", unmapped, &perms)
            .expect_err("未声明的方法，带票不能调");
        assert_eq!(e2.code, "TICKET_UNMAPPED");

        // 正对照：两张要求都覆盖 → 通
        api.set_caller(
            host_core::perm::Caller::from_ticket(
                &ticket_caps(&[("plugin", Action::Write), ("note", Action::Write)], "n-cross-2"),
                &ToySigner,
                1_764_600_000,
            )
            .expect("票应当验得过"),
        );
        api.call("caller", "plugin.call", body, &perms)
            .expect("两道要求都覆盖时应当通");
    }

    #[test]
    fn bad_ticket_is_rejected_before_it_is_used() {
        // 乱码票必须在构造时就失败，不能变成一个「有票但等于没票」的对象。
        assert!(
            host_core::perm::Caller::from_ticket("garbage", &ToySigner, 1_764_600_000).is_err(),
            "乱码票应当构造失败"
        );
    }
}
