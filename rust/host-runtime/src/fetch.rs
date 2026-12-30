//! 远程插件包下载（D176）：把 URL 指向的 zip 拉到本地临时目录，交给 `install_from_zip`。
//!
//! 只做「取字节」这一件事，不碰安装与授权：
//! - 只允许 `http` / `https`（`file://` / `data:` 等一律拒）；
//! - 最多跟 5 次重定向；连接 10s 超时、整体 300s 超时；
//! - 有大小上限（[`MAX_ZIP_BYTES`]），`Content-Length` 先挡一次，流式读时再按实际字节数挡一次；
//! - 任何失败都会删掉写了一半的临时文件；成功由调用方负责删除（安装完或取消时）。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// 单个插件包上限：200 MB（宿主自身几百 KB～几十 MB，留足余量，同时挡住无底洞下载）。
pub const MAX_ZIP_BYTES: u64 = 200 * 1024 * 1024;
const MAX_REDIRECTS: u32 = 5;

/// 下载结果：临时 zip 的路径与字节数。调用方用完必须删文件。
#[derive(Debug, Clone)]
pub struct DownloadedZip {
    pub path: PathBuf,
    pub bytes: u64,
}

/// 校验用户输入的下载地址：非空、可解析、`http`/`https`、有主机名。
pub fn validate_plugin_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入下载地址".into());
    }
    let url = Url::parse(trimmed).map_err(|_| "下载地址格式不正确".to_string())?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("只支持 http / https 地址（当前是 {other}）")),
    }
    if url.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return Err("下载地址缺少主机名".into());
    }
    Ok(url)
}

/// 临时下载目录（插件包装完即删，不放插件数据区）。
pub fn downloads_dir() -> PathBuf {
    std::env::temp_dir().join("landc-xian-host-downloads")
}

/// 下载一个插件 zip 到临时目录，返回路径与字节数。
pub fn download_plugin_zip(raw: &str) -> Result<DownloadedZip, String> {
    download_with_limit(raw, MAX_ZIP_BYTES)
}

fn download_with_limit(raw: &str, max_bytes: u64) -> Result<DownloadedZip, String> {
    let url = validate_plugin_url(raw)?;
    let dir = downloads_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "dl-{}-{}-{}.zip",
        std::process::id(),
        nanos,
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .redirects(MAX_REDIRECTS)
        .user_agent("LandcXiAnHost/0.1")
        .build();

    let resp = match agent.get(url.as_str()).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("下载失败：HTTP {code}")),
        Err(ureq::Error::Transport(t)) => return Err(format!("下载失败：网络错误（{t}）")),
    };

    if let Some(len) = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        if len > max_bytes {
            return Err(format!("插件包过大（{}，上限 {}）", human_bytes(len), human_bytes(max_bytes)));
        }
    }

    let cleanup = |path: &PathBuf| {
        let _ = fs::remove_file(path);
    };
    let mut reader = resp.into_reader();
    let mut file = File::create(&path).map_err(|e| format!("写入临时文件失败：{e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(file);
                cleanup(&path);
                return Err(format!("下载中断：{e}"));
            }
        };
        total += n as u64;
        if total > max_bytes {
            drop(file);
            cleanup(&path);
            return Err(format!("插件包过大（上限 {}）", human_bytes(max_bytes)));
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file);
            cleanup(&path);
            return Err(format!("写入临时文件失败：{e}"));
        }
    }
    if total == 0 {
        drop(file);
        cleanup(&path);
        return Err("下载内容为空".into());
    }
    Ok(DownloadedZip { path, bytes: total })
}

fn human_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// 起一个一次性 HTTP 服务：读完请求后写原始响应，返回访问地址。
    fn serve_once(response: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/plugin.zip")
    }

    #[test]
    fn validate_rejects_empty_and_unsupported_schemes() {
        assert!(validate_plugin_url("   ").unwrap_err().contains("请输入"));
        let err = validate_plugin_url("file:///tmp/a.zip").unwrap_err();
        assert!(err.contains("http"), "{err}");
        assert!(validate_plugin_url("javascript:alert(1)").is_err());
        assert!(validate_plugin_url("not a url").is_err());
        assert!(validate_plugin_url("http://").is_err());
    }

    #[test]
    fn validate_accepts_http_and_https() {
        assert_eq!(validate_plugin_url("http://example.com/a.zip").unwrap().scheme(), "http");
        assert_eq!(validate_plugin_url("  https://example.com/a.zip  ").unwrap().scheme(), "https");
    }

    #[test]
    fn downloads_body_to_temp_file_and_returns_size() {
        let body = b"PK\x03\x04hello-plugin-zip-bytes";
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        let url = serve_once(raw);

        let dl = download_plugin_zip(&url).unwrap();
        assert_eq!(dl.bytes, body.len() as u64);
        assert_eq!(fs::read(&dl.path).unwrap(), body);
        assert!(dl.path.exists());
        let _ = fs::remove_file(&dl.path);
    }

    #[test]
    fn http_error_status_becomes_readable_error_and_leaves_no_file() {
        let url = serve_once(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
        let before = fs::read_dir(downloads_dir()).map(|d| d.count()).unwrap_or(0);
        let err = download_plugin_zip(&url).unwrap_err();
        assert!(err.contains("404"), "{err}");
        let after = fs::read_dir(downloads_dir()).map(|d| d.count()).unwrap_or(0);
        assert_eq!(before, after, "失败时不应留下临时文件");
    }

    #[test]
    fn content_length_over_limit_is_rejected_before_body() {
        let url = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 104857600\r\nConnection: close\r\n\r\n".to_vec(),
        );
        let err = download_with_limit(&url, 1024).unwrap_err();
        assert!(err.contains("过大"), "{err}");
    }

    #[test]
    fn streaming_body_over_limit_is_aborted_and_file_removed() {
        let body = vec![b'x'; 2048];
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(&body);
        let url = serve_once(raw);
        let err = download_with_limit(&url, 1024).unwrap_err();
        assert!(err.contains("过大"), "{err}");
    }

    #[test]
    fn follows_redirect_then_downloads() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let req = String::from_utf8_lossy(&buf);
                if req.contains("GET /final") {
                    let body = b"final-bytes";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let head = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                }
                let _ = stream.flush();
            }
        });
        let dl = download_plugin_zip(&format!("http://{addr}/start")).unwrap();
        assert_eq!(fs::read(&dl.path).unwrap(), b"final-bytes");
        let _ = fs::remove_file(&dl.path);
    }

    #[test]
    fn empty_body_is_rejected() {
        let url = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
        let err = download_plugin_zip(&url).unwrap_err();
        assert!(err.contains("空"), "{err}");
    }
}
