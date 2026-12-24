#!/usr/bin/env bash
# Sign an unsigned gorca apt repository Release file with the owner's offline OpenPGP key:
#   dists/<suite>/InRelease   (clearsigned Release)
#   dists/<suite>/Release.gpg (detached ASCII-armored signature)
# ADR-0012 section 2.6: no key material is stored in the repository or CI. The private key
# stays on the owner's offline media / encrypted secret; this script only reads a key file or
# uses an existing GnuPG keyring.
#
# Usage:
#   tools/release/sign-apt-repo.sh --repo apt [--suite trixie] \
#       [--key KEYID] [--key-file PRIVATE_KEY.asc] [--passphrase-file FILE] \
#       [--keyring PUBLIC_KEY.gpg]
#
# Environment fallbacks: GORCA_APT_SIGNING_KEY, GORCA_APT_GPG_KEY_FILE,
# GORCA_APT_GPG_PASSPHRASE_FILE, GORCA_APT_KEYRING.
# Never pass private key material on the command line or commit it.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)

die() { echo "sign-apt-repo: $*" >&2; exit 1; }
say() { printf '== %s\n' "$*"; }
abspath() { case "$1" in /*) realpath -m -- "$1" ;; *) realpath -m -- "$PWD/$1" ;; esac; }

repo=apt
suite=trixie
key=${GORCA_APT_SIGNING_KEY:-}
key_file=${GORCA_APT_GPG_KEY_FILE:-}
pass_file=${GORCA_APT_GPG_PASSPHRASE_FILE:-}
keyring=${GORCA_APT_KEYRING:-}
verify_only=0

while [ $# -gt 0 ]; do
    case "$1" in
        --repo) shift; [ $# -gt 0 ] || die "--repo needs DIR"; repo=$1 ;;
        --repo=*) repo=${1#*=} ;;
        --suite) shift; [ $# -gt 0 ] || die "--suite needs NAME"; suite=$1 ;;
        --suite=*) suite=${1#*=} ;;
        --key) shift; [ $# -gt 0 ] || die "--key needs KEYID"; key=$1 ;;
        --key=*) key=${1#*=} ;;
        --key-file) shift; [ $# -gt 0 ] || die "--key-file needs FILE"; key_file=$1 ;;
        --key-file=*) key_file=${1#*=} ;;
        --passphrase-file) shift; [ $# -gt 0 ] || die "--passphrase-file needs FILE"; pass_file=$1 ;;
        --passphrase-file=*) pass_file=${1#*=} ;;
        --keyring) shift; [ $# -gt 0 ] || die "--keyring needs FILE"; keyring=$1 ;;
        --keyring=*) keyring=${1#*=} ;;
        --verify-only) verify_only=1 ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

repo=$(abspath "$repo")
dist="$repo/dists/$suite"
release="$dist/Release"
[ -f "$release" ] || die "missing $release; run tools/release/build-apt-repo.sh first"
command -v gpg >/dev/null 2>&1 || die "gpg is required"

if [ -n "$key_file" ]; then
    key_file=$(abspath "$key_file")
    [ -f "$key_file" ] || die "--key-file not found: $key_file"
    case "$key_file" in
        "$repo"/*) die "refusing to use a private key file inside the repository: $key_file" ;;
    esac
fi
if [ -n "$pass_file" ]; then
    pass_file=$(abspath "$pass_file")
    [ -f "$pass_file" ] || die "--passphrase-file not found: $pass_file"
fi
if [ -n "$keyring" ]; then
    keyring=$(abspath "$keyring")
    [ -f "$keyring" ] || die "--keyring not found: $keyring"
fi

tmp_home=""
tmp_keyring=""
cleanup() {
    if [ -n "$tmp_home" ]; then rm -rf -- "$tmp_home"; fi
    if [ -n "$tmp_keyring" ]; then rm -f -- "$tmp_keyring"; fi
}
trap cleanup EXIT

gpg_args=(gpg --batch --yes)
if [ -n "$key_file" ]; then
    tmp_home=$(mktemp -d "${TMPDIR:-/tmp}/gorca-gpg.XXXXXX")
    chmod 700 "$tmp_home"
    gpg_args+=(--homedir "$tmp_home")
    "${gpg_args[@]}" --quiet --import "$key_file" >/dev/null 2>&1 \
        || die "could not import private key from --key-file"
fi
if [ -n "$pass_file" ]; then
    gpg_args+=(--pinentry-mode loopback --passphrase-file "$pass_file")
fi

key_id=${key:-}
if [ -n "$key_file" ]; then
    if [ -z "$key_id" ]; then
        key_id=$("${gpg_args[@]}" --with-colons --list-secret-keys 2>/dev/null \
            | awk -F: '$1=="sec"{print $5; exit}')
    fi
    [ -n "$key_id" ] || die "no signing key found after importing --key-file"
fi

fingerprint=""
if [ -n "$key_id" ]; then
    fingerprint=$("${gpg_args[@]}" --with-colons --list-keys "$key_id" 2>/dev/null \
        | awk -F: '$1=="fpr"{print $10; exit}')
fi

if [ "$verify_only" -eq 0 ]; then
    [ -n "$key_id" ] || die "no signing key: set GORCA_APT_SIGNING_KEY / --key or GORCA_APT_GPG_KEY_FILE / --key-file"
    say "signing $release (key ${key_id}${fingerprint:+, fingerprint $fingerprint})"
    rm -f -- "$dist/InRelease" "$dist/Release.gpg"
    "${gpg_args[@]}" --clearsign --digest-algo SHA256 --output "$dist/InRelease" "$release" \
        || die "clearsigning Release failed"
    "${gpg_args[@]}" --armor --detach-sign --digest-algo SHA256 \
        --output "$dist/Release.gpg" "$release" \
        || die "detached-signing Release failed"
fi
[ -s "$dist/InRelease" ] || die "missing or empty $dist/InRelease"
[ -s "$dist/Release.gpg" ] || die "missing or empty $dist/Release.gpg"

verify_keyring=$keyring
if [ -z "$verify_keyring" ]; then
    [ -n "$key_id" ] || die "signature verification needs --keyring or --key/--key-file"
    tmp_keyring=$(mktemp "${TMPDIR:-/tmp}/gorca-keyring.XXXXXX.gpg")
    "${gpg_args[@]}" --export "$key_id" > "$tmp_keyring" \
        || die "could not export public key for verification"
    [ -s "$tmp_keyring" ] || die "exported public keyring is empty (key ${key_id})"
    verify_keyring=$tmp_keyring
fi
verify_sig() { # SIG [DATA]
    if command -v gpgv >/dev/null 2>&1; then
        gpgv --keyring "$verify_keyring" "$@" >/dev/null 2>&1
    else
        # Debian 13 desktop images may not ship the separate gpgv package; gnupg is
        # already required for signing, so verify with an isolated keyring.
        gpg --batch --no-default-keyring --keyring "$verify_keyring" --verify "$@" \
            >/dev/null 2>&1
    fi
}
verify_sig "$dist/InRelease" || die "signature verification failed for InRelease"
verify_sig "$dist/Release.gpg" "$release" || die "signature verification failed for Release.gpg"
say "verified InRelease and Release.gpg"
say "signed repository: $dist"
