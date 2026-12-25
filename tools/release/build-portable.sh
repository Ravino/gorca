#!/usr/bin/env bash
# Build the portable Linux x86_64 gorca daemon: a static musl (static-pie) ELF, packed with
# UPX by default, and write a metadata sidecar beside it. Also builds the host-glibc
# `gorca-braille-helper` sidecar (it dlopens libbrlapi/liblouis at runtime; the static musl
# daemon cannot load glibc shared libraries) unless --no-braille-helper is passed, and the
# static-musl `gorca-webbridge` native-messaging host unless --no-webbridge is passed.
#
# Shared by humans, tools/release/build-bundle.sh and CI:
#   tools/release/build-portable.sh [options]
#
# Why musl: the resulting binary has no interpreter, no glibc and no shared libraries at all
# (not even libzstd: gorca-diag uses vendored static zstd, and libxkbcommon is linked
# statically from upstream source with musl-gcc), so it runs on Debian/Ubuntu/Arch and musl
# distros alike, independent of the build host's glibc symbol versions. Runtime layout support
# still reads the system's xkeyboard-config data under /usr/share/X11/xkb. UPX (default
# `--best --lzma`) shrinks the ~46 MB release binary to roughly 11 MB; pass --no-upx to keep
# the unpacked static binary.
#
# Requirements:
#   - Rust 1.99+ with the x86_64-unknown-linux-musl target and the x86_64-unknown-linux-gnu
#     host target (default host toolchain) for the host-glibc braille helper; no
#     libbrlapi-dev/liblouis-dev packages are needed (the helper dlopens them at runtime)
#       rustup target add x86_64-unknown-linux-musl
#   - readelf or ldd to verify the helper is a dynamic glibc ELF (not static musl)
#   - a musl C compiler for wasmtime's C helpers, zstd-sys and libxkbcommon:
#       x86_64-linux-musl-gcc or musl-gcc (Debian/Ubuntu: musl-tools)
#   - meson, ninja and bison to build static libxkbcommon 1.7.0 (Debian/Ubuntu: meson
#       ninja-build bison), plus curl or wget and tar; the source tarball is downloaded once
#       from GitHub (pinned sha256) into <target-dir>/portable-xkbcommon/ and cached there
#       (use --xkbcommon-tarball FILE or GORCA_XKBCOMMON_TARBALL for an offline build)
#   - upx 4.x unless --no-upx (Debian/Ubuntu: upx-ucl)
#
# Outputs:
#   FILE                         packed (or --no-upx unpacked) static musl gorca binary
#   FILE.portable.env            key=value metadata: target, libc, static, upx, sizes/sha256
#   gorca-braille-helper         host-glibc sidecar beside FILE (built for the host glibc
#                                target, never musl; no libbrlapi/liblouis dev packages needed)
#   gorca-webbridge              static-musl Web Bridge native-messaging host beside FILE
#
# Options:
#   --out FILE          output binary path (default: <target-dir>/portable/gorca)
#   --braille-helper-out FILE  host-glibc gorca-braille-helper output path
#                                (default: gorca-braille-helper beside FILE)
#   --no-braille-helper  do not build the host-glibc braille helper sidecar
#   --webbridge-out FILE output path for the static-musl gorca-webbridge host
#                        (default: gorca-webbridge beside FILE)
#   --no-webbridge       do not build the gorca-webbridge native host
#   --target-dir DIR    CARGO_TARGET_DIR for cargo (default: $CARGO_TARGET_DIR or <repo>/target)
#   --jobs N            cargo build jobs (CARGO_BUILD_JOBS)
#   --xkbcommon-tarball FILE  use this libxkbcommon 1.7.0 source tarball instead of downloading
#   --no-upx            do not pack with UPX (leave the static musl binary unpacked)
#   --keep-debug        keep Cargo's release profile line tables (for .deb builds; default
#                       portable bundles set CARGO_PROFILE_RELEASE_DEBUG=0 for size)
#   --keep-unpacked     also keep the unpacked static binary as FILE.unpacked
#   -h, --help
#
# Environment: CARGO_TARGET_DIR, CARGO_BUILD_JOBS, CC_x86_64_unknown_linux_musl,
#              GORCA_XKBCOMMON_TARBALL, GORCA_XKBCOMMON_CACHE_DIR.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)
orig_pwd=$PWD

die() {
    echo "build-portable: $*" >&2
    exit 1
}

say() {
    printf '== %s\n' "$*"
}

usage() {
    sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'${2:+: $2}"
}

abspath() {
    case "$1" in
        /*) realpath -m -- "$1" ;;
        *) realpath -m -- "$orig_pwd/$1" ;;
    esac
}

need_cmd realpath "coreutils"

target_opt=""
out_opt=""
jobs_opt=""
xkb_tarball_opt=""
braille_helper_out_opt=""
no_braille_helper=0
webbridge_out_opt=""
no_webbridge=0
no_upx=0
keep_debug=0
keep_unpacked=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out) shift; [ $# -gt 0 ] || die "--out needs FILE"; out_opt=$(abspath "$1") ;;
        --out=*) out_opt=$(abspath "${1#*=}") ;;
        --braille-helper-out) shift; [ $# -gt 0 ] || die "--braille-helper-out needs FILE"; braille_helper_out_opt=$(abspath "$1") ;;
        --braille-helper-out=*) braille_helper_out_opt=$(abspath "${1#*=}") ;;
        --no-braille-helper) no_braille_helper=1 ;;
        --webbridge-out) shift; [ $# -gt 0 ] || die "--webbridge-out needs FILE"; webbridge_out_opt=$(abspath "$1") ;;
        --webbridge-out=*) webbridge_out_opt=$(abspath "${1#*=}") ;;
        --no-webbridge) no_webbridge=1 ;;
        --target-dir) shift; [ $# -gt 0 ] || die "--target-dir needs DIR"; target_opt=$(abspath "$1") ;;
        --target-dir=*) target_opt=$(abspath "${1#*=}") ;;
        --jobs) shift; [ $# -gt 0 ] || die "--jobs needs N"; jobs_opt=$1 ;;
        --jobs=*) jobs_opt=${1#*=} ;;
        --xkbcommon-tarball) shift; [ $# -gt 0 ] || die "--xkbcommon-tarball needs FILE"; xkb_tarball_opt=$(abspath "$1") ;;
        --xkbcommon-tarball=*) xkb_tarball_opt=$(abspath "${1#*=}") ;;
        --no-upx) no_upx=1 ;;
        --keep-debug) keep_debug=1 ;;
        --keep-unpacked) keep_unpacked=1 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
    shift
done

if [ -n "$jobs_opt" ]; then
    case "$jobs_opt" in
        ''|*[!0-9]*|0) die "--jobs needs a positive integer, got '$jobs_opt'" ;;
    esac
fi

# Use the project-local toolchain when present (developers); otherwise keep the runner's rustup.
if [ -f "$root/env.sh" ] && [ -x "$root/.toolchain/cargo/bin/cargo" ]; then
    if [ "${CARGO_HOME:-}" != "$root/.toolchain/cargo" ]; then
        # shellcheck disable=SC1091
        . "$root/env.sh"
    fi
elif [ -d "${HOME:-/nonexistent}/.cargo/bin" ]; then
    case ":${PATH:-}:" in
        *":$HOME/.cargo/bin:"*) ;;
        *) PATH="$HOME/.cargo/bin:$PATH" ;;
    esac
    export PATH
fi

for cmd in mkdir mktemp install cp rm mv chmod stat sha256sum head od tr awk sed cat printf tar grep; do
    need_cmd "$cmd"
done
need_cmd cargo "Rust 1.99+ toolchain (project-local .toolchain or rustup)"
need_cmd rustc "Rust 1.99+ toolchain"

if [ -z "$out_opt" ]; then
    target_dir_probe=${target_opt:-${CARGO_TARGET_DIR:-$root/target}}
    out_opt="$target_dir_probe/portable/gorca"
fi
target_dir=${target_opt:-${CARGO_TARGET_DIR:-$root/target}}
target_dir=$(abspath "$target_dir")
out=$(abspath "$out_opt")
if [ "$no_braille_helper" -eq 0 ]; then
    if [ -z "$braille_helper_out_opt" ]; then
        braille_helper_out_opt="$(dirname "$out")/gorca-braille-helper"
    fi
    braille_helper_out=$(abspath "$braille_helper_out_opt")
    [ "$braille_helper_out" != "$out" ] || die "--braille-helper-out must not overwrite the gorca binary $out"
else
    braille_helper_out=""
fi
if [ "$no_webbridge" -eq 0 ]; then
    if [ -z "$webbridge_out_opt" ]; then
        webbridge_out_opt="$(dirname "$out")/gorca-webbridge"
    fi
    webbridge_out=$(abspath "$webbridge_out_opt")
    [ "$webbridge_out" != "$out" ] || die "--webbridge-out must not overwrite the gorca binary $out"
else
    webbridge_out=""
fi

target=x86_64-unknown-linux-musl

rustc_version=$(rustc --version)
set -- $rustc_version
[ $# -ge 2 ] || die "unexpected rustc --version output: $rustc_version"
rver=$2
rmajor=${rver%%.*}
rrest=${rver#*.}
rminor=${rrest%%.*}
case "$rmajor$rminor" in *[!0-9]*) die "cannot parse rustc version: $rustc_version" ;; esac
if [ "$rmajor" -lt 1 ] || { [ "$rmajor" -eq 1 ] && [ "$rminor" -lt 99 ]; }; then
    die "Rust 1.99 or newer is required, found: $rustc_version"
fi

sysroot=$(rustc --print sysroot)
if [ ! -d "$sysroot/lib/rustlib/$target" ]; then
    if command -v rustup >/dev/null 2>&1 \
        && rustup target list --installed 2>/dev/null | grep -qx "$target"; then
        :
    else
        die "Rust target $target is not installed (run: rustup target add $target)"
    fi
fi

# wasmtime's build script compiles C helpers and zstd-sys compiles vendored zstd; cc-rs uses
# x86_64-linux-musl-gcc for this target unless CC_x86_64_unknown_linux_musl is set.
musl_cc=${CC_x86_64_unknown_linux_musl:-}
if [ -z "$musl_cc" ]; then
    if command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then
        musl_cc=$(command -v x86_64-linux-musl-gcc)
    elif command -v musl-gcc >/dev/null 2>&1; then
        musl_cc=$(command -v musl-gcc)
    else
        die "musl C compiler not found (need x86_64-linux-musl-gcc or musl-gcc; Debian/Ubuntu: apt-get install --no-install-recommends musl-tools)"
    fi
fi
[ -x "$musl_cc" ] || die "musl C compiler is not executable: $musl_cc"
export CC_x86_64_unknown_linux_musl="$musl_cc"

unpacked="$target_dir/$target/release/gorca"
[ "$out" != "$unpacked" ] || die "--out must not overwrite the cargo build output $unpacked"
mkdir -p "$(dirname "$out")"

tmp_out="$out.gorca-tmp.$$"
helper_tmp_out=""
webbridge_tmp_out=""
xkb_cleanup_work=""
cleanup() {
    if [ -n "$tmp_out" ]; then
        rm -f -- "$tmp_out"
    fi
    if [ -n "$helper_tmp_out" ]; then
        rm -f -- "$helper_tmp_out"
    fi
    if [ -n "$webbridge_tmp_out" ]; then
        rm -f -- "$webbridge_tmp_out"
    fi
    if [ -n "$xkb_cleanup_work" ]; then
        rm -rf -- "$xkb_cleanup_work"
    fi
}
trap cleanup EXIT

# libxkbcommon is linked statically for the musl binary: a static-pie ELF has no dynamic loader,
# so the default runtime dlopen("libxkbcommon.so.0") cannot load the distro's glibc library.
# Build upstream 1.7.0 with the musl compiler and the standard XKB data paths used by every
# GNOME distribution; the crate's `static-xkbcommon` feature calls the linked symbols directly.
xkb_version=1.7.0
# sha256 of the pinned upstream tarball (codeload GitHub archive of tag xkbcommon-1.7.0).
xkb_sha256=20d5e40dabd927f7a7f4342bebb1e8c7a59241283c978b800ae3bf60394eabc4
xkb_url="https://codeload.github.com/xkbcommon/libxkbcommon/tar.gz/refs/tags/xkbcommon-$xkb_version"
xkb_cache_dir=${GORCA_XKBCOMMON_CACHE_DIR:-$target_dir/portable-xkbcommon}
xkb_cache_dir=$(abspath "$xkb_cache_dir")
xkb_lib="$xkb_cache_dir/libxkbcommon.a"

need_cmd meson "meson (Debian/Ubuntu: meson) builds static libxkbcommon"
need_cmd ninja "ninja (Debian/Ubuntu: ninja-build) builds static libxkbcommon"
need_cmd bison "bison (Debian/Ubuntu: bison) builds static libxkbcommon's parser"
need_cmd ar "ar (binutils) archives static libxkbcommon"
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
    die "curl or wget is required to download the pinned libxkbcommon source tarball"
fi
ar_bin=$(command -v ar)

mkdir -p "$xkb_cache_dir"

if [ -n "$xkb_tarball_opt" ]; then
    xkb_tarball=$xkb_tarball_opt
    [ -f "$xkb_tarball" ] || die "--xkbcommon-tarball: no such file: $xkb_tarball"
elif [ -n "${GORCA_XKBCOMMON_TARBALL:-}" ]; then
    xkb_tarball=$(abspath "$GORCA_XKBCOMMON_TARBALL")
    [ -f "$xkb_tarball" ] || die "GORCA_XKBCOMMON_TARBALL: no such file: $xkb_tarball"
else
    xkb_tarball="$xkb_cache_dir/xkbcommon-$xkb_version.tar.gz"
    if [ ! -f "$xkb_tarball" ] || [ "$(sha256sum -- "$xkb_tarball" | awk '{print $1}')" != "$xkb_sha256" ]; then
        xkb_dl_tmp="$xkb_tarball.tmp.$$"
        say "downloading libxkbcommon $xkb_version source (pinned sha256)"
        if command -v curl >/dev/null 2>&1; then
            curl -fsSL --retry 3 --connect-timeout 20 --max-time 180 -o "$xkb_dl_tmp" "$xkb_url" \
                || { rm -f -- "$xkb_dl_tmp"; die "failed to download $xkb_url"; }
        else
            wget -q -O "$xkb_dl_tmp" "$xkb_url" \
                || { rm -f -- "$xkb_dl_tmp"; die "failed to download $xkb_url"; }
        fi
        dl_sha=$(sha256sum -- "$xkb_dl_tmp" | awk '{print $1}')
        [ "$dl_sha" = "$xkb_sha256" ] || {
            rm -f -- "$xkb_dl_tmp"
            die "libxkbcommon source tarball sha256 mismatch: got $dl_sha, expected $xkb_sha256"
        }
        mv -f -- "$xkb_dl_tmp" "$xkb_tarball"
    fi
fi
actual_xkb_sha=$(sha256sum -- "$xkb_tarball" | awk '{print $1}')
[ "$actual_xkb_sha" = "$xkb_sha256" ] \
    || die "libxkbcommon source tarball sha256 mismatch ($xkb_tarball): got $actual_xkb_sha, expected $xkb_sha256"

say "building static musl libxkbcommon $xkb_version"
# A fixed work directory (not mktemp): the compiler may record the build directory in
# libxkbcommon's debug/line information, and two clean builds must produce identical bytes.
xkb_work="$xkb_cache_dir/build-work"
rm -rf -- "$xkb_work"
mkdir -p -- "$xkb_work"
xkb_cleanup_work=$xkb_work
tar -xzf "$xkb_tarball" -C "$xkb_work"
xkb_src="$xkb_work/libxkbcommon-xkbcommon-$xkb_version"
[ -d "$xkb_src" ] || die "unexpected libxkbcommon source layout in $xkb_tarball (missing $(basename "$xkb_src"))"
cat > "$xkb_work/musl-cross.txt" <<EOF
[binaries]
c = '$musl_cc'
ar = '$ar_bin'
pkgconfig = 'false'

[host_machine]
system = 'linux'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'

[built-in options]
default_library = 'static'
EOF
meson setup "$xkb_work/build" "$xkb_src" \
    --cross-file "$xkb_work/musl-cross.txt" \
    --buildtype=release \
    --wrap-mode=nodownload \
    -Ddefault_library=static \
    -Denable-tools=false \
    -Denable-x11=false \
    -Denable-wayland=false \
    -Denable-xkbregistry=false \
    -Denable-docs=false \
    -Denable-bash-completion=false \
    -Dxkb-config-root=/usr/share/X11/xkb \
    -Dxkb-config-extra-path=/etc/xkb \
    -Dx-locale-root=/usr/share/X11/locale \
    > "$xkb_work/meson-setup.log" 2>&1 \
    || { tail -n 30 "$xkb_work/meson-setup.log" >&2; die "meson setup for libxkbcommon failed"; }
ninja -C "$xkb_work/build" libxkbcommon.a > "$xkb_work/ninja.log" 2>&1 \
    || { tail -n 30 "$xkb_work/ninja.log" >&2; die "building static libxkbcommon failed"; }
[ -f "$xkb_work/build/libxkbcommon.a" ] || die "ninja did not produce libxkbcommon.a"
xkb_lib_tmp="$xkb_cache_dir/libxkbcommon.a.tmp.$$"
install -m 0644 -- "$xkb_work/build/libxkbcommon.a" "$xkb_lib_tmp"
mv -f -- "$xkb_lib_tmp" "$xkb_lib"
rm -rf -- "$xkb_work"
xkb_cleanup_work=""
export GORCA_XKBCOMMON_LIB_DIR="$xkb_cache_dir"

export CARGO_TARGET_DIR="$target_dir"
if [ "$keep_debug" -eq 0 ]; then
    export CARGO_PROFILE_RELEASE_DEBUG=0
else
    unset CARGO_PROFILE_RELEASE_DEBUG
fi
export CARGO_INCREMENTAL=0
if [ -n "$jobs_opt" ]; then
    export CARGO_BUILD_JOBS="$jobs_opt"
fi

say "building static musl gorca-daemon ($target, static libxkbcommon)"
(cd "$root" && cargo build --release --locked --target "$target" -p gorca-daemon --features static-xkbcommon)
[ -x "$unpacked" ] || die "cargo did not produce $unpacked"
if grep -a -q 'libxkbcommon\.so' "$unpacked"; then
    die "built binary still contains a runtime libxkbcommon.so reference (static-xkbcommon not linked?)"
fi

is_static_binary() { # FILE
    local bin=$1 dyn
    if command -v readelf >/dev/null 2>&1; then
        if readelf -l "$bin" 2>/dev/null | grep -q 'INTERP'; then
            return 1
        fi
        if readelf -d "$bin" 2>/dev/null | grep -q 'NEEDED'; then
            return 1
        fi
        return 0
    fi
    if command -v ldd >/dev/null 2>&1; then
        dyn=$(ldd "$bin" 2>&1 || true)
        case "$dyn" in
            *"=>"*|*'libc.so'*|*'ld-musl'*) return 1 ;;
            *'statically linked'*|*'not a dynamic executable'*) return 0 ;;
        esac
    fi
    return 1
}
is_static_binary "$unpacked" || die "built binary is not statically linked: $unpacked"

is_glibc_helper() { # FILE
    local bin=$1 magic dyn
    [ -f "$bin" ] || return 1
    magic=$(head -c 4 -- "$bin" | od -An -tx1 | tr -d ' \n')
    [ "$magic" = "7f454c46" ] || return 1
    if command -v readelf >/dev/null 2>&1; then
        readelf -l "$bin" 2>/dev/null | grep -q 'INTERP' || return 1
        readelf -d "$bin" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6' || return 1
        return 0
    fi
    if command -v ldd >/dev/null 2>&1; then
        dyn=$(ldd "$bin" 2>&1 || true)
        case "$dyn" in
            *'libc.so.6'*) return 0 ;;
        esac
    fi
    return 1
}

if [ "$no_braille_helper" -eq 0 ]; then
    case "$(uname -m)" in
        x86_64) ;;
        *) die "host architecture '$(uname -m)' does not match the x86_64 bundle; the host-glibc braille helper must match the daemon" ;;
    esac
    host_triple=$(rustc -vV | sed -n 's/^host: //p')
    [ "$host_triple" = "x86_64-unknown-linux-gnu" ] \
        || die "host toolchain target '$host_triple' is not x86_64-unknown-linux-gnu; the braille helper must be built for the host glibc target, not musl"
    mkdir -p "$(dirname "$braille_helper_out")"
    say "building host-glibc gorca-braille-helper ($host_triple)"
    (
        cd "$root"
        unset CARGO_BUILD_TARGET
        helper_debug_env=()
        if [ "$keep_debug" -eq 0 ]; then helper_debug_env=(CARGO_PROFILE_RELEASE_DEBUG=0); fi
        env CARGO_TARGET_DIR="$target_dir" CARGO_INCREMENTAL=0 "${helper_debug_env[@]}" \
            cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper
    ) || die "host-glibc braille helper build failed"
    built_helper="$target_dir/release/gorca-braille-helper"
    [ -x "$built_helper" ] || die "cargo did not produce $built_helper"
    is_glibc_helper "$built_helper" \
        || die "built braille helper is not a host-glibc dynamic ELF (must not be static musl): $built_helper"
    helper_tmp_out="$braille_helper_out.gorca-tmp.$$"
    install -m 0755 -- "$built_helper" "$helper_tmp_out"
    mv -f -- "$helper_tmp_out" "$braille_helper_out"
    helper_tmp_out=""
    say "braille helper: $braille_helper_out (host glibc, dlopens libbrlapi/liblouis at runtime)"
fi

if [ "$no_webbridge" -eq 0 ]; then
    say "building static musl gorca-webbridge ($target)"
    (cd "$root" && cargo build --release --locked --target "$target" -p gorca-webbridge --bin gorca-webbridge)
    built_webbridge="$target_dir/$target/release/gorca-webbridge"
    [ -x "$built_webbridge" ] || die "cargo did not produce $built_webbridge"
    is_static_binary "$built_webbridge" \
        || die "built gorca-webbridge is not statically linked: $built_webbridge"
    mkdir -p "$(dirname "$webbridge_out")"
    webbridge_tmp_out="$webbridge_out.gorca-tmp.$$"
    install -m 0755 -- "$built_webbridge" "$webbridge_tmp_out"
    mv -f -- "$webbridge_tmp_out" "$webbridge_out"
    webbridge_tmp_out=""
    say "webbridge host: $webbridge_out (static musl)"
fi

upx_version="none"
upx_args_field="none"
if [ "$no_upx" -eq 0 ]; then
    need_cmd upx "UPX 4.x (Debian/Ubuntu: upx-ucl), or pass --no-upx"
    upx_version=$(upx --version 2>/dev/null | awk 'NR==1 {print $2; exit}')
    [ -n "$upx_version" ] || die "could not read upx version"
    cp -- "$unpacked" "$tmp_out"
    chmod 0755 -- "$tmp_out"
    say "packing with UPX $upx_version: --best --lzma"
    upx --best --lzma "$tmp_out"
    upx -t "$tmp_out" >/dev/null || die "UPX self-test failed for $tmp_out"
    upx_args_field="--best --lzma"
else
    install -m 0755 -- "$unpacked" "$tmp_out"
fi

packed_version=$("$tmp_out" --version 2>/dev/null | head -n1) \
    || die "built binary failed to run --version: $tmp_out"
case "$packed_version" in
    "gorca "*) ;;
    *) die "unexpected --version output from $tmp_out: $packed_version" ;;
esac

mv -f -- "$tmp_out" "$out"
chmod 0755 -- "$out"
trap - EXIT

if [ "$keep_unpacked" -eq 1 ]; then
    install -m 0755 -- "$unpacked" "${out}.unpacked"
fi

unpacked_size=$(stat -c %s -- "$unpacked")
unpacked_sha=$(sha256sum -- "$unpacked" | awk '{print $1}')
out_size=$(stat -c %s -- "$out")
out_sha=$(sha256sum -- "$out" | awk '{print $1}')
meta="${out}.portable.env"
cat > "$meta.tmp.$$" <<EOF
format=gorca-portable/1
target=$target
libc=musl
static=yes
upx=$upx_version
upx_args=$upx_args_field
unpacked_size=$unpacked_size
unpacked_sha256=$unpacked_sha
binary_size=$out_size
binary_sha256=$out_sha
binary_version=$packed_version
EOF
mv -f -- "$meta.tmp.$$" "$meta"
chmod 0644 -- "$meta"

ratio=$(awk -v p="$out_size" -v u="$unpacked_size" 'BEGIN { if (u > 0) printf "%.2f", (p * 100.0) / u; else print "?" }')
say "portable binary: $out ($packed_version)"
say "size: $unpacked_size -> $out_size bytes (${ratio}% of unpacked, upx=$upx_version)"
say "sha256: $out_sha"
say "metadata: $meta"
if [ "$no_braille_helper" -eq 0 ]; then
    say "braille helper: $braille_helper_out (host-glibc sidecar)"
else
    say "braille helper: skipped (--no-braille-helper)"
fi
if [ "$no_webbridge" -eq 0 ]; then
    say "webbridge host: $webbridge_out (static-musl sidecar)"
else
    say "webbridge host: skipped (--no-webbridge)"
fi
