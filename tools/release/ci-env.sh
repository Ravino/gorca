#!/usr/bin/env bash
# Source in a CI job (`. tools/release/ci-env.sh`) or a release shell to select the toolchain
# and fail early when the runner lacks a required build capability.
#
# It does not install packages and does not fetch a toolchain (the runner must provide Rust
# 1.99+ with the wasm32-wasip2 and x86_64-unknown-linux-musl targets, clang + lld, a musl C
# compiler (musl-tools), meson + ninja + bison (static libxkbcommon for the portable release
# build), curl or wget, upx (upx-ucl) for the portable release build, readelf/ldd (binutils) to
# verify the host-glibc braille helper, and dbus-daemon for the workspace tests; Debian package
# list in docs/release/gitlab-ci.md). The release also builds the host-glibc
# gorca-braille-helper sidecar natively (x86_64-unknown-linux-gnu); it links no
# libbrlapi/liblouis at build time (runtime dlopen), so no -dev packages are needed.
# gorca-diag compiles vendored static zstd, so pkg-config/libzstd-dev are no longer build
# requirements.
#
# Toolchain selection:
#   - project-local `.toolchain/` (sourced through env.sh) when present, as on developer hosts;
#   - otherwise the runner's own rustup/cargo on PATH (or in $HOME/.cargo/bin) with
#     CARGO_HOME/CARGO_TARGET_DIR pointing at the CI cache (set in .gitlab-ci.yml).
set -euo pipefail

ci_env_repo="${CI_PROJECT_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
# shellcheck disable=SC2034 # exported for the jobs that source this file
ci_env_called=1

if [ -x "$ci_env_repo/.toolchain/cargo/bin/cargo" ] && [ -f "$ci_env_repo/env.sh" ]; then
    # shellcheck disable=SC1091
    . "$ci_env_repo/env.sh"
else
    if [ -d "${HOME:-/nonexistent}/.cargo/bin" ]; then
        case ":${PATH:-}:" in
            *":$HOME/.cargo/bin:"*) ;;
            *) PATH="$HOME/.cargo/bin:$PATH" ;;
        esac
    fi
    export PATH
    if [ -z "${CARGO_HOME:-}" ]; then
        export CARGO_HOME="$ci_env_repo/.ci-cache/cargo"
    fi
    mkdir -p "$CARGO_HOME"
fi

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
    export CARGO_TARGET_DIR="$ci_env_repo/.ci-cache/target"
fi
mkdir -p "$CARGO_TARGET_DIR"

die() {
    echo "ci-env: $*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'${2:+: $2}"
}

need_cmd rustc "Rust 1.99+ (rustup stable or project-local .toolchain)"
need_cmd cargo "Rust 1.99+ (rustup stable or project-local .toolchain)"
need_cmd rustfmt "rustup component add rustfmt"
need_cmd cargo-clippy "rustup component add clippy"
need_cmd clang "clang (Debian: clang); .cargo/config.toml uses clang + lld"
need_cmd ld.lld "lld (Debian: lld); .cargo/config.toml links with -fuse-ld=lld"
need_cmd readelf "readelf (binutils) verifies the host-glibc braille helper is a dynamic glibc ELF"
need_cmd dbus-daemon "dbus-daemon (Debian: dbus); workspace tests start private test buses"
need_cmd upx "UPX 4.x (Debian/Ubuntu: upx-ucl) for the portable UPX-packed release binary"
need_cmd meson "meson (Debian/Ubuntu: meson) builds static libxkbcommon for the portable release binary"
need_cmd ninja "ninja (Debian/Ubuntu: ninja-build) builds static libxkbcommon"
need_cmd bison "bison (Debian/Ubuntu: bison) builds static libxkbcommon's parser"
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
    die "curl or wget is required to download the pinned libxkbcommon source tarball"
fi
if command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then
    musl_cc=$(command -v x86_64-linux-musl-gcc)
elif command -v musl-gcc >/dev/null 2>&1; then
    musl_cc=$(command -v musl-gcc)
else
    die "musl C compiler not found (need x86_64-linux-musl-gcc or musl-gcc; Debian/Ubuntu: musl-tools)"
fi
need_cmd git "git (version stamping and release version resolution)"
need_cmd tar "tar"
need_cmd gzip "gzip"
need_cmd sha256sum "coreutils"

rustc_version=$(rustc --version)
set -- $rustc_version
[ $# -ge 2 ] || die "unexpected rustc --version output: $rustc_version"
version=$2
major=${version%%.*}
rest=${version#*.}
minor=${rest%%.*}
case "$major$minor" in
    *[!0-9]*) die "cannot parse rustc version from: $rustc_version" ;;
esac
if [ "$major" -lt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -lt 99 ]; }; then
    die "Rust 1.99 or newer is required (Cargo.toml rust-version = \"1.99\"), found: $rustc_version"
fi

cargo_version=$(cargo --version)
clippy_version=$(cargo clippy --version 2>/dev/null) \
    || die "cargo clippy is not available (rustup component add clippy)"
rustfmt_version=$(rustfmt --version 2>/dev/null) \
    || die "rustfmt is not available (rustup component add rustfmt)"

# The shipped extensions (and the first-party plugins) are wasm32-wasip2 components.
sysroot=$(rustc --print sysroot)
if [ ! -d "$sysroot/lib/rustlib/wasm32-wasip2" ]; then
    if command -v rustup >/dev/null 2>&1 \
        && rustup target list --installed 2>/dev/null | grep -qx wasm32-wasip2; then
        :
    else
        die "Rust target wasm32-wasip2 is not installed (run: rustup target add wasm32-wasip2)"
    fi
fi
if [ ! -d "$sysroot/lib/rustlib/x86_64-unknown-linux-musl" ]; then
    if command -v rustup >/dev/null 2>&1 \
        && rustup target list --installed 2>/dev/null | grep -qx x86_64-unknown-linux-musl; then
        :
    else
        die "Rust target x86_64-unknown-linux-musl is not installed (run: rustup target add x86_64-unknown-linux-musl)"
    fi
fi

# The portable bundle's braille helper is the host-glibc sidecar, built natively beside the
# static-musl daemon; the runner must be x86_64 Linux with a glibc host toolchain.
host_triple=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
[ "$host_triple" = "x86_64-unknown-linux-gnu" ] \
    || die "host toolchain target must be x86_64-unknown-linux-gnu (host-glibc gorca-braille-helper for the x86_64 bundle), found: ${host_triple:-unknown}"
if [ "$(uname -m)" != "x86_64" ]; then
    die "host architecture must be x86_64 for the release bundle, found: $(uname -m)"
fi

clang_version=$(clang --version 2>/dev/null | sed -n '1p')
lld_version=$(ld.lld --version 2>/dev/null | sed -n '1p')
upx_version=$(upx --version 2>/dev/null | awk 'NR==1 {print $2; exit}')

# A CI runner must never inherit a live desktop session; tests start their own private buses.
if [ -n "${CI:-}" ]; then
    unset DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY XDG_RUNTIME_DIR \
         GSETTINGS_BACKEND || true
fi

echo "ci-env: $rustc_version | $cargo_version"
echo "ci-env: $clippy_version | $rustfmt_version"
echo "ci-env: $clang_version | $lld_version | musl-cc $musl_cc | upx $upx_version"
echo "ci-env: toolchain, linker and target checks passed"
