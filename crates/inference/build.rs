include!("../build-support/swift_helper.rs");

fn main() {
    build_swift_helper("opencut-apple-asr", "apple-asr/main.swift", "OPENCUT_APPLE_ASR_BIN");
}
