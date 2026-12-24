#!/usr/bin/env bash
# Verify a static gorca apt repository tree (ADR-0012 section 2.6) without apt:
# Release index hashes, Packages/Sources hashes and pool files, component indices, and
# (when signed) InRelease/Release.gpg content and signatures.
#
# Usage:
#   tools/release/verify-apt-repo.sh --repo apt [--suite trixie] \
#       [--keyring PUBLIC_KEY.gpg] [--require-signed]
# Exits non-zero on any mismatch, missing file, unsigned repository when --require-signed is
# set, or signature failure (including a wrong keyring).
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
die() { echo "verify-apt-repo: $*" >&2; exit 1; }
say() { printf '== %s\n' "$*"; }
abspath() { case "$1" in /*) realpath -m -- "$1" ;; *) realpath -m -- "$PWD/$1" ;; esac; }

repo=""
suite=trixie
keyring=""
require_signed=0

while [ $# -gt 0 ]; do
    case "$1" in
        --repo) shift; [ $# -gt 0 ] || die "--repo needs DIR"; repo=$1 ;;
        --repo=*) repo=${1#*=} ;;
        --suite) shift; [ $# -gt 0 ] || die "--suite needs NAME"; suite=$1 ;;
        --suite=*) suite=${1#*=} ;;
        --keyring) shift; [ $# -gt 0 ] || die "--keyring needs FILE"; keyring=$1 ;;
        --keyring=*) keyring=${1#*=} ;;
        --require-signed) require_signed=1 ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done

[ -n "$repo" ] || die "--repo DIR is required"
repo=$(abspath "$repo")
[ -d "$repo" ] || die "repository directory not found: $repo"
if [ -n "$keyring" ]; then
    keyring=$(abspath "$keyring")
    [ -f "$keyring" ] || die "keyring not found: $keyring"
fi
command -v python3 >/dev/null 2>&1 || die "python3 is required"

dist="$repo/dists/$suite"
[ -f "$dist/Release" ] || die "missing $dist/Release"

python3 - "$repo" "$suite" <<'PY'
import hashlib
import sys
from pathlib import Path

repo = Path(sys.argv[1])
suite = sys.argv[2]
dist = repo / "dists" / suite
release_path = dist / "Release"
errors = []


def fail(msg: str) -> None:
    errors.append(msg)


def hash_file(path: Path, alg: str) -> str:
    h = hashlib.new(alg)
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def parse_stanzas(text: str) -> list[dict[str, list[str]]]:
    stanzas: list[dict[str, list[str]]] = []
    cur: dict[str, list[str]] = {}
    last = None
    for line in text.splitlines():
        if not line.strip():
            if cur:
                stanzas.append(cur)
                cur = {}
                last = None
            continue
        if line[0] in " \t":
            if last is not None:
                cur[last].append(line.strip())
            continue
        if ":" in line:
            key, value = line.split(":", 1)
            last = key
            cur[last] = [value.strip()] if value.strip() else []
    if cur:
        stanzas.append(cur)
    return stanzas


def check_file(rel: str, size: str | None, digests: dict[str, str], where: str) -> None:
    if rel.startswith("/") or ".." in Path(rel).parts:
        fail(f"{where}: unsafe path {rel}")
        return
    path = repo / rel
    if not path.is_file():
        fail(f"{where}: missing {rel}")
        return
    if size is not None and path.stat().st_size != int(size):
        fail(f"{where}: size mismatch for {rel}")
    for alg, want in digests.items():
        got = hash_file(path, alg)
        if got != want:
            fail(f"{where}: {alg} mismatch for {rel}")


release_text = release_path.read_text(encoding="utf-8")
stanzas = parse_stanzas(release_text)
release = stanzas[0] if stanzas else {}
for field in ("Suite", "Codename", "Architectures", "Components"):
    if field not in release:
        fail(f"Release: missing {field}")
if release.get("Suite") != [suite]:
    fail(f"Release: Suite is not {suite}")
components = " ".join(release.get("Components", [])).split()
for comp in ("main", "preview"):
    if comp not in components:
        fail(f"Release: Components lacks {comp}")

hash_map = {
    "MD5Sum": "md5",
    "SHA1": "sha1",
    "SHA256": "sha256",
    "SHA512": "sha512",
}
release_files: set[str] = set()
for field, alg in hash_map.items():
    entries = release.get(field, [])
    if not entries:
        fail(f"Release: missing {field} block")
        continue
    for entry in entries:
        parts = entry.split()
        if len(parts) != 3:
            fail(f"Release: malformed {field} line: {entry}")
            continue
        digest, size, rel = parts
        release_files.add(rel)
        check_file(f"dists/{suite}/{rel}", size, {alg: digest}, f"Release/{field}")

for comp in ("main", "preview"):
    for rel in (
        f"{comp}/binary-amd64/Packages",
        f"{comp}/binary-amd64/Packages.gz",
        f"{comp}/source/Sources",
        f"{comp}/source/Sources.gz",
    ):
        if rel not in release_files:
            fail(f"Release: {rel} not listed in hash blocks")
        if not (dist / rel).is_file():
            fail(f"index missing: dists/{suite}/{rel}")

for comp in ("main", "preview"):
    pkg_file = dist / comp / "binary-amd64" / "Packages"
    if not pkg_file.is_file():
        continue
    for stanza in parse_stanzas(pkg_file.read_text(encoding="utf-8")):
        pkg = " ".join(stanza.get("Package", [])) or "?"
        ver = " ".join(stanza.get("Version", [])) or "?"
        where = f"Packages/{comp}/{pkg} {ver}"
        if "Filename" not in stanza:
            fail(f"{where}: missing Filename")
            continue
        rel = stanza["Filename"][0]
        if not rel.startswith("pool/"):
            fail(f"{where}: Filename outside pool/: {rel}")
        if "Size" not in stanza:
            fail(f"{where}: missing Size")
        digest = {}
        for fld, alg in (("MD5sum", "md5"), ("SHA1", "sha1"), ("SHA256", "sha256")):
            if fld in stanza:
                digest[alg] = stanza[fld][0]
            else:
                fail(f"{where}: missing {fld}")
        if "SHA256" not in stanza:
            fail(f"{where}: missing SHA256")
        check_file(rel, stanza["Size"][0] if "Size" in stanza else None, digest, where)

    src_file = dist / comp / "source" / "Sources"
    if not src_file.is_file():
        continue
    for stanza in parse_stanzas(src_file.read_text(encoding="utf-8")):
        pkg = " ".join(stanza.get("Package", [])) or "?"
        ver = " ".join(stanza.get("Version", [])) or "?"
        where = f"Sources/{comp}/{pkg} {ver}"
        directory = " ".join(stanza.get("Directory", [])) or "pool/main/g/gorca"
        sha256 = {}
        for line in stanza.get("Checksums-Sha256", []):
            parts = line.split()
            if len(parts) == 3:
                sha256[parts[2]] = (parts[0], parts[1])
        files = []
        for line in stanza.get("Files", []):
            parts = line.split()
            if len(parts) == 3:
                files.append(parts[2])
        if not files:
            fail(f"{where}: no Files entries")
        for name in files:
            rel = f"{directory.rstrip('/')}/{name}"
            if name not in sha256:
                fail(f"{where}: missing SHA256 for {name}")
                continue
            digest, size = sha256[name]
            check_file(rel, size, {"sha256": digest}, where)

if errors:
    for e in errors:
        print(f"verify-apt-repo: FAIL {e}", file=sys.stderr)
    raise SystemExit(1)
print(f"verify-apt-repo: Release, Packages, Sources and pool hashes OK ({suite})")
PY

inrelease="$dist/InRelease"
release_gpg="$dist/Release.gpg"
if [ -f "$inrelease" ] || [ -f "$release_gpg" ]; then
    [ -f "$inrelease" ] || die "Release.gpg present without InRelease"
    [ -f "$release_gpg" ] || die "InRelease present without Release.gpg"
    [ -n "$keyring" ] || die "repository is signed but --keyring was not provided"
    command -v gpg >/dev/null 2>&1 || die "gpg is required to verify signed metadata"
    tmp_out=$(mktemp "${TMPDIR:-/tmp}/gorca-release.XXXXXX")
    cleanup() { rm -f -- "$tmp_out"; }
    trap cleanup EXIT
    gpg --batch --no-default-keyring --keyring "$keyring" --verify "$inrelease" >/dev/null 2>&1 \
        || die "InRelease signature verification failed"
    gpg --batch --no-default-keyring --keyring "$keyring" --decrypt "$inrelease" \
        > "$tmp_out" 2>/dev/null || die "cannot decode InRelease"
    cmp -s "$tmp_out" "$dist/Release" || die "InRelease payload differs from Release"
    gpg --batch --no-default-keyring --keyring "$keyring" --verify "$release_gpg" \
        "$dist/Release" >/dev/null 2>&1 || die "Release.gpg signature verification failed"
    rm -f -- "$tmp_out"
    trap - EXIT
    say "InRelease and Release.gpg verified with keyring $keyring"
elif [ "$require_signed" -eq 1 ]; then
    die "repository is unsigned (missing InRelease/Release.gpg; --require-signed)"
else
    say "repository is unsigned (owner signing pending)"
fi
say "apt repository verified: $repo (suite $suite)"
