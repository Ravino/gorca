#!/usr/bin/env bash
# Dry-run pre-publish hygiene audit for gorca.
#
# Checks the working tree, git history and refs (or a staged release bundle) for obvious
# leaks and release blockers: agent/private directories, personal paths and the old login,
# private local-only add-on references, secret/key shapes, AI attribution in commit messages,
# missing licence files, missing .gitignore coverage, missing symbol-table provenance, the
# public-export script and the xtask dependency/environment/secret/strings rules.
#
# It is strictly read-only for the repository: it never rewrites history, edits files, deletes
# anything or pushes anything. In bundle mode it only reads the directory; in repo mode the
# optional xtask rule run may build into the cargo target directory (ignored by git).
#
# Usage:
#   tools/release/pre-publish-audit.sh [options]
# Options:
#   --repo DIR      repository to audit (default: repository containing this script)
#   --bundle DIR    audit a staged/extracted bundle directory instead of a git repository
#   --no-history    skip all-history scans (faster; tip tree and metadata are still checked)
#   --no-gates      do not run `cargo xtask deps` (the code rules)
#   --strict        treat warnings as failures too
#   --quiet         print only FAIL/WARN lines and the summary (used by build-bundle.sh)
#   -h, --help
#
# Exit status: 0 clean (or warnings only without --strict), 1 findings, 2 usage/error.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root_default=$(cd "$script_dir/../.." && pwd)
orig_pwd=$PWD

die() {
    echo "pre-publish-audit: $*" >&2
    exit 2
}

usage() {
    sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'
}

abspath() {
    case "$1" in
        /*) realpath -m -- "$1" ;;
        *) realpath -m -- "$orig_pwd/$1" ;;
    esac
}

repo=""
bundle=""
do_history=1
run_gates=1
strict=0
quiet=0

while [ $# -gt 0 ]; do
    case "$1" in
        --repo) shift; [ $# -gt 0 ] || die "--repo needs DIR"; repo=$(abspath "$1") ;;
        --repo=*) repo=$(abspath "${1#*=}") ;;
        --bundle) shift; [ $# -gt 0 ] || die "--bundle needs DIR"; bundle=$(abspath "$1") ;;
        --bundle=*) bundle=$(abspath "${1#*=}") ;;
        --no-history) do_history=0 ;;
        --no-gates) run_gates=0 ;;
        --strict) strict=1 ;;
        --quiet) quiet=1 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
    shift
done

for cmd in realpath grep sed sort uniq head wc tr cut find sha256sum python3; do
    command -v "$cmd" >/dev/null 2>&1 || die "missing required command: $cmd"
done

# Strings this audit hunts for are assembled from parts so this file does not itself embed
# the literal personal paths, login, old e-mail address or private add-on name.
personal_login="evge""niy"
old_mail_local="evge""niynekrasov"
old_mail_domain="tuta""mail.com"
private_fragment="chat""zone"

login_re="${personal_login}\\.nekrasov|${personal_login}[^@.]"
old_mail_re="${old_mail_local}@${old_mail_domain}"
host_re="/www/""a11y"
tmp_claude_re="/tmp/""claude-[0-9]"
home_re='/home/[a-z][a-z0-9_]*\.[a-z]'
personal_re="${login_re}|${host_re}|${home_re}|${tmp_claude_re}|${old_mail_re}"
secret_re='-----BEGIN ([A-Z0-9 ]+ )?PRIVATE KEY-----|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|glpat-[A-Za-z0-9_-]{10,}|glrt-[A-Za-z0-9_-]{10,}|gldt-[A-Za-z0-9_-]{10,}|glcbt-[A-Za-z0-9_-]{10,}|glsoat-[A-Za-z0-9_-]{10,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{35}|sk-[A-Za-z0-9]{32,}'
ai_msg_re='^co-authored-by|generated with|claude code|anthropic|deepseek'
soft_secret_re="(password|passwd|secret|api[_-]?key|token)[A-Za-z_]*[[:space:]]*[:=][[:space:]]*[\"'][A-Za-z0-9+/_&-]{12,}[\"']"
private_re="${private_fragment}"

fails=0
warns=0
passes=0

print_detail() {
    local detail=${1:-}
    if [ -n "$detail" ]; then
        printf '%s\n' "$detail" | sed '/^$/d' | awk 'NR<=12' | sed 's/^/      /'
    fi
}

pass() {
    passes=$((passes + 1))
    [ "$quiet" -eq 1 ] || printf 'PASS  %s\n' "$1"
}

fail() { # NAME COUNT [DETAIL]
    local name=$1 count=$2 detail=${3:-}
    if [ "$count" -eq 0 ]; then
        pass "$name"
    else
        fails=$((fails + 1))
        printf 'FAIL  %s (%s)\n' "$name" "$count"
        print_detail "$detail"
    fi
}

warn() { # NAME COUNT [DETAIL]
    local name=$1 count=$2 detail=${3:-}
    if [ "$count" -gt 0 ]; then
        warns=$((warns + 1))
        printf 'WARN  %s (%s)\n' "$name" "$count"
        print_detail "$detail"
    fi
}

skip() {
    [ "$quiet" -eq 1 ] || printf 'SKIP  %s\n' "$1"
}

count_lines() {
    sed '/^$/d' | wc -l | tr -d ' '
}

# ---------------------------------------------------------------------------------------------
# Bundle mode: static audit of a staged or extracted release bundle.
audit_bundle() {
    local dir=$1
    [ -d "$dir" ] || die "bundle directory not found: $dir"
    echo "== bundle audit: $dir"

    local bad="" e rel comp n links specials
    local -a comps
    while IFS= read -r -d '' e; do
        rel=${e#"$dir"/}
        case "$rel" in
            plugins/dist/local.*)
                bad="${bad}${rel}"$'\n'
                continue
                ;;
        esac
        IFS='/' read -r -a comps <<<"$rel"
        for comp in "${comps[@]}"; do
            case "$comp" in
                .claude|.toolchain|.envrc|.config|gorca.err|.git|.git-credentials|.netrc|__pycache__|*.pyc|*.pyo|*.pem|*.key|*.p12|*.pfx|*.kdbx|id_rsa*|id_dsa*|id_ed25519*|*"$private_fragment"*)
                    bad="${bad}${rel}"$'\n'
                    break
                    ;;
            esac
        done
    done < <(find "$dir" -mindepth 1 -print0)
    n=$(printf '%s' "$bad" | count_lines)
    fail "bundle: no forbidden/private paths" "$n" "$bad"

    links=$(find "$dir" -type l -print 2>/dev/null | awk 'NR<=12' || true)
    fail "bundle: no symlinks" "$(printf '%s' "$links" | count_lines)" "$links"
    specials=$(find "$dir" ! -type f ! -type d ! -type l -print 2>/dev/null | awk 'NR<=12' || true)
    fail "bundle: regular files/directories only" "$(printf '%s' "$specials" | count_lines)" "$specials"

    # Host-glibc braille helper sidecar: the static-musl gorca cannot dlopen glibc
    # libbrlapi/liblouis, so the bundle must carry a dynamic glibc helper at the path the
    # daemon resolves (bin/../libexec/gorca/gorca-braille-helper).
    local helper glibc_ok=0
    helper="$dir/libexec/gorca/gorca-braille-helper"
    if [ ! -f "$helper" ]; then
        fail "bundle: braille helper sidecar present and executable" 1 "missing libexec/gorca/gorca-braille-helper"
    elif [ ! -x "$helper" ]; then
        fail "bundle: braille helper sidecar present and executable" 1 "not executable: libexec/gorca/gorca-braille-helper"
    else
        fail "bundle: braille helper sidecar present and executable" 0
        if command -v readelf >/dev/null 2>&1; then
            if readelf -l "$helper" 2>/dev/null | grep -q 'INTERP' \
                && readelf -d "$helper" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6'; then
                glibc_ok=1
            fi
        elif command -v ldd >/dev/null 2>&1; then
            case "$(ldd "$helper" 2>&1 || true)" in
                *'libc.so.6'*) glibc_ok=1 ;;
            esac
        fi
        if [ "$glibc_ok" -eq 1 ]; then
            fail "bundle: braille helper is a host-glibc dynamic ELF (not static musl)" 0
        else
            fail "bundle: braille helper is a host-glibc dynamic ELF (not static musl)" 1 "libexec/gorca/gorca-braille-helper"
        fi
    fi

    # Web Bridge native host and first-party gorca-web WebExtension (ADR-0040 W-2): the static
    # host and both browser asset trees must ship, with no per-user manifests in the bundle.
    local wb wb_static=0 wb_upx=0 ext bad_ext="" browser file
    wb="$dir/libexec/gorca/gorca-webbridge"
    if [ ! -f "$wb" ] || [ ! -x "$wb" ]; then
        fail "bundle: Web Bridge native host present and executable" 1 "missing/not executable libexec/gorca/gorca-webbridge"
    else
        fail "bundle: Web Bridge native host present and executable" 0
        if command -v readelf >/dev/null 2>&1; then
            if ! readelf -l "$wb" 2>/dev/null | grep -q 'INTERP' \
                && ! readelf -d "$wb" 2>/dev/null | grep -q 'NEEDED'; then
                wb_static=1
            fi
        elif command -v ldd >/dev/null 2>&1; then
            case "$(ldd "$wb" 2>&1 || true)" in
                *'not a dynamic executable'*|*'statically linked'*) wb_static=1 ;;
            esac
        fi
        if [ "$wb_static" -eq 1 ]; then
            fail "bundle: Web Bridge host is a static ELF (no PT_INTERP/NEEDED)" 0
        else
            fail "bundle: Web Bridge host is a static ELF (no PT_INTERP/NEEDED)" 1 "libexec/gorca/gorca-webbridge"
        fi
        if command -v upx >/dev/null 2>&1 && upx -t "$wb" >/dev/null 2>&1; then wb_upx=1; fi
        fail "bundle: Web Bridge host is not UPX-packed" "$wb_upx" "libexec/gorca/gorca-webbridge"
    fi
    ext="$dir/share/gorca/webbridge"
    for browser in chromium firefox; do
        for file in manifest.json background.js content.js; do
            [ -s "$ext/$browser/$file" ] || bad_ext="${bad_ext}share/gorca/webbridge/$browser/$file"$'\n'
        done
    done
    fail "bundle: gorca-web extension assets for chromium and firefox present" \
        "$(printf '%s' "$bad_ext" | count_lines)" "$bad_ext"
    if [ -z "$bad_ext" ] && python3 -I - "$ext" <<'PY'
import json, os, sys
root = sys.argv[1]
assert sorted(os.listdir(root)) == ["chromium", "firefox"], os.listdir(root)
for browser in ("chromium", "firefox"):
    bdir = os.path.join(root, browser)
    assert sorted(os.listdir(bdir)) == ["background.js", "content.js", "manifest.json"], os.listdir(bdir)
    with open(os.path.join(bdir, "manifest.json"), encoding="utf-8") as fh:
        m = json.load(fh)
    assert m.get("manifest_version") == 3, browser
    assert m.get("name") == "gorca-web" and m.get("version"), browser
    if browser == "chromium":
        assert m.get("key") and m.get("background", {}).get("service_worker"), browser
    else:
        assert m.get("browser_specific_settings", {}).get("gecko", {}).get("id") == "gorca-web@gorca.local", browser
        assert m.get("background", {}).get("scripts"), browser
PY
    then
        fail "bundle: gorca-web extension manifests valid (MV3 chromium + firefox)" 0
    else
        fail "bundle: gorca-web extension manifests valid (MV3 chromium + firefox)" 1 "share/gorca/webbridge"
    fi

    audit_bundle_content "$dir" "bundle"
    audit_sha_file "$dir"

    printf '\n== summary (bundle)\nFAIL checks: %d   WARN checks: %d   PASS checks: %d\n' "$fails" "$warns" "$passes"
    if [ "$fails" -gt 0 ] || { [ "$strict" -eq 1 ] && [ "$warns" -gt 0 ]; }; then
        echo "RESULT: FAIL (read-only audit; nothing was modified or pushed)"
        exit 1
    fi
    echo "RESULT: PASS (read-only audit; nothing was modified or pushed)"
    exit 0
}

audit_bundle_content() { # DIR LABEL
    local dir=$1 label=$2
    local files hits count detail
    files=$(mktemp "${TMPDIR:-/tmp}/gorca-audit-files.XXXXXX")
    find "$dir" -type f -print0 > "$files"
    scan_bundle() { # PATTERN
        xargs -0 -r grep -IlE -- "$1" < "$files" 2>/dev/null || true
    }
    hits=$(scan_bundle "$personal_re")
    count=$(printf '%s\n' "$hits" | count_lines)
    fail "$label: no personal paths/login/old e-mail" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    hits=$(scan_bundle "$private_fragment")
    count=$(printf '%s\n' "$hits" | count_lines)
    fail "$label: no private local add-on references" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    hits=$(scan_bundle "$secret_re")
    count=$(printf '%s\n' "$hits" | count_lines)
    fail "$label: no secret/key shapes" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    hits=$(scan_bundle '\.claude')
    count=$(printf '%s\n' "$hits" | count_lines)
    fail "$label: no agent directory references" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    hits=$(scan_bundle "$ai_msg_re")
    count=$(printf '%s\n' "$hits" | count_lines)
    fail "$label: no AI attribution text" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    hits=$(scan_bundle "$soft_secret_re")
    count=$(printf '%s\n' "$hits" | count_lines)
    warn "$label: password-like literals (review by hand)" "$count" "$(printf '%s\n' "$hits" | sed "s|^$dir/||" | awk 'NR<=12')"
    rm -f "$files"
}

audit_sha_file() { # DIR
    local dir=$1
    if [ -f "$dir/SHA256SUMS" ]; then
        if (cd "$dir" && sha256sum --quiet -c SHA256SUMS >/dev/null 2>&1); then
            fail "bundle: SHA256SUMS verifies" 0
        else
            fail "bundle: SHA256SUMS verifies" 1 "sha256sum -c SHA256SUMS failed in $dir"
        fi
    else
        warn "bundle: SHA256SUMS present" 1 "no SHA256SUMS file in $dir"
    fi
}

if [ -n "$bundle" ]; then
    [ -z "$repo" ] || die "--repo and --bundle cannot be combined"
    audit_bundle "$bundle"
fi

# ---------------------------------------------------------------------------------------------
# Repository mode
if [ -z "$repo" ]; then
    repo=$root_default
fi
[ -d "$repo" ] || die "repository directory not found: $repo"
command -v git >/dev/null 2>&1 || die "git is required for repository mode"
git -C "$repo" rev-parse --is-inside-work-tree >/dev/null 2>&1 \
    || die "not a git work tree: $repo"
repo=$(cd "$repo" && pwd)
echo "== pre-publish audit: $repo"

# Public identity to verify against; read from public-export.sh so it stays in one place and
# this script embeds no address literal.
pe_script="$repo/tools/release/public-export.sh"
expected_name=$(sed -n 's/^NEW_IDENTITY_NAME="\(.*\)"$/\1/p' "$pe_script" 2>/dev/null | head -n1 || true)
expected_email=$(sed -n 's/^NEW_EMAIL="\(.*\)"$/\1/p' "$pe_script" 2>/dev/null | head -n1 || true)
expected_identity="${expected_name} <${expected_email}>"

scan_tree_files() { # ERE; working-tree files (tracked + untracked, not ignored)
    ( cd "$repo" && git ls-files -z --cached --others --exclude-standard \
        | xargs -0 -r grep -IlE -- "$1" 2>/dev/null || true )
}

filter_paths() { # stdin paths; $1 = ERE of paths to exclude (relative)
    local exclude_re=$1
    sed "s|^$repo/||" | grep -vE -- "$exclude_re" || true
}

# ---- 1. tracked/untracked local-only files ------------------------------------------------
tracked_private=$(git -C "$repo" ls-files \
    | grep -E '^(\.claude/|CLAUDE\.md$|\.toolchain($|/)|\.envrc$|\.config/|gorca\.err$|refs/|bench/|research/|target/|dist/|build-out/|plugins/dist/)' || true)
fail "tree: no private/build paths tracked" "$(printf '%s\n' "$tracked_private" | count_lines)" "$(printf '%s\n' "$tracked_private" | awk 'NR<=12')"

tracked_secret_names=$(git -C "$repo" ls-files \
    | grep -E '(^|/)(\.env(\.[^/]*)?|id_[dr]sa[^/]*|id_ed25519[^/]*|\.git-credentials|\.netrc|credentials\.json)$|\.(pem|key|p12|pfx|kdbx|jks)$' || true)
fail "tree: no key/credential-like filenames tracked" "$(printf '%s\n' "$tracked_secret_names" | count_lines)" "$(printf '%s\n' "$tracked_secret_names" | awk 'NR<=12')"

untracked_private=$(git -C "$repo" ls-files --others --exclude-standard \
    | grep -E '^(\.claude/|CLAUDE\.md$|\.envrc$|\.config/|gorca\.err$)|'"$private_fragment" || true)
fail "tree: no unignored local-only files (would be added by git add .)" "$(printf '%s\n' "$untracked_private" | count_lines)" "$(printf '%s\n' "$untracked_private" | awk 'NR<=12')"

# ---- 2. .gitignore coverage ----------------------------------------------------------------
missing_ignore=""
for p in bench/x refs/x research/x gorca.err .toolchain/x target/x plugins/dist/x dist/x build-out/x .envrc .config/deepseek/x; do
    if ! git -C "$repo" check-ignore -q --no-index -- "$p" 2>/dev/null; then
        missing_ignore="${missing_ignore}${p}"$'\n'
    fi
done
fail "tree: .gitignore covers bench/refs/research/gorca.err and local outputs" \
    "$(printf '%s' "$missing_ignore" | count_lines)" "$missing_ignore"

# ---- 3. personal paths/login/old e-mail in the tree ----------------------------------------
tree_personal=$(scan_tree_files "$personal_re" | filter_paths '^(\.claude/.*|docs/decisions\.md|docs/reports/public-push-prep\.md|CONTRIBUTING\.md|tools/release/.*)$')
fail "tree: no personal login, host paths or old e-mail outside allowlisted history notes" \
    "$(printf '%s\n' "$tree_personal" | count_lines)" "$(printf '%s\n' "$tree_personal" | awk 'NR<=12')"

# ---- 4. private local-only add-on references -----------------------------------------------
tree_private_paths=$(git -C "$repo" ls-files --cached --others --exclude-standard \
    | grep -Ei "(^|/)[^/]*${private_fragment}[^/]*|(^|/)plugins/dist/local\." || true)
tree_private_content=$(scan_tree_files "$private_re" | filter_paths '^tools/release/.*$')
private_all=$(printf '%s\n%s\n' "$tree_private_paths" "$tree_private_content" | sed '/^$/d' | sort -u)
fail "tree: no private/local-only add-on names or paths" \
    "$(printf '%s\n' "$private_all" | count_lines)" "$(printf '%s\n' "$private_all" | awk 'NR<=12')"

# ---- 5. secret/key shapes ------------------------------------------------------------------
tree_secrets=$(scan_tree_files "$secret_re" | filter_paths '^(tools/release/.*|crates/gorca-core/src/browse/copy\.rs|crates/gorca-diag/src/redact\.rs|crates/gorca-graph/src/privacy\.rs|extensions/ext-gnome-shell/src/notifications\.rs|xtask/strings\.allow|docs/reports/.*)$')
fail "tree: no private keys or token shapes" \
    "$(printf '%s\n' "$tree_secrets" | count_lines)" "$(printf '%s\n' "$tree_secrets" | awk 'NR<=12')"

soft_hits=$(scan_tree_files "$soft_secret_re" | filter_paths '^(docs/|bench/|tools/release/.*)')
warn "tree: password-like literals (review by hand; redaction fixtures are expected)" \
    "$(printf '%s\n' "$soft_hits" | count_lines)" "$(printf '%s\n' "$soft_hits" | awk 'NR<=12')"

# ---- 6. agent-directory references in the public tree (review; WARN) -----------------------
claude_refs=$(scan_tree_files '\.claude' | filter_paths '^(tools/release/.*|docs/release/.*|docs/decisions\.md|docs/reports/public-push-prep\.md|\.gitignore)$' | filter_paths '^\.claude/')
warn "tree: text references to the agent directory (review before publishing)" \
    "$(printf '%s\n' "$claude_refs" | count_lines)" "$(printf '%s\n' "$claude_refs" | awk 'NR<=12')"

# ---- 7. licence and provenance files -------------------------------------------------------
missing_files=""
for f in LICENSE LICENSE-APACHE LICENSE-EXCEPTION LICENSE-MIT CONTRIBUTING.md README.md README.ru.md CHANGELOG.md THIRD-PARTY.md; do
    if [ ! -s "$repo/$f" ]; then
        missing_files="${missing_files}${f}"$'\n'
    fi
done
fail "tree: licence, readme and changelog files present" \
    "$(printf '%s' "$missing_files" | count_lines)" "$missing_files"

license_exception_draft=$(grep -c 'DRAFT\|not been reviewed' "$repo/LICENSE-EXCEPTION" 2>/dev/null || true)
warn "legal: LICENSE-EXCEPTION still marked draft (owner/legal review before release)" "$license_exception_draft" "$repo/LICENSE-EXCEPTION"

symbol_issues=""
for f in crates/gorca-speech/data/symbols-en.dic crates/gorca-speech/data/symbols-ru.dic; do
    if [ ! -s "$repo/$f" ]; then
        symbol_issues="${symbol_issues}${f}: missing"$'\n'
    elif ! head -n 8 "$repo/$f" | grep -q 'NVDA\|nvda'; then
        symbol_issues="${symbol_issues}${f}: no NVDA provenance header"$'\n'
    elif ! head -n 8 "$repo/$f" | grep -q 'THIRD-PARTY'; then
        symbol_issues="${symbol_issues}${f}: no THIRD-PARTY.md reference"$'\n'
    fi
done
if ! grep -q 'symbols-en.dic\|symbols-ru.dic' "$repo/THIRD-PARTY.md" 2>/dev/null; then
    symbol_issues="${symbol_issues}THIRD-PARTY.md: no symbol table entry"$'\n'
fi
for f in tools/gen-cue-sounds.py tools/gen-sem-codes.py crates/gorca-ext-api/codes.snapshot; do
    [ -s "$repo/$f" ] || symbol_issues="${symbol_issues}${f}: missing"$'\n'
done
if [ -s "$repo/packaging/sounds/default/README.md" ] \
    && ! grep -q 'CC0-1.0' "$repo/packaging/sounds/default/README.md"; then
    symbol_issues="${symbol_issues}packaging/sounds/default/README.md: no CC0 licence line"$'\n'
fi
if [ -s "$repo/crates/gorca-ext-api/src/codes.rs" ] \
    && ! grep -q 'gen-sem-codes.py' "$repo/crates/gorca-ext-api/src/codes.rs"; then
    symbol_issues="${symbol_issues}crates/gorca-ext-api/src/codes.rs: no generator provenance"$'\n'
fi
fail "provenance: symbol tables, generated tables and cue sounds documented" \
    "$(printf '%s' "$symbol_issues" | count_lines)" "$symbol_issues"

# ---- 8. public-export.sh and xtask rules ---------------------------------------------------
export_issues=""
pe="$repo/tools/release/public-export.sh"
if [ ! -x "$pe" ]; then
    export_issues="${export_issues}public-export.sh missing or not executable"$'\n'
else
    bash -n "$pe" 2>/dev/null || export_issues="${export_issues}public-export.sh has a syntax error"$'\n'
    for needle in 'filter-repo' '--mailmap' '--replace-text' '.claude' 'CLAUDE.md' '.toolchain' 'gorca.err' 'PRIVATE KEY' 'co-authored-by' 'no remotes'; do
        grep -Fq -- "$needle" "$pe" || export_issues="${export_issues}public-export.sh lacks check/step: $needle"$'\n'
    done
fi
fail "tooling: public-export.sh present with path/identity/secret/attribution checks" \
    "$(printf '%s' "$export_issues" | count_lines)" "$export_issues"

xtask_issues=""
for f in xtask/src/deps.rs xtask/src/envrule.rs xtask/src/secretrule.rs xtask/src/strings.rs xtask/src/legacyrule.rs xtask/src/hostfeature.rs xtask/src/entryrule.rs; do
    [ -s "$repo/$f" ] || xtask_issues="${xtask_issues}${f}: missing"$'\n'
done
fail "tooling: xtask rule sources present (deps/env/entry/strings/legacy/hostfeature/secret)" \
    "$(printf '%s' "$xtask_issues" | count_lines)" "$xtask_issues"

if [ "$run_gates" -eq 1 ]; then
    if command -v cargo >/dev/null 2>&1 || [ -x "$repo/.toolchain/cargo/bin/cargo" ]; then
        gate_log=$(mktemp "${TMPDIR:-/tmp}/gorca-audit-gates.XXXXXX")
        if ( cd "$repo" && if [ -x "$repo/.toolchain/cargo/bin/cargo" ] && [ -f "$repo/env.sh" ]; then . "$repo/env.sh"; fi; cargo run --quiet --locked -p xtask -- deps ) >"$gate_log" 2>&1; then
            fail "gates: cargo xtask deps (dependency, env, entry, strings, legacy, hostfeature, secret rules)" 0
        else
            fail "gates: cargo xtask deps (dependency, env, entry, strings, legacy, hostfeature, secret rules)" 1 "$(tail -n 20 "$gate_log")"
        fi
        rm -f "$gate_log"
    else
        warn "gates: cargo xtask deps not run (cargo not found)" 1 "source . ./env.sh or use a runner with Rust"
    fi
else
    skip "gates: cargo xtask deps (--no-gates)"
fi

# ---- 9. git history ------------------------------------------------------------------------
if [ "$do_history" -eq 1 ]; then
    hist_private=$(git -C "$repo" -c diff.renameLimit=1 log --all --no-renames --name-only --format= \
        | grep -E '^(\.claude/|CLAUDE\.md$|\.toolchain($|/)|gorca\.err$)' | sort -u || true)
    fail "history: no .claude/, CLAUDE.md, .toolchain or gorca.err in any commit" \
        "$(printf '%s\n' "$hist_private" | count_lines)" "$(printf '%s\n' "$hist_private" | awk 'NR<=12')"

    ids=$(git -C "$repo" log --all --format='%an <%ae>%n%cn <%ce>' | sort -u | sed '/^$/d')
    bad_ids=$(printf '%s\n' "$ids" | grep -vxF "$expected_identity" || true)
    fail "history: every author/committer is the public identity from public-export.sh" \
        "$(printf '%s\n' "$bad_ids" | count_lines)" "$(printf '%s\n' "$bad_ids" | awk 'NR<=12')"

    old_mail_meta=$(git -C "$repo" log --all --format='%an %ae %cn %ce %B' | grep -iE "$old_mail_domain" || true)
    fail "history: no old e-mail address in commit metadata or messages" \
        "$(printf '%s\n' "$old_mail_meta" | count_lines)" "$old_mail_meta"

    ai_msgs=$(git -C "$repo" log --all --format='%B' | grep -iE "$ai_msg_re" || true)
    fail "history: no AI attribution in commit messages" \
        "$(printf '%s\n' "$ai_msgs" | count_lines)" "$ai_msgs"

    hist_msg_personal=$(git -C "$repo" log --all --format='%B' | grep -E "$personal_re" || true)
    fail "history: no personal paths/login/old e-mail in commit messages" \
        "$(printf '%s\n' "$hist_msg_personal" | count_lines)" "$hist_msg_personal"

    hist_old_mail=$(git -C "$repo" log --all -G"$old_mail_re" --oneline || true)
    fail "history: no old e-mail in file content" \
        "$(printf '%s\n' "$hist_old_mail" | count_lines)" "$(printf '%s\n' "$hist_old_mail" | awk 'NR<=5')"

    hist_host_paths=$(git -C "$repo" log --all -G"${host_re}|${home_re}|${tmp_claude_re}" --oneline || true)
    fail "history: no host paths or scratch dirs in file content" \
        "$(printf '%s\n' "$hist_host_paths" | count_lines)" "$(printf '%s\n' "$hist_host_paths" | awk 'NR<=5')"

    # Same allowlist as the tip-tree secret scan: redaction test fixtures, their string
    # allowlist, release tooling and reports are reviewed separately (tree scan above).
    secret_history_excludes=(
        ':(exclude)tools/release'
        ':(exclude)crates/gorca-core/src/browse/copy.rs'
        ':(exclude)crates/gorca-diag/src/redact.rs'
        ':(exclude)crates/gorca-graph/src/privacy.rs'
        ':(exclude)extensions/ext-gnome-shell/src/notifications.rs'
        ':(exclude)xtask/strings.allow'
        ':(exclude)docs/reports'
    )
    hist_secrets=$(git -C "$repo" -c diff.renameLimit=1 log --all -G"$secret_re" --oneline \
        -- . "${secret_history_excludes[@]}" || true)
    fail "history: no private keys or token shapes in file content" \
        "$(printf '%s\n' "$hist_secrets" | count_lines)" "$(printf '%s\n' "$hist_secrets" | awk 'NR<=5')"

    hist_private_addon=$(git -C "$repo" log --all -G"$private_fragment" --oneline || true)
    fail "history: no private local-only add-on references in file content" \
        "$(printf '%s\n' "$hist_private_addon" | count_lines)" "$(printf '%s\n' "$hist_private_addon" | awk 'NR<=5')"

    remotes=$(git -C "$repo" remote || true)
    warn "refs: git remotes configured (review before first push)" \
        "$(printf '%s\n' "$remotes" | count_lines)" "$remotes"

    local_branches=$(git -C "$repo" for-each-ref --format='%(refname:short)' refs/heads || true)
    branch_count=$(printf '%s\n' "$local_branches" | count_lines)
    suspicious_branches=$(printf '%s\n' "$local_branches" \
        | grep -E '^(worktree-agent-|tip|wip|del-|carrier-|cutover-|math/|research-|fix/telegram|perf/|m[0-9])' || true)
    if [ "$branch_count" -gt 1 ]; then
        warn "refs: extra branches beyond main ($branch_count total; clean scratch/worktree branches before pushing)" \
            "$branch_count" "$(printf '%s\n' "$suspicious_branches" | awk 'NR<=12')"
    fi

    tags=$(git -C "$repo" for-each-ref --format='%(refname:short)' refs/tags || true)
    non_release_tags=$(printf '%s\n' "$tags" | grep -vE '^v?[0-9]+\.[0-9]+' || true)
    if [ -n "$non_release_tags" ]; then
        warn "refs: non-release tags present (keep release tags only on the public remote)" \
            "$(printf '%s\n' "$non_release_tags" | count_lines)" "$(printf '%s\n' "$non_release_tags" | awk 'NR<=12')"
    fi
else
    skip "history scans (--no-history)"
fi

printf '\n== summary\nFAIL checks: %d   WARN checks: %d   PASS checks: %d\n' "$fails" "$warns" "$passes"
if [ "$fails" -gt 0 ] || { [ "$strict" -eq 1 ] && [ "$warns" -gt 0 ]; }; then
    echo "RESULT: FAIL (read-only audit; history was not rewritten and nothing was pushed)"
    exit 1
fi
echo "RESULT: PASS (read-only audit; history was not rewritten and nothing was pushed)"
