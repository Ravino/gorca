"""Shared helpers for the braille harness (results, dependency checks)."""

from __future__ import annotations

import ctypes.util
import glob
import os
import shutil
import subprocess
import tempfile
from dataclasses import dataclass, field
from typing import Any


@dataclass
class Result:
    name: str
    status: str  # PASS | FAIL | SKIP
    detail: str = ""
    metrics: dict[str, Any] = field(default_factory=dict)
    duration: float = 0.0
    log_dir: str | None = None

    def line(self) -> str:
        text = f"{self.status} {self.name}: {self.detail}"
        if self.metrics:
            metrics = ", ".join(f"{k}={v}" for k, v in sorted(self.metrics.items()))
            text += f" [{metrics}]"
        if self.duration:
            text += f" ({self.duration:.2f}s)"
        return text


def check_unshare() -> tuple[bool, str]:
    """Verify unprivileged user+network namespaces work (needs -m too)."""
    if not shutil.which("unshare"):
        return False, "unshare (util-linux) not installed"
    try:
        proc = subprocess.run(
            ["unshare", "-Urmn", "--", "true"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            timeout=5,
            check=False,
            text=True,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, f"unshare failed to run: {exc}"
    if proc.returncode != 0:
        msg = (proc.stderr or "").strip().splitlines()
        return False, "unprivileged user+network namespace unavailable" + (
            f": {msg[-1]}" if msg else ""
        )
    return True, "unshare -Urmn available"


def check_libbrlapi() -> tuple[bool, str]:
    """Report libbrlapi presence (runtime library for the helper)."""
    lib = ctypes.util.find_library("brlapi")
    paths = glob.glob("/usr/lib/*/libbrlapi.so*") + glob.glob("/usr/lib/libbrlapi.so*")
    if lib is None and not paths:
        return False, "libbrlapi shared library not found"
    return True, "libbrlapi present"


def check_liblouis() -> tuple[bool, str]:
    """Report liblouis presence (runtime library + tables)."""
    lib = ctypes.util.find_library("louis")
    paths = glob.glob("/usr/lib/*/liblouis.so*") + glob.glob("/usr/lib/liblouis.so*")
    if lib is None and not paths:
        return False, "liblouis shared library not found"
    tables_dir = None
    for candidate in ("/usr/share/liblouis/tables", "/usr/local/share/liblouis/tables"):
        if os.path.isdir(candidate):
            tables_dir = candidate
            break
    if tables_dir is None:
        return False, "liblouis tables directory not found"
    missing = [
        name
        for name in ("en-us-g1.ctb", "ru-litbrl.ctb", "en-us-g2.ctb")
        if not os.path.exists(os.path.join(tables_dir, name))
    ]
    if missing:
        return False, "liblouis tables missing: " + ", ".join(missing)
    version = "unknown"
    try:
        proc = subprocess.run(
            ["dpkg-query", "-W", "-f=${Version}", "liblouis20"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=3,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            version = "liblouis " + proc.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return True, f"{version} ({tables_dir})"


def check_brltty() -> tuple[bool, str]:
    from brltty_launcher import find_brltty

    info = find_brltty()
    if info is None:
        return False, "brltty not installed"
    if not info.has_vr:
        return False, f"{info.version}: virtual braille driver (vr) not available"
    return True, info.version


def make_run_dir(root: str, prefix: str) -> str:
    os.makedirs(root, exist_ok=True)
    return tempfile.mkdtemp(prefix=prefix + "-", dir=root)


def default_namespace_root() -> str:
    return os.environ.get("GORCA_BRAILLE_ROOT", "")


def format_dots_compact(cells: list[int] | tuple[int, ...]) -> str:
    return ",".join(f"{cell:02x}" for cell in cells)
