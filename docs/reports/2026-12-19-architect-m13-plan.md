# M13 implementation plan — speech completeness: dictionaries, symbol tables, cues

Date: 2026-12-19. Author: architect. Status: plan for the 0.2 Alpha 2 speech layer
(`docs/reports/2026-12-18-architect-anamnesis-roadmap.md`). Decisions and rationale:
`docs/adr/0017-pronunciation-and-symbol-dictionaries.md` (Proposed). Scope: speech-dispatcher
compatibility backend first, voicego later; no settings GUI (M14) and no `Mode::Chooser`/
`Prompt` (M15a) — dictionaries are usable through config files and `gorca dict` now; no 8 h /
72 h soaks; backward compatibility not required.

## 1. Starting point on `main` (verified 2026-12-19)

| Area | Today | Gap M13 closes |
|---|---|---|
| Symbol tables | `crates/gorca-speech/src/symbols.rs`: `Lang { En, Ru }`, `Table::of`, embedded `data/symbols-{en,ru}.dic`, NVDA levels/preserve/complex rules; selected from `speech.language` only; `Verbalizer::unit` + `Reader::symbolize`; server `SET self PUNCTUATION none` | BCP-47 tags, `ru-ru → ru → en` fallback, layered shipped/extension/user tables, user `.dic` hot reload, per-run language |
| Dictionaries | none | D1 temp → D2 profiles → D3 voice → D4 user → D5 extensions → D6 shipped; bounded matcher; silence guard; import/export; live reload |
| Verbaliser | `VerbalizeOpts { punct, caps, lang: Lang }` (Copy); `unit`/`spell`; `lang::runs` splits an `Utterance` for the lane | `SpeechLang`, `TextRuntime` in opts, run splitter reused per text, dictionary chain before symbol pass, DR-1 exclusions |
| Speech delivery | `Verbalized { text, lang, pitch_delta, cue }`; plain UTF-8 bodies to SSIP and voicego; no SSML/prosody | unchanged: dictionary/symbol output is plain text; `PUNCTUATION none` stays |
| Capitals | `speech.caps` list; pitch + word work; `sound` accepted with warning (`load.rs:591-636`), `Verbalized::cue` / `sound_icons` false on real backends | `CueId::Capital` via `ReaderEffect::Cue`, dropped at the lane unless `CueSupport::Overlap`; never delays or speaks a word; warning reworded |
| Cues | `CueId` 5 variants, `ALL: [CueId;5]`, u32 `bit()`; speech-dispatcher InStream stock icons at `notification` priority; voicego `None` until `SOUND_THEME`; CC0 theme in `packaging/sounds/default`; `--no-cues` | ModeBrowse/ModeFocus/Error/Capital/LockOn/LockOff/Indent(u8)/ProgressTick(u8); exact membership; stock-icon palette; theme WAVs for every name; `sounds.*` settings |
| Indentation / progress | auto-indent after Return (`indent_phrase`); no line-navigation reporting; Shell `BackgroundMsg::LevelChanged`; ProgressBar role exists | `text.tab_width`, `report.indentation`, `report.progress`, shared `indent::measure`, tracker with 1/s limit, tones via cues |
| Config / CLI | `SCHEMA = 2`; no `[sounds]`; `gorca config|plugin|diag|input|safe-mode`; no `gorca dict` | schema 3 + migration + fixture; profile `[[dictionary]]`; extension `[[dictionary]]`/`[[symbols]]`; `gorca dict`; `speech.dictionaries_toggle`, `report.indentation_cycle`, `report.progress_cycle` |
| Constraints | speech-dispatcher now; refs offloaded; PR-7/9/12; silence is a safety bug | all layers/limits guarded; text-only delivery; no third-party data shipped |

Host measurements used by the cue mapping (2026-12-19, read-only `wave` scan of
`/usr/share/sounds/sound-icons`): about 15 stock files are under 300 ms (`capital` 34.8 ms,
`percussion-10` 34.8 ms, `cembalo-10` 122 ms, `percussion-12` 129 ms, `cembalo-3` 131 ms,
`empty-text` 159 ms, `cembalo-11` 170 ms, `percussion-50` 215 ms, `chord-7` 231 ms,
`percussion-28`/`hash` 259 ms, `pisk-up.wav`/`left-round-bracket` 256 ms,
`cockchafer-gentleman-1` 277 ms). This is enough for the discrete cues plus a quantised tone
palette, not for 48 pitched tones on InStream.

## 2. File ownership (disjoint)

**Arm A — speech engine (`speech-engine`):**
- `crates/gorca-speech/src/{dict.rs | dict/{mod,parse,compile,apply,guard}.rs}` (new),
  `crates/gorca-speech/src/{symbols.rs, pipeline.rs (new), verbalize.rs, lang.rs, lib.rs}`,
  `crates/gorca-speech/src/dict_tests.rs` or `tests/dict.rs` (new),
  `crates/gorca-speech/data/dict/{en,ru}.toml` (new), `crates/gorca-speech/data/symbols-*.dic`
  (kept/edited), `crates/gorca-speech/Cargo.toml`.
- Workspace `Cargo.toml`: only the `[workspace.dependencies]` lines `aho-corasick`,
  `unicode-normalization` (both already in the offline registry cache; `regex` already there)
  and `gorca-text` added to `gorca-speech`'s crate dependencies.
- `crates/gorca-text/src/seg.rs`: expose `is_word_char(c) -> bool` (one public wrapper over the
  existing `class` rule; no behaviour change).

**Arm B — integration (`core`):**
- `crates/gorca-config/src/{settings.rs, load.rs, patch.rs, save.rs}` and
  `crates/gorca-config/src/profiles/{file.rs, ext_manifest.rs, build.rs}`,
  `crates/gorca-config/tests/fixtures/*` (schema 2 fixture for migration), tests in
  `crates/gorca-config/src/*`.
- `crates/gorca-i18n/catalog/{en,ru}/*.msg` (append; ru kept complete), `xtask/strings.allow`
  only if a genuinely non-prose literal is added.
- `crates/gorca-core/src/text/mod.rs` (`verbalize_opts`, `symbolize`),
  `crates/gorca-core/src/commands/{state.rs, handlers.rs, table.rs}`,
  `crates/gorca-core/src/reader.rs` (focus/scope hooks; settings message dispatch).
- `crates/gorca-daemon/src/{config_task.rs, cli.rs, main.rs, lib.rs, dict_cli.rs (new)}`,
  `crates/gorca-daemon/Cargo.toml` (no new crate deps expected), `docs/config-reference.md`.
- Tests in `crates/gorca-core/src/commands/tests/`, `crates/gorca-core/src/text/tests.rs`,
  `crates/gorca-daemon/src/config_task.rs` / `tests/` (new).

**Arm C — cues and feedback (disjoint files; can be a third worker or B after S-5):**
- `crates/gorca-output-api/src/cue.rs` (CueId extension; `lib.rs` export only if a new type is
  added), `crates/gorca-speech-ssip/src/{lib.rs, lower.rs}`,
  `crates/gorca-speech-voicego/src/lib.rs`.
- `crates/gorca-speech/src/{lane.rs, cue.rs, fake.rs}`: the capital-overlap gate in
  `pump_cues` and cue tests (arm A does not touch these files).
- `crates/gorca-text/src/{indent.rs (new), lib.rs}` and
  `crates/gorca-core/src/feedback.rs (new)` / `progress.rs (new)`; cue producers in
  `crates/gorca-core/src/{quick.rs, browse/mod.rs, present/*}` and the indentation hook at the
  line-presentation call sites (`text/mod.rs`, `terminal.rs`, `browse/present.rs`,
  `review/commands.rs`) — `text/mod.rs` is shared with arm B: B owns it until S-5 merges, then C
  adds the small hook (or B applies the agreed hook in S-5).
- `packaging/sounds/default/*.wav` and `README.md`, `tools/gen-cue-sounds.py`.

**Arm D — validation (perf-engineer, test-engineer, tech-writer, reviewer):** `crates/gorca-bench/
benches/{dict,cues}.rs`, `tests/` private-session scenario scripts,
`docs/plan/checklists/M13.md` (en/ru columns), review fix round.

Shared-file rule: only the owner listed touches a file; an interface change needed across arms
goes through the frozen types in ADR-0017 §2.6 or a function in the owner's crate. The
orchestrator serialises `crates/gorca-core/src/text/mod.rs` (B S-5 → C S-7) and
`crates/gorca-daemon/src/lib.rs` (B owns; C asks for the `CueId::theme_names()` adaptation or
does it in S-6 before B's S-5 daemon edit — orchestrator picks order). Do not add crates.

## 3. Slices

### S-1 — dictionary engine core (Arm A, ~2.5 days)
No dependency; start first. Files: `gorca-speech/src/dict/**`, `data/dict/`, workspace deps.
- Types (frozen for S-3/S-5): `RuleKind { Anywhere, Word, Prefix, Suffix, Regex }`, `Rule { id,
  kind, pattern, replace, case, lang }`, `Limits` (ADR §2.3 DF-2), `CompiledLayer`, `DictSet`,
  `Source`, `DictDiag { file, line, rule, kind, message }`, `parse_file(text, source) ->
  ParsedFile { rules, diags }`, `compile_rules(&[Rule], &Limits) -> Result<CompiledLayer,
  DictDiag>`, `check_silence(&CompiledLayer, &ProbeCorpus)`, `apply_layer(layer, tag, text) ->
  Cow<str>` or buffer-based.
- Compiler: two Aho-Corasick automata per layer (case-sensitive and folded) or one per case
  mode; `regex::RegexBuilder` with `size_limit(64 KiB)`, `case_insensitive(!case)`,
  `unicode(true)`, reject patterns matching empty; NFC-normalise patterns; language buckets
  (all + each tag) built at compile.
- Matcher: leftmost-longest DM-2 with boundary check on original scalars via
  `gorca_text::is_word_char`; folded offset map (§2.4); regex capture expansion; no intra-layer
  chaining; output caps and candidate budget; counters.
- Guard: built-in probe corpus per language (short words/sentences, en + ru ~2 KiB each in
  `data/dict/probes-*.txt` or compiled in), DM-5 rule/layer rejection.
- Shipped D6: `data/dict/en.toml`, `data/dict/ru.toml` authored fresh — camelCase split and
  letter/digit split (regex rules with captures, e.g. `([a-z])([A-Z])` → `$1 $2`, boundaries
  via captures without lookaround) and a small abbreviation list; no third-party text.
- Tests: parse diagnostics per rule/line, schema >1, limits, control chars, empty-match,
  language filter, kinds/boundaries (Latin/Cyrillic/`_`/marks/punctuation), case folding,
  captures, wildcard, leftmost-longest and tie-breaks, no intra-layer chain, guard, caps,
  proptest/fuzz arbitrary UTF-8 never panics and cursor progress. Timing of D1 is measured in
  S-8 (no flaky timing unit test).
- Done when `cargo test -p gorca-speech dict` and `cargo clippy -p gorca-speech --all-targets --
  -D warnings` pass and the API compiles against S-2/S-3 stubs.

### S-2 — generalised symbol tables and `SpeechLang` (Arm A, ~2 days)
Depends on S-1 (uses NFC/folding helpers; can share buffer code).
Files: `gorca-speech/src/{symbols.rs, lang.rs}` (or `SpeechLang` in `symbols.rs`), data.
- `SpeechLang { tag, catalog: gorca_i18n::Lang }` with `From<gorca_i18n::Lang>`, normalized tag
  via `lang::normalize_tag`, catalog fallback English.
- `SymbolTables::build(&SymbolLayers)`; layer overlay S0 (empty slot), S1 shipped per tag, S2
  extension per tag, S3 user per tag; fallback chain `[full, prefix..., en]`; overlay order of
  §2.5 SY-3; `table_for(tag) -> &Table` with a small cache (OnceLock/RwLock-free build at
  snapshot time; unknown tags get `en` merged with their own files).
- Tab parser for user/extension/NVDA files: line diagnostics, section headers ignored,
  unknown `@` rules counted, `@word.*`/`@level.*` ignored with diagnostic; ten fixed complex
  rules kept with override-only names/level/preserve; existing `Table::process`, `Level`,
  `Preserve`, `char_name`, `level_*`, `char_name` API preserved; UI words via `catalog`.
- Keep the existing en/ru tests passing on the shipped tables (adapt `Lang::En` constructors to
  `SpeechLang::from`); add overlay/fallback/mixed-tag tests.
- Done when the punctuation/symbol suite passes unchanged in behaviour and new property tests
  match a Python oracle of the overlay specification.

### S-3 — text pipeline and `VerbalizeOpts` extension (Arm A, ~2 days)
Depends on S-1, S-2.
Files: `gorca-speech/src/{pipeline.rs, verbalize.rs, lang.rs, lib.rs}`.
- `lang::split_runs(text, base_tag, plan)` extracted from `runs()` (the `Utterance` function
  calls it per segment; identical results to today, existing M12 tests untouched).
- `DictScope`, `TextSnapshot`, `TextRuntime` (§2.6); `Verbalizer::unit`/`spell` signatures
  unchanged; `VerbalizeOpts { punct, caps, lang: SpeechLang, text: Option<Arc<TextRuntime>> }`
  (Clone, not Copy). `unit`: `How::Char` uses the run-tag table and returns the name (no
  dictionaries); `Word | Line | Text` split runs, apply D1–D6 per run (unless scope/enabled
  says off), then the run table's `process` at the level, join; `spell` uses the table/letters
  with no dictionaries. Normalise NFC + drop phantoms at the pipeline entry.
- Public helpers for the lane/tests: `apply_to_text(runtime, text, base_tag, how, punct) ->
  String` so B can use the same path in `Reader::symbolize` and presenters.
- Tests: DR-1 exclusions (Char, spell, typed/key echo), no double processing when output is a
  `Said` segment, per-script/segment runs with `LangPlan` voices and D3, dictionary before
  symbols ("C++" rule and symbol naming), NFC/phantom handling, empty/blank behaviour.
- Done when `cargo test -p gorca-speech` passes and B can build against the frozen types.

### S-4 — settings schema 3, profile/extension dictionary acceptance, catalog (Arm B, ~1.5 days)
No dependency; start in parallel with A.
Files: `gorca-config/src/{settings.rs, load.rs, patch.rs, profiles/file.rs,
profiles/ext_manifest.rs}`, fixtures, `gorca-i18n/catalog/{en,ru}/*.msg`.
- `SCHEMA = 3`; `migrate_2_to_3` pure stamping migration + v2 fixture (comments/unknown keys
  kept); profile files accept `schema = 3` and continue to load older.
- New keys and types: `SpeechSettings.dictionaries: bool` (Base); `SoundSettings { enabled,
  mode, error, lock_keys }` with enum `SoundMode { Speech, Both, Cue, Off }` (`sounds.enabled`
  Base, modes Focus vendor); `IndentationReport { Off, Speech, Tones, Both }` and
  `ProgressReport { Off, Speech, Tone, Both }` on `ReportSettings` (Focus vendor);
  `TextSettings.tab_width: u8` 1..32 (Focus vendor). Update `classify`, defaults, overlay/
  patch/load/save, `SettingType`, and the per-key description table for `print-default`.
- Profile file parser: `[[dictionary]]` array preserved/handed to the dictionary loader (not a
  PK-1 unknown key); rules validated by the speech parser in S-5; a profile file with a bad
  `[[dictionary]]` rule keeps its settings and reports the rule diagnostic.
- Extension manifest: parse `[[dictionary]] { file, lang? }` and `[[symbols]] { file }` with
  path/format/limit validation (relative, no `..`, regular file, ≤ 8 entries each); exposed on
  `ExtContribution` for the config task. Manifest unknown-field behaviour unchanged.
- Catalog messages (en + ru): dictionaries on/off, command help for `speech.dictionaries_toggle`,
  `report.indentation_cycle`, `report.progress_cycle`, progress percent wording, any new error
  cue words; sound mode enum names are settings labels, not spoken.
- Tests: migration fixture v2→v3, round-trip with comments/unknowns; every new key default,
  parse, wrong type, range, classification matrix; profile acceptance; manifest validation;
  `cargo xtask strings` clean (new strings only in catalogs).
- Done when `cargo test -p gorca-config -p gorca-i18n` and `xtask strings` pass.

### S-5 — loader/watch, Reader integration, CLI (Arm B, ~3 days)
Depends on S-3 (API), S-4.
Files: `gorca-daemon/src/{config_task.rs, dict_cli.rs, cli.rs, main.rs, lib.rs}`,
`gorca-core/src/text/mod.rs`, `commands/{state.rs, handlers.rs, table.rs}`, `reader.rs`,
`docs/config-reference.md`, tests.
- Config task loader: read `dictionaries/default.toml`, `dictionaries/voice-*.toml`, profile
  files' `[[dictionary]]` arrays (from the profile texts already read), extension dictionary/
  symbol files (`ExtContribution`), user `symbols-*.dic`; parse and compile on `spawn_blocking`
  (500 ms wait budget, last-good on failure, dirty flag/retry); build `TextSnapshot`; send
  `SettingsMsg::Text(Arc<TextSnapshot>)` to the Reader; diagnostics to `settings.report_problems`
  and logs; watch `dictionaries/` and `symbols-*.dic` (50 ms debounce) plus existing profile/
  extension watches; own CLI/daemon atomic writes (temp + rename + 0600, symlink refusal, hash
  check).
- Reader: store `snapshot`, `temp_rules`, cached `Arc<TextRuntime>`; `verbalize_opts()` builds
  opts with `TextRuntime`; `symbolize` uses each segment's `lang` (utterance/default
  fallback); rebuild scope on focus/app change, profile snapshot `gen`, `speech.dictionaries`,
  suspend/safe-mode flags; keep `TextRuntime::default()`/`None` path when no snapshot; one-shot
  diagnostic notice path where existing settings diagnostics are reported.
- Commands: `speech.dictionaries_toggle` (implemented, unbound; Base edit to L5 + session
  overlay/save path, announcement), help ids; commands table entries. (`report.*_cycle` in S-7
  unless B does them here.)
- CLI `gorca dict` (hand-rolled parser like `cli.rs`): `list`, `check`, `add`, `remove`,
  `import`, `export`, `preview` (ADR §2.8); parser for NVDA rows/types/wildcards/Python
  translation and Orca GVariant/TSV; target resolution (`default`, `voice:<id>`,
  `profile:<id>`, `symbols:<tag>`); all-or-nothing write, silence guard, counts and diagnostics,
  exit codes; no daemon connection. `gorca config check` also validates dictionary/symbol files
  when present.
- Tests: loader parse/watcher/debounce/last-good/half-written files, D2b storm, 10k-rule
  import timing harness, CLI fixtures (NVDA types 0–6, Python lookaround/backref rejections,
  malformed lines, Orca GVariant/TSV, exports, hostile paths/voice ids/symlinks, import guard
  refusal leaves file untouched, hash refusal), Reader scope on focus/profile/suspend/safe
  mode/toggle, per-segment lang, DR-1 through `Reader::symbolize`, `print-default`.
- Done when `cargo test -p gorca-daemon -p gorca-core -p gorca-config` passes, `gorca dict`
  works from a dev build on fixtures, and a direct file edit reaches the Reader in ≤ 100 ms in
  a private run.

### S-6 — cue ids, backends, theme (Arm C, ~2 days)
Depends on S-4 only for key names (`sounds.enabled` read is S-7/daemon); can start in parallel
with S-1..S-3.
Files: `gorca-output-api/src/cue.rs`, `gorca-speech-ssip/src/{lib.rs, lower.rs}`,
`gorca-speech-voicego/src/lib.rs`, `gorca-speech/src/{lane.rs, cue.rs, fake.rs}`,
`packaging/sounds/default/*`, `packaging/sounds/default/README.md`, `tools/gen-cue-sounds.py`,
`gorca-daemon/src/lib.rs` (`resolve_sound_theme` adaptation, coordinate with B).
- `CueId` extension as ADR §2.9; `CueId::kinds()`, `CueId::theme_names()` (all files),
  `CueId::requires_overlap()`; replace u32 `bit()` uses in voicego/daemon with exact
  membership or a 128-bit set; `theme_cues` stays a list.
- SSIP: `ssip_icon` table (discrete cues distinct short stock files verified < 300 ms; tone
  cues quantised: Indent 6 buckets, ProgressTick 5 buckets); `icons_installed` checks the unique
  set for the advertised cue table; `CueSupport::InStream` only when module allowlist + all
  files exist; `lower` unchanged (`SET self PRIORITY notification` + `SOUND_ICON`).
- Lane: drop `CueId::Capital` unless `CueSupport::Overlap` (`cues_unplayable`), keep existing
  queue/dedup/gap/epoch/mute rules; voicego client sends new names only when theme lists them.
- `tools/gen-cue-sounds.py`: add `mode-browse`, `mode-focus`, `error`, `lock-on`, `lock-off`,
  `capital`, `indent-00..47` (40 ms, 220 Hz × 2^(step/24)), `progress-0..9` (10 ms ticks);
  deterministic CC0; regenerate `packaging/sounds/default`; README table; default-theme test
  iterates `theme_names()` (63 files, each < 300 ms, RMS/peak bounds checked).
- Tests: names unique, discrete stock file names distinct and under 300 ms, quantisation
  mapping in range, `icons_installed` with missing files, lane capital gating on None/InStream/
  Overlap, stale/queue/gap unchanged, voicego theme membership with parameterized names, mock
  server receipts.
- Done when `cargo test -p gorca-output-api -p gorca-speech-ssip -p gorca-speech-voicego
  -p gorca-speech -p gorca-daemon` passes and the theme test finds every file.

### S-7 — cue producers and reporting (Arm C or B, ~3 days)
Depends on S-6, S-4; S-5 for `text/mod.rs` sequencing.
Files: `gorca-text/src/{indent.rs, lib.rs}`, `gorca-core/src/{feedback.rs (new),
progress.rs (new), quick.rs, browse/mod.rs, present/*, text/mod.rs (hook only), terminal.rs,
browse/present.rs, review/commands.rs, commands/table.rs}`, catalog additions if any.
- Cue/word matrix helper for `sounds.mode|error|lock_keys` (`speech|both|cue|off`) with
  `CueSink::caps().audible` fallback (ADR CU-4) and `sounds.enabled`/safe-mode gating; emitted
  in the same Reader step as the word; `ReaderEffect::Cue` per event.
- Mode switch (`ModeWord` browse/focus announcements): word unless only cue; `CueId::ModeBrowse|
  ModeFocus`. Error notices (central error announcement helper): word/cue/off; `CueId::Error`.
  Lock keys (`quick.rs observe_locks`): existing words per setting + `LockOn/LockOff`.
  Capital: when `speech.caps` has `sound`, emit `CueId::Capital` in the same step as the
  capital char utterance (lane gates by overlap).
- Indentation (`gorca-text::indent::measure`): hook at line presentations (text line unit
  presentation, review line bounds, terminal line, browse line); state per focus/mode/doc,
  change only, blank ignored, >72 columns speech; `CueId::Indent(min(columns, 47))` and/or
  localized phrase; `report.indentation` values.
- Progress (`ProgressTracker` in `gorca-core/src/progress.rs`): focused ProgressBar/Meter
  value changes and Shell `BackgroundMsg::LevelChanged`; parse integer percent; 1/s per node;
  `report.progress` values; `CueId::ProgressTick`/speech; reset on focus/source loss.
- Commands `report.indentation_cycle`, `report.progress_cycle` (unbound; report toggle path;
  catalog help), and `gorca-daemon/src/lib.rs` wiring of `[sounds]`/`sounds.enabled` if not
  done in S-5.
- Tests: cue/word matrix exhaustive over values × sink caps (audible true/false) ×
  `sounds.enabled`/safe mode; mode rotation no-repeat preserved; lock words unchanged at
  default; capital cue step and lane drop; indentation state machine (change only, blank,
  tabs/tab_width, >72, reset); progress tracker rate limit/parse/indeterminate/reset; AC1
  dispatch measurement harness (bench in S-8); command table/presets no duplicate chords.
- Done when `cargo test -p gorca-core -p gorca-text` and `cargo test --workspace` pass and no
  new user-visible literal exists (`xtask strings`).

### S-8 — gates, e2e, docs, review (Arm D, ~2.5 days)
Files: `crates/gorca-bench/benches/{dict,cues}.rs` (new), `tests/` private-session scenario,
`docs/plan/checklists/M13.md`, `docs/config-reference.md` review, review reports.
- D1 bench: 1k literal + 100 regex rules per utterance p99 ≤ 50 µs; K2 Δp99 ≤ 0.2 ms with
  and without dictionaries (interleaved, load recorded, PR-10).
- D2 bench: 10k-rule NVDA import ≤ 1 s worker; file edit → snapshot applied ≤ 100 ms;
  profile dictionary ≤ 300 ms; D2b edit storm K2 unchanged.
- AC1/AC2b benches: Reader cue dispatch ≤ 20 µs; cue written to mock client within speech-lane
  budget (≤ 15 ms p99).
- SY1 corpus: en/ru/mixed-script symbol and dictionary cases, fallback oracle.
- Private-session e2e (no live desktop): CLI import on fixtures, live reload while a mock
  speech server records `SPEAK` text, symbol user file override, cue sequence on a mock
  speech-dispatcher client (no audio device), `--no-cues` fallback, safe mode.
- Checklist `docs/plan/checklists/M13.md` (en + ru columns) for the user; `config-reference`
  keys/paths/examples.
- Reviewer adversarial review + fix round; decision record already appended with the ADR.

Critical path with two workers: A S-1→S-2→S-3 (6.5 d); B S-4→S-5 (4.5 d) then cues S-6→S-7
(5 d) = ~9.5–10 d wall; with a third worker C, S-6 can start immediately and S-7 overlaps S-5,
bounded by A's 6.5 d plus e2e/review ≈ 8–9 d.

## 4. Exit criteria

1. Gates D1, D2, D2b, SY1, AC1, AC2b, CU green (ADR-0017 §5) on the quiet-host procedure;
   results kept with conditions (PR-10).
2. `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test
   --workspace`, `cargo xtask deps`, `cargo xtask strings`, `cargo xtask legacy` pass.
3. `gorca.toml` schema 2 migrates to 3 with a backup; old fixtures load; `gorca config check`
   reports dictionary/symbol diagnostics; `print-default` documents every new key.
4. User-testable in English and Russian with speech-dispatcher: edit a dictionary and hear
   the result live; import an NVDA dictionary and an Orca export via `gorca dict import`;
   edit `symbols-ru.dic` and hear the new name; toggle dictionaries; mode/error/lock cue
   setting; indentation speech and tones; progress tone; caps `sound` no longer warns as
   unimplemented and never delays or speaks a word; `--no-cues` and safe mode fall back to
   words.
5. No third-party dictionary or symbol data in the tree (shipped data self-written, CC0 theme
   generated); `sound-icons` only named.
6. Checklist `M13` passes both languages; reviewer round merged.

## 5. Risks and mitigations

- **Hot-path cost of regex rules (D1).** 100 regexes per utterance can approach 50 µs on long
  say-all chunks. Mitigation: bounded rule counts/sizes, linear-time regex, per-run application
  (not per scalar), no copy on non-match layers, D1 gate in S-8; if a realistic worst case
  (100 regex on a 400-scalar chunk) fails, the documented fallback is to lower the default
  regex limit or gate regex rules by anchor kind (still an ADR amendment, not silent change).
- **speech-dispatcher stock icon palette.** Only ~15 files under 300 ms; discrete cues take
  one each and tones share a 6/5-bucket palette. If a mapping file is missing on a host,
  `icons_installed` falls back to `CueSupport::None` (all cues become words), safe per ADR-0033
  but all-or-nothing. Document the palette and keep the exact file list in one table; check
  lengths in a unit test using recorded values.
- **InStream cues discarded while speech sounds.** With `sounds.mode = both` (or
  `report.indentation = both`) on speech-dispatcher the notification is dropped while the
  phrase speaks; users wanting a cue-only signal set `cue`/`tones`. Defaults stay `speech`;
  documented in config-reference. Voicego `SOUND_THEME`/Overlap later makes `both` audible.
- **Profile-file `[[dictionary]]` vs PK-1.** The parser must skip the array for settings and
  still enforce PK-1 on every setting key; tests for profile fixtures and save round-trips.
- **Voice file ids and import paths.** Server voice names and import paths are untrusted:
  PE-6 slug + exact `voice` field inside the file; CLI targets validated by
  `is_valid_file_id`/tag; symlinks/non-regular refused; atomic writes; hash refusal.
- **CLI and daemon both touch config files.** CLI is an explicit offline writer; daemon
  hot-reloads via inotify and never overwrites a changed file on its own save (hash rule).
  Tests cover interleaving; user docs say a save may refuse and ask to reload.
- **Double processing / DR-1 leakage.** The pipeline runs in `unit` and `symbolize` only;
  `Said` output is skipped by `symbolize`; tests cover typed/key echo, Char, spell, word and
  line paths, and dictionary-before-symbol ordering.
- **Untrusted extension data / hostile regex.** Bounds + linear-time regex + NFC + silence
  guard + output caps; fuzz/proptest; extension data loads only for matching enabled
  extensions; diagnostics never fatal.
- **`CueId` growth beyond 32 variants.** u32 bitmask replaced by exact membership/128-bit set
  in voicego and daemon; default-theme test iterates `theme_names()`; grep for `CueId::ALL` and
  `.bit()` in the slice checklist.
- **Scope deferred from the M13 user-increment sentence.** Numbers/dates are engine-read;
  emoji/URL/path reading modes, CLDR S0 generation, `dict.add_current_word`/`dict.list`
  commands and CLI `--into temporary` are deferred (need M15a/M14 or Unicode data). Recorded in
  the ADR; 0.2 ladder scope does not depend on them. If the owner wants them in 0.2, they are a
  small follow-up slice (emoji/URL modes are a separate ADR-sized decision).
- **`VerbalizeOpts` no longer `Copy`.** Mechanical update of ~13 construction sites and uses;
  compile errors guide; no behaviour change with `text: None` except generalized symbols.
- **Owner questions:** none blocking. Optional confirmations for the owner (not required for
  implementation): defaults `sounds.mode/error/lock_keys = "speech"` (preserve current words
  until a cue-only user chooses it); `report.indentation/progress = "off"`; shipped D6
  abbreviation lists and the quantised InStream tone palette (6/5 buckets).
