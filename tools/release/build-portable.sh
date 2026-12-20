#!/usr/bin/env bash
# Build the portable Linux x86_64 gorca daemon: a static musl (static-pie) ELF, packed with
# UPX by default, and write a metadata sidecar beside it.
#
# Shared by humans, tools/release/build-bundle.sh and CI:
#   tools/release/build-portable.sh [options]
#
# Why musl: the resulting binary has no interpreter, no glibc and no shared libraries at all
# (not even libzstd: gorca-diag uses vendored static zstd), so it runs on Debian/Ubuntu/Arch
# and musl distros alike, independent of the build host's glibc symbol versions. UPX (default
# `--best --lzma`) shrinks the ~46 MB release binary to roughly 11 MB; pass --no-upx to keep
# the unpacked static binary.
#
# Requirements:
#   - Rust 1.99+ with the x86_64-unknown-linux-musl target
#       rustup target add x86_64-unknown-linux-musl
#   - a musl C compiler for wasmtime's C helpers and zstd-sys:
#       x86_64-linux-musl-gcc or musl-gcc (Debian/Ubuntu: musl-tools)
#   - upx 4.x unless --no-upx (Debian/Ubuntu: upx-ucl)
#
# Outputs:
#   FILE                         packed (or --no-upx unpacked) static musl gorca binary
#   FILE.portable.env            key=value metadata: target, libc, static, upx, sizes/sha256
#
# Options:
#   --out FILE          output binary path (default: <target-dir>/portable/gorca)
#   --target-dir DIR    CARGO_TARGET_DIR for cargo (default: $CARGO_TARGET_DIR or <repo>/target)
#   --jobs N            cargo build jobs (CARGO_BUILD_JOBS)
#   --no-upx            do not pack with UPX (leave the static musl binary unpacked)
#   --keep-unpacked     also keep the unpacked static binary as FILE.unpacked
#   -h, --help
#
# Environment: CARGO_TARGET_DIR, CARGO_BUILD_JOBS, CC_x86_64_unknown_linux_musl.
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
no_upx=0
keep_unpacked=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out) shift; [ $# -gt 0 ] || die "--out needs FILE"; out_opt=$(abspath "$1") ;;
        --out=*) out_opt=$(abspath "${1#*=}") ;;
        --target-dir) shift; [ $# -gt 0 ] || die "--target-dir needs DIR"; target_opt=$(abspath "$1") ;;
        --target-dir=*) target_opt=$(abspath "${1#*=}") ;;
        --jobs) shift; [ $# -gt 0 ] || die "--jobs needs N"; jobs_opt=$1 ;;
        --jobs=*) jobs_opt=${1#*=} ;;
        --no-upx) no_upx=1 ;;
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

for cmd in mkdir mktemp install cp rm mv chmod stat sha256sum head awk sed cat printf; do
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

export CARGO_TARGET_DIR="$target_dir"
export CARGO_PROFILE_RELEASE_DEBUG=0
export CARGO_INCREMENTAL=0
if [ -n "$jobs_opt" ]; then
    export CARGO_BUILD_JOBS="$jobs_opt"
fi

say "building static musl gorca-daemon ($target)"
(cd "$root" && cargo build --release --locked --target "$target" -p gorca-daemon)
[ -x "$unpacked" ] || die "cargo did not produce $unpacked"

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

tmp_out="$out.gorca-tmp.$$"
cleanup() {
    rm -f -- "$tmp_out"
}
trap cleanup EXIT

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
