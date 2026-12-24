#!/usr/bin/env bash
# 在 macOS / Linux 上检查 Windows 版 Rust 代码能否通过编译检查（只查类型，不链接、不运行）。
# C 依赖（SQLite 等）用占位编译器跳过，因此不需要微软 SDK；真正的构建与测试在 Windows 机器或 CI 上进行。
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET=x86_64-pc-windows-msvc
STUB="$PWD/target/windows-check-stub"
mkdir -p "$STUB"
cat > "$STUB/clang-cl" <<'S'
#!/usr/bin/env bash
# 预处理交给真正的 clang（cc 用它识别编译器类型）；编译只生成空文件
for a in "$@"; do
  case "$a" in
    -E|/E) exec clang --driver-mode=cl --target=x86_64-pc-windows-msvc "$@" ;;
  esac
done
prev=
for a in "$@"; do
  case "$a" in
    -Fo?*|/Fo?*) : > "${a#?Fo}" ;;
  esac
  [ "$prev" = "-o" ] && : > "$a"
  prev="$a"
done
exit 0
S
cat > "$STUB/llvm-lib" <<'S'
#!/usr/bin/env bash
for a in "$@"; do
  case "$a" in
    -out:*|/out:*|-OUT:*|/OUT:*) printf '!<arch>\n' > "${a#?????}" ;;
  esac
done
exit 0
S
cat > "$STUB/llvm-rc" <<'S'
#!/usr/bin/env bash
case "$*" in *"/?"*) echo "OVERVIEW: LLVM Resource Converter"; exit 0 ;; esac
prev=
for a in "$@"; do
  case "$prev" in /fo|-fo|/FO|-FO) : > "$a" ;; esac
  prev="$a"
done
exit 0
S
chmod +x "$STUB"/*
rustup target list --installed | grep -qx "$TARGET" || rustup target add "$TARGET"
export PATH="$STUB:$PATH"
export CC_x86_64_pc_windows_msvc="$STUB/clang-cl" CXX_x86_64_pc_windows_msvc="$STUB/clang-cl" AR_x86_64_pc_windows_msvc="$STUB/llvm-lib"
export RC_x86_64_pc_windows_msvc="$STUB/llvm-rc"
exec cargo check --workspace --all-targets --target "$TARGET" "$@"
