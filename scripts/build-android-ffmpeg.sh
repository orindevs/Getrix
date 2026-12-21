#!/usr/bin/env bash
# Build the bundled Android ffmpeg/ffprobe pair (arm64-v8a, API 24+).
#
# License route: FFmpeg LGPL-2.1-or-later build. This script never
# passes --enable-gpl, --enable-version3 or --enable-nonfree, and
# the only external libraries are LAME (LGPL-2.0-or-later, MP3
# encode), libopus / libogg / libvorbis (BSD-3-Clause) and zlib.
# No x264/x265/fdk-aac/OpenSSL. See docs/ANDROID_FFMPEG.md for the
# compliance checklist (source offer etc.) that must accompany a
# release shipping these binaries.
#
# Why build instead of a prebuilt: the old ffmpeg-kit LGPL AARs were
# retired and removed from Maven Central (2025); maintained forks
# ship a full-size library set and a Java wrapper we do not need —
# yt-dlp needs plain executables it can exec via --ffmpeg-location.
# BtbN/yt-dlp desktop builds are GPL and/or glibc, not bionic.
# A minimal component set (merge = stream copy, audio convert,
# subtitle embed/convert, thumbnail embed) keeps each binary small.
#
# Output (default): app/src-tauri/gen/android/app/src/main/jniLibs/
#   arm64-v8a/libffmpeg.so + libffprobe.so
# jniLibs + extractNativeLibs (useLegacyPackaging) puts real
# executable files in nativeLibraryDir, which Android permits
# exec'ing (same route as libqjs.so). yt-dlp derives the ffprobe
# path from the libffmpeg.so filename, hence the exact names.
# x86_64 (emulator) intentionally gets nothing: discovery returns
# None there and the app keeps its honest no-ffmpeg downgrade.
#
# Usage: ANDROID_NDK_HOME=/path/to/ndk scripts/build-android-ffmpeg.sh
# Env: GETRIX_FFMPEG_WORK (scratch dir), GETRIX_FFMPEG_OUT (dest dir),
#      JOBS (parallel make jobs, default nproc).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${GETRIX_FFMPEG_OUT:-$ROOT/app/src-tauri/gen/android/app/src/main/jniLibs/arm64-v8a}"
WORK="${GETRIX_FFMPEG_WORK:-$(mktemp -d /tmp/getrix-ffmpeg.XXXXXX)}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"
API=24

# Pinned sources (sha256 verified before every build).
FFMPEG_VER=8.1.4
FFMPEG_URL="https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VER}.tar.xz"
FFMPEG_SHA=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
LAME_VER=3.100
LAME_URL="https://downloads.sourceforge.net/project/lame/lame/${LAME_VER}/lame-${LAME_VER}.tar.gz"
LAME_SHA=ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e
OPUS_VER=1.5.2
OPUS_URL="https://downloads.xiph.org/releases/opus/opus-${OPUS_VER}.tar.gz"
OPUS_SHA=65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1
OGG_VER=1.3.5
OGG_URL="https://downloads.xiph.org/releases/ogg/libogg-${OGG_VER}.tar.xz"
OGG_SHA=c4d91be36fc8e54deae7575241e03f4211eb102afb3fc0775fbbc1b740016705
VORBIS_VER=1.3.7
VORBIS_URL="https://downloads.xiph.org/releases/vorbis/libvorbis-${VORBIS_VER}.tar.xz"
VORBIS_SHA=b33cc4934322bcbf6efcbacf49e3ca01aadbea4114ec9589d1b1e9d20f72954b

# --- NDK discovery -------------------------------------------------
NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "$NDK" ]; then
  for base in "${ANDROID_HOME:-}" "$HOME/Android/Sdk" \
              "$ROOT/../android-sdk"; do
    [ -n "$base" ] || continue
    # Highest versioned NDK under <sdk>/ndk, if any.
    cand="$(ls -d "$base"/ndk/*/ 2>/dev/null | sort -V | tail -1 || true)"
    if [ -n "$cand" ]; then NDK="${cand%/}"; break; fi
  done
fi
[ -n "$NDK" ] && [ -d "$NDK/toolchains/llvm" ] || {
  echo "build-android-ffmpeg: set ANDROID_NDK_HOME to an NDK (r26+)" >&2
  exit 1
}
HOST_TAG="$(ls "$NDK/toolchains/llvm/prebuilt" | head -1)"
BIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin"
TARGET="aarch64-linux-android${API}"
export CC="$BIN/${TARGET}-clang" CXX="$BIN/${TARGET}-clang++"
export AR="$BIN/llvm-ar" RANLIB="$BIN/llvm-ranlib" STRIP="$BIN/llvm-strip"
export NM="$BIN/llvm-nm" LD="$BIN/ld.lld"
# 16 KB page alignment (Android 15+ / Play requirement) + size.
export CFLAGS="-Os -fPIC"
export LDFLAGS="-Wl,-z,max-page-size=16384"
PREFIX="$WORK/prefix"
mkdir -p "$WORK/src" "$PREFIX" "$OUT"
export PKG_CONFIG_LIBDIR="$PREFIX/lib/pkgconfig"
export PKG_CONFIG_PATH=""

fetch() { # url sha file
  local file="$WORK/src/$3"
  if [ ! -f "$file" ]; then curl -fsSL -o "$file" "$1"; fi
  echo "$2  $file" | sha256sum -c - >/dev/null || {
    echo "build-android-ffmpeg: sha256 mismatch for $3" >&2; exit 1; }
}
fetch "$FFMPEG_URL" "$FFMPEG_SHA" "ffmpeg-${FFMPEG_VER}.tar.xz"
fetch "$LAME_URL" "$LAME_SHA" "lame-${LAME_VER}.tar.gz"
fetch "$OPUS_URL" "$OPUS_SHA" "opus-${OPUS_VER}.tar.gz"
fetch "$OGG_URL" "$OGG_SHA" "libogg-${OGG_VER}.tar.xz"
fetch "$VORBIS_URL" "$VORBIS_SHA" "libvorbis-${VORBIS_VER}.tar.xz"

extract() { # tarball dirname
  if [ ! -d "$WORK/$2" ]; then tar -xf "$WORK/src/$1" -C "$WORK"; fi
}
extract "lame-${LAME_VER}.tar.gz" "lame-${LAME_VER}"
extract "opus-${OPUS_VER}.tar.gz" "opus-${OPUS_VER}"
extract "libogg-${OGG_VER}.tar.xz" "libogg-${OGG_VER}"
extract "libvorbis-${VORBIS_VER}.tar.xz" "libvorbis-${VORBIS_VER}"
extract "ffmpeg-${FFMPEG_VER}.tar.xz" "ffmpeg-${FFMPEG_VER}"

build_autotools() { # dir extra-configure-args...
  local dir="$1"; shift
  ( cd "$WORK/$dir"
    ./configure --host=aarch64-linux-android --prefix="$PREFIX" \
      --disable-shared --enable-static --with-pic "$@" >/dev/null
    make -j"$JOBS" >/dev/null
    make install >/dev/null )
}
echo "== LAME ${LAME_VER} (LGPL, libmp3lame)"
build_autotools "lame-${LAME_VER}" \
  --disable-frontend --disable-gtktest --disable-analyzer-hooks \
  --disable-decoder
echo "== libopus ${OPUS_VER} (BSD-3-Clause)"
build_autotools "opus-${OPUS_VER}" \
  --disable-doc --disable-extra-programs
echo "== libogg ${OGG_VER} + libvorbis ${VORBIS_VER} (BSD-3-Clause)"
build_autotools "libogg-${OGG_VER}"
build_autotools "libvorbis-${VORBIS_VER}" --with-ogg="$PREFIX" \
  --disable-examples --disable-docs

echo "== FFmpeg ${FFMPEG_VER} (LGPL-2.1-or-later, minimal components)"
cd "$WORK/ffmpeg-${FFMPEG_VER}"
./configure \
  --target-os=android --arch=aarch64 --cpu=armv8-a \
  --enable-cross-compile --cross-prefix="$BIN/llvm-" \
  --cc="$CC" --cxx="$CXX" --ar="$AR" --ranlib="$RANLIB" \
  --strip="$STRIP" --nm="$NM" \
  --sysroot="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/sysroot" \
  --prefix="$PREFIX" --pkg-config=pkg-config --pkg-config-flags=--static \
  --extra-cflags="-I$PREFIX/include -Os" \
  --extra-ldflags="-L$PREFIX/lib $LDFLAGS" \
  --enable-static --disable-shared --enable-pic --enable-small \
  --disable-debug --disable-doc --disable-ffplay \
  --disable-avdevice --disable-network --disable-autodetect \
  --disable-iconv --disable-everything \
  --enable-ffmpeg --enable-ffprobe \
  --enable-zlib --enable-libmp3lame --enable-libopus \
  --enable-libvorbis \
  --enable-protocol=file,pipe,crypto,data,concat,subfile \
  --enable-demuxer=mov,matroska,webm_dash_manifest,mpegts,mp3,ogg,aac,flac,wav,avi,flv,image2,image2pipe,srt,ass,webvtt,concat \
  --enable-muxer=mp4,mov,ipod,matroska,matroska_audio,webm,ogg,opus,mp3,flac,wav,adts,avi,flv,mpegts,image2,srt,ass,webvtt,lrc \
  --enable-decoder=aac,aac_latm,mp3float,mp2float,opus,vorbis,flac,alac,ac3,eac3,dca,truehd,wmav1,wmav2,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_f64le,pcm_u8,mjpeg,png,webp,gif,bmp,subrip,ass,webvtt,movtext,text \
  --enable-encoder=libmp3lame,aac,libopus,libvorbis,flac,alac,pcm_s16le,mjpeg,png,movtext,subrip,ass,webvtt,text \
  --enable-parser=aac,aac_latm,mpegaudio,opus,vorbis,flac,ac3,h264,hevc,vp8,vp9,av1,mpeg4video,mjpeg,png,webp,dca \
  --enable-bsf=aac_adtstoasc,extract_extradata,dump_extradata,setts,null,vp9_superframe,av1_frame_merge,h264_mp4toannexb,hevc_mp4toannexb,mov2textsub,text2movsub,eac3_core,dca_core \
  --enable-filter=aresample,anull,aformat,apad,atrim,scale,format,null,setsar,settb,fps,trim,volume \
  >"$WORK/ffmpeg-configure.log" 2>&1 || {
    tail -30 "$WORK/ffmpeg-configure.log" >&2; exit 1; }
# Hard license gate: the recorded configuration must stay LGPL.
if grep -Eq -- '--enable-(gpl|nonfree|version3)' \
     "$WORK/ffmpeg-configure.log" ffbuild/config.mak; then
  echo "build-android-ffmpeg: GPL/nonfree flag in configuration" >&2
  exit 1
fi
make -j"$JOBS" ffmpeg ffprobe >"$WORK/ffmpeg-make.log" 2>&1 || {
  tail -30 "$WORK/ffmpeg-make.log" >&2; exit 1; }

"$STRIP" -o "$OUT/libffmpeg.so" ffmpeg
"$STRIP" -o "$OUT/libffprobe.so" ffprobe
chmod 755 "$OUT/libffmpeg.so" "$OUT/libffprobe.so"

echo "== installed"
ls -lh "$OUT/libffmpeg.so" "$OUT/libffprobe.so"
sha256sum "$OUT/libffmpeg.so" "$OUT/libffprobe.so"
# 16 KB LOAD alignment + bionic-only dependencies, when readelf exists.
if command -v readelf >/dev/null; then
  for f in "$OUT/libffmpeg.so" "$OUT/libffprobe.so"; do
    echo "-- $f"
    readelf -lW "$f" | awk '$1=="LOAD"{print "LOAD align",$NF}'
    readelf -dW "$f" | grep NEEDED || true
  done
fi
echo "build-android-ffmpeg: done (work dir $WORK)"
