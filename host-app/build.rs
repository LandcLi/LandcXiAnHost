fn main() {
    // tauri.conf.json 是生成物（身份/窗口来自插件 manifest）：由 gen-app.sh 写。
    if !std::path::Path::new("tauri.conf.json").exists() {
        panic!(
            "host-app/tauri.conf.json 缺失 —— 先跑生成器：\n  bash LandcClientFrame/tooling/gen-app.sh <插件目录> LandcXiAnHost"
        );
    }
    tauri_build::build()
}
