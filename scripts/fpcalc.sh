#!/usr/bin/env bash
# Build a fully static fpcalc for linux-arm64 (aarch64, musl) or
# linux-armv7 (32-bit ARM, musl, hard float), for Unarr's distroless/static
# image on an ARM host (docs/phase-6-lidarr.md, decision 2: fpcalc stays
# external, mounted like ffprobe).
#
#   scripts/fpcalc.sh build arm64   # .cache/fpcalc/out/fpcalc (aarch64)
#   scripts/fpcalc.sh check arm64   # static? same fingerprint as x86_64?
#   scripts/fpcalc.sh build armv7   # .cache/fpcalc/out-armv7/fpcalc
#   scripts/fpcalc.sh check armv7
#
# Chromaprint publishes a static x86_64 fpcalc, but its arm64 release is
# linked against glibc 2.35 and cannot run without a C library, and it has
# no armv7 release. This recipe builds the same program the same way, with
# musl:
#
# - chromaprint 1.6.0, the release tarball, pinned by SHA-256;
# - FFmpeg 8.0, the version chromaprint 1.6.0's own release links
#   (package/build.sh), configured with the flags of acoustid/ffmpeg-build
#   v8.0-1 (read from the release's libavutil.a): audio demuxers, decoders
#   and parsers only, no network, no programs;
# - zig 0.13.0 (from PyPI, pinned) as the C and C++ cross-compiler, with
#   its bundled musl: no system cross-toolchain and no Docker needed.
#
# armv7 targets ARMv7-A, Thumb-2 and VFPv3-D16, without NEON, as Rust's
# armv7-unknown-linux-musleabihf does, and builds FFmpeg without assembly:
# zig's assembler does not take FFmpeg's ARM .S files, and fpcalc's work
# (decode, resample, one FFT per frame) is light.
#
# `check` asserts the result has no dynamic section and no interpreter,
# then, when qemu-aarch64 or qemu-arm (-static) is installed, fingerprints
# the test clips with it and with chromaprint's x86_64 release
# (upstream/fpcalc.pin) and requires the same output; FPCALC_PIN_STRICT=1
# also requires the binary's SHA-256 to be upstream/fpcalc.pin's
# <arch>.sha256. Requirements: bash, curl, tar, xz, make, cmake, python3
# (venv), readelf; qemu-user-static for the comparison.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
CACHE="${UNARR_CACHE:-$REPO/.cache}/fpcalc"
ARCH="${2:-}"
JOBS="${JOBS:-$(nproc)}"

CHROMAPRINT_VERSION=1.6.0
CHROMAPRINT_URL="https://github.com/acoustid/chromaprint/releases/download/v${CHROMAPRINT_VERSION}/chromaprint-${CHROMAPRINT_VERSION}.tar.gz"
CHROMAPRINT_SHA256=9d33482e56a1389a37a0d6742c376139fa43e3b8a63d29003222b93db2cb40da
FFMPEG_VERSION=8.0
FFMPEG_URL="https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz"
FFMPEG_SHA256=b2751fccb6cc4c77708113cd78b561059b6fa904b24162fa0be2d60273d27b8e
ZIG_VERSION=0.13.0
# PyPI's SHA-256 of its Linux wheels, x86_64 and aarch64: pip installs
# no other bytes. A new ZIG_VERSION needs its own.
ZIG_WHEELS="--hash=sha256:3ce0c9f16547e5d61b32e0d226926e9a2552ef4b91fccf7ab5ea1a623a77824b --hash=sha256:5714a4d46f9246ba6180a0930e23df2bc8bc26e62b5fe0dc798b4afca1903308"
case "$ARCH" in
    # arm64 keeps the paths and flags its pinned bytes were built with.
    arm64) TARGET=aarch64-linux-musl CPU_FLAGS="" OUT="$CACHE/out" WORK="$CACHE/work"
        FF_ARCH=aarch64 FF_EXTRA="" CMAKE_CPU=aarch64 ELF_MACHINE=AArch64 QEMU=qemu-aarch64
        FILE_RE="ELF 64-bit LSB .*ARM aarch64" ;;
    armv7) TARGET=arm-linux-musleabihf CPU_FLAGS=" -mcpu=generic+v7a+vfp3d16+thumb2-neon-d32" OUT="$CACHE/out-armv7"
        WORK="$CACHE/work-armv7" FF_ARCH=arm FF_EXTRA="--disable-asm" CMAKE_CPU=armv7
        ELF_MACHINE=ARM QEMU=qemu-arm
        FILE_RE="ELF 32-bit LSB .*ARM, EABI5" ;;
    *) echo "usage: $0 build|check arm64|armv7" >&2; exit 2 ;;
esac

log() { printf '\e[1;34m[fpcalc]\e[0m %s\n' "$*" >&2; }
die() { printf '\e[1;31m[fpcalc]\e[0m %s\n' "$*" >&2; exit 1; }

fetch() { # url sha256 file
    [ -f "$3" ] || { log "downloading $(basename "$3")"; curl -fsSL -o "$3.part" "$1"; mv "$3.part" "$3"; }
    echo "$2  $3" | sha256sum -c - >/dev/null || die "checksum mismatch for $3"
}

# zig cc wrappers: configure scripts want one word for each tool.
toolchain() {
    local venv="$CACHE/zig-venv" bin="$CACHE/bin"
    # A venv of another version, or a broken one, is made again.
    if [ "$(cat "$venv/.zig-version" 2>/dev/null)" != "$ZIG_VERSION" ] ||
        ! "$venv/bin/python3" -c 'import ziglang' 2>/dev/null; then
        log "installing zig $ZIG_VERSION into $venv"
        rm -rf "$venv"
        python3 -m venv "$venv"
        printf 'ziglang==%s %s\n' "$ZIG_VERSION" "$ZIG_WHEELS" >"$venv/requirements.txt"
        "$venv/bin/pip" install --quiet --require-hashes -r "$venv/requirements.txt"
        echo "$ZIG_VERSION" >"$venv/.zig-version"
    fi
    mkdir -p "$bin"
    local zig="\"$venv/bin/python3\" -m ziglang"
    printf '#!/bin/sh\nexec %s cc -target %s%s "$@"\n' "$zig" "$TARGET" "$CPU_FLAGS" >"$bin/$TARGET-cc"
    printf '#!/bin/sh\nexec %s c++ -target %s%s "$@"\n' "$zig" "$TARGET" "$CPU_FLAGS" >"$bin/$TARGET-c++"
    printf '#!/bin/sh\nexec %s ar "$@"\n' "$zig" >"$bin/$TARGET-ar"
    printf '#!/bin/sh\nexec %s ranlib "$@"\n' "$zig" >"$bin/$TARGET-ranlib"
    chmod +x "$bin"/*
    export PATH="$bin:$PATH"
}

# The flags of acoustid/ffmpeg-build v8.0-1, as its release's libavutil
# records them (avutil_configuration), plus the cross-compilation ones.
ffmpeg_flags() {
    local f
    echo --disable-shared --enable-static --enable-pic --disable-doc --disable-debug \
        --disable-avdevice --disable-swscale --disable-programs --disable-network \
        --disable-muxers --disable-demuxers --disable-zlib --disable-lzma --disable-bzlib \
        --disable-iconv --disable-libxcb --disable-bsfs --disable-filters --disable-parsers \
        --disable-indevs --disable-outdevs --disable-encoders --disable-decoders \
        --disable-hwaccels --disable-nvenc --disable-videotoolbox --disable-audiotoolbox \
        --disable-protocols --enable-protocol=file --enable-protocol=pipe
    for f in aformat anull atrim format null setpts trim; do echo "--enable-filter=$f"; done
    for f in image2 aac ac3 aiff ape asf au avi flac flv matroska mov m4v mp3 mpc mpc8 ogg \
        pcm_alaw pcm_mulaw pcm_f64be pcm_f64le pcm_f32be pcm_f32le pcm_s32be pcm_s32le \
        pcm_s24be pcm_s24le pcm_s16be pcm_s16le pcm_s8 pcm_u32be pcm_u32le pcm_u24be \
        pcm_u24le pcm_u16be pcm_u16le pcm_u8 rm shorten tak tta wav wv xwma dsf; do
        echo "--enable-demuxer=$f"
    done
    for f in aac aac_latm ac3 alac als ape atrac1 atrac3 eac3 flac gsm gsm_ms mp1 mp1float \
        mp2 mp2float mp3 mp3adu mp3adufloat mp3float mp3on4 mp3on4float mpc7 mpc8 opus \
        ra_144 ra_288 ralf shorten tak tta vorbis wavpack wmalossless wmapro wmav1 wmav2 \
        wmavoice pcm_alaw pcm_bluray pcm_dvd pcm_f32be pcm_f32le pcm_f64be pcm_f64le \
        pcm_lxf pcm_mulaw pcm_s8 pcm_s8_planar pcm_s16be pcm_s16be_planar pcm_s16le \
        pcm_s16le_planar pcm_s24be pcm_s24daud pcm_s24le pcm_s24le_planar pcm_s32be \
        pcm_s32le pcm_s32le_planar pcm_u8 pcm_u16be pcm_u16le pcm_u24be pcm_u24le \
        pcm_u32be pcm_u32le pcm_zork dsd_lsbf dsd_msbf dsd_lsbf_planar dsd_msbf_planar; do
        echo "--enable-decoder=$f"
    done
    for f in aac aac_latm ac3 cook dca flac gsm mpegaudio tak vorbis; do echo "--enable-parser=$f"; done
    echo --enable-cross-compile --arch=$FF_ARCH --target-os=linux $FF_EXTRA \
        "--cc=$TARGET-cc" "--cxx=$TARGET-c++" "--ar=$TARGET-ar" "--ranlib=$TARGET-ranlib" \
        --pkg-config=false
}

build() {
    mkdir -p "$CACHE/src" "$OUT"
    fetch "$CHROMAPRINT_URL" "$CHROMAPRINT_SHA256" "$CACHE/src/chromaprint-$CHROMAPRINT_VERSION.tar.gz"
    fetch "$FFMPEG_URL" "$FFMPEG_SHA256" "$CACHE/src/ffmpeg-$FFMPEG_VERSION.tar.xz"
    toolchain

    local work="$WORK" prefix="$WORK/ffmpeg-prefix"
    rm -rf "$work"; mkdir -p "$work"
    tar -xJf "$CACHE/src/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$work"
    tar -xzf "$CACHE/src/chromaprint-$CHROMAPRINT_VERSION.tar.gz" -C "$work"

    log "configuring FFmpeg $FFMPEG_VERSION for $TARGET"
    # shellcheck disable=SC2046 # one flag per word, none with spaces
    (cd "$work/ffmpeg-$FFMPEG_VERSION" && ./configure --prefix="$prefix" $(ffmpeg_flags) >"$work/ffmpeg-configure.log" 2>&1) \
        || { tail -40 "$work/ffmpeg-configure.log" "$work/ffmpeg-$FFMPEG_VERSION/ffbuild/config.log" >&2; die "FFmpeg's configure failed"; }
    log "building FFmpeg ($JOBS jobs)"
    make -C "$work/ffmpeg-$FFMPEG_VERSION" -j"$JOBS" >"$work/ffmpeg-build.log" 2>&1 \
        || { tail -40 "$work/ffmpeg-build.log" >&2; die "FFmpeg's build failed"; }
    make -C "$work/ffmpeg-$FFMPEG_VERSION" install >/dev/null

    log "building chromaprint $CHROMAPRINT_VERSION"
    cat >"$work/toolchain.cmake" <<EOF
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR $CMAKE_CPU)
set(CMAKE_C_COMPILER $CACHE/bin/$TARGET-cc)
set(CMAKE_CXX_COMPILER $CACHE/bin/$TARGET-c++)
set(CMAKE_AR $CACHE/bin/$TARGET-ar)
set(CMAKE_RANLIB $CACHE/bin/$TARGET-ranlib)
set(CMAKE_FIND_ROOT_PATH $prefix)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
EOF
    cmake -S "$work/chromaprint-$CHROMAPRINT_VERSION" -B "$work/chromaprint-build" \
        -DCMAKE_TOOLCHAIN_FILE="$work/toolchain.cmake" -DCMAKE_BUILD_TYPE=Release \
        -DBUILD_TOOLS=ON -DBUILD_TESTS=OFF -DBUILD_SHARED_LIBS=OFF \
        -DFFMPEG_ROOT="$prefix" \
        -DCMAKE_C_FLAGS=-static -DCMAKE_CXX_FLAGS=-static "-DCMAKE_EXE_LINKER_FLAGS=-static -s" \
        >"$work/chromaprint-configure.log" 2>&1 \
        || { tail -40 "$work/chromaprint-configure.log" >&2; die "chromaprint's cmake failed"; }
    grep -E "Using (avtx|swresample)|FFT|audio processing" "$work/chromaprint-configure.log" >&2 || true
    cmake --build "$work/chromaprint-build" -j"$JOBS" >"$work/chromaprint-build.log" 2>&1 \
        || { tail -40 "$work/chromaprint-build.log" >&2; die "chromaprint's build failed"; }
    cp "$work/chromaprint-build/src/cmd/fpcalc" "$OUT/fpcalc"
    (cd "$OUT" && sha256sum fpcalc >fpcalc.sha256)
    log "built $OUT/fpcalc, sha256 $(cut -d' ' -f1 "$OUT/fpcalc.sha256")"
    rm -rf "$work"
}

x86_release() {
    local pin="$REPO/upstream/fpcalc.pin" url sha dir="$CACHE/x86_64"
    url="$(sed -n 's/^x86_64\.url[[:space:]]*=[[:space:]]*//p' "$pin")"
    sha="$(sed -n 's/^x86_64\.sha256[[:space:]]*=[[:space:]]*//p' "$pin")"
    [ -n "$url" ] && [ -n "$sha" ] || die "no x86_64.url or x86_64.sha256 in $pin"
    mkdir -p "$dir"
    fetch "$url" "$sha" "$dir/fpcalc.tar.gz"
    tar -xzf "$dir/fpcalc.tar.gz" -C "$dir" --strip-components=1
    echo "$dir/fpcalc"
}

check() {
    local bin="$OUT/fpcalc" qemu x86 clip n=0
    [ -x "$bin" ] || die "no $bin: run $0 build first"
    readelf -h "$bin" | grep -Eq "Machine:[[:space:]]+$ELF_MACHINE\$" || die "$bin is not an $ARCH ELF"
    file "$bin" | grep -Eq "$FILE_RE" || die "file does not call $bin $FILE_RE: $(file -b "$bin")"
    readelf -d "$bin" 2>&1 | grep -q 'There is no dynamic section' || die "$bin has a dynamic section"
    if readelf -l "$bin" | grep -q INTERP; then die "$bin asks for an interpreter"; fi
    log "static: no dynamic section, no interpreter"
    local pinned
    pinned="$(sed -n "s/^$ARCH\\.sha256[[:space:]]*=[[:space:]]*//p" "$REPO/upstream/fpcalc.pin")"
    if [ "$pinned" != "$(cut -d' ' -f1 "$OUT/fpcalc.sha256")" ]; then
        # FPCALC_PIN_STRICT=1 (CI): the recipe must give the pinned bytes.
        [ -z "${FPCALC_PIN_STRICT:-}" ] || die "the built binary's SHA-256 is not upstream/fpcalc.pin's $ARCH.sha256"
        log "warning: the built binary's SHA-256 differs from upstream/fpcalc.pin's $ARCH.sha256"
    else
        log "SHA-256 as pinned"
    fi
    qemu="$(command -v "$QEMU-static" || command -v "$QEMU" || true)"
    [ -n "$qemu" ] || { log "no $QEMU: the fingerprints are not compared"; return 0; }
    x86="$(x86_release)"
    for clip in "$REPO"/tests/fixtures/music/formats/* "$REPO"/tests/fixtures/music/untagged/*; do
        [ -f "$clip" ] || continue
        case "$clip" in *.md|*.json) continue ;; esac
        diff <("$x86" -json "$clip") <("$qemu" "$bin" -json "$clip") >/dev/null \
            || die "the fingerprints differ on $clip"
        n=$((n + 1))
    done
    [ "$n" -gt 0 ] || die "no clip under tests/fixtures/music"
    log "same fingerprints as the x86_64 release on $n clips (under $(basename "$qemu"))"
}

case "${1:-}" in
    build) build ;;
    check) check ;;
    *) echo "usage: $0 build|check arm64|armv7" >&2; exit 2 ;;
esac
