// 构建脚本共用（`include!` 引入）：编译一个 macOS 原生 Swift 小助手。
// - 产物放在 OUT_DIR，路径通过 `rustc-env` 给开发期 / 测试使用；
// - 通过 `links` 元数据（DEP_<LINKS>_HELPER）交给桌面端构建脚本，随应用一起打包。

/// 最低系统版本：低于 macOS 26 时语音助手也要能启动，才能返回「需要 macOS 26」的明确提示
const SWIFT_MIN_MACOS: &str = "12.0";

fn build_swift_helper(name: &str, source: &str, env_name: &str) {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../build-support/swift_helper.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let src = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(source);
    println!("cargo:rerun-if-changed={}", src.display());
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64".to_string(),
        other => other.to_string(),
    };
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let bin = out_dir.join(name);
    let status = std::process::Command::new("swiftc")
        .args(["-O", "-parse-as-library", "-target", &format!("{arch}-apple-macosx{SWIFT_MIN_MACOS}")])
        .arg("-module-cache-path")
        .arg(out_dir.join("swift-module-cache"))
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .status()
        .unwrap_or_else(|e| panic!("调用 swiftc 编译 {name} 失败（请确认已安装 Xcode Command Line Tools）: {e}"));
    assert!(status.success(), "编译 {name} 失败，退出码: {:?}", status.code());
    println!("cargo:rustc-env={env_name}={}", bin.display());
    println!("cargo:helper={}", bin.display());
}
