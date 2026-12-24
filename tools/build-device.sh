#!/bin/sh
# Builds the device binaries for the XREAL One Pro (aarch64, static musl).
#
#   tools/build-device.sh            # both: the client and the display helper
#   tools/build-device.sh client     # only oxigram-native (Slint -> RGB565 file)
#   tools/build-device.sh helper     # only helper/xreal-fb (OSD layer blitter)
#
# Why static musl: the glasses run glibc 2.25, and the upstream binaries want
# 2.31+. A static musl binary does not care. The C compiler for crates that
# build C (ring, bundled SQLite) is zig (tools/zig-cc), and the linker is
# rust-lld (tools/rustlld) — rustc's own multi-target ELF linker.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=aarch64-unknown-linux-musl
WHAT=${1:-all}

cd "$ROOT"

export CC_aarch64_unknown_linux_musl="$ROOT/tools/zig-cc"
export AR_aarch64_unknown_linux_musl="zig ar"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$ROOT/tools/rustlld"
# No fontconfig headers in a musl cross build; the dlopen flavour is asked for in
# native/Cargo.toml, this is the belt for the sys crate's own build script.
export RUST_FONTCONFIG_DLOPEN=1
# Upstream optimises for size; here the CPU draws every pixel.
export CARGO_PROFILE_RELEASE_OPT_LEVEL=3

if [ "$WHAT" = all ] || [ "$WHAT" = client ]; then
    echo "== oxigram-native (device)"
    cargo build --release --target "$TARGET" -p oxigram-native \
        --no-default-features --features device
    ls -l "target/$TARGET/release/oxigram-native"
fi

if [ "$WHAT" = all ] || [ "$WHAT" = helper ]; then
    echo "== helper/xreal-fb"
    python3 helper/build.py
fi
