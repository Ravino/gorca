#!/usr/bin/env bash
# Build the gorca Debian binary packages deterministically (ADR-0012 section 2.5).
#
# Default: builds twice in fresh source-tree copies with dpkg-buildpackage -b -us -uc and
# requires every .deb to be byte-identical between the two builds (the reproducibility gate).
# Outputs the .deb files, one .buildinfo/.changes set, per-build logs and reproducibility.txt.
#
# Usage:
#   tools/release/build-debs.sh [options]
# Options:
#   --out DIR            output directory (default: <repo>/dist/debian)
#   --source-dir DIR     source tree to copy and build (default: repository root)
#   --version VERSION    upstream version or tag (default: exact tag / Cargo workspace version)
#   --revision N         Debian revision (default: 1)
#   --twice              build twice and compare (default)
#   --once               build once (dev smoke only; not the release gate)
#   --prebuilt DIR       dev only: package build-bundle --build-only artifacts (see README.source)
#   --keyring-asc FILE   ASCII-armored archive public key for gorca-archive-keyring
#   --keyring-gpg FILE   binary archive public key
#   --without-keyring    do not build gorca-archive-keyring (unsigned staging)
#   --jobs N             CARGO_BUILD_JOBS for the build
#   -h, --help
#
# Environment: SOURCE_DATE_EPOCH, GORCA_DEB_PREBUILT_DIR, GORCA_DEB_KEYRING_ASC/GPG,
#              GORCA_DEB_WITHOUT_KEYRING, CARGO_NET_OFFLINE (default true inside debian/rules).
set -euo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)
DEB_TOOL_NAME=build-debs
# shellcheck source=tools/release/deb-common.sh
. "$script_dir/deb-common.sh"

out="$root/dist/debian"
source_dir="$root"
version_opt=""
revision=1
twice=1
prebuilt=""
keyring_asc=${GORCA_DEB_KEYRING_ASC:-}
keyring_gpg=${GORCA_DEB_KEYRING_GPG:-}
without_keyring=${GORCA_DEB_WITHOUT_KEYRING:-0}
jobs_opt=""

while [ $# -gt 0 ]; do
    case "$1" in
        --out) shift; [ $# -gt 0 ] || deb_die "--out needs DIR"; out=$1 ;;
        --out=*) out=${1#*=} ;;
        --source-dir) shift; [ $# -gt 0 ] || deb_die "--source-dir needs DIR"; source_dir=$1 ;;
        --source-dir=*) source_dir=${1#*=} ;;
        --version) shift; [ $# -gt 0 ] || deb_die "--version needs VERSION"; version_opt=$1 ;;
        --version=*) version_opt=${1#*=} ;;
        --revision) shift; [ $# -gt 0 ] || deb_die "--revision needs N"; revision=$1 ;;
        --revision=*) revision=${1#*=} ;;
        --twice) twice=1 ;;
        --once) twice=0 ;;
        --prebuilt) shift; [ $# -gt 0 ] || deb_die "--prebuilt needs DIR"; prebuilt=$1 ;;
        --prebuilt=*) prebuilt=${1#*=} ;;
        --keyring-asc) shift; [ $# -gt 0 ] || deb_die "--keyring-asc needs FILE"; keyring_asc=$1 ;;
        --keyring-asc=*) keyring_asc=${1#*=} ;;
        --keyring-gpg) shift; [ $# -gt 0 ] || deb_die "--keyring-gpg needs FILE"; keyring_gpg=$1 ;;
        --keyring-gpg=*) keyring_gpg=${1#*=} ;;
        --without-keyring) without_keyring=1 ;;
        --jobs) shift; [ $# -gt 0 ] || deb_die "--jobs needs N"; jobs_opt=$1 ;;
        --jobs=*) jobs_opt=${1#*=} ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) deb_die "unknown argument: $1" ;;
    esac
    shift
done

case "$revision" in ''|*[!0-9]*) deb_die "revision must be a non-negative integer: $revision" ;; esac
source_dir=$(deb_abspath "$source_dir")
[ -d "$source_dir" ] || deb_die "source dir not found: $source_dir"
out=$(deb_abspath "$out")
mkdir -p "$out"
if [ -n "$prebuilt" ]; then prebuilt=$(deb_abspath "$prebuilt"); fi

upstream=$(deb_resolve_upstream_version "$source_dir" "$version_opt")
debn=${upstream}
debver=$(deb_map_upstream_version "$debn")-${revision}
epoch=$(deb_resolve_epoch "$source_dir")
case "$epoch" in ''|*[!0-9]*) deb_die "invalid SOURCE_DATE_EPOCH '$epoch'" ;; esac
commit_short=${GORCA_DEB_COMMIT:-}
if [ -z "$commit_short" ] && [ -n "${GITHUB_SHA:-}" ]; then
    commit_short=${GITHUB_SHA:0:7}
fi
if [ -z "$commit_short" ]; then
    commit_short=$(git -c safe.directory="$source_dir" -C "$source_dir" rev-parse --short HEAD 2>/dev/null || echo unknown)
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/gorca-debs.XXXXXX")
cleanup() { rm -rf -- "$work"; }
trap cleanup EXIT

deb_say "version $debver (upstream $upstream, epoch $epoch, source $source_dir)"
build_one() { # N
    local n=$1
    local bdir="$work/build$n" src="$work/build$n/gorca-$upstream" log="$out/build$n.log"
    mkdir -p "$bdir"
    deb_say "copying source tree for build $n"
    # An unpacked source package already carries vendor/ and 3rdparty/ for offline builds.
    keep_vendored=0
    if [ -d "$source_dir/vendor" ] && [ -d "$source_dir/3rdparty" ]; then
        keep_vendored=1
    fi
    deb_export_tree "$source_dir" "$src" "$keep_vendored"
    deb_write_changelog "$src" "$debver" "$epoch" "Release $debver (git ${commit_short})."
    if [ "$without_keyring" = 1 ] || { [ -z "$keyring_asc" ] && [ -z "$keyring_gpg" ]; }; then
        # Unsigned staging: do not list a keyring package we will not build. Set the flag
        # explicitly so the payload build does not wait for a key that was intentionally omitted.
        without_keyring=1
        deb_control_drop_package "$src/debian/control" gorca-archive-keyring
        rm -f -- "$src/debian/gorca-archive-keyring.install"
    fi
    local env_args=(
        "SOURCE_DATE_EPOCH=$epoch"
        "TZ=UTC"
        "LC_ALL=C"
        "DEB_BUILD_OPTIONS=reproducible=+all"
        "GORCA_DEB_KEYRING_ASC=$keyring_asc"
        "GORCA_DEB_KEYRING_GPG=$keyring_gpg"
        "GORCA_DEB_WITHOUT_KEYRING=$without_keyring"
    )
    if [ -n "$prebuilt" ]; then env_args+=("GORCA_DEB_PREBUILT_DIR=$prebuilt"); fi
    if [ -n "$jobs_opt" ]; then env_args+=("CARGO_BUILD_JOBS=$jobs_opt"); fi
    deb_say "dpkg-buildpackage (build $n, log $log)"
    if ! (cd "$src" && env "${env_args[@]}" dpkg-buildpackage -us -uc -b >"$log" 2>&1); then
        echo "build-debs: build $n failed; last log lines:" >&2
        tail -n 40 "$log" >&2 || true
        exit 1
    fi
    local count
    count=$(find "$bdir" -maxdepth 1 -name 'gorca*.deb' -type f | wc -l)
    [ "$count" -gt 0 ] || deb_die "build $n produced no .deb in $bdir"
    deb_say "build $n produced $count package(s)"
    mkdir -p "$work/artifacts$n"
    find "$bdir" -maxdepth 1 -type f \
        \( -name 'gorca*.deb' -o -name 'gorca*.buildinfo' -o -name 'gorca*.changes' \) \
        -exec cp -f -- {} "$work/artifacts$n/" \;
    if [ "$n" -eq 1 ]; then
        local notices="$src/debian/build/THIRD-PARTY-LICENSES.html"
        if [ -f "$notices" ]; then
            cp -f -- "$notices" "$work/artifacts1/THIRD-PARTY-LICENSES.html"
        fi
    fi
    # Keep disk use to one build tree at a time (the vendor tree + Cargo target are large).
    rm -rf -- "$bdir"
}

build_one 1
if [ "$twice" -eq 0 ]; then
    rm -f -- "$out/reproducibility.txt"
fi
if [ "$twice" -eq 1 ]; then
    build_one 2
    rust_debs=$(cd "$work/artifacts1" && find . -maxdepth 1 -name 'gorca*.deb' -printf '%f\n' | LC_ALL=C sort)
    rust_debs2=$(cd "$work/artifacts2" && find . -maxdepth 1 -name 'gorca*.deb' -printf '%f\n' | LC_ALL=C sort)
    [ "$rust_debs" = "$rust_debs2" ] || deb_die "the two builds produced different package sets"
    mismatch=0
    {
        echo "gorca $debver two-build reproducibility (SOURCE_DATE_EPOCH=$epoch)"
        for f in $rust_debs; do
            h1=$(sha256sum "$work/artifacts1/$f" | awk '{print $1}')
            h2=$(sha256sum "$work/artifacts2/$f" | awk '{print $1}')
            status=OK; [ "$h1" = "$h2" ] || { status=MISMATCH; mismatch=1; }
            printf '%s  %s  %s\n' "$status" "$h1" "$f"
        done
    } > "$out/reproducibility.txt"
    cat "$out/reproducibility.txt"
    if [ "$mismatch" -ne 0 ]; then
        # Keep both artifact sets for diagnosis; never discard a failing result.
        rm -rf -- "$out/mismatch-build1" "$out/mismatch-build2"
        cp -a -- "$work/artifacts1" "$out/mismatch-build1"
        cp -a -- "$work/artifacts2" "$out/mismatch-build2"
        deb_die "reproducibility gate failed: .deb SHA-256 differs between builds (see $out/reproducibility.txt; artifacts kept in $out/mismatch-build{1,2})"
    fi
    deb_say "reproducibility: OK (all .deb SHA-256 equal between two clean builds)"
fi

# Copy build 1 artifacts to --out (do not leave stale packages from an earlier run).
rm -f "$out"/gorca*.deb "$out"/gorca*.buildinfo "$out"/gorca*.changes "$out"/SHA256SUMS
find "$work/artifacts1" -maxdepth 1 -type f \
    \( -name 'gorca*.deb' -o -name 'gorca*.buildinfo' -o -name 'gorca*.changes' \) \
    -exec cp -f -- {} "$out/" \;
if [ -f "$work/artifacts1/THIRD-PARTY-LICENSES.html" ]; then
    cp -f -- "$work/artifacts1/THIRD-PARTY-LICENSES.html" "$out/THIRD-PARTY-LICENSES.html"
fi
( cd "$out" && find . -maxdepth 1 -type f \
    \( -name 'gorca*.deb' -o -name 'gorca*.buildinfo' -o -name 'gorca*.changes' \) \
    -printf '%f\n' | LC_ALL=C sort | xargs -r sha256sum > SHA256SUMS )
( cd "$out" && sha256sum -c SHA256SUMS >/dev/null )
deb_say "packages in $out:"
( cd "$out" && ls -1 gorca*.deb )
