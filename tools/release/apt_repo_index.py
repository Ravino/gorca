#!/usr/bin/env python3
"""Build deterministic Packages/Sources/Release metadata for the gorca static apt repo.

Layout (ADR-0012 section 2.6):
  dists/<suite>/{Release,InRelease,Release.gpg}
  dists/<suite>/<component>/binary-amd64/Packages{,.gz}
  dists/<suite>/<component>/source/Sources{,.gz}

The repository is rebuilt from the files in pool/ plus .channel-map (component assignment),
so there is no mutable database and no server state. InRelease/Release.gpg are produced by
tools/release/sign-apt-repo.sh; this script only writes unsigned Release and removes stale
signatures when the Release content changes.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import locale
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def die(msg: str) -> None:
    print(f"apt-repo-index: {msg}", file=sys.stderr)
    raise SystemExit(1)


def hash_file(path: Path, alg: str) -> tuple[str, int]:
    h = hashlib.new(alg)
    size = 0
    with path.open("rb") as f:
        while True:
            chunk = f.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size


def gzip_bytes(data: bytes) -> bytes:
    import io

    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf, compresslevel=9, mtime=0) as gz:
        gz.write(data)
    return buf.getvalue()


def component_for_version(version: str) -> str:
    return "preview" if "~" in version else "main"


def load_channel_map(repo: Path) -> dict[str, str]:
    mapping: dict[str, str] = {}
    p = repo / ".channel-map"
    if p.is_file():
        for line in p.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split()
            if len(parts) == 2 and parts[0] in ("main", "preview"):
                mapping[parts[1]] = parts[0]
    return mapping


def scan_versions(repo: Path) -> tuple[dict[str, str], dict[str, str]]:
    """Return (deb_version_by_relpath, dsc_version_by_relpath)."""
    debs: dict[str, str] = {}
    dscs: dict[str, str] = {}
    pool = repo / "pool" / "main" / "g" / "gorca"
    if not pool.is_dir():
        return debs, dscs
    for p in sorted(pool.iterdir()):
        if not p.is_file():
            continue
        rel = str(p.relative_to(repo))
        if p.suffix == ".deb":
            out = subprocess.run(
                ["dpkg-deb", "-f", str(p), "Version"], check=True, capture_output=True, text=True
            )
            debs[rel] = out.stdout.strip()
        elif p.suffix == ".dsc":
            for line in p.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("Version:"):
                    dscs[rel] = line.split(":", 1)[1].strip()
                    break
    return debs, dscs


def packages_for_deb(path: Path, rel: str) -> str:
    info = subprocess.run(
        ["dpkg-deb", "-f", str(path)], check=True, capture_output=True, text=True
    ).stdout
    lines = info.splitlines()
    md5 = hashlib.md5(path.read_bytes()).hexdigest()
    sha1 = hashlib.sha1(path.read_bytes()).hexdigest()
    sha256 = hashlib.sha256(path.read_bytes()).hexdigest()
    extra = [
        f"Filename: {rel}",
        f"Size: {path.stat().st_size}",
        f"MD5sum: {md5}",
        f"SHA1: {sha1}",
        f"SHA256: {sha256}",
    ]
    out: list[str] = []
    inserted = False
    for line in lines:
        if not inserted and line.startswith("Description:"):
            out.extend(extra)
            inserted = True
        out.append(line)
    if not inserted:
        out.extend(extra)
    return "\n".join(out).rstrip("\n") + "\n"


def build_packages(repo: Path, rels: list[str]) -> bytes:
    stanzas: list[tuple[str, str]] = []
    for rel in rels:
        p = repo / rel
        text = packages_for_deb(p, rel)
        pkg = ""
        ver = ""
        for line in text.splitlines():
            if line.startswith("Package:"):
                pkg = line.split(":", 1)[1].strip()
            elif line.startswith("Version:"):
                ver = line.split(":", 1)[1].strip()
                break
        stanzas.append((pkg, ver, text))
    stanzas.sort(key=lambda x: (x[0], x[1]))
    return ("\n".join(s[2] for s in stanzas) + ("\n" if stanzas else "")).encode()


def build_sources(repo: Path, rels: list[str]) -> bytes:
    if not rels:
        return b""
    pool = repo / "pool" / "main" / "g" / "gorca"
    with tempfile.TemporaryDirectory(prefix="gorca-sources-") as td:
        td_path = Path(td)
        for rel in rels:
            p = repo / rel
            os.symlink(p, td_path / p.name)
        override = td_path / "override"
        override.write_text("gorca optional accessibility\n", encoding="utf-8")
        res = subprocess.run(
            ["dpkg-scansources", str(td_path), str(override)],
            check=True,
            capture_output=True,
        )
    lines: list[str] = []
    for line in res.stdout.decode("utf-8", errors="replace").splitlines():
        if line.startswith("Directory:"):
            # dpkg-scansources echoes the scan directory; all files live in the pool path.
            lines.append("Directory: pool/main/g/gorca")
        else:
            lines.append(line)
    data = ("\n".join(lines)).encode("utf-8")
    # dpkg-scansources sorts by source package; normalise trailing newlines.
    return data.rstrip(b"\n") + (b"\n" if data.strip() else b"")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--suite", default="trixie")
    ap.add_argument("--epoch", type=int, required=True)
    ap.add_argument("--origin", default="gorca")
    ap.add_argument("--label", default="gorca")
    ap.add_argument("--description", default="gorca apt repository (Debian 13 trixie)")
    args = ap.parse_args()
    locale.setlocale(locale.LC_TIME, "C")
    repo = Path(args.repo).resolve()
    suite = args.suite
    dists = repo / "dists" / suite
    mapping = load_channel_map(repo)
    debs, dscs = scan_versions(repo)
    # Default component: prerelease (~) -> preview, otherwise main.
    for rel, ver in {**debs, **dscs}.items():
        if rel not in mapping:
            mapping[rel] = component_for_version(ver)
    # Drop entries whose files no longer exist and persist the map deterministically.
    pool = repo / "pool" / "main" / "g" / "gorca"
    for rel in list(mapping):
        if not (repo / rel).is_file():
            del mapping[rel]
    (repo / ".channel-map").write_text(
        "".join(f"{mapping[rel]} {rel}\n" for rel in sorted(mapping, key=lambda r: (mapping[r], r))),
        encoding="utf-8",
    )

    # Remove stale signature; Release content is rewritten below.
    for stale in ("InRelease", "Release.gpg"):
        p = dists / stale
        if p.exists():
            p.unlink()

    components = ("main", "preview")
    dists.mkdir(parents=True, exist_ok=True)
    index_files: list[tuple[str, Path]] = []
    for comp in components:
        comp_debs = sorted(rel for rel, v in debs.items() if mapping.get(rel, "main") == comp)
        comp_dscs = sorted(rel for rel, v in dscs.items() if mapping.get(rel, "main") == comp)
        bdir = dists / comp / "binary-amd64"
        sdir = dists / comp / "source"
        bdir.mkdir(parents=True, exist_ok=True)
        sdir.mkdir(parents=True, exist_ok=True)
        pkgs = build_packages(repo, comp_debs)
        srcs = build_sources(repo, comp_dscs)
        (bdir / "Packages").write_bytes(pkgs)
        (bdir / "Packages.gz").write_bytes(gzip_bytes(pkgs))
        (sdir / "Sources").write_bytes(srcs)
        (sdir / "Sources.gz").write_bytes(gzip_bytes(srcs))
        for p in sorted([bdir / "Packages", bdir / "Packages.gz", sdir / "Sources", sdir / "Sources.gz"]):
            index_files.append((str(p.relative_to(dists)), p))
    # Sort files by relative path for deterministic Release content.
    index_files.sort(key=lambda x: x[0])

    date_str = time.strftime("%a, %d %b %Y %H:%M:%S UTC", time.gmtime(args.epoch))
    release = [
        f"Origin: {args.origin}",
        f"Label: {args.label}",
        f"Suite: {suite}",
        f"Codename: {suite}",
        f"Date: {date_str}",
        "Architectures: amd64",
        "Components: main preview",
        f"Description: {args.description}",
    ]
    for alg, label in [
        ("md5", "MD5Sum"),
        ("sha1", "SHA1"),
        ("sha256", "SHA256"),
        ("sha512", "SHA512"),
    ]:
        release.append(f"{label}:")
        for rel, p in index_files:
            digest, size = hash_file(p, alg)
            release.append(f" {digest} {size:8d} {rel}")
    (dists / "Release").write_text("\n".join(release) + "\n", encoding="utf-8")
    print(f"apt-repo-index: wrote {dists}/Release ({len(index_files)} files, epoch {args.epoch})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
