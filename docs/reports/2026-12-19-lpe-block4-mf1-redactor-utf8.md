# Block 4 MF-1: UTF-8-safe diagnostics redactor (non-ASCII panic)

Date: 2026-12-19. Author: linux-platform-engineer. Scope: `docs/reports/2026-12-19-reviewer-block4.md`
MF-1 only. Files changed: `crates/gorca-diag/src/redact.rs`,
`crates/gorca-diag/tests/bundle.rs`, plus this report/result artifacts. No commit. No live
session, live bus or live gorca process was touched.

## Cause and fix

`secret_value_at` compared key prefixes with `rest[..key.len()]` on a UTF-8 `&str`; a non-ASCII
line whose first bytes cross byte 8 (or any key length) made `gorca diag` and daemon bundle tasks
panic (`end byte index 8 is not a char boundary`).

Changes in `crates/gorca-diag/src/redact.rs`:

- `secret_value_at` (now at :304) validates `i` is in range and a char boundary; matches keys on
  bytes with `bytes.get(key_start..key_end)` + `eq_ignore_ascii_case`, never on a `&str` slice;
  uses checked offsets for key/end calculations.
- `redact_secret_line` (:277) walks complete chars via `line.get(i..).chars().next()`, and
  `secret_value_at` verifies both returned `value_start` and `end` are char boundaries before
  returning. The unquoted `bearer`/`basic` check uses the byte slice, not a string slice.
- No byte-boundary assumption remains in the credential matcher; malformed ranges return `None`
  (the redactor stays total) instead of panicking.

## Regression tests

- `redact::tests::non_ascii_lines_redact_without_panicking`: Cyrillic (`я тест password=hunter2`,
  `привет мир и пароль`, `обычная строка без ключей`), CJK (`密码密码 password=x`), mixed
  Latin/accented (`café résumé token: tok_é`), quoted JSON keys after Cyrillic, non-ASCII
  password values and a mixed Cyrillic/CJK line with two secrets; asserts exact output and
  masking.
- `redact::tests::every_char_boundary_of_mixed_text_is_safe`: every char boundary of
  `"я тест 密码 café "` as a prefix/suffix, with no key, bare `password=secret`, and quoted JSON.
- `tests/bundle.rs::non_ascii_config_and_crash_are_redacted_without_panicking` (:431): bundle
  with Cyrillic/CJK config, session and crash report asserts secrets become `<secret>` while
  non-ASCII text survives.

## Verification

- `cargo fmt -p gorca-diag -- --check`: PASS. `cargo fmt --all -- --check`: PASS.
- `cargo test -p gorca-diag` (dedicated target `/dev/shm/gorca-lpe-b4-target`): 29 unit + 8
  integration tests PASS, 0 failed.
- `cargo clippy -p gorca-diag --all-targets -- -D warnings`: PASS.
- `cargo run -q -p xtask -- strings`: `ok (422 literals, 162 allowed)`.
- End-to-end `gorca diag` CLI check inside `tools/private-session.sh --no-display` (isolated
  HOME/XDG, fake `journalctl`, non-ASCII config/session/crash):
  - Built a debug `gorca` from a clean `git archive HEAD` plus the patched `gorca-diag` files
    (the live workspace `gorca-daemon` build was temporarily blocked by concurrent
    `gorca-core`/`gorca-speech` API edits, which were not touched).
  - `gorca diag --out ...` exited 0 with empty stderr; produced a 3305-byte bundle with 9
    entries (no `presentation.log`).
  - Journal rendered `я тест password=<secret>`, `обычная строка без ключей`,
    `密码密码 password=<secret>`, `журнал: {"password": <secret>, "token": <secret>}`,
    `café résumé token: <secret>`, `healthy line kept`.
  - Config/session/crash kept Cyrillic/CJK text and masked `конфиг-секрет`, `сессия-секрет`,
    `аварийный-секрет`; `diag.err` is empty.
  - Artifacts/script: `docs/reports/2026-12-19-lpe-block4-mf1-result/`.

## Risks / notes

- The fix is local to `gorca-diag`; no daemon/core/config files were edited. Concurrent M13
  workspace edits prevented a daemon build from the dirty tree; HEAD+patch build covers the
  CLI path because the daemon code is unchanged relative to HEAD.
- Other Block 4 must-fixes (MF-2/MF-3 in config/daemon) are outside this slice.
