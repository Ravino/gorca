#!/usr/bin/env bash
# Stage all build outputs under debian/build for dh_install (ADR-0012 sections 2.2-2.5).
#
# Default: build plugins, WASM extensions, the unpacked static-musl daemon (no UPX, release
# line tables kept), the host-glibc braille helper, the static-musl gorca-webbridge native host
# and the gorca-web WebExtension assets from this source tree, offline when a vendored tree is
# present (the source package layout).
#
# For packaging smoke tests only, GORCA_DEB_PREBUILT_DIR may point at a build-bundle
# --build-only directory (gorca, gorca-braille-helper, gorca-webbridge, webbridge/,
# extensions/, plugins/dist[/pins.txt]).
# A UPX-packed daemon is unpacked into the package staging copy; the installed binary is never
# UPX-packed.
#
# Keyring: the public key is not committed. Provide GORCA_DEB_KEYRING_ASC and/or
# GORCA_DEB_KEYRING_GPG (ASCII-armored / binary public key), or set
# GORCA_DEB_WITHOUT_KEYRING=1 to skip building gorca-archive-keyring in unsigned staging.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

root=$(cd "$(dirname "$0")/.." && pwd)
build="$root/debian/build"
prebuilt=${GORCA_DEB_PREBUILT_DIR:-}
upperversion=$(dpkg-parsechangelog -SVersion)
upperversion=${upperversion%-*}
epoch=${SOURCE_DATE_EPOCH:-$(date -u +%s)}

die() { echo "debian/build-payload: $*" >&2; exit 1; }
say() { printf '== %s\n' "$*"; }

need_cmd() { command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"; }

for c in install cp rm mkdir find sed awk grep sort sha256sum stat readelf python3; do
    need_cmd "$c"
done

rm -rf "$build"
mkdir -p "$build"/{bin,units,extensions,addons,sounds/default,man,docs,settings,keyring,plugins,webbridge}

# ---- input checks ---------------------------------------------------------

if [ -n "$prebuilt" ]; then
    [ -d "$prebuilt" ] || die "GORCA_DEB_PREBUILT_DIR is not a directory: $prebuilt"
    [ -f "$prebuilt/gorca" ] || die "prebuilt dir lacks gorca: $prebuilt/gorca"
    [ -f "$prebuilt/gorca-braille-helper" ] || die "prebuilt dir lacks gorca-braille-helper"
    [ -f "$prebuilt/gorca-webbridge" ] || die "prebuilt dir lacks gorca-webbridge: $prebuilt/gorca-webbridge"
    [ -d "$prebuilt/webbridge" ] || die "prebuilt dir lacks webbridge/ WebExtension assets: $prebuilt/webbridge"
    [ -d "$prebuilt/extensions" ] || die "prebuilt dir lacks extensions/: $prebuilt/extensions"
    [ -d "$prebuilt/plugins/dist" ] || die "prebuilt dir lacks plugins/dist/: $prebuilt/plugins/dist"
    say "using prebuilt artifacts from $prebuilt"
else
    say "building payload from source"
fi

# ---- daemon, extensions and first-party addons ----------------------------

install_binary() { # SRC DST
    local src=$1 dst=$2
    install -m 0755 -- "$src" "$dst"
    if command -v upx >/dev/null 2>&1 && upx -t "$dst" >/dev/null 2>&1; then
        say "unpacking UPX-packed daemon for the .deb (the package must ship the unpacked binary)"
        upx -d -q "$dst"
    fi
    if readelf -l "$dst" 2>/dev/null | grep -q 'INTERP'; then
        die "daemon is not static (PT_INTERP present): $dst"
    fi
    if readelf -d "$dst" 2>/dev/null | grep -q 'NEEDED'; then
        die "daemon has shared-library dependencies (NEEDED present): $dst"
    fi
    if command -v upx >/dev/null 2>&1 && upx -t "$dst" >/dev/null 2>&1; then
        die "daemon is still UPX-packed: $dst"
    fi
    local ver
    ver=$("$dst" --version 2>/dev/null | head -n1) || die "daemon failed to run --version: $dst"
    case "$ver" in
        "gorca "*) ;;
        *) die "unexpected daemon --version output: $ver" ;;
    esac
}

install_helper() { # SRC DST
    local src=$1 dst=$2
    install -m 0755 -- "$src" "$dst"
    if ! readelf -l "$dst" 2>/dev/null | grep -q 'INTERP'; then
        die "braille helper is not a dynamic glibc ELF: $dst"
    fi
    if ! readelf -d "$dst" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6'; then
        die "braille helper does not link libc.so.6: $dst"
    fi
}

verify_webbridge_host() { # PATH
    local f=$1
    [ -f "$f" ] || die "webbridge host missing: $f"
    [ -x "$f" ] || die "webbridge host is not executable: $f"
    if readelf -l "$f" 2>/dev/null | grep -q 'INTERP'; then
        die "webbridge host has PT_INTERP (must be static musl): $f"
    fi
    if readelf -d "$f" 2>/dev/null | grep -q 'NEEDED'; then
        die "webbridge host has shared-library dependencies (must be static musl): $f"
    fi
    if command -v upx >/dev/null 2>&1 && upx -t "$f" >/dev/null 2>&1; then
        die "webbridge host must not be UPX-packed: $f"
    fi
}

install_webbridge_host() { # SRC DST
    local src=$1 dst=$2
    install -m 0755 -- "$src" "$dst"
    verify_webbridge_host "$dst"
}

verify_webbridge_ext() { # DIR
    local dir=$1
    [ -d "$dir" ] || die "WebExtension assets directory missing: $dir"
    if [ -n "$(find "$dir" -type l -print -quit)" ]; then
        die "WebExtension assets contain a symlink: $dir"
    fi
    python3 - "$dir" <<'PY' || die "gorca-web WebExtension assets invalid: $dir"
import json, os, sys
root = sys.argv[1]
for browser in ("chromium", "firefox"):
    d = os.path.join(root, browser)
    expected = {"manifest.json", "background.js", "content.js"}
    if not os.path.isdir(d):
        raise SystemExit(f"missing browser directory: {browser}")
    got = set(os.listdir(d))
    if got != expected:
        raise SystemExit(f"{browser}: expected {sorted(expected)}, got {sorted(got)}")
    for f in sorted(expected):
        if os.path.getsize(os.path.join(d, f)) == 0:
            raise SystemExit(f"{browser}/{f} is empty")
    with open(os.path.join(d, "manifest.json"), encoding="utf-8") as fh:
        m = json.load(fh)
    if m.get("manifest_version") != 3 or m.get("name") != "gorca-web" or not m.get("version"):
        raise SystemExit(f"{browser}: manifest.json is not gorca-web MV3")
    if browser == "chromium":
        if not m.get("key") or m.get("background", {}).get("service_worker") != "background.js":
            raise SystemExit("chromium: manifest.json lacks pinned key or service worker")
    else:
        if m.get("browser_specific_settings", {}).get("gecko", {}).get("id") != "gorca-web@gorca.local":
            raise SystemExit("firefox: manifest.json lacks pinned gecko id")
        if m.get("background", {}).get("scripts") != ["background.js"]:
            raise SystemExit("firefox: manifest.json lacks background scripts")
PY
}

build_webbridge_ext() { # DIR
    local dir=$1
    [ -f "$root/contrib/webbridge/tools/build_extension.py" ] \
        || die "WebExtension build script missing: contrib/webbridge/tools/build_extension.py"
    rm -rf -- "$dir"
    mkdir -p -- "$dir"
    python3 "$root/contrib/webbridge/tools/build_extension.py" --out "$dir" >/dev/null \
        || die "building gorca-web WebExtension assets failed"
    verify_webbridge_ext "$dir"
}

verify_plugins_dir() { # DIR
    local dir=$1 id count=0
    while IFS= read -r -d '' d; do
        [ -f "$d/manifest.toml" ] || die "addon package missing manifest.toml: $d"
        id=$(sed -n 's/^[[:space:]]*id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$d/manifest.toml" | head -n1)
        [ "$id" = "$(basename "$d")" ] || die "addon directory $(basename "$d") does not match manifest id '$id'"
        if [ -f "$d/plugin.wasm" ]; then
            [ -s "$d/plugin.wasm" ] || die "empty plugin.wasm in $d"
        else
            [ -s "$d/scopes.toml" ] || die "data addon $id lacks non-empty scopes.toml"
        fi
        if [ -n "$(find "$d" -type l -print -quit)" ]; then
            die "addon package contains a symlink: $d"
        fi
        count=$((count + 1))
    done < <(find "$dir" -mindepth 1 -maxdepth 1 -type d -print0)
    [ "$count" -gt 0 ] || die "no first-party plugin packages in $dir"
}

if [ -n "$prebuilt" ]; then
    install_binary "$prebuilt/gorca" "$build/gorca"
    install_helper "$prebuilt/gorca-braille-helper" "$build/gorca-braille-helper"
    install_webbridge_host "$prebuilt/gorca-webbridge" "$build/gorca-webbridge"
    cp -R -- "$prebuilt/webbridge/." "$build/webbridge/"
    verify_webbridge_ext "$build/webbridge"
    cp -R -- "$prebuilt/extensions/." "$build/extensions/"
    cp -R -- "$prebuilt/plugins/dist/." "$build/addons/"
    verify_plugins_dir "$build/addons"
    if [ -f "$prebuilt/plugins/pins.txt" ]; then
        install -m 0644 -- "$prebuilt/plugins/pins.txt" "$build/pins.txt"
        "$build/gorca" plugin pins 2>/dev/null | grep -v '^#' | sed '/^$/d' > "$build/pins.binary"
        grep -v '^#' "$build/pins.txt" | sed '/^$/d' > "$build/pins.file"
        if ! cmp -s "$build/pins.binary" "$build/pins.file"; then
            die "prebuilt daemon plugin pins do not match plugins/pins.txt"
        fi
    fi
else
    # Keep the build offline and path-reproducible (ADR-0012 section 2.5).
    export CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}"
    export CARGO_INCREMENTAL=0
    export CARGO_TARGET_DIR="$build/target"
    export GORCA_XKBCOMMON_CACHE_DIR="$build/portable-xkbcommon"
    export TZ=UTC
    export LC_ALL=C
    export CFLAGS="-ffile-prefix-map=$root=/build/gorca -ffile-prefix-map=$build=/build/gorca ${CFLAGS:-}"
    if [ -f "$root/env.sh" ] && [ -x "$root/.toolchain/cargo/bin/cargo" ]; then
        # shellcheck disable=SC1091
        . "$root/env.sh"
    fi
    need_cmd cargo
    need_cmd rustc
    sysroot=$(rustc --print sysroot)
    cargo_home=${CARGO_HOME:-$HOME/.cargo}
    export RUSTFLAGS="--remap-path-prefix=$root=/build/gorca --remap-path-prefix=$build=/build/gorca --remap-path-prefix=$cargo_home=/cargo-home --remap-path-prefix=$sysroot=/rustc-sysroot ${RUSTFLAGS:-}"

    # Allow-list first-party plugin packages by the ids pinned in plugins/pins.txt, so a
    # private local add-on in plugins/ can never enter the package.
    cp -f -- "$root/plugins/pins.txt" "$build/pins.orig"
    mapfile -t allowed_ids < <(grep -v '^[[:space:]]*#' "$root/plugins/pins.txt" | awk 'NF {print $1}')
    [ "${#allowed_ids[@]}" -gt 0 ] || die "plugins/pins.txt has no first-party pins"
    plugin_names=()
    for m in "$root"/plugins/*/manifest.toml; do
        [ -f "$m" ] || continue
        id=$(sed -n 's/^[[:space:]]*id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$m" | head -n1)
        for allowed in "${allowed_ids[@]}"; do
            if [ "$id" = "$allowed" ]; then
                plugin_names+=("$(basename "$(dirname "$m")")")
                break
            fi
        done
    done
    [ "${#plugin_names[@]}" -gt 0 ] || die "no plugin source directories match plugins/pins.txt"
    rm -rf "$root/plugins/dist"
    (cd "$root" && tools/build-plugins.sh "${plugin_names[@]}")
    if ! cmp -s "$build/pins.orig" "$root/plugins/pins.txt"; then
        die "tools/build-plugins.sh changed plugins/pins.txt (pins drift); rebuild/commit the pins first"
    fi
    cp -R -- "$root/plugins/dist/." "$build/addons/"
    cp -f -- "$root/plugins/pins.txt" "$build/pins.txt"
    verify_plugins_dir "$build/addons"

    say "building WASM extensions"
    (cd "$root" && cargo run --quiet --locked -p xtask -- build-ext --dest "$build/extensions")

    say "building static-musl gorca + host-glibc braille helper + static-musl gorca-webbridge (unpacked, line tables kept)"
    portable_args=(--no-upx --keep-debug --out "$build/gorca"
        --braille-helper-out "$build/gorca-braille-helper"
        --webbridge-out "$build/gorca-webbridge"
        --target-dir "$build/target")
    xkb_tarball=${GORCA_XKBCOMMON_TARBALL:-}
    if [ -z "$xkb_tarball" ] && [ -f "$root/3rdparty/xkbcommon-1.7.0.tar.gz" ]; then
        xkb_tarball="$root/3rdparty/xkbcommon-1.7.0.tar.gz"
    fi
    if [ -n "$xkb_tarball" ]; then
        portable_args+=(--xkbcommon-tarball "$xkb_tarball")
    fi
    # Full LTO for the package daemon and helper: rustc 1.99.1's ThinLTO backend can emit
    # nondeterministic `.llvm.<hash>` local-symbol suffixes and symbol-table order, which breaks
    # two-build `.deb` equality in `.symtab`/`.strtab`/build-id. Full LTO has no such suffixes.
    (cd "$root" && CARGO_PROFILE_RELEASE_LTO=fat \
        tools/release/build-portable.sh "${portable_args[@]}")
    [ -x "$build/gorca" ] || die "build-portable did not produce $build/gorca"
    [ -x "$build/gorca-braille-helper" ] || die "build-portable did not produce the braille helper"
    [ -x "$build/gorca-webbridge" ] || die "build-portable did not produce the gorca-webbridge host"
    verify_webbridge_host "$build/gorca-webbridge"
    say "building gorca-web WebExtension assets"
    build_webbridge_ext "$build/webbridge"
    # build-portable already checked the binary type; re-run the package invariants on the
    # actual staged file (no UPX, static, glibc helper).
    if command -v upx >/dev/null 2>&1 && upx -t "$build/gorca" >/dev/null 2>&1; then
        die "source build produced a UPX-packed daemon despite --no-upx"
    fi
    if readelf -l "$build/gorca" 2>/dev/null | grep -q INTERP; then
        die "source build produced a non-static daemon"
    fi
    if ! readelf -d "$build/gorca-braille-helper" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6'; then
        die "source build produced a non-glibc braille helper"
    fi
fi

# ---- helper scripts -------------------------------------------------------

install -m 0755 -- "$root/tools/gorca-toggle.sh" "$build/bin/gorca-toggle"
install -m 0755 -- "$root/tools/gorca-fallback.sh" "$build/bin/gorca-fallback"

# ---- units, sounds, settings, docs, notices, man page ---------------------

for f in gorca.service gorca-identity.service gorca-fallback.service; do
    template="$root/contrib/systemd/$f.in"
    if [ -f "$template" ]; then
        sed -e 's|@BINDIR@|/usr/bin|g' \
            -e 's|@LIBEXECDIR@|/usr/libexec/gorca|g' "$template" \
            > "$build/units/$f"
        chmod 0644 "$build/units/$f"
    else
        # Legacy fallback: rewrite the hard-coded /usr/local/bin ExecStart line.
        sed 's|/usr/local/bin/|/usr/bin/|g' "$root/contrib/systemd/$f" > "$build/units/$f"
        chmod 0644 "$build/units/$f"
    fi
done

shopt -s nullglob
wavs=("$root"/packaging/sounds/default/*.wav)
shopt -u nullglob
[ "${#wavs[@]}" -gt 0 ] || die "no cue sounds under packaging/sounds/default"
for f in "${wavs[@]}"; do
    install -m 0644 -- "$f" "$build/sounds/default/$(basename "$f")"
done

# Settings app files (exclude tests and Python bytecode).
cp -R -- "$root/apps/gorca-settings/gorca_settings" "$build/settings/"
cp -R -- "$root/apps/gorca-settings/i18n" "$build/settings/"
install -m 0644 -- "$root/apps/gorca-settings/org.gorca.Control1.xml" "$build/settings/"
find "$build/settings" -type d \( -name __pycache__ -o -name tests \) -prune -exec rm -rf -- {} +
find "$build/settings" -type f \( -name '*.pyc' -o -name '*.pyo' \) -delete
find "$build/settings" -type d -exec chmod 0755 {} +
find "$build/settings" -type f -exec chmod 0644 {} +

"$build/gorca" --help > "$build/help.txt" 2>/dev/null \
    || die "cannot read gorca --help for man page and command reference"
date_str=$(date -u -d "@$epoch" +%Y-%m-%d)
python3 "$root/debian/gen-manpage.py" --help-file "$build/help.txt" \
    --version "$upperversion" --date "$date_str" --out "$build/man/gorca.1"

if [ -n "${GORCA_DEB_DOCS_DIR:-}" ]; then
    [ -d "$GORCA_DEB_DOCS_DIR/en" ] || die "GORCA_DEB_DOCS_DIR lacks en/: $GORCA_DEB_DOCS_DIR"
    cp -R -- "$GORCA_DEB_DOCS_DIR/." "$build/docs/"
elif [ -d "$root/docs/user-guide/html" ]; then
    cp -R -- "$root/docs/user-guide/html/." "$build/docs/"
else
    python3 "$root/debian/build-guide.py" --root "$root" --help-file "$build/help.txt" \
        --out "$build/docs" --version "$upperversion" --date "$date_str"
fi
if [ -d "$build/docs/ru" ]; then :; else
    mkdir -p "$build/docs/ru"
    python3 "$root/debian/build-guide.py" --root "$root" --help-file "$build/help.txt" \
        --out "$build/docs" --version "$upperversion" --date "$date_str" --ru-only
fi
[ -f "$build/docs/en/index.html" ] || die "gorca-doc staging lacks en/index.html"
[ -f "$build/docs/ru/index.html" ] || die "gorca-doc staging lacks ru/index.html"

python3 "$root/debian/build-notices.py" --root "$root" \
    --out "$build/THIRD-PARTY-LICENSES.html" --version "$upperversion" --date "$date_str"

# ---- archive keyring package input (no key material is committed) ---------

rm -f "$build/keyring-skipped"
if [ "${GORCA_DEB_WITHOUT_KEYRING:-0}" = 1 ]; then
    say "skipping gorca-archive-keyring (GORCA_DEB_WITHOUT_KEYRING=1; unsigned staging)"
    : > "$build/keyring-skipped"
else
    asc=${GORCA_DEB_KEYRING_ASC:-}
    gpgf=${GORCA_DEB_KEYRING_GPG:-}
    if [ -z "$asc" ] && [ -z "$gpgf" ]; then
        die "archive public key not configured: set GORCA_DEB_KEYRING_ASC (ASCII-armored public key) and/or GORCA_DEB_KEYRING_GPG, or GORCA_DEB_WITHOUT_KEYRING=1 for unsigned staging"
    fi
    if [ -n "$asc" ]; then
        [ -f "$asc" ] || die "GORCA_DEB_KEYRING_ASC is not a file: $asc"
        install -m 0644 -- "$asc" "$build/keyring/gorca-archive-keyring.asc"
    fi
    if [ -n "$gpgf" ]; then
        [ -f "$gpgf" ] || die "GORCA_DEB_KEYRING_GPG is not a file: $gpgf"
        install -m 0644 -- "$gpgf" "$build/keyring/gorca-archive-keyring.gpg"
    fi
    need_cmd gpg
    if [ -z "$gpgf" ]; then
        gpg --batch --yes --dearmor -o "$build/keyring/gorca-archive-keyring.gpg" \
            "$build/keyring/gorca-archive-keyring.asc" \
            || die "gpg --dearmor failed for the archive public key"
    fi
    if [ -z "$asc" ]; then
        gpg --batch --yes --no-default-keyring \
            --keyring "$build/keyring/gorca-archive-keyring.gpg" --export --armor \
            > "$build/keyring/gorca-archive-keyring.asc" \
            || die "gpg --export failed for the archive public key"
    fi
    [ -s "$build/keyring/gorca-archive-keyring.gpg" ] || die "empty archive keyring binary"
    [ -s "$build/keyring/gorca-archive-keyring.asc" ] || die "empty archive keyring ASCII file"
    gpg --batch --no-default-keyring --keyring "$build/keyring/gorca-archive-keyring.gpg" \
        --list-keys >/dev/null 2>&1 || die "archive keyring contains no usable public key"
fi

say "staged payload under debian/build"
