#!/usr/bin/python3
import secrets, subprocess, shutil, os, sys
rand = secrets.token_hex(4)
unit = f"gorca-m11revprobe-{rand}.service"
props = [
    "--property=NoNewPrivileges=yes",
    "--property=ProtectSystem=strict",
    "--property=ProtectKernelTunables=yes",
    "--property=ProtectKernelModules=yes",
    "--property=ProtectControlGroups=yes",
    "--property=RestrictSUIDSGID=yes",
    "--property=RestrictNamespaces=yes",
    "--property=LockPersonality=yes",
    "--property=PrivateTmp=yes",
    "--property=RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
    "--property=SystemCallArchitectures=native",
]
shell = (
    'echo XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-unset} DBUS=${DBUS_SESSION_BUS_ADDRESS:+set} PATH=$PATH; '
    'systemctl --user reset-failed "$PROBE_UNIT" 2>&1; echo reset_rc=$?; '
    'systemctl --user is-active --quiet "$PROBE_UNIT" 2>&1; echo active_rc=$?'
)
cmd = [
    "systemd-run", "--user", f"--unit={unit}", "--wait", "--pipe", "--collect",
    "--description=gorca M11 reviewer sandbox systemctl probe (transient)",
    *props,
    f"--setenv=PROBE_UNIT={unit}",
    "/bin/sh", "-c", shell,
]
rc = 1
try:
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
    print(f"unit={unit} rc={p.returncode}")
    print("STDOUT:", p.stdout.strip())
    print("STDERR:", p.stderr.strip()[:600])
    rc = p.returncode
except subprocess.TimeoutExpired:
    print(f"unit={unit} TIMEOUT")
    subprocess.run(["systemctl", "--user", "stop", unit], capture_output=True)
finally:
    subprocess.run(["systemctl", "--user", "stop", unit], capture_output=True)
    subprocess.run(["systemctl", "--user", "reset-failed", unit], capture_output=True)
sys.exit(0 if rc == 0 else 1)
