// plugin:// 自定义协议：安全加载插件 webui 静态资源
//   plugin://{pluginId}/{相对路径}   →  plugins/{pluginId}/{相对路径}
//   根路径 / 映射到 manifest.entry
// 安全：只允许 GET、路径不得逃逸插件目录、按扩展名限制 MIME
//
// 注：嵌入模式不再走协议响应注入，改由宿主 Rust command 生成完整内联 HTML
// 字符串 + iframe.srcdoc 加载（绕开跨子域 iframe 的 inline script 限制）。
// protocol.rs 只负责独立窗口的 plugin:// 静态资源服务。

use crate::manager::PluginManager;
use http::{Request, Response};
use tauri::{AppHandle, Manager, UriSchemeContext, Runtime};
use std::path::{Path, PathBuf};

const MIME_TABLE: &[(&str, &str)] = &[
    (".html", "text/html; charset=utf-8"),
    (".js", "text/javascript; charset=utf-8"),
    (".mjs", "text/javascript; charset=utf-8"),
    (".css", "text/css; charset=utf-8"),
    (".json", "application/json; charset=utf-8"),
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".gif", "image/gif"),
    (".svg", "image/svg+xml"),
    (".ico", "image/x-icon"),
    (".woff", "font/woff"),
    (".woff2", "font/woff2"),
    (".ttf", "font/ttf"),
    (".map", "application/json"),
    (".txt", "text/plain; charset=utf-8"),
    (".wasm", "application/wasm"),
];

/// 注册为 Tauri URI scheme handler
pub fn handler<R: tauri::Runtime>() -> impl Fn(UriSchemeContext<'_, R>, Request<Vec<u8>>) -> Response<Vec<u8>> + Send + Sync + 'static {
    move |ctx, request| {
        handle_request(ctx.app_handle(), request)
    }
}

fn handle_request<R: tauri::Runtime>(app: &AppHandle<R>, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let uri = request.uri();
    let method = request.method().clone();
    if method != http::Method::GET {
        return text_response(405, "method not allowed");
    }

    // URL 格式：plugin://localhost/{pluginId}/{相对路径}
    //   Windows 上 webview2 把它重写为 http://plugin.localhost/{pluginId}/{相对路径}
    //   path 都是 /{pluginId}/{相对路径}
    let raw_path = uri.path();
    let decoded = percent_decode(raw_path);
    let segments: Vec<&str> = decoded.trim_start_matches('/').split('/').collect();

    if segments.is_empty() || segments[0].is_empty() {
        return text_response(400, "missing pluginId in path");
    }
    let plugin_id = segments[0];
    let rel_segments: Vec<&str> = segments[1..].iter().filter(|s| !s.is_empty()).cloned().collect();

    let manager = match app.try_state::<std::sync::Mutex<PluginManager>>() {
        Some(m) => m,
        None => return text_response(500, "plugin manager not ready"),
    };
    let mgr = manager.lock().unwrap();

    let dir = match mgr.installed_dir_of(plugin_id) {
        Some(d) => d,
        None => return text_response(404, &format!("plugin \"{plugin_id}\" not installed")),
    };

    // 根路径 → manifest.entry；否则用剩余段拼相对路径
    let rel = if rel_segments.is_empty() {
        match mgr.entry_of(plugin_id) {
            Ok(e) => e,
            Err(_) => return text_response(404, "entry not found"),
        }
    } else {
        rel_segments.join("/")
    };

    // 防路径逃逸：规范化后必须仍在 dir 内
    let file = canonicalize_join(&dir, &rel);
    if !is_within(&dir, &file) {
        return text_response(403, "forbidden");
    }

    match std::fs::read(&file) {
        Ok(data) => {
            let mime = mime_for(&file);
            Response::builder()
                .status(200)
                .header("content-type", mime)
                .header("access-control-allow-origin", "*")
                .body(data)
                .unwrap_or_else(|_| text_response(500, "response build error"))
        }
        Err(_) => text_response(404, "not found"),
    }
}

fn text_response(status: u16, body: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(body.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn percent_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(std::str::from_utf8(&bytes[i+1..i+3]).unwrap_or("00"), 16) {
                out.push(byte as char);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn canonicalize_join(dir: &Path, rel: &str) -> PathBuf {
    // 简单规范化：去掉 ./ 和 ../，拼接到 dir
    let mut result = dir.to_path_buf();
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => { result.pop(); }
            p => result.push(p),
        }
    }
    result
}

fn is_within(dir: &Path, file: &Path) -> bool {
    file.starts_with(dir)
}

fn mime_for(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}").to_lowercase());
    match ext.as_deref() {
        Some(e) => MIME_TABLE.iter().find(|(k, _)| *k == e).map(|(_, v)| *v).unwrap_or("application/octet-stream"),
        None => "application/octet-stream",
    }
}
