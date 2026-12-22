include!("../build-support/swift_helper.rs");

fn main() {
    build_swift_helper("opencut-face", "apple-face/main.swift", "OPENCUT_FACE_BIN");
}
