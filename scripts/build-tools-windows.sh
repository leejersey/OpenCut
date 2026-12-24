#!/usr/bin/env bash
set -euo pipefail

# 交叉编译随 Windows 版打包的 ffmpeg / ffprobe（LGPL，不含 x264 / x265）与 whisper-cli。
# 在 Debian / Ubuntu 上运行；macOS 或 Windows 上可借助 Docker：
#   docker run --rm -v "$PWD:/src" -w /src debian:trixie-slim scripts/build-tools-windows.sh
# - 编码器与封装格式同 macOS 版；H.264 用显卡（NVIDIA NVENC / AMD AMF / 系统 Media Foundation）或系统自带软件编码器；
# - 源码固定版本并校验 SHA-256；产物按本脚本内容缓存，脚本没变就不重复编译。

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
DAV1D_VERSION=1.5.5
DAV1D_SHA256=afc5378daba30eafd11d7b4f0ec863270d7b175f38393a2e1e0ff76f3a45c8b9
LAME_VERSION=4.1
LAME_SHA256=9e429838b6f7d222c1c8b13aba22adf51a3dbb5e85ef835a1a9dc3d17967bb11
NVCODEC_VERSION=n12.2.72.0
NVCODEC_SHA256=dbeaec433d93b850714760282f1d0992b1254fc3b5a6cb7d76fc1340a1e47563
AMF_VERSION=v1.5.3
AMF_SHA256=0f521ad98041f8001147cded4a660127f18b1c27a801a5cd691bda1fa48381be
WHISPER_VERSION=v1.9.6
WHISPER_SHA256=7ab15dc88022d2425ad94dcffd8abbf1b6d7018089b4e48d6b40780738e0b445

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="$ROOT_DIR/apps/desktop/src-tauri/binaries"
TRIPLE=x86_64-pc-windows-msvc
HOST=x86_64-w64-mingw32
CACHE="$ROOT_DIR/target/windows-tools"
LICENSES="$OUT_DIR/licenses-windows"
STAMP="$(sha256sum "$0" | cut -d' ' -f1)"
JOBS="${JOBS:-$(nproc)}"

if [[ -f "$OUT_DIR/ffmpeg-$TRIPLE.exe" && -f "$OUT_DIR/ffprobe-$TRIPLE.exe" && -f "$OUT_DIR/whisper-cli-$TRIPLE.exe" && "$(cat "$LICENSES/.stamp" 2>/dev/null)" == "$STAMP" ]]; then
  echo "[windows-tools] 已是最新，跳过编译"
  exit 0
fi

if ! command -v "$HOST-gcc-posix" >/dev/null || ! command -v meson >/dev/null; then
  export DEBIAN_FRONTEND=noninteractive
  SUDO=""; [[ $EUID -eq 0 ]] || SUDO=sudo
  $SUDO apt-get update -qq
  $SUDO apt-get install -y -qq --no-install-recommends \
    ca-certificates curl xz-utils bzip2 make nasm pkg-config meson ninja-build cmake \
    gcc g++ gcc-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-posix libz-mingw-w64-dev >/dev/null
fi

# 在容器自己的磁盘上编译，比挂载目录快得多；只有下载的源码包和成品写回仓库
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
PREFIX="$WORK/prefix"
mkdir -p "$CACHE" "$OUT_DIR" "$PREFIX/lib/pkgconfig"

# fetch <名称> <下载地址> <sha256>：下载、校验并解压到 $WORK/<名称>
fetch() {
  local file="$CACHE/$1-$(basename "$2")"
  if [[ ! -f "$file" ]] || ! echo "$3  $file" | sha256sum -c - >/dev/null 2>&1; then
    curl -fL --retry 3 -sS -o "$file" "$2"
  fi
  echo "$3  $file" | sha256sum -c - >/dev/null || { echo "[windows-tools] $1 源码校验失败" >&2; exit 1; }
  mkdir "$WORK/$1"
  tar -xf "$file" -C "$WORK/$1" --strip-components=1
}
# step <日志名> <命令…>：输出写日志，失败时显示结尾（bash 在这种调用里不理会 set -e，函数内要自己用 && 串起来）
step() {
  local log="$WORK/$1.log"; shift
  "$@" >"$log" 2>&1 || { tail -30 "$log" >&2; exit 1; }
}

FFMPEG_URL="https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
DAV1D_URL="https://code.videolan.org/videolan/dav1d/-/archive/$DAV1D_VERSION/dav1d-$DAV1D_VERSION.tar.bz2"
LAME_URL="https://downloads.sourceforge.net/project/lame/lame/$LAME_VERSION/lame-$LAME_VERSION.tar.gz"
NVCODEC_URL="https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$NVCODEC_VERSION.tar.gz"
AMF_URL="https://github.com/GPUOpen-LibrariesAndSDKs/AMF/releases/download/$AMF_VERSION/AMF-headers-$AMF_VERSION.tar.gz"
WHISPER_URL="https://github.com/ggml-org/whisper.cpp/archive/refs/tags/$WHISPER_VERSION.tar.gz"

echo "[windows-tools] 1/5 下载并校验源码"
fetch ffmpeg "$FFMPEG_URL" "$FFMPEG_SHA256"
fetch dav1d "$DAV1D_URL" "$DAV1D_SHA256"
fetch lame "$LAME_URL" "$LAME_SHA256"
fetch nvcodec "$NVCODEC_URL" "$NVCODEC_SHA256"
fetch amf "$AMF_URL" "$AMF_SHA256"
fetch whisper "$WHISPER_URL" "$WHISPER_SHA256"

echo "[windows-tools] 2/5 编译 dav1d"
cat >"$WORK/mingw.meson" <<EOF
[binaries]
c = '$HOST-gcc-posix'
cpp = '$HOST-g++-posix'
ar = '$HOST-ar'
strip = '$HOST-strip'
windres = '$HOST-windres'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
step dav1d-setup meson setup "$WORK/dav1d/build" "$WORK/dav1d" --cross-file "$WORK/mingw.meson" --prefix "$PREFIX" --libdir lib \
  --buildtype release --default-library static -Denable_tools=false -Denable_tests=false
step dav1d ninja -C "$WORK/dav1d/build" -j "$JOBS" install

echo "[windows-tools] 3/5 编译 LAME，安装显卡编码头文件"
build_lame() {
  cd "$WORK/lame" &&
    ./configure --host="$HOST" CC="$HOST-gcc-posix" --prefix="$PREFIX" --disable-shared --enable-static --disable-frontend --disable-decoder &&
    make -j"$JOBS" && make install
}
(step lame build_lame)
step nvcodec make -C "$WORK/nvcodec" PREFIX="$PREFIX" install
mkdir -p "$PREFIX/include"
cp -r "$WORK/amf/AMF" "$PREFIX/include/AMF"

echo "[windows-tools] 4/5 编译 ffmpeg"
CONFIGURE_ARGS=(
  --enable-static --disable-shared --disable-autodetect --disable-debug --disable-doc --disable-ffplay --disable-network
  --enable-zlib --enable-libdav1d --enable-libmp3lame
  --enable-mediafoundation --enable-ffnvcodec --enable-nvenc --enable-amf
  --disable-indevs --enable-indev=lavfi --disable-outdevs
  --disable-encoders
  --enable-encoder=h264_nvenc,hevc_nvenc,h264_amf,hevc_amf,h264_mf,hevc_mf,aac,libmp3lame,pcm_s16le,pcm_s24le,pcm_f32le,rawvideo,wrapped_avframe,png,mjpeg
  --disable-muxers
  --enable-muxer=mp4,mov,ipod,adts,mp3,wav,pcm_s16le,pcm_f32le,rawvideo,image2,image2pipe,null
)
build_ffmpeg() {
  cd "$WORK/ffmpeg" || return 1
  PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig" ./configure --prefix="$PREFIX" --pkg-config=pkg-config --pkg-config-flags=--static \
    --arch=x86_64 --target-os=mingw32 --cross-prefix="$HOST-" --cc="$HOST-gcc-posix" --cxx="$HOST-g++-posix" \
    --extra-cflags="-I$PREFIX/include" --extra-ldflags="-L$PREFIX/lib -static" "${CONFIGURE_ARGS[@]}" ||
    { tail -30 ffbuild/config.log; return 1; }
  make -j"$JOBS" ffmpeg.exe ffprobe.exe
}
(step ffmpeg build_ffmpeg)

echo "[windows-tools] 5/5 编译 whisper-cli"
# 让程序按 UTF-8 理解命令行和文件名，否则中文用户名下打不开模型
cat >"$WORK/utf8.manifest" <<'EOF'
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly manifestVersion="1.0" xmlns="urn:schemas-microsoft-com:asm.v1">
  <application><windowsSettings>
    <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
  </windowsSettings></application>
</assembly>
EOF
echo '1 24 "utf8.manifest"' >"$WORK/utf8.rc"
(cd "$WORK" && "$HOST-windres" utf8.rc -O coff -o utf8.o)
build_whisper() {
  cmake -S "$WORK/whisper" -B "$WORK/whisper/build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64 \
    -DCMAKE_C_COMPILER="$HOST-gcc-posix" -DCMAKE_CXX_COMPILER="$HOST-g++-posix" -DCMAKE_RC_COMPILER="$HOST-windres" \
    -DCMAKE_EXE_LINKER_FLAGS="-static $WORK/utf8.o" -DCMAKE_C_FLAGS=-D_WIN32_WINNT=0x0A00 -DCMAKE_CXX_FLAGS=-D_WIN32_WINNT=0x0A00 \
    -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_OPENMP=OFF \
    -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF &&
    cmake --build "$WORK/whisper/build" -j "$JOBS" --target whisper-cli
}
step whisper build_whisper

declare -A BUILT=([ffmpeg]="$WORK/ffmpeg/ffmpeg.exe" [ffprobe]="$WORK/ffmpeg/ffprobe.exe" [whisper-cli]="$WORK/whisper/build/bin/whisper-cli.exe")
for tool in "${!BUILT[@]}"; do
  "$HOST-strip" "${BUILT[$tool]}"
  # 只允许依赖系统自带的 DLL，否则换台电脑就启动不了
  if "$HOST-objdump" -p "${BUILT[$tool]}" | grep "DLL Name" | grep -iE "libgcc|libstdc|winpthread|zlib|libomp|vcomp|msvcp|vcruntime"; then
    echo "[windows-tools] 错误：$tool 依赖了非系统库" >&2
    exit 1
  fi
done

rm -rf "$LICENSES"
mkdir -p "$LICENSES"
cp "$WORK/ffmpeg/COPYING.LGPLv2.1" "$LICENSES/FFmpeg-LGPL-2.1.txt"
cp "$WORK/dav1d/COPYING" "$LICENSES/dav1d-BSD-2-Clause.txt"
cp "$WORK/lame/COPYING" "$LICENSES/LAME-LGPL.txt"
cp "$WORK/whisper/LICENSE" "$LICENSES/whisper.cpp-MIT.txt"
cat >"$LICENSES/README.txt" <<EOF
OpenCut bundles unmodified builds of the following software as separate executables (ffmpeg, ffprobe, whisper-cli):

FFmpeg $FFMPEG_VERSION (LGPL-2.1-or-later)  $FFMPEG_URL
dav1d $DAV1D_VERSION (BSD-2-Clause)          $DAV1D_URL
LAME $LAME_VERSION (LGPL)                    $LAME_URL
whisper.cpp $WHISPER_VERSION (MIT)           $WHISPER_URL

FFmpeg configure options:
${CONFIGURE_ARGS[*]}

The complete build script is scripts/build-tools-windows.sh in the OpenCut source repository.
EOF
for tool in "${!BUILT[@]}"; do
  cp "${BUILT[$tool]}" "$OUT_DIR/$tool-$TRIPLE.exe"
done
echo "$STAMP" >"$LICENSES/.stamp"
du -h "$OUT_DIR"/*-"$TRIPLE.exe"
echo "[windows-tools] 完成"
