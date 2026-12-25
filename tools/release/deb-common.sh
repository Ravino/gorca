# Shared helpers for tools/release/build-debs.sh and build-source-package.sh.
# shellcheck shell=bash

deb_die() { echo "${DEB_TOOL_NAME:-deb-tool}: $*" >&2; exit 1; }
deb_say() { printf '== %s\n' "$*"; }

deb_abspath() {
    case "$1" in
        /*) realpath -m -- "$1" ;;
        *) realpath -m -- "$PWD/$1" ;;
    esac
}

# Map an upstream tag/version to the Debian upstream version (ADR-0012 section 2.1).
deb_map_upstream_version() {
    local v=$1 base rest
    v=${v#v}
    case "$v" in
        *"~"*) printf '%s\n' "$v"; return 0 ;;
        *-alpha.*) base=${v%-alpha.*}; rest=${v#*-alpha.}; printf '%s~alpha.%s\n' "$base" "$rest" ;;
        *-beta.*) base=${v%-beta.*}; rest=${v#*-beta.}; printf '%s~beta.%s\n' "$base" "$rest" ;;
        *-rc.*) base=${v%-rc.*}; rest=${v#*-rc.}; printf '%s~rc.%s\n' "$base" "$rest" ;;
        *) printf '%s\n' "$v" ;;
    esac
}

deb_cargo_version() {
    local root=$1
    awk '/^\[workspace\.package\]/{f=1;next} /^\[/{f=0} f && $1=="version"{gsub(/"/,"",$3); print $3; exit}' "$root/Cargo.toml"
}

deb_resolve_upstream_version() { # ROOT VERSION_OPT
    local root=$1 opt=${2:-} v tag
    local git_cmd=(git -c safe.directory="$root")
    if [ -n "$opt" ]; then
        v=$opt
    elif [ -n "${GORCA_VERSION:-}" ]; then
        v=$GORCA_VERSION
    elif [ -d "$root/.git" ] && tag=$("${git_cmd[@]}" -C "$root" describe --tags --exact-match 2>/dev/null); then
        v=$tag
    else
        v=$(deb_cargo_version "$root")
        if [ -z "$v" ] || [ "$v" = 0.0.0 ]; then
            v=0.0.0-dev
        fi
    fi
    v=${v#v}
    case "$v" in
        ''|*[!A-Za-z0-9._+~-]*) deb_die "invalid upstream version '$v'" ;;
    esac
    printf '%s\n' "$v"
}

deb_resolve_epoch() { # ROOT
    local root=$1 tag epoch
    local git_cmd=(git -c safe.directory="$root")
    if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
        printf '%s\n' "$SOURCE_DATE_EPOCH"
        return 0
    fi
    if [ -d "$root/.git" ]; then
        # Container CI checkouts can be owned by another uid; safe.directory keeps git
        # readable without weakening the source-tree checks.
        tag=$("${git_cmd[@]}" -C "$root" describe --tags --exact-match 2>/dev/null || true)
        if [ -n "$tag" ]; then
            epoch=$("${git_cmd[@]}" -C "$root" for-each-ref \
                --format='%(creatordate:unix)' "refs/tags/$tag" 2>/dev/null | head -n1 || true)
            if [ -n "$epoch" ]; then
                printf '%s\n' "$epoch"
                return 0
            fi
        fi
        epoch=$("${git_cmd[@]}" -C "$root" log -1 --format=%ct 2>/dev/null | head -n1 || true)
        if [ -n "$epoch" ]; then
            printf '%s\n' "$epoch"
            return 0
        fi
    fi
    if [ -f "$root/debian/changelog" ]; then
        epoch=$(dpkg-parsechangelog -l "$root/debian/changelog" -SDate 2>/dev/null || true)
        if [ -n "$epoch" ]; then
            epoch=$(date -u -d "$epoch" +%s 2>/dev/null || true)
            if [ -n "$epoch" ]; then
                printf '%s\n' "$epoch"
                return 0
            fi
        fi
    fi
    # Never hand an empty epoch to the build (a deterministic 1970-01-01 baseline).
    printf '0\n'
}

deb_write_changelog() { # DIR DEBVERSION EPOCH MESSAGE
    local dir=$1 debver=$2 epoch=$3 msg=$4 date_rfc old="$1/debian/changelog.old" new="$1/debian/changelog.new"
    date_rfc=$(LC_ALL=C date -u -d "@$epoch" -R)
    if [ -f "$dir/debian/changelog" ]; then cp -f -- "$dir/debian/changelog" "$old"; fi
    cat > "$new" <<EOF
gorca ($debver) trixie; urgency=medium

  * $msg

 -- Evgeniy Nekrasov <evgeniy@nekrasov.pw>  $date_rfc
EOF
    if [ -f "$old" ]; then
        # Keep older entries after the new top entry.
        awk 'BEGIN{seen=0} /^ -- /{if(seen==0){seen=1; next}} seen{print}' "$old" >> "$new" || true
        rm -f -- "$old"
    fi
    mv -f -- "$new" "$dir/debian/changelog"
}

# Copy a clean source tree from SRC to DST, excluding private/build/cache material.
deb_export_tree() { # SRC DST [KEEP_VENDORED]
    local src=$1 dst=$2 keep_vendored=${3:-0}
    mkdir -p "$dst"
    if [ -d "$src/.git" ]; then
        # In a git checkout export tracked files plus non-ignored untracked files (so a
        # release candidate with new packaging files can be tested before committing) while
        # excluding ignored build output, private local directories and caches.
        local listfile
        listfile=$(mktemp "${TMPDIR:-/tmp}/gorca-export.XXXXXX")
        (
            cd "$src"
            git -c safe.directory="$src" ls-files -z --cached --others --exclude-standard -- . \
                | while IFS= read -r -d '' f; do
                    case "$f" in
                        *.pyc|*.pyo|*.sock|.envrc|gorca.err|CLAUDE.md) continue ;;
                        .claude/*|.toolchain/*|.ci-cache/*|target/*|*/target/*) continue ;;
                        refs|refs/*|research|research/*|bench|bench/*|.config/*|.venv/*) continue ;;
                        plugins/dist/*|plugins/local.*/*|dist/*|*/dist/*|build-out/*) continue ;;
                        offline-dissertation/*|tests/web/spa/node_modules/*) continue ;;
                        tests/web/b6/virt/node_modules/*|*/node_modules/*|*/__pycache__/*) continue ;;
                        debian/build/*|debian/tmp/*|debian/files|debian/*.debhelper|debian/*.substvars) continue ;;
                        debian/gorca/*|debian/gorca-braille-helper/*|debian/gorca-webbridge/*) continue ;;
                        debian/gorca-settings/*|debian/gorca-doc/*|debian/gorca-archive-keyring/*) continue ;;
                    esac
                    if [ "$keep_vendored" -ne 1 ]; then
                        case "$f" in vendor/*|3rdparty/*) continue ;; esac
                    fi
                    [ -e "$src/$f" ] || [ -L "$src/$f" ] || continue
                    if [ -L "$src/$f" ]; then
                        case "$(readlink "$src/$f")" in
                            /*|../../*) continue ;;
                        esac
                    fi
                    printf '%s\0' "$f"
                done
        ) > "$listfile"
        tar -C "$src" --no-recursion --null -T "$listfile" --sort=name \
            --mtime="@${SOURCE_DATE_EPOCH:-0}" --owner=0 --group=0 --numeric-owner \
            -cf - | tar -C "$dst" -xf -
        rm -f -- "$listfile"
    else
        local excludes=(
            --exclude='./.git'
            --exclude='./.claude'
            --exclude='./CLAUDE.md'
            --exclude='./.toolchain'
            --exclude='./.ci-cache'
            --exclude='./target'
            --exclude='./plugins/telegram-web/target'
            --exclude='./crates/gorca-plugin-host/tests/guest/target'
            --exclude='./refs'
            --exclude='./research'
            --exclude='./bench'
            --exclude='./plugins/dist'
            --exclude='./plugins/local.*'
            --exclude='./dist'
            --exclude='./tests/web/spa/dist'
            --exclude='./build-out'
            --exclude='./.config'
            --exclude='./.envrc'
            --exclude='./gorca.err'
            --exclude='./.venv'
            --exclude='./offline-dissertation'
            --exclude='./debian/__pycache__'
            --exclude='./tools/release/__pycache__'
            --exclude='__pycache__'
            --exclude='*.pyc'
            --exclude='*.pyo'
            --exclude='*.sock'
            --exclude='./debian/build'
            --exclude='./debian/tmp'
            --exclude='./debian/files'
            --exclude='./debian/gorca'
            --exclude='./debian/gorca-braille-helper'
            --exclude='./debian/gorca-webbridge'
            --exclude='./debian/gorca-settings'
            --exclude='./debian/gorca-doc'
            --exclude='./debian/gorca-archive-keyring'
            --exclude='./debian/*.debhelper'
            --exclude='./debian/*.substvars'
            --exclude='./tests/web/spa/node_modules'
            --exclude='./tests/web/b6/virt/node_modules'
        )
        if [ "$keep_vendored" -ne 1 ]; then
            excludes+=(--exclude='./vendor' --exclude='./3rdparty')
        fi
        tar -C "$src" "${excludes[@]}" -cf - . | tar -C "$dst" -xf -
    fi
}

# Remove a binary package stanza from debian/control in a build copy. Used for unsigned staging
# where gorca-archive-keyring is deliberately not built (dpkg-genbuildinfo expects every
# package listed in debian/control to have a .deb).
deb_control_drop_package() { # CONTROL_FILE PACKAGE
    local control=$1 pkg=$2
    python3 - "$control" "$pkg" <<'PY'
import re, sys
from pathlib import Path

path = Path(sys.argv[1])
pkg = sys.argv[2]
blocks = path.read_text(encoding="utf-8").split("\n\n")
kept = [b for b in blocks if not re.search(rf"^Package: {re.escape(pkg)}\s*$", b, re.M)]
if len(kept) == len(blocks):
    raise SystemExit(f"package stanza not found: {pkg}")
path.write_text("\n\n".join(kept).rstrip() + "\n", encoding="utf-8")
PY
}
