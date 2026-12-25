#!/usr/bin/env bash
# Verify built gorca .deb packages without installing anything (ADR-0012 slice 0.9d1 tests):
# control metadata/dependency policy, FHS paths, static unpacked daemon, host-glibc helper,
# Web Bridge host + gorca-web extension assets, units, extensions, pinned add-ons, sounds, docs,
# man page, settings app, keyring, and modes.
#
# Usage: tools/release/verify-debs.sh --debs DIR [--expect-keyring|--allow-missing-keyring]
# Never calls apt/dpkg installation or systemctl; extracts into a scratch directory only.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
die() { echo "verify-debs: $*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

debs=""
expect_keyring=auto
while [ $# -gt 0 ]; do
    case "$1" in
        --debs) shift; [ $# -gt 0 ] || die "--debs needs DIR"; debs=$1 ;;
        --debs=*) debs=${1#*=} ;;
        --expect-keyring) expect_keyring=1 ;;
        --allow-missing-keyring) expect_keyring=0 ;;
        -h|--help) sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
    shift
done
[ -n "$debs" ] || die "--debs DIR is required"
debs=$(realpath -m -- "$debs")
[ -d "$debs" ] || die "no such directory: $debs"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/gorca-verify-debs.XXXXXX")
cleanup() { rm -rf -- "$tmp"; }
trap cleanup EXIT
root="$tmp/root"
mkdir -p "$root" "$tmp/unpacked"

fail=0
ok() { say "ok   $*"; }
bad() { echo "FAIL $*" >&2; fail=$((fail + 1)); }
need_file() { # PATH DESC
    if [ -e "$root/$1" ]; then ok "$2: /$1"; else bad "$2: missing /$1"; fi
}
need_exec() { # PATH DESC
    if [ -f "$root/$1" ] && [ -x "$root/$1" ]; then ok "$2: /$1 (executable)"; else bad "$2: missing/non-executable /$1"; fi
}
field() { # DEB FIELD
    dpkg-deb -f "$1" "$2" 2>/dev/null || true
}
has_dep() { # CONTROL_VALUE PKG_REGEX -> 0 if in Depends
    local deps=$1 pat=$2
    printf '%s\n' "$deps" | tr ',' '\n' | sed 's/^ *//;s/ *$//' | grep -Eq "$pat"
}

for pkg in gorca gorca-braille-helper gorca-webbridge gorca-settings gorca-doc gorca-archive-keyring; do
    deb=$(find "$debs" -maxdepth 1 -name "${pkg}_*.deb" -type f | LC_ALL=C sort | head -n1)
    if [ -z "$deb" ]; then
        if [ "$pkg" = gorca-archive-keyring ] && [ "$expect_keyring" != 1 ]; then
            say "note gorca-archive-keyring not built (unsigned staging; expected when key absent)"
            continue
        fi
        bad "missing package $pkg in $debs"
        continue
    fi
    name=$(basename "$deb")
    say "package $name"
    if dpkg-deb -c "$deb" | grep -Eq '\.claude/|/local\.[^/]+|^\./(root|home)/'; then
        bad "$name: contains forbidden private/tool path"
    fi
    ctrl="$tmp/control/$pkg"
    mkdir -p "$ctrl"
    dpkg-deb -e "$deb" "$ctrl"
    case "$name" in
        gorca_*.deb) mkdir -p "$tmp/unpacked/gorca"; dpkg-deb -x "$deb" "$tmp/unpacked/gorca"; root="$tmp/unpacked/gorca" ;;
        gorca-braille-helper_*.deb) mkdir -p "$tmp/unpacked/helper"; dpkg-deb -x "$deb" "$tmp/unpacked/helper"; root="$tmp/unpacked/helper" ;;
        gorca-webbridge_*.deb) mkdir -p "$tmp/unpacked/webbridge"; dpkg-deb -x "$deb" "$tmp/unpacked/webbridge"; root="$tmp/unpacked/webbridge" ;;
        gorca-settings_*.deb) mkdir -p "$tmp/unpacked/settings"; dpkg-deb -x "$deb" "$tmp/unpacked/settings"; root="$tmp/unpacked/settings" ;;
        gorca-doc_*.deb) mkdir -p "$tmp/unpacked/doc"; dpkg-deb -x "$deb" "$tmp/unpacked/doc"; root="$tmp/unpacked/doc" ;;
        gorca-archive-keyring_*.deb) mkdir -p "$tmp/unpacked/keyring"; dpkg-deb -x "$deb" "$tmp/unpacked/keyring"; root="$tmp/unpacked/keyring" ;;
    esac
    [ "$(field "$deb" Package)" = "$pkg" ] || bad "$name: Package field mismatch"
    [ "$(field "$deb" Maintainer)" = "Evgeniy Nekrasov <evgeniy@nekrasov.pw>" ] || bad "$name: public Maintainer mismatch"
    if dpkg-deb -c "$deb" | awk '{print $1}' | grep -Eq '^[-d][rwx-]{2}[sS]|^[-d][rwx-]{5}[sS]'; then
        bad "$name: contains setuid/setgid file"
    fi
    if dpkg-deb -c "$deb" | grep -q '^l'; then
        bad "$name: contains symlink"
    fi
    case "$pkg" in
        gorca)
            [ "$(field "$deb" Architecture)" = amd64 ] || bad "$name: Architecture must be amd64"
            deps=$(field "$deb" Depends); recs=$(field "$deb" Recommends); sug=$(field "$deb" Suggests)
            for req in 'at-spi2-core' 'systemd' 'gnome-shell \(>= 48\)' 'dbus-daemon \| dbus-broker' 'speech-dispatcher \| voicego' 'xkeyboard-config'; do
                has_dep "$deps" "$req" || bad "$name: Depends lacks $req"
            done
            printf '%s' "$recs" | grep -q 'gorca-braille-helper' || bad "$name: Recommends lacks gorca-braille-helper"
            printf '%s' "$recs" | grep -q 'gorca-settings' || bad "$name: Recommends lacks gorca-settings"
            printf '%s' "$recs" | grep -q 'gorca-doc' || bad "$name: Recommends lacks gorca-doc"
            printf '%s' "$recs" | grep -q 'gorca-webbridge' || bad "$name: Recommends lacks gorca-webbridge"
            need_exec usr/bin/gorca "daemon"
            if [ -f "$root/usr/bin/gorca" ]; then
                [ -x "$root/usr/bin/gorca" ] || bad "daemon not executable"
                if readelf -l "$root/usr/bin/gorca" 2>/dev/null | grep -q INTERP; then bad "daemon has PT_INTERP (not static)"; else ok "daemon is static (no PT_INTERP)"; fi
                if readelf -d "$root/usr/bin/gorca" 2>/dev/null | grep -q NEEDED; then bad "daemon has shared library NEEDED"; else ok "daemon has no NEEDED"; fi
                if command -v upx >/dev/null 2>&1 && upx -t "$root/usr/bin/gorca" >/dev/null 2>&1; then bad "daemon is UPX-packed"; else ok "daemon is not UPX-packed"; fi
                if "$root/usr/bin/gorca" --version >/dev/null 2>&1; then ok "daemon --version runs"; else bad "daemon --version failed"; fi
            fi
            need_exec usr/bin/gorca-toggle "toggle"
            need_exec usr/bin/gorca-fallback "fallback"
            need_file usr/lib/gorca/extensions/ext-gnome-shell/ext_gnome_shell.wasm "ext-gnome-shell"
            need_file usr/lib/gorca/extensions/ext-vte/ext_vte.wasm "ext-vte"
            need_file usr/lib/gorca/addons/gorca.telegram-web/plugin.wasm "first-party addon telegram"
            need_file usr/lib/gorca/addons/gorca.system-scopes/scopes.toml "first-party addon system-scopes"
            for u in gorca.service gorca-identity.service gorca-fallback.service; do
                need_file "usr/lib/systemd/user/$u" "unit $u"
                if [ -f "$root/usr/lib/systemd/user/$u" ]; then
                    grep -q '^ExecStart=/usr/bin/gorca' "$root/usr/lib/systemd/user/$u" \
                        || bad "$u: ExecStart does not use /usr/bin/gorca"
                fi
            done
            if [ -f "$root/usr/lib/systemd/user/gorca.service" ]; then
                grep -q '^ExecStart=/usr/bin/gorca --speech=auto --impersonate-orca$' "$root/usr/lib/systemd/user/gorca.service" || bad "gorca.service ExecStart mismatch"
                grep -q '^ExecStart=/usr/bin/gorca --identity-helper$' "$root/usr/lib/systemd/user/gorca-identity.service" || bad "gorca-identity.service ExecStart mismatch"
                grep -q '^ExecStart=/usr/bin/gorca-fallback$' "$root/usr/lib/systemd/user/gorca-fallback.service" || bad "gorca-fallback.service ExecStart mismatch"
            fi
            need_file usr/lib/udev/rules.d/70-gorca-cpu-dma-latency.rules "udev rule"
            need_file usr/share/gnome-shell/extensions/gorca-helper@gorca/metadata.json "shell extension metadata"
            need_file usr/share/gnome-shell/extensions/gorca-helper@gorca/extension.js "shell extension js"
            need_file usr/share/gnome-shell/extensions/gorca-helper@gorca/helper.js "shell extension helper"
            need_file usr/share/man/man1/gorca.1.gz "man page"
            if [ -f "$root/usr/share/doc/gorca/README.md" ] || [ -f "$root/usr/share/doc/gorca/README.md.gz" ]; then
                ok "README: /usr/share/doc/gorca/README.md(.gz)"
            else bad "README missing under /usr/share/doc/gorca/"; fi
            if [ -f "$root/usr/share/doc/gorca/CHANGELOG.md" ] || [ -f "$root/usr/share/doc/gorca/CHANGELOG.md.gz" ] || [ -f "$root/usr/share/doc/gorca/changelog.gz" ]; then
                ok "CHANGELOG: upstream changelog under /usr/share/doc/gorca/"
            else bad "CHANGELOG missing under /usr/share/doc/gorca/"; fi
            need_file usr/share/doc/gorca/copyright "copyright"
            need_file usr/share/doc/gorca/THIRD-PARTY-LICENSES.html "third-party notices"
            sounds=$(find "$root/usr/share/gorca/sounds/default" -maxdepth 1 -name '*.wav' -type f 2>/dev/null | wc -l)
            [ "$sounds" -eq 71 ] && ok "cue sounds: 71" || bad "cue sounds: expected 71, found $sounds"
            # helper path contract from /usr/bin/gorca: ../libexec/gorca/gorca-braille-helper
            [ -d "$root/usr/bin" ] && [ -d "$root/usr/libexec/gorca" ] || bad "package lacks libexec directory for helper resolution"
            if [ -e "$root/etc/xdg/autostart/orca-autostart.desktop" ]; then
                ok "takeover autostart entry present (0.9d2 sources included)"
                need_file usr/libexec/gorca/screen-reader-autostart "takeover dispatcher"
                [ -f "$ctrl/preinst" ] && [ -x "$ctrl/preinst" ] \
                    && ok "takeover preinst installed" || bad "takeover preinst missing/non-executable"
                [ -f "$ctrl/postrm" ] && [ -x "$ctrl/postrm" ] \
                    && ok "takeover postrm installed" || bad "takeover postrm missing/non-executable"
                if [ -f "$ctrl/conffiles" ] && grep -q '^/etc/xdg/autostart/orca-autostart.desktop$' "$ctrl/conffiles"; then
                    bad "takeover autostart entry must not be a conffile"
                else
                    ok "takeover autostart entry is not a conffile"
                fi
                grep -q 'dpkg-divert --package gorca --add --rename' "$ctrl/preinst" \
                    && ok "preinst registers dpkg-divert takeover" || bad "preinst lacks dpkg-divert --add --rename"
                grep -q 'dpkg-divert --package gorca --remove --rename' "$ctrl/postrm" \
                    && ok "postrm reverses dpkg-divert takeover" || bad "postrm lacks dpkg-divert --remove --rename"
            else
                say "note takeover autostart/dispatcher not shipped in this build (0.9d2 owns them)"
            fi
            ;;
        gorca-braille-helper)
            [ "$(field "$deb" Architecture)" = amd64 ] || bad "$name: Architecture must be amd64"
            deps=$(field "$deb" Depends); recs=$(field "$deb" Recommends); sug=$(field "$deb" Suggests)
            has_dep "$deps" '^libc6 \(>= 2\.39\)$' || bad "$name: Depends lacks libc6 (>= 2.39)"
            has_dep "$deps" '^libgcc-s1$' || bad "$name: Depends lacks libgcc-s1"
            for lib in 'libbrlapi0\.8' 'liblouis20' 'liblouis-data'; do
                if has_dep "$deps" "^$lib"; then bad "$name: $lib must not be a hard Depends"; fi
                if printf '%s' "$recs" | grep -Eq "$lib"; then :; else bad "$name: Recommends lacks $lib"; fi
            done
            printf '%s' "$sug" | grep -q 'brltty' || bad "$name: Suggests lacks brltty"
            need_exec usr/libexec/gorca/gorca-braille-helper "braille helper"
            if [ -x "$root/usr/libexec/gorca/gorca-braille-helper" ]; then
                readelf -l "$root/usr/libexec/gorca/gorca-braille-helper" 2>/dev/null | grep -q INTERP \
                    && ok "helper has PT_INTERP (dynamic)" || bad "helper is static"
                readelf -d "$root/usr/libexec/gorca/gorca-braille-helper" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6' \
                    && ok "helper links libc.so.6" || bad "helper does not link libc.so.6"
            fi
            ;;
        gorca-webbridge)
            [ "$(field "$deb" Architecture)" = amd64 ] || bad "$name: Architecture must be amd64"
            deps=$(field "$deb" Depends); sug=$(field "$deb" Suggests)
            if printf '%s\n' "$deps" | tr ',' '\n' | grep -Eq '^ *libc6( |$)'; then
                bad "$name: Depends must not require libc6 (static host)"
            else
                ok "webbridge package has no libc6 dependency (static host)"
            fi
            printf '%s' "$sug" | grep -q 'firefox' || bad "$name: Suggests lacks firefox"
            printf '%s' "$sug" | grep -q 'chromium\|google-chrome' || bad "$name: Suggests lacks chromium"
            if [ -e "$ctrl/postinst" ] || [ -e "$ctrl/preinst" ] || [ -e "$ctrl/postrm" ] || [ -e "$ctrl/prerm" ]; then
                bad "$name: must not ship maintainer scripts (no post-install per-user manifests)"
            else
                ok "webbridge package ships no maintainer scripts"
            fi
            if dpkg-deb -c "$deb" | grep -Eq 'NativeMessagingHosts|native-messaging-hosts|\.mozilla|/home/'; then
                bad "$name: contains per-user native-messaging manifest paths"
            else
                ok "webbridge package contains no per-user browser manifest paths"
            fi
            need_exec usr/libexec/gorca/gorca-webbridge "Web Bridge native host"
            if [ -f "$root/usr/libexec/gorca/gorca-webbridge" ]; then
                if readelf -l "$root/usr/libexec/gorca/gorca-webbridge" 2>/dev/null | grep -q INTERP; then
                    bad "Web Bridge host has PT_INTERP (not static)"
                else
                    ok "Web Bridge host is static (no PT_INTERP)"
                fi
                if readelf -d "$root/usr/libexec/gorca/gorca-webbridge" 2>/dev/null | grep -q NEEDED; then
                    bad "Web Bridge host has shared library NEEDED"
                else
                    ok "Web Bridge host has no NEEDED"
                fi
                if command -v upx >/dev/null 2>&1 && upx -t "$root/usr/libexec/gorca/gorca-webbridge" >/dev/null 2>&1; then
                    bad "Web Bridge host is UPX-packed"
                else
                    ok "Web Bridge host is not UPX-packed"
                fi
            fi
            for browser in chromium firefox; do
                for f in manifest.json background.js content.js; do
                    need_file "usr/share/gorca/webbridge/$browser/$f" "gorca-web $browser $f"
                done
            done
            if [ -d "$root/usr/share/gorca/webbridge" ]; then
                if python3 -I - "$root/usr/share/gorca/webbridge" <<'PY'
import json, os, sys
root = sys.argv[1]
assert sorted(os.listdir(root)) == ["chromium", "firefox"], os.listdir(root)
for browser in ("chromium", "firefox"):
    bdir = os.path.join(root, browser)
    assert sorted(os.listdir(bdir)) == ["background.js", "content.js", "manifest.json"], os.listdir(bdir)
    for f in os.listdir(bdir):
        p = os.path.join(bdir, f)
        assert os.path.isfile(p) and os.path.getsize(p) > 0, p
    m = json.load(open(os.path.join(bdir, "manifest.json"), encoding="utf-8"))
    assert m.get("manifest_version") == 3, browser
    assert m.get("name") == "gorca-web" and m.get("version"), browser
    if browser == "chromium":
        assert m.get("key") and m.get("background", {}).get("service_worker"), browser
    else:
        assert m.get("browser_specific_settings", {}).get("gecko", {}).get("id") == "gorca-web@gorca.local", browser
        assert m.get("background", {}).get("scripts"), browser
PY
                then ok "gorca-web manifests valid for chromium and firefox (MV3)"; else bad "gorca-web extension assets invalid"; fi
            fi
            ;;
        gorca-settings)
            [ "$(field "$deb" Architecture)" = all ] || bad "$name: Architecture must be all"
            deps=$(field "$deb" Depends)
            for req in '^python3$' '^python3-gi$' '^gir1\.2-gtk-4\.0$' '^gir1\.2-adw-1$' '^python3-dbus$'; do
                has_dep "$deps" "$req" || bad "$name: Depends lacks $req"
            done
            [ "$(field "$deb" Multi-Arch)" = foreign ] || bad "$name: Multi-Arch must be foreign"
            need_exec usr/bin/gorca-settings "settings launcher"
            need_file usr/lib/gorca/settings/gorca_settings/__init__.py "settings package"
            need_file usr/lib/gorca/settings/gorca_settings/app.py "settings app.py"
            need_file usr/lib/gorca/settings/i18n/en.msg "settings i18n en"
            need_file usr/lib/gorca/settings/i18n/ru.msg "settings i18n ru"
            need_file usr/lib/gorca/settings/org.gorca.Control1.xml "Control1 XML"
            need_file usr/share/applications/org.gorca.Settings.desktop "settings desktop entry"
            need_file usr/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg "settings icon"
            [ -d "$root/usr/lib/gorca/settings/tests" ] && bad "settings tests must not ship"
            ;;
        gorca-doc)
            [ "$(field "$deb" Architecture)" = all ] || bad "$name: Architecture must be all"
            need_file usr/share/doc/gorca-doc/html/en/index.html "guide en index"
            need_file usr/share/doc/gorca-doc/html/en/commands.html "guide command reference"
            need_file usr/share/doc/gorca-doc/html/en/quick-reference.html "guide quick reference"
            need_file usr/share/doc/gorca-doc/html/ru/index.html "guide ru index"
            need_file usr/share/doc/gorca-doc/copyright "copyright"
            ;;
        gorca-archive-keyring)
            [ "$(field "$deb" Architecture)" = all ] || bad "$name: Architecture must be all"
            need_file usr/share/keyrings/gorca-archive-keyring.gpg "binary keyring"
            need_file usr/share/keyrings/gorca-archive-keyring.asc "ASCII keyring"
            if [ -f "$root/usr/share/keyrings/gorca-archive-keyring.gpg" ]; then
                gpg --batch --no-default-keyring --keyring "$root/usr/share/keyrings/gorca-archive-keyring.gpg" --list-keys >/dev/null 2>&1 \
                    && ok "archive keyring contains a public key" || bad "archive keyring is unusable"
            fi
            ;;
    esac
done

if [ "$fail" -ne 0 ]; then
    echo "verify-debs: FAILED ($fail checks)" >&2
    exit 1
fi
say "verify-debs: PASS"
