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
}

impl PluginHandler {
    fn new(fn_invoke: PluginInvokeFn) -> Self {
        Self {
            fn_invoke,
            buf: Mutex::new(vec![0u8; 64 * 1024]),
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
    /// **调用方身份**（D141：票已清 —— 个人工作台只有本地系统身份）。
    /// 放一个 RwLock 是因为桌面宿主只在启动时设一次，但 `call` 在插件线程里读。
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
    /// D147：原 `requires`（票的被调方要求）随票清掉，句柄现在只带调用指针。
    pub fn register_plugin_handler(&self, plugin_id: &str, fn_invoke: PluginInvokeFn) {
        let handler = Arc::new(PluginHandler::new(fn_invoke));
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
        // D169：可选 timeoutMs 覆盖宿主默认 30s（长耗时 MCP 工具调用不能卡死在 30s）。
        let timeout = http_timeout_param(&params)?;
        // D170：读取策略。默认 full（整段读完）；`sse-jsonrpc-response` 在 SSE 流上
        // 读到 JSON-RPC 响应就停（服务器发完响应不关流时不必等到超时）。
        let read_mode = http_read_mode_param(&params)?;

        match op {
            "get" => {
                let req = self.http_agent.get(url);
                let req = match timeout { Some(t) => req.timeout(t), None => req };
                let resp = http_send(req.call(), "get")?;
                self.http_response_to_json(resp, read_mode)
            }
            "post" => {
                let body = params.get("body").and_then(|v| v.as_str()).unwrap_or("");
                let req = self.http_agent
                    .post(url)
                    .set("content-type", "application/json");
                let req = match timeout { Some(t) => req.timeout(t), None => req };
                let resp = http_send(req.send_string(body), "post")?;
                self.http_response_to_json(resp, read_mode)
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
                if let Some(t) = timeout {
                    req = req.timeout(t);
                }
                let sent = if let Some(b) = params.get("body").and_then(|v| v.as_str()) {
                    req.send_string(b)
                } else {
                    req.call()
                };
                let resp = http_send(sent, "request")?;
                self.http_response_to_json(resp, read_mode)
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 http 操作: {op}"))),
        }
    }

    /// HTTP 响应 → 宿主回给插件的 JSON（D166）。
    ///
    /// 除了 status/contentType/body，还回**小写名 → 值**的 `headers`：
    /// MCP 的 Streamable HTTP 用响应头 `mcp-session-id` 分配会话（没有它，客户端
    /// 连不上任何有会话的服务器）；只回 contentType 等于把协议的一半信息丢了。
    /// 键统一小写：HTTP 头名大小写不敏感，统一形状后插件不用猜大小写。
    fn http_response_to_json(&self, resp: ureq::Response, read_mode: &str) -> Result<Value, HostError> {
        let status = resp.status();
        let content_type = resp.header("content-type").unwrap_or("").to_string();
        let mut headers = serde_json::Map::new();
        for name in resp.headers_names() {
            if let Some(v) = resp.header(&name) {
                headers.insert(name.to_ascii_lowercase(), Value::String(v.to_string()));
            }
        }
        let text = if read_mode == HTTP_READ_MODE_SSE_JSONRPC_RESPONSE
            && content_type.to_ascii_lowercase().starts_with("text/event-stream")
        {
            // D170：流式应答——读到 JSON-RPC 响应那一帧就停，不等服务器关流。
            read_sse_until_jsonrpc_response(resp)?
        } else {
            resp.into_string()
                .map_err(|e| HostError::new("HTTP", format!("read body: {e}")))?
        };
        Ok(serde_json::json!({
            "status": status,
            "contentType": content_type,
            "headers": Value::Object(headers),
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

/// ureq 2 默认把 4xx/5xx 变成 `Err(Error::Status)`；但 HTTP 状态是正常响应（有状态码、
/// 头与响应体），只有传输层失败才是宿主错误。D168：MCP 客户端要靠 `status:404`
/// 识别「服务器遗忘了会话」，宿主必须把 404 原样交出去而不是变成字符串错误。
fn http_send(
    res: Result<ureq::Response, ureq::Error>,
    op: &str,
) -> Result<ureq::Response, HostError> {
    match res {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(_, r)) => Ok(r),
        Err(e) => Err(HostError::new("HTTP", format!("{op}: {e}"))),
    }
}

/// `http.*` 的单次请求超时上下限（毫秒）。默认 30s 在 `HostApi::new` 的 `http_agent` 上；
/// 插件传 `timeoutMs` 可覆盖它（D169：长耗时 MCP 工具调用，如 35s 的检索/生成）。
/// 不合法直接 `BAD_PARAMS`，不静默回落默认值 —— 调用方以为设了 10 分钟却 30 秒断掉，
/// 比当场报错更难查。
const HTTP_TIMEOUT_MIN_MS: u64 = 1_000;
const HTTP_TIMEOUT_MAX_MS: u64 = 600_000;

fn http_timeout_param(params: &Value) -> Result<Option<std::time::Duration>, HostError> {
    match params.get("timeoutMs") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let ms = v
                .as_u64()
                .ok_or_else(|| HostError::new("BAD_PARAMS", "timeoutMs 必须是整数（毫秒）"))?;
            if !(HTTP_TIMEOUT_MIN_MS..=HTTP_TIMEOUT_MAX_MS).contains(&ms) {
                return Err(HostError::new(
                    "BAD_PARAMS",
                    format!(
                        "timeoutMs 超出范围（{HTTP_TIMEOUT_MIN_MS}–{HTTP_TIMEOUT_MAX_MS} 毫秒）"
                    ),
                ));
            }
            Ok(Some(std::time::Duration::from_millis(ms)))
        }
    }
}

/// `http.*` 的读取策略（D170）。默认 `full` 整段读完；`sse-jsonrpc-response`
/// 用于流式应答：响应是 `text/event-stream` 时按 SSE 帧增量读，一旦某帧的 `data`
/// 是 JSON-RPC 响应（对象带 `result` 或 `error`）就停止读取并返回已读部分。
///
/// 为什么需要它：MCP 规范允许服务器在 POST 的 SSE 流上发完响应后继续保持连接
/// （例如继续推通知）。宿主原本 `into_string()` 会一直读到连接关闭或超时——
/// 已经拿到的响应被丢掉，客户端只看到超时错误。实测回环服务器 10ms 就发出了响应。
const HTTP_READ_MODE_FULL: &str = "full";
const HTTP_READ_MODE_SSE_JSONRPC_RESPONSE: &str = "sse-jsonrpc-response";
/// SSE 增量读的字节上限：只是防失控（正常 JSON-RPC 响应远小于它）。
const HTTP_SSE_MAX_BYTES: usize = 16 * 1024 * 1024;

fn http_read_mode_param(params: &Value) -> Result<&'static str, HostError> {
    match params.get("readMode") {
        None | Some(Value::Null) => Ok(HTTP_READ_MODE_FULL),
        Some(Value::String(s)) if s == HTTP_READ_MODE_FULL => Ok(HTTP_READ_MODE_FULL),
        Some(Value::String(s)) if s == HTTP_READ_MODE_SSE_JSONRPC_RESPONSE => {
            Ok(HTTP_READ_MODE_SSE_JSONRPC_RESPONSE)
        }
        Some(v) => Err(HostError::new(
            "BAD_PARAMS",
            format!("readMode 不支持：{v}（可选 full / sse-jsonrpc-response）"),
        )),
    }
}

/// 从 `text/event-stream` 响应体里增量读取，遇到第一个 JSON-RPC 响应帧就返回
/// （含该帧结尾空行的原文）；流 EOF 也没遇到就返回已读到的全部。见 D170。
fn read_sse_until_jsonrpc_response(resp: ureq::Response) -> Result<String, HostError> {
    use std::io::Read;
    let mut reader = resp.into_reader();
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut scanned = 0usize;
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| HostError::new("HTTP", format!("read body: {e}")))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > HTTP_SSE_MAX_BYTES {
            return Err(HostError::new(
                "HTTP",
                format!("SSE 响应超过 {HTTP_SSE_MAX_BYTES} 字节上限"),
            ));
        }
        while let Some(end) = find_sse_frame_end(&buf[scanned..]) {
            let frame_end = scanned + end;
            if sse_frame_is_jsonrpc_response(&buf[scanned..frame_end]) {
                // 只返回匹配帧为止的部分：同一块里多读到的后续事件不算进响应体
                return Ok(String::from_utf8_lossy(&buf[..frame_end]).into_owned());
            }
            scanned = frame_end;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// 在字节缓冲里找第一个完整 SSE 帧的结束位置（含结尾空行）。
/// 支持 `\n\n` 与 `\r\n\r\n` 两种空行写法。
fn find_sse_frame_end(b: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\n' && i + 1 < b.len() && b[i + 1] == b'\n' {
            return Some(i + 2);
        }
        if b[i] == b'\r'
            && i + 3 < b.len()
            && b[i + 1] == b'\n'
            && b[i + 2] == b'\r'
            && b[i + 3] == b'\n'
        {
            return Some(i + 4);
        }
        i += 1;
    }
    None
}

/// 该帧的 `data:` 拼起来是不是一个 JSON-RPC 响应（带 `result` 或 `error`）。
/// 通知（只有 `method`）不是响应，继续往后读。
fn sse_frame_is_jsonrpc_response(frame: &[u8]) -> bool {
    let text = String::from_utf8_lossy(frame);
    let mut data_lines: Vec<&str> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data_lines.is_empty() {
        return false;
    }
    let data = data_lines.join("\n");
    match serde_json::from_str::<Value>(&data) {
        Ok(Value::Object(obj)) => obj.contains_key("result") || obj.contains_key("error"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// D166：宿主 `http.request` 的响应必须带 `headers`（小写名），否则客户端拿不到
    /// `mcp-session-id`。用真实回环 HTTP 服务器走完整的 ureq 解析路径，而不是手搓
    /// 一个 `http_response_to_json` 的输入 —— 头名大小写/枚举 API 正是要验的部分。
    #[test]
    fn http_response_includes_headers_map_and_keeps_old_fields() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            let head_end = loop {
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p;
                }
                let n = s.read(&mut tmp).expect("read");
                if n == 0 {
                    break buf.len();
                }
                buf.extend_from_slice(&tmp[..n]);
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let len: usize = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while buf.len() < head_end + 4 + len {
                let n = s.read(&mut tmp).expect("read body");
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-abc-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).expect("write");
        });

        let host = HostApi::new(std::env::temp_dir());
        let out = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "POST",
                    "url": format!("http://127.0.0.1:{port}/mcp"),
                    "headers": { "Content-Type": "application/json" },
                    "body": "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}",
                }),
            )
            .expect("http_op 应成功");
        handle.join().unwrap();

        assert_eq!(out["status"], 200);
        assert!(
            out["contentType"].as_str().unwrap().contains("text/event-stream"),
            "{out}"
        );
        assert_eq!(out["headers"]["mcp-session-id"], "sess-abc-123", "响应头要回给插件且键为小写：{out}");
        assert_eq!(out["headers"]["content-type"], "text/event-stream");
        assert!(out["body"].as_str().unwrap().contains("event: message"));
    }

    /// D168：HTTP 4xx 必须作为正常响应回给插件（带 status/headers/body），
    /// 不能变成宿主字符串错误 —— 否则 MCP 客户端永远看不到 404、识别不了会话过期。
    #[test]
    fn http_non_2xx_is_returned_as_response_not_host_error() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let body = "{\"error\":\"Session not found\"}";
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nMcp-Session-Id: old-sess\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).expect("write");
        });

        let host = HostApi::new(std::env::temp_dir());
        let out = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "POST",
                    "url": format!("http://127.0.0.1:{port}/mcp"),
                    "headers": { "Content-Type": "application/json" },
                    "body": "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\"}",
                }),
            )
            .expect("404 是正常 HTTP 响应，宿主不该报错");
        handle.join().unwrap();

        assert_eq!(out["status"], 404);
        assert_eq!(out["headers"]["mcp-session-id"], "old-sess");
        assert!(
            out["body"].as_str().unwrap().contains("Session not found"),
            "响应体要原样带回：{out}"
        );
    }

    /// 一次性回环 HTTP 服务器：接受连接、读掉请求后睡 `sleep_ms` 再回 200 `{}`。
    fn slow_once(sleep_ms: u64) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
            let body = "{}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        });
        port
    }

    /// D169：`timeoutMs` 必须真正覆盖宿主默认 30s。
    /// 服务器睡 1.5s：timeoutMs=1000 必须超时报错，timeoutMs=5000 正常返回；
    /// 不传 timeoutMs 时仍走默认（300ms 的慢服务器能过）。
    #[test]
    fn http_timeout_ms_overrides_host_default_timeout() {
        let host = HostApi::new(std::env::temp_dir());

        // 1) 超时：1000ms 对 1500ms 的慢响应
        let port = slow_once(1500);
        let err = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "GET",
                    "url": format!("http://127.0.0.1:{port}/slow"),
                    "timeoutMs": 1000,
                }),
            )
            .expect_err("1000ms 超时对 1500ms 响应必须报错");
        assert_eq!(err.code, "HTTP", "{err:?}");
        {
            let m = err.message.to_lowercase();
            assert!(
                m.contains("timed out") || m.contains("timeout") || m.contains("10060"),
                "错误文案应体现超时：{}",
                err.message
            );
        }

        // 2) 放行：timeoutMs=5000 对 300ms 的响应
        let port = slow_once(300);
        let out = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "GET",
                    "url": format!("http://127.0.0.1:{port}/slow"),
                    "timeoutMs": 5000,
                }),
            )
            .expect("timeoutMs=5000 应能等到 300ms 的响应");
        assert_eq!(out["status"], 200, "{out}");

        // 3) 不传 timeoutMs：默认仍生效（300ms 响应正常）
        let port = slow_once(300);
        let out = host
            .http_op(
                "get",
                serde_json::json!({ "url": format!("http://127.0.0.1:{port}/slow") }),
            )
            .expect("默认超时应能过 300ms 响应");
        assert_eq!(out["status"], 200, "{out}");
    }

    /// D169：非法 timeoutMs（非整数 / 不在 1s–600s）必须当场报 BAD_PARAMS，
    /// 不能静默回落默认 30s。
    #[test]
    fn http_timeout_ms_rejects_out_of_range_and_non_integer() {
        let host = HostApi::new(std::env::temp_dir());
        for bad in [
            serde_json::json!(0),
            serde_json::json!(999),
            serde_json::json!(600_001),
            serde_json::json!(-1),
            serde_json::json!("5000"),
            serde_json::json!(1.5),
        ] {
            let err = host
                .http_op(
                    "request",
                    serde_json::json!({
                        "method": "GET",
                        "url": "http://127.0.0.1:1/never",
                        "timeoutMs": bad,
                    }),
                )
                .expect_err("非法 timeoutMs 必须拒绝");
            assert_eq!(err.code, "BAD_PARAMS", "timeoutMs={bad}: {err:?}");
        }
    }

    /// 回环 SSE 服务器：先回一帧 JSON-RPC 通知（只有 method，不是响应），再回响应帧，
    /// 最后再回一帧通知。`keep_open=true` 时不写 Content-Length、不停开连接
    /// （hold `hold_ms` 才关）—— 模拟「发完响应但保持 SSE 流打开」的服务器（D170 现场）。
    fn spawn_sse_server(keep_open: bool, hold_ms: u64) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let before = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"stage\":\"before\"}}\n\n";
            let resp = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n";
            let after = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"stage\":\"after\"}}\n\n";
            let body = format!("{before}{resp}{after}");
            if keep_open {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-stop-1\r\n\r\n";
                let _ = s.write_all(head.as_bytes());
                for part in [before, resp, after] {
                    let _ = s.write_all(part.as_bytes());
                    let _ = s.flush();
                }
                std::thread::sleep(std::time::Duration::from_millis(hold_ms));
            } else {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-stop-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
                let _ = s.flush();
                // Windows：写完立刻 drop 会发 RST，客户端可能读不到尾部；稍等再正常关闭
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        });
        port
    }

    /// D170：`readMode: "sse-jsonrpc-response"` 必须读到 JSON-RPC 响应帧就停，
    /// 服务器保持 SSE 流打开也不能等到超时（把已经拿到的结果丢掉）。
    #[test]
    fn http_read_mode_stops_sse_stream_after_jsonrpc_response() {
        let host = HostApi::new(std::env::temp_dir());

        // 1) 正例：服务器发完响应不关流（hold 5s）；timeoutMs=3000，readMode 下必须立即成功
        let port = spawn_sse_server(true, 5000);
        let t0 = std::time::Instant::now();
        let out = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "POST",
                    "url": format!("http://127.0.0.1:{port}/mcp"),
                    "headers": { "Content-Type": "application/json" },
                    "body": "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}",
                    "timeoutMs": 3000,
                    "readMode": "sse-jsonrpc-response",
                }),
            )
            .expect("有 readMode 时不该等服务器关流");
        let elapsed = t0.elapsed();
        assert_eq!(out["status"], 200, "{out}");
        assert_eq!(out["headers"]["mcp-session-id"], "sess-stop-1", "{out}");
        let body = out["body"].as_str().unwrap();
        assert!(body.contains("\"result\""), "响应帧必须带回：{body}");
        assert!(
            body.contains("\"stage\":\"before\""),
            "响应之前的通知帧应当保留在已读内容里：{body}"
        );
        assert!(
            !body.contains("\"stage\":\"after\""),
            "匹配帧之后的事件不该混进响应体：{body}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(2000),
            "应当读完响应帧就返回，实际用了 {elapsed:?}"
        );

        // 2) 负对照：同一服务器、不带 readMode → 会一直等流关闭，在 timeoutMs=800 超时
        let port = spawn_sse_server(true, 5000);
        let err = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "POST",
                    "url": format!("http://127.0.0.1:{port}/mcp"),
                    "body": "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}",
                    "timeoutMs": 1000,
                }),
            )
            .expect_err("不带 readMode 会等流关闭，应当超时");
        assert_eq!(err.code, "HTTP", "{err:?}");
    }

    /// D170：`readMode` 只认两个值；`full`（默认）对正常关闭的 SSE 响应仍返回完整
    /// 响应体（不能把旧行为改坏）。
    #[test]
    fn http_read_mode_rejects_unknown_and_full_keeps_whole_sse_body() {
        let host = HostApi::new(std::env::temp_dir());
        for bad in [serde_json::json!("chunked"), serde_json::json!(1)] {
            let err = host
                .http_op(
                    "request",
                    serde_json::json!({
                        "method": "GET",
                        "url": "http://127.0.0.1:1/never",
                        "readMode": bad,
                    }),
                )
                .expect_err("未知 readMode 必须拒绝");
            assert_eq!(err.code, "BAD_PARAMS", "readMode={bad}: {err:?}");
        }

        let port = spawn_sse_server(false, 0);
        let out = host
            .http_op(
                "request",
                serde_json::json!({
                    "method": "POST",
                    "url": format!("http://127.0.0.1:{port}/mcp"),
                    "body": "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}",
                    "readMode": "full",
                }),
            )
            .expect("完整读取应成功");
        let body = out["body"].as_str().unwrap();
        assert!(body.contains("\"result\""), "{body}");
        assert!(
            body.contains("\"stage\":\"after\""),
            "full 应回完整响应体（含响应之后的事件）：{body}"
        );
    }
}

