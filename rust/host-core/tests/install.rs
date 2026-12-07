//! 插件安装的契约测试。
//!
//! 这一层的价值不在「能解压」—— 那是库的事。在两条：
//!   1. **装完的东西真的能加载**（否则安装成功只是个假象）；
//!   2. **坏包一个字节都不落地**（zip-slip、路径穿越、半装状态）。
//!
//! 每条拒绝都配一条放行：同一个 root、同一套代码，合法包必须装得出来，
//! 否则「拒了」可能只是「什么都装不上」。

use host_core::install::{install_zip, InstallError};
use host_core::manifest::current_platform;
use host_core::plugin::{HostBridge, PluginInstance};
use std::io::Write;
use std::path::{Path, PathBuf};

fn plugin_bytes() -> Vec<u8> {
    let name = format!(
        "{}minimal_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("debug")
        .join(&name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("读不到夹具 {p:?}: {e}（先 cargo build）"))
}

fn bin_name() -> String {
    format!(
        "{}minimal_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

fn manifest(extra_perms: &str) -> String {
    let p = current_platform();
    format!(
        r#"{{
  "id": "landc.demo-echo",
  "name": "Demo Echo",
  "version": "0.1.2",
  "platforms": ["{p}"],
  "entry": "{bin}",
  "binary": {{ "{p}": "{bin}" }},
  "permissions": {extra_perms}
}}"#,
        bin = bin_name(),
        p = p,
        extra_perms = extra_perms
    )
}

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let f = std::fs::File::create(path).expect("建 zip");
    let mut zw = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zw.start_file(*name, opts).expect("start_file");
        zw.write_all(data).expect("写条目");
    }
    zw.finish().expect("finish");
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "xianhost-install-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).expect("建 tmpdir");
    d
}

fn no_leftover(root: &Path) {
    for e in std::fs::read_dir(root).expect("读 root") {
        let name = e.expect("entry").file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".tmp-") && !name.starts_with(".trash-"),
            "留下了中间目录 {name}"
        );
    }
}

#[test]
fn 装完的二进制真的能被加载() {
    let root = tmpdir("ok");
    let zip = root.join("demo.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[("manifest.json", manifest(r#"{"fs":["own"]}"#).as_bytes()), (bin_name().as_str(), &bytes)],
    );

    let plugins = root.join("plugins");
    let got = install_zip(&zip, &plugins).expect("合法包该装上");
    assert_eq!(got.id, "landc.demo-echo");
    assert_eq!(got.version, "0.1.2");
    assert_eq!(got.dir, plugins.join("landc.demo-echo"));
    assert!(got.binary.is_file(), "二进制该在 {:?}", got.binary);
    assert!(got.manifest_json.contains("landc.demo-echo"), "manifest 要一并返回");

    // 关键一条：装出来的东西必须真能 dlopen + 调通，否则「装上」只是目录存在
    let p = PluginInstance::load(
        &got.binary.to_string_lossy(),
        &got.dir.to_string_lossy(),
        "{}",
        HostBridge { ctx: 0, call: unreachable_host_call },
    )
    .expect("装完的插件该能加载");
    assert_eq!(p.abi, 3);

    no_leftover(&plugins);
    let _ = std::fs::remove_dir_all(&root);
}

/// 这个测试不打反向调用，真被调到说明装错了东西。
unsafe extern "C" fn unreachable_host_call(
    _ctx: *mut std::os::raw::c_void,
    _m: *const std::os::raw::c_char,
    _p: *const std::os::raw::c_char,
    out: *mut std::os::raw::c_char,
    out_len: usize,
) -> usize {
    let s = b"{\"error\":\"should not be called\"}\0";
    if !out.is_null() && out_len >= s.len() {
        std::ptr::copy_nonoverlapping(s.as_ptr(), out as *mut u8, s.len());
    }
    s.len()
}

#[test]
fn 缺_manifest_整包拒绝() {
    let root = tmpdir("nomanifest");
    let zip = root.join("demo.zip");
    let bytes = plugin_bytes();
    make_zip(&zip, &[(bin_name().as_str(), &bytes)]);

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::BadPackage(_)), "{e:?}");
    assert_eq!(e.code(), 312);
    assert!(!plugins.join("landc.demo-echo").exists(), "失败不许留下安装目录");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manifest_平台不符报_311_而不是_312() {
    let root = tmpdir("platform");
    let zip = root.join("demo.zip");
    let bytes = plugin_bytes();
    let bad = manifest("{}").replace(
        &format!(r#""platforms": ["{}"]"#, current_platform()),
        r#""platforms": ["plan9"]"#,
    );
    make_zip(
        &zip,
        &[("manifest.json", bad.as_bytes()), (bin_name().as_str(), &bytes)],
    );

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::ManifestRejected(_)), "{e:?}");
    assert_eq!(e.code(), 311, "manifest 问题给 311，用户改清单就能重试");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn zip_slip_条目整包拒绝且外部一个文件都不多() {
    let root = tmpdir("slip");
    let zip = root.join("evil.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[
            ("manifest.json", manifest("{}").as_bytes()),
            (bin_name().as_str(), &bytes),
            ("../evil.txt", b"pwned"),
        ],
    );

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::UnsafeEntry(_)), "{e:?}");
    assert_eq!(e.code(), 312);

    // 这条才是要证明的：`..` 没有把文件写到 root 外面
    assert!(!root.join("evil.txt").exists(), "zip-slip 写出了外部文件");
    assert!(!plugins.exists() || !plugins.join("landc.demo-echo").exists());

    // 正对照：同一个 root 下合法包装得出来 —— 证明上面的拒绝不是「root 不可写」
    let good = root.join("good.zip");
    make_zip(
        &good,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes)],
    );
    install_zip(&good, &plugins).expect("合法包该装上");
    assert!(plugins.join("landc.demo-echo").is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 绝对路径与盘符条目都拒() {
    for bad in ["/etc/passwd", "C:/Windows/evil.dll", "a\\..\\..\\evil.dll"] {
        let root = tmpdir("abs");
        let zip = root.join("bad.zip");
        let bytes = plugin_bytes();
        make_zip(
            &zip,
            &[
                ("manifest.json", manifest("{}").as_bytes()),
                (bin_name().as_str(), &bytes),
                (bad, b"x"),
            ],
        );
        let plugins = root.join("plugins");
        let e = install_zip(&zip, &plugins).unwrap_err();
        assert!(
            matches!(e, InstallError::UnsafeEntry(_)),
            "{bad:?} 该被拒，实际 {e:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn 单层目录的包会被剥掉那一层() {
    let root = tmpdir("nested");
    let zip = root.join("nested.zip");
    let bytes = plugin_bytes();
    let bin = bin_name();
    make_zip(
        &zip,
        &[
            ("demo/manifest.json", manifest("{}").as_bytes()),
            (format!("demo/{bin}").as_str(), &bytes),
        ],
    );

    let plugins = root.join("plugins");
    let got = install_zip(&zip, &plugins).expect("单层目录该能装");
    // 剥对了：manifest 在安装根，没有多一层 demo/
    assert!(got.dir.join("manifest.json").is_file());
    assert!(!got.dir.join("demo").exists(), "不该保留那层目录");
    assert!(got.binary.is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 重装同一插件会覆盖且不留中间目录() {
    let root = tmpdir("overwrite");
    let plugins = root.join("plugins");
    let bytes = plugin_bytes();

    let v1 = root.join("v1.zip");
    make_zip(
        &v1,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes), ("old.txt", b"v1")],
    );
    let a = install_zip(&v1, &plugins).expect("第一次装");
    assert!(a.dir.join("old.txt").is_file());

    let v2 = root.join("v2.zip");
    make_zip(
        &v2,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes), ("new.txt", b"v2")],
    );
    let b = install_zip(&v2, &plugins).expect("第二次装");
    assert_eq!(b.dir, a.dir, "同 id 该装到同一个目录");
    assert!(b.dir.join("new.txt").is_file(), "新版本的文件该在");
    assert!(!b.dir.join("old.txt").exists(), "旧版本的文件不该残留");
    no_leftover(&plugins);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manifest_指的文件不在包里就拒() {
    let root = tmpdir("missingbin");
    let zip = root.join("nobin.zip");
    // 声明了二进制但只放了 manifest
    make_zip(&zip, &[("manifest.json", manifest("{}").as_bytes())]);

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::MissingBinary(_)), "{e:?}");
    assert_eq!(e.code(), 312);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 不是_zip_的文件给_312_而不是崩() {
    let root = tmpdir("notzip");
    let zip = root.join("fake.zip");
    std::fs::write(&zip, b"this is not a zip").unwrap();

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::BadPackage(_)), "{e:?}");
    assert_eq!(e.code(), 312);
    let _ = std::fs::remove_dir_all(&root);
}

// 这条钉的是「校验发生在解压之前」这件事本身。
//
// 删掉第 1 步那次 safe_rel（变异 M2）时，extract_all 里还有第二道校验兜着，
// 所以 zip-slip 那条测试**照样绿** —— 结果一样（都是拒 + 临时目录被删）。
// 但两层的价值不同：只有第二道时，坏包前面那些合法条目已经被写进临时目录了，
// 万一删不掉（Windows 上文件被占用很常见），就留下一个半解开的包。
// 可观测的差别在这里：第一道校验下，安装器**连目标目录都不会创建**。
#[test]
fn 条目名非法时连目标目录都不创建() {
    let root = tmpdir("nodir");
    let zip = root.join("bad.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[
            ("manifest.json", manifest("{}").as_bytes()),
            (bin_name().as_str(), &bytes),
            ("../evil.txt", b"pwned"),
        ],
    );

    let plugins = root.join("plugins");
    let e = install_zip(&zip, &plugins).unwrap_err();
    assert!(matches!(e, InstallError::UnsafeEntry(_)), "{e:?}");
    assert!(
        !plugins.exists(),
        "坏包不该创建目标目录 —— 创建了说明校验发生在解压之后"
    );
    assert!(!root.join("evil.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}
