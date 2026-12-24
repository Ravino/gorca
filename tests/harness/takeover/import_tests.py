#!/usr/bin/python3
"""Private-session harness for `gorca import-orca` (ADR-0012 §2.8).

Golden fixtures are shaped like Orca 48.1's JSON backend (`user-settings.conf`) with a
profile overriding `general`. Every test keeps the Orca file read-only (0444) and asserts that
its bytes and mtime never change; `--dry-run`/preview and every failure path leave the gorca
config, backups and onboarding untouched. Runs only inside tools/private-session.sh.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
import traceback

ROOT = os.environ.get("GORCA_HARNESS_DIR", "")
if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or not ROOT or "/gorca-h." not in ROOT:
    sys.exit("import_tests: refusing to run outside tools/private-session.sh")
if "/gorca-h." not in os.environ.get("DBUS_SESSION_BUS_ADDRESS", ""):
    sys.exit("import_tests: not the private session bus")

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
WORK = os.path.join(ROOT, "work", "import-orca")
BIN = os.environ.get("GORCA_BIN") or os.path.join(REPO, "target/debug/gorca")
CHECKS: list[dict] = []


def check(name, ok, detail=None):
    CHECKS.append({"name": name, "ok": bool(ok), "detail": detail})
    if not ok:
        print("FAIL", name, json.dumps(detail, default=str, ensure_ascii=False) if detail is not None else "")
    return ok


FIXTURE = {
    "general": {
        "startingProfile": ["Default", "custom"],
        "enableEchoByCharacter": True,
        "enableEchoByWord": False,
        "enableKeyEcho": True,
        "enableEchoBySentence": False,
        "capitalizationStyle": "icon",
        "verbalizePunctuationStyle": 2,
        "keyboardLayout": 1,
        "orcaModifierKeys": ["Insert", "KP_Insert"],
        "speechVerbosityLevel": 2,
        "voices": {
            "default": {
                "rate": 42.0,
                "average-pitch": 6.0,
                "gain": 9.0,
                "family": {"name": "ru+english", "lang": "ru", "variant": "none"},
            }
        },
    },
    "profiles": {
        "default": {},
        "custom": {
            "verbalizePunctuationStyle": 1,
            "keyboardLayout": 2,
        },
    },
    "keybindings": {"a": "x"},
    "pronunciations": {"x": "y"},
}


def setup(case):
    d = os.path.join(WORK, case)
    shutil.rmtree(d, ignore_errors=True)
    home = os.path.join(d, "home")
    cfg = os.path.join(d, "cfg")
    data = os.path.join(d, "data")
    for p in (home, cfg, data):
        os.makedirs(p)
    env = {
        "HOME": home,
        "XDG_CONFIG_HOME": cfg,
        "XDG_DATA_HOME": data,
        "XDG_RUNTIME_DIR": os.path.join(d, "run"),
        "GORCA_HARNESS_DIR": ROOT,
        "GORCA_PRIVATE_SESSION": "1",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/local/bin:/usr/bin:/bin",
    }
    os.makedirs(env["XDG_RUNTIME_DIR"], mode=0o700)
    orca = os.path.join(data, "orca/user-settings.conf")
    config = os.path.join(cfg, "gorca/gorca.toml")
    onboarding = os.path.join(cfg, "gorca/onboarding.toml")
    return env, d, orca, config, onboarding


def write_orca(path, fixture=None, raw=None, mode=0o444):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.exists(path):
        os.chmod(path, 0o600)
    data = raw if raw is not None else json.dumps(fixture if fixture is not None else FIXTURE, indent=2)
    with open(path, "w") as f:
        f.write(data)
    os.chmod(path, mode)
    return snapshot(path)


def write_config(path, text, mode=0o644):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, mode)


def snapshot(path):
    st = os.stat(path)
    with open(path, "rb") as f:
        return {"bytes": f.read(), "mtime_ns": st.st_mtime_ns, "mode": st.st_mode & 0o777}


def same_file(path, snap):
    try:
        now = snapshot(path)
    except OSError:
        return False
    return now["bytes"] == snap["bytes"] and now["mtime_ns"] == snap["mtime_ns"]


def run(args, env):
    return subprocess.run([BIN, "import-orca", *args], env=env, capture_output=True, text=True,
                          timeout=20)


def listing(dirpath):
    # The settings lock file is auxiliary (created by the normal writer); it is not config.
    if not os.path.isdir(dirpath):
        return []
    return sorted(n for n in os.listdir(dirpath) if not n.endswith(".lock"))


def test_dry_run_and_preview():
    env, d, orca, config, onboarding = setup("dry-run")
    snap = write_orca(orca)
    r = run(["--dry-run"], env)
    ok = (r.returncode == 0 and "mode = dry-run" in r.stdout and "import speech.rate = 42" in r.stdout
          and "import speech.pitch = 60" in r.stdout and "import speech.volume = 90" in r.stdout
          and 'import speech.voice = "ru+english"' in r.stdout
          and 'import speech.punctuation = "most"' in r.stdout
          and 'import speech.caps = ["sound"]' in r.stdout
          and "import keyboard.preset = \"orca\"" in r.stdout
          and "import keyboard.layout = \"laptop\"" in r.stdout
          and "skip general.orcaModifierKeys" in r.stdout
          and "imported = 11" in r.stdout and "skipped =" in r.stdout and "clamped = 0" in r.stdout
          and "Orca import preview:" in r.stdout)
    check("import-orca --dry-run maps fixture, writes nothing", ok, r.stdout + r.stderr)
    check("import-orca --dry-run Orca file unchanged (bytes/mtime)",
          same_file(orca, snap) and os.stat(orca).st_mode & 0o777 == 0o444, snapshot(orca)["mode"])
    check("import-orca --dry-run creates no config/onboarding/backups",
          not os.path.exists(config) and not os.path.exists(onboarding)
          and listing(os.path.dirname(config)) == [], listing(os.path.dirname(config)))

    r = run([], env)
    check("import-orca without --yes is preview only",
          r.returncode == 0 and "mode = preview" in r.stdout
          and "note = Preview only; run with --yes to apply" in r.stdout
          and "Orca import preview:" in r.stdout and not os.path.exists(config),
          r.stdout + r.stderr)


def test_apply_backup_and_onboarding():
    env, d, orca, config, onboarding = setup("apply")
    snap = write_orca(orca)
    original = "# user comment\nschema = 12\n[speech]\nlanguage = \"en\"\nrate = 10\n"
    write_config(config, original, 0o640)
    r = run(["--yes"], env)
    backup = os.path.join(os.path.dirname(config), "gorca.toml.bak-import-" + time.strftime("%Y-%m-%d", time.gmtime()))
    ok = (r.returncode == 0 and "mode = apply" in r.stdout and "overwrite" in r.stdout
          and "Orca import: imported 11" in r.stdout and "backup = " in r.stdout
          and os.path.isfile(backup) and open(backup).read() == original
          and (os.stat(backup).st_mode & 0o777) == 0o600
          and (os.stat(config).st_mode & 0o777) == 0o640)
    check("import-orca --yes writes backup (0600, exact), preserves config mode", ok,
          {"out": r.stdout, "err": r.stderr, "files": listing(os.path.dirname(config)),
           "backup": os.path.exists(backup)})
    check("import-orca --yes leaves Orca file unchanged", same_file(orca, snap))
    saved = open(config).read()
    ok = ("# user comment" in saved and "schema = 12" in saved and "language = \"en\"" in saved
          and "rate = 42" in saved and "pitch = 60" in saved and "volume = 90" in saved
          and 'voice = "ru+english"' in saved and 'punctuation = "most"' in saved
          and 'caps = ["sound"]' in saved
          and "typed_characters = true" in saved and "typed_words = false" in saved
          and "command_keys = true" in saved and 'preset = "orca"' in saved
          and 'layout = "laptop"' in saved and "schema = 13" not in saved)
    check("import-orca --yes writes mapped values through schema 12 with comments", ok, saved)
    onb = open(onboarding).read() if os.path.exists(onboarding) else ""
    check("import-orca --yes records onboarding import marker",
          'imported_from = "orca"' in onb
          and ("imported_at = \"" + time.strftime("%Y-%m-%d", time.gmtime()) + "\"") in onb
          and "version = 1" in onb and "state = \"not_started\"" in onb, onb)


def test_ru_summary():
    env, d, orca, config, onboarding = setup("ru")
    write_orca(orca)
    write_config(config, 'schema = 12\n[speech]\nlanguage = "ru"\nrate = 20\n')
    r = run(["--dry-run"], env)
    check("import-orca summary localized ru from config speech.language",
          r.returncode == 0 and "Предпросмотр импорта Orca" in r.stdout
          and "ограничено" in r.stdout and "импортировано" in r.stdout,
          r.stdout + r.stderr)


def test_apply_fresh_config():
    env, d, orca, config, onboarding = setup("fresh")
    write_orca(orca)
    r = run(["--yes"], env)
    saved = open(config).read() if os.path.exists(config) else ""
    check("import-orca --yes without existing config creates schema 12, no backup",
          r.returncode == 0 and "schema = 12" in saved and "schema = 13" not in saved
          and "backup = " not in r.stdout
          and listing(os.path.dirname(config)) == ["gorca.toml", "onboarding.toml"],
          {"out": r.stdout, "err": r.stderr, "files": listing(os.path.dirname(config))})


def test_fail_closed():
    env, d, orca, config, onboarding = setup("failures")
    original = "# keep\nschema = 12\n[speech]\nrate = 17\n"
    write_config(config, original)

    r = run(["--dry-run"], env)
    check("import-orca missing Orca file fails closed with one notice",
          r.returncode != 0 and r.stdout == "" and "Orca settings not found" in r.stderr,
          r.stdout + r.stderr)
    check("import-orca missing: gorca config unchanged, no backup/onboarding",
          open(config).read() == original and listing(os.path.dirname(config)) == ["gorca.toml"],
          listing(os.path.dirname(config)))

    snap = write_orca(orca, raw="{broken")
    r = run(["--yes"], env)
    check("import-orca malformed JSON fails closed, Orca unchanged",
          r.returncode != 0 and r.stdout == "" and "not valid" in r.stderr
          and same_file(orca, snap) and open(config).read() == original
          and listing(os.path.dirname(config)) == ["gorca.toml"],
          {"out": r.stdout, "err": r.stderr, "files": listing(os.path.dirname(config))})

    snap = write_orca(orca, raw="[]")
    r = run(["--yes"], env)
    check("import-orca non-object JSON fails closed",
          r.returncode != 0 and "not valid" in r.stderr and same_file(orca, snap)
          and open(config).read() == original and not os.path.exists(onboarding),
          r.stderr)

    big = b" " * (1024 * 1024 + 1)
    os.makedirs(os.path.dirname(orca), exist_ok=True)
    if os.path.exists(orca):
        os.chmod(orca, 0o600)
    with open(orca, "wb") as f:
        f.write(big)
    os.chmod(orca, 0o444)
    snap = snapshot(orca)
    r = run(["--dry-run"], env)
    check("import-orca oversized file fails closed",
          r.returncode != 0 and "too large" in r.stderr and same_file(orca, snap)
          and open(config).read() == original,
          {"err": r.stderr})

    if os.geteuid() != 0:
        snap = write_orca(orca, raw=json.dumps(FIXTURE))
        os.chmod(orca, 0o000)
        r = run(["--dry-run"], env)
        os.chmod(orca, 0o444)
        check("import-orca unreadable file fails closed",
              r.returncode != 0 and "could not be read" in r.stderr
              and open(config).read() == original, r.stderr)

    write_config(config, "schema = 999\n")
    snap = write_orca(orca, raw=json.dumps(FIXTURE))
    r = run(["--yes"], env)
    check("import-orca refuses newer gorca schema",
          r.returncode != 0 and "newer version" in r.stderr
          and open(config).read() == "schema = 999\n" and same_file(orca, snap)
          and listing(os.path.dirname(config)) == ["gorca.toml"], r.stderr)

    write_config(config, original)
    r = run(["--dry-run", "--yes"], env)
    check("import-orca conflicting flags fail closed",
          r.returncode != 0 and open(config).read() == original
          and listing(os.path.dirname(config)) == ["gorca.toml"], r.stderr)


def main():
    if not os.path.isfile(BIN):
        print(f"import_tests: missing gorca binary {BIN}", file=sys.stderr)
        return 1
    os.makedirs(WORK, exist_ok=True)
    for t in (test_dry_run_and_preview, test_apply_backup_and_onboarding, test_ru_summary,
              test_apply_fresh_config, test_fail_closed):
        try:
            t()
        except Exception as e:  # noqa: BLE001
            check(f"{t.__name__} raised", False, repr(e) + "\n" + traceback.format_exc()[-1200:])
    passed = sum(1 for c in CHECKS if c["ok"])
    out = os.environ.get("GORCA_IMPORT_OUT")
    report = {"checks": CHECKS, "passed": passed, "failed": len(CHECKS) - passed,
              "all_pass": passed == len(CHECKS)}
    if out:
        os.makedirs(os.path.dirname(out), exist_ok=True)
        json.dump(report, open(out, "w"), indent=2, ensure_ascii=False)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 0 if report["all_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
