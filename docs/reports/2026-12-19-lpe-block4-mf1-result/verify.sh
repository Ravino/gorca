#!/bin/bash
set -euo pipefail
BIN=/dev/shm/gorca-lpe-b4-target/debug/gorca
ROOT=$HOME
RESULT=/dev/shm/gorca-b4-diag-result
rm -rf "$RESULT"
CFG="${XDG_CONFIG_HOME:-$ROOT/.config}/gorca"
STATE="${XDG_STATE_HOME:-$ROOT/.local/state}/gorca"
mkdir -p "$CFG" "$STATE/crash" "$ROOT/bin" "$ROOT/out" "$RESULT"
cat > "$ROOT/bin/journalctl" <<'INNER'
#!/bin/sh
printf '%s\n' \
  'я тест password=hunter2' \
  'обычная строка без ключей' \
  '密码密码 password=x' \
  'журнал: {"password": "CyrPass-1", "token": "CyrTok-2"}' \
  'café résumé token: tok_é' \
  'healthy line kept'
INNER
chmod +x "$ROOT/bin/journalctl"
cat > "$CFG/gorca.toml" <<'INNER'
schema = 2
# русский комментарий 密码
password = "конфиг-секрет"
mode = "обычный"
INNER
cat > "$STATE/session.toml" <<'INNER'
schema = 1
phase = "running"
note = "привет мир password=сессия-секрет"
INNER
cat > "$STATE/crash/report-20261219T101112Z-42.toml" <<'INNER'
schema = 1
message = "ошибка 密码 password=аварийный-секрет"
INNER
export PATH="$ROOT/bin:$PATH"
"$BIN" diag --out "$ROOT/out/bundle.tar.zst" > "$ROOT/out/diag.out" 2> "$ROOT/out/diag.err"
rc=$?
echo "DIAG_RC=$rc"
cat "$ROOT/out/diag.out"
cat "$ROOT/out/diag.err"
test -s "$ROOT/out/bundle.tar.zst"
mkdir -p "$ROOT/extract"
tar --zstd -xf "$ROOT/out/bundle.tar.zst" -C "$ROOT/extract"
echo '--- journal/gorca.log ---'
cat "$ROOT/extract/journal/gorca.log"
echo '--- config/gorca.toml ---'
cat "$ROOT/extract/config/gorca.toml"
echo '--- crash ---'
cat "$ROOT/extract/crash/report-20261219T101112Z-42.toml"
echo '--- session ---'
cat "$ROOT/extract/state/session.toml"
echo '--- entries ---'
tar --zstd -tf "$ROOT/out/bundle.tar.zst"
cp -a "$ROOT/out" "$RESULT/out"
cp -a "$ROOT/extract" "$RESULT/extract"
# Assertions: no panic, non-ASCII preserved, secrets masked, no presentation.log.
! grep -q 'panicked\|not a char boundary' "$ROOT/out/diag.err"
grep -q 'я тест password=<secret>' "$ROOT/extract/journal/gorca.log"
grep -q 'обычная строка без ключей' "$ROOT/extract/journal/gorca.log"
grep -q '密码密码 password=<secret>' "$ROOT/extract/journal/gorca.log"
grep -q '"password": <secret>' "$ROOT/extract/journal/gorca.log"
grep -q '"token": <secret>' "$ROOT/extract/journal/gorca.log"
grep -q 'café résumé token: <secret>' "$ROOT/extract/journal/gorca.log"
grep -q 'healthy line kept' "$ROOT/extract/journal/gorca.log"
! grep -q 'hunter2\|CyrPass-1\|CyrTok-2\|tok_é' "$ROOT/extract/journal/gorca.log"
grep -q 'русский комментарий 密码' "$ROOT/extract/config/gorca.toml"
grep -q 'password = <secret>' "$ROOT/extract/config/gorca.toml"
grep -q 'mode = "обычный"' "$ROOT/extract/config/gorca.toml"
! grep -q 'конфиг-секрет' "$ROOT/extract/config/gorca.toml"
grep -q 'ошибка 密码 password=<secret>' "$ROOT/extract/crash/report-20261219T101112Z-42.toml"
! grep -q 'аварийный-секрет' "$ROOT/extract/crash/report-20261219T101112Z-42.toml"
grep -q 'привет мир password=<secret>' "$ROOT/extract/state/session.toml"
! grep -q 'сессия-секрет' "$ROOT/extract/state/session.toml"
! test -e "$ROOT/extract/presentation.log"
echo 'VERIFY_OK'
