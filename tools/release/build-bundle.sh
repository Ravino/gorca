#!/usr/bin/env bash
# Build and package a self-contained gorca release bundle for Linux x86_64.
#
# Shared by humans and GitLab CI (.gitlab-ci.yml):
#   tools/release/build-bundle.sh [options]
#
# Output (in --out DIR, default <repo>/dist):
#   gorca-<version>-linux-x86_64.tar.gz
#   gorca-<version>-linux-x86_64.tar.gz.sha256
#   bundle.env                       (GORCA_VERSION, GORCA_BUNDLE, GORCA_BUNDLE_SHA256)
#
# The tarball contains one directory gorca-<version>-linux-x86_64/ with:
#   install.sh                       wrapper for tools/install-dev.sh --system
#   bin/gorca                        portable static-musl x86_64 release daemon (UPX-packed by default,
#                                    static libxkbcommon 1.7.0; reads /usr/share/X11/xkb at run time)
#   libexec/gorca/gorca-braille-helper  host-glibc braille sidecar built from the same tree
#                                    (dlopens libbrlapi/liblouis at runtime; found by the daemon
#                                    as ../libexec/gorca/gorca-braille-helper or after install
#                                    as PREFIX/libexec/gorca/gorca-braille-helper)
#   libexec/gorca/gorca-webbridge    static-musl Web Bridge native-messaging host (ADR-0040 W-2)
#   share/gorca/webbridge/chromium/  built gorca-web WebExtension for Chromium/Chrome
#   share/gorca/webbridge/firefox/   built gorca-web WebExtension for Firefox
#                                    (plain JS + pinned-ID manifest; user loads it explicitly and
#                                    writes native-messaging manifests with `gorca webbridge install`)
#   lib/gorca/extensions/<ext>/      shipped WASM extensions (ext-gnome-shell, ext-vte)
#   plugins/dist/<id>/               first-party plugin packages (manifest, plugin.wasm or
#                                    scopes.toml for data packages, i18n)
#   plugins/pins.txt                 the compiled-in v2 pin digests the binary was built with
#   apps/gorca-settings/             settings app, catalogs, Control1 XML, desktop entry, icon
#   tools/install-dev.sh, gorca-toggle.sh, gorca-fallback.sh
#   contrib/systemd/*.service        three user unit templates
#   contrib/gnome-shell-extension/gorca-helper@gorca/
#   contrib/webbridge/README.md      Web Bridge protocol, trust model and browser-load notes
#   packaging/udev/70-gorca-cpu-dma-latency.rules (+ README)
#   packaging/sounds/default/*.wav   default cue theme
#   docs/ (user-guide, platform, guide, config-reference), README*.md, CHANGELOG.md,
#   CONTRIBUTING.md, THIRD-PARTY.md, LICENSE*
#   MANIFEST.txt, SHA256SUMS
#
# Only tracked first-party plugin source directories under plugins/*/ are built and packaged
# (private/local-only plugin packages are rejected), and the plugin digests in plugins/pins.txt
# are verified with the same pkg_digest code that generated them. The build fails if rebuilding
# the plugins changes plugins/pins.txt, if a package digest differs from its pin, if the staged
# bundle contains forbidden paths (agent dirs, private paths, keys, caches) or fails the
# pre-publish audit, or if install.sh --dry-run fails.
#
# Options:
#   --out DIR            output directory (default: <repo>/dist)
#   --version VERSION    bundle version (default: GORCA_VERSION, exact release tag at HEAD,
#                        Cargo workspace version if not 0.0.0, git describe, or 0.0.0-dev+g<sha>)
#   --bin PATH           prebuilt gorca release binary (skips the daemon build)
#   --braille-helper PATH  prebuilt host-glibc gorca-braille-helper (skips the helper build;
#                        default with --no-build / --bin: $(dirname --bin)/gorca-braille-helper)
#   --webbridge-host PATH  prebuilt static-musl gorca-webbridge native host (skips its build;
#                        default with --no-build / --bin: $(dirname --bin)/gorca-webbridge)
#   --webbridge-ext DIR  prebuilt gorca-web WebExtension tree (chromium/ + firefox/; skips the
#                        extension build; default with --no-build: $(dirname --bin)/webbridge)
#   --ext-src DIR        prebuilt extensions directory (skips the extension build)
#   --plugins-src DIR    prebuilt plugin packages directory (skips the plugin build)
#   --pins FILE          pins file for --plugins-src (default: pins.txt beside --plugins-src)
#   --no-build           use prebuilt artifacts only (defaults: target/release/gorca,
#                        target/release/gorca-webbridge, target/release/webbridge,
#                        target/release/extensions, plugins/dist, plugins/pins.txt)
#   --target-dir DIR     CARGO_TARGET_DIR for builds and the digest helper
#   --jobs N             cargo build jobs (CARGO_BUILD_JOBS)
#   --portable           build the portable static musl binary (default when building)
#   --no-portable        build the native glibc release binary instead (previous behaviour)
#   --no-upx             keep the portable binary unpacked (skip UPX --best --lzma)
#   --build-only DIR     build gorca, the host-glibc braille helper, the static-musl
#                        gorca-webbridge host, WebExtension assets, extensions and plugins into
#                        DIR and exit (CI build job); writes DIR/gorca (portable +
#                        DIR/gorca.portable.env unless --no-portable), DIR/gorca-braille-helper,
#                        DIR/gorca-webbridge, DIR/webbridge/, DIR/extensions/,
#                        DIR/plugins/dist/, DIR/plugins/pins.txt
#   --keep-stage         keep the temporary staging directory under --out (debugging)
#   -h, --help
#
# The default build is static musl (x86_64-unknown-linux-musl) packed with UPX; it needs the
# Rust musl target, a musl C compiler (musl-tools), meson + ninja + bison + curl-or-wget
# (static libxkbcommon from pinned source) and upx (upx-ucl), see build-portable.sh.
# The braille helper is built for the host glibc target (x86_64-unknown-linux-gnu) on the
# build host: it links no libbrlapi/liblouis at build time (runtime dlopen), so no -dev
# packages are needed; readelf or ldd verifies it is a dynamic glibc ELF, never static musl.
# The Web Bridge host is built for the static musl target and verified static (no PT_INTERP or
# NEEDED); the WebExtension is built by contrib/webbridge/tools/build_extension.py (python3).
# The gnu build's system libzstd is no longer needed: gorca-diag compiles vendored static zstd.
#
# Environment: GORCA_VERSION, CARGO_TARGET_DIR, CARGO_BUILD_JOBS, SOURCE_DATE_EPOCH,
#              GORCA_XKBCOMMON_TARBALL, GORCA_XKBCOMMON_CACHE_DIR.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)
orig_pwd=$PWD

die() {
    echo "build-bundle: $*" >&2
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

out_dir="$root/dist"
version_opt=""
bin_opt=""
braille_helper_opt=""
webbridge_host_opt=""
webbridge_ext_opt=""
ext_opt=""
plugins_opt=""
pins_opt=""
target_opt=""
jobs_opt=""
build_only=""
no_build=0
keep_stage=0
portable_opt=""
no_upx=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out) shift; [ $# -gt 0 ] || die "--out needs DIR"; out_dir=$(abspath "$1") ;;
        --out=*) out_dir=$(abspath "${1#*=}") ;;
        --version) shift; [ $# -gt 0 ] || die "--version needs VERSION"; version_opt=$1 ;;
        --version=*) version_opt=${1#*=} ;;
        --bin) shift; [ $# -gt 0 ] || die "--bin needs PATH"; bin_opt=$(abspath "$1") ;;
        --bin=*) bin_opt=$(abspath "${1#*=}") ;;
        --braille-helper) shift; [ $# -gt 0 ] || die "--braille-helper needs PATH"; braille_helper_opt=$(abspath "$1") ;;
        --braille-helper=*) braille_helper_opt=$(abspath "${1#*=}") ;;
        --webbridge-host) shift; [ $# -gt 0 ] || die "--webbridge-host needs PATH"; webbridge_host_opt=$(abspath "$1") ;;
        --webbridge-host=*) webbridge_host_opt=$(abspath "${1#*=}") ;;
        --webbridge-ext) shift; [ $# -gt 0 ] || die "--webbridge-ext needs DIR"; webbridge_ext_opt=$(abspath "$1") ;;
        --webbridge-ext=*) webbridge_ext_opt=$(abspath "${1#*=}") ;;
        --ext-src) shift; [ $# -gt 0 ] || die "--ext-src needs DIR"; ext_opt=$(abspath "$1") ;;
        --ext-src=*) ext_opt=$(abspath "${1#*=}") ;;
        --plugins-src) shift; [ $# -gt 0 ] || die "--plugins-src needs DIR"; plugins_opt=$(abspath "$1") ;;
        --plugins-src=*) plugins_opt=$(abspath "${1#*=}") ;;
        --pins) shift; [ $# -gt 0 ] || die "--pins needs FILE"; pins_opt=$(abspath "$1") ;;
        --pins=*) pins_opt=$(abspath "${1#*=}") ;;
        --target-dir) shift; [ $# -gt 0 ] || die "--target-dir needs DIR"; target_opt=$(abspath "$1") ;;
        --target-dir=*) target_opt=$(abspath "${1#*=}") ;;
        --jobs) shift; [ $# -gt 0 ] || die "--jobs needs N"; jobs_opt=$1 ;;
        --jobs=*) jobs_opt=${1#*=} ;;
        --build-only) shift; [ $# -gt 0 ] || die "--build-only needs DIR"; build_only=$(abspath "$1") ;;
        --build-only=*) build_only=$(abspath "${1#*=}") ;;
        --no-build) no_build=1 ;;
        --portable) portable_opt=yes ;;
        --no-portable) portable_opt=no ;;
        --no-upx) no_upx=1 ;;
        --keep-stage) keep_stage=1 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
    shift
done

if [ "$no_upx" -eq 1 ] && [ "$portable_opt" = no ]; then
    die "--no-upx cannot be combined with --no-portable"
fi
if [ "$no_upx" -eq 1 ] && { [ "$no_build" -eq 1 ] || [ -n "$bin_opt" ]; }; then
    die "--no-upx only applies when build-bundle builds the daemon itself"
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

for cmd in mkdir mktemp install cp rm mv find sed awk sort xargs sha256sum tar gzip chmod date cmp head od tr cat printf uname; do
    need_cmd "$cmd"
done
need_cmd cargo "Rust 1.99+ toolchain (project-local .toolchain or rustup)"
need_cmd rustc "Rust 1.99+ toolchain"
need_cmd python3 "python3 (builds the gorca-web WebExtension assets)"
need_cmd clang "clang (Debian: clang); .cargo/config.toml links with clang + lld"
need_cmd ld.lld "lld (Debian: lld); .cargo/config.toml uses -fuse-ld=lld"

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

target_dir=${target_opt:-${CARGO_TARGET_DIR:-$root/target}}
export CARGO_TARGET_DIR="$target_dir"
export CARGO_INCREMENTAL=0
if [ -n "$jobs_opt" ]; then
    export CARGO_BUILD_JOBS="$jobs_opt"
fi

git_ok=0
commit="unknown"
commit_short="unknown"
commit_epoch=""
dirty="no"
if command -v git >/dev/null 2>&1 && git -C "$root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git_ok=1
    commit=$(git -C "$root" rev-parse HEAD)
    commit_short=$(git -C "$root" rev-parse --short HEAD)
    commit_epoch=$(git -C "$root" show -s --format=%ct HEAD 2>/dev/null || true)
    if [ -n "$(git -C "$root" status --porcelain --untracked-files=no 2>/dev/null | head -n1)" ]; then
        dirty="yes"
    fi
fi

# Never allow a private/local-only plugin package or agent/personal tree into a release.
private_plugin_fragment="chat""zone"

check_private_plugin_name() {
    local name=$1 id=$2
    case "$name" in
        local.*|*"$private_plugin_fragment"*)
            die "private/local-only plugin '$name' is not allowed in a release bundle" ;;
    esac
    case "$id" in
        local.*|*"$private_plugin_fragment"*)
            die "private/local-only plugin id '$id' is not allowed in a release bundle" ;;
    esac
}

check_wasm_target() {
    local sysroot
    sysroot=$(rustc --print sysroot)
    if [ ! -d "$sysroot/lib/rustlib/wasm32-wasip2" ]; then
        if command -v rustup >/dev/null 2>&1 \
            && rustup target list --installed 2>/dev/null | grep -qx wasm32-wasip2; then
            return 0
        fi
        die "Rust target wasm32-wasip2 is not installed (run: rustup target add wasm32-wasip2)"
    fi
}

# ---------------------------------------------------------------------------------------------
# First-party plugin allow-list (tracked plugin source directories only)
declare -a allowed_names=()
declare -A allowed_id_of=()
declare -A allowed_name_of=()

collect_plugin_sources() {
    local manifest name id
    local -a manifests=()
    allowed_names=()
    allowed_id_of=()
    allowed_name_of=()
    if [ "$git_ok" -eq 1 ]; then
        while IFS= read -r manifest; do
            [ -n "$manifest" ] && manifests+=("$manifest")
        done < <(git -C "$root" ls-files 'plugins/*/manifest.toml' | LC_ALL=C sort)
    else
        while IFS= read -r manifest; do
            [ -n "$manifest" ] && manifests+=("$manifest")
        done < <(cd "$root" && find plugins -mindepth 2 -maxdepth 2 -name manifest.toml -print 2>/dev/null | LC_ALL=C sort)
    fi
    [ "${#manifests[@]}" -gt 0 ] || die "no first-party plugin manifests found under plugins/*/manifest.toml"
    for manifest in "${manifests[@]}"; do
        case "$manifest" in
            plugins/*/manifest.toml) ;;
            *) die "unexpected plugin manifest path: $manifest" ;;
        esac
        name=${manifest#plugins/}
        name=${name%/manifest.toml}
        case "$name" in
            */*|'') die "unexpected plugin source directory: $manifest" ;;
        esac
        [ -f "$root/$manifest" ] || die "plugin manifest is missing from the tree: $manifest"
        id=$(sed -n 's/^[[:space:]]*id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$root/$manifest" | head -n1)
        [ -n "$id" ] || die "plugin manifest has no id: $manifest"
        check_private_plugin_name "$name" "$id"
        [ -z "${allowed_id_of[$name]:-}" ] || die "duplicate plugin source directory: $name"
        [ -z "${allowed_name_of[$id]:-}" ] || die "duplicate first-party plugin id: $id"
        allowed_names+=("$name")
        allowed_id_of[$name]=$id
        allowed_name_of[$id]=$name
    done
    # Any other plugin source directory in the tree is not a tracked first-party plugin.
    local d n
    for d in "$root"/plugins/*/; do
        [ -d "$d" ] || continue
        n=$(basename "$d")
        [ "$n" = dist ] && continue
        [ -n "${allowed_id_of[$n]:-}" ] \
            || die "plugin source directory plugins/$n is not a tracked first-party plugin; release builds include tracked plugins only"
    done
}

declare -a verified_plugin_ids=()
declare -A verified_plugin_digest=()

verify_plugins() { # DIST PINS
    local dist=$1 pins=$2
    verified_plugin_ids=()
    verified_plugin_digest=()
    [ -d "$dist" ] || die "plugin packages directory not found: $dist"
    [ -f "$pins" ] || die "pins file not found: $pins"
    [ "$(head -n1 -- "$pins")" = "# gorca-pins v2" ] || die "pins file is not gorca-pins v2: $pins"

    local -A pin_digest=()
    local line id digest extra count=0
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in ''|'#'*) continue ;; esac
        read -r id digest extra <<<"$line"
        [ -n "$id" ] && [ -n "$digest" ] && [ -z "${extra:-}" ] || die "malformed pins line: $line"
        case "$digest" in ''|*[!0-9a-f]*) die "bad package digest for $id in $pins" ;; esac
        [ "${#digest}" -eq 64 ] || die "package digest for $id is not a sha256 (${#digest} hex chars)"
        check_private_plugin_name "$id" "$id"
        [ -z "${pin_digest[$id]:-}" ] || die "duplicate pin id: $id"
        [ -n "${allowed_name_of[$id]:-}" ] || die "pin id '$id' is not a tracked first-party plugin"
        pin_digest[$id]=$digest
        count=$((count + 1))
    done < "$pins"
    [ "$count" -eq "${#allowed_names[@]}" ] \
        || die "pins file has $count entries, expected ${#allowed_names[@]}"

    local e name pid world
    while IFS= read -r -d '' e; do
        name=$(basename "$e")
        [ -d "$e" ] || die "unexpected non-directory entry in plugin packages: $e"
        check_private_plugin_name "$name" "$name"
        [ -n "${allowed_name_of[$name]:-}" ] \
            || die "unexpected plugin package '$name' in $dist (not a tracked first-party plugin)"
        [ -z "${verified_plugin_digest[$name]:-}" ] || die "duplicate plugin package directory: $name"
        [ -f "$e/manifest.toml" ] || die "plugin package $name has no manifest.toml"
        world=$(sed -n 's/^[[:space:]]*world[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$e/manifest.toml" | head -n1)
        if [ "$world" = data ]; then
            [ -s "$e/scopes.toml" ] || die "data plugin package $name has no non-empty scopes.toml"
            [ ! -e "$e/plugin.wasm" ] || die "data plugin package $name must not contain plugin.wasm"
        else
            [ -s "$e/plugin.wasm" ] || die "plugin package $name has no non-empty plugin.wasm"
        fi
        pid=$(sed -n 's/^[[:space:]]*id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$e/manifest.toml" | head -n1)
        [ "$pid" = "$name" ] || die "plugin package directory '$name' holds manifest id '$pid'"
        [ -n "${pin_digest[$name]:-}" ] || die "plugin package $name has no pin in $pins"
        verified_plugin_ids+=("$name")
        verified_plugin_digest[$name]=${pin_digest[$name]}
    done < <(find "$dist" -mindepth 1 -maxdepth 1 -print0 | LC_ALL=C sort -z)
    [ "${#verified_plugin_ids[@]}" -eq "${#allowed_names[@]}" ] \
        || die "plugin packages directory has ${#verified_plugin_ids[@]} packages, expected ${#allowed_names[@]}"
    if [ -n "$(find "$dist" -type l -print -quit)" ]; then
        die "plugin packages directory must not contain symlinks"
    fi
    if [ -n "$(find "$dist" ! -type f ! -type d -print -quit)" ]; then
        die "plugin packages directory contains non-regular files"
    fi

    # Recompute each package digest with the same code behind pins.txt (ADR-0031 PD-1).
    local got
    for id in "${verified_plugin_ids[@]}"; do
        got=$(cd "$root" && CARGO_TARGET_DIR="$target_dir" cargo run --quiet --locked -p gorca-plugin-host --example pkg_digest -- "$dist/$id" 2>/dev/null | awk '{print $1; exit}')
        [ -n "$got" ] || die "could not compute package digest for $dist/$id"
        [ "$got" = "${pin_digest[$id]}" ] \
            || die "digest mismatch for $id: pins.txt=${pin_digest[$id]} package=$got"
        verified_plugin_digest[$id]=$got
    done
}

verify_extensions() { # DIR
    local dir=$1 d name manifest module count=0
    [ -d "$dir" ] || die "extensions directory not found: $dir"
    if [ -n "$(find "$dir" -type l -print -quit)" ]; then die "extensions directory must not contain symlinks"; fi
    if [ -n "$(find "$dir" ! -type f ! -type d -print -quit)" ]; then die "extensions directory contains non-regular files"; fi
    while IFS= read -r -d '' d; do
        name=$(basename "$d")
        manifest="$d/ext.toml"
        [ -f "$manifest" ] || die "extension $name has no ext.toml"
        module=$(sed -n 's/^[[:space:]]*module[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$manifest" | head -n1)
        [ -n "$module" ] || die "extension $name has no module in ext.toml"
        case "$module" in */*|..*) die "extension $name has an unsafe module name: $module" ;; esac
        [ -s "$d/$module" ] || die "extension $name is missing its component: $module"
        count=$((count + 1))
    done < <(find "$dir" -mindepth 1 -maxdepth 1 -type d -print0 | LC_ALL=C sort -z)
    [ "$count" -gt 0 ] || die "extensions directory $dir contains no extension directories"
}

# ---------------------------------------------------------------------------------------------
# Build steps
build_plugins() {
    check_wasm_target
    collect_plugin_sources
    local before
    before=$(mktemp "${TMPDIR:-/tmp}/gorca-pins-before.XXXXXX")
    cp "$root/plugins/pins.txt" "$before"
    say "building first-party plugins: ${allowed_names[*]}"
    if ! (cd "$root" && CARGO_TARGET_DIR="$target_dir" tools/build-plugins.sh "${allowed_names[@]}"); then
        cp "$before" "$root/plugins/pins.txt"
        rm -f "$before"
        die "tools/build-plugins.sh failed"
    fi
    if ! cmp -s "$before" "$root/plugins/pins.txt"; then
        cp "$before" "$root/plugins/pins.txt"
        rm -f "$before"
        die "plugins/pins.txt changed during the plugin build; commit the regenerated plugins/pins.txt and rebuild"
    fi
    rm -f "$before"
    verified_plugin_ids=()
    verified_plugin_digest=()
    verify_plugins "$root/plugins/dist" "$root/plugins/pins.txt"
}

build_extensions() { # DEST
    local dest=$1
    check_wasm_target
    say "building shipped WASM extensions into $dest"
    (cd "$root" && CARGO_TARGET_DIR="$target_dir" cargo run --quiet --locked -p xtask -- build-ext --dest "$dest")
    verify_extensions "$dest"
}

verify_braille_helper() { # FILE
    local f=$1 magic dyn
    [ -f "$f" ] || die "braille helper not found: $f"
    [ -x "$f" ] || die "braille helper is not executable: $f"
    magic=$(head -c 4 -- "$f" | od -An -tx1 | tr -d ' \n')
    [ "$magic" = "7f454c46" ] || die "braille helper is not an ELF executable: $f"
    if command -v readelf >/dev/null 2>&1; then
        readelf -l "$f" 2>/dev/null | grep -q 'INTERP' \
            || die "braille helper is not dynamically linked (static musl?): $f"
        readelf -d "$f" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6' \
            || die "braille helper is not linked against glibc (must be the host glibc target, not musl): $f"
    elif command -v ldd >/dev/null 2>&1; then
        dyn=$(ldd "$f" 2>&1 || true)
        case "$dyn" in
            *'libc.so.6'*) ;;
            *) die "braille helper is not a host-glibc dynamic ELF: $f" ;;
        esac
    else
        die "readelf or ldd is required to verify the braille helper: $f"
    fi
}

build_braille_helper() { # OUT
    local out=$1 host_triple built_helper
    case "$(uname -m)" in
        x86_64) ;;
        *) die "host architecture '$(uname -m)' does not match the x86_64 bundle; the host-glibc braille helper must match the daemon" ;;
    esac
    host_triple=$(rustc -vV | sed -n 's/^host: //p')
    [ "$host_triple" = "x86_64-unknown-linux-gnu" ] \
        || die "host toolchain target '$host_triple' is not x86_64-unknown-linux-gnu; the braille helper must be built for the host glibc target, not musl"
    say "building host-glibc gorca-braille-helper ($host_triple) -> $out"
    (
        cd "$root"
        unset CARGO_BUILD_TARGET
        CARGO_TARGET_DIR="$target_dir" CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0 \
            cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper
    ) || die "host-glibc braille helper build failed"
    built_helper="$target_dir/release/gorca-braille-helper"
    [ -x "$built_helper" ] || die "braille helper build did not produce $built_helper"
    verify_braille_helper "$built_helper"
    mkdir -p "$(dirname "$out")"
    install -m 0755 -- "$built_helper" "$out.gorca-tmp.$$"
    mv -f -- "$out.gorca-tmp.$$" "$out"
}

verify_webbridge_host() { # FILE
    local f=$1 magic ldd_out
    [ -f "$f" ] || die "webbridge host not found: $f"
    [ -x "$f" ] || die "webbridge host is not executable: $f"
    magic=$(head -c 4 -- "$f" | od -An -tx1 | tr -d ' \n')
    [ "$magic" = "7f454c46" ] || die "webbridge host is not an ELF executable: $f"
    if command -v readelf >/dev/null 2>&1; then
        if readelf -l "$f" 2>/dev/null | grep -q 'INTERP'; then
            die "webbridge host has PT_INTERP (not static musl): $f"
        fi
        if readelf -d "$f" 2>/dev/null | grep -q 'NEEDED'; then
            die "webbridge host has shared-library dependencies (NEEDED): $f"
        fi
    elif command -v ldd >/dev/null 2>&1; then
        ldd_out=$(ldd "$f" 2>&1 || true)
        case "$ldd_out" in
            *'=> '*|*'libc.so'*|*'ld-musl'*) die "webbridge host is not static musl: $f" ;;
        esac
    else
        die "readelf or ldd is required to verify the webbridge host: $f"
    fi
    if command -v upx >/dev/null 2>&1 && upx -t "$f" >/dev/null 2>&1; then
        die "webbridge host must not be UPX-packed: $f"
    fi
}

build_webbridge_host() { # OUT
    local out=$1 built
    say "building static musl gorca-webbridge -> $out"
    (cd "$root" && CARGO_TARGET_DIR="$target_dir" CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0 \
        cargo build --release --locked --target x86_64-unknown-linux-musl \
            -p gorca-webbridge --bin gorca-webbridge) \
        || die "gorca-webbridge static musl build failed"
    built="$target_dir/x86_64-unknown-linux-musl/release/gorca-webbridge"
    [ -x "$built" ] || die "webbridge host build did not produce $built"
    verify_webbridge_host "$built"
    mkdir -p "$(dirname "$out")"
    install -m 0755 -- "$built" "$out.gorca-tmp.$$"
    mv -f -- "$out.gorca-tmp.$$" "$out"
    verify_webbridge_host "$out"
}

verify_webbridge_extensions() { # DIR -> contains chromium/ and firefox/
    local dir=$1
    [ -d "$dir" ] || die "WebExtension assets directory not found: $dir"
    if [ -n "$(find "$dir" -type l -print -quit)" ]; then
        die "WebExtension assets must not contain symlinks: $dir"
    fi
    if [ -n "$(find "$dir" ! -type f ! -type d -print -quit)" ]; then
        die "WebExtension assets contain non-regular files: $dir"
    fi
    python3 - "$dir" <<'PY' || die "gorca-web WebExtension assets are incomplete or invalid: $dir"
import json, os, sys
root = sys.argv[1]
for browser in ("chromium", "firefox"):
    d = os.path.join(root, browser)
    expected = {"manifest.json", "background.js", "content.js"}
    if not os.path.isdir(d):
        raise SystemExit(f"missing browser directory: {browser}")
    got = set(os.listdir(d))
    if got != expected:
        raise SystemExit(f"{browser}: expected files {sorted(expected)}, got {sorted(got)}")
    for f in sorted(expected):
        if os.path.getsize(os.path.join(d, f)) == 0:
            raise SystemExit(f"{browser}/{f} is empty")
    with open(os.path.join(d, "manifest.json"), encoding="utf-8") as fh:
        m = json.load(fh)
    if m.get("manifest_version") != 3 or m.get("name") != "gorca-web":
        raise SystemExit(f"{browser}: manifest.json is not gorca-web MV3")
    if not m.get("version"):
        raise SystemExit(f"{browser}: manifest.json has no version")
    if browser == "chromium":
        if not m.get("key") or m.get("background", {}).get("service_worker") != "background.js":
            raise SystemExit("chromium: manifest.json lacks the pinned key or MV3 service worker")
    else:
        gecko = m.get("browser_specific_settings", {}).get("gecko", {})
        if gecko.get("id") != "gorca-web@gorca.local":
            raise SystemExit("firefox: manifest.json lacks the pinned gecko id gorca-web@gorca.local")
        if m.get("background", {}).get("scripts") != ["background.js"]:
            raise SystemExit("firefox: manifest.json lacks the MV3 background scripts entry")
PY
}

build_webbridge_extensions() { # DEST
    local dest=$1
    [ -f "$root/contrib/webbridge/tools/build_extension.py" ] \
        || die "WebExtension build script missing: contrib/webbridge/tools/build_extension.py"
    rm -rf -- "$dest"
    mkdir -p -- "$dest"
    python3 "$root/contrib/webbridge/tools/build_extension.py" --out "$dest" >/dev/null \
        || die "building the gorca-web WebExtension assets failed"
    verify_webbridge_extensions "$dest"
}

build_daemon() { # -> sets built_bin (native glibc binary)
    say "building gorca-daemon release"
    (cd "$root" && CARGO_TARGET_DIR="$target_dir" CARGO_PROFILE_RELEASE_DEBUG=0 \
        CARGO_INCREMENTAL=0 cargo build --release --locked -p gorca-daemon)
    built_bin="$target_dir/release/gorca"
    [ -x "$built_bin" ] || die "release build did not produce $built_bin"
}

build_portable_daemon() { # OUT -> sets built_bin (static musl), built_helper (host glibc), built_webbridge (static musl)
    local out=$1
    local -a args=(--target-dir "$target_dir" --out "$out")
    say "building portable static musl gorca-daemon -> $out"
    if [ -n "$jobs_opt" ]; then
        args+=(--jobs "$jobs_opt")
    fi
    if [ "$no_upx" -eq 1 ]; then
        args+=(--no-upx)
    fi
    built_helper=""
    if [ -n "$braille_helper_opt" ]; then
        args+=(--no-braille-helper)
    else
        built_helper="$(dirname "$out")/gorca-braille-helper"
        args+=(--braille-helper-out "$built_helper")
    fi
    built_webbridge=""
    if [ -n "$webbridge_host_opt" ]; then
        args+=(--no-webbridge)
    else
        built_webbridge="$(dirname "$out")/gorca-webbridge"
        args+=(--webbridge-out "$built_webbridge")
    fi
    (cd "$root" && tools/release/build-portable.sh "${args[@]}") \
        || die "portable build failed"
    built_bin=$out
    [ -x "$built_bin" ] || die "portable build did not produce $built_bin"
    [ -f "$built_bin.portable.env" ] \
        || die "portable build did not write metadata beside $built_bin"
    if [ -n "$built_helper" ]; then
        verify_braille_helper "$built_helper"
    fi
    if [ -n "$built_webbridge" ]; then
        verify_webbridge_host "$built_webbridge"
    fi
}

# ---------------------------------------------------------------------------------------------
# Version resolution
resolve_version() {
    local cargo_version tag desc v
    if [ -n "$version_opt" ]; then
        v=$version_opt
    elif [ -n "${GORCA_VERSION:-}" ]; then
        v=$GORCA_VERSION
    elif [ "$git_ok" -eq 1 ]; then
        tag=$(git -C "$root" describe --tags --exact-match --match 'v[0-9]*' --match '[0-9]*' HEAD 2>/dev/null || true)
        if [ -z "$tag" ]; then
            cargo_version=$(awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && $1=="version"{gsub(/"/,"",$3); print $3; exit}' "$root/Cargo.toml")
            if [ -n "$cargo_version" ] && [ "$cargo_version" != "0.0.0" ]; then
                v=$cargo_version
            else
                desc=$(git -C "$root" describe --tags --match 'v[0-9]*' --match '[0-9]*' HEAD 2>/dev/null || true)
                if [ -n "$desc" ]; then
                    v=$desc
                else
                    v="0.0.0-dev+g$commit_short"
                    [ "$dirty" = yes ] && v="$v.dirty"
                fi
            fi
        else
            v=$tag
        fi
        v=${v#v}
    else
        cargo_version=$(awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && $1=="version"{gsub(/"/,"",$3); print $3; exit}' "$root/Cargo.toml")
        if [ -n "$cargo_version" ] && [ "$cargo_version" != "0.0.0" ]; then
            v=$cargo_version
        else
            v="0.0.0-dev"
        fi
    fi
    case "$v" in
        ''|*[!A-Za-z0-9._+-]*) die "invalid version '$v' (allowed: letters, digits, '.', '_', '+', '-')" ;;
    esac
    version=$v
}

# ---------------------------------------------------------------------------------------------
# Build-only mode for the CI build job
if [ -n "$build_only" ]; then
    if [ "$no_build" -eq 1 ] || [ -n "$bin_opt" ] || [ -n "$braille_helper_opt" ] || [ -n "$webbridge_host_opt" ] || [ -n "$webbridge_ext_opt" ] || [ -n "$ext_opt" ] || [ -n "$plugins_opt" ] || [ -n "$pins_opt" ]; then
        die "--build-only cannot be combined with prebuilt artifact options or --no-build"
    fi
    [ -f "$root/plugins/pins.txt" ] || die "missing plugins/pins.txt"
    mkdir -p "$build_only"
    # Refuse stale/foreign packages before the plugin script rewrites pins.txt.
    collect_plugin_sources
    if [ -d "$root/plugins/dist" ]; then
        while IFS= read -r -d '' d; do
            name=$(basename "$d")
            check_private_plugin_name "$name" "$name"
            [ -n "${allowed_name_of[$name]:-}" ] \
                || die "unexpected package '$name' in plugins/dist; remove it before building a release"
        done < <(find "$root/plugins/dist" -mindepth 1 -maxdepth 1 -print0)
    fi
    build_plugins
    rm -rf -- "$build_only/extensions" "$build_only/plugins" "$build_only/webbridge"
    mkdir -p "$build_only/extensions" "$build_only/plugins/dist"
    build_extensions "$build_only/extensions"
    build_webbridge_extensions "$build_only/webbridge"
    if [ "$portable_opt" = no ]; then
        build_daemon
        install -m 0755 -- "$built_bin" "$build_only/gorca.tmp"
        mv -f -- "$build_only/gorca.tmp" "$build_only/gorca"
        rm -f -- "$build_only/gorca.portable.env"
        build_braille_helper "$build_only/gorca-braille-helper"
        build_webbridge_host "$build_only/gorca-webbridge"
    else
        build_portable_daemon "$build_only/gorca"
    fi
    cp -R -- "$root/plugins/dist/." "$build_only/plugins/dist/"
    install -m 0644 -- "$root/plugins/pins.txt" "$build_only/plugins/pins.txt"
    # Re-verify the copied packages and pins against each other.
    verified_plugin_ids=()
    verified_plugin_digest=()
    verify_plugins "$build_only/plugins/dist" "$build_only/plugins/pins.txt"
    verify_extensions "$build_only/extensions"
    say "build artifacts ready in $build_only"
    exit 0
fi

# ---------------------------------------------------------------------------------------------
# Resolve prebuilt/build component sources
build_plugins_flag=0
build_ext_flag=0
build_webbridge_ext_flag=0
build_daemon_flag=0
helper_src=""
webbridge_host_src=""
webbridge_ext_src=""
if [ "$no_build" -eq 1 ]; then
    bin_src=${bin_opt:-$root/target/release/gorca}
    helper_src=${braille_helper_opt:-$(dirname "$bin_src")/gorca-braille-helper}
    webbridge_host_src=${webbridge_host_opt:-$(dirname "$bin_src")/gorca-webbridge}
    webbridge_ext_src=${webbridge_ext_opt:-$(dirname "$bin_src")/webbridge}
    ext_src=${ext_opt:-$root/target/release/extensions}
    plugins_src=${plugins_opt:-$root/plugins/dist}
    pins_file=${pins_opt:-$(dirname "$plugins_src")/pins.txt}
else
    if [ -n "$webbridge_host_opt" ]; then
        webbridge_host_src=$webbridge_host_opt
    fi
    if [ -n "$bin_opt" ]; then
        bin_src=$bin_opt
        helper_src=${braille_helper_opt:-$(dirname "$bin_src")/gorca-braille-helper}
        [ -n "$webbridge_host_src" ] || webbridge_host_src="$(dirname "$bin_src")/gorca-webbridge"
    elif [ -n "$braille_helper_opt" ]; then
        helper_src=$braille_helper_opt
        build_daemon_flag=1
    else
        build_daemon_flag=1
    fi
    if [ -n "$ext_opt" ]; then
        ext_src=$ext_opt
    else
        build_ext_flag=1
    fi
    if [ -n "$webbridge_ext_opt" ]; then
        webbridge_ext_src=$webbridge_ext_opt
    else
        build_webbridge_ext_flag=1
    fi
    if [ -n "$plugins_opt" ]; then
        plugins_src=$plugins_opt
        pins_file=${pins_opt:-$(dirname "$plugins_src")/pins.txt}
    else
        [ -z "$pins_opt" ] || die "--pins needs --plugins-src (or use --no-build)"
        build_plugins_flag=1
        plugins_src="$root/plugins/dist"
        pins_file="$root/plugins/pins.txt"
    fi
fi

mkdir -p "$out_dir"
if [ "$keep_stage" -eq 1 ]; then
    work=$(mktemp -d "$out_dir/.gorca-stage.XXXXXX")
else
    work=$(mktemp -d "${TMPDIR:-/tmp}/gorca-bundle.XXXXXX")
fi
cleanup() {
    if [ "$keep_stage" -eq 1 ]; then
        echo "build-bundle: stage kept at $work" >&2
    else
        rm -rf -- "$work"
    fi
}
trap cleanup EXIT

if [ "$build_plugins_flag" -eq 1 ]; then
    [ -f "$root/plugins/pins.txt" ] || die "missing plugins/pins.txt"
    mkdir -p "$work"
    collect_plugin_sources
    if [ -d "$root/plugins/dist" ]; then
        while IFS= read -r -d '' d; do
            name=$(basename "$d")
            check_private_plugin_name "$name" "$name"
            [ -n "${allowed_name_of[$name]:-}" ] \
                || die "unexpected package '$name' in plugins/dist; remove it before building a release"
        done < <(find "$root/plugins/dist" -mindepth 1 -maxdepth 1 -print0)
    fi
    build_plugins
    plugins_src="$root/plugins/dist"
    pins_file="$root/plugins/pins.txt"
fi
if [ "$build_ext_flag" -eq 1 ]; then
    ext_src="$work/extensions"
    build_extensions "$ext_src"
fi
if [ "$build_webbridge_ext_flag" -eq 1 ]; then
    webbridge_ext_src="$work/webbridge"
    build_webbridge_extensions "$webbridge_ext_src"
fi
if [ "$build_daemon_flag" -eq 1 ]; then
    if [ "$portable_opt" = no ]; then
        build_daemon
        if [ -z "$helper_src" ]; then
            helper_src="$work/gorca-braille-helper"
            build_braille_helper "$helper_src"
        fi
        if [ -z "$webbridge_host_src" ]; then
            webbridge_host_src="$work/gorca-webbridge"
            build_webbridge_host "$webbridge_host_src"
        fi
    else
        build_portable_daemon "$target_dir/portable/gorca"
        if [ -z "$helper_src" ]; then
            helper_src=$built_helper
        fi
        if [ -z "$webbridge_host_src" ]; then
            webbridge_host_src=$built_webbridge
        fi
    fi
    bin_src=$built_bin
fi

collect_plugin_sources
[ -n "$helper_src" ] || die "internal: braille helper source was not resolved"
helper_src=$(abspath "$helper_src")
verify_braille_helper "$helper_src"
[ -n "$webbridge_host_src" ] || die "internal: webbridge host source was not resolved (pass --webbridge-host or --build-only artifacts)"
webbridge_host_src=$(abspath "$webbridge_host_src")
verify_webbridge_host "$webbridge_host_src"
[ -n "$webbridge_ext_src" ] || die "internal: WebExtension assets source was not resolved (pass --webbridge-ext or --build-only artifacts)"
webbridge_ext_src=$(abspath "$webbridge_ext_src")
verify_webbridge_extensions "$webbridge_ext_src"
[ -d "$bin_src" ] && die "--bin must be a file: $bin_src"
[ -f "$bin_src" ] || die "gorca binary not found: $bin_src"
[ -x "$bin_src" ] || die "gorca binary is not executable: $bin_src"
[ "$(head -c 4 -- "$bin_src" | od -An -tx1 | tr -d ' \n')" = "7f454c46" ] \
    || die "binary is not an ELF executable: $bin_src"
bin_version=$("$bin_src" --version 2>/dev/null | head -n1) \
    || die "binary failed to run --version: $bin_src"
case "$bin_version" in
    "gorca "*) ;;
    *) die "unexpected --version output from binary: $bin_version" ;;
esac

# Portability metadata: build-portable.sh writes <binary>.portable.env. --build-only copies it
# and the package job's --no-build --bin build-out/gorca picks it up automatically. Prebuilt
# binaries without a sidecar are still accepted (--no-build stays compatible); static/UPX are
# detected best-effort and libc stays "unknown".
portable_meta=""
if [ -f "$bin_src.portable.env" ]; then
    portable_meta="$bin_src.portable.env"
fi
bin_static="unknown"
bin_portable="unknown"
bin_libc="unknown"
bin_upx="unknown"
bin_upx_args="none"
bin_unpacked_size="none"
bin_unpacked_sha256="none"
if [ -n "$portable_meta" ]; then
    if [ "$portable_opt" = no ]; then
        die "--no-portable conflicts with portable metadata: $portable_meta"
    fi
    meta_format=""; meta_target=""; meta_libc=""; meta_static=""; meta_upx=""
    meta_upx_args=""; meta_unpacked_size=""; meta_unpacked_sha=""
    meta_binary_size=""; meta_binary_sha=""; meta_binary_version=""
    while IFS='=' read -r k v || [ -n "$k" ]; do
        case "$k" in
            ''|'#'*) continue ;;
            format) meta_format=$v ;;
            target) meta_target=$v ;;
            libc) meta_libc=$v ;;
            static) meta_static=$v ;;
            upx) meta_upx=$v ;;
            upx_args) meta_upx_args=$v ;;
            unpacked_size) meta_unpacked_size=$v ;;
            unpacked_sha256) meta_unpacked_sha=$v ;;
            binary_size) meta_binary_size=$v ;;
            binary_sha256) meta_binary_sha=$v ;;
            binary_version) meta_binary_version=$v ;;
            *) die "unexpected key '$k' in $portable_meta" ;;
        esac
    done < "$portable_meta"
    [ "$meta_format" = "gorca-portable/1" ] || die "unsupported portable metadata format in $portable_meta"
    [ "$meta_target" = "x86_64-unknown-linux-musl" ] \
        || die "unexpected portable target '$meta_target' in $portable_meta"
    [ "$meta_libc" = "musl" ] || die "unexpected portable libc '$meta_libc' in $portable_meta"
    [ "$meta_static" = "yes" ] || die "portable metadata does not say static=yes: $portable_meta"
    [ -n "$meta_upx" ] || die "missing upx field in $portable_meta"
    case "$meta_unpacked_size" in
        ''|*[!0-9]*) die "invalid unpacked_size in $portable_meta" ;;
    esac
    case "$meta_unpacked_sha" in
        ''|*[!0-9a-f]*) die "invalid unpacked_sha256 in $portable_meta" ;;
    esac
    [ "${#meta_unpacked_sha}" -eq 64 ] || die "invalid unpacked_sha256 in $portable_meta"
    actual_size=$(stat -c %s -- "$bin_src")
    actual_sha=$(sha256sum -- "$bin_src" | awk '{print $1}')
    [ "$meta_binary_size" = "$actual_size" ] && [ "$meta_binary_sha" = "$actual_sha" ] \
        || die "portable metadata in $portable_meta does not match $bin_src (size/sha256)"
    if [ -n "$meta_binary_version" ] && [ "$meta_binary_version" != "$bin_version" ]; then
        die "portable metadata version '$meta_binary_version' does not match binary '$bin_version'"
    fi
    bin_static=yes
    bin_portable=yes
    bin_libc=musl
    bin_upx=$meta_upx
    bin_upx_args=${meta_upx_args:-none}
    bin_unpacked_size=$meta_unpacked_size
    bin_unpacked_sha256=$meta_unpacked_sha
else
    if [ "$portable_opt" = yes ]; then
        die "--portable needs portable metadata beside the binary ($bin_src.portable.env); build with tools/release/build-portable.sh"
    fi
    if [ "$portable_opt" = no ]; then
        bin_static=no
        bin_portable=no
        bin_libc=glibc
        bin_upx=none
        bin_upx_args=none
    else
        if command -v readelf >/dev/null 2>&1; then
            if ! readelf -l "$bin_src" 2>/dev/null | grep -q 'INTERP' \
                && ! readelf -d "$bin_src" 2>/dev/null | grep -q 'NEEDED'; then
                bin_static=yes
            else
                bin_static=no
            fi
        elif command -v ldd >/dev/null 2>&1; then
            ldd_out=$(ldd "$bin_src" 2>&1 || true)
            case "$ldd_out" in
                *'=> '*|*'libc.so'*|*'ld-musl'*) bin_static=no ;;
                *'statically linked'*|*'not a dynamic executable'*) bin_static=yes ;;
            esac
        fi
        bin_upx=none
        if command -v upx >/dev/null 2>&1 && upx -t "$bin_src" >/dev/null 2>&1; then
            upx_detected=$(upx --version 2>/dev/null | awk 'NR==1 {print $2; exit}')
            bin_upx=${upx_detected:-unknown}
            bin_upx_args=unknown
        fi
    fi
fi

verify_extensions "$ext_src"
resolve_version

# ---------------------------------------------------------------------------------------------
# Stage the bundle
bundle_name="gorca-${version}-linux-x86_64"
bundle="$work/$bundle_name"
mkdir -p "$bundle"/bin "$bundle"/libexec/gorca "$bundle"/lib/gorca/extensions "$bundle"/plugins/dist \
    "$bundle"/share/gorca/webbridge \
    "$bundle"/apps/gorca-settings "$bundle"/tools "$bundle"/contrib/systemd \
    "$bundle"/contrib/gnome-shell-extension/gorca-helper@gorca "$bundle"/contrib/webbridge \
    "$bundle"/packaging/udev "$bundle"/packaging/sounds/default \
    "$bundle"/docs/user-guide "$bundle"/docs/platform "$bundle"/docs/guide

install -m 0755 -- "$bin_src" "$bundle/bin/gorca"
install -m 0755 -- "$helper_src" "$bundle/libexec/gorca/gorca-braille-helper"
install -m 0755 -- "$webbridge_host_src" "$bundle/libexec/gorca/gorca-webbridge"
cp -R -- "$webbridge_ext_src/." "$bundle/share/gorca/webbridge/"
cp -R -- "$ext_src/." "$bundle/lib/gorca/extensions/"
cp -R -- "$plugins_src/." "$bundle/plugins/dist/"
install -m 0644 -- "$pins_file" "$bundle/plugins/pins.txt"

for f in install-dev.sh gorca-toggle.sh gorca-fallback.sh; do
    install -m 0755 -- "$root/tools/$f" "$bundle/tools/$f"
done
for f in gorca.service gorca-identity.service gorca-fallback.service; do
    template="$root/contrib/systemd/$f.in"
    if [ -f "$template" ]; then
        # ADR-0012 section 2.3: set the template and render the portable default prefix.
        sed -e 's|@BINDIR@|/usr/local/bin|g' \
            -e 's|@LIBEXECDIR@|/usr/local/libexec/gorca|g' "$template" \
            > "$bundle/contrib/systemd/$f"
        install -m 0644 -- "$template" "$bundle/contrib/systemd/$f.in"
    else
        install -m 0644 -- "$root/contrib/systemd/$f" "$bundle/contrib/systemd/$f"
    fi
done
# The portable release binary is UPX-packed; UPX unpacks into writable+executable memory at
# start-up, so a unit starting it must not deny W^X (MemoryDenyWriteExecute=yes kills it with
# SIGSEGV before main). Catch a regressed unit template before the tarball is built.
for f in gorca.service gorca-identity.service; do
    if grep -Eq '^[[:space:]]*MemoryDenyWriteExecute[[:space:]]*=[[:space:]]*(yes|true|1|on)[[:space:]]*$' \
        "$bundle/contrib/systemd/$f"; then
        die "bundled unit $f sets MemoryDenyWriteExecute, which crashes the UPX-packed binary"
    fi
done
for f in metadata.json extension.js helper.js; do
    install -m 0644 -- "$root/contrib/gnome-shell-extension/gorca-helper@gorca/$f" \
        "$bundle/contrib/gnome-shell-extension/gorca-helper@gorca/$f"
done
install -m 0644 -- "$root/contrib/webbridge/README.md" "$bundle/contrib/webbridge/README.md"
install -m 0644 -- "$root/packaging/udev/70-gorca-cpu-dma-latency.rules" "$bundle/packaging/udev/"
install -m 0644 -- "$root/packaging/udev/README.md" "$bundle/packaging/udev/"

shopt -s nullglob
wavs=("$root"/packaging/sounds/default/*.wav)
shopt -u nullglob
[ "${#wavs[@]}" -gt 0 ] || die "no cue sound files under packaging/sounds/default"
for f in "${wavs[@]}"; do
    install -m 0644 -- "$f" "$bundle/packaging/sounds/default/$(basename "$f")"
done
install -m 0644 -- "$root/packaging/sounds/default/README.md" "$bundle/packaging/sounds/default/"

settings_src="$root/apps/gorca-settings"
install -m 0755 -- "$settings_src/gorca-settings" "$bundle/apps/gorca-settings/gorca-settings"
cp -R -- "$settings_src/gorca_settings" "$bundle/apps/gorca-settings/gorca_settings"
cp -R -- "$settings_src/i18n" "$bundle/apps/gorca-settings/i18n"
for f in org.gorca.Control1.xml org.gorca.Settings.desktop org.gorca.Settings.svg; do
    install -m 0644 -- "$settings_src/$f" "$bundle/apps/gorca-settings/$f"
done

for f in README.md README.ru.md CHANGELOG.md CONTRIBUTING.md THIRD-PARTY.md \
         LICENSE LICENSE-APACHE LICENSE-EXCEPTION LICENSE-MIT LICENSE-libxkbcommon; do
    install -m 0644 -- "$root/$f" "$bundle/$f"
done
for f in "$root"/docs/user-guide/*.md "$root"/docs/platform/*.md "$root"/docs/guide/*.md; do
    [ -f "$f" ] || continue
    rel=${f#"$root"/}
    mkdir -p "$bundle/$(dirname "$rel")"
    install -m 0644 -- "$f" "$bundle/$rel"
done
install -m 0644 -- "$root/docs/config-reference.md" "$bundle/docs/config-reference.md"

cat > "$bundle/install.sh" <<'INSTALL_SH'
#!/usr/bin/env bash
# Install this gorca release bundle (0.1 plain-binary layout). The script is a thin wrapper
# around tools/install-dev.sh --system with the bundled binary, host-glibc braille helper,
# Web Bridge native host and WebExtension assets, extensions and (when the installer supports
# it) first-party plugin packages. It supports --dry-run, --verify, --prefix DIR, --uninstall
# and the other tools/install-dev.sh options.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
help=$("$here/tools/install-dev.sh" --help 2>&1 || true)
plugin_args=()
for flag in --addons-src --addon-src --plugins-src --plugin-src --first-party-src; do
    case "$help" in
        *" $flag "*) plugin_args=("$flag" "$here/plugins/dist"); break ;;
        *" $flag="*) plugin_args=("$flag=$here/plugins/dist"); break ;;
    esac
done
braille_args=()
helper="$here/libexec/gorca/gorca-braille-helper"
if [ -f "$helper" ]; then
    case "$help" in
        *" --braille-helper "*) braille_args=(--braille-helper "$helper") ;;
        *" --braille-helper="*) braille_args=("--braille-helper=$helper") ;;
    esac
fi
webbridge_args=()
wb_host="$here/libexec/gorca/gorca-webbridge"
wb_ext="$here/share/gorca/webbridge"
if [ -f "$wb_host" ]; then
    case "$help" in
        *" --webbridge-host "*) webbridge_args+=(--webbridge-host "$wb_host") ;;
        *" --webbridge-host="*) webbridge_args+=("--webbridge-host=$wb_host") ;;
    esac
fi
if [ -d "$wb_ext" ]; then
    case "$help" in
        *" --webbridge-ext-src "*) webbridge_args+=(--webbridge-ext-src "$wb_ext") ;;
        *" --webbridge-ext-src="*) webbridge_args+=("--webbridge-ext-src=$wb_ext") ;;
    esac
fi
exec "$here/tools/install-dev.sh" --system \
    --bin "$here/bin/gorca" \
    --ext-src "$here/lib/gorca/extensions" \
    "${braille_args[@]}" \
    "${webbridge_args[@]}" \
    "${plugin_args[@]}" \
    "$@"
INSTALL_SH
chmod 0755 -- "$bundle/install.sh"

# Remove caches that must never ship; normalise ownership-independent modes.
find "$bundle" -type d -name __pycache__ -prune -exec rm -rf -- {} +
find "$bundle" -type f \( -name '*.pyc' -o -name '*.pyo' \) -delete
find "$bundle" -type d -exec chmod 0755 {} +
find "$bundle" -type f -exec chmod 0644 {} +
chmod 0755 -- "$bundle/install.sh" "$bundle/bin/gorca" \
    "$bundle/libexec/gorca/gorca-braille-helper" "$bundle/libexec/gorca/gorca-webbridge" \
    "$bundle/tools/install-dev.sh" "$bundle/tools/gorca-toggle.sh" "$bundle/tools/gorca-fallback.sh" \
    "$bundle/apps/gorca-settings/gorca-settings"

check_forbidden_paths() { # DIR
    local dir=$1 bad=() p rel comp
    local -a comps
    while IFS= read -r -d '' p; do
        rel=${p#"$dir"/}
        case "/$rel/" in
            *"/$private_plugin_fragment/"*) bad+=("$rel"); continue ;;
        esac
        IFS='/' read -r -a comps <<<"$rel"
        for comp in "${comps[@]}"; do
            case "$comp" in
                .claude|.toolchain|.envrc|.config|gorca.err|.git|.git-credentials|.netrc|__pycache__|*.pyc|*.pyo|*.pem|*.key|*.p12|*.pfx|*.kdbx|id_rsa*|id_dsa*|id_ed25519*|*"$private_plugin_fragment"*)
                    bad+=("$rel")
                    break
                    ;;
            esac
        done
    done < <(find "$dir" -mindepth 1 -print0)
    if [ "${#bad[@]}" -gt 0 ]; then
        printf '%s\n' "${bad[@]:0:12}" | sed 's/^/  forbidden: /' >&2
        die "bundle contains forbidden path(s)"
    fi
    if [ -n "$(find "$dir" -type l -print -quit)" ]; then die "bundle must not contain symlinks"; fi
    if [ -n "$(find "$dir" ! -type f ! -type d -print -quit)" ]; then die "bundle contains non-regular files"; fi
}

check_forbidden_paths "$bundle"

# Verify the plugin packages in the staged bundle against its pins.txt (digests recomputed).
verified_plugin_ids=()
verified_plugin_digest=()
verify_plugins "$bundle/plugins/dist" "$bundle/plugins/pins.txt"
verify_extensions "$bundle/lib/gorca/extensions"

# Manifest (plain key=value; no host paths, user names or secrets).
ext_lines=""
for d in "$bundle"/lib/gorca/extensions/*/; do
    [ -d "$d" ] || continue
    name=$(basename "$d")
    manifest="$d/ext.toml"
    module=$(sed -n 's/^[[:space:]]*module[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$manifest" | head -n1)
    sha=$(sha256sum -- "$d/$module" | awk '{print $1}')
    size=$(stat -c %s -- "$d/$module")
    ext_lines="${ext_lines}extension.${name}.module=${module}"$'\n'
    ext_lines="${ext_lines}extension.${name}.sha256=${sha}"$'\n'
    ext_lines="${ext_lines}extension.${name}.size=${size}"$'\n'
done
plugin_lines=""
for id in "${verified_plugin_ids[@]}"; do
    d="$bundle/plugins/dist/$id"
    psize=$(find "$d" -type f -printf '%s\n' | awk '{s+=$1} END{print s+0}')
    pfiles=$(find "$d" -type f | wc -l | tr -d ' ')
    plugin_lines="${plugin_lines}plugin.${id}.digest=${verified_plugin_digest[$id]}"$'\n'
    plugin_lines="${plugin_lines}plugin.${id}.files=${pfiles}"$'\n'
    plugin_lines="${plugin_lines}plugin.${id}.bytes=${psize}"$'\n'
done
epoch=${SOURCE_DATE_EPOCH:-${commit_epoch:-$(date +%s)}}
case "$epoch" in
    ''|*[!0-9]*) epoch=$(date +%s) ;;
esac
built_at=$(date -u -d "@$epoch" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u +%Y-%m-%dT%H:%M:%SZ)
bin_sha=$(sha256sum -- "$bundle/bin/gorca" | awk '{print $1}')
bin_size=$(stat -c %s -- "$bundle/bin/gorca")
verify_braille_helper "$bundle/libexec/gorca/gorca-braille-helper"
helper_sha=$(sha256sum -- "$bundle/libexec/gorca/gorca-braille-helper" | awk '{print $1}')
helper_size=$(stat -c %s -- "$bundle/libexec/gorca/gorca-braille-helper")
verify_webbridge_host "$bundle/libexec/gorca/gorca-webbridge"
wb_sha=$(sha256sum -- "$bundle/libexec/gorca/gorca-webbridge" | awk '{print $1}')
wb_size=$(stat -c %s -- "$bundle/libexec/gorca/gorca-webbridge")
wb_version=$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$bundle/share/gorca/webbridge/chromium/manifest.json" | head -n1)
[ -n "$wb_version" ] || die "could not read gorca-web WebExtension version from the staged manifest"
sound_count=${#wavs[@]}
{
    echo "format=gorca-bundle/1"
    echo "name=gorca"
    echo "version=$version"
    echo "target=linux-x86_64"
    echo "profile=release"
    echo "release_debug=0"
    echo "commit=$commit"
    echo "commit_short=$commit_short"
    echo "commit_dirty=$dirty"
    echo "built_utc=$built_at"
    echo "rustc=$rustc_version"
    echo "cargo=$(cargo --version)"
    echo "binary_version=$bin_version"
    echo "binary_size=$bin_size"
    echo "binary_sha256=$bin_sha"
    echo "binary_static=$bin_static"
    echo "binary_portable=$bin_portable"
    echo "binary_libc=$bin_libc"
    echo "binary_upx=$bin_upx"
    echo "binary_upx_args=$bin_upx_args"
    echo "binary_unpacked_size=$bin_unpacked_size"
    echo "binary_unpacked_sha256=$bin_unpacked_sha256"
    echo "braille_helper_path=libexec/gorca/gorca-braille-helper"
    echo "braille_helper_size=$helper_size"
    echo "braille_helper_sha256=$helper_sha"
    echo "braille_helper_libc=glibc"
    echo "braille_helper_static=no"
    echo "braille_helper_runtime_libs=libbrlapi.so.0.8,libbrlapi.so.0,liblouis.so.20,liblouis.so"
    echo "webbridge_host_path=libexec/gorca/gorca-webbridge"
    echo "webbridge_host_size=$wb_size"
    echo "webbridge_host_sha256=$wb_sha"
    echo "webbridge_host_libc=musl"
    echo "webbridge_host_static=yes"
    echo "webbridge_extension_path=share/gorca/webbridge"
    echo "webbridge_extension_version=$wb_version"
    echo "webbridge_extension_browsers=chromium,firefox"
    printf '%s' "$ext_lines"
    printf '%s' "$plugin_lines"
    echo "plugins.pins=plugins/pins.txt"
    echo "sounds=$sound_count"
    echo "settings_app=apps/gorca-settings/gorca_settings"
    echo "install=./install.sh"
    echo "license=GPL-3.0-or-later (extension SDK: MIT OR Apache-2.0); see LICENSE*"
    echo "checksums=SHA256SUMS"
} > "$bundle/MANIFEST.txt"
chmod 0644 -- "$bundle/MANIFEST.txt"

( cd "$bundle" && find . -type f ! -name SHA256SUMS -printf '%P\n' | LC_ALL=C sort \
    | while IFS= read -r f; do sha256sum -- "$f"; done > SHA256SUMS )
chmod 0644 -- "$bundle/SHA256SUMS"
( cd "$bundle" && sha256sum --quiet -c SHA256SUMS ) || die "bundle checksum verification failed"

# Safety: bundle audit + installer dry-run.
if ! "$root/tools/release/pre-publish-audit.sh" --bundle "$bundle" --quiet; then
    die "staged bundle failed the pre-publish audit"
fi
mkdir -p "$work/home" "$work/xdg/config" "$work/xdg/data" "$work/dry-prefix"
if ! env HOME="$work/home" XDG_CONFIG_HOME="$work/xdg/config" XDG_DATA_HOME="$work/xdg/data" \
    GORCA_PYTHON=/nonexistent \
    "$bundle/install.sh" --dry-run --no-keybinding --no-systemctl --no-sudo \
    --prefix "$work/dry-prefix" --addons-dir "$work/dry-addons" >"$work/install-dry.log" 2>&1; then
    sed -n '1,120p' "$work/install-dry.log" >&2
    die "bundle install.sh --dry-run failed"
fi

# Tarball (deterministic metadata), checksum file and CI environment file.
tar_name="$bundle_name.tar.gz"
(
    cd "$work"
    tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
        -cf - "$bundle_name"
) | gzip -n -9 > "$out_dir/$tar_name"
( cd "$out_dir" && sha256sum -- "$tar_name" > "$tar_name.sha256" )
bundle_sha=$(awk '{print $1}' "$out_dir/$tar_name.sha256")
cat > "$out_dir/bundle.env" <<ENV
GORCA_VERSION=$version
GORCA_BUNDLE=$tar_name
GORCA_BUNDLE_SHA256=$bundle_sha
ENV

# Extract and verify once more.
verify_dir="$work/extracted"
mkdir -p "$verify_dir"
tar -xzf "$out_dir/$tar_name" -C "$verify_dir"
( cd "$verify_dir/$bundle_name" && sha256sum --quiet -c SHA256SUMS ) \
    || die "extracted tarball failed SHA256SUMS verification"
if tar -tzf "$out_dir/$tar_name" | grep -qE '(^/|(^|/)\.\.(/|$))'; then
    die "tarball contains an absolute or parent-relative path"
fi

say "bundle ready: $out_dir/$tar_name"
say "version=$version sha256=$bundle_sha size=$(stat -c %s -- "$out_dir/$tar_name")"
say "plugins: ${verified_plugin_ids[*]} (pins verified)"
say "binary: $bin_version portable=$bin_portable libc=$bin_libc upx=$bin_upx"
say "braille helper: libexec/gorca/gorca-braille-helper (host glibc, sha256=$helper_sha)"
say "webbridge host: libexec/gorca/gorca-webbridge (static musl, sha256=$wb_sha); gorca-web $wb_version in share/gorca/webbridge/{chromium,firefox}"
say "checksums: $out_dir/$tar_name.sha256 (and SHA256SUMS inside)"
