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
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

use std::sync::Mutex;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// 同进程内串行化上传/恢复（自动线程 + 界面命令 + CLI 不会在宿主内并发互相覆盖）。
/// 跨进程（宿主运行中在终端跑 CLI）仍靠用户自己不同时操作；这里不假装有跨进程锁。
static OPS_GATE: Mutex<()> = Mutex::new(());
const CONFIG_FILE: &str = "cloud.json";
const STATE_FILE: &str = "cloud-state.json";
const RESTORE_STATE_FILE: &str = "cloud-restore-state.json";
const MANIFEST_FILE: &str = "backup-manifest.json";
const PROBE_FILE: &str = ".landc-probe.json";
const MANIFESTS_DIR: &str = "manifests";
const BACKUP_SCHEMA: &str = "landc.xian.host.backup.v1";

fn default_region() -> String {
    "us-east-1".to_string()
}
fn default_prefix() -> String {
    "landc-xian-host".to_string()
}
fn default_path_style() -> bool {
    true
}
fn default_auto_interval() -> u64 {
    30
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
    /// D159：自动上传定时（默认关）。按 `atMs` 与间隔判定是否到期。
    #[serde(default)]
    pub auto_upload: bool,
    #[serde(default = "default_auto_interval")]
    pub auto_upload_interval_minutes: u64,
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
            auto_upload: false,
            auto_upload_interval_minutes: default_auto_interval(),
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
        // 0 或超出上限的间隔按默认/上限收拢，避免配置写坏后自动上传停摆或每 5 秒狂刷。
        if self.auto_upload_interval_minutes == 0 {
            self.auto_upload_interval_minutes = default_auto_interval();
        }
        if self.auto_upload_interval_minutes > 10_080 {
            self.auto_upload_interval_minutes = 10_080;
        }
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
    pub auto_upload: Option<bool>,
    pub auto_upload_interval_minutes: Option<u64>,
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
    pub auto_upload: bool,
    pub auto_upload_interval_minutes: u64,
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
    /// D159：本次快照清单（`<prefix>/manifests/<时间>.json`），用于恢复指定版本
    #[serde(default)]
    pub snapshot_key: String,
    /// `manual` / `auto`
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failures: Vec<CloudFailure>,
}

/// 云端历史快照（清单对象）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSnapshot {
    pub key: String,
    pub uploaded_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRestoreFailure {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRestoreReport {
    pub ok: bool,
    pub at_ms: i64,
    pub duration_ms: i64,
    pub manifest_key: String,
    pub files_total: usize,
    pub restored: usize,
    pub unchanged: usize,
    pub failed: usize,
    pub bytes: u64,
    /// 覆盖前本机文件的备份目录（有覆盖时才创建）
    #[serde(default)]
    pub backup_dir: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failures: Vec<CloudRestoreFailure>,
}

pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_FILE)
}

pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_FILE)
}

pub fn restore_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(RESTORE_STATE_FILE)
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
    write_json_atomic(&config_path(data_dir), &cfg, "cloud.json")?;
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
    if let Some(v) = patch.auto_upload {
        cfg.auto_upload = v;
    }
    if let Some(v) = patch.auto_upload_interval_minutes {
        cfg.auto_upload_interval_minutes = v;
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
        auto_upload: cfg.auto_upload,
        auto_upload_interval_minutes: cfg.auto_upload_interval_minutes,
    }
}

pub fn load_state(data_dir: &Path) -> Option<CloudUploadReport> {
    let raw = fs::read_to_string(state_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn load_restore_state(data_dir: &Path) -> Option<CloudRestoreReport> {
    let raw = fs::read_to_string(restore_state_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_json_atomic(path: &Path, value: &impl Serialize, label: &str) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| format!("序列化{label}失败：{e}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建数据目录失败：{e}"))?;
    }
    kit_store::write_text_atomic(path, &text).map_err(|e| format!("写入{label}失败：{e}"))?;
    // 含凭证 / 备份记录的文件在 Unix 上只给属主读写（Windows 无对应简易语义，仍靠用户目录权限）。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn save_state(data_dir: &Path, report: &CloudUploadReport) -> Result<(), String> {
    write_json_atomic(&state_path(data_dir), report, "上传结果")
}

fn save_restore_state(data_dir: &Path, report: &CloudRestoreReport) -> Result<(), String> {
    write_json_atomic(&restore_state_path(data_dir), report, "恢复结果")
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

/// 签一个 GET（可带对象键与查询串）。返回 `(status, body)`。
fn signed_get(
    target: &S3Target,
    key: Option<&str>,
    query: &str,
) -> Result<(u16, Vec<u8>), (u16, String)> {
    let url = target.url_for(key, if query.is_empty() { None } else { Some(query) });
    let canonical_uri = target.canonical_uri(key);
    let (amz_date, _) = amz_dates(now_secs());
    let auth = sign_v4(
        "GET",
        &canonical_uri,
        query,
        &target.host,
        EMPTY_SHA256,
        &amz_date,
        &target.region,
        &target.access_key,
        &target.secret_key,
    );
    let resp = http_agent()
        .get(&url)
        .set("x-amz-date", &amz_date)
        .set("x-amz-content-sha256", EMPTY_SHA256)
        .set("authorization", &auth)
        .call();
    match resp {
        Ok(r) => {
            let status = r.status();
            let mut buf = Vec::new();
            r.into_reader()
                .read_to_end(&mut buf)
                .map_err(|e| (0, format!("读取响应失败：{e}")))?;
            Ok((status, buf))
        }
        Err(e) => Err(describe_ureq_error(e)),
    }
}

fn get_object(target: &S3Target, key: &str) -> Result<Vec<u8>, (u16, String)> {
    let (status, body) = signed_get(target, Some(key), "")?;
    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err((status, format!("HTTP {status}")))
    }
}

fn snapshot_key(prefix: &str, at_ms: i64) -> String {
    let (amz, _) = amz_dates((at_ms.max(0) as u64) / 1000);
    join_key(prefix, &format!("{MANIFESTS_DIR}/{amz}.json"))
}

fn manifest_prefix(prefix: &str) -> String {
    if prefix.trim_matches('/').is_empty() {
        format!("{MANIFESTS_DIR}/")
    } else {
        format!("{}/{MANIFESTS_DIR}/", prefix.trim_matches('/'))
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as u64 + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 从 `.../manifests/YYYYMMDDTHHMMSSZ.json` 的文件名解析毫秒时间；不是这个形状返回 0。
fn snapshot_time_ms(key: &str) -> i64 {
    let name = key.rsplit('/').next().unwrap_or(key);
    let stem = match name.strip_suffix(".json") {
        Some(s) => s,
        None => return 0,
    };
    if stem.len() != 16 || stem.as_bytes()[8] != b'T' || stem.as_bytes()[15] != b'Z' {
        return 0;
    }
    let num = |range: std::ops::Range<usize>| stem.get(range).and_then(|s| s.parse::<i64>().ok());
    let (Some(y), Some(m), Some(d), Some(h), Some(mi), Some(s)) = (
        num(0..4),
        num(4..6),
        num(6..8),
        num(9..11),
        num(11..13),
        num(13..15),
    ) else {
        return 0;
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return 0;
    }
    let days = days_from_civil(y, m as u32, d as u32);
    (days * 86_400 + h * 3600 + mi * 60 + s) * 1000
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn extract_xml_keys(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Key>") {
        rest = &rest[i + 5..];
        match rest.find("</Key>") {
            Some(j) => {
                out.push(xml_unescape(&rest[..j]));
                rest = &rest[j + 6..];
            }
            None => break,
        }
    }
    out
}

/// 列举 `<prefix>/manifests/` 下的历史快照清单（最多 1000 个，按新→旧）。
/// 需要 ListBucket 权限；只有上传权限的凭证仍可做「恢复最新」，不受影响。
pub fn list_snapshots(cfg: &CloudConfig) -> Result<Vec<CloudSnapshot>, String> {
    let target = S3Target::from_config(cfg)?;
    let p = manifest_prefix(&cfg.prefix);
    let query = format!("list-type=2&max-keys=1000&prefix={}", uri_encode_segment(&p));
    let (status, body) = signed_get(&target, None, &query).map_err(|(_, m)| m)?;
    if !(200..300).contains(&status) {
        return Err(format!("列举云端快照失败：HTTP {status}"));
    }
    let xml = String::from_utf8_lossy(&body);
    let mut snaps: Vec<CloudSnapshot> = extract_xml_keys(&xml)
        .into_iter()
        .filter(|k| k.starts_with(&p) && k.ends_with(".json"))
        .map(|key| {
            let uploaded_at_ms = snapshot_time_ms(&key);
            CloudSnapshot { key, uploaded_at_ms }
        })
        .collect();
    snaps.sort_by(|a, b| b.key.cmp(&a.key));
    Ok(snaps)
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

/// 内容寻址对象键（D159）：`<prefix>/objects/<sha 前 2 位>/<sha256>`。
///
/// 同一份内容在多次快照间共用一个对象，不同内容永远不会互相覆盖 —— 历史快照清单
/// 里的 `key` 因此始终指向它当时的字节，指定快照恢复不会拿到被后续上传覆盖的新版本。
fn object_key(prefix: &str, sha256_hex: &str) -> String {
    let shard = if sha256_hex.len() >= 2 {
        &sha256_hex[..2]
    } else {
        "00"
    };
    join_key(prefix, &format!("objects/{shard}/{sha256_hex}"))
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

/// 上传 `plugin-data/` 下所有文件 + 快照清单 + 最新清单（全部成功才写清单）。
pub fn upload(data_dir: &Path, cfg: &CloudConfig) -> CloudUploadReport {
    upload_with_trigger(data_dir, cfg, "manual")
}

pub fn upload_with_trigger(data_dir: &Path, cfg: &CloudConfig, trigger: &str) -> CloudUploadReport {
    let _gate = OPS_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let at_ms = now_ms();
    let started = Instant::now();
    let mut report = CloudUploadReport {
        at_ms,
        trigger: trigger.to_string(),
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
        let bytes = match fs::read(&f.abs) {
            Ok(b) => b,
            Err(e) => {
                // 读本地失败时还拿不到内容哈希，用相对路径拼一个可读的失败键
                let key = join_key(&cfg.prefix, &format!("plugin-data/{}", f.rel));
                report.failures.push(CloudFailure {
                    key,
                    error: format!("读取本地文件失败：{e}"),
                });
                continue;
            }
        };
        let sha = hex(&sha256(&bytes));
        let key = object_key(&cfg.prefix, &sha);
        match put_object(&target, &key, &bytes) {
            Ok(status) if (200..300).contains(&status) => {
                report.uploaded += 1;
                report.bytes += bytes.len() as u64;
                entries.push(json!({
                    "key": key,
                    "path": f.rel,
                    "size": bytes.len(),
                    "sha256": sha,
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

    let skey = snapshot_key(&cfg.prefix, at_ms);
    let manifest = json!({
        "schema": BACKUP_SCHEMA,
        "uploadedAtMs": at_ms,
        "hostVersion": env!("CARGO_PKG_VERSION"),
        "bucket": cfg.bucket,
        "prefix": cfg.prefix,
        "snapshot": skey,
        "fileCount": entries.len(),
        "totalBytes": report.bytes,
        "files": entries,
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap_or_default();

    // 先写历史快照清单，再写「最新」指针清单：恢复列表看到快照时它一定是完整的。
    match put_object(&target, &skey, &manifest_bytes) {
        Ok(status) if (200..300).contains(&status) => {
            report.snapshot_key = skey.clone();
        }
        Ok(status) => {
            report.error = Some(format!("快照清单 {skey} 写入失败：HTTP {status}"));
            report.duration_ms = started.elapsed().as_millis() as i64;
            let _ = save_state(data_dir, &report);
            return report;
        }
        Err((_, msg)) => {
            report.error = Some(format!("快照清单 {skey} 写入失败：{msg}"));
            report.duration_ms = started.elapsed().as_millis() as i64;
            let _ = save_state(data_dir, &report);
            return report;
        }
    }

    let mkey = manifest_key(&cfg.prefix);
    match put_object(&target, &mkey, &manifest_bytes) {
        Ok(status) if (200..300).contains(&status) => {
            report.manifest_key = mkey;
            report.ok = true;
        }
        Ok(status) => {
            report.error = Some(format!("最新清单写入失败：HTTP {status}"));
        }
        Err((_, msg)) => {
            report.error = Some(format!("最新清单写入失败：{msg}"));
        }
    }
    report.duration_ms = started.elapsed().as_millis() as i64;
    let _ = save_state(data_dir, &report);
    report
}

// ---------- 恢复（D159） ----------

struct ManifestEntry {
    path: String,
    key: String,
    sha256: String,
    size: u64,
}

fn parse_manifest(bytes: &[u8]) -> Result<Vec<ManifestEntry>, String> {
    let v: Value = serde_json::from_slice(bytes)
        .map_err(|e| format!("备份清单不是合法 JSON：{e}"))?;
    let schema = v.get("schema").and_then(|x| x.as_str()).unwrap_or("");
    if schema != BACKUP_SCHEMA {
        return Err(format!("不支持的备份清单格式：{schema}（期望 {BACKUP_SCHEMA}）"));
    }
    let arr = v
        .get("files")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "备份清单缺少 files 数组".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let path = item
            .get("path")
            .and_then(|x| x.as_str())
            .ok_or_else(|| format!("备份清单第 {} 项缺少 path", i + 1))?;
        let key = item
            .get("key")
            .and_then(|x| x.as_str())
            .ok_or_else(|| format!("备份清单第 {} 项缺少 key", i + 1))?;
        let sha256 = item
            .get("sha256")
            .and_then(|x| x.as_str())
            .ok_or_else(|| format!("备份清单第 {} 项缺少 sha256", i + 1))?;
        let size = item
            .get("size")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| format!("备份清单第 {} 项缺少 size", i + 1))?;
        out.push(ManifestEntry {
            path: path.to_string(),
            key: key.to_string(),
            sha256: sha256.to_lowercase(),
            size,
        });
    }
    Ok(out)
}

/// 清单里的相对路径只允许普通路径段：拒绝绝对路径、`..`、盘符、反斜杠。
fn validate_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Err("路径为空".into());
    }
    if rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.contains("//")
        || rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("不安全路径：{rel}"));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(p) => out.push(p),
            _ => return Err(format!("不安全路径：{rel}")),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("路径为空".into());
    }
    Ok(out)
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!(
        ".{name}.cloudtmp-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let written = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("写临时文件失败：{e}"));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换文件失败：{e}"));
    }
    Ok(())
}

/// 从对象存储恢复一个快照（`manifest_key_override = None` 表示最新 `backup-manifest.json`）。
///
/// 两步走保证不拿坏数据覆盖在用文件：
/// 1. 先全部下载到暂存目录并逐个校验清单里的 `size` 与 `sha256`；**任何一个失败就中止，本机数据一字不动**。
/// 2. 全部通过后，先把要被覆盖的现有文件复制到 `cloud-pre-restore-<ts>/plugin-data/...` 留底，
///    再逐个原子替换（内容相同的跳过）；不会删除本机多出来的文件。
pub fn restore(
    data_dir: &Path,
    cfg: &CloudConfig,
    manifest_key_override: Option<&str>,
) -> CloudRestoreReport {
    let _gate = OPS_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let at_ms = now_ms();
    let started = Instant::now();
    let mut report = CloudRestoreReport {
        at_ms,
        manifest_key: manifest_key_override.unwrap_or("").to_string(),
        ..Default::default()
    };
    if let Err(e) = restore_inner(data_dir, cfg, manifest_key_override, &mut report, at_ms) {
        report.error = Some(e);
    }
    report.failed = report.failures.len();
    if report.failed > 0 && report.error.is_none() {
        report.error = Some(format!("{} 个文件恢复失败", report.failed));
    }
    report.ok = report.error.is_none() && report.failed == 0;
    report.duration_ms = started.elapsed().as_millis() as i64;
    let _ = save_restore_state(data_dir, &report);
    report
}

fn restore_inner(
    data_dir: &Path,
    cfg: &CloudConfig,
    manifest_key_override: Option<&str>,
    report: &mut CloudRestoreReport,
    at_ms: i64,
) -> Result<(), String> {
    let target = S3Target::from_config(cfg)?;
    let key = manifest_key_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| manifest_key(&cfg.prefix));
    report.manifest_key = key.clone();

    let mbytes = get_object(&target, &key).map_err(|(_, m)| format!("下载备份清单失败：{m}"))?;
    let entries = parse_manifest(&mbytes)?;
    report.files_total = entries.len();

    let plugin_root = data_dir.join("plugin-data");
    let staging = data_dir.join(format!(".cloud-restore-staging-{at_ms}"));
    fs::create_dir_all(&staging).map_err(|e| format!("建暂存目录失败：{e}"))?;

    let mut staged: Vec<(String, PathBuf)> = Vec::new();
    for e in &entries {
        let rel = match validate_rel_path(&e.path) {
            Ok(p) => p,
            Err(msg) => {
                report.failures.push(CloudRestoreFailure {
                    path: e.path.clone(),
                    error: msg,
                });
                continue;
            }
        };
        let bytes = match get_object(&target, &e.key) {
            Ok(b) => b,
            Err((_, msg)) => {
                report.failures.push(CloudRestoreFailure {
                    path: e.path.clone(),
                    error: format!("下载失败：{msg}"),
                });
                continue;
            }
        };
        if bytes.len() as u64 != e.size {
            report.failures.push(CloudRestoreFailure {
                path: e.path.clone(),
                error: format!("大小不符：清单 {}，实际 {}", e.size, bytes.len()),
            });
            continue;
        }
        let got = hex(&sha256(&bytes));
        if got != e.sha256 {
            report.failures.push(CloudRestoreFailure {
                path: e.path.clone(),
                error: format!("sha256 不符：清单 {}，实际 {got}", e.sha256),
            });
            continue;
        }
        let sp = staging.join(&rel);
        if let Some(parent) = sp.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                report.failures.push(CloudRestoreFailure {
                    path: e.path.clone(),
                    error: format!("建暂存子目录失败：{err}"),
                });
                continue;
            }
        }
        if let Err(err) = fs::write(&sp, &bytes) {
            report.failures.push(CloudRestoreFailure {
                path: e.path.clone(),
                error: format!("写暂存文件失败：{err}"),
            });
            continue;
        }
        staged.push((e.path.clone(), rel));
    }

    if !report.failures.is_empty() {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!(
            "{} 个文件下载或校验失败，未改动本机数据",
            report.failures.len()
        ));
    }

    // 覆盖前把会被改动的现有文件留底（在动任何在用文件之前完成；失败即中止）。
    let backup_root = data_dir.join(format!("cloud-pre-restore-{at_ms}"));
    let mut backup_used = false;
    for (_, rel) in &staged {
        let live = plugin_root.join(rel);
        if live.is_file() {
            // 内容相同的文件不会被改动，也就不必留底（否则幂等恢复也会堆一份备份目录）。
            let staged_path = staging.join(rel);
            if let (Ok(old), Ok(new)) = (fs::read(&live), fs::read(&staged_path)) {
                if old == new {
                    continue;
                }
            }
            let dst = backup_root.join("plugin-data").join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    let _ = fs::remove_dir_all(&staging);
                    format!("建预恢复备份目录失败：{e}")
                })?;
            }
            fs::copy(&live, &dst).map_err(|e| {
                let _ = fs::remove_dir_all(&staging);
                format!("预恢复备份 {} 失败：{e}", live.display())
            })?;
            backup_used = true;
        }
    }
    if backup_used {
        report.backup_dir = Some(backup_root.display().to_string());
    }

    for (path_label, rel) in &staged {
        let sp = staging.join(rel);
        let live = plugin_root.join(rel);
        let new_bytes = match fs::read(&sp) {
            Ok(b) => b,
            Err(e) => {
                report.failures.push(CloudRestoreFailure {
                    path: path_label.clone(),
                    error: format!("读取暂存文件失败：{e}"),
                });
                continue;
            }
        };
        let same = fs::read(&live).map(|old| old == new_bytes).unwrap_or(false);
        if same {
            report.unchanged += 1;
            continue;
        }
        match write_bytes_atomic(&live, &new_bytes) {
            Ok(()) => {
                report.restored += 1;
                report.bytes += new_bytes.len() as u64;
            }
            Err(e) => report.failures.push(CloudRestoreFailure {
                path: path_label.clone(),
                error: e,
            }),
        }
    }
    let _ = fs::remove_dir_all(&staging);
    if report.failures.is_empty() {
        Ok(())
    } else {
        Err(format!("{} 个文件写回失败", report.failures.len()))
    }
}

// ---------- 自动上传（D159） ----------

/// 到点判定（纯函数，便于单测）：没有上传记录 → 立刻到期；
/// 否则距上次尝试（无论成败）超过间隔才再次到期。
pub fn auto_upload_due(state: Option<&CloudUploadReport>, now_ms: i64, interval_minutes: u64) -> bool {
    let interval_ms = interval_minutes.max(1) as i64 * 60_000;
    match state {
        None => true,
        Some(r) => now_ms.saturating_sub(r.at_ms) >= interval_ms,
    }
}

/// 后台自动上传线程（桌面宿主 / 应用壳启动时调用一次）。
/// 每 5 秒看一眼配置与上次上传时间；只在 `autoUpload` 开启且到期时执行。
/// 失败的尝试也写 `cloud-state.json`（含 atMs），所以不会每 5 秒重试打爆端点。
pub fn spawn_auto_uploader(data_dir: PathBuf) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("landc-cloud-auto".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            loop {
                let cfg = load_config(&data_dir).unwrap_or_default();
                if cfg.auto_upload {
                    let state = load_state(&data_dir);
                    if auto_upload_due(
                        state.as_ref(),
                        now_ms(),
                        cfg.auto_upload_interval_minutes,
                    ) {
                        let _ = upload_with_trigger(&data_dir, &cfg, "auto");
                    }
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        })
        .expect("启动自动上传线程失败")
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
            auto_upload: false,
            auto_upload_interval_minutes: 30,
        };
        let p = CloudConfigPatch {
            secret_access_key: Some(String::new()),
            path_style: Some(false),
            ..Default::default()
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

    #[test]
    fn snapshot_key_roundtrips_time() {
        let ms = 1_797_767_662_000; // 2026-12-20T11:54:22Z
        let key = snapshot_key("p", ms);
        assert!(key.starts_with("p/manifests/") && key.ends_with(".json"));
        let secs = ms / 1000 * 1000;
        assert_eq!(snapshot_time_ms(&key), secs);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 20), 20_807);
        assert_eq!(snapshot_time_ms("p/manifests/not-a-time.json"), 0);
    }

    #[test]
    fn manifest_parsing_and_path_safety() {
        let good = json!({
            "schema": BACKUP_SCHEMA,
            "files": [
                {"path": "landc.note/a.json", "key": "p/plugin-data/landc.note/a.json", "size": 1, "sha256": "AA"},
            ]
        });
        let es = parse_manifest(&serde_json::to_vec(&good).unwrap()).unwrap();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].sha256, "aa");
        assert!(parse_manifest(b"{}").is_err());
        let bad_schema = json!({"schema": "other", "files": []});
        assert!(parse_manifest(&serde_json::to_vec(&bad_schema).unwrap()).is_err());

        assert!(validate_rel_path("landc.note/notes/a.json").is_ok());
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a\\..\\x", "C:/x", "a//b/./c"] {
            // 普通路径 `a/b` 允许；含 `.` 段 / `..` / 根 / 盘符 / 反斜杠一律拒
            let ok = validate_rel_path(bad).is_ok();
            assert!(!ok, "应拒绝不安全路径：{bad:?}");
        }
    }

    #[test]
    fn xml_keys_unescape_and_filter() {
        let xml = "<ListBucketResult><Contents><Key>p/manifests/20261220T120000Z.json</Key></Contents>\
                   <Contents><Key>p/manifests/a&amp;b.json</Key></Contents></ListBucketResult>";
        let keys = extract_xml_keys(xml);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[1], "p/manifests/a&b.json");
    }

    #[test]
    fn auto_upload_due_logic() {
        assert!(auto_upload_due(None, 1_000, 30));
        let r = CloudUploadReport {
            at_ms: 1_000,
            ok: true,
            ..Default::default()
        };
        assert!(!auto_upload_due(Some(&r), 1_000 + 29 * 60_000, 30));
        assert!(auto_upload_due(Some(&r), 1_000 + 30 * 60_000, 30));
        // 间隔 0 会被 normalize 成默认 30；纯函数也夹到至少 1 分钟
        assert!(!auto_upload_due(Some(&r), 1_000 + 59_999, 0));
        assert!(auto_upload_due(Some(&r), 1_000 + 60_000, 0));
    }

    #[test]
    fn auto_interval_normalized() {
        let mut c = CloudConfig {
            auto_upload: true,
            auto_upload_interval_minutes: 0,
            ..Default::default()
        };
        c.normalize();
        assert_eq!(c.auto_upload_interval_minutes, 30);
        let mut c2 = CloudConfig {
            auto_upload_interval_minutes: 99_999,
            ..Default::default()
        };
        c2.normalize();
        assert_eq!(c2.auto_upload_interval_minutes, 10_080);
    }

    #[test]
    fn object_key_is_content_addressed() {
        assert_eq!(
            object_key("p", "abcdef0123"),
            "p/objects/ab/abcdef0123"
        );
        assert_eq!(object_key("", "abcdef0123"), "objects/ab/abcdef0123");
        assert_eq!(object_key("p/", "x"), "p/objects/00/x");
    }
}
