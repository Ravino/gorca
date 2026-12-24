#!/usr/bin/env bash
# Build the self-contained Debian source package (ADR-0012 section 2.5):
#   gorca_<upstream>-<rev>.dsc
#   gorca_<upstream>.orig.tar.xz      (public tree + vendored Cargo crates + libxkbcommon tarball)
#   gorca_<upstream>-<rev>.debian.tar.xz
#
# The orig tarball has no .claude/, bench/, refs/, research/, private add-ons, build output or
# key material (the input tree should be a clean public tag checkout; tools/release/
# build-source-package.sh is called from CI's debian-source job on the tag).
# No network is needed for the build of the package itself; generating the source package
# vendors Cargo crates from the local Cargo cache or registry and fetches the pinned
# libxkbcommon 1.7.0 tarball only if it is not supplied/cached.
#
# Usage:
#   tools/release/build-source-package.sh [options]
# Options:
#   --out DIR               output dir (default: <repo>/dist/source)
#   --source-dir DIR        clean source tree (default: repository root)
#   --version VERSION       upstream version/tag (default: exact tag / Cargo version)
#   --revision N            Debian revision (default: 1)
#   --xkbcommon-tarball F   pinned libxkbcommon 1.7.0 source tarball to embed
#   -h, --help
#
# Environment: GORCA_VENDOR_OFFLINE=true|false (legacy 1|0 accepted; default false) sets
# Cargo CARGO_NET_OFFLINE for the vendoring step.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$script_dir/../.." && pwd)
DEB_TOOL_NAME=build-source-package
# shellcheck source=tools/release/deb-common.sh
. "$script_dir/deb-common.sh"

out="$root/dist/source"
source_dir="$root"
version_opt=""
revision=1
xkb_tarball_opt=""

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
        --xkbcommon-tarball) shift; [ $# -gt 0 ] || deb_die "--xkbcommon-tarball needs FILE"; xkb_tarball_opt=$1 ;;
        --xkbcommon-tarball=*) xkb_tarball_opt=${1#*=} ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) deb_die "unknown argument: $1" ;;
    esac
    shift
done

for cmd in tar gzip xz dpkg-source dpkg-parsechangelog dpkg-gencontrol sha256sum cargo git; do
    command -v "$cmd" >/dev/null 2>&1 || deb_die "missing required command: $cmd"
done
source_dir=$(deb_abspath "$source_dir")
[ -d "$source_dir" ] || deb_die "source dir not found: $source_dir"
out=$(deb_abspath "$out")
mkdir -p "$out"

upstream=$(deb_resolve_upstream_version "$source_dir" "$version_opt")
debupstream=$(deb_map_upstream_version "$upstream")
debver=${debupstream}-${revision}
epoch=$(deb_resolve_epoch "$source_dir")
case "$epoch" in ''|*[!0-9]*) deb_die "invalid SOURCE_DATE_EPOCH '$epoch'" ;; esac
case "$revision" in ''|*[!0-9]*) deb_die "invalid revision '$revision'" ;; esac
vendor_offline=$(printf '%s' "${GORCA_VENDOR_OFFLINE:-false}" | tr '[:upper:]' '[:lower:]')
case "$vendor_offline" in
    1|true) vendor_offline=true ;;
    0|false) vendor_offline=false ;;
    *) deb_die "GORCA_VENDOR_OFFLINE must be true or false (1 or 0 accepted)" ;;
esac
commit_short=$(git -c safe.directory="$source_dir" -C "$source_dir" rev-parse --short HEAD 2>/dev/null || echo unknown)
export SOURCE_DATE_EPOCH="$epoch" TZ=UTC LC_ALL=C PYTHONDONTWRITEBYTECODE=1

work=$(mktemp -d "${TMPDIR:-/tmp}/gorca-source.XXXXXX")
cleanup() { rm -rf -- "$work"; }
trap cleanup EXIT
stage="$work/gorca-$debupstream"

deb_say "source package $debver (upstream $upstream, epoch $epoch)"
debian_export_tree() {
    deb_export_tree "$source_dir" "$stage"
    deb_write_changelog "$stage" "$debver" "$epoch" "Release $debver (git ${commit_short})."
}
debian_export_tree

# Use the project-local Cargo cache when building the vendor tree; the build machine may also
# have its own rustup/cargo. Never modify the source checkout.
if [ -f "$root/env.sh" ] && [ -x "$root/.toolchain/cargo/bin/cargo" ]; then
    # shellcheck disable=SC1091
    . "$root/env.sh"
fi

if [ -e "$stage/vendor" ]; then
    deb_die "staged tree unexpectedly contains vendor/"
fi
deb_say "vendoring Cargo crates (workspace + plugins/telegram-web)"
cp -f -- "$stage/Cargo.lock" "$work/Cargo.lock.before"
cp -f -- "$stage/plugins/telegram-web/Cargo.lock" "$work/plugin-Cargo.lock.before"
(
    cd "$stage"
    CARGO_NET_OFFLINE="$vendor_offline" \
        cargo vendor --locked --sync plugins/telegram-web/Cargo.toml vendor \
        > "$work/vendor.log" 2>&1
) || { tail -n 40 "$work/vendor.log" >&2 || true; deb_die "cargo vendor failed (see log above)"; }
if ! cmp -s "$work/Cargo.lock.before" "$stage/Cargo.lock"; then
    deb_die "cargo vendor changed Cargo.lock"
fi
if ! cmp -s "$work/plugin-Cargo.lock.before" "$stage/plugins/telegram-web/Cargo.lock"; then
    deb_die "cargo vendor changed plugins/telegram-web/Cargo.lock"
fi
[ -d "$stage/vendor" ] || deb_die "cargo vendor did not create vendor/"

# Upstream crates can ship agent/tooling dotfiles (for example tar's .claude/CLAUDE.md).
# Drop such files from the vendored tree and update the crate's file checksum list so Cargo
# still accepts the vendored source; package metadata is unchanged.
pruned=$(python3 - "$stage/vendor" <<'PY'
import json, sys
from pathlib import Path

root = Path(sys.argv[1])
removed = 0
for crate in root.iterdir():
    if not crate.is_dir():
        continue
    checksum = crate / ".cargo-checksum.json"
    if not checksum.is_file():
        continue
    data = json.loads(checksum.read_text(encoding="utf-8"))
    files = data.get("files", {})
    changed = False
    for rel in list(files):
        parts = Path(rel).parts
        if ".claude" in parts or Path(rel).name == "CLAUDE.md":
            (crate / rel).unlink(missing_ok=True)
            del files[rel]
            changed = True
            removed += 1
    for d in list(crate.rglob(".claude")):
        if d.is_dir():
            for path in sorted(d.rglob("*"), reverse=True):
                if path.is_file() or path.is_symlink():
                    path.unlink()
                elif path.is_dir():
                    path.rmdir()
            if d.exists():
                d.rmdir()
    if changed:
        checksum.write_text(json.dumps(data, separators=(",", ":"), sort_keys=True), encoding="utf-8")
print(removed)
PY
)
[ -n "$pruned" ] || deb_die "failed to prune vendored tooling files"
if [ "$pruned" -gt 0 ]; then
    deb_say "removed $pruned vendored agent/tooling file(s) (.claude/CLAUDE.md)"
fi

# Configure offline source replacement for the workspace and the nested plugin crate.
cat >> "$stage/.cargo/config.toml" <<'EOF'

# Debian source package: offline vendored Cargo sources (debian/README.source).
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF
mkdir -p "$stage/plugins/telegram-web/.cargo"
cat > "$stage/plugins/telegram-web/.cargo/config.toml" <<'EOF'
# The plugin crate is outside the workspace; resolve crates.io from the top-level vendor tree.
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "../../vendor"
EOF

# Pinned libxkbcommon 1.7.0 source tarball for the static musl daemon (no network in builds).
xkb_version=1.7.0
xkb_sha256=20d5e40dabd927f7a7f4342bebb1e8c7a59241283c978b800ae3bf60394eabc4
xkb_url="https://codeload.github.com/xkbcommon/libxkbcommon/tar.gz/refs/tags/xkbcommon-$xkb_version"
xkb_tarball=$xkb_tarball_opt
if [ -z "$xkb_tarball" ] && [ -n "${GORCA_XKBCOMMON_TARBALL:-}" ]; then
    xkb_tarball=$GORCA_XKBCOMMON_TARBALL
fi
if [ -z "$xkb_tarball" ] && [ -f "$root/target/portable-xkbcommon/xkbcommon-$xkb_version.tar.gz" ]; then
    xkb_tarball="$root/target/portable-xkbcommon/xkbcommon-$xkb_version.tar.gz"
fi
if [ -z "$xkb_tarball" ] && [ -f "$root/.ci-cache/target/portable-xkbcommon/xkbcommon-$xkb_version.tar.gz" ]; then
    xkb_tarball="$root/.ci-cache/target/portable-xkbcommon/xkbcommon-$xkb_version.tar.gz"
fi
if [ -z "$xkb_tarball" ]; then
    xkb_tarball="$work/xkbcommon-$xkb_version.tar.gz"
    deb_say "downloading libxkbcommon $xkb_version source tarball (pinned sha256)"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --connect-timeout 20 --max-time 180 -o "$xkb_tarball" "$xkb_url" \
            || deb_die "failed to download $xkb_url"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$xkb_tarball" "$xkb_url" || deb_die "failed to download $xkb_url"
    else
        deb_die "no cached xkbcommon tarball and neither curl nor wget is available"
    fi
fi
[ -f "$xkb_tarball" ] || deb_die "xkbcommon tarball not found: $xkb_tarball"
actual_sha=$(sha256sum -- "$xkb_tarball" | awk '{print $1}')
[ "$actual_sha" = "$xkb_sha256" ] \
    || deb_die "xkbcommon tarball sha256 mismatch: got $actual_sha, expected $xkb_sha256"
mkdir -p "$stage/3rdparty"
install -m 0644 -- "$xkb_tarball" "$stage/3rdparty/xkbcommon-$xkb_version.tar.gz"

# Deterministic orig tarball: upstream tree plus vendor/ + 3rdparty, without debian/.
orig="$work/gorca_${debupstream}.orig.tar.xz"
tar -C "$work" --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
    --exclude="gorca-$debupstream/debian" -cf - "gorca-$debupstream" \
    | xz -T1 -6 -c > "$orig" \
    || deb_die "failed to create $orig"

# dpkg-source builds the .debian.tar.xz and .dsc against the existing orig tarball.
( cd "$work" && dpkg-source -b "$stage" > "$work/dpkg-source.log" 2>&1 ) \
    || { tail -n 60 "$work/dpkg-source.log" >&2 || true; deb_die "dpkg-source -b failed"; }

dsc="$work/gorca_${debver}.dsc"
[ -f "$dsc" ] || deb_die "dpkg-source did not produce $dsc"
[ -f "$work/gorca_${debver}.debian.tar.xz" ] || deb_die "dpkg-source did not produce debian tar"

rm -f "$out"/gorca_*.dsc "$out"/gorca_*.orig.tar.xz "$out"/gorca_*.debian.tar.xz
cp -f -- "$dsc" "$work/gorca_${debver}.debian.tar.xz" "$orig" "$out/"
( cd "$out" && find . -maxdepth 1 -type f \( -name 'gorca_*.dsc' -o -name 'gorca_*.orig.tar.xz' \
    -o -name 'gorca_*.debian.tar.xz' \) -printf '%f\n' | LC_ALL=C sort | xargs -r sha256sum > SHA256SUMS )
( cd "$out" && sha256sum -c SHA256SUMS >/dev/null )
deb_say "source artifacts in $out:"
( cd "$out" && ls -1 gorca_*.dsc gorca_*.orig.tar.xz gorca_*.debian.tar.xz )
deb_say "sizes: orig=$(stat -c %s "$out/gorca_${debupstream}.orig.tar.xz") debian=$(stat -c %s "$out/gorca_${debver}.debian.tar.xz")"
