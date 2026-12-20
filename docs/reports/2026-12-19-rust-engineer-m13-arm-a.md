# M13 arm A (S-1 / S-2 / S-3) — implementation report

Date: 2026-12-19
Agent: rust-engineer
Scope: `docs/reports/2026-12-19-architect-m13-plan.md` S-1, S-2, S-3 and
`docs/adr/0017-pronunciation-and-symbol-dictionaries.md`; arm A files only. No commit made.

## 1. What landed

### S-1 — dictionary engine (`crates/gorca-speech/src/dict/`)

- `mod.rs`: public `RuleKind { Anywhere, Word, Prefix, Suffix, Regex }`,
  `Rule { id, kind, pattern, replace, case, lang }`, `Limits` (DF-2/DM-4 bounds),
  `Source` (`new/user/voice/profile/extension/temp/shipped`), `DiagKind`, `DictDiag`,
  `ParsedFile { rules, diags }` (`has_errors`), `CompiledLayer` (`rule_count`, `rule_ids`,
  `memory_bytes`, `limits`, `candidates_capped`, `output_capped`, `reset_counters`),
  `LayerSlot`, `DictSet` (`empty`, `Default` = compiled shipped, `set_*`,
  `add_extension_layer`, `select_layers`, `shipped_for`, `default_layer`, `voice_layer`,
  `profile_layer`, `extension_layers`, `chain_output_capped`, `layers_skipped`,
  `reset_counters`), and `MAX_CHAIN_LAYERS = 16`.
- `parse.rs`: `parse_file(&str, Source) -> ParsedFile`,
  `parse_profile_dictionary(&str, Source) -> ParsedFile`, `wildcard_to_regex`.
  Validates schema 1 (`schema > 1`, bad TOML, too many rules skip the whole file), defaults
  missing schema to 1, rejects unknown fields, wrong types, bad tags, control characters,
  newlines, empty patterns, limits, bad/empty-matching regexes, too many regexes; skips bad
  rules with per-rule line/id diagnostics; duplicate ids get a new id and a warning; writes
  messages as stable machine codes (`schema_unsupported:2`, `missing:match`, ...).
- `compile.rs`: NFC patterns, literal Aho-Corasick automata per bucket and case mode
  (`MatchKind::Standard`, `StartKind::Anchored`), bounded `regex::RegexBuilder`
  (`size_limit(64 KiB)`, `case_insensitive(!case)`, `unicode(true)`, `dot_matches_new_line(false)`,
  rejects empty matches), language buckets (`all` + normalized BCP-47 tags), memory estimate,
  `compile_rules<L: Borrow<Limits>>(&[Rule], L)` (accepts both `Limits` and `&Limits`),
  `compile_builtin` (parse + compile + silence guard).
- `apply.rs`: `apply_layer(&CompiledLayer, tag, &str) -> Cow<'_, str>`; deterministic
  leftmost-longest DM-2 (longest end, kind rank word > prefix/suffix > anywhere > regex, lowest
  rule index), boundaries on original scalars through `gorca_text::seg::is_word_char`, Unicode
  simple case folding with a scalar offset map (`İ` maps to its source scalar), regex capture
  expansion bounded by 1 KiB (`$0..$9`, `$name`, `${...}`, `$$`), DM-6 candidate budget
  `4×scalars+256`, DM-4 layer output cap `max(input+16 KiB, 2×input)`, input processed in the
  first 16 KiB with tail copied unchanged, no copy/match on no-match, folded buffer only when a
  folded rule exists, counters incremented on cap.
- `guard.rs`: `ProbeCorpus` (built-in en/ru probes, `push`, `entries`, `is_empty`) and
  `check_silence` (empty output or ≤10 % retained rejects with `dict_silence_guard:tag:out/in`).
- `data/dict/{en,ru}.toml`: authored shipped D6 rules (camelCase and letter/digit regex
  captures, abbreviation word rules, language-specific, no deletions).
- `data/dict/probes-{en,ru}.txt`: authored probe corpus (~2 KiB each).
- Workspace `Cargo.toml` adds `aho-corasick` (default features off, `std`, `perf-literal`) and
  `unicode-normalization` (default features off, `std`) to `[workspace.dependencies]`;
  `gorca-speech/Cargo.toml` adds `gorca-text`, `regex`, `toml_edit`, `aho-corasick`,
  `unicode-normalization`. `Cargo.lock` updated by cargo.
- `crates/gorca-text/src/seg.rs`: exposes `pub fn is_word_char(c: char) -> bool` using the
  existing word class (alphanumeric, `_`, marks); `class` now calls it.

### S-2 — symbol tables and `SpeechLang` (`crates/gorca-speech/src/symbols.rs`, `lang.rs`)

- `SpeechLang { tag: Arc<str>, catalog: gorca_i18n::Lang }` with `Default`, `From<Lang>`,
  `from_tag`, `from_code`, `code`; catalog falls back to English for unknown tags.
- `SymbolLayer`, `SymbolLayers` (`shipped_only`, `with_extension`, `with_user`, public
  `shipped`/`extensions`/`users`), `SymbolTables::build(&SymbolLayers)`,
  `table_for(tag) -> &Table` with prefix fallback and `en` fallback, `diagnostics()`,
  `unknown_rule_count()`, `fallback_chain`.
- Embedded shipped en/ru tables; per-tag overlay order S1 shipped → S2 extensions → S3 users;
  tag fallback chain `[tag, prefixes..., en]` applied least to most specific, so a more
  specific shipped table beats a less specific user file (SY-3). Unknown rule ids counted,
  unknown `@word.*`/`@level.*` diagnosed and ignored, bad lines/per-file tag diagnosed.
  `Table::of(Lang)` kept as a compatibility shim over lazily built shipped tables; existing
  `Table::process`, `level_*`, `char_name`, `blank`, `object`, `cap` API preserved.
- `lang.rs`: `SpeechRun` now carries `pub tag: Arc<str>`; added public
  `LangPlan::default_voice`, `LangPlan::effective_voice(&SpeechRun)` and
  `split_runs(text, base_tag, plan) -> SmallVec<[SpeechRun; 2]>` extracted from M12 run
  splitting. `runs(&Utterance, &LangPlan)` uses the same splitter and now records the actual
  run tag while preserving its existing merge/partition/voice output.

### S-3 — text pipeline (`crates/gorca-speech/src/pipeline.rs`, `verbalize.rs`, `lib.rs`)

- Public `DictScope { profiles, extensions, temp, enabled }` (`new`, `default` enabled,
  `off`), `TextSnapshot { symbols, dicts }` (`new`, `default` shipped), `TextRuntime
  { snapshot, scope, plan }` (`new`, `shipped`).
- `VerbalizeOpts { punct, caps, lang: SpeechLang, text: Option<Arc<TextRuntime>> }` (Clone, not
  Copy); `Verbalizer::unit` / `spell` signatures unchanged.
- `process_runs`: drops U+FFFC/U+FEFF and NFC-normalises (DM-3), trims trailing newlines, says
  "blank" for whitespace-only input, splits per-run tags with `split_runs`, runs the D1–D6
  dictionary chain per run (temp → profiles → voice → default/user → extensions → shipped,
  max 16 layers, chain cap 64 KiB), then the run tag's symbol table; joins preserving
  separators; `How::Char`, `spell`, typed/key echo paths skip dictionaries (DR-1).
- Public `apply_to_text(runtime, text, base_tag, how, punct) -> String` for `Reader::symbolize`
  and presenters; `How::Char` uses the run/base table and no dictionaries.
- Root re-exports: `dict` module, `lang`/`pipeline`/`symbols` modules, `LangPlan`,
  `MAX_PARTS`, `MIN_SCRIPT_RUN`, `SpeechRun`, `normalize_tag`, `split_runs`, `DictScope`, `ExtId`,
  `ProfileDictId`, `TextRuntime`, `TextSnapshot`, `apply_to_text`, `Lang`, `SpeechLang`,
  `SymDiagKind`, `SymbolDiag`, `SymbolLayer`, `SymbolLayers`, `SymbolTables`, `Table`,
  `SymbolTable` (alias), `VerbalizeOpts`, `Verbalizer`.

## 2. API notes for arms B/C

- `parse_file` / `parse_profile_dictionary` take `Source` by value and return `ParsedFile`
  (`Result` was the ADR sketch; plan S-1 requires per-rule diagnostics in the returned file).
  `compile_rules` accepts owned `Limits` or `&Limits`.
- `DictSet::default()` compiles the embedded shipped D6 layers; use `DictSet::empty()` when
  assembling a snapshot. `set_extension` replaces an extension's layers;
  `add_extension_layer` appends (multiple dictionary files per extension). `set_shipped` /
  `set_default` / `set_voice` / `set_profile` / `set_extension` / `add_extension_layer` take
  `Arc<CompiledLayer>`; `select_layers(&DictScope, tag, voice)` returns
  `(SmallVec<[LayerSlot; 16]>, SmallVec<[String; 2]>)` where the second list names skipped
  layers (max two) for the DL-5 diagnostic.
- `DictScope.enabled = false` bypasses D1–D5 while D6 still applies (DL-4); caller supplies
  shipped-only layers in safe mode.
- `SymbolLayer::new(tag, text, file)`; `SymbolTables::build` takes `&SymbolLayers` where
  `shipped` is extra shipped layers beyond the embedded en/ru files.
- `VerbalizeOpts` is `Clone` (not `Copy`) and requires `text`; `o.lang` is `SpeechLang`; use
  `o.lang.catalog` for `gorca_i18n::t_in/tf_in` and `o.lang.tag` for tags.
- Diagnostic message prefixes are stable machine codes (`schema_*`, `toml:`, `missing:*`,
  `wrong_type:*`, `unknown_match:*`, `unknown_field:*`, `bad_lang:*`, `bad_id_range`,
  `duplicate_id:*`, `control_*`, `newline_*`, `empty_pattern`, `limit_*`, `too_many_rules`,
  `too_many_regex`, `regex_*`, `ac_build`, `layer_too_large`, `dict_silence_guard`).
  `DiagKind::Warning` alone does not make `ParsedFile::has_errors()` true.

## 3. Verification run

All commands run after `. ./env.sh`, with `CARGO_TARGET_DIR=/tmp/gorca-m13a-target`
(`CARGO_INCREMENTAL=0`).

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy -p gorca-speech --all-targets -- -D warnings` | pass |
| `cargo test -p gorca-speech` | 132 lib + 27 `tests/dict.rs` + 7 `tests/stack.rs` passed; 1 M12 network test ignored by default |
| `cargo test -p gorca-text` | 60 lib + 9 props passed; 1 measurement ignored |
| `tests/speech/run_m12_lang.sh` (private-session, `--no-display`) | 1 passed (voicego + SSIP M12) |
| `cargo run -p xtask -- deps` | ok: dependency, environment, entry, strings (422 literals, 162 allowed), legacy, host-feature, secret rules |
| `cargo run -p xtask -- legacy` | ok |
| `cargo check --workspace --all-targets` | **blocked by 5 errors in arm B/C-owned `gorca-core` files** (below) |

The dict tests cover parse diagnostics/lines, schema, controls/limits, counts, duplicate ids,
profile parser, kinds and boundaries (Latin/Cyrillic/`_`/marks/punctuation), case folding `İ`,
regex captures/names/`$$`/`$0`/optional groups, wildcard, tie-breaks, no intra-layer chaining,
language prefix filter, newline regex, `Cow` borrow on no-match, >16 KiB input, output caps,
1 KiB regex expansion cap, candidate budget, silence guard, shipped D6 rules, and a 200-case
deterministic random UTF-8 property test (never panics, bounded output, deterministic).
Symbols tests include a deterministic 100-case property check against an independent overlay
oracle (Rust in-process oracle rather than a Python script; no Python test harness exists for
this crate).

## 4. Remaining for arm B/C (workspace build blockers)

`cargo check --workspace --all-targets` currently fails only in `gorca-core`, outside arm A
ownership:

1. `crates/gorca-core/src/present/echo.rs:89` and `:92` — `t_in(o.lang, ...)` /
   `tf_in(o.lang, ...)` now need `o.lang.catalog`.
2. `crates/gorca-core/src/text/mod.rs:552-555` — `VerbalizeOpts` literal is missing `text`
   and sets `lang: Lang` instead of `SpeechLang` (`Lang::from_code(&s.language).into()`; add
   the Reader snapshot's `Option<Arc<TextRuntime>>` in S-5).
3. `crates/gorca-core/src/present/flow.rs:188,193` — `VerbalizeOpts` is no longer `Copy`;
   `o` is moved into `browse::present::segments` twice. Clone or change `segments` to borrow
   (arm B/C call site; `browse/present.rs:860`).
4. After these, compiler guidance will reach additional construction sites
   (`crates/gorca-core/src/browse/present.rs:1605-1617`,
   `crates/gorca-core/src/browse/golden_tests.rs:247-249`) that need `text: None` (tests) and
   `SpeechLang`; `quick.rs:186` and `commands/handlers.rs:372` use the preserved
   `SymbolTable::of` shim and should compile unchanged. Arm B S-5 should wire a real
   `TextRuntime` via `Reader::symbolize` and `apply_to_text`.

## 5. Risks / open questions

- Workspace-wide clippy/test cannot pass until B/C update the call sites above; no B/C file
  was edited per the brief.
- `toml_edit` was added to `gorca-speech/Cargo.toml` (plan's dependency list omitted the
  parser crate even though TOML parsing with line spans was required); it is already in the
  registry cache and passes `xtask deps`.
- D1/D2/AC benches (arm D S-8) were not added; S-1 explicitly defers timing to S-8. No
  allocation counter/bench was measured here.
- The S-2 property oracle is an independent Rust model, not a separate Python oracle.
- Shipped `DictSet::default()` silently omits a shipped layer if compilation fails; shipped
  en/ru parse with zero diagnostics in tests.
