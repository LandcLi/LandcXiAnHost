//! 剪贴板历史插件核心：ABI v3，所有资源能力从宿主 host_call 拿。
//!
//! 后台线程 500ms 轮询 clipboard.read → hash 去重 → db.exec 插入 → 淘汰超额
//! invoke 路由：history.list/search/pin/unpin/delete/clear/copyBack/start/stop/count
//!              config.get/set（代理到 host_call kv）
//!
//! 零重依赖：不 link rusqlite/arboard，所有 DB/Clipboard/KV 访问走 host_call。

use std::collections::hash_map::DefaultHasher;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::hash::{Hash, Hasher};
use std::os::raw::c_ulong;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

/// host_call_fn C 函数签名（与宿主 host_api::HostCallFn 一致）
pub type HostCallFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    *mut c_char,
    usize,
) -> usize;

thread_local! {
    /// invoke 调用时主线程的运行时状态（后台线程不用这个，直接读 static）
    static STATE: std::cell::RefCell<Option<State>> = std::cell::RefCell::new(None);
}

struct State {
    data_dir: String,
    config: serde_json::Value,
}

/// ABI v3 宿主上下文（unsafe 多线程读，但只在 init 一次性写）
static mut HOST_CTX: *mut c_void = std::ptr::null_mut();
static mut HOST_CALL: Option<HostCallFn> = None;
static mut HOST_CALL_ADDR: c_ulong = 0;

/// 后台监听线程控制
static RUNNING: AtomicBool = AtomicBool::new(false);
static MONITOR_HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

unsafe fn cstr<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() { "" } else { CStr::from_ptr(ptr).to_str().unwrap_or("") }
}

fn envelope_ok(data: serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "data": data }).to_string()
}

fn envelope_err(code: &str, message: &str) -> String {
    serde_json::json!({ "ok": false, "error": { "code": code, "message": message } }).to_string()
}

/// 包装 host_call：缓冲区模式两段式调用
/// 返回 Ok(json_string) / Err(message_string)
fn host_call(method: &str, params: &str) -> Result<String, String> {
    let (ctx, call) = unsafe {
        let ctx = HOST_CTX;
        let f = HOST_CALL;
        (ctx, f)
    };
    if call.is_none() || ctx.is_null() {
        return Err("host_call 未初始化（ABI v2 加载？）".into());
    }
    let f = call.unwrap();
    let cm = CString::new(method).map_err(|_| "method 含 NUL".to_string())?;
    let cp = CString::new(params).map_err(|_| "params 含 NUL".to_string())?;

    let needed = unsafe { f(ctx, cm.as_ptr(), cp.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return Err("host_call 返回 0".into());
    }
    let mut buf = vec![0u8; needed];
    let written = unsafe { f(ctx, cm.as_ptr(), cp.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if written > buf.len() {
        return Err(format!("host_call 缓冲区不足（需 {written}）"));
    }
    let end = if written > 0 && buf[written - 1] == 0 { written - 1 } else { written };
    Ok(std::str::from_utf8(&buf[..end]).unwrap_or("").to_string())
}

/// 调 host_call 并解析 InvokeEnvelope
/// 失败时返回 error 信封；成功时返回 data Value
fn host_call_data(method: &str, params: &str) -> Result<serde_json::Value, String> {
    let raw = host_call(method, params)?;
    let env: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("解析 host_call 响应失败: {e} (raw: {})", &raw[..raw.len().min(200)]))?;
    let ok = env.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        let err_msg = env.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()).unwrap_or("unknown");
        return Err(err_msg.to_string());
    }
    Ok(env.get("data").cloned().unwrap_or(serde_json::Value::Null))
}

// ---------- 后台监听线程 ----------

fn monitor_loop() {
    // 启动时先读一次当前剪贴板内容作为基线 hash，避免把"已存在"的内容当新条目录入
    let mut last_hash: u64 = match host_call_data("clipboard.read", "{}") {
        Ok(d) => {
            let text = d.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !text.trim().is_empty() {
                let hash = hash_text(&text);
                eprintln!("[clipboard-history] 监听启动，当前剪贴板已有内容，hash={hash}，跳过初始录入");
                hash
            } else {
                eprintln!("[clipboard-history] 监听启动，当前剪贴板为空");
                0
            }
        }
        Err(e) => {
            eprintln!("[clipboard-history] 监听启动，初始读剪贴板失败: {e}（沙箱/无焦点环境常见，继续监听）");
            0
        }
    };
    let thread_id = std::thread::current().id();
    eprintln!("[clipboard-history] monitor thread 启动 thread_id={thread_id:?}");

    let mut iter: u64 = 0;
    while RUNNING.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if !RUNNING.load(Ordering::SeqCst) { break; }
        iter += 1;

        // 1. 读剪贴板
        let text = match host_call_data("clipboard.read", "{}") {
            Ok(d) => d.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            Err(_) => continue, // 沙箱/无焦点环境读失败，跳过本轮
        };
        if text.trim().is_empty() { continue; }

        // 2. 计算哈希（去重）
        let h = hash_text(&text);
        if h == last_hash { continue; }

        eprintln!("[clipboard-history] iter={iter} thread={thread_id:?} hash 变化 last={last_hash} -> new={h} text_len={}", text.len());

        // 3. 插入前先查一次 db：同 hash 的记录存在就 UPDATE created_at（让旧记录上浮到最新），不存在才 INSERT
        let check_params = serde_json::json!({ "sql": "SELECT id FROM history WHERE hash = ? LIMIT 1", "args": [h.to_string()] }).to_string();
        match host_call_data("db.query", &check_params) {
            Ok(d) => {
                let rows = d.get("rows").and_then(|r| r.as_array()).map(|a| a.len()).unwrap_or(0);
                eprintln!("[clipboard-history] iter={iter} db.query 返回 rows={rows}");
                if rows > 0 {
                    // 已存在：UPDATE created_at = now，让旧记录浮回最前面
                    let now_upd = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let upd_params = serde_json::json!({
                        "sql": "UPDATE history SET created_at = ? WHERE hash = ?",
                        "args": [now_upd, h.to_string()]
                    }).to_string();
                    match host_call_data("db.exec", &upd_params) {
                        Ok(du) => {
                            let aff = du.get("affected").and_then(|v| v.as_i64()).unwrap_or(0);
                            eprintln!("[clipboard-history] iter={iter} UPDATE 上浮 affected={aff} now={now_upd}");
                        }
                        Err(e) => {
                            eprintln!("[clipboard-history] iter={iter} UPDATE 上浮失败: {e}");
                        }
                    }
                    last_hash = h;
                    continue;
                }
            }
            Err(e) => {
                eprintln!("[clipboard-history] iter={iter} db.query 失败: {e}，跳过本轮 INSERT");
                continue;
            }
        }

        // 4. 通过去重校验，更新 last_hash
        last_hash = h;

        // 5. 类型识别
        let ct = classify(&text);

        // 6. INSERT OR IGNORE：db 层 UNIQUE(hash) 兜底
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let ins_params = serde_json::json!({
            "sql": "INSERT OR IGNORE INTO history (content, content_type, hash, created_at, pinned) VALUES (?, ?, ?, ?, 0)",
            "args": [text, ct, h.to_string(), now]
        }).to_string();
        match host_call_data("db.exec", &ins_params) {
            Ok(d) => {
                let affected = d.get("affected").and_then(|v| v.as_i64()).unwrap_or(0);
                eprintln!("[clipboard-history] iter={iter} INSERT OR IGNORE affected={affected}");
                // affected=0 说明 db 层 UNIQUE 挡住了重复：上浮 created_at
                if affected == 0 {
                    let upd_params = serde_json::json!({
                        "sql": "UPDATE history SET created_at = ? WHERE hash = ?",
                        "args": [now, h.to_string()]
                    }).to_string();
                    let _ = host_call_data("db.exec", &upd_params);
                    eprintln!("[clipboard-history] iter={iter} INSERT 被 UNIQUE 挡住，改走 UPDATE 上浮");
                } else {
                    // 新增条目成功，更新宿主状态栏项文本
                    update_status_bar_count();
                }
            }
            Err(e) => {
                eprintln!("[clipboard-history] iter={iter} INSERT 失败: {e}");
            }
        }

        // 7. 淘汰超额（保留 max_keep 条非置顶最新）
        let max_keep = get_max_keep();
        if max_keep > 0 {
            let evict_sql = "DELETE FROM history WHERE pinned = 0 AND id NOT IN (SELECT id FROM history WHERE pinned = 0 ORDER BY id DESC LIMIT ?)";
            let evict_params = serde_json::json!({ "sql": evict_sql, "args": [max_keep] }).to_string();
            let _ = host_call("db.exec", &evict_params);
        }
    }
    eprintln!("[clipboard-history] monitor thread 退出 thread_id={thread_id:?}");
}

/// 计算文本的哈希（用 DefaultHasher 即可，不需要加密强度）
fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// 从 host_call kv 读 maxKeep 配置，默认 500
fn get_max_keep() -> i64 {
    match host_call_data("kv.get", r#"{"key":"maxKeep"}"#) {
        Ok(d) => d.get("value").and_then(|v| v.as_i64()).filter(|&n| n > 0).unwrap_or(500),
        Err(_) => 500,
    }
}

/// 类型识别：link / code / text
fn classify(text: &str) -> &'static str {
    let trimmed = text.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with("ftp://") {
        return "link";
    }
    // 代码特征：含多种代码标记
    let code_markers = ["function ", "fn ", "def ", "class ", "import ", "pub ", "void ", "int main", "const ", "let ", "var ", "->", "==", "&&", "||"];
    let count = code_markers.iter().filter(|m| text.contains(*m)).count();
    let has_braces = text.contains('{') && text.contains('}');
    let has_semicolons = text.matches(';').count() >= 2;
    if count >= 2 || (has_braces && (has_semicolons || count >= 1)) {
        return "code";
    }
    "text"
}

// ---------- UI 扩展点：状态栏 ----------

/// 在宿主状态栏左侧注册一个常驻项「剪贴板: N 条」
/// 点击时宿主路由调 plugin_invoke("statusBarClick", {})
const SB_ITEM_ID: &str = "item-count";

fn register_status_bar() {
    let count = fetch_history_count();
    let text = format!("$(clipboard) 剪贴板: {} 条", count);
    let params = serde_json::json!({
        "id": SB_ITEM_ID,
        "alignment": "left",
        "priority": 10,
        "text": text,
        "tooltip": "点击查看剪贴板历史（landc.clipboard-history）",
        "command": "statusBarClick",
        "color": "default",
        "visible": true
    }).to_string();
    match host_call("ui.statusBar.create", &params) {
        Ok(_) => eprintln!("[clipboard-history] 状态栏项已注册：{SB_ITEM_ID}"),
        Err(e) => eprintln!("[clipboard-history] 注册状态栏失败: {e}"),
    }
}

/// 后台监听到新条目时调，更新状态栏文本
fn update_status_bar_count() {
    let count = fetch_history_count();
    let text = format!("$(clipboard) 剪贴板: {} 条", count);
    let params = serde_json::json!({
        "id": SB_ITEM_ID,
        "text": text
    }).to_string();
    let _ = host_call("ui.statusBar.update", &params);
}

/// 查 history 表行数
fn fetch_history_count() -> i64 {
    let req = serde_json::json!({ "sql": "SELECT COUNT(*) as n FROM history", "args": [] }).to_string();
    match host_call_data("db.query", &req) {
        Ok(d) => d.get("rows").and_then(|r| r.get(0))
            .and_then(|row| row.get("n"))
            .and_then(|n| n.as_i64())
            .unwrap_or(0),
        Err(_) => 0,
    }
}

// ---------- 自动建表 ----------

fn ensure_schema() -> Result<(), String> {
    // 0. 清理上次升级失败的残留 history_new（幂等）
    let _ = host_call_data("db.exec", &serde_json::json!({ "sql": "DROP TABLE IF EXISTS history_new", "args": [] }).to_string());

    // 1. 基础表 + 索引（首次启动建表）
    let sqls = [
        "CREATE TABLE IF NOT EXISTS history (id INTEGER PRIMARY KEY AUTOINCREMENT, content TEXT NOT NULL, content_type TEXT NOT NULL, hash TEXT NOT NULL, created_at INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0)",
        "CREATE INDEX IF NOT EXISTS idx_hist_created ON history(created_at DESC)",
        "CREATE INDEX IF NOT EXISTS idx_hist_hash ON history(hash)",
    ];
    for sql in sqls {
        let params = serde_json::json!({ "sql": sql, "args": [] }).to_string();
        let _ = host_call_data("db.exec", &params).map_err(|e| format!("建表失败 [{sql}]: {e}"))?;
    }

    // 2. dedup：清理重复 hash 记录（保留每个 hash 最新最大 id）
    let dedup_sql = "DELETE FROM history WHERE id NOT IN (SELECT MAX(id) FROM history GROUP BY hash)";
    let dedup_result = host_call_data("db.exec", &serde_json::json!({ "sql": dedup_sql, "args": [] }).to_string());
    if let Ok(d) = &dedup_result {
        let affected = d.get("affected").and_then(|v| v.as_i64()).unwrap_or(0);
        if affected > 0 {
            eprintln!("[clipboard-history] schema 升级：清理 {affected} 条重复 hash 记录");
        }
    }

    // 3. 检查是否已有 UNIQUE 约束，没有就重建表加约束
    let check_unique = "SELECT sql FROM sqlite_master WHERE type='table' AND name='history'";
    let need_migrate = match host_call_data("db.query", &serde_json::json!({ "sql": check_unique, "args": [] }).to_string()) {
        Ok(d) => {
            let rows = d.get("rows").and_then(|r| r.as_array()).cloned().unwrap_or_default();
            if rows.is_empty() {
                false
            } else {
                let sql_text = rows[0].get("sql").and_then(|v| v.as_str()).unwrap_or("");
                !sql_text.to_uppercase().contains("UNIQUE")
            }
        }
        Err(_) => false,
    };

    if need_migrate {
        eprintln!("[clipboard-history] schema 升级：为 hash 列加 UNIQUE 约束（重建表）");
        // 用事务确保原子性：失败回滚不留残骸
        let migrate_sqls = [
            "BEGIN",
            "CREATE TABLE history_new (id INTEGER PRIMARY KEY AUTOINCREMENT, content TEXT NOT NULL, content_type TEXT NOT NULL, hash TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0)",
            "INSERT OR IGNORE INTO history_new (id, content, content_type, hash, created_at, pinned) SELECT MIN(id), content, content_type, hash, MAX(created_at), MAX(pinned) FROM history GROUP BY hash",
            "DROP TABLE history",
            "ALTER TABLE history_new RENAME TO history",
            "CREATE INDEX IF NOT EXISTS idx_hist_created ON history(created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_hist_hash ON history(hash)",
            "COMMIT",
        ];
        let mut failed = false;
        let mut err_msg = String::new();
        for sql in migrate_sqls {
            let params = serde_json::json!({ "sql": sql, "args": [] }).to_string();
            if let Err(e) = host_call_data("db.exec", &params) {
                eprintln!("[clipboard-history] schema 升级失败 [{sql}]: {e}，回滚");
                err_msg = format!("schema 升级失败: {e}");
                failed = true;
                break;
            }
        }
        if failed {
            let _ = host_call_data("db.exec", &serde_json::json!({ "sql": "ROLLBACK", "args": [] }).to_string());
            let _ = host_call_data("db.exec", &serde_json::json!({ "sql": "DROP TABLE IF EXISTS history_new", "args": [] }).to_string());
            return Err(err_msg);
        }
        eprintln!("[clipboard-history] schema 升级完成：hash 列已加 UNIQUE 约束");
    }

    Ok(())
}

// ---------- invoke 路由 ----------

fn route(method: &str, params: &str) -> String {
    let params: serde_json::Value = serde_json::from_str(params).unwrap_or(serde_json::Value::Null);

    match method {
        "hostInfo" => {
            let (data_dir, config) = STATE.with(|s| match s.borrow().as_ref() {
                Some(st) => (st.data_dir.clone(), st.config.clone()),
                None => (String::new(), serde_json::Value::Null),
            });
            envelope_ok(serde_json::json!({
                "plugin": "clipboard-history",
                "version": env!("CARGO_PKG_VERSION"),
                "abi": 3,
                "hostCallReady": unsafe { HOST_CALL_ADDR != 0 },
                "monitorRunning": RUNNING.load(Ordering::SeqCst),
                "dataDir": data_dir,
                "config": config,
            }))
        }

        "history.start" => {
            if RUNNING.swap(true, Ordering::SeqCst) {
                return envelope_err("ALREADY_RUNNING", "监听已在运行");
            }
            spawn_monitor();
            envelope_ok(serde_json::json!({ "running": true }))
        }

        "history.stop" => {
            RUNNING.store(false, Ordering::SeqCst);
            // 不强 join（让线程自然退出下一轮循环）
            envelope_ok(serde_json::json!({ "running": false }))
        }

        "history.list" => {
            let limit = params.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
            let offset = params.get("offset").and_then(|v| v.as_i64()).unwrap_or(0);
            let type_filter = params.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let pinned_only = params.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
            // 动态拼 SQL：按 created_at DESC 排序，让旧记录被重新复制时 UPDATE created_at 后能上浮
            let sql = if pinned_only {
                "SELECT id, content, content_type, created_at, pinned FROM history WHERE pinned = 1 ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?"
            } else if type_filter.is_empty() {
                "SELECT id, content, content_type, created_at, pinned FROM history ORDER BY pinned DESC, created_at DESC, id DESC LIMIT ? OFFSET ?"
            } else {
                "SELECT id, content, content_type, created_at, pinned FROM history WHERE content_type = ? ORDER BY pinned DESC, created_at DESC, id DESC LIMIT ? OFFSET ?"
            };
            let args: Vec<serde_json::Value> = if pinned_only {
                vec![limit.into(), offset.into()]
            } else if type_filter.is_empty() {
                vec![limit.into(), offset.into()]
            } else {
                vec![type_filter.into(), limit.into(), offset.into()]
            };
            let req = serde_json::json!({ "sql": sql, "args": args }).to_string();
            match host_call_data("db.query", &req) {
                Ok(d) => envelope_ok(d),
                Err(e) => envelope_err("DB_QUERY", &format!("查询失败: {e}")),
            }
        }

        "history.search" => {
            let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = params.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
            let pattern = format!("%{query}%");
            let sql = "SELECT id, content, content_type, created_at, pinned FROM history WHERE content LIKE ? ORDER BY pinned DESC, created_at DESC, id DESC LIMIT ?";
            let req = serde_json::json!({ "sql": sql, "args": [pattern, limit] }).to_string();
            match host_call_data("db.query", &req) {
                Ok(d) => envelope_ok(d),
                Err(e) => envelope_err("DB_QUERY", &format!("搜索失败: {e}")),
            }
        }

        "history.pin" => {
            let id = params.get("id").and_then(|v| v.as_i64());
            match id {
                Some(id) => {
                    let req = serde_json::json!({ "sql": "UPDATE history SET pinned = 1 WHERE id = ?", "args": [id] }).to_string();
                    match host_call_data("db.exec", &req) {
                        Ok(d) => envelope_ok(d),
                        Err(e) => envelope_err("DB_EXEC", &format!("置顶失败: {e}")),
                    }
                }
                None => envelope_err("BAD_PARAMS", "缺 id"),
            }
        }

        "history.unpin" => {
            let id = params.get("id").and_then(|v| v.as_i64());
            match id {
                Some(id) => {
                    let req = serde_json::json!({ "sql": "UPDATE history SET pinned = 0 WHERE id = ?", "args": [id] }).to_string();
                    match host_call_data("db.exec", &req) {
                        Ok(d) => envelope_ok(d),
                        Err(e) => envelope_err("DB_EXEC", &format!("取消置顶失败: {e}")),
                    }
                }
                None => envelope_err("BAD_PARAMS", "缺 id"),
            }
        }

        "history.delete" => {
            let id = params.get("id").and_then(|v| v.as_i64());
            match id {
                Some(id) => {
                    let req = serde_json::json!({ "sql": "DELETE FROM history WHERE id = ?", "args": [id] }).to_string();
                    match host_call_data("db.exec", &req) {
                        Ok(d) => envelope_ok(d),
                        Err(e) => envelope_err("DB_EXEC", &format!("删除失败: {e}")),
                    }
                }
                None => envelope_err("BAD_PARAMS", "缺 id"),
            }
        }

        "history.clear" => {
            // 只清非置顶
            let req = serde_json::json!({ "sql": "DELETE FROM history WHERE pinned = 0", "args": [] }).to_string();
            match host_call_data("db.exec", &req) {
                Ok(d) => envelope_ok(d),
                Err(e) => envelope_err("DB_EXEC", &format!("清空失败: {e}")),
            }
        }

        "history.copyBack" => {
            let id = params.get("id").and_then(|v| v.as_i64());
            match id {
                Some(id) => {
                    // 先查 content
                    let req = serde_json::json!({
                        "sql": "SELECT content FROM history WHERE id = ?",
                        "args": [id]
                    }).to_string();
                    match host_call_data("db.query", &req) {
                        Ok(d) => {
                            let content = d.get("rows")
                                .and_then(|r| r.get(0))
                                .and_then(|row| row.get("content"))
                                .and_then(|c| c.as_str())
                                .unwrap_or("").to_string();
                            if content.is_empty() {
                                return envelope_err("NOT_FOUND", "条目不存在或内容为空");
                            }
                            // 写回剪贴板
                            let write_req = serde_json::json!({ "text": content }).to_string();
                            match host_call_data("clipboard.write", &write_req) {
                                Ok(_) => envelope_ok(serde_json::json!({ "copied": true, "content": content })),
                                Err(e) => envelope_err("CLIPBOARD_WRITE", &format!("回填失败: {e}")),
                            }
                        }
                        Err(e) => envelope_err("DB_QUERY", &format!("查 content 失败: {e}")),
                    }
                }
                None => envelope_err("BAD_PARAMS", "缺 id"),
            }
        }

        "history.count" => {
            let req = serde_json::json!({ "sql": "SELECT COUNT(*) as n FROM history", "args": [] }).to_string();
            match host_call_data("db.query", &req) {
                Ok(d) => {
                    let n = d.get("rows").and_then(|r| r.get(0)).and_then(|row| row.get("n")).and_then(|n| n.as_i64()).unwrap_or(0);
                    envelope_ok(serde_json::json!({ "count": n }))
                }
                Err(e) => envelope_err("DB_QUERY", &format!("count 失败: {e}")),
            }
        }

        "config.get" => {
            let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let req = serde_json::json!({ "key": key }).to_string();
            match host_call_data("kv.get", &req) {
                Ok(d) => envelope_ok(d),
                Err(e) => envelope_err("KV_GET", &format!("读取配置失败: {e}")),
            }
        }

        "config.set" => {
            let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let value = params.get("value").cloned().unwrap_or(serde_json::Value::Null);
            let req = serde_json::json!({ "key": key, "value": value }).to_string();
            match host_call_data("kv.set", &req) {
                Ok(d) => envelope_ok(d),
                Err(e) => envelope_err("KV_SET", &format!("保存配置失败: {e}")),
            }
        }

        // 状态栏项点击响应：宿主路由调本方法，
        // 通过 host_call("ui.panel.show") 让底部 dock 显示「剪贴板历史」面板
        "statusBarClick" => {
            let req = serde_json::json!({ "id": "history" }).to_string();
            match host_call_data("ui.panel.show", &req) {
                Ok(d) => envelope_ok(serde_json::json!({
                    "shown": true,
                    "panel": "history",
                    "data": d,
                })),
                Err(e) => envelope_err("PANEL_SHOW", &format!("显示面板失败: {e}")),
            }
        }

        _ => envelope_err("METHOD_NOT_FOUND", &format!("未知方法: {method}")),
    }
}

fn spawn_monitor() {
    let handle = std::thread::spawn(|| {
        monitor_loop();
    });
    let mut guard = MONITOR_HANDLE.lock().unwrap();
    // 如果有旧线程，丢弃（已退出的线程句柄可 join 释放）
    if let Some(old) = guard.take() {
        let _ = old.join();
    }
    *guard = Some(handle);
}

// ---------- C ABI 导出 ----------

/// ABI v2 兼容入口（不带 host_call；本插件实际依赖 v3，但保留此符号便于工具探测）
#[no_mangle]
pub extern "C" fn plugin_init(_data_dir: *const c_char, _config_json: *const c_char) -> c_int {
    // v2 路径下 host_call 不可用，本插件主要功能无法工作，但 init 仍返回 0
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            data_dir: unsafe { cstr(_data_dir) }.to_string(),
            config: serde_json::from_str(unsafe { cstr(_config_json) }).unwrap_or(serde_json::Value::Null),
        });
    });
    0
}

/// ABI v3 入口：接收 ctx + host_call_fn
#[no_mangle]
pub extern "C" fn plugin_init_v3(
    ctx: *mut c_void,
    host_call: HostCallFn,
    data_dir: *const c_char,
    config_json: *const c_char,
) -> c_int {
    unsafe {
        HOST_CTX = ctx;
        HOST_CALL = Some(host_call);
        HOST_CALL_ADDR = host_call as c_ulong;
    }
    // 复用 v2 init 设置 state
    plugin_init(data_dir, config_json);

    // 建表
    if let Err(e) = ensure_schema() {
        eprintln!("[clipboard-history] ensure_schema 失败: {e}");
    } else {
        eprintln!("[clipboard-history] schema 就绪，data_dir={}", unsafe { cstr(data_dir) });
    }

    // 启动后台监听
    if !RUNNING.swap(true, Ordering::SeqCst) {
        eprintln!("[clipboard-history] 启动后台监听线程（500ms 轮询）");
        spawn_monitor();
    }

    // 注册宿主 UI 扩展点：状态栏项「剪贴板: N 条」
    register_status_bar();

    0
}

#[no_mangle]
pub extern "C" fn plugin_invoke(
    method: *const c_char,
    params_json: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> usize {
    let method = unsafe { cstr(method) };
    let params = unsafe { cstr(params_json) };
    let result = route(method, params);

    let bytes = result.as_bytes();
    let needed = bytes.len() + 1;
    if out.is_null() || out_len < needed {
        return needed;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    needed
}

#[no_mangle]
pub extern "C" fn plugin_dispose() -> c_int {
    // 停后台线程
    eprintln!("[clipboard-history] dispose：停后台监听");
    RUNNING.store(false, Ordering::SeqCst);
    // 等线程退出（最多 1s）
    let mut guard = MONITOR_HANDLE.lock().unwrap();
    if let Some(handle) = guard.take() {
        // 不阻塞等待太久，避免 dispose 卡死
        let _ = handle.join();
    }
    STATE.with(|s| *s.borrow_mut() = None);
    0
}
