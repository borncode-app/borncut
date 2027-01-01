#!/usr/bin/env bash
# Cross-builds the lean Windows x64 ffmpeg.exe used by BornCut inside the Linux MinGW container.
# Run from the repository root with the repository mounted at /work:
#   docker run --rm --name borncut-lean-ffmpeg -v "$PWD:/work" -w /work born-lean-ffmpeg-builder \
#       bash tools/lean-ffmpeg/build.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${ROOT:-/work}"
BUILD_DIR="$ROOT/build/lean"
SRC_DIR="$BUILD_DIR/src"
PREFIX="$BUILD_DIR/prefix"
OUT_DIR="${OUT_DIR:-$ROOT/dist/lean}"
JOBS="${JOBS:-$(nproc)}"

FFMPEG_VERSION="9.1"
FFMPEG_SHA256="1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433"
DAV1D_COMMIT="6c7bee685677fd997a431302be4fea8ea4017606"
DAV1D_SHA256="725d0ebe5bd19316aaaeee84a170b0f6f3930fc7cf53fa0c5bbe3c86ba1c2b15"
NV_COMMIT="88fee5c37318c991a8762d423530f91681e32e3a"
NV_SHA256="a5f838f82e6208505102c2ce257673288846b18092f1f66368340b1338cd93f4"
X264_COMMIT="31e19f92f00c7003fa115047ce50978bc98c3a0d"
X264_SHA256="d053c9d86988d6bc78237ca5205865c5ddf99c98ef4cd9927eec8f6d388f6dd9"
ZLIB_COMMIT="da607da739fa6047df13e66a2af6b8bec7c2a498"
ZLIB_SHA256="b9258cf6254e7f7c37f1cd61dba943a1c5ea3cff5718c789834dac359094f5f7"
LAME_VERSION="3.100"
LAME_SHA256="ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e"

# Keep these package version pins in sync with the Debian source files in
# tools/lean-ffmpeg/make-source-bundle.py (gcc-14_14.2.0-19, gcc-mingw-w64_27,
# mingw-w64_12.0.0-5).
GCC_DEB_VERSION="14.2.0-19"
GCC_MINGW_W64_VERSION="27"
MINGW_W64_VERSION="12.0.0-5"

CC="x86_64-w64-mingw32-gcc"
AR="x86_64-w64-mingw32-ar"
RANLIB="x86_64-w64-mingw32-ranlib"
STRIP="x86_64-w64-mingw32-strip"
CROSS_PREFIX="x86_64-w64-mingw32-"

mkdir -p "$BUILD_DIR"
exec > >(tee "$BUILD_DIR/build.log") 2>&1

ROOT="$ROOT" bash "$SCRIPT_DIR/extract-mingw-doc.sh"

echo "== toolchain =="
"$CC" --version | sed -n '1p'
"${CROSS_PREFIX}ld" --version | sed -n '1p'
nasm -v
meson --version
if command -v dpkg-query >/dev/null 2>&1; then
    dpkg-query -W -f='${Package} ${Version}\n' \
        gcc-mingw-w64-x86-64-win32 \
        gcc-mingw-w64-x86-64-win32-runtime \
        gcc-mingw-w64-base \
        gcc-14 \
        binutils-mingw-w64-x86-64 \
        mingw-w64-x86-64-dev \
        mingw-w64-common \
        nasm \
        meson
fi

check_source_version() {
    local package="$1" expected="$2" label="$3" actual
    if ! actual="$(dpkg-query -W -f='${source:Version}' "$package" 2>/dev/null)"; then
        echo "ERROR: installed $label package $package is missing; expected source version $expected pinned in make-source-bundle.py" >&2
        exit 1
    fi
    if [ "$actual" != "$expected" ]; then
        echo "ERROR: installed $label package $package source version $actual does not match pinned $expected in make-source-bundle.py" >&2
        exit 1
    fi
}
if ! command -v dpkg-query >/dev/null 2>&1; then
    echo "ERROR: dpkg-query is required to verify the pinned toolchain package versions" >&2
    exit 1
fi
check_source_version gcc-14 "$GCC_DEB_VERSION" "GCC"
check_source_version gcc-mingw-w64-x86-64-win32 "$GCC_MINGW_W64_VERSION" "gcc-mingw-w64"
check_source_version gcc-mingw-w64-x86-64-win32-runtime "$GCC_MINGW_W64_VERSION" "gcc-mingw-w64 runtime"
check_source_version gcc-mingw-w64-base "$GCC_MINGW_W64_VERSION" "gcc-mingw-w64 base"
check_source_version mingw-w64-x86-64-dev "$MINGW_W64_VERSION" "mingw-w64"
check_source_version mingw-w64-common "$MINGW_W64_VERSION" "mingw-w64 common"
gcc_mingw_binary_version="$(dpkg-query -W -f='${Version}' gcc-mingw-w64-x86-64-win32 2>/dev/null || true)"
expected_gcc_mingw_binary="$GCC_DEB_VERSION+$GCC_MINGW_W64_VERSION"
if [[ "$gcc_mingw_binary_version" != "$expected_gcc_mingw_binary" && "$gcc_mingw_binary_version" != "$expected_gcc_mingw_binary"+b* ]]; then
    echo "ERROR: installed gcc-mingw-w64-x86-64-win32 version '$gcc_mingw_binary_version' does not match pinned GCC $GCC_DEB_VERSION + gcc-mingw-w64 $GCC_MINGW_W64_VERSION" >&2
    exit 1
fi
echo "Toolchain package versions match make-source-bundle.py pins"
echo "OUT_DIR=$OUT_DIR JOBS=$JOBS"

fetch() {
    local name="$1" url="$2" sha="$3"
    local archive="$BUILD_DIR/$name"
    if [ ! -f "$archive" ] || ! echo "$sha  $archive" | sha256sum -c --status; then
        echo "Downloading $name"
        curl -fsSL --retry 3 "$url" -o "$archive.part"
        mv "$archive.part" "$archive"
    fi
    echo "$sha  $archive" | sha256sum -c -
}

fetch ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" "$FFMPEG_SHA256"
fetch dav1d.tar.gz "https://github.com/videolan/dav1d/archive/${DAV1D_COMMIT}.tar.gz" "$DAV1D_SHA256"
fetch nv.tar.gz "https://github.com/FFmpeg/nv-codec-headers/archive/${NV_COMMIT}.tar.gz" "$NV_SHA256"
fetch x264.tar.gz "https://github.com/mirror/x264/archive/${X264_COMMIT}.tar.gz" "$X264_SHA256"
fetch zlib.tar.gz "https://github.com/madler/zlib/archive/${ZLIB_COMMIT}.tar.gz" "$ZLIB_SHA256"
# SourceForge blocks the build network; this is the same upstream 3.100 tarball
# (SHA-256 ddfe36...) mirrored by the GStreamer project.
fetch lame.tar.gz "https://origin.gstreamer.freedesktop.org/data/src/mirror/lame/lame-${LAME_VERSION}.tar.gz" "$LAME_SHA256"

rm -rf "$SRC_DIR" "$PREFIX"
mkdir -p "$SRC_DIR"/{ffmpeg,dav1d,nv,x264,zlib,lame} "$PREFIX"/{include,lib/pkgconfig,bin}

extract() {
    local archive="$1" dest="$2"
    tar -xf "$BUILD_DIR/$archive" -C "$dest" --strip-components=1
}

extract ffmpeg.tar.xz "$SRC_DIR/ffmpeg"
extract dav1d.tar.gz "$SRC_DIR/dav1d"
extract nv.tar.gz "$SRC_DIR/nv"
extract x264.tar.gz "$SRC_DIR/x264"
extract zlib.tar.gz "$SRC_DIR/zlib"
extract lame.tar.gz "$SRC_DIR/lame"

export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
export PKG_CONFIG_PATH=""
export CFLAGS=""
export CXXFLAGS=""
export LDFLAGS=""

echo "== zlib =="
(
    cd "$SRC_DIR/zlib"
    make -f win32/Makefile.gcc PREFIX="$CROSS_PREFIX" -j"$JOBS" libz.a
    install -m 0644 zlib.h zconf.h "$PREFIX/include/"
    install -m 0644 libz.a "$PREFIX/lib/"
)

echo "== nv-codec-headers =="
(
    cd "$SRC_DIR/nv"
    make install PREFIX="$PREFIX" LIBDIR=lib
)

echo "== lame =="
(
    cd "$SRC_DIR/lame"
    ./configure \
        --prefix="$PREFIX" \
        --host=x86_64-w64-mingw32 \
        --enable-static \
        --disable-shared \
        --disable-frontend \
        --disable-decoder \
        --disable-gtktest
    make -j"$JOBS"
    make install
)

echo "== x264 =="
(
    cd "$SRC_DIR/x264"
    ./configure \
        --prefix="$PREFIX" \
        --host=x86_64-w64-mingw32 \
        --cross-prefix="$CROSS_PREFIX" \
        --enable-static \
        --disable-cli \
        --disable-opencl \
        --disable-interlaced \
        --disable-avs \
        --disable-swscale \
        --disable-lavf \
        --disable-ffms \
        --disable-gpac \
        --disable-lsmash \
        --bit-depth=8
    make -j"$JOBS"
    make install
)

echo "== dav1d =="
cat > "$BUILD_DIR/dav1d-cross.txt" <<EOF
[binaries]
c = '$CC'
ar = '$AR'
strip = '$STRIP'
windres = '${CROSS_PREFIX}windres'
pkgconfig = 'pkg-config'

[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'

[properties]
needs_exe_wrapper = true
EOF
(
    cd "$SRC_DIR/dav1d"
    meson setup build \
        --cross-file "$BUILD_DIR/dav1d-cross.txt" \
        --prefix="$PREFIX" \
        --libdir=lib \
        --buildtype=release \
        --default-library=static \
        -Denable_tools=false \
        -Denable_tests=false \
        -Denable_examples=false \
        -Denable_docs=false
    ninja -C build -j"$JOBS"
    meson install -C build
)

echo "== ffmpeg =="
(
    cd "$SRC_DIR/ffmpeg"
    ./configure \
        --prefix="$PREFIX" \
        --arch=x86_64 \
        --target-os=mingw32 \
        --enable-cross-compile \
        --cross-prefix="$CROSS_PREFIX" \
        --pkg-config=pkg-config \
        --pkg-config-flags=--static \
        --extra-cflags="-I$PREFIX/include" \
        --extra-ldflags="-L$PREFIX/lib -static" \
        --disable-autodetect \
        --disable-network \
        --disable-doc \
        --disable-debug \
        --disable-ffplay \
        --disable-ffprobe \
        --enable-gpl \
        --enable-zlib \
        --enable-libdav1d \
        --enable-libx264 \
        --enable-libmp3lame \
        --enable-ffnvcodec \
        --enable-nvenc \
        --enable-nvdec \
        --disable-cuvid \
        --disable-encoders \
        --enable-encoder=libx264 \
        --enable-encoder=h264_nvenc \
        --enable-encoder=aac \
        --enable-encoder=mjpeg \
        --enable-encoder=pcm_s16le \
        --enable-encoder=pcm_f32le \
        --enable-encoder=rawvideo \
        --enable-encoder=libmp3lame \
        --disable-indevs \
        --enable-indev=lavfi \
        --disable-outdevs \
        --disable-protocol=prompeg
    make -j"$JOBS"
)

mkdir -p "$OUT_DIR"
cp "$SRC_DIR/ffmpeg/ffmpeg_g.exe" "$BUILD_DIR/ffmpeg-unstripped.exe"
cp "$SRC_DIR/ffmpeg/ffmpeg.exe" "$OUT_DIR/ffmpeg.exe"
"$STRIP" --strip-all "$OUT_DIR/ffmpeg.exe"

file "$OUT_DIR/ffmpeg.exe"
ls -l "$BUILD_DIR/ffmpeg-unstripped.exe" "$OUT_DIR/ffmpeg.exe"
"${CROSS_PREFIX}objdump" -p "$OUT_DIR/ffmpeg.exe" | sed -n '/DLL Name/p'
