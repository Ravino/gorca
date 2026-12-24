#!/usr/bin/env bash
# Build a static gorca apt repository tree (ADR-0012 section 2.6) from release artifacts:
#   apt/
#     dists/trixie/{Release,InRelease,Release.gpg}
#     dists/trixie/{main,preview}/{binary-amd64/Packages{,.gz},source/Sources{,.gz}}
#     pool/main/g/gorca/<.deb,.dsc,.orig.tar.xz,.debian.tar.xz>
#     buildinfo/<version>/*.buildinfo
#     gorca-archive-keyring.{gpg,asc}   (when provided)
#
# No server state is needed: pass --artifacts DIR containing the .deb, source and buildinfo
# files; the pool and both component indexes are rebuilt deterministically from the files.
# Stable versions (no '~') go to main, prereleases (0.9.0~rc.1-1) to preview; --channel
# overrides the component for the artifacts added in this invocation.
#
# Signing is an optional hook: if GORCA_APT_GPG_KEY_FILE (owner private key file, outside the
# repo) or GORCA_APT_SIGNING_KEY is set (or --sign-key/--gpg-key-file is passed), the script
# calls tools/release/sign-apt-repo.sh. Otherwise the tree stays unsigned for owner signing.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)
die() { echo "build-apt-repo: $*" >&2; exit 1; }
say() { printf '== %s\n' "$*"; }
abspath() { case "$1" in /*) realpath -m -- "$1" ;; *) realpath -m -- "$PWD/$1" ;; esac; }

out=apt
suite=trixie
channel=auto
artifacts=""
keyring_gpg=${GORCA_APT_KEYRING_GPG:-}
keyring_asc=${GORCA_APT_KEYRING_ASC:-}
sign_key=${GORCA_APT_SIGNING_KEY:-}
key_file=${GORCA_APT_GPG_KEY_FILE:-}
pass_file=${GORCA_APT_GPG_PASSPHRASE_FILE:-}
epoch=${SOURCE_DATE_EPOCH:-}
tar_out=""
no_sign=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out) shift; [ $# -gt 0 ] || die "--out needs DIR"; out=$1 ;;
        --out=*) out=${1#*=} ;;
        --artifacts) shift; [ $# -gt 0 ] || die "--artifacts needs DIR"; artifacts=$1 ;;
        --artifacts=*) artifacts=${1#*=} ;;
        --channel) shift; [ $# -gt 0 ] || die "--channel needs auto|main|preview"; channel=$1 ;;
        --channel=*) channel=${1#*=} ;;
        --suite) shift; [ $# -gt 0 ] || die "--suite needs NAME"; suite=$1 ;;
        --suite=*) suite=${1#*=} ;;
        --keyring-gpg) shift; [ $# -gt 0 ] || die "--keyring-gpg needs FILE"; keyring_gpg=$1 ;;
        --keyring-gpg=*) keyring_gpg=${1#*=} ;;
        --keyring-asc) shift; [ $# -gt 0 ] || die "--keyring-asc needs FILE"; keyring_asc=$1 ;;
        --keyring-asc=*) keyring_asc=${1#*=} ;;
        --sign-key) shift; [ $# -gt 0 ] || die "--sign-key needs KEYID"; sign_key=$1 ;;
        --sign-key=*) sign_key=${1#*=} ;;
        --gpg-key-file) shift; [ $# -gt 0 ] || die "--gpg-key-file needs FILE"; key_file=$1 ;;
        --gpg-key-file=*) key_file=${1#*=} ;;
        --passphrase-file) shift; [ $# -gt 0 ] || die "--passphrase-file needs FILE"; pass_file=$1 ;;
        --passphrase-file=*) pass_file=${1#*=} ;;
        --epoch) shift; [ $# -gt 0 ] || die "--epoch needs SECONDS"; epoch=$1 ;;
        --epoch=*) epoch=${1#*=} ;;
        --tar) shift; [ $# -gt 0 ] || die "--tar needs FILE"; tar_out=$1 ;;
        --tar=*) tar_out=${1#*=} ;;
        --no-sign) no_sign=1 ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

case "$channel" in auto|main|preview) ;; *) die "--channel must be auto, main or preview" ;; esac
[ -n "$artifacts" ] || die "--artifacts DIR is required"
artifacts=$(abspath "$artifacts")
[ -d "$artifacts" ] || die "artifacts directory not found: $artifacts"
out=$(abspath "$out")
pool="$out/pool/main/g/gorca"
mkdir -p "$pool" "$out/buildinfo"

for cmd in dpkg-deb dpkg-scansources python3 gzip sha256sum tar; do
    command -v "$cmd" >/dev/null 2>&1 || die "missing command: $cmd"
done

if [ -z "$epoch" ]; then
    epoch=$(date +%s)
fi
case "$epoch" in ''|*[!0-9]*) die "epoch must be an integer: $epoch" ;; esac

# Copy artifacts into the static pool.
shopt -s nullglob
added=()
for f in "$artifacts"/gorca*.deb "$artifacts"/gorca*.dsc \
         "$artifacts"/gorca*.orig.tar.* "$artifacts"/gorca*.debian.tar.*; do
    [ -f "$f" ] || continue
    base=$(basename "$f")
    case "$base" in
        *..*|*/*) die "unsafe artifact filename: $base" ;;
    esac
    install -m 0644 -- "$f" "$pool/$base"
    added+=("pool/main/g/gorca/$base")
done
for f in "$artifacts"/gorca*.buildinfo; do
    [ -f "$f" ] || continue
    ver=$(sed -n 's/^Version: //p' "$f" | head -n1)
    [ -n "$ver" ] || die "buildinfo lacks Version: $f"
    install -D -m 0644 -- "$f" "$out/buildinfo/$ver/$(basename "$f")"
done
shopt -u nullglob
[ "${#added[@]}" -gt 0 ] || die "no gorca release artifacts (*.deb, *.dsc, source tarballs) in $artifacts"

if [ -n "$keyring_gpg" ]; then
    keyring_gpg=$(abspath "$keyring_gpg")
    [ -f "$keyring_gpg" ] || die "keyring gpg not found: $keyring_gpg"
    install -m 0644 -- "$keyring_gpg" "$out/gorca-archive-keyring.gpg"
fi
if [ -n "$keyring_asc" ]; then
    keyring_asc=$(abspath "$keyring_asc")
    [ -f "$keyring_asc" ] || die "keyring asc not found: $keyring_asc"
    install -m 0644 -- "$keyring_asc" "$out/gorca-archive-keyring.asc"
fi
if [ ! -f "$out/gorca-archive-keyring.gpg" ] || [ ! -f "$out/gorca-archive-keyring.asc" ]; then
    say "note: archive keyring files are not in the repository root yet (owner public key pending)"
fi

# Component map: preserve existing assignments; assign new artifacts from --channel or version.
mapfile -t artifact_names < <(for p in "${added[@]}"; do basename "$p"; done)
for name in "${artifact_names[@]}"; do
    case "$name" in
        *.deb)
            ver=$(dpkg-deb -f "$pool/$name" Version)
            ;;
        *.dsc)
            ver=$(sed -n 's/^Version: //p' "$pool/$name" | head -n1)
            ;;
        *.orig.tar.*|*.debian.tar.*) continue ;;
    esac
    case "$channel" in
        auto)
            case "$ver" in
                *"~"*) comp=preview ;;
                *-alpha*|*-beta*|*-rc*) comp=preview ;;
                *) comp=main ;;
            esac
            ;;
        *) comp=$channel ;;
    esac
    rel="pool/main/g/gorca/$name"
    if [ -f "$out/.channel-map" ]; then
        grep -v -F " $rel" "$out/.channel-map" > "$out/.channel-map.tmp" || true
        mv -f "$out/.channel-map.tmp" "$out/.channel-map"
    fi
    printf '%s %s\n' "$comp" "$rel" >> "$out/.channel-map"
done
# De-duplicate and sort the map deterministically.
if [ -f "$out/.channel-map" ]; then
    LC_ALL=C sort -u "$out/.channel-map" > "$out/.channel-map.tmp"
    mv -f "$out/.channel-map.tmp" "$out/.channel-map"
fi

python3 "$script_dir/apt_repo_index.py" --repo "$out" --suite "$suite" --epoch "$epoch"
unset -v 'added' 'artifact_names' || true

# Optional signing hook (owner-local or CI secret). Never signs with a key inside the repo.
signed=0
if [ "$no_sign" -eq 0 ] && { [ -n "$key_file" ] || [ -n "$sign_key" ]; }; then
    sign_args=(--repo "$out" --suite "$suite")
    [ -n "$sign_key" ] && sign_args+=(--key "$sign_key")
    [ -n "$key_file" ] && sign_args+=(--key-file "$key_file")
    [ -n "$pass_file" ] && sign_args+=(--passphrase-file "$pass_file")
    "$script_dir/sign-apt-repo.sh" "${sign_args[@]}"
    signed=1
else
    say "unsigned repository metadata written: $out/dists/$suite/Release"
    say "owner signing step: tools/release/sign-apt-repo.sh --repo '$out' --key <KEYID> (or --key-file PRIVATE_KEY.asc)"
fi

if [ -n "$tar_out" ]; then
    tar_out=$(abspath "$tar_out")
    mkdir -p "$(dirname "$tar_out")"
    tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
        -C "$out" -cf - . | gzip -n -9 > "$tar_out"
    say "staging archive: $tar_out (sha256 $(sha256sum "$tar_out" | awk '{print $1}'))"
fi
say "apt repository ready: $out (suite $suite, signed=$signed)"
