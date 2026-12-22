fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        stage_native_helpers();
    }
    tauri_build::build()
}

/// 把 Swift 小助手放到 `binaries/<名称>-<目标平台>`，由 tauri.macos.conf.json 的 externalBin 打包并签名
fn stage_native_helpers() {
    let target = std::env::var("TARGET").unwrap();
    std::fs::create_dir_all("binaries").expect("创建 binaries 目录失败");
    for (name, dep) in [("opencut-apple-asr", "DEP_OPENCUT_APPLE_ASR_HELPER"), ("opencut-face", "DEP_OPENCUT_FACE_HELPER")] {
        println!("cargo:rerun-if-env-changed={dep}");
        let built = std::env::var(dep).unwrap_or_else(|_| panic!("缺少 {dep}：{name} 没有编译"));
        println!("cargo:rerun-if-changed={built}");
        let staged = format!("binaries/{name}-{target}");
        // 内容没变就不写，避免触发 tauri dev 重复编译
        if std::fs::read(&staged).ok() != Some(std::fs::read(&built).expect("读取助手失败")) {
            std::fs::copy(&built, &staged).expect("复制助手失败");
        }
    }
}
