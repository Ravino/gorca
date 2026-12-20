#!/usr/bin/python3
# org.gorca.ShellHelper v4 clipboard tests in the PRIVATE headless shell.
# Usage via run-as.sh: test_clipboard.py main|b|c
#   main: role d (capture+clipboard) full suite
#   b: role b (allow-listed, capture only) -> cap denial
#   c: role c (not listed) -> identity denial
import os, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ptestlib import *

W = os.environ['W']
HERE = os.path.dirname(os.path.abspath(__file__))
MODE = sys.argv[1] if len(sys.argv) > 1 else 'main'
R = Results()


def err(fn):
    try:
        return None, fn()
    except HelperError as e:
        return e, None


def shell_log():
    return open(os.path.join(W, 'shell.log')).read()


if MODE == 'b':
    R.check('B ping == 4', ping() == 4, str(ping()))
    R.check('B caps == [capture] (clipboard is opt-in, never implicit)', caps() == ['capture'], str(caps()))
    for nm, fn in [('SetClipboardText', lambda: set_clipboard('denied')),
                   ('GetClipboardText', get_clipboard)]:
        e, _ = err(fn)
        R.check(f'B {nm} -> AccessDenied (no clipboard cap)', e and e.name == 'AccessDenied', str(e))
    sys.exit(R.summary())

if MODE == 'c':
    for nm, fn in [('Ping', ping), ('SetClipboardText', lambda: set_clipboard('denied')),
                   ('GetClipboardText', get_clipboard)]:
        e, _ = err(fn)
        R.check(f'C unlisted {nm} -> AccessDenied', e and e.name == 'AccessDenied', str(e))
    sys.exit(R.summary())

# ---- main: role d (capture + clipboard) ------------------------------------------------------
R.check('D ping == 4', ping() == 4, str(ping()))
R.check('D capabilities carry capture+clipboard', caps() == ['capture', 'clipboard'], str(caps()))

# Empty clipboard is a primary outcome (empty string), not an error.
e, txt = err(get_clipboard)
R.check('empty clipboard reads as the empty string', e is None and txt == '', f'{e} {txt!r}')

# ---- round trips: ASCII, Cyrillic, astral, empty, canary -----------------------------------
CANARY = 'GORCA_CLIP_CANARY_7f3a'
for name, text in [
    ('ASCII', 'hello gorca clipboard'),
    ('Cyrillic', 'Привет, мир! Ёжик'),
    ('astral', 'a😀b𐐷c'),
    ('empty', ''),
    ('canary', CANARY),
]:
    set_clipboard(text)
    got = get_clipboard()
    R.check(f'round trip {name} (set then get)', got == text, f'got {len(got)} chars, want {len(text)}')

# ---- 4 MiB UTF-8 boundary and over-limit, no partial write ---------------------------------
LIMIT = 4 * 1024 * 1024
exact = 'a' * LIMIT
t0 = time.time()
set_clipboard(exact, timeout=15000)
got = get_clipboard(timeout=15000)
dt = time.time() - t0
R.check('exact 4 MiB set then get round trip', len(got) == LIMIT and got == exact,
        f'got {len(got)} in {dt:.2f}s')
del got, exact

set_clipboard('keep-me')
over = 'b' * (LIMIT + 1)
e, _ = err(lambda: set_clipboard(over, timeout=15000))
R.check('4 MiB + 1 byte -> Failed too-large:', e and e.name == 'Failed' and e.msg.startswith('too-large:'), str(e))
R.check('too-large leaves the old clipboard intact (no partial write)', get_clipboard() == 'keep-me')
del over

# Multi-byte text whose char count is under the limit but whose UTF-8 byte length is over it.
mb_over = 'я' * (LIMIT // 2 + 1)      # 2 bytes per char -> LIMIT + 2 bytes
e, _ = err(lambda: set_clipboard(mb_over, timeout=15000))
R.check('multibyte over the byte limit -> Failed too-large:', e and e.name == 'Failed' and e.msg.startswith('too-large:'), str(e))
R.check('multibyte too-large leaves the old clipboard intact', get_clipboard() == 'keep-me')
del mb_over

# A direct St.Clipboard write above the limit is refused by GetClipboardText (same bound).
shell_over = 'c' * (LIMIT + 1)
testprobe('SetClipboardText', '(s)', (shell_over,), timeout=15000)
e, _ = err(lambda: get_clipboard(timeout=15000))
R.check('GetClipboardText over 4 MiB -> Failed too-large:', e and e.name == 'Failed' and e.msg.startswith('too-large:'), str(e))
del shell_over
set_clipboard('keep-me')
R.check('after the over-limit read the clipboard is untouched', get_clipboard() == 'keep-me')

# ---- ClipboardOwnerChanged: another client's write and a direct St.Clipboard write --------
sub_conn, sid, events = subscribe_owner_changed()
time.sleep(0.3)
set_clipboard('owner-baseline')
time.sleep(0.2)
while GLib.MainContext.default().pending():
    GLib.MainContext.default().iteration(False)
events.clear()

p = subprocess.run([os.path.join(W, 'py-d'), os.path.join(HERE, 'clip_writer.py'), 'from-another-client'],
                   env=os.environ.copy(), capture_output=True, text=True, timeout=15)
R.check('another client (separate process) wrote through the helper', p.returncode == 0 and p.stdout.strip() == 'OK',
        (p.stdout + p.stderr).strip())
ok = wait_events(events, 1, 3)
R.check('ClipboardOwnerChanged arrives on another client\'s write', ok, str(events))
content_free = bool(events) and (events[0][4] is None or events[0][4].n_children() == 0)
R.check('ClipboardOwnerChanged carries no content', content_free, str(events[:1]))
R.check('clipboard holds the other client\'s text', get_clipboard() == 'from-another-client')

events.clear()
testprobe('SetClipboardText', '(s)', ('from-shell-direct',))
ok = wait_events(events, 1, 3)
R.check('ClipboardOwnerChanged arrives on a direct St.Clipboard write (not via helper)', ok, str(events))
R.check('direct St.Clipboard text is visible through GetClipboardText', get_clipboard() == 'from-shell-direct')
sub_conn.signal_unsubscribe(sid)
del sub_conn

# ---- locked session refusal ----------------------------------------------------------------
set_clipboard('before-lock')
testprobe('Lock')
time.sleep(0.25)
e, _ = err(lambda: set_clipboard('while-locked'))
R.check('locked SetClipboardText -> Failed locked:', e and e.name == 'Failed' and e.msg.startswith('locked:'), str(e))
e, _ = err(get_clipboard)
R.check('locked GetClipboardText -> Failed locked:', e and e.name == 'Failed' and e.msg.startswith('locked:'), str(e))
testprobe('Unlock')
time.sleep(0.25)
R.check('after unlock the helper works and the old clipboard is intact', get_clipboard() == 'before-lock')

# ---- general rate bucket (100/s, burst 200; pointer bucket untouched) -----------------------
time.sleep(2.2)     # refill after the calls above
okc = rate = other = 0
for _ in range(260):
    try:
        set_clipboard('r')
        okc += 1
    except HelperError as e:
        if e.msg.startswith('rate:'):
            rate += 1
        else:
            other += 1
R.check('general rate bucket: burst ~200 then Failed rate:', 195 <= okc <= 230 and rate >= 25 and other == 0,
        f'ok={okc} rate={rate} other={other}')
time.sleep(2.2)
R.check('after the burst the helper serves clipboard calls again', err(get_clipboard)[0] is None)

# ---- disable() leaves nothing dangling; clipboard is never cleared --------------------------
set_clipboard('survives-disable')
log_before = shell_log()
crit_before = sum(1 for l in log_before.split('\n') if 'CRITICAL' in l or 'JS ERROR' in l)
env = dict(os.environ, XDG_CONFIG_HOME=os.path.join(W, 'config'), GSETTINGS_BACKEND='keyfile')
subprocess.run(['gsettings', 'set', 'org.gnome.shell', 'enabled-extensions',
                "['mouse-probe@gorca','test-probe@gorca']"], env=env, check=True)
gone = wait_for(lambda: err(ping)[0] is not None, 6)
R.check('helper name disappears after disable', gone)
# Direct St.Clipboard writes while the helper is disabled must be harmless (handler disconnected).
testprobe('SetClipboardText', '(s)', ('while-disabled',))
time.sleep(0.2)
subprocess.run(['gsettings', 'set', 'org.gnome.shell', 'enabled-extensions',
                "['gorca-helper@gorca','mouse-probe@gorca','test-probe@gorca']"], env=env, check=True)
back = wait_for(lambda: err(ping)[0] is None and ping() == 4, 10)
R.check('helper comes back (v4) after enable', back)
R.check('clipboard content survives helper disable/enable (never cleared)', get_clipboard() == 'while-disabled')
sub2, sid2, events2 = subscribe_owner_changed()
time.sleep(0.3)
testprobe('SetClipboardText', '(s)', ('after-reenable',))
R.check('ClipboardOwnerChanged is live again after helper re-enable', wait_events(events2, 1, 3), str(events2))
sub2.signal_unsubscribe(sid2)
del sub2
log_after = shell_log()
crit_after = sum(1 for l in log_after.split('\n') if 'CRITICAL' in l or 'JS ERROR' in l)
R.check('disable/enable adds no CRITICAL / JS ERROR line', crit_after == crit_before, f'{crit_before} -> {crit_after}')

# ---- journal hygiene: no clipboard text, audit lines present -------------------------------
log = shell_log()
R.check('clipboard text never appears in the journal (canary)', CANARY not in log)
R.check('clipboard text never appears in the journal (round-trip strings)',
        all(s not in log for s in ['hello gorca clipboard', 'Привет', 'from-another-client',
                                   'from-shell-direct', 'keep-me', 'survives-disable', 'while-disabled', 'after-reenable']))
R.check('clipboard audit lines are rate-limited and content-free',
        'gorca-helper: clipboard set bytes=' in log and 'gorca-helper: clipboard get bytes=' in log)
sys.exit(R.summary())
