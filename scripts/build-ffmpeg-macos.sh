#!/usr/bin/env bash
set -euo pipefail

# 编译随应用打包的精简版 ffmpeg / ffprobe（LGPL，不含 x264 / x265）
# - 解码 / 解封装全部保留（导入兼容性优先），编码器与封装格式只留应用用到的；
# - H.264 用系统 VideoToolbox（硬件，或苹果自带软件编码器），AV1 解码用 dav1d，云端转写的 MP3 用 LAME；
# - 源码固定版本并校验 SHA-256；产物按本脚本内容缓存，脚本没变就不重复编译。

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
DAV1D_VERSION=1.5.5
DAV1D_SHA256=afc5378daba30eafd11d7b4f0ec863270d7b175f38393a2e1e0ff76f3a45c8b9
LAME_VERSION=4.1
LAME_SHA256=9e429838b6f7d222c1c8b13aba22adf51a3dbb5e85ef835a1a9dc3d17967bb11
MESON_VERSION=1.13.0
NINJA_VERSION=1.13.0
MIN_MACOS=12.0

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
  echo "[ffmpeg] 目前只支持在 Apple 芯片的 Mac 上编译" >&2
  exit 1
fi
OUT_DIR="$ROOT_DIR/apps/desktop/src-tauri/binaries"
TRIPLE=aarch64-apple-darwin
WORK="$ROOT_DIR/target/ffmpeg-build"
PREFIX="$WORK/prefix"
STAMP="$(shasum -a 256 "$0" | cut -d' ' -f1)"
JOBS="$(sysctl -n hw.ncpu)"

if [[ -x "$OUT_DIR/ffmpeg-$TRIPLE" && -x "$OUT_DIR/ffprobe-$TRIPLE" && "$(cat "$OUT_DIR/licenses/.stamp" 2>/dev/null)" == "$STAMP" ]]; then
  echo "[ffmpeg] 已是最新，跳过编译"
  exit 0
fi

mkdir -p "$WORK/downloads" "$OUT_DIR"

# fetch <名称> <下载地址> <sha256>：下载、校验并解压到全新的 $WORK/<名称>
fetch() {
  local file="$WORK/downloads/$(basename "$2")"
  if [[ ! -f "$file" ]] || ! echo "$3  $file" | shasum -a 256 -c - >/dev/null 2>&1; then
    curl -fL --retry 3 -sS -o "$file" "$2"
  fi
  echo "$3  $file" | shasum -a 256 -c - >/dev/null || { echo "[ffmpeg] $1 源码校验失败" >&2; exit 1; }
  rm -rf "${WORK:?}/$1"
  mkdir "$WORK/$1"
  tar -xf "$file" -C "$WORK/$1" --strip-components=1
}

export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
FFMPEG_URL="https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
DAV1D_URL="https://code.videolan.org/videolan/dav1d/-/archive/$DAV1D_VERSION/dav1d-$DAV1D_VERSION.tar.bz2"
LAME_URL="https://downloads.sourceforge.net/project/lame/lame/$LAME_VERSION/lame-$LAME_VERSION.tar.gz"

echo "[ffmpeg] 1/4 下载并校验源码"
rm -rf "$PREFIX"
fetch ffmpeg "$FFMPEG_URL" "$FFMPEG_SHA256"
fetch dav1d "$DAV1D_URL" "$DAV1D_SHA256"
fetch lame "$LAME_URL" "$LAME_SHA256"

echo "[ffmpeg] 2/4 编译 dav1d"
[[ -x "$WORK/venv/bin/meson" ]] || {
  python3 -m venv "$WORK/venv"
  "$WORK/venv/bin/pip" install -q "meson==$MESON_VERSION" "ninja==$NINJA_VERSION"
}
export PATH="$WORK/venv/bin:$PATH"
meson setup "$WORK/dav1d/build" "$WORK/dav1d" --prefix "$PREFIX" --libdir lib --buildtype release \
  --default-library static -Denable_tools=false -Denable_tests=false >"$WORK/dav1d.log"
ninja -C "$WORK/dav1d/build" install >>"$WORK/dav1d.log"

echo "[ffmpeg] 3/4 编译 LAME"
(
  cd "$WORK/lame"
  ./configure --prefix="$PREFIX" --disable-shared --enable-static --disable-frontend --disable-decoder
  make -j"$JOBS"
  make install
) >"$WORK/lame.log" 2>&1 || { tail -20 "$WORK/lame.log" >&2; exit 1; }

echo "[ffmpeg] 4/4 编译 ffmpeg"
CONFIGURE_ARGS=(
  --enable-static --disable-shared --disable-autodetect --disable-debug --disable-doc --disable-ffplay --disable-network
  --enable-videotoolbox --enable-audiotoolbox --enable-zlib --enable-bzlib --enable-libdav1d --enable-libmp3lame
  --disable-indevs --enable-indev=lavfi --disable-outdevs
  --disable-encoders
  --enable-encoder=h264_videotoolbox,hevc_videotoolbox,aac,libmp3lame,pcm_s16le,pcm_s24le,pcm_f32le,rawvideo,wrapped_avframe,png,mjpeg
  --disable-muxers
  --enable-muxer=mp4,mov,ipod,adts,mp3,wav,pcm_s16le,pcm_f32le,rawvideo,image2,image2pipe,null
)
(
  cd "$WORK/ffmpeg"
  PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig" ./configure --prefix="$PREFIX" --pkg-config-flags=--static \
    --extra-cflags="-I$PREFIX/include" --extra-ldflags="-L$PREFIX/lib -Wl,-dead_strip" "${CONFIGURE_ARGS[@]}"
  make -j"$JOBS" ffmpeg ffprobe
) >"$WORK/ffmpeg.log" 2>&1 || { tail -30 "$WORK/ffmpeg.log" >&2; exit 1; }

# 只允许依赖系统自带的库，否则换台电脑就启动不了
for tool in ffmpeg ffprobe; do
  if otool -L "$WORK/ffmpeg/$tool" | tail -n +2 | grep -vE '^\s+(/usr/lib/|/System/Library/)'; then
    echo "[ffmpeg] 错误：$tool 依赖了非系统库" >&2
    exit 1
  fi
done

rm -rf "$OUT_DIR/licenses"
mkdir -p "$OUT_DIR/licenses"
cp "$WORK/ffmpeg/COPYING.LGPLv2.1" "$OUT_DIR/licenses/FFmpeg-LGPL-2.1.txt"
cp "$WORK/dav1d/COPYING" "$OUT_DIR/licenses/dav1d-BSD-2-Clause.txt"
cp "$WORK/lame/COPYING" "$OUT_DIR/licenses/LAME-LGPL.txt"
cat >"$OUT_DIR/licenses/README.txt" <<EOF
OpenCut bundles unmodified builds of the following software as separate executables (ffmpeg, ffprobe):

FFmpeg $FFMPEG_VERSION (LGPL-2.1-or-later)  $FFMPEG_URL
dav1d $DAV1D_VERSION (BSD-2-Clause)          $DAV1D_URL
LAME $LAME_VERSION (LGPL)                    $LAME_URL

FFmpeg configure options:
${CONFIGURE_ARGS[*]}

The complete build script is scripts/build-ffmpeg-macos.sh in the OpenCut source repository.
EOF
for tool in ffmpeg ffprobe; do
  cp "$WORK/ffmpeg/$tool" "$OUT_DIR/$tool-$TRIPLE"
done
echo "$STAMP" >"$OUT_DIR/licenses/.stamp"
echo "[ffmpeg] 完成：$(du -ch "$OUT_DIR/ffmpeg-$TRIPLE" "$OUT_DIR/ffprobe-$TRIPLE" | tail -1 | cut -f1)"
