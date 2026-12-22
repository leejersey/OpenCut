fn main() {
    #[cfg(target_os = "macos")]
    compile_apple_asr_helper();
}

#[cfg(target_os = "macos")]
fn compile_apple_asr_helper() {
    use std::path::PathBuf;
    use std::process::Command;

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let src = manifest_dir.join("apple-asr").join("main.swift");
    println!("cargo:rerun-if-changed={}", src.display());

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let out_bin = out_dir.join("opencut-apple-asr");
    let module_cache = out_dir.join("swift-module-cache");
    let _ = std::fs::create_dir_all(&module_cache);

    let status = Command::new("swiftc")
        .args([
            "-O",
            "-parse-as-library",
            "-module-cache-path",
            &module_cache.to_string_lossy(),
            &src.to_string_lossy(),
            "-o",
            &out_bin.to_string_lossy(),
        ])
        .status()
        .expect("调用 swiftc 编译 Apple SpeechAnalyzer 助手失败（请确认已安装 Xcode Command Line Tools）");

    assert!(
        status.success(),
        "编译 opencut-apple-asr 失败，退出码: {:?}",
        status.code()
    );
    println!("cargo:rustc-env=OPENCUT_APPLE_ASR_BIN={}", out_bin.display());
}
