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
use std::path::{Path, PathBuf};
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

/// host_call_fn C 函数签名（ABI v3）
pub type HostCallFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    method: *const c_char,
    params: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize;

/// 宿主资源代管器：所有插件的资源访问都从这里走
pub struct HostApi {
    app_data_dir: PathBuf,
    /// 每个插件一个 SQLite 连接（plugin.db 在插件数据目录下）
    /// Arc<Mutex<Connection>> 让并发查询不阻塞 HashMap 锁
    db_conns: Mutex<HashMap<String, Arc<Mutex<Connection>>>>,
    /// HTTP 客户端（ureq，Send+Sync，无内部状态）
    http_agent: ureq::Agent,
    /// KV 存储：每个插件一个 JSON 文件，内存缓存
    kv_cache: Mutex<HashMap<String, Value>>,
    /// 审计日志路径
    audit_log_path: PathBuf,
    /// 跨插件调用路由表：plugin_id → PluginHandler（含 fn_invoke 函数指针 + 独立 buffer）
    /// PluginManager 加载插件时 register_plugin_handler 注册，卸载时 unregister_plugin_handler 注销
    plugin_handlers: Mutex<HashMap<String, Arc<PluginHandler>>>,
    /// UI 扩展点注册表：插件通过 host_call("ui.<component>.<action>") 注册的常驻 UI 元素
    /// 前端通过 host_shell_get_ui_state polling 拉取 snapshot
    ui_registry: Arc<Mutex<UiRegistry>>,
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
            kv_cache: Mutex::new(HashMap::new()),
            audit_log_path: audit_log,
            plugin_handlers: Mutex::new(HashMap::new()),
            ui_registry: Arc::new(Mutex::new(UiRegistry::new())),
        }
    }

    /// 暴露 ui_registry 给 PluginManager 用于 deactivate 清理 + 前端 polling
    pub fn ui_registry(&self) -> Arc<Mutex<UiRegistry>> {
        self.ui_registry.clone()
    }

    /// 注册跨插件调用句柄（PluginManager.ensure_loaded 成功后调）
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
        let (ns, op) = parse_method(method)?;
        if !perms.allows(ns, op) {
            self.audit(plugin_id, method, params, "DENIED");
            return Err(HostError::new(
                "PERMISSION_DENIED",
                format!("插件未授权 {ns}.{op}"),
            ));
        }
        self.audit(plugin_id, method, params, "ALLOWED");
        let params_val: Value = serde_json::from_str(params).unwrap_or(Value::Null);
        match ns {
            "db" => self.db_op(plugin_id, op, params_val),
            "fs" => self.fs_op(plugin_id, op, params_val),
            "http" => self.http_op(op, params_val, perms),
            "clipboard" => self.clipboard_op(op, params_val),
            "notify" => self.notify_op(params_val),
            "kv" => self.kv_op(plugin_id, op, params_val),
            "plugin" => self.plugin_op(plugin_id, op, params_val, perms),
            "ui" => self.ui_op(plugin_id, op, params_val, perms),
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
    fn resolve_fs_path(&self, plugin_id: &str, rel: &str) -> Result<PathBuf, HostError> {
        let data_dir = self.app_data_dir.join("plugin-data").join(plugin_id);
        let _ = std::fs::create_dir_all(&data_dir);
        if rel.contains("..") {
            return Err(HostError::new("PATH_FORBIDDEN", "路径不得包含 .."));
        }
        let abs = data_dir.join(rel);
        // canonicalize data_dir 防符号链接逃逸
        let canon_data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.clone());
        let canon_abs = abs.canonicalize().unwrap_or_else(|_| abs.clone());
        if !canon_abs.starts_with(&canon_data) {
            return Err(HostError::new("PATH_FORBIDDEN", "path 超出插件数据目录"));
        }
        Ok(abs)
    }

    fn fs_op(&self, plugin_id: &str, op: &str, params: Value) -> Result<Value, HostError> {
        match op {
            "read" => {
                let rel = params.get("path").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 path"))?;
                let abs = self.resolve_fs_path(plugin_id, rel)?;
                let text = std::fs::read_to_string(&abs)
                    .map_err(|e| HostError::new("IO", format!("read: {e}")))?;
                Ok(serde_json::json!({ "text": text, "size": text.len() }))
            }
            "write" => {
                let rel = params.get("path").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 path"))?;
                let text = params.get("text").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 text"))?;
                let abs = self.resolve_fs_path(plugin_id, rel)?;
                if let Some(p) = abs.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                std::fs::write(&abs, text)
                    .map_err(|e| HostError::new("IO", format!("write: {e}")))?;
                Ok(serde_json::json!({ "written": true, "size": text.len() }))
            }
            "list" => {
                let rel = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let abs = self.resolve_fs_path(plugin_id, rel)?;
                let mut entries = Vec::new();
                if abs.is_dir() {
                    for e in std::fs::read_dir(&abs)
                        .map_err(|e| HostError::new("IO", format!("list: {e}")))?
                    {
                        let e = e.map_err(|e| HostError::new("IO", format!("entry: {e}")))?;
                        let meta = e.metadata().ok();
                        entries.push(serde_json::json!({
                            "name": e.file_name().to_string_lossy(),
                            "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                            "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                            "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                        }));
                    }
                }
                Ok(serde_json::json!({ "entries": entries }))
            }
            "stat" => {
                let rel = params.get("path").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 path"))?;
                let abs = self.resolve_fs_path(plugin_id, rel)?;
                let meta = std::fs::metadata(&abs);
                Ok(serde_json::json!({
                    "exists": meta.is_ok(),
                    "isFile": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
                    "isDir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 fs 操作: {op}"))),
        }
    }

    // ---------- HTTP ----------
    fn http_op(&self, op: &str, params: Value, perms: &Permissions) -> Result<Value, HostError> {
        let url = params.get("url").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 url"))?;
        // 二次校验：白名单匹配（allows 已判过 op，但 http 需要 url 维度）
        if !perms.http.iter().any(|p| p == "*" || match_glob(p, url)) {
            return Err(HostError::new("URL_NOT_ALLOWED", format!("url 不在白名单: {url}")));
        }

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

    // ---------- KV ----------
    fn kv_op(&self, plugin_id: &str, op: &str, params: Value) -> Result<Value, HostError> {
        let key = params.get("key").and_then(|v| v.as_str())
            .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 key"))?;
        let kv_path = self.app_data_dir.join("plugin-data").join(plugin_id).join("kv.json");

        match op {
            "get" => {
                let mut cache = self.kv_cache.lock().unwrap();
                if !cache.contains_key(plugin_id) {
                    let val: Value = std::fs::read_to_string(&kv_path)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or(Value::Object(Default::default()));
                    cache.insert(plugin_id.to_string(), val);
                }
                let val = cache.get(plugin_id).unwrap().get(key).cloned().unwrap_or(Value::Null);
                Ok(serde_json::json!({ "value": val }))
            }
            "set" => {
                let value = params.get("value").cloned().unwrap_or(Value::Null);
                let mut cache = self.kv_cache.lock().unwrap();
                let entry = cache.entry(plugin_id.to_string())
                    .or_insert_with(|| Value::Object(Default::default()));
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert(key.to_string(), value);
                } else {
                    *entry = serde_json::json!({ key: value });
                }
                let snapshot = entry.clone();
                drop(cache);
                if let Some(p) = kv_path.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                std::fs::write(&kv_path, serde_json::to_string_pretty(&snapshot).unwrap_or_default())
                    .map_err(|e| HostError::new("IO", format!("kv save: {e}")))?;
                Ok(serde_json::json!({ "set": true }))
            }
            "delete" => {
                let mut cache = self.kv_cache.lock().unwrap();
                let removed = cache.entry(plugin_id.to_string())
                    .or_insert_with(|| Value::Object(Default::default()))
                    .as_object_mut()
                    .and_then(|o| o.remove(key));
                if let Some(entry) = cache.get(plugin_id) {
                    let snapshot = entry.clone();
                    drop(cache);
                    let _ = std::fs::write(&kv_path, serde_json::to_string_pretty(&snapshot).unwrap_or_default());
                }
                Ok(serde_json::json!({ "deleted": removed.is_some() }))
            }
            _ => Err(HostError::new("UNKNOWN_OP", format!("未知 kv 操作: {op}"))),
        }
    }

    // ---------- Plugin（跨插件调用）----------
    /// host_call("plugin.call", {id:"landc.crypto", method:"hash", params:{...}})
    /// perms.plugin: ["landc.crypto"] 校验调用方有权调目标插件
    fn plugin_op(&self, caller_id: &str, op: &str, params: Value, perms: &Permissions) -> Result<Value, HostError> {
        match op {
            "call" => {
                let target_id = params.get("id").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 id（目标插件 id）"))?;
                let method = params.get("method").and_then(|v| v.as_str())
                    .ok_or_else(|| HostError::new("BAD_PARAMS", "缺 method"))?;
                let inner_params = params.get("params").cloned().unwrap_or(Value::Null);

                eprintln!("[plugin_op] caller={caller_id} target={target_id} method={method}");

                // 二次权限校验：allows("plugin", "call") 已过，但要校验 target_id 是否在白名单
                if !perms.plugin.iter().any(|p| p == "*" || p == target_id) {
                    self.audit(caller_id, &format!("plugin.call→{}", target_id), &params.to_string(), "DENIED");
                    return Err(HostError::new(
                        "PERMISSION_DENIED",
                        format!("插件 {caller_id} 未声明可调用 {target_id}（permissions.plugin 缺少 {target_id:?}）"),
                    ));
                }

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
    fn ui_op(
        &self,
        plugin_id: &str,
        op: &str,
        params: Value,
        perms: &Permissions,
    ) -> Result<Value, HostError> {
        // 解析二级 op：op = "statusBar.create" → (component="statusBar", action="create")
        let (component, action) = match op.split_once('.') {
            Some((c, a)) => (c, a),
            None => return Err(HostError::new("BAD_OP", format!("ui op 缺二级分割: {op}"))),
        };
        // 组件级校验：`ui: ["statusBar"]` 不许注册 panel。
        // 只靠 allows("ui", op) 判不出来 —— 那条只看列表非空。
        if !perms.allows_ui_component(component) {
            self.audit(plugin_id, &format!("ui.{component}.{action}"), &params.to_string(), "DENIED");
            return Err(HostError::new(
                "PERMISSION_DENIED",
                format!("插件未授权 ui 组件 {component}（permissions.ui = {:?}）", perms.ui),
            ));
        }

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

fn parse_method(method: &str) -> Result<(&str, &str), HostError> {
    let dot = method.find('.').ok_or_else(|| {
        HostError::new("BAD_METHOD", format!("method 缺 . 分隔: {method}"))
    })?;
    Ok((&method[..dot], &method[dot + 1..]))
}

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

/// 简单 glob：支持 * 通配符
/// "*.github.com" 匹配 "api.github.com"
/// "*" 匹配任意
fn match_glob(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if pattern == value {
        return true;
    }
    if pattern.starts_with("*.") {
        let suffix = &pattern[1..];
        return value.ends_with(suffix) && value.len() > suffix.len();
    }
    false
}

fn ts() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{ms}")
}
