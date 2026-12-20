# ADR-0017: Pronunciation and symbol dictionaries, and speech text processing

- **Status:** Proposed (2026-12-19). Owner: architect. Milestone **M13** (`docs/plan/phase-3.md`;
  0.2 Alpha 2 in `docs/reports/2026-12-18-architect-anamnesis-roadmap.md`). The choices below are
  derived from the accepted 0.1/0.2 ladder and the owner decisions of 2026-12-19; no owner question
  blocks the implementation. Implementation status (2026-12-21): arms A/B/C landed (S-1..S-7:
  dictionary engine, symbol tables, pipeline/Reader/CLI, cue ids/theme/producers; schema 3 then,
  now schema 5); review must-fix fixes (D2 order, S2 scoping, U+FFFC object-only text for every
  `How`, read cap) and should-fixes landed and were verified by the Block 6 review
  (`docs/reports/2026-12-19-reviewer-m13.md`, `docs/reports/2026-12-20-reviewer-block6.md`).
  S-8 benches/e2e are outstanding. CU-2: the SSIP stock-icon mapping has 11 distinct short WAVs
  for 12 discrete cues, so `Actions`/`Confirm` use the nearest aliases and the test ceiling is
  350 ms; this needs an explicit owner-accepted exception (ADR-0028 cue additions,
  `docs/reports/2026-12-20-wasm-engineer-vactions-review-fixes.md`).
- **Date:** 2026-12-19
- **Deciders:** architect (owner sign-off on this draft)
- **Supersedes:** none. **Refines:** ADR-0007 §3.2 (verbaliser; VB-3 symbol data), ADR-0010
  (language tags, `Lang`, catalog ids), ADR-0016 §2.8 (profile files gain a `[[dictionary]]`
  array), ADR-0033 (cues: `CueId` and the stock-icon mapping are extended; no audio in gorca).
  **Supersedes in `docs/plan/phase-3-features.md`:** §6.2/§6.3 placement and format details, and
  the CLDR-base promise of §6.2; §7.3's sidecar was already superseded by ADR-0033.
- **Related:** `docs/plan/phase-3-features.md` §6, §7; `docs/reports/punctuation-symbols.md`;
  `docs/reports/2026-12-19-architect-m13-plan.md`; `docs/decisions.md` 2026-10-17 (symbol tables),
  2026-12-19 (speech-dispatcher first, no soaks, no backward compatibility).

## 0. Changelog

| Date | Change |
|---|---|
| 2026-12-19 | First draft (Proposed): layered dictionaries D1–D6 and BCP-47 symbol tables in a pure `gorca-speech` pipeline before the symbol pass; NVDA/Orca import via CLI; M13 cue ids (mode, error, lock, capital, indent, progress) through the ADR-0033 speech-server path; settings schema 3. |

## 1. Context

Verified on `main` (`8259c9d4`, 2026-12-19):

- **Symbols today.** `crates/gorca-speech/src/symbols.rs` embeds `data/symbols-{en,ru}.dic`
  (`include_str!`), parses once per `gorca_i18n::Lang` (`En | Ru`), and overlays Russian on
  English. Tab format `key<TAB>name<TAB>level<TAB>preserve` with `U+XXXX`, literal symbols and
  `@sentence.dot`-style complex rules (ten fixed rules in code); levels `none|some|most|all|char`,
  preserve `never|always|norep`; NVDA-style levels, repeats of four or more, decimal point/comma
  and minus-before-number. `Verbalizer::unit` applies them for text-layer, terminal, browse,
  review and echo (`How::Char` always names the character, VB-1); `Reader::symbolize`
  (`gorca-core/src/text/mod.rs:564`) applies them to utterance segments of kind
  `Text | Value | Description`; `Said`, `Capital`, `Role`, `State` pass. `VoiceSetup::ssip_lines`
  ends with `SET self PUNCTUATION none`; the server never reads marks. Language is
  `speech.language` only — segment `lang` / M12 runs are not used for table selection.
- **No dictionaries and no text transformations besides symbols.** `Verbalized` carries `text`,
  `lang`, `pitch_delta`, `cue`. SSIP and voicego `Speak` bodies are plain UTF-8 text; there is no
  SSML/prosody span (SSIP `SSML_MODE on` exists only for `marks` and is not used). The only
  pitch change is a whole-utterance delta for a single capital (`SET self PITCH base+delta`,
  `SPEAK`, restore; implemented in `gorca-output-api::raised_pitch` and both clients).
- **Language runs (M12).** `gorca-speech::lang::{runs, LangPlan}` splits an `Utterance` into
  `SpeechRun`s (segment `lang` tags, else script runs of ≥ 2 letters, `MAX_PARTS = 16`), resolves
  per-language voice from `[speech] voices`; the lane speaks parts sequentially. The same
  `LangPlan` is constructible from `SpeechSettings` (Reader has the effective settings).
- **Capitals.** `speech.caps` is a list of `pitch`, `sound`, `word`; pitch and word work. `sound`
  is accepted with the warning `"sound" does not play yet on any speech backend`
  (`gorca-config/src/load.rs:591-636`): `Verbalized::cue` / `SpeechCaps::sound_icons` is false on
  both real backends because `SOUND_ICON capital` ahead of `SPEAK` delays or is spoken as a word
  (ADR-0033 §8; `docs/reports/capital-indication.md`).
- **Cues (ADR-0033).** `SpeechCmd::Cue(CueId)` goes through the speech lane and the active
  client. `CueId` has 5 discrete variants (`Boundary`, `Busy`, `AddonKeysOn`, `AddonKeysOff`,
  `InputPinned`); `CueId::ALL: [CueId; 5]`, `bit() -> u32`. `SpeechCueSink` is the only wired
  sink; `--no-cues` selects `NullCueSink`. On speech-dispatcher (`CueSupport::InStream`) a cue
  is `SET self PRIORITY notification` + `SOUND_ICON <stock file>` from
  `/usr/share/sounds/sound-icons` (gorca names the files of the GPL-2+ `sound-icons` package and
  ships none); the server discards it while anything is speaking, so a cue never delays speech.
  voicego answers `CueSupport::None` until the proposed `SOUND_THEME` extension. The default CC0
  theme in `packaging/sounds/default` has one WAV per cue (test
  `the_default_theme_has_a_short_wav_for_every_cue`). Host stock files under 300 ms measured
  2026-12-19: `capital` 34.8 ms, `percussion-10` 34.8 ms, `cembalo-10` 122 ms, `percussion-12`
  129 ms, `cembalo-3` 131 ms, `empty-text`/`gummy-cat-2` 159 ms, `cembalo-11` 170 ms,
  `percussion-50` 215 ms, `chord-7` 231 ms, `percussion-28`/`hash` 259 ms, `pisk-up.wav`/
  `left-round-bracket` 256 ms, `cockchafer-gentleman-1` 277 ms — enough distinct stock files for
  the discrete cues plus a small tone palette, not for 48 pitched tones.
- **Settings and profiles.** `gorca-config::SCHEMA = 2` with a pure migration chain;
  `[speech]`, `[report]`, `[text]`, `[editing]` sections; no `[sounds]`; `report.*` keys compile
  later into `ReportFlags` (M22d). Profile files (`~/.config/gorca/profiles/*.toml`) are parsed
  by PK-1 (only keys of the global schema); extension manifests contribute data-only
  `[[profile]]` rows. `ProfileState` (ADR-0016) already computes the active user profiles for
  the focused app/site/context.
- **No UI for dictionaries yet.** `Mode::Chooser`/`Prompt` (M15a) and `org.gorca.Control1` /
  `gorca-settings` (M14) are not implemented; the CLI has `gorca config|plugin|diag|input|
  safe-mode`. Owner: dictionaries must be usable through config files and the CLI now; the GUI
  is a later milestone.
- **Indentation and progress.** Auto-indent after Return speaks `indent_phrase`
  (`text-indent-spaces`/`text-indent-tabs` catalog ids, `gorca-core/src/text/caret.rs:2424`);
  line navigation reports no indentation. `BackgroundMsg::LevelChanged` exists for the verified
  Shell (clock/volume/battery levels); `SemRole::ProgressBar | Meter` exist in the fused model;
  no progress tones or rate-limited progress reporting exist.
- **Constraints.** Speech-dispatcher compatibility backend now, voicego later through the same
  protocol-compatible interface; no 8 h/72 h soak gates; no backward compatibility required;
  no telemetry or network from gorca or its tools (PR-8); every user-visible string is a catalog
  id (PR-7); every persisted format is versioned and migratable and never fails startup (PR-9);
  a feature that can silence the user ships its escape (PR-12); nothing on the key → speech path
  costs IPC (FP-2).
- **Prior art** (documented in `docs/plan/phase-3-features.md` §6.1/§7.1; sources were in
  `refs/`, offloaded 2026-12-19): NVDA dictionaries chain temp → voice → default → builtin →
  add-on; file rows `pattern<TAB>replace<TAB>caseSensitive<TAB>type` with types 0 anywhere,
  1 regex, 2 whole word, 3 part of word, 4 start, 5 end, 6 wildcard; symbols merge user →
  locale → English base; the builtin dictionary splits camelCase and letter/digit runs. Orca has
  one word-level pronunciation map per layer applied last. NVDA indentation tones use 220 Hz ×
  2^(quarter-tones/24), 40 ms, speech above 72 spaces; Orca progress tones use 98 + percent·5.4 Hz.

## 2. Decision

### 2.1 Shape: one pure text pipeline in `gorca-speech`, run by the Reader per language run

Pronunciation dictionaries and symbols are **one pure pipeline** in a new module
`gorca-speech::text` (with `dict` and `symbols` below it), executed on the producer side
(ADR-0007 VB-4) immediately before the symbol pass, **per language run** with the same run
splitting and voice resolution as the M12 speech lane. The speech lane, `Utterance`/`PresIr`,
`Verbalized`, `SpeechCmd` and both clients keep their interfaces and still receive plain text.
The Reader holds an immutable compiled snapshot in an `Arc` (published by the config task like
the profile snapshot); a focus/profile change only rebuilds a cheap selection of layer ids, and
`VerbalizeOpts` carries one `Arc` clone. No IPC, no locks shared with the config task, no
per-utterance compilation.

Why not in the lane: `Verbalizer::unit` already verbalises text in the producers before an
`Utterance` exists (its output is a `Said` segment), and the lane has no way to tell a typed
character, a spelling and a word apart — the DR-1 exclusions depend on `How` and the call site.
Both paths (unit and `Reader::symbolize`) obtain the same `LangPlan` and pipeline from
`VerbalizeOpts`, so the order dictionaries → symbols is identical everywhere and an utterance is
transformed exactly once.

```
text (word/line/run) ─► normalize (NFC, drop U+FFFC/U+FEFF)
  ─► split into language runs (M12 rules, LangPlan: tag + voice)
  ─► per run: D1 temp → D2 profiles → D3 voice → D4 user → D5 extensions → D6 shipped
  ─► per run: symbol table of the run tag (layered) at the punctuation level
  ─► join runs (no new separators)
```
`How::Char`, `Verbalizer::spell` (letters, phonetic) and typed/key character echo skip the
dictionary chain (DR-1) and use only the symbol table of the run/language tag. Roles, states,
`Said` and `Capital` segments are not processed again by `Reader::symbolize`.

Numbers and dates are read by the synthesis engine from the plain text and `SET self LANGUAGE`
(no gorca rewrite). Emoji names and URL/path reading modes are **not** in M13 (the 0.2 ladder
lists dictionaries, symbol layering, import and cues; the M13 user increment in
`phase-3.md` named them, and this ADR defers them to Phase 4 or a later slice).

### 2.2 Dictionary layers and resolution order

Per language run, layers are applied in this fixed chain (higher priority first, because its
matches consume the span):

| Layer | Source | Applies to | Off under |
|---|---|---|---|
| **D1 temporary** | session memory (`Reader`), compiled on change; no file | every run | `speech.dictionaries = false`, safe mode |
| **D2 profile** | `[[dictionary]]` arrays of the user profiles (L6) **active for the focused app** under ADR-0016 (pinned or matching, most specific first; disabled/suspended profiles excluded) | every run while that profile is active | toggle, `profiles.suspend`, safe mode |
| **D3 voice** | `dictionaries/voice-<id>.toml` matching the run's **effective voice** (the voice M12 resolves for the run; default `[speech] voice` when no per-language override; none when the voice is empty) | run with that voice | toggle, safe mode |
| **D4 user** | `dictionaries/default.toml` | every run | toggle, safe mode |
| **D5 extension** | enabled extensions whose manifest app matchers match the focused app, ordered by extension id, declared `[[dictionary]]` files | runs while the app is focused | toggle, safe mode, extension disabled/faulted |
| **D6 shipped** | embedded `gorca-speech/data/dict/<tag>.toml` (own data: camelCase and letter/digit split, a small set of en/ru abbreviations), English fallback | every run | never (D6 is part of the text layer; it contains no deletion) |

- **DL-1** Rules within one layer run in **one pass** and do not chain: a replacement is never
  matched again in the same layer. Layers **do** chain: layer k+1 sees the output of layer k.
  This mirrors NVDA's chained dictionaries and is documented as a difference from a flat
  "last match wins" map.
- **DL-2** D2 is a sequence of layers, one per active profile in profile precedence order (most
  specific first); a profile with no `[[dictionary]]` contributes no layer. `gorca.toml` (L5)
  does not carry rules: a `[[dictionary]]` there is a diagnostic pointing to
  `dictionaries/default.toml` or a profile. Vendor/profile **rows** (L3/L4) cannot carry rules.
- **DL-3** **Precedence by position.** A higher layer's match consumes the span, so a lower
  layer cannot remap the same source text; lower layers can only transform the replacement it
  produced (and unmatched text). Ties inside one layer follow §2.4.
- **DL-4** `speech.dictionaries` is a `Base` key (person-level, never in vendor rows):
  `false` (or `speech.dictionaries_toggle`) bypasses D1–D5; D6 and the symbol tables remain.
  Safe mode loads D6 and the shipped symbol tables only (no user/extension/profile/temp data).
  `profiles.suspend` drops D2 (and profile data generally); D4/D5 remain.
- **DL-5** Chain bound: at most 16 layers per run; a 17th is skipped with one diagnostic naming
  it.

### 2.3 Dictionary file format and locations

`~/.config/gorca/` (XDG config dir):

```
dictionaries/default.toml        D4 user default
dictionaries/voice-<id>.toml     D3 per voice; the file has voice = "<exact name>"
profiles/<id>.toml               D2: [[dictionary]] arrays (rules of one layer)
symbols-<tag>.dic                user symbol table (§2.5)
```

`voice-<id>.toml`: `<id>` is the file id from the ADR-0016 PE-6 slug rule over the exact voice
name (a `[a-z0-9-]{1,48}-<8 hex FNV-1a>` slug), and the exact name is stored in the file as
`voice = "..."`; a hand-written file whose stem after `voice-` is a safe id (`[A-Za-z0-9._-]`,
≤ 64) may omit `voice` and then the stem is the voice name. Lookup matches the `voice` field
exactly (case-sensitive). Voice names are server-provided strings, never used as a path.

Extension packages (first-party and, once M18 manifests carry it, third-party) declare data in
their manifest; files are relative, regular, non-symlink paths inside the extension directory:

```toml
[[dictionary]]
file = "dictionaries/ru.toml"   # TOML rule set (§ below), optional lang = "ru"
[[symbols]]
file = "symbols/ru.dic"         # tab symbol table (§2.5), tag from the file name
```

```toml
# dictionary file: dictionaries/default.toml, voice-*.toml, shipped <tag>.toml, profile [[dictionary]]
schema = 1
lang = "ru"                       # optional default for rules without lang; "*" or absent = all
[[rule]]
id = 12                           # optional stable id for CLI/UI; generated when absent
match = "word"                    # anywhere | word | prefix | suffix | regex
pattern = "gorca"
replace = "горка"
case = false                      # false: Unicode simple case folding; true: exact
lang = "ru"                       # optional per rule; "*" = all languages
```

- **DF-1** Schema 1; a file with `schema > 1` or invalid TOML is skipped whole with one
  diagnostic and keeps the last good parse for the session (ADR-0016 PC-0 rule), never fails
  startup (PR-9). A bad rule (unknown `match`, missing field, wrong type, invalid regex, over a
  limit, control characters in pattern/replace) is skipped with a per-rule diagnostic; the rest
  of the file loads.
- **DF-2** Limits: file ≤ 1 MiB (user/extension; shipped ≤ 256 KiB), ≤ 8,192 rules per file
  (imports of larger files are split or refused, §2.8), pattern ≤ 256 scalars (1 KiB),
  replacement ≤ 256 scalars (1 KiB, regex expansion allowed up to 1 KiB), ≤ 256 `regex` rules per
  layer, compiled regex ≤ 64 KiB each (`regex::RegexBuilder::size_limit`), compiled layer
  ≤ 4 MiB; language tags normalized like M12 (`normalize_tag`); replacements may not contain
  C0/C1 control characters except tab; patterns may not contain newlines. Duplicate ids in one
  file: later rule gets a new id and a warning.
- **DF-3** Rules in a profile file use the same fields (`match`, `pattern`, `replace`, `case`,
  `lang`, `id`); the profile parser (PK-1) preserves the `[[dictionary]]` array untouched
  instead of reporting it as an unknown key. A profile file that fails PK-1 for settings still
  keeps its dictionary? No — a profile is skipped whole as today if it fails to parse.
- **DF-4** Extension data is untrusted: bounded read (1 MiB total per extension, 8 files each
  for dictionaries and symbols), identical parse/diagnostic path, never blocks the Reader.
  Extension rules are active only while the extension is enabled and loaded and its app
  matchers match the focused app. A vendor/profile row cannot add rules (FP-1).

### 2.4 Matching, replacement, precedence and safety

- **DM-1 Language filter.** A rule applies to a run whose normalized tag `t` matches the rule's
  `lang` (absent or `*`: every run) when the rule tag equals `t` or a BCP-47 prefix of it
  (`ru` matches `ru-ru`; `ru-ru` does not match `ru`). Every layer is compiled into per-tag
  buckets with an "all" bucket so the per-run filter is two lookups.
- **DM-2 One pass algorithm per layer (deterministic, leftmost-longest).** At the current
  cursor (a scalar boundary):
  1. Consider all applicable rules with a match starting at the cursor: literal kinds from the
     Aho-Corasick automaton (case-folded automaton when `case=false`, exact when `true`), regex
     rules from `regex::Regex::find_at` (compiled `case_insensitive(!case)`, `unicode`), with
     the kind's boundary check on the **original** text: `anywhere` none; `word` a word
     boundary on both sides; `prefix` a word boundary on the left; `suffix` a word boundary on
     the right. Word characters are `gorca_text::seg`'s rule: alphanumeric, `_`, combining
     marks (`is_mark`); the Reader exposes `is_word_char` from `gorca-text`.
  2. Choose the candidate with the earliest start (here equal), then the **longest** end, then
     the kind rank `word > prefix/suffix > anywhere > regex`, then the lowest rule index in the
     file. Emit its replacement and advance the cursor to the match end.
  3. If no candidate matches at the cursor, copy one scalar and advance. Every match consumes at
     least one scalar; a pattern that can match the empty string is rejected at compile
     (`regex.is_match("")`; wildcard rules that reduce to empty included).
  Literal/word/prefix/suffix replacements are literal text (`$` has no special meaning).
  Regex replacements use `regex` crate capture expansion (`$1`..`$9`, `$name`, `$0`, `$$`);
  unmatched optional groups expand empty. `case=false` folds both pattern and input with
  Unicode simple case folding (`char::to_lowercase` per scalar plus an offset map; multi-scalar
  lowercasing such as `İ` maps to the source scalar) and matches on the folded string, mapping
  spans back to original scalars; a replacement keeps the source text it did not match.
- **DM-3 Normalisation.** Before D1 the run is NFC (`unicode-normalization`) and U+FFFC/U+FEFF
  are dropped (existing `without_phantoms`); rules patterns are NFC at compile. Newlines are
  preserved; a rule cannot match across a newline (`anywhere`/`word`/`prefix`/`suffix` patterns
  with newlines are rejected; regex `.` does not match newline).
- **DM-4 Output bounds.** Each layer's output is capped at `max(input_bytes + 16 KiB, 2 ×
  input_bytes)` and the chain total at 64 KiB; exceeding truncates at a scalar boundary and
  counts `dict_output_capped`. Inputs over 16 KiB are processed in the first 16 KiB with the
  remainder copied unchanged (say-all chunks are ≤ 400 scalars; segments ≤ 2048 chars).
- **DM-5 Silence guard.** A fixed built-in probe corpus per language (about 100 short words and
  sentences, ~2 KiB) is transformed through a compiled rule/layer before it is activated. A
  rule or layer whose output loses ≥ 90 % of the corpus characters, or whose output is empty,
  is rejected with a diagnostic (`dict_silence_guard`) and never applied. The guard runs on
  every load/import (user, profile, extension, temporary) and cannot be disabled.
- **DM-6 Hot-path bounds.** No regex backtracking (Rust `regex` is linear-time); AC linear in
  input; candidate enumeration bounded (at most `4 × input_scalars + 256` candidates per layer;
  beyond that the remainder is copied unchanged, counted). No allocation per layer except the
  output string and one folded buffer when a case-insensitive rule exists; a layer whose rules
  do not match leaves the input untouched without copying.
- **DM-7 DR-1 scope.** Dictionaries apply to words, lines and running text (`How::Word`,
  `How::Line`, `How::Text`, and utterance segments `Text | Value | Description`). They do
  **not** apply to `How::Char` (caret character moves, typed characters, key echo, terminal
  character), `Verbalizer::spell` (letters or phonetic), or a spelling result; NVDA aligns.
  Typed-word echo uses `How::Word` and is transformed.

### 2.5 Symbol tables generalised

- **SY-1 Tag keyed.** Replace the `Lang { En, Ru }` table key with a normalized BCP-47 tag
  (`SpeechLang { tag: Arc<str>, catalog: gorca_i18n::Lang }`; catalog language is English for
  tags without a catalog, so UI words fall back while symbol names come from the tag's table).
  `speech-language` remains the base tag; utterance/segment `lang` and script runs select the
  run tag (same M12 resolution as dictionaries).
- **SY-2 Layers** for a tag, lowest to highest: **S0 CLDR base** (reserved, generated Unicode
  CLDR annotation data; empty in M13; the generator and data are a follow-up), **S1 shipped
  gorca table** (`crates/gorca-speech/data/symbols-<tag>.dic`; existing self-written en and ru
  files), **S2 extension** (`[[symbols]]` files, focused app's enabled matching extensions,
  by extension id), **S3 user** (`~/.config/gorca/symbols-<tag>.dic`). Overlapping lines in a
  higher layer replace the whole rule (name, level, preserve); `@rule` lines override the name,
  level and preserve of the ten fixed complex rules, whose detection grammar stays typed Rust.
- **SY-3 Fallback chain.** For run tag `ru-ru`: tags `[ru-ru, ru, en]` (drop subtags one at a
  time, append `en`). Effective table = for each tag from least to most specific (`en`, `ru`,
  `ru-ru`), overlay `S0, S1, S2, S3` in that order. A more specific language's shipped table
  beats a less specific language's user file; within one tag user beats extension beats shipped.
- **SY-4 File format** is the existing tab format (`key<TAB>name<TAB>level<TAB>preserve`;
  `U+XXXX`; literal multi-scalar symbols; `@sentence.dot`, `@sentence.bang`,
  `@sentence.question`, `@phrase.semi`, `@phrase.colon`, `@multiple.dot`, `@decimal.point`,
  `@decimal.comma`, `@inword.apostrophe`, `@negative.number`; `level` default `all`, `preserve`
  default `never`; `#` comments). It is the row format of NVDA `symbols.dic`; NVDA
  `symbols:`/`complexSymbols:` section headers are accepted as comments and unknown `@` ids
  are skipped with a count. A bad line is skipped with a line diagnostic. `@word.*`/`@level.*`
  rows stay in the catalog (ADR-0010 IH-4) and are ignored here with a diagnostic.
- **SY-5 Hot path.** Compiled tables are immutable `Arc<Table>` built by the config task; a
  table lookup is a small map lookup on the tag chain at the start of a run, not per scalar.
  The existing `Table::process` algorithm, `Level`, `Preserve` and `params` semantics are kept;
  the `char_name`/`blank`/`object`/`cap`/level-name API stays, with UI words from the catalog
  language. `Verbalizer` keeps `unit`/`spell` signatures; `VerbalizeOpts.lang` becomes
  `SpeechLang` (backward compatibility not required).
- **SY-6 Punctuation level** stays `speech.punctuation` (profileable, ADR-0016), applied per run.

### 2.6 Interfaces and lifecycle

```rust
// gorca-speech (pure: no I/O, no tokio, no transport; adds regex, aho-corasick, unicode-normalization, gorca-text)
pub mod dict {
    pub struct CompiledLayer { /* AC automata, regexes, ids, lang buckets; immutable, Send+Sync */ }
    pub struct DictSet { /* layers by kind/id + shipped per tag + voice map */ }
    pub fn parse_file(text: &str, source: Source) -> Result<ParsedDict, DictDiag>; // schema 1 rules + per-rule diagnostics
    pub fn compile_rules(rules: &[Rule], limits: Limits) -> Result<CompiledLayer, DictDiag>;
    pub fn check_silence(layer: &CompiledLayer, probes: &ProbeCorpus) -> Result<(), DictDiag>;
}
pub mod symbols {
    pub struct SymbolTables { /* tables by tag, built from layers */ }
    impl SymbolTables {
        pub fn build(layers: &SymbolLayers) -> Self;
        pub fn table_for<'a>(&'a self, tag: &str) -> &'a Table; // overlay chain + en fallback
    }
}
pub struct SpeechLang { pub tag: Arc<str>, pub catalog: gorca_i18n::Lang }
pub struct DictScope {
    pub profiles: SmallVec<[ProfileDictId; 8]>, // active L6 user profiles, precedence order
    pub extensions: SmallVec<[ExtId; 8]>,       // enabled matching extensions, by id
    pub temp: Option<Arc<dict::CompiledLayer>>,
    pub enabled: bool,                           // speech.dictionaries
}
pub struct TextRuntime { pub snapshot: Arc<TextSnapshot>, pub scope: Arc<DictScope>, pub plan: LangPlan }
pub struct TextSnapshot { pub symbols: Arc<SymbolTables>, pub dicts: Arc<dict::DictSet> }
pub struct VerbalizeOpts { pub punct: Punct, pub caps: Caps, pub lang: SpeechLang,
                           pub text: Option<Arc<TextRuntime>> } // was Copy; now Clone
// lang.rs also exports the run splitter reused by the pipeline:
pub fn split_runs(text: &str, base: &str, plan: &LangPlan) -> SmallVec<[SpeechRun; 2]>;
```

- **PI-1** `Verbalizer::unit` and `Verbalizer::spell` signatures do not change. `unit` uses
  `o.text` when present: split runs with `split_runs`, for non-`Char` apply the dictionary
  chain per run, then the run table's `process` at `o.punct`; join. `None` gives the shipped
  tables and no dictionaries (existing tests and bare users).
- **PI-2** `Reader` holds `snapshot: Arc<TextSnapshot>` (from the config task) and builds
  `Arc<TextRuntime>` on settings/profile/focus changes (a plan from effective `SpeechSettings`,
  a scope from the active profiles + matching extensions + temp + `speech.dictionaries`).
  `Reader::verbalize_opts()` returns it in every `VerbalizeOpts`; `Reader::symbolize` uses
  each segment's `lang` (or utterance language / default) as the base tag. Safe mode and
  `profiles.suspend` build the corresponding scope.
- **PI-3** Config task (`gorca-daemon/src/config_task.rs`) is the only loader and writer: it
  reads `dictionaries/`, `symbols-*.dic`, profile `[[dictionary]]` arrays and extension
  manifests/data, compiles on `spawn_blocking` with a 500 ms wait budget, keeps the last good
  `TextSnapshot` on failure, and sends `SettingsMsg::Text(Arc<TextSnapshot>)` to the Reader.
  Reader swaps the `Arc` in one step (≤ 1 µs); a compile still running when the debounce fires
  again is marked dirty and restarted. A file change and focus change never block the Reader.
- **PI-4** Extension and user files are read-only inputs; the daemon's own writers (`gorca dict
  import/add/remove`, profile save) write atomically (temp + fsync + rename, 0600, symlink
  refused) after recomputing the same hash rule as profile saves (a file changed on disk
  since load is not overwritten silently; the CLI reports it and requires `--force`).
- **PI-5** `Verbalized` and the speech lane are unchanged. Reader → lane ordering already
  ensures the utterance carries the transformed text; a superseded utterance is dropped by the
  epoch as today. Cancellation: none beyond existing speech epoch semantics; text processing is
  synchronous and bounded, so there is nothing to cancel.

### 2.7 Delivery to speech

- **DV-1** Everything the pipeline produces is **plain UTF-8 text** in the `SPEAK` body. No
  SSML, no server-side dictionaries, no punctuation mode; `SET self PUNCTUATION none` stays.
  Both SSIP/speech-dispatcher and voicego receive identical text, and the result is
  deterministic and testable without a server.
- **DV-2** Case is preserved as the rule writes it; the server reads text in the run language
  M12 already sets (`SET self LANGUAGE`, voice override). Capitals keep the existing
  whole-utterance pitch path (`pitch_delta`) and word option; no prosody spans are added.
- **DV-3** Replacements are spoken literally; control characters are rejected at parse
  (§2.3 DF-2). Long outputs are bounded (§2.4 DM-4).

### 2.8 Import and export

Import is an explicit user action on the user's own file (no licence question); gorca ships no
third-party dictionary or symbol data (licence choice Q2 is deferred; NVDA is GPL-2.0-or-later,
Orca LGPL-2.1-or-later, sound-icons GPL-2+; gorca only reads user files and names stock file
names). `gorca dict`:

```
gorca dict list  [--file PATH]                       # id, kind, pattern, replace, case, lang
gorca dict check [PATH]                              # parse + guard diagnostics; exit 1 on errors
gorca dict add   --file PATH --match KIND --pattern P --replace R [--case] [--lang TAG]
gorca dict remove --file PATH RULE_ID|PATTERN
gorca dict import --format nvda|orca --into default|voice:<id>|profile:<id>|symbols:<tag> FILE
gorca dict export --format nvda|orca --from default|voice:<id>|profile:<id>|symbols:<tag> [--out FILE]
gorca dict preview --text TEXT [--lang TAG] [--punct LEVEL] [--file PATH]...
```

- **IM-1 Targets.** `default` = `dictionaries/default.toml`; `voice:<id>` = the voice file
  (safe file id, exact `voice` field); `profile:<id>` = appends/merges `[[dictionary]]` rules
  into an existing user profile file; `symbols:<tag>` = `symbols-<tag>.dic` (with `--format
  nvda` the file is parsed as a symbol table). `--into temporary` exists only in the engine
  (session layer, tests; `Mode::Prompt`/Control API later) and is rejected by the CLI with a
  message. `gorca dict preview` runs the pure pipeline offline with shipped + named files and
  prints the transformed text and per-layer trace; it does not contact a running daemon.
- **IM-2 NVDA dictionary rows** (`--format nvda`, pronunciation targets): UTF-8, optional BOM;
  lines `pattern<TAB>replace<TAB>caseSensitive<TAB>type`, `#` comments and blank lines
  skipped. Type 0 → `anywhere`; 2 → `word`; 3 → `anywhere`; 4 → `prefix`; 5 → `suffix`; 6
  wildcard → `regex` (`*` → `.*`, `?` → `.`, other characters escaped, pattern anchored nowhere
  but empty-match rejected); 1 → `regex`: Python syntax is accepted by the `regex` crate where
  it compiles; `(?P<name>` is rewritten to `(?<name>`, Python replacement `\1`/`\g<1>` to
  `$1`; lookaround (`(?=`, `(?!`, `(?<=`, `(?<!`), backreferences (`\1`, `(?P=`) and other
  constructs that fail to compile are rejected **per rule** with a diagnostic, the rest
  imports. `caseSensitive` 1 → `case = true`. A malformed line is skipped with a line
  diagnostic; the import summary reports imported, skipped and rejected counts.
- **IM-3 Orca** (`--format orca`): the pronunciation map `a{ss}` as a UTF-8 file: either the
  GVariant text literal produced by `gsettings get` / `dconf` (`{'word': 'replacement', ...}`,
  single-quoted strings with `\'`/`\\`) or a two-column tab-separated file; each pair becomes a
  `word` rule, `case = false`, `lang` from `--lang` (default `*`). No `gsettings` subprocess and
  no session access: the user exports the value to a file (PR-8; live-session safety).
- **IM-4 Export** writes the same formats for the target (NVDA rows with mapped type and
  0/1 case flag; Orca two-column TSV); rules that cannot be represented (lookaround, capture
  use in a literal kind) are omitted with a diagnostic. Imported files keep their rules in the
  user's config; a `# imported from ...` comment is added and no timestamps or host names.
- **IM-5 Failure handling.** Any import is all-or-nothing for the target file: parse/reject
  every rule first, run DM-5 on the candidate layer + existing target combined, write only if
  the result is not rejected; on any error the target file is untouched. Exit code 1 and a
  per-line diagnostic list on stderr. An import that would trip the silence guard is refused
  with the guard's message. The CLI prints the destination path and rule counts; it does not
  speak (it is a terminal tool).
- **IM-6** The 10k-rule import path is bounded and measured (D2); a file over the rule cap is
  refused whole with the limit in the message (so a partial silent truncation never happens).
- **IM-7** User symbol files can be edited directly in the same tab format or imported with
  `--into symbols:<tag>` (NVDA headers ignored, unknown `@` ids counted, §2.5 SY-4).

### 2.9 Cues: capitals, mode/error/lock cues, indentation and progress tones

Cues stay on the ADR-0033 path only: `ReaderEffect::Cue(CueId)` → `CueSink` → `SpeechCmd::Cue`
→ speech lane → speech server. Nothing in gorca plays audio. `CueSink`, `CueSupport`,
`SpeechCmd` and the lane's cue queue/dedup/epoch/gap rules are unchanged; `CueId` grows:

| CueId | `name()` | When | Backend mapping |
|---|---|---|---|
| `ModeBrowse`, `ModeFocus` | `mode-browse`, `mode-focus` | mode word shown/per cue setting | own short stock file (InStream) / theme WAV |
| `Error` | `error` | error notices (unavailable command, app not responding, failed search) | own short stock file / WAV |
| `LockOn`, `LockOff` | `lock-on`, `lock-off` | lock-key announcement (F0) | own short stock file / WAV |
| `Capital` | `capital` | capital sound option | only when `CueSupport::Overlap` (voicego theme); dropped at the lane on InStream; stock `capital` file exists (34.8 ms) for a future licensed in-stream path, not used |
| `Indent(u8)` 0..=47 | `indent-00`..`indent-47` | indentation tone, quarter-tone step | theme: 220 Hz × 2^(step/24), 40 ms; InStream: quantised to 6 buckets using distinct short stock files |
| `ProgressTick(u8)` 0..=9 | `progress-0`..`progress-9` | progress tone, 10 % bucket | theme: tone around 98 + percent·5.4 Hz; InStream: quantised to 5 buckets of short stock files |

- **CU-1** `CueId::ALL` becomes the list of discrete kinds; `CueId::theme_names()` yields every
  file name including all 48 `indent-*` and 10 `progress-*`; the u32 bitmask in the voicego
  client and sound-theme resolver becomes exact membership / a 128-bit set. The existing
  default-theme test iterates `theme_names()`. `packaging/sounds/default` gains WAVs for every
  name, generated by `tools/gen-cue-sounds.py` (deterministic, CC0; 40 ms indent tones, 10 ms
  progress ticks, no clicks).
- **CU-2** SSIP mapping `ssip_icon(cue) -> Option<&'static str>`: discrete cues keep the
  ADR-0033 invariant of a distinct short stock file each (choose from the measured <300 ms list;
  all files must exist and be <300 ms, checked by a unit test against a fixture list and at
  runtime by `icons_installed`); tone cues use the quantised palette. `icons_installed` checks
  every unique stock file the table names; `CueSupport::InStream` is advertised only when the
  module plays icons and all exist (unchanged otherwise). Short tone variants still play at
  `notification` priority and are discarded while speech sounds, so they never delay speech.
- **CU-3** Settings (`SCHEMA = 3`; migration stamps only, fixture v2 → v3):

  | Key | Default | Scope/vendor | Meaning |
  |---|---|---|---|
  | `speech.dictionaries` | `true` | Base | D1–D5 on; `speech.dictionaries_toggle` |
  | `sounds.enabled` | `true` | Base | cue dispatch on (`--no-cues` still forces off) |
  | `sounds.mode` | `"speech"` | Focus, vendor | `speech \| both \| cue \| off` for browse/focus switch |
  | `sounds.error` | `"speech"` | Focus, vendor | same values for error notices |
  | `sounds.lock_keys` | `"speech"` | Focus, vendor | same values for lock keys |
  | `report.indentation` | `"off"` | Focus, vendor | `off \| speech \| tones \| both` |
  | `report.progress` | `"off"` | Focus, vendor | `off \| speech \| tone \| both` |
  | `text.tab_width` | `8` | Focus, vendor | 1..32 columns for a tab in indentation measurement |

  `volume_db` and a theme name setting stay out until the server mixer and voicego theme
  exist (ADR-0033 §7); the theme directory remains `--sound-theme`/`GORCA_SOUND_THEME`/XDG data.
- **CU-4** Fallback (PR-12). When `CueSink::caps().audible` is false (no cues, `--no-cues`,
  server without cue support), `"cue"` and `"both"` behave as `"speech"` for `sounds.mode`/
  `error`/`lock_keys`, and `tones`/`tone` behave as `speech` for `report.indentation/progress`;
  `"off"` stays silent. Safe mode disables cue dispatch (default words). A dead cue sink never
  blocks (existing sink contract). A cue already sent is not recalled; epoch staleness, the
  4-cue queue and the 80 ms per-cue gap apply unchanged.
- **CU-5** Capital earcon. The `sound` option of `speech.caps` is delivered as
  `ReaderEffect::Cue(CueId::Capital)` in the same Reader step as the capital character
  utterance; the lane drops `CueId::Capital` unless the active client reports
  `CueSupport::Overlap` (voicego with the theme later). On speech-dispatcher InStream it is a
  no-op, never a spoken word and never a delay. The load warning for `sound` is reworded
  accordingly. `Verbalized::cue`/`SpeechCaps::sound_icons` stay unused.
- **CU-6** Indentation reporting. Shared measurement in `gorca-text` (`indent::measure(line,
  tab_width) -> { columns, blank }`: leading spaces = 1, leading tab = `tab_width`; blank lines
  ignored). The Reader reports indentation on line presentations (native text line unit,
  text-layer line chunks started, review line bounds, terminal line review, browse line) only
  when `columns` changed for the current focus/mode/document (reset on focus, mode or document
  change). `speech`/`both` speaks the localised phrase (existing `text-indent-spaces`/
  `text-indent-tabs` messages, e.g. "4 spaces"); `tones`/`both` emits `CueId::Indent(min(
  columns, 47))` unless columns > 72, where speech is used even in `tones` (NVDA rule). The
  cue and phrase are produced in the same Reader step, so the cue follows the speech on
  InStream (and may be discarded while the phrase speaks) and overlaps it only on future
  `Overlap` backends.
- **CU-7** Progress reporting. A small Reader `ProgressTracker` watches the focused node with
  role `ProgressBar`/`Meter` when its fused value changes, and the existing Shell
  `BackgroundMsg::LevelChanged` read-back; it parses a leading integer 0..=100 from the value
  text (`50%`, `50`) and ignores unknown/indeterminate values. At most one report per node per
  second; `speech`/`both` speaks the localized percentage, `tone`/`both` emits
  `CueId::ProgressTick(min(percent / 10, 9))`. Focus change or value source loss resets the
  tracker; muted speech plays nothing (existing lane rule). Progress tracking has no IPC of
  its own beyond the existing value read-backs.
- **CU-8** Mode/error/lock cues. Browse/focus mode announcement emits `ModeBrowse`/`ModeFocus`
  and omits the word unless the mode includes speech; error notices go through one Reader
  helper that emits `Error` + word per setting; `observe_locks` emits `LockOn`/`LockOff` +
  the existing words per setting. All cue emissions happen in the Reader step of the
  announcement and are single `ReaderEffect::Cue` values (AC1 gate).
- **CU-9** Theme/stock data. `sound-icons` files are only named, never shipped or copied; the
  CC0 theme WAVs are shipped in `packaging/sounds/default` (install path unchanged,
  `make install-sounds`/`install-dev.sh`). Missing theme files silence only those cues
  (voicego client's existing per-cue check).

### 2.10 CLI, commands and settings surface

- **CS-1** CLI subcommand `gorca dict ...` (§2.8); `gorca config check` also reports
  dictionary/symbol file diagnostics when the files exist (read-only, same parsers); `gorca
  config print-default` lists the new keys with comments (test keeps every `SETTINGS` row
  documented). No subprocesses, no network, no daemon required for `check/list/add/remove/
  import/export/preview`.
- **CS-2** Live reload: config task watches `~/.config/gorca/dictionaries/` and
  `~/.config/gorca/symbols-*.dic` with inotify, debounce 50 ms (profile files keep 200 ms),
  compiles off-lane, swaps within 100 ms of a direct dictionary/symbol edit (D2); a profile
  dictionary edit follows the profile debounce (≤ 300 ms). Atomic writes from our own CLI
  suppress the reload (hash check, as profile saves).
- **CS-3** Commands (declared in `gorca-core/src/commands/table.rs`, catalog help en+ru):
  `speech.dictionaries_toggle` (unbound; toggles `speech.dictionaries` for the whole session
  and saves to L5 through the existing Base-key edit path, announcing catalog
  `dictionaries on/off`), `report.indentation_cycle` and `report.progress_cycle` (unbound
  quick toggles obeying the existing `report.*` toggle path; names in the catalog).
  `dict.add_current_word` and `dict.list` need `Mode::Prompt`/`Chooser` (M15a) and the Control
  API (M14); they are specified in `phase-3-features.md` §6.3 and land there, not in M13.
- **CS-4** Extension manifest data: `[[dictionary]]` and `[[symbols]]` arrays as in §2.3/§2.5;
  additive manifest fields parsed by `gorca-config::profiles::ext_manifest` (first-party
  extensions in M13; third-party declarations with the M18 manifest work when present).
  Unknown fields keep their existing ignore/diagnostic behaviour.
- **CS-5** Catalog messages added (en + ru, PR-7): dictionary toggle confirmation, cue/error
  words not already present, mode words are existing `web-mode-browse/focus`, indentation uses
  existing `text-indent-*`, progress percent message, command help ids for CS-3. `cargo xtask
  strings` stays clean; no literals in speakers.
- **CS-6** Documentation: `docs/config-reference.md` gains the `[speech] dictionaries`,
  `[sounds]`, `[report] indentation/progress` and `[text] tab_width` keys, dictionary file
  paths and `gorca dict` examples.

### 2.11 Failure modes and backpressure

| Failure | Behaviour |
|---|---|
| dictionary/symbol file syntax error | last good parse kept for the session, one diagnostic, startup never fails |
| bad rule (type, regex, limits, control char, empty-match) | rule skipped with a per-rule diagnostic; rest applies |
| silence guard tripped | rule/layer rejected, diagnostic `dict_silence_guard`; user speech unchanged |
| compile timeout (500 ms wait) | keep last good `TextSnapshot`; dirty flag recompiles; Reader never waits |
| over-size/over-limit file | excess/whole file skipped with diagnostic (never partial silent truncation) |
| voice file for an unmatched voice | ignored; no lookup cost |
| extension dictionary malformed / extension gone | extension contributes nothing; diagnostic; other layers unaffected |
| profile file unparsable | profile dropped as today (PK-1); its dictionary does not load |
| edit while compile in flight | debounce coalesces; last write wins; hash check on own saves |
| import rejected/guard tripped | target file untouched; CLI exit 1 with diagnostics |
| replacement growth or long input | capped at DM-4; counter `dict_output_capped` |
| cue unsupported / server without icons | CU-4 fallback to words; counters `cues_unplayable` |
| InStream cue while speaking | server discards notification; speech never delayed (ADR-0033) |
| cue queue full / stale epoch / repeated cue | existing lane rules (drop oldest, stale, 80 ms gap) |
| progress flood | tracker rate limits 1/s per node, one report at a time |
| indentation oscillation | reported on change only; blank lines ignored |
| safe mode / toggle / `--no-cues` | documented layer and cue sets; no user data, no cues |

### 2.12 Invariants

- **DCT-1** Hot path: no IPC, no shared lock with the config task, one `Arc` clone per
  `VerbalizeOpts`; a snapshot swap is one pointer store.
- **DCT-2** Determinism: for the same snapshot, scope, language tag, voice, punctuation level
  and text, output is byte-identical; one pass per layer, leftmost-longest with the tie rules
  of DM-2; every match consumes ≥ 1 scalar.
- **DCT-3** Bounds: every compiled file, layer, rule count, pattern, replacement and output
  obeys DM-4/DF-2; regex is linear-time; no rule can loop or match empty.
- **DCT-4** Safety: DM-5 runs on every load and import; `speech.dictionaries_toggle`, safe mode
  and `--no-cues`/`NullCueSink` never leave the user without speech.
- **DCT-5** DR-1: characters, spelling and typed/key character echo never pass a dictionary.
- **DCT-6** Extension data can only contribute D5/S2, never D1–D4 or user files; vendor rows
  cannot set `speech.dictionaries`, `sounds.enabled` or add rules.
- **DCT-7** Symbols: fallback chain and overlay order of SY-2/SY-3; complex-rule detection stays
  typed Rust; `@word.*`/`@level.*` are catalog messages.
- **DCT-8** Delivery: the speech server receives plain text only, never markup, and never
  reads punctuation for itself (`SET self PUNCTUATION none`).
- **CUE-1** No audio in gorca; every cue is a `SpeechCmd::Cue` through the lane and active
  client.
- **CUE-2** InStream cues never delay or outlive speech (notification priority rules of
  ADR-0033); `Capital` requires `CueSupport::Overlap`.
- **CUE-3** Every cue falls back to its catalog word when the sink is not audible (CU-4).
- **CUE-4** Progress ≤ 1 report/s/node; indentation on change only; capital cue at most once
  per spoken capital.

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| Server-side dictionaries or SSML prosody | speech-dispatcher and voicego have no dictionaries and differ in SSML support; server text is plain; gorca-side is deterministic, testable and works on both backends. Prosody spans are not needed for M13 (caps pitch is already a whole-utterance delta). |
| Transform in the speech lane (after symbol processing) | `unit` already symbolises in the producer; the lane cannot distinguish typed characters/spelling from words (DR-1) and symbol names would be dictionaries' input instead of raw text. The pure engine still lives in `gorca-speech` and uses the M12 `LangPlan` runs. |
| Arbitrary/Python regex or backtracking engine | unbounded worst-case time violates K2/D1; Rust `regex` is linear-time and supports everything needed; NVDA regex rules that need lookaround or backrefs are rejected per rule with a diagnostic. |
| Orca-style single word map | gives up NVDA's kinds, regex and precedence that switching users expect; the kind set is bounded and cheap. |
| Ship NVDA/Orca dictionary or symbol data now | licensing Q2 deferred; NVDA is GPL-2.0-or-later, Orca LGPL-2.1-or-later; shipping third-party data is a separate decision. M13 ships self-written en/ru data and imports user files only. |
| CLDR-generated symbol base in M13 | CLDR data is not in the tree and refs are offloaded; S0 is reserved and empty; shipped tables cover the M13 symbols; generation is a follow-up with Unicode-licensed data. |
| Profile dictionaries in vendor rows / L5 `gorca.toml` | vendor rows must not inject pronunciation (FP-1); L5 duplication of D4 confuses the layer model; a diagnostic points to D2/D4. |
| Per-utterance compile or no cache | compile cost on the key path; snapshot + Arc swap is measured (PI-3). |
| Per-cue sidecar/PipeWire audio | rejected by ADR-0033: one audio client (the speech server); speech-dispatcher stock icons + voicego theme are the path. |
| 48 pitched indentation tones on speech-dispatcher | stock icons are fixed files; the InStream path quantises to 6 short stock files, the voicego theme carries all 48. |
| Bake-off | no contested implementation choice: choices are data formats, bounds and ordering fixed by requirements and prior art; measurements gate them (D1/D2) directly. |

## 4. Consequences

- **Dependencies:** `gorca-speech` adds `regex` (workspace, already used), `aho-corasick` and
  `unicode-normalization` (both in the offline registry cache) and `gorca-text` (word
  boundaries). No new crate; `gorca-config` stays independent of `gorca-speech` (profile
  `[[dictionary]]` arrays are handed to the speech parsers by the config task).
- **Types:** `VerbalizeOpts` is no longer `Copy` and gains `text: Option<Arc<TextRuntime>>`;
  `lang` becomes `SpeechLang`; `SymbolTables` replaces static `Table::of`; `CueId` grows
  parameterized variants and exact membership replaces the u32 bitmask; `CueId::ALL` becomes
  discrete kinds + `theme_names()`.
- **Files/settings:** config task loads and watches `dictionaries/`, `symbols-*.dic`,
  extension data; `gorca.toml` schema 3 adds new keys; profile files accept `[[dictionary]]`;
  extension manifest accepts `[[dictionary]]`/`[[symbols]]`; CLI gains `gorca dict`.
- **Data:** shipped en/ru shipped dictionaries authored fresh (camelCase/letter-digit split,
  small abbreviation lists); default CC0 theme grows to ~63 WAVs (still small, deterministic);
  speech-dispatcher cue mapping is extended with measured short stock icons.
- **M13 remains usable without the GUI:** config files and `gorca dict` cover add/import/export/
  preview/check; live reload applies edits immediately.
- **Deferred:** emoji/URL/path reading modes, CLDR S0 generation, `dict.add_current_word`/
  `dict.list` commands (need M15a/M14), `--into temporary` from the CLI (needs M14 control),
  voicego `SOUND_THEME`/overlap (Track V), `sounds.volume_db`/theme setting (server mixer),
  prosody spans (Track V / Phase 4).

## 5. Metrics and how to validate

| Id | Stimulus → end | Gate (ceiling / target) |
|---|---|---|
| **D1** | one utterance through a layer with 1,000 literal/word rules + 100 regex rules, per language run | ≤ 50 µs p99 gorca-side; K2 Δp99 ≤ 0.2 ms vs baseline; 0 IPC (counter) |
| **D2** | import a 10,000-rule NVDA file on a worker; write a dictionary file and observe the Reader's snapshot | import ≤ 1 s wall; direct file apply ≤ 100 ms wall; profile dictionary apply ≤ 300 ms; hot path unaffected during reload |
| **D2b** | concurrent edit storm (20 writes/s, half-written files) | K2 unchanged; last-good kept; ≤ 1 compile per 50 ms debounce; one diagnostic |
| **SY1** | symbol fallback/layer property tests (random tags, layers, overlays) | table equals the SY-2/SY-3 oracle; mixed-script corpus (en/ru, 200 cases) has 0 wrong tag or name at every level |
| **T1** | unit/property/fuzz tests of §5.1 | all pass; arbitrary UTF-8 never panics; every match advances; output caps hold |
| **AC1** | Reader cue dispatch for mode/error/lock/capital/indent/progress | ≤ 20 µs p99; one `ReaderEffect::Cue` per event |
| **AC2b** | cue asked with a key → `SpeechCmd::Cue` written to the client (mock) | within the speech lane budget, p99 ≤ 15 ms gorca-side; InStream never delays a `Speak` |
| **CU** | cue tests: mapping distinct files for discrete cues, every mapped stock file < 300 ms, theme has every `theme_names()` WAV, quantisation, fallback when silent, capital dropped on InStream, toggle/safe mode | all pass |
| **UX** | user checklist (en + ru): config file edit, `gorca dict import` NVDA and Orca fixtures, user symbols file, mode/error cue setting, indentation tones/speech, progress tone, caps sound behaviour, dictionaries toggle, safe mode | 0 failures |

Exit for M13: gates D1, D2, D2b, SY1, AC1, AC2b, CU green on the quiet-host procedure (PR-10);
`cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
`cargo xtask deps`, `cargo xtask strings`, `cargo xtask legacy` pass; the M13 checklist passes in
English and Russian; no third-party data shipped; reviewer round merged.

### 5.1 Test list (summary; slice details in the M13 plan)

- **Engine:** parser diagnostics per rule/line, schema >1, limits, language filter and BCP-47
  prefixes, kinds and boundaries (Latin, Cyrillic, `_`, combining marks, punctuation), case
  folding with offset map and expansions, regex capture replacement, wildcard/Python
  translation and rejections, empty-match rejection, leftmost-longest and tie-breaks, no
  intra-layer chaining vs inter-layer chaining, layer order D1..D6, deferred D3 voice per run,
  DM-5 guard, output caps, DR-1 exclusions (Char, spell, typed/key echo), NFC and phantom
  handling, `LangPlan` run splitting with tags and scripts, property/fuzz no-panic and progress.
- **Symbols:** overlay order per tag, `ru-ru → ru → en` fallback, user/extension overrides,
  complex rule override, bad lines skipped, existing punctuation behaviours unchanged on
  shipped data, UI words from catalog language.
- **Config/CLI:** schema 2→3 fixture and comments/unknown/obsolete preservation; every new key
  defaults/round-trip/classification; profile `[[dictionary]]` accepted and PK-1 intact;
  extension manifest arrays; `gorca dict` add/remove/list/check/preview/import/export including
  10k rules, malformed lines, Python lookaround/backref rejection, wildcard, Orca GVariant and
  TSV, atomic write/hash refusal/symlink refusal; `xtask strings`.
- **Core/daemon:** Reader snapshot swap and scope on focus/profile/suspend/safe mode; per-segment
  lang; `speech.dictionaries_toggle` Base save path; watch/debounce/last-good; extension data
  only for matching enabled app; indentation state machine (change only, blank ignored, >72
  speech); progress tracker (rate limit, parse, indeterminate); mode/error/lock cue+word matrix;
  capital cue gating; AC1/AC2b benches; D1/D2 benches in `gorca-bench`.
- **Clients:** SSIP icon table and quantisation, distinct discrete files, theme completeness,
  `icons_installed`; voicego theme membership with parameterized cues; no cue sent when support
  is `None`.

## 6. Implementation slices (summary; ownership and tests in `docs/reports/2026-12-19-architect-m13-plan.md`)

| Slice | Content | Owner (arm) |
|---|---|---|
| S-1 | `gorca-speech::dict`: format, parser, compiler (AC/regex/fold), matcher, guard, limits, shipped D6 data | speech-engine (A) |
| S-2 | generalised symbol tables (tags, layers, fallback, extension/user parsing), `SpeechLang` | speech-engine (A) |
| S-3 | `gorca-speech` text pipeline, `TextRuntime`/`VerbalizeOpts`, run splitter, DR-1 exclusions | speech-engine (A) |
| S-4 | `gorca-config` schema 3, keys, migration, profile dictionary acceptance, catalog messages | integration (B) |
| S-5 | config task loaders/watch, Reader integration, `gorca dict` CLI, live reload | integration (B) |
| S-6 | `CueId` extension, SSIP/voicego mapping, theme WAVs + generator, daemon wiring | cues (B; disjoint files) |
| S-7 | cue producers: mode/error/lock, capital, indentation, progress, commands | cues (B; disjoint core files) |
| S-8 | benches D1/D2/AC1/AC2b, e2e/private-session checks, docs, review fix round | perf/test/reviewer |
