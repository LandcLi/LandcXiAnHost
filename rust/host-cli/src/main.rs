//! Landc XiAn Host 的命令行：插件纳管。
//!
//! 它和桌面宿主**共用同一份**纳管代码（`host-runtime`），差别只有两点：
//! 没有窗口（注入 `NoWindows`）、参数从 argv 来。所以 CLI 装的东西，
//! 双击宿主就能看到；宿主改的授权，CLI 也读得到。
//!
//! 默认数据目录与桌面宿主相同（`%APPDATA%\landc.xian.host` / `~/.local/share/landc.xian.host`）。
//! 想操作别的目录（比如 CI 里的临时库）就传 `--data-dir`。
//!
//! 退出码：0 成功；1 操作失败；2 用法错误；3 找不到目标（插件/文件）。

use host_core::grant::Consent;
use host_runtime::cloud::{self, CloudConfigPatch};
use host_runtime::{PluginManager, PluginSummary};
use std::path::PathBuf;

fn default_data_dir() -> PathBuf {
    // 与桌面宿主的 `app_data_dir()` 同一处：tauri 在 Windows 上就是 %APPDATA%\<identifier>，
    // identifier 是 `landc.xian.host`；Linux 是 XDG_DATA_HOME，macOS 是 Application Support。
    dirs::data_dir()
        .unwrap_or_default()
        .join("landc.xian.host")
}

fn usage() {
    eprintln!(
        "landc-xian-cli — Landc XiAn Host 插件纳管

用法：
  landc-xian-cli <命令> [参数] [--data-dir <目录>] [--json]

命令：
  list                              列出插件（id / 版本 / 加载态 / 授权 / 自动加载）
  info <id>                         详情：manifest、依赖、被依赖、数据目录
  install <zip>                     安装插件包（与界面同一条路径）
  uninstall <id> [--force] [--purge-data]
                                    卸载；有插件依赖它时默认拒绝
  enable <id>                       启动时自动加载
  disable <id>                      启动时不自动加载（按需）
  consent <id>                      查看授权状态
  consent <id> --grant | --deny     记录授权决定（首装必须过一次闸门）
  invoke <id> <method> [json参数]   调插件方法，打印信封 JSON
  cloud show                        查看上云配置（密钥打码）、上次上传与恢复结果
  cloud set [选项]                  写 S3 兼容对象存储配置（可只改其中几项）
      --endpoint <url> --region <r> --bucket <b>
      --access-key <id> --secret-key <secret>
      --prefix <p> [--path-style|--no-path-style]
      [--auto-upload|--no-auto-upload] [--auto-interval <分钟>]
  cloud test                        往桶里 PUT 一个探测对象，验证凭证与连通性
  cloud upload                      把 plugin-data/ 快照上传到对象存储（写快照 + 最新清单）
  cloud list                        列出云端历史快照
  cloud restore [--snapshot <key>]  从云端恢复（不指定 = 最新）；先全量校验 sha256 再写回
  version                           打印宿主版本与数据目录

全局参数：
  --data-dir <目录>   默认 {data_dir}
  --json              机器可读输出（list / info / consent / invoke / cloud）",
        data_dir = default_data_dir().display()
    );
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() {
        usage();
        std::process::exit(2);
    }

    // 全局参数先摘出来，剩下的就是命令与位置参数。
    let mut pos: Vec<String> = Vec::new();
    let mut data_dir: Option<PathBuf> = None;
    let mut json = false;
    let mut force = false;
    let mut purge_data = false;
    let mut grant: Option<bool> = None;
    let mut cloud_endpoint: Option<String> = None;
    let mut cloud_region: Option<String> = None;
    let mut cloud_bucket: Option<String> = None;
    let mut cloud_access_key: Option<String> = None;
    let mut cloud_secret_key: Option<String> = None;
    let mut cloud_prefix: Option<String> = None;
    let mut cloud_path_style: Option<bool> = None;
    let mut cloud_auto_upload: Option<bool> = None;
    let mut cloud_auto_interval: Option<u64> = None;
    let mut cloud_snapshot: Option<String> = None;

    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--data-dir" => {
                i += 1;
                match raw.get(i) {
                    Some(v) => data_dir = Some(PathBuf::from(v)),
                    None => {
                        eprintln!("--data-dir 后面要跟一个目录");
                        std::process::exit(2);
                    }
                }
            }
            "--json" => json = true,
            "--force" => force = true,
            "--purge-data" => purge_data = true,
            "--grant" => grant = Some(true),
            "--deny" => grant = Some(false),
            // cloud set 的参数（值紧跟其后）
            "--endpoint" | "--region" | "--bucket" | "--access-key" | "--secret-key"
            | "--prefix" => {
                let flag = raw[i].clone();
                i += 1;
                let Some(v) = raw.get(i).cloned() else {
                    eprintln!("{flag} 后面要跟一个值");
                    std::process::exit(2);
                };
                match flag.as_str() {
                    "--endpoint" => cloud_endpoint = Some(v),
                    "--region" => cloud_region = Some(v),
                    "--bucket" => cloud_bucket = Some(v),
                    "--access-key" => cloud_access_key = Some(v),
                    "--secret-key" => cloud_secret_key = Some(v),
                    _ => cloud_prefix = Some(v),
                }
            }
            "--path-style" => cloud_path_style = Some(true),
            "--no-path-style" => cloud_path_style = Some(false),
            "--auto-upload" => cloud_auto_upload = Some(true),
            "--no-auto-upload" => cloud_auto_upload = Some(false),
            "--auto-interval" => {
                i += 1;
                match raw.get(i).and_then(|v| v.parse::<u64>().ok()) {
                    Some(v) => cloud_auto_interval = Some(v),
                    None => {
                        eprintln!("--auto-interval 后面要跟一个正整数（分钟）");
                        std::process::exit(2);
                    }
                }
            }
            "--snapshot" | "--manifest" => {
                i += 1;
                match raw.get(i).cloned() {
                    Some(v) => cloud_snapshot = Some(v),
                    None => {
                        eprintln!("{} 后面要跟清单对象键", raw[i - 1]);
                        std::process::exit(2);
                    }
                }
            }
            "-h" | "--help" | "help" => {
                usage();
                std::process::exit(0);
            }
            other => pos.push(other.to_string()),
        }
        i += 1;
    }

    let dir = data_dir.clone().unwrap_or_else(default_data_dir);
    if !dir.is_dir() {
        // 不自动创建空库：那会让人以为「宿主还没跑过」是「插件都丢了」。
        eprintln!("数据目录不存在：{}", dir.display());
        eprintln!("提示：先跑一次桌面宿主（它会建目录），或用 --data-dir 指到别处。");
        std::process::exit(3);
    }

    let mgr = PluginManager::headless(dir.clone());
    let cmd = pos.first().map(|s| s.as_str()).unwrap_or("");

    let code = match cmd {
        "version" => {
            if json {
                print_json(&serde_json::json!({
                    "hostVersion": mgr.host_version(),
                    "dataDir": dir.display().to_string(),
                }));
            } else {
                println!("宿主版本：{}", mgr.host_version());
                println!("数据目录：{}", dir.display());
            }
            0
        }
        "list" => cmd_list(&mgr, &dir, json),
        "info" => match pos.get(1) {
            Some(id) => cmd_info(&mgr, id, json),
            None => {
                eprintln!("info 需要插件 id");
                2
            }
        },
        "install" => match pos.get(1) {
            Some(zip) => cmd_install(&mgr, zip, json),
            None => {
                eprintln!("install 需要 zip 路径");
                2
            }
        },
        "uninstall" => match pos.get(1) {
            Some(id) => cmd_uninstall(&mgr, id, force, purge_data, json),
            None => {
                eprintln!("uninstall 需要插件 id");
                2
            }
        },
        "enable" | "disable" => match pos.get(1) {
            Some(id) => cmd_autoload(&mgr, id, cmd == "enable", json),
            None => {
                eprintln!("{cmd} 需要插件 id");
                2
            }
        },
        "consent" => match pos.get(1) {
            Some(id) => cmd_consent(&mgr, id, grant, json),
            None => {
                eprintln!("consent 需要插件 id");
                2
            }
        },
        "invoke" => match (pos.get(1), pos.get(2)) {
            (Some(id), Some(method)) => {
                let params = pos.get(3).cloned().unwrap_or_else(|| "null".into());
                cmd_invoke(&mgr, id, method, &params, json)
            }
            _ => {
                eprintln!("invoke 需要 <id> <method> [json参数]");
                2
            }
        },
        "cloud" => match pos.get(1).map(|s| s.as_str()) {
            None | Some("show") => cmd_cloud_show(&dir, json),
            Some("set") => cmd_cloud_set(
                &dir,
                json,
                CloudConfigPatch {
                    endpoint: cloud_endpoint,
                    region: cloud_region,
                    bucket: cloud_bucket,
                    access_key_id: cloud_access_key,
                    secret_access_key: cloud_secret_key,
                    prefix: cloud_prefix,
                    path_style: cloud_path_style,
                    auto_upload: cloud_auto_upload,
                    auto_upload_interval_minutes: cloud_auto_interval,
                },
            ),
            Some("test") => cmd_cloud_test(&dir, json),
            Some("upload") => cmd_cloud_upload(&dir, json),
            Some("list") => cmd_cloud_list(&dir, json),
            Some("restore") => cmd_cloud_restore(&dir, json, cloud_snapshot.as_deref()),
            Some(other) => {
                eprintln!("未知 cloud 子命令：{other}（可用 show / set / test / upload / list / restore）");
                2
            }
        },
        other => {
            eprintln!("未知命令：{other}");
            usage();
            2
        }
    };
    std::process::exit(code);
}

fn print_json(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".into()));
}

/// 授权状态的一行摘要：`granted` / `denied` / `needed(+fs:write,kv:*)`。
fn consent_brief(c: &Consent) -> String {
    match c {
        Consent::Granted => "granted".into(),
        Consent::Denied { .. } => "denied".into(),
        Consent::Needed { added, .. } => {
            if added.is_empty() {
                "needed".into()
            } else {
                format!("needed(+{})", added.join(","))
            }
        }
    }
}

fn summary_row(s: &PluginSummary, consent: &str) -> serde_json::Value {
    serde_json::json!({
        "id": s.manifest.id,
        "name": s.manifest.name,
        "version": s.manifest.version,
        "abi": s.manifest.abi,
        "loaded": s.loaded,
        "running": s.running,
        "consent": consent,
        "path": s.installed_path,
    })
}

fn cmd_list(mgr: &PluginManager, dir: &std::path::Path, json: bool) -> i32 {
    let list = mgr.list_installed();
    if list.is_empty() {
        if json {
            print_json(&serde_json::json!({ "plugins": [] }));
        } else {
            println!("没有已安装的插件。用 `install <zip>` 装一个。");
        }
        return 0;
    }

    let mut rows = Vec::new();
    for s in &list {
        // 授权读失败不该让整张表消失：那会把「一个插件的 grants 坏了」
        // 变成「所有插件都没了」。降级成 `?`，货真价实的错误留给 info。
        let c = mgr
            .consent_of(&s.manifest.id)
            .map(|c| consent_brief(&c))
            .unwrap_or_else(|_| "?".into());
        rows.push(summary_row(s, &c));
    }

    if json {
        print_json(&serde_json::json!({ "plugins": rows }));
        return 0;
    }

    println!(
        "{:<24} {:<10} {:<8} {:<8} {:<16} {}",
        "ID", "版本", "加载", "运行", "授权", "自动加载"
    );
    for (s, row) in list.iter().zip(rows.iter()) {
        let auto = mgr.get_effective_autoload(&s.manifest.id);
        println!(
            "{:<24} {:<10} {:<8} {:<8} {:<16} {}",
            s.manifest.id,
            s.manifest.version,
            if s.loaded { "是" } else { "否" },
            if s.running { "是" } else { "否" },
            row["consent"].as_str().unwrap_or("?"),
            if auto { "是" } else { "否" },
        );
    }
    println!("\n共 {} 个插件（数据目录：{}）", list.len(), dir.display());
    // 这一句必须有：CLI 是短命进程，上一个命令加载的实例随进程退出就没了。
    // 不解释的话，「加载/运行 = 否」会被读成「插件坏了」，而它可能刚在
    // 上一个命令里成功跑过一次。
    println!("注：命令行每次都是一个新进程，`加载/运行` 只反映**本次调用内**是否加载过，");
    println!("    不代表插件的运行状态（那由桌面宿主持有）。");
    0
}

fn cmd_info(mgr: &PluginManager, id: &str, json: bool) -> i32 {
    let d = match mgr.get_detail(id) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("找不到插件 {id}：{}", e.message);
            return 3;
        }
    };
    let consent = mgr.consent_of(id);
    let consent_txt = consent
        .as_ref()
        .map(consent_brief)
        .unwrap_or_else(|_| "?".into());

    if json {
        print_json(&serde_json::json!({
            "manifest": d.manifest,
            "installedPath": d.installed_path,
            "dataPath": d.data_path,
            "dataSize": d.data_size,
            "loaded": d.loaded,
            "running": d.running,
            "hostVersion": d.host_version,
            "userAutoLoad": d.user_auto_load,
            "effectiveAutoLoad": d.effective_auto_load,
            "consent": consent_txt,
            "dependencies": d.dependencies.iter().map(|x| serde_json::json!({
                "id": x.id, "constraint": x.constraint,
                "installedVersion": x.installed_version, "satisfied": x.satisfied,
            })).collect::<Vec<_>>(),
            "dependents": d.dependents.iter().map(|x| serde_json::json!({
                "id": x.id, "constraint": x.constraint, "name": x.name,
            })).collect::<Vec<_>>(),
        }));
        return 0;
    }

    println!("{} ({})  v{}", d.manifest.name, d.manifest.id, d.manifest.version);
    println!("  描述    ：{}", d.manifest.description);
    println!("  ABI     ：v{}", d.manifest.abi);
    println!(
        "  加载/运行：{} / {}（本次命令行进程内；退出后即释放）",
        d.loaded, d.running
    );
    println!("  授权    ：{consent_txt}");
    println!(
        "  自动加载：{}（用户覆盖：{}）",
        d.effective_auto_load,
        d.user_auto_load.map(|v| v.to_string()).unwrap_or_else(|| "未设置".into())
    );
    println!("  宿主版本：{}（minHostVersion {}）", d.host_version, d.manifest.min_host_version);
    println!("  安装目录：{}", d.installed_path);
    println!("  数据目录：{}（{}）", d.data_path, human_size(d.data_size));

    if !d.dependencies.is_empty() {
        println!("  依赖：");
        for x in &d.dependencies {
            println!(
                "    {} {} -> {}  {}",
                x.id,
                x.constraint,
                x.installed_version.clone().unwrap_or_else(|| "未安装".into()),
                if x.satisfied { "✓" } else { "✗" }
            );
        }
    }
    if !d.dependents.is_empty() {
        println!("  被依赖：");
        for x in &d.dependents {
            println!("    {} ({}) {}", x.id, x.name, x.constraint);
        }
    }
    if !d.manifest.exports.is_empty() {
        println!("  导出方法：");
        for e in &d.manifest.exports {
            println!("    {:<20} {}", e.name, e.description);
        }
    }
    0
}

fn human_size(n: u64) -> String {
    const K: u64 = 1024;
    if n < K {
        format!("{n} B")
    } else if n < K * K {
        format!("{:.1} KB", n as f64 / K as f64)
    } else if n < K * K * K {
        format!("{:.1} MB", n as f64 / (K * K) as f64)
    } else {
        format!("{:.2} GB", n as f64 / (K * K * K) as f64)
    }
}

fn cmd_install(mgr: &PluginManager, zip: &str, json: bool) -> i32 {
    if !std::path::Path::new(zip).is_file() {
        eprintln!("文件不存在：{zip}");
        return 3;
    }
    match mgr.install_from_zip(zip) {
        Ok(m) => {
            if json {
                print_json(&serde_json::json!({
                    "installed": true, "id": m.id, "name": m.name,
                    "version": m.version, "abi": m.abi,
                }));
            } else {
                println!("已安装 {} ({}) v{}", m.name, m.id, m.version);
                println!("下一步：`consent {}` 查看要授权什么，`consent {} --grant` 放行后才会被加载。", m.id, m.id);
            }
            0
        }
        Err(e) => {
            eprintln!("安装失败：{}", e.message);
            1
        }
    }
}

fn cmd_uninstall(mgr: &PluginManager, id: &str, force: bool, purge: bool, json: bool) -> i32 {
    if !mgr.is_installed(id) && !force {
        eprintln!("没有装 {id}。");
        return 3;
    }
    match mgr.uninstall(id, purge, force) {
        Ok(()) => {
            if json {
                print_json(&serde_json::json!({
                    "uninstalled": true, "id": id, "purgedData": purge,
                }));
            } else {
                println!("已卸载 {id}{}", if purge { "（数据已一并删除）" } else { "" });
            }
            0
        }
        Err(e) => {
            // 依赖者拦下时，把「谁挡住了」原样带出来 —— 这句话是 core 拼的，
            // 不要在这里重新判断一遍依赖图（那会变成第二份实现）。
            eprintln!("卸载失败：{e}");
            1
        }
    }
}

fn cmd_autoload(mgr: &PluginManager, id: &str, enable: bool, json: bool) -> i32 {
    if !mgr.is_installed(id) {
        eprintln!("没有装 {id}。");
        return 3;
    }
    match mgr.apply_autoload_change(id, Some(enable)) {
        Ok(loaded) => {
            if json {
                print_json(&serde_json::json!({
                    "id": id, "autoLoad": enable, "loadedNow": loaded,
                }));
            } else {
                println!(
                    "{} 的启动自动加载已设为：{}{}",
                    id,
                    if enable { "开" } else { "关" },
                    if enable && loaded { "（已立即加载）" } else { "" }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("设置失败：{e}");
            1
        }
    }
}

fn cmd_consent(mgr: &PluginManager, id: &str, decide: Option<bool>, json: bool) -> i32 {
    if let Some(allow) = decide {
        return match mgr.decide_consent(id, allow) {
            Ok(c) => {
                if json {
                    print_json(&serde_json::json!({
                        "id": id, "consent": consent_brief(&c),
                    }));
                } else {
                    println!(
                        "{} 的授权已记录为：{}",
                        id,
                        if allow { "允许" } else { "拒绝" }
                    );
                    if allow {
                        println!("提示：允许后会在下一次 invoke / 宿主启动时加载。");
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("记录授权失败：{}", e.message);
                1
            }
        };
    }

    match mgr.consent_of(id) {
        Ok(c) => {
            if json {
                let detail = match &c {
                    Consent::Needed { added, removed } => serde_json::json!({
                        "state": "needed", "added": added, "removed": removed,
                    }),
                    Consent::Granted => serde_json::json!({ "state": "granted" }),
                    Consent::Denied { decided_at_unix } => serde_json::json!({
                        "state": "denied", "decidedAtUnix": decided_at_unix,
                    }),
                };
                print_json(&serde_json::json!({ "id": id, "consent": detail }));
                return 0;
            }
            match c {
                Consent::Granted => println!("{id}：已授权（权限指纹一致）"),
                Consent::Denied { decided_at_unix } => {
                    println!("{id}：曾被拒绝（{}）。要改主意：`consent {id} --grant`", decided_at_unix)
                }
                Consent::Needed { added, removed } => {
                    println!("{id}：需要询问");
                    if !added.is_empty() {
                        println!("  新增/全量声明：{}", added.join(", "));
                    }
                    if !removed.is_empty() {
                        println!("  已移除：{}", removed.join(", "));
                    }
                    println!("  放行：`consent {id} --grant`　拒绝：`consent {id} --deny`");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("读授权失败：{}", e.message);
            3
        }
    }
}

fn cmd_invoke(mgr: &PluginManager, id: &str, method: &str, params: &str, json: bool) -> i32 {
    let p: serde_json::Value = match serde_json::from_str(params) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数不是合法 JSON：{e}");
            return 2;
        }
    };
    let env = mgr.invoke(id, method, p);
    if json {
        print_json(&serde_json::to_value(&env).unwrap_or(serde_json::Value::Null));
    } else if env.ok {
        println!(
            "{}",
            serde_json::to_string_pretty(&env.data.clone().unwrap_or(serde_json::Value::Null))
                .unwrap_or_default()
        );
    } else {
        match env.error {
            Some(e) => eprintln!("调用失败 [{}] {}", e.code, e.message),
            None => eprintln!("调用失败（宿主没给错误详情）"),
        }
    }
    if env.ok {
        0
    } else {
        1
    }
}

// ---------- 上云（D158） ----------

fn cmd_cloud_show(dir: &std::path::Path, json: bool) -> i32 {
    let cfg = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let v = cloud::view(&cfg);
    let state = cloud::load_state(dir);
    let restore_state = cloud::load_restore_state(dir);
    if json {
        print_json(&serde_json::json!({
            "config": v, "lastUpload": state, "lastRestore": restore_state
        }));
        return 0;
    }
    let dash = |s: &str| if s.is_empty() { "（未设置）".to_string() } else { s.to_string() };
    println!("Endpoint  ：{}", dash(&v.endpoint));
    println!("Region    ：{}", dash(&v.region));
    println!("Bucket    ：{}", dash(&v.bucket));
    println!("AccessKey ：{}", dash(&v.access_key_id));
    println!("Secret    ：{}", if v.has_secret { "已保存（不显示）" } else { "未设置" });
    println!("Prefix    ：{}", dash(&v.prefix));
    println!("PathStyle ：{}", if v.path_style { "是" } else { "否（virtual-hosted）" });
    println!(
        "自动上传  ：{}（每 {} 分钟）",
        if v.auto_upload { "开启" } else { "关闭" },
        v.auto_upload_interval_minutes
    );
    match state {
        Some(r) => {
            println!(
                "上次上传  ：{}[{}]  已上传 {} 个 / {} 字节，失败 {} 个，耗时 {} ms（atMs={}）",
                if r.ok { "成功" } else { "失败" },
                if r.trigger.is_empty() { "manual" } else { &r.trigger },
                r.uploaded,
                r.bytes,
                r.failed,
                r.duration_ms,
                r.at_ms
            );
            if let Some(e) = &r.error {
                println!("  错误    ：{e}");
            }
        }
        None => println!("上次上传  ：还没有上传记录"),
    }
    match restore_state {
        Some(r) => {
            println!(
                "上次恢复  ：{}  清单 {}，写回 {} 个 / 未变 {} 个 / 失败 {} 个，耗时 {} ms",
                if r.ok { "成功" } else { "失败" },
                r.manifest_key,
                r.restored,
                r.unchanged,
                r.failed,
                r.duration_ms
            );
            if let Some(e) = &r.error {
                println!("  错误    ：{e}");
            }
            if let Some(b) = &r.backup_dir {
                println!("  覆盖前备份：{b}");
            }
        }
        None => println!("上次恢复  ：还没有恢复记录"),
    }
    0
}

fn cmd_cloud_set(dir: &std::path::Path, json: bool, patch: CloudConfigPatch) -> i32 {
    let any = patch.endpoint.is_some()
        || patch.region.is_some()
        || patch.bucket.is_some()
        || patch.access_key_id.is_some()
        || patch.secret_access_key.is_some()
        || patch.prefix.is_some()
        || patch.path_style.is_some()
        || patch.auto_upload.is_some()
        || patch.auto_upload_interval_minutes.is_some();
    if !any {
        eprintln!("cloud set 至少要给一个参数（--endpoint / --region / --bucket / --access-key / --secret-key / --prefix / --path-style / --auto-upload / --auto-interval）");
        return 2;
    }
    let cur = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let next = cloud::apply_patch(cur, patch);
    let saved = match cloud::save_config(dir, &next) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if json {
        print_json(&serde_json::to_value(cloud::view(&saved)).unwrap_or_default());
    } else {
        println!("已保存 {}", cloud::config_path(dir).display());
    }
    0
}

fn cmd_cloud_test(dir: &std::path::Path, json: bool) -> i32 {
    let cfg = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let r = cloud::test_connection(&cfg);
    if json {
        print_json(&serde_json::to_value(&r).unwrap_or_default());
    } else if r.ok {
        println!("{}", r.message);
    } else {
        eprintln!("{}", r.message);
    }
    if r.ok { 0 } else { 1 }
}

fn cmd_cloud_upload(dir: &std::path::Path, json: bool) -> i32 {
    let cfg = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let r = cloud::upload(dir, &cfg);
    if json {
        print_json(&serde_json::to_value(&r).unwrap_or_default());
    } else {
        println!(
            "{}：上传 {} 个文件 / {} 字节，失败 {} 个，耗时 {} ms{}",
            if r.ok { "上传成功" } else { "上传失败" },
            r.uploaded,
            r.bytes,
            r.failed,
            r.duration_ms,
            if r.manifest_key.is_empty() {
                String::new()
            } else {
                format!("，清单 {}", r.manifest_key)
            }
        );
        if let Some(e) = &r.error {
            eprintln!("错误：{e}");
        }
        for f in &r.failures {
            eprintln!("  {}：{}", f.key, f.error);
        }
    }
    if r.ok { 0 } else { 1 }
}

fn cmd_cloud_list(dir: &std::path::Path, json: bool) -> i32 {
    let cfg = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match cloud::list_snapshots(&cfg) {
        Ok(list) => {
            if json {
                print_json(&serde_json::json!({ "snapshots": list }));
            } else if list.is_empty() {
                println!("云端还没有历史快照（先 upload 一次）。");
            } else {
                println!("云端快照（{} 个，新→旧）：", list.len());
                for s in &list {
                    let when = if s.uploaded_at_ms > 0 {
                        format!("atMs={}", s.uploaded_at_ms)
                    } else {
                        "时间未知".into()
                    };
                    println!("  {}  {}", s.key, when);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn cmd_cloud_restore(dir: &std::path::Path, json: bool, snapshot: Option<&str>) -> i32 {
    let cfg = match cloud::load_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let r = cloud::restore(dir, &cfg, snapshot);
    if json {
        print_json(&serde_json::to_value(&r).unwrap_or_default());
    } else {
        println!(
            "{}：清单 {}，写回 {} 个 / 未变 {} 个 / 失败 {} 个，共 {} 字节，耗时 {} ms",
            if r.ok { "恢复成功" } else { "恢复失败" },
            r.manifest_key,
            r.restored,
            r.unchanged,
            r.failed,
            r.bytes,
            r.duration_ms
        );
        if let Some(e) = &r.error {
            eprintln!("错误：{e}");
        }
        if let Some(b) = &r.backup_dir {
            println!("覆盖前备份：{b}");
        }
        for f in &r.failures {
            eprintln!("  {}：{}", f.path, f.error);
        }
    }
    if r.ok { 0 } else { 1 }
}
