#!/usr/bin/env bash
set -euo pipefail

# OpenCut macOS 打包、签名与 Apple Notarization 脚本
# - 无环境变量时默认输出本地测试版 `.app`
# - 配置 APPLE_SIGNING_IDENTITY / APPLE_ID / APPLE_TEAM_ID / APPLE_APP_SPECIFIC_PASSWORD 后自动签名公证 `.dmg`

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

echo "[release-macos] 1/3 运行前后端全量校验..."
npm test
npm run build
cargo test --workspace --offline
# 预览与导出画面逐处比对（系统 WebKit，约 1 分钟）
npm run test:preview

echo "[release-macos] 2/3 准备 ffmpeg 并执行 Tauri 2 macOS 构建..."
./scripts/build-ffmpeg-macos.sh
RELEASE_CONFIG="$ROOT_DIR/apps/desktop/src-tauri/tauri.release-macos.conf.json"
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  npx --workspace @opencut/desktop tauri build --bundles app,dmg --config "$RELEASE_CONFIG"
else
  echo "[release-macos] 未设置 APPLE_SIGNING_IDENTITY，仅构建本地 .app 测试包"
  npx --workspace @opencut/desktop tauri build --bundles app --config "$RELEASE_CONFIG"
fi

echo "[release-macos] 检查包内原生助手..."
APP_BIN_DIR="target/release/bundle/macos/OpenCut.app/Contents/MacOS"
for helper in opencut-apple-asr opencut-face ffmpeg ffprobe; do
  if [[ ! -x "$APP_BIN_DIR/$helper" ]]; then
    echo "[release-macos] 错误：安装包缺少 $helper" >&2
    exit 1
  fi
done
"$APP_BIN_DIR/opencut-apple-asr" status >/dev/null
"$APP_BIN_DIR/opencut-face"
"$APP_BIN_DIR/ffmpeg" -version >/dev/null
"$APP_BIN_DIR/ffprobe" -version >/dev/null
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  codesign --verify --deep --strict "target/release/bundle/macos/OpenCut.app"
fi

if [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]]; then
  DMG_PATH="$(ls -t target/release/bundle/dmg/*.dmg | head -n 1)"
  echo "[release-macos] 3/3 提交 Apple 公证: $DMG_PATH"
  xcrun notarytool submit "$DMG_PATH" \
    --apple-id "$APPLE_ID" \
    --team-id "$APPLE_TEAM_ID" \
    --password "$APPLE_APP_SPECIFIC_PASSWORD" \
    --wait
  xcrun stapler staple "$DMG_PATH"
  echo "[release-macos] 公证与装订完成: $DMG_PATH"
else
  echo "[release-macos] 3/3 跳过公证（如需公证，请配置 APPLE_ID / APPLE_TEAM_ID / APPLE_APP_SPECIFIC_PASSWORD）"
fi
