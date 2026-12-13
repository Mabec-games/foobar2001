#!/usr/bin/env bash
# Build foobar 2001 as an AppImage.
#
# For the widest distro support, install zig + cargo-zigbuild first:
#     cargo install cargo-zigbuild   (and put `zig` on PATH)
# The binary is then linked against glibc 2.28 (Debian 10 / Ubuntu 18.10 / RHEL 8 era and newer).
# Without them, a normal release build is used, which needs a glibc at least as new as this machine's.
set -euo pipefail
cd "$(dirname "$0")"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
GLIBC=2.28

if command -v cargo-zigbuild >/dev/null && command -v zig >/dev/null; then
    echo ">> Building against glibc $GLIBC with cargo-zigbuild"
    # libasound is resolved at runtime from the target system, so its own (newer)
    # glibc references are fine here.
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,--allow-shlib-undefined" \
        cargo zigbuild --release --target "x86_64-unknown-linux-gnu.$GLIBC"
    BIN=target/x86_64-unknown-linux-gnu/release/foobar2001
else
    echo ">> cargo-zigbuild/zig not found: native build (needs glibc >= $(ldd --version | head -1 | grep -o '[0-9.]*$'))"
    cargo build --release
    BIN=target/release/foobar2001
fi

LINUXDEPLOY=${LINUXDEPLOY:-$(command -v linuxdeploy || command -v linuxdeploy-x86_64.AppImage || true)}
if [ -z "$LINUXDEPLOY" ]; then
    echo "linuxdeploy not found: download it from https://github.com/linuxdeploy/linuxdeploy/releases" >&2
    exit 1
fi

rm -rf AppDir
mkdir -p AppDir/usr/share/metainfo
mkdir -p packaging/icons/512x512/apps
cp assets/foobar2001.png packaging/icons/512x512/apps/foobar2001.png

export VERSION ARCH=x86_64 NO_STRIP=1
export LDAI_OUTPUT="foobar2001-${VERSION}-x86_64.AppImage"
# Unlink first: works even while an older copy is running ("Text file busy").
rm -f "$LDAI_OUTPUT"
"$LINUXDEPLOY" --appdir AppDir \
    --executable "$BIN" \
    --desktop-file packaging/foobar2001.desktop \
    --icon-file packaging/icons/512x512/apps/foobar2001.png \
    --output appimage
echo
echo ">> Built $LDAI_OUTPUT"
echo ">> Minimum glibc: $(objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)"
