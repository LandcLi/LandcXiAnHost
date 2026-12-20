//! 宿主「上云」：把插件数据快照上传到 S3 兼容对象存储（D158）。
//!
//! 设计取舍：
//! - **协议只做 S3 兼容的最小面**：PUT 对象 + 一次探测 PUT。AWS S3、Cloudflare R2、
//!   MinIO、腾讯云 COS、阿里云 OSS 的 S3 端点都能用；不绑任何厂商 SDK。
//! - **只上传 `plugin-data/`**（用户内容：笔记、任务、插件偏好），不上传插件二进制
//!   （可重装）与宿主的 `cloud.json`（含凭证）。
//! - **先文件、后清单**：全部成功才写 `backup-manifest.json`；有失败时清单不落，
//!   避免对象存储里出现一份「看起来完整、其实缺文件」的备份说明。
//! - **不留假成功**：失败项、错误文本、耗时全部写进 `cloud-state.json`，界面原样显示。
//! - 签名用纯 Rust 的 SHA-256 / HMAC-SHA256 / SigV4，不新增第三方依赖；
//!   凭证只存在本地 `cloud.json`（明文，界面有提示）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

#[cfg(test)]
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const CONFIG_FILE: &str = "cloud.json";
const STATE_FILE: &str = "cloud-state.json";
const MANIFEST_FILE: &str = "backup-manifest.json";
const PROBE_FILE: &str = ".landc-probe.json";

fn default_region() -> String {
    "us-east-1".to_string()
}
fn default_prefix() -> String {
    "landc-xian-host".to_string()
}
fn default_path_style() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudConfig {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub secret_access_key: String,
    #[serde(default = "default_prefix")]
    pub prefix: String,
    #[serde(default = "default_path_style")]
    pub path_style: bool,
}

impl Default for CloudConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            region: default_region(),
            bucket: String::new(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
            prefix: default_prefix(),
            path_style: true,
        }
    }
}

impl CloudConfig {
    fn normalize(&mut self) {
        self.endpoint = self.endpoint.trim().to_string();
        while self.endpoint.ends_with('/') {
            self.endpoint.pop();
        }
        self.region = self.region.trim().to_string();
        self.bucket = self.bucket.trim().to_string();
        self.access_key_id = self.access_key_id.trim().to_string();
        self.prefix = self.prefix.trim().trim_matches('/').to_string();
    }
}

/// 界面 / CLI 传来的局部修改；`secretAccessKey` 留空表示「不改已保存的」。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CloudConfigPatch {
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub bucket: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub prefix: Option<String>,
    pub path_style: Option<bool>,
}

/// 对外的配置视图：**不返回明文 secret**，只告诉界面「已保存过」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudConfigView {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub has_secret: bool,
    pub prefix: String,
    pub path_style: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudTestResult {
    pub ok: bool,
    pub status: u16,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudFailure {
    pub key: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudUploadReport {
    pub ok: bool,
    /// 开始时刻（Unix 毫秒；界面自己按本地时区显示）
    pub at_ms: i64,
    pub duration_ms: i64,
    pub uploaded: usize,
    pub failed: usize,
    pub bytes: u64,
    pub manifest_key: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failures: Vec<CloudFailure>,
}

pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_FILE)
}

pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_FILE)
}

pub fn load_config(data_dir: &Path) -> Result<CloudConfig, String> {
    let p = config_path(data_dir);
    let raw = match fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CloudConfig::default()),
        Err(e) => return Err(format!("读取 {} 失败：{e}", p.display())),
    };
    let mut cfg: CloudConfig = serde_json::from_str(&raw)
        .map_err(|e| format!("{} 解析失败：{e}", p.display()))?;
    cfg.normalize();
    Ok(cfg)
}

pub fn save_config(data_dir: &Path, cfg: &CloudConfig) -> Result<CloudConfig, String> {
    let mut cfg = cfg.clone();
    cfg.normalize();
    let text = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("序列化 cloud.json 失败：{e}"))?;
    fs::create_dir_all(data_dir).map_err(|e| format!("建数据目录失败：{e}"))?;
    kit_store::write_text_atomic(&config_path(data_dir), &text)
        .map_err(|e| format!("写入 cloud.json 失败：{e}"))?;
    Ok(cfg)
}

pub fn apply_patch(mut cfg: CloudConfig, patch: CloudConfigPatch) -> CloudConfig {
    if let Some(v) = patch.endpoint {
        cfg.endpoint = v;
    }
    if let Some(v) = patch.region {
        cfg.region = v;
    }
    if let Some(v) = patch.bucket {
        cfg.bucket = v;
    }
    if let Some(v) = patch.access_key_id {
        cfg.access_key_id = v;
    }
    // 空串 = 用户没改密码框，保留原值 —— 否则每次保存别的字段都会把密钥清掉。
    if let Some(v) = patch.secret_access_key {
        if !v.is_empty() {
            cfg.secret_access_key = v;
        }
    }
    if let Some(v) = patch.prefix {
        cfg.prefix = v;
    }
    if let Some(v) = patch.path_style {
        cfg.path_style = v;
    }
    cfg.normalize();
    cfg
}

pub fn view(cfg: &CloudConfig) -> CloudConfigView {
    CloudConfigView {
        endpoint: cfg.endpoint.clone(),
        region: cfg.region.clone(),
        bucket: cfg.bucket.clone(),
        access_key_id: cfg.access_key_id.clone(),
        has_secret: !cfg.secret_access_key.is_empty(),
        prefix: cfg.prefix.clone(),
        path_style: cfg.path_style,
    }
}

pub fn load_state(data_dir: &Path) -> Option<CloudUploadReport> {
    let raw = fs::read_to_string(state_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_state(data_dir: &Path, report: &CloudUploadReport) -> Result<(), String> {
    let text = serde_json::to_string_pretty(report)
        .map_err(|e| format!("序列化上传结果失败：{e}"))?;
    fs::create_dir_all(data_dir).map_err(|e| format!("建数据目录失败：{e}"))?;
    kit_store::write_text_atomic(&state_path(data_dir), &text)
        .map_err(|e| format!("写入 cloud-state.json 失败：{e}"))
}

// ---------- 配置校验 ----------

pub fn validate(cfg: &CloudConfig) -> Result<Url, String> {
    if cfg.endpoint.is_empty() {
        return Err("还没填 Endpoint（对象存储的访问域名，如 https://s3.ap-east-1.amazonaws.com）".into());
    }
    let url = Url::parse(&cfg.endpoint).map_err(|e| format!("Endpoint 不是合法 URL：{e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Endpoint 只支持 http:// 或 https://".into());
    }
    if url.host_str().unwrap_or("").is_empty() {
        return Err("Endpoint 缺少主机名".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Endpoint 不要带 ? 查询串或 # 片段".into());
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("Endpoint 只写到域名与端口，不要带路径".into());
    }
    if cfg.region.is_empty() {
        return Err("还没填 Region（AWS 如 us-east-1；R2 填 auto；COS/MinIO 按服务商要求）".into());
    }
    if cfg.bucket.is_empty() {
        return Err("还没填 Bucket".into());
    }
    if cfg.bucket.contains('/') || cfg.bucket.contains(' ') {
        return Err("Bucket 名称不能包含斜杠或空格".into());
    }
    if cfg.access_key_id.is_empty() {
        return Err("还没填 Access Key ID".into());
    }
    if cfg.secret_access_key.is_empty() {
        return Err("还没填 Secret Access Key".into());
    }
    Ok(url)
}

// ---------- S3 目标与 SigV4 ----------

struct S3Target {
    scheme: String,
    /// 连接用的主机（path-style 时是 endpoint 的 host[:port]，virtual-hosted 时前面带 bucket.）
    host: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
    path_style: bool,
}

impl S3Target {
    fn from_config(cfg: &CloudConfig) -> Result<Self, String> {
        let url = validate(cfg)?;
        let host_part = url.host_str().unwrap_or("").to_string();
        let authority = match url.port() {
            Some(p) => format!("{host_part}:{p}"),
            None => host_part,
        };
        let host = if cfg.path_style {
            authority
        } else {
            format!("{}.{}", cfg.bucket, authority)
        };
        Ok(Self {
            scheme: url.scheme().to_string(),
            host,
            bucket: cfg.bucket.clone(),
            region: cfg.region.clone(),
            access_key: cfg.access_key_id.clone(),
            secret_key: cfg.secret_access_key.clone(),
            path_style: cfg.path_style,
        })
    }

    fn canonical_uri(&self, key: Option<&str>) -> String {
        match (self.path_style, key) {
            (true, Some(k)) => format!("/{}/{}", uri_encode_segment(&self.bucket), uri_encode_key(k)),
            (true, None) => format!("/{}", uri_encode_segment(&self.bucket)),
            (false, Some(k)) => format!("/{}", uri_encode_key(k)),
            (false, None) => "/".to_string(),
        }
    }

    fn url_for(&self, key: Option<&str>, query: Option<&str>) -> String {
        let mut u = format!(
            "{}://{}{}",
            self.scheme,
            self.host,
            self.canonical_uri(key)
        );
        if let Some(q) = query {
            if !q.is_empty() {
                u.push('?');
                u.push_str(q);
            }
        }
        u
    }
}

/// 对一个对象做 PUT。成功返回 HTTP 状态码；失败返回 `(status, 人话)`。
fn put_object(target: &S3Target, key: &str, bytes: &[u8]) -> Result<u16, (u16, String)> {
    let payload_hash = hex(&sha256(bytes));
    let url = target.url_for(Some(key), None);
    let canonical_uri = target.canonical_uri(Some(key));
    let (amz_date, _) = amz_dates(now_secs());
    let auth = sign_v4(
        "PUT",
        &canonical_uri,
        "",
        &target.host,
        &payload_hash,
        &amz_date,
        &target.region,
        &target.access_key,
        &target.secret_key,
    );
    let agent = http_agent();
    let resp = agent
        .put(&url)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", &payload_hash)
        .set("authorization", &auth)
        .send_bytes(bytes);
    match resp {
        Ok(r) => Ok(r.status()),
        Err(e) => Err(describe_ureq_error(e)),
    }
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent("LandcXiAnHost/0.1")
        .build()
}

fn describe_ureq_error(e: ureq::Error) -> (u16, String) {
    match e {
        ureq::Error::Status(code, resp) => {
            let mut body = String::new();
            let _ = resp.into_reader().take(400).read_to_string(&mut body);
            let snippet = body.split_whitespace().collect::<Vec<_>>().join(" ");
            if snippet.is_empty() {
                (code, format!("HTTP {code}"))
            } else {
                (code, format!("HTTP {code}: {snippet}"))
            }
        }
        ureq::Error::Transport(t) => (0, format!("网络错误：{t}")),
    }
}

fn probe_key(prefix: &str) -> String {
    join_key(prefix, PROBE_FILE)
}

fn manifest_key(prefix: &str) -> String {
    join_key(prefix, MANIFEST_FILE)
}

fn join_key(prefix: &str, child: &str) -> String {
    let p = prefix.trim_matches('/');
    if p.is_empty() {
        child.to_string()
    } else {
        format!("{p}/{child}")
    }
}

fn object_key(prefix: &str, rel: &str) -> String {
    join_key(prefix, &format!("plugin-data/{rel}"))
}

/// 探测：真的往桶里 PUT 一个小文件。只验 PUT（上传唯一用到的操作），
/// 不要求 ListBucket 权限 —— 只给 PutObject 的凭证也能通过。
pub fn test_connection(cfg: &CloudConfig) -> CloudTestResult {
    let target = match S3Target::from_config(cfg) {
        Ok(t) => t,
        Err(e) => {
            return CloudTestResult {
                ok: false,
                status: 0,
                message: e,
            }
        }
    };
    let key = probe_key(&cfg.prefix);
    let body = br#"{"host":"LandcXiAnHost","probe":true}"#;
    match put_object(&target, &key, body) {
        Ok(status) if (200..300).contains(&status) => CloudTestResult {
            ok: true,
            status,
            message: format!("连接成功：已写入探测对象 {key}"),
        },
        Ok(status) => CloudTestResult {
            ok: false,
            status,
            message: format!("对象存储返回了意外的状态码 {status}"),
        },
        Err((status, msg)) => CloudTestResult {
            ok: false,
            status,
            message: format!("连接失败：{msg}"),
        },
    }
}

// ---------- 上传 ----------

struct LocalFile {
    /// 相对 `plugin-data/` 的路径，用 `/` 分隔
    rel: String,
    abs: PathBuf,
}

fn should_skip(name: &str) -> bool {
    if name == ".DS_Store" || name == "Thumbs.db" {
        return true;
    }
    if name.ends_with(".lock") || name.ends_with(".tmp") || name.contains(".tmp.") {
        return true;
    }
    false
}

fn collect_files(data_dir: &Path) -> Result<Vec<LocalFile>, String> {
    let root = data_dir.join("plugin-data");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    walk_dir(&root, &root, &mut out)?;
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

fn walk_dir(root: &Path, dir: &Path, out: &mut Vec<LocalFile>) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("读目录 {} 失败：{e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("读目录项失败：{e}"))?;
        let p = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("读 {} 类型失败：{e}", p.display()))?;
        if ft.is_dir() {
            walk_dir(root, &p, out)?;
        } else if ft.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            if should_skip(&name) {
                continue;
            }
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join("/");
            out.push(LocalFile { rel, abs: p });
        }
    }
    Ok(())
}

/// 上传 `plugin-data/` 下所有文件 + 一份 `backup-manifest.json`（全部成功才写）。
pub fn upload(data_dir: &Path, cfg: &CloudConfig) -> CloudUploadReport {
    let at_ms = now_ms();
    let started = Instant::now();
    let mut report = CloudUploadReport {
        at_ms,
        ..Default::default()
    };

    let target = match S3Target::from_config(cfg) {
        Ok(t) => t,
        Err(e) => {
            report.error = Some(e);
            report.duration_ms = started.elapsed().as_millis() as i64;
            let _ = save_state(data_dir, &report);
            return report;
        }
    };

    let files = match collect_files(data_dir) {
        Ok(f) => f,
        Err(e) => {
            report.error = Some(e);
            report.duration_ms = started.elapsed().as_millis() as i64;
            let _ = save_state(data_dir, &report);
            return report;
        }
    };

    let mut entries: Vec<Value> = Vec::new();
    for f in &files {
        let key = object_key(&cfg.prefix, &f.rel);
        let bytes = match fs::read(&f.abs) {
            Ok(b) => b,
            Err(e) => {
                report.failures.push(CloudFailure {
                    key,
                    error: format!("读取本地文件失败：{e}"),
                });
                continue;
            }
        };
        match put_object(&target, &key, &bytes) {
            Ok(status) if (200..300).contains(&status) => {
                report.uploaded += 1;
                report.bytes += bytes.len() as u64;
                entries.push(json!({
                    "key": key,
                    "path": f.rel,
                    "size": bytes.len(),
                    "sha256": hex(&sha256(&bytes)),
                }));
            }
            Ok(status) => report.failures.push(CloudFailure {
                key,
                error: format!("HTTP {status}"),
            }),
            Err((_, msg)) => report.failures.push(CloudFailure { key, error: msg }),
        }
    }
    report.failed = report.failures.len();

    if !report.failures.is_empty() {
        report.error = Some(format!("{} 个文件上传失败，未写入备份清单", report.failed));
        report.duration_ms = started.elapsed().as_millis() as i64;
        let _ = save_state(data_dir, &report);
        return report;
    }

    let manifest = json!({
        "schema": "landc.xian.host.backup.v1",
        "uploadedAtMs": at_ms,
        "hostVersion": env!("CARGO_PKG_VERSION"),
        "bucket": cfg.bucket,
        "prefix": cfg.prefix,
        "fileCount": entries.len(),
        "totalBytes": report.bytes,
        "files": entries,
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
    let mkey = manifest_key(&cfg.prefix);
    match put_object(&target, &mkey, &manifest_bytes) {
        Ok(status) if (200..300).contains(&status) => {
            report.manifest_key = mkey;
            report.ok = true;
        }
        Ok(status) => {
            report.error = Some(format!("备份清单写入失败：HTTP {status}"));
        }
        Err((_, msg)) => {
            report.error = Some(format!("备份清单写入失败：{msg}"));
        }
    }
    report.duration_ms = started.elapsed().as_millis() as i64;
    let _ = save_state(data_dir, &report);
    report
}

// ---------- 时间 ----------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 返回 `(YYYYMMDD, YYYYMMDDTHHMMSSZ)`（UTC）。
fn amz_dates(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let date = format!("{y:04}{m:02}{d:02}");
    let amz = format!(
        "{date}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    );
    (amz, date)
}

/// Howard Hinnant 的 civil_from_days：Unix 天数 → (年, 月, 日)，UTC。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

// ---------- 编码 ----------

fn uri_encode_segment(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 对象 key 按段编码，保留 `/` 分隔符（SigV4 对 S3 的要求：URI 编码一次，不编码斜杠）。
fn uri_encode_key(key: &str) -> String {
    key.split('/')
        .map(uri_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

// ---------- SigV4 ----------

/// 生成 `Authorization` 头的值。
#[allow(clippy::too_many_arguments)]
fn sign_v4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host: &str,
    payload_hash: &str,
    amz_date: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
) -> String {
    let date = &amz_date[..8.min(amz_date.len())];
    let canonical_headers = format!(
        "host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&sha256(canonical_request.as_bytes()))
    );
    let k_date = hmac_sha256(format!("AWS4{secret_key}").as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = sha256(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend(k.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(data);
    let ih = sha256(&inner);
    let mut outer = Vec::with_capacity(64 + 32);
    outer.extend(k.iter().map(|b| b ^ 0x5c));
    outer.extend_from_slice(&ih);
    sha256(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(hex(&sha256(b"")), EMPTY_SHA256);
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 超过 64 字节（跨块 + padding 长度字段）
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hmac_rfc4231_case2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn amz_dates_formats_utc() {
        // 2013-05-24T00:00:00Z = 1369353600
        let (amz, date) = amz_dates(1_369_353_600);
        assert_eq!(date, "20130524");
        assert_eq!(amz, "20130524T000000Z");
        let (amz2, _) = amz_dates(0);
        assert_eq!(amz2, "19700101T000000Z");
    }

    #[test]
    fn uri_encoding_keeps_slashes_and_encodes_utf8() {
        assert_eq!(
            uri_encode_key("backup/plugin-data/landc.note/notes/笔记 1.json"),
            "backup/plugin-data/landc.note/notes/%E7%AC%94%E8%AE%B0%201.json"
        );
        assert_eq!(uri_encode_segment("a+b~c_d-e.f"), "a%2Bb~c_d-e.f");
    }

    #[test]
    fn sig_v4_matches_reference_vector() {
        // 参考值由独立的 Python 实现（hashlib/hmac）按同一 SigV4 规则算出，
        // 用来锁住 canonical request 的换行与派生密钥步骤。
        let auth = sign_v4(
            "PUT",
            "/backup/plugin-data/landc.note/a.json",
            "",
            "127.0.0.1:9099",
            EMPTY_SHA256,
            "20261220T120000Z",
            "us-east-1",
            "AKIDEXAMPLE",
            "SECRETEXAMPLE",
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261220/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=196ed5a7f9430b8f6fff11de40674d2ed867fb889b6a414909884ab932fdf94b"
        );
    }

    #[test]
    fn config_patch_keeps_secret_when_blank() {
        let base = CloudConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            region: "auto".into(),
            bucket: "b".into(),
            access_key_id: "ak".into(),
            secret_access_key: "sk-old".into(),
            prefix: "/p/".into(),
            path_style: true,
        };
        let p = CloudConfigPatch {
            endpoint: None,
            region: None,
            bucket: None,
            access_key_id: None,
            secret_access_key: Some(String::new()),
            prefix: None,
            path_style: Some(false),
        };
        let out = apply_patch(base.clone(), p);
        assert_eq!(out.secret_access_key, "sk-old");
        assert_eq!(out.prefix, "p");
        assert!(!out.path_style);
        let out2 = apply_patch(
            base,
            CloudConfigPatch {
                secret_access_key: Some("sk-new".into()),
                ..Default::default()
            },
        );
        assert_eq!(out2.secret_access_key, "sk-new");
    }

    #[test]
    fn view_never_exposes_secret() {
        let cfg = CloudConfig {
            secret_access_key: "top-secret".into(),
            ..Default::default()
        };
        let v = serde_json::to_string(&view(&cfg)).unwrap();
        assert!(v.contains("\"hasSecret\":true"));
        assert!(!v.contains("top-secret"));
    }

    #[test]
    fn skip_transient_files() {
        assert!(should_skip("a.lock"));
        assert!(should_skip("a.tmp"));
        assert!(should_skip("a.tmp.123"));
        assert!(!should_skip("notes.json"));
        assert!(!should_skip("notes.json.bak"));
    }
}
