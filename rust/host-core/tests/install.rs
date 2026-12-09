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
    // 夹具只能来自 `cargo build`：`minimal-plugin` 是 cdylib，`cargo test`
    // 不产出它（它不在任何 test target 的依赖里）。所以 `cargo test` 单跑
    // 在干净机器上必然到不了这里 —— 2026-12-08 CI 首次跑就是这么红的。
    std::fs::read(&p).unwrap_or_else(|e| {
        panic!("读不到夹具 {p:?}: {e}；`cargo test` 不产 cdylib，先 `cargo build --workspace`")
    })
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

/// 同 [`manifest`]，但版本号可指定 —— 降级/同版本/升级三条路要各造一个包。
fn manifest_v(version: &str, extra_perms: &str) -> String {
    let p = current_platform();
    format!(
        r#"{{
  "id": "landc.demo-echo",
  "name": "Demo Echo",
  "version": "{version}",
  "platforms": ["{p}"],
  "entry": "{bin}",
  "binary": {{ "{p}": "{bin}" }},
  "permissions": {extra_perms}
}}"#,
        bin = bin_name(),
        p = p,
        version = version,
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
fn 覆盖安装不动用户数据目录() {
    // 这条钉的是「数据与安装目录分开」。原来移动端把安装目录当数据目录传给插件，
    // 于是升一次级 = 整目录替换 = 插件的库和文件全没，且没有任何报错。
    let root = tmpdir("datadir");
    let plugins = root.join("plugins");
    let bytes = plugin_bytes();

    let v1 = root.join("v1.zip");
    make_zip(
        &v1,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes)],
    );
    let a = install_zip(&v1, &plugins).expect("第一次装");
    std::fs::create_dir_all(&a.data_dir).expect("建数据目录");
    let marker = a.data_dir.join("state.json");
    std::fs::write(&marker, b"{\"n\":1}").expect("写数据");

    let v2 = root.join("v2.zip");
    make_zip(
        &v2,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes)],
    );
    let b = install_zip(&v2, &plugins).expect("升级装");
    assert_eq!(b.data_dir, a.data_dir, "同 id 的数据目录必须还是那一个");
    assert!(marker.is_file(), "覆盖安装把用户数据删了");
    assert_eq!(std::fs::read(&marker).unwrap(), b"{\"n\":1}");

    // 正对照：安装目录确实换了内容（否则上面那条也可能是「什么都没做」）
    assert!(!b.dir.join("state.json").exists(), "数据不该混进安装目录");
    // 形状判据放在行为判据之后：位置一错，「升级后数据还在吗」这条根本走不到，
    // 只留位置检查会得到一个「永远先红、永远说不清后果」的测试。
    assert!(
        !a.data_dir.starts_with(&a.dir),
        "数据目录 {:?} 在安装目录 {:?} 里面 —— 换版本时一定会被一起删掉",
        a.data_dir,
        a.dir
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 数据目录不出现在插件列表里() {
    // `.data` 若被当成插件，用户会在列表里看到一个「没有可读的 manifest.json」的
    // 不健康条目 —— 而那是宿主自己造的目录。
    let root = tmpdir("datahidden");
    let plugins = root.join("plugins");
    let zip = root.join("demo.zip");
    make_zip(
        &zip,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &plugin_bytes())],
    );
    let p = install_zip(&zip, &plugins).expect("装");
    assert!(p.data_dir.is_dir(), "装完就该有数据目录");

    let listed = host_core::install::list_installed(&plugins).expect("列");
    assert_eq!(listed.len(), 1, "只该有一个插件，实际 {:?}", listed.iter().map(|s| &s.id).collect::<Vec<_>>());
    assert_eq!(listed[0].id, p.id);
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

// ---------- 列表 / 卸载 / 残留清理 ----------

use host_core::install::{
    clean_residue, dependents_of, list_installed, resolve_installed, uninstall, uninstall_force,
};

fn install_ok(root: &Path) -> String {
    let zip = root.join("ok.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes)],
    );
    let plugins = root.join("plugins");
    install_zip(&zip, &plugins).expect("合法包该装上");
    plugins.to_string_lossy().into_owned()
}

#[test]
fn 列出来的条目能装回去且忽略中间目录() {
    let root = tmpdir("list");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);

    // 造一个残留，列表必须看不见它
    std::fs::create_dir_all(plugins.join(".tmp-landc.demo-echo-1")).unwrap();

    let all = list_installed(plugins).expect("列目录");
    assert_eq!(all.len(), 1, "只该有一个插件: {all:?}");
    let p = &all[0];
    assert_eq!(p.id, "landc.demo-echo");
    assert_eq!(p.version, "0.1.2");
    assert!(p.problem.is_none(), "健康条目不该带问题: {:?}", p.problem);
    assert!(p.binary.as_ref().map(|b| b.is_file()).unwrap_or(false));

    // 正对照：不存在的 root 返回空表而不是报错
    let empty = list_installed(Path::new(&format!("{plugins_s}-nope"))).expect("空目录");
    assert!(empty.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 坏的安装目录要能被看见并说明原因() {
    let root = tmpdir("listbroken");
    let plugins = root.join("plugins");
    // 三种不健康各有各的原因：
    //   ① 只有目录、没有 manifest
    //   ② manifest 说得清，但二进制不在
    //   ③ 目录名与 manifest.id 不一致（`uninstall` 按目录名找，这种删不掉）
    std::fs::create_dir_all(plugins.join("landc.half")).unwrap();

    let nobin = plugins.join("landc.nobin");
    std::fs::create_dir_all(&nobin).unwrap();
    std::fs::write(
        nobin.join("manifest.json"),
        manifest("{}").replace("landc.demo-echo", "landc.nobin"),
    )
    .unwrap();

    let mismatch = plugins.join("landc.mismatch");
    std::fs::create_dir_all(&mismatch).unwrap();
    std::fs::write(mismatch.join("manifest.json"), manifest("{}")).unwrap();

    let all = list_installed(&plugins).expect("列目录");
    assert_eq!(all.len(), 3, "{all:?}");
    for p in &all {
        assert!(p.problem.is_some(), "{} 该被标成不健康", p.id);
    }
    let nobin = all.iter().find(|p| p.id == "landc.nobin").unwrap();
    assert_eq!(nobin.version, "0.1.2", "manifest 读得出来就该给版本");
    assert!(nobin.binary.is_none());
    assert!(nobin.problem.as_ref().unwrap().contains("缺二进制"), "{:?}", nobin.problem);
    let mm = all.iter().find(|p| p.dir.ends_with("landc.mismatch")).unwrap();
    assert!(mm.problem.as_ref().unwrap().contains("不一致"), "{:?}", mm.problem);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 卸载删掉目录并拒绝路径穿越() {
    let root = tmpdir("uninstall");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);

    // 穿越尝试：全部必须拒，且父目录还在
    for bad in ["..", "../..", "landc.demo-echo/..", ".tmp-x"] {
        let e = uninstall(plugins, bad).unwrap_err();
        assert!(
            matches!(e, InstallError::UnsafeEntry(_)),
            "{bad:?} 该被拒，实际 {e:?}"
        );
    }
    assert!(root.exists(), "父目录不该被删");

    // 正对照：正常 id 删得掉，删完列表里没有
    uninstall(plugins, "landc.demo-echo").expect("正常卸载");
    assert!(!plugins.join("landc.demo-echo").exists());
    assert!(list_installed(plugins).unwrap().is_empty());

    // 再删一次是「未安装」，不是成功
    let e = uninstall(plugins, "landc.demo-echo").unwrap_err();
    assert!(matches!(e, InstallError::BadPackage(_)), "{e:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 清残留只删中间目录不碰插件() {
    let root = tmpdir("clean");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    std::fs::create_dir_all(plugins.join(".tmp-a-1")).unwrap();
    std::fs::create_dir_all(plugins.join(".trash-a-2")).unwrap();
    std::fs::write(plugins.join(".tmp-a-file"), b"x").unwrap();

    let removed = clean_residue(plugins).expect("清残留");
    assert_eq!(removed.len(), 3, "三个残留都该删: {removed:?}");
    assert!(!plugins.join(".tmp-a-1").exists());
    assert!(!plugins.join(".tmp-a-file").exists());
    // 正对照：插件本身还在
    assert!(plugins.join("landc.demo-echo").is_dir());
    assert_eq!(list_installed(plugins).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 只读包的_manifest_不落地任何文件() {
    use host_core::install::read_manifest_from_zip;
    let root = tmpdir("peek");
    let zip = root.join("demo.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[("manifest.json", manifest(r#"{"fs":["own"]}"#).as_bytes()), (bin_name().as_str(), &bytes)],
    );

    let m = read_manifest_from_zip(&zip).expect("能读出 manifest");
    assert_eq!(m.id, "landc.demo-echo");
    assert_eq!(m.version, "0.1.2");
    assert_eq!(m.permissions.fs, vec!["own".to_string()]);

    // 关键：peek 只读，目录里除了那个 zip 不该多出任何东西
    let names: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["demo.zip".to_string()], "peek 不该落地: {names:?}");

    // 坏包的判定与安装一致（同一套净化与校验）
    let evil = root.join("evil.zip");
    make_zip(
        &evil,
        &[("manifest.json", manifest("{}").as_bytes()), ("../x", b"1")],
    );
    let e = read_manifest_from_zip(&evil).unwrap_err();
    assert!(matches!(e, InstallError::UnsafeEntry(_)), "{e:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn 返回值里带着校验过的结构体() {
    // 带着结构体是为了别让调用方再解析一遍文本：解析两遍就多一处失败点，
    // 而且两遍之间文件可能已经被换掉。
    let root = tmpdir("struct");
    let zip = root.join("demo.zip");
    let bytes = plugin_bytes();
    make_zip(
        &zip,
        &[("manifest.json", manifest("{}").as_bytes()), (bin_name().as_str(), &bytes)],
    );
    let got = install_zip(&zip, &root.join("plugins")).expect("装上");
    assert_eq!(got.manifest.id, got.id);
    assert_eq!(got.manifest.version, got.version);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- 依赖保护 ----------
//
// 这一组钉的是：**删掉一个还有插件依赖它的东西，默认不允许**。
// 上一版桌面有个 `check_unload_safe`，但调它的 `deactivate` 从没人调，
// 而且它只在「依赖者已加载」时才拦 —— 等于没保护。判据搬到这里，
// 只看磁盘上的 manifest（依赖者没加载也照样缺东西）。

/// 直接往 plugins 目录里写一个插件目录（不走 zip），用来造依赖者。
/// `manifest_extra` 原样拼进 manifest，便于造「不健康但声明了依赖」的形态。
fn write_plugin_dir(plugins: &Path, id: &str, manifest_extra: &str) -> PathBuf {
    let d = plugins.join(id);
    std::fs::create_dir_all(&d).unwrap();
    let p = current_platform();
    let m = format!(
        r#"{{"id":"{id}","name":"{id}","version":"1.0.0","platforms":["{p}"],"entry":"{bin}","binary":{{"{p}":"{bin}"}}{extra},"permissions":{{}}}}"#,
        id = id,
        p = p,
        bin = bin_name(),
        extra = manifest_extra
    );
    std::fs::write(d.join("manifest.json"), m).unwrap();
    d
}

#[test]
fn 有依赖者时拒绝卸载并说清是谁() {
    let root = tmpdir("deps-block");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    write_plugin_dir(plugins, "landc.consumer", r#","dependencies":{"landc.demo-echo":">=0.1.0"}"#);

    let e = uninstall(plugins, "landc.demo-echo").unwrap_err();
    assert_eq!(e.code(), 314, "「有依赖者」要能与包装坏区分开: {e:?}");
    match &e {
        InstallError::HasDependents(ids) => assert_eq!(ids, &vec!["landc.consumer".to_string()]),
        other => panic!("该报依赖者，实际 {other:?}"),
    }
    // 拒绝时目录必须还在 —— 先删后报等于已经造成了损坏
    assert!(plugins.join("landc.demo-echo").is_dir(), "拒绝时不该已经删掉");

    // 正对照：依赖者不在了就能卸，否则这条只是在验「永远拒」
    uninstall(plugins, "landc.consumer").expect("删依赖者");
    uninstall(plugins, "landc.demo-echo").expect("没有依赖者就该删得掉");
}

#[test]
fn 依赖者的_manifest_自身不健康也算依赖() {
    let root = tmpdir("deps-sick");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    // 缺 entry/binary：validate_manifest 会拒，但它的依赖声明仍是真的
    let d = plugins.join("landc.sick");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("manifest.json"),
        r#"{"id":"landc.sick","name":"Sick","version":"1.0.0","dependencies":{"landc.demo-echo":">=0.1.0"}}"#,
    )
    .unwrap();

    assert_eq!(dependents_of(plugins, "landc.demo-echo"), vec!["landc.sick".to_string()]);
    let e = uninstall(plugins, "landc.demo-echo").unwrap_err();
    assert!(matches!(e, InstallError::HasDependents(_)), "{e:?}");
}

#[test]
fn 强制卸载无视依赖且不碰依赖者() {
    let root = tmpdir("deps-force");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    write_plugin_dir(plugins, "landc.consumer", r#","dependencies":{"landc.demo-echo":">=0.1.0"}"#);

    uninstall_force(plugins, "landc.demo-echo").expect("强制卸载");
    assert!(!plugins.join("landc.demo-echo").exists());
    assert!(plugins.join("landc.consumer").is_dir(), "不该顺手删依赖者");
}

#[test]
fn 自指依赖不算依赖者也不锁住自己() {
    let root = tmpdir("deps-self");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    write_plugin_dir(plugins, "landc.self", r#","dependencies":{"landc.self":">=1"}"#);

    assert!(dependents_of(plugins, "landc.self").is_empty(), "自己不算自己的依赖者");
    uninstall(plugins, "landc.self").expect("自指依赖不能把自己锁死");
}

// ---------- 重启后重新打开（resolve_installed） ----------
//
// 这一组钉的是「装好了但打不开」：宿主重启之后，插件还在磁盘上，
// 却没有任何入口能把它装进内存。

#[test]
fn 装完能按_id_读回加载所需的一切() {
    let root = tmpdir("resolve-ok");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);

    let got = resolve_installed(plugins, "landc.demo-echo", "0.1.0").expect("读得回来");
    assert_eq!(got.id, "landc.demo-echo");
    assert_eq!(got.version, "0.1.2");
    assert!(got.binary.is_file(), "二进制路径必须指到真实文件: {:?}", got.binary);
    assert_eq!(got.dir, plugins.join("landc.demo-echo"));
    // manifest_json 必须是**能再解析**的原文（调用方要原样交给 setManifest）
    let reparsed: serde_json::Value = serde_json::from_str(&got.manifest_json).unwrap();
    assert_eq!(reparsed["id"], "landc.demo-echo");
}

#[test]
fn 没装的_id_报未安装而不是崩() {
    let root = tmpdir("resolve-none");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    let e = resolve_installed(plugins, "landc.nope", "0.1.0").unwrap_err();
    assert!(matches!(e, InstallError::BadPackage(_)), "{e:?}");
}

#[test]
fn 读回时_id_照样当不可信输入() {
    let root = tmpdir("resolve-traverse");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    for bad in ["..", "../landc.demo-echo", "a/b", ".tmp-x"] {
        let e = resolve_installed(plugins, bad, "0.1.0").unwrap_err();
        assert!(matches!(e, InstallError::UnsafeEntry(_)), "{bad:?} 该被拒: {e:?}");
    }
}

#[test]
fn 目录里的_manifest_坏了就拒而不是加载一个没权限的插件() {
    let root = tmpdir("resolve-bad");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    let mp = plugins.join("landc.demo-echo").join("manifest.json");
    // id 缺失 → validate_manifest 应拒（这条路径若放行，插件就会在「没有 manifest」
    // 的状态下被 dlopen，闸门只剩 core.* 可用 —— 看起来是「权限失效」）
    std::fs::write(&mp, r#"{"name":"x","version":"1.0.0"}"#).unwrap();
    let e = resolve_installed(plugins, "landc.demo-echo", "0.1.0").unwrap_err();
    assert_eq!(e.code(), 311, "该报 manifest 被拒: {e:?}");

    // serde 读得进、但 validate 会拒的形态（name 为空）。
    // 必须有这一条：上面「缺 id」那条 serde 自己就会失败，断言看不出
    // `validate_manifest` 到底跑没跑 —— 变异（把校验换成裸 serde）不会红。
    let p = current_platform();
    std::fs::write(
        &mp,
        format!(
            r#"{{"id":"landc.demo-echo","name":"","version":"1.0.0","platforms":["{p}"],"entry":"{b}","binary":{{"{p}":"{b}"}}}}"#,
            p = p,
            b = bin_name()
        ),
    )
    .unwrap();
    let e = resolve_installed(plugins, "landc.demo-echo", "0.1.0").unwrap_err();
    assert_eq!(e.code(), 311, "name 为空该被 validate 拒: {e:?}");

    // 非 JSON
    std::fs::write(&mp, b"{ broken").unwrap();
    let e = resolve_installed(plugins, "landc.demo-echo", "0.1.0").unwrap_err();
    assert!(matches!(e, InstallError::BadPackage(_)), "{e:?}");
}

#[test]
fn manifest_指向的二进制没了就报缺二进制() {
    let root = tmpdir("resolve-nobin");
    let plugins_s = install_ok(&root);
    let plugins = Path::new(&plugins_s);
    std::fs::remove_file(plugins.join("landc.demo-echo").join(bin_name())).unwrap();
    let e = resolve_installed(plugins, "landc.demo-echo", "0.1.0").unwrap_err();
    assert!(matches!(e, InstallError::MissingBinary(_)), "{e:?}");
}

// ---------------- 降级（D105） ----------------

#[test]
fn 降级被拒而升级与同版本允许() {
    let root = tmpdir("downgrade");
    let plugins = root.join("plugins");
    let bytes = plugin_bytes();
    let perms = r#"{"fs":["own"]}"#;

    let pack = |v: &str| {
        let z = root.join(format!("v{v}.zip"));
        make_zip(
            &z,
            &[
                ("manifest.json", manifest_v(v, perms).as_bytes()),
                (bin_name().as_str(), &bytes),
            ],
        );
        z
    };

    // 先装 0.2.0
    install_zip(&pack("0.2.0"), &plugins).expect("高版本先装上");
    let installed = plugins.join("landc.demo-echo").join("manifest.json");
    let before = std::fs::read(&installed).expect("读已装 manifest");

    // 0.1.0 → 拒。**拒绝必须发生在解压之前**：判据是「已装的那份一个字节没动」，
    // 不是「报了个错」。
    let e = install_zip(&pack("0.1.0"), &plugins).expect_err("降级必须被拒");
    assert!(
        matches!(e, InstallError::Downgrade { .. }),
        "拒因要是 Downgrade，不是 312（那会让用户去重新打包）：{e:?}"
    );
    assert_eq!(e.code(), 315, "315 与 312 分开：处置动作不同");
    let msg = e.to_string();
    assert!(
        msg.contains("0.2.0") && msg.contains("0.1.0"),
        "错误里要同时点名两个版本，否则用户不知道谁比谁低：{msg}"
    );
    assert!(msg.contains("卸载"), "要给出回滚姿势：{msg}");
    assert_eq!(
        std::fs::read(&installed).expect("再读已装 manifest"),
        before,
        "被拒之后已装的那份不能被动过"
    );
    no_leftover(&plugins);

    // 同版本：允许（覆盖安装是幂等操作，用户「重装一次」不该被拦）
    install_zip(&pack("0.2.0"), &plugins).expect("同版本重装应当允许");

    // 升级：允许
    let up = install_zip(&pack("0.3.0"), &plugins).expect("升级应当允许");
    assert_eq!(up.version, "0.3.0");
}
