# Layered contracts, adaptive experience, maps and compute (0.8.0 preview; 0.9.0 additions)

Block 0.8.0 introduces the layered reader architecture of
[ADR-0039](../adr/0039-layered-contracts-adaptive-experience-and-map.md) and completes the
compute layer of [ADR-0038](../adr/0038-compute-layer-completion.md). It adds four things behind
preview settings that are on by default from schema 13, each with a `false` kill-switch:

- a small contract crate, `gorca-layer`, that gives every source, channel and optional layer the
  same typed envelopes, layer descriptors, states and degradation codes;
- local, text-free **experience heuristics** (`gorca-exp`) exposed only through the explicit
  `info.suggestions` chooser and reset by `experience.reset`;
- a RAM-only **content map** (`gorca-map`) over the already-built content backend vectors,
  exposed only through the explicit `browse.map` chooser;
- an optional **own weights pack** format (`gorca.weights.v1`) with an offline deterministic
  training script, a `gorca weights verify` CLI, learned operators and the calibrated
  `similarity.v3` table;
- the completed `gorca-cpu` floating-point and matrix kernels with runtime dispatch, fallback and
  exact-preserving content screening.

**0.9.0 additions (slices 0.9a–0.9c, on by default from schema 13):** the GRU experience model
(`gorca.exp.v2`, replay/validation/rollback), the experience map and full `Mode::Map` navigation
(`map.open`, `map.move_*`, `map.zoom_in/out`, `map.members_*`, `map.activate`, `map.where`,
`map.lens`, `map.focus`, `map.exit`, `map.source`), `gorca.weights.v2` packs with
`learned.v2`/`similarity.v4`, deterministic Louvain/structural grouped Related, `browse.gist`
extractive summaries and the advisory plugin-hints runtime with provenance and retraction. The
v2 attention tensors are identity `W` and zero `a` (uniform neighbour attention); attention
training is deferred. `gorca weights verify` now reports the actual pack format (v1 or v2). The
0.9.0 and the schema-13 defaults bundle no weights pack (the v2 candidate stays
local-only/unqualified). From schema 13 the implemented preview keys are **on by default** with a
per-key `false` kill-switch; `learned_weights` stays off by default.

Everything here is restart-scoped and forced off in safe mode. The quick-access preview commands
are bound in the shipped presets in focus, browse and review (and `map.open`/`map.source` on
`gorca+alt+shift+m`/`s`), and map navigation plus `map.exit` have defaults in `[keymap.map]`.
Nothing in this block changes automatic speech, braille, pointer output, reading
order, facts, the presentation field (`phi`, `psi`, status, `M*`, `gorca.field.v1`) or the graph
snapshot. Adaptive outputs are advisory and appear only in the explicit chooser surfaces described
below. A blind-user study remains planned.

Recorded evidence so far is the final 0.8.0 gate run
`docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T184002Z-TAZPkX/`
(release profile, CPU governor `powersave`, host load ~4.8–6.1, 0 failed steps). Overall status is
**PARTIAL**, not PASS: LC-G1, LC-G2, LC-G3, LC-G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10 and
COUNTERS-HEALTH pass; LC-G4, LC-G5, LC-G6, LC-G7, LC-G8, LC-G9, CD-B1/bench and nested CB-7 are
partial. LC-G7 does not meet its held-out quality gate: the bundled weights pack is a
non-qualified fixture and must not be shipped or enabled as a production pack (see
[Own weights pack](#own-weights-pack-gorcaweightsv1)). The 0.8.1 patch adds the real-app corpus
collection and `train_weights_v2.py` pipeline and records a locally trained candidate pack that
clears the 14-check held-out gate on its own corpus; the candidate is opt-in, not bundled, and
the bundled fixture pack is unchanged.

- Settings reference: [`docs/config-reference.md`](../config-reference.md#layer-experience-and-map-preview)
- Compute layer reference: [`docs/config-reference.md`](../config-reference.md#compute-layer-and-cpu-overrides) and [`docs/design/cpu-kernels.md`](../design/cpu-kernels.md)
- Design records: [`docs/adr/0039-layered-contracts-adaptive-experience-and-map.md`](../adr/0039-layered-contracts-adaptive-experience-and-map.md) and [`docs/adr/0038-compute-layer-completion.md`](../adr/0038-compute-layer-completion.md)
- Acceptance checklist: [`docs/plan/checklists/adaptive-layers.md`](../plan/checklists/adaptive-layers.md)
- Related guides: [`docs/user-guide/representation.md`](representation.md) and [`docs/user-guide/content-backend.md`](content-backend.md)

## Layer architecture and contracts

The reader is organised as a one-way dependency DAG (L0 downward to L7). Every contributor emits
exactly one of four typed envelope families, and a layer declares which families and contracts it
consumes and produces:

| Layer | Role | Crates / runtime | Contract | Consumes | Produces |
|---|---|---|---|---|---|
| **L0 Sources and channels** | Any accessibility source or input/output channel | connectors (AT-SPI, AccessKit), doc sources, plugin host, input, outputs | `gorca.fact.v1`, `gorca.intent.v1`, `gorca.output.v1` | transports, user, plugins, models | Facts, Intents, capability events |
| **L1 Ingestion and normalisation** | Common pipeline entry | `gorca-ingress`, `gorca-fuse`, `gorca-fact-api` | pure `FUSE`, admission, source state, TTL, redaction | Facts, Intents | fused semantic model, validated Intents, redaction marks |
| **L2 Model and snapshot** | Immutable scope snapshots | `gorca-model`, `gorca-graph` | `gorca.gv.v1` | fused model, doc sources | snapshots with revision/epoch |
| **L3 Content backend** | Content views, similarity, enrichment, maps | `gorca-features`, `gorca-vector`, `gorca-content`, `gorca-map`, `gorca-cpu` | `gorca.content.v1`, `gorca.map.v1`, `gorca.weights.v1` | snapshot, eligible text/candidates | vectors, rankings, content graph (fixture), map cells, learned scores — advisory |
| **L4 Presentation field** | Exact presentation truth | `gorca-represent` | `gorca.field.v1` | graph snapshot only | exact field, coverage, status, alternatives, `M*` |
| **L5 Adaptation / experience** | Local heuristics (0.8) and GRU model (0.9) | `gorca-exp`, core experience worker | `gorca.exp.v1` (events and heuristics); `gorca.exp.v2` (GRU + optional experience-map section) | L2 context features, L6 command feedback, prior checkpoint | ordered candidate commands, reasons — advisory |
| **L5b Map surface** | Kohonen map engine | `gorca-map`, core map worker, `gorca-exp` map | `gorca.map.v1` | L3 content vectors (content map); L5 context features (experience map) | cells, labels, members — advisory |
| **L6 Presentation / chooser** | Explicit surfaces and commands | core commands, chooser, review | `gorca.pres.v1` | L4, L3, L5, L5b, L2 (explicit commands only) | chooser lists, utterances, `JumpTo`, `RunCommand` |
| **L7 Outputs** | Speech, braille, cues, pointer | speech/braille/cue/pointer backends | `gorca.output.v1` | L6/L4 presentation | speech, braille, cues, pointer, capabilities |

The four envelope families are:

- **Fact** — state about nodes/regions (ADR-0024, unchanged). Only granted sources write Facts; a
  plugin cannot inject a Fact through an Intent or a vector through a Fact.
- **Intent** — something asked to happen: normalised keyboard/braille/pointer events, commands,
  virtual actions, plugin requests. Intents never enter FUSE; they are validated by input policy
  and the command table. `ChooserEffect::RunCommand` lets an explicit suggestion chooser item run
  a validated command through the normal command path (unknown or context-disallowed commands are
  refused).
- **Feedback signal** — the text-free `ExpEvent` produced only by the user's own core process
  after an eligible navigation command; never a Fact, never fused, never carried by a plugin or
  source transport.
- **Output intent** — `PresIr` and output commands for speech/braille/cues/pointer; output
  backends return capability/status events, which are service status rather than node facts and
  are not collected for learning.

Frozen contract and table version ids are registered in `gorca-layer` and validated fail-closed:
`gorca.fact.v1`, `gorca.intent.v1`, `gorca.gv.v1`, `gorca.content.v1`, `gorca.field.v1`,
`gorca.exp.v1`, `gorca.exp.v2`, `gorca.map.v1`, `gorca.weights.v1`, `gorca.pres.v1`,
`gorca.output.v1`, `gorca.layer.v1`, together with the table versions `fusion.v1`, `similarity.v2`,
`enrich.v1` and `related.v2`. A mathematical or wire change bumps the version with new goldens; it
is never changed silently.

Every optional layer has a descriptor (`LayerId`, `LayerKind`, implementation version, contracts,
capabilities, privacy class, budgets) and an explicit state machine:

- **States:** `Disabled`, `Starting`, `Ready { gen }`, `Degraded { reason, serving }`, `Failed`,
  `Stopped`. `DegradeCode` is one of `Disabled`, `DisabledBySafeMode`, `Unavailable`, `Timeout`,
  `RevisionStale`, `ScopeGone`, `Revoked`, `Quota`, `UnverifiedPack`, `CheckpointCorrupt`,
  `CheckpointVersion`, `ModelDiverged`, `Unsupported`, `CpuPortableFallback`.
- **Behaviour:** an off layer allocates no worker, cache, key derivation or file. A ready layer
  keeps its last ready generation while a new generation builds; a fault or deadline degrades to
  the previous generation or the documented fallback (heuristics, baseline order, structural/list
  fallback) and never blocks the reader. Scope close, privacy revocation or reset cancels
  in-flight work and purges state.
- **Truth separation:** no output of L3, L5, L5b or a weight pack is ever written into facts,
  `SemEntry`/FUSE, `NodeField`, `FieldSnapshot`, `phi`, `psi`, status, `alt_target`, `M*`,
  `gorca.field.v1`, graph snapshots or any automatic output. Field and graph goldens stay
  byte-identical with every new layer on.
- **No hot-path calls:** optional layers never run on the key-to-speech path; every cross-layer
  call has an absolute deadline, and results are tagged with scope/revision/epoch/generation so
  stale replies are dropped.

The registered optional layer ids are `experience.heuristics`, `experience.model`, `map.content`
and `map.experience`. 0.8.0 registered `experience.model` and `map.experience` as
`Degraded { reason: Unsupported }`; 0.9.0 activates them (GRU model and experience SOM).
`gorca ctl status` and `counters.toml` expose the heuristic and content-map layer state names
(`exp_layer_experience_heuristics`, `exp_layer_content_map`); there is no `gorca doctor` command,
and the full layer table is available through the Rust `LayerRegistry` API rather than a CLI
listing.

## Experience heuristics settings (schema 12/13)

Schema 12 adds five `[experimental]` keys next to the six 0.6/0.7 keys (all `Base` privacy keys,
restart-required, forced off in safe mode). From schema 13 all implemented keys default to
`true` and accept `false` as a kill-switch; `learned_weights` remains `false`:

```toml
[experimental]
representation = true        # required parent: presentation field and coverage
semantic_graph = true        # required for the content backend and the content map
map_surface = true           # content map chooser (browse.map); schema 12 makes it active
experience = true            # master switch for the local experience layer
experience_heuristics = true # deterministic exp.heur.v1 heuristics and suggestion ordering
experience_model = true      # 0.9: GRU model gorca.exp.v2 (needs experience)
experience_map = true        # 0.9: experience map + Mode::Map (needs experience)
learned_weights = false      # optional verified gorca.weights.v1 pack (see below)
```

Effective rules (computed centrally in `gorca-config`):

| Key | Effective rule | Notes |
|---|---|---|
| `experience` | `experience` | Master switch. Off means no collector, worker, channel, ring, cache, key or checkpoint file. Enabling it without any effective child (`experience_heuristics`, `experience_model`, `experience_map`) also starts no experience worker. |
| `experience_heuristics` | `experience && experience_heuristics` | Deterministic `exp.heur.v1` heuristics; on by default. |
| `experience_model` | `experience && experience_model` | 0.9 GRU model (`exp.gru.v1`, hidden 32 or 64, replay buffer, validation rollback, `gorca.exp.v2` checkpoint). Needs `experience`; on by default. |
| `experience_map` | `experience && experience_map` | 0.9 experience map (context SOM, 24-dimensional text-free features, checkpoint map section, `Mode::Map` source). Needs `experience`; on by default. |
| `map_surface` | `representation && semantic_graph && map_surface` | Content map chooser (`browse.map`). Inactive before schema 12; active from schema 12 and on by default from schema 13. |
| `learned_weights` | `semantic_graph && learned_weights` plus a verified pack loaded at startup | Effective only when the content backend is active, a verified `gorca.weights.v1` pack is installed, and the flag is on; otherwise the closed-form 0.7 path is used. |

The six earlier keys (`representation`, `related`, `summaries`, `semantic_graph`,
`semantic_alternative`) and their effective rules are unchanged.

- **Migration:** schema bumps are stamp-only edits that keep comments, unknown keys and explicit
  values. Schema 11 migrates to schema 12, schema 12 to schema 13 and schema 13 to schema 14
  (`schema = 14`; `[webbridge] enabled = false` comes from the schema-14 default): absent keys
  take the new defaults, explicit `false` values survive. Fixtures are
  `crates/gorca-config/tests/fixtures/schema11.toml` and `schema12.toml`, plus inline schema
  13→14 tests.
- **Config check:** `gorca config check` reports a warning diagnostic when a dependent key is set
  without its parent (`experience_heuristics`/`experience_model`/`experience_map` without
  `experience`; `map_surface` without `representation` and `semantic_graph`; `learned_weights`
  without `representation` and `semantic_graph`) and warns that `learned_weights` cannot be
  verified by config check (the daemon verifies the pack at startup and falls back if absent).
  `gorca config check` exits non-zero when it reports any problem, but startup never fails on these
  settings: the ineffective feature simply stays off.
- **Safe mode:** all eleven `[experimental]` effective values are forced false while the global
  file stays unchanged and editable; gorca logs one info line for the representation group and
  one for the experience group and starts no preview worker, cache, key or file.
- **Preset bindings:** all four presets bind the quick-access commands in focus, browse and
  review: `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative`,
  `browse.related`, `info.suggestions`, `browse.experience_map`, `browse.gist`,
  `notifications.list`, `input.command_list`, `onboarding.start` and `experience.reset` on
  `gorca+alt+c/l/a/r/s/e/g/n/h/o/x`; `browse.map` on `gorca+alt+m` in focus, browse and review;
  `map.open` and `map.source` on `gorca+alt+shift+m`/`s`; map navigation and `map.exit` in
  `[keymap.map]`. Override or unbind any of them in `[keymap.<context>]` or with
  `gorca ctl commands bind`.

`info.suggestions` is available in focus, browse and review; `browse.map` in focus, browse and
review; `browse.experience_map` in focus, browse and review; `experience.reset` in any context; `map.*`
commands in map mode, and `map.open`/`map.source` in focus, browse, review and map.

### Suggestions chooser (`info.suggestions`)

`info.suggestions` opens an explicit chooser listing the context-appropriate navigation commands
for the current base mode (focus/review: object navigation and review moves; browse: browse
cursor, quick navigation, container, activate and find; at most 16 candidates). The list is built
in a deterministic baseline command-table order. Pressing Enter runs the chosen command through
`ChooserEffect::RunCommand` after command-table and context validation (an unknown or
context-disallowed command is refused as "item no longer available"); Shift+Enter speaks the
command's help.

When `experience` and `experience_heuristics` are effective and the local store has data for the
current context, the list is reordered by the deterministic `exp.heur.v1` policy and each item
shows a localized reason when one of the evidence contributions is non-zero ("chosen often in
similar contexts", "chosen recently in similar contexts", "often chosen after the previous
command", "usually leads to progress"). With the flag off or on a cold start (no history), the
order is exactly the baseline order; the chooser source still exists and no announcement is added.
With the heuristics active and a non-baseline ordering, the chooser title says "suggestions,
ordered by experience" subject to `report.suggestions_adaptive` (true by default, live toggle
`report.suggestions_adaptive_toggle`); turning the report key off keeps the adaptive order and
drops the title suffix. The source is advisory: no score is ever spoken and no reading output,
mode or automatic announcement changes.

## What is collected locally and privacy

Experience collection is local and privacy-filtered (the `experience = false` kill-switch stops
it entirely). Events are created only after the fail-closed privacy
gate, only for explicit navigation commands in focus, browse or review modes, and never for
commands that are not navigation candidates. An event is not constructed at all when the master
flag is off, the node or context is excluded, or the runtime is degraded.

**Excluded (no event is produced):**

- private/incognito windows, sensitive applications (`[security] sensitive_apps`), any
  application that has a terminal node, and the held terminal-secret state;
- secret or sensitive nodes, editable fields, and the roles `TextBox`, `PasswordBox`, `SearchBox`,
  `SpinButton`, `Combobox` and `Terminal`;
- all text, names, descriptions, labels, URLs, titles, typed characters, keystrokes, clipboard
  content, speech content or durations, raw timestamps and raw node identities.

**Included (integer codes only):** a monotonic sequence number, a coarse day bucket (`unix day`,
not a timestamp), an HMAC scope tag, mode code (Focus/Browse/Review/Chooser/Prompt), channel code
(Key/BrailleKey/Chooser), command id, previous command id, a coarse `NodeClass` (role,
parent_role, depth class, flags, child count, has-text/view-mask bits, a status bitfield and a
landmark code), outcome code (Advanced/Repeated/Back/Activated), coarse dwell bucket
(`<250 ms`, `<1 s`, `<3 s`, `>=3 s`), chooser rank bucket (`0..=7`, `8+`) and a coarse item class.
There are no `Debug` raw dumps of events.

**Storage and scope.** The per-install 32-byte key lives in the state directory as `install.key`
(mode `0600`, never followed through symlinks); the current scope is the HMAC-SHA-256 tag of
`"global"` under that key (the checkpoint file name is the 16-character lowercase hex tag, not a
profile, app or site name). The state directory is derived from `--state-dir` / `STATE_DIRECTORY`
/ `$XDG_STATE_HOME/gorca`, joined with `experience/`, created `0700`. Per-site scope checkpoints
and a separate per-user global prior are in the design; 0.8.0 implements only the single global
scope. The checkpoint is written atomically: a temporary file `0600` in the same directory,
`fsync`, rename; the previous generation is kept as `<tag>.exp.1` for rollback. Load only reads
the main `<tag>.exp` file, verifies magic, version, checksum, bounds and scope, and fails closed
(corrupt, truncated, oversized, unknown/newer version or scope mismatch) to the heuristics/baseline
while keeping the file untouched and recording a counter. A missing or unreadable key falls back
to an in-memory session only.

**Budgets and cadence.** In-memory event ring: 256 slots, drop-oldest, drops folded into a
counter. Heuristic store: at most 4096 contexts, 16 commands per context, 4096 transition pairs,
estimated aggregates capped at 256 KiB per scope; overflow folds a context to a coarse key and
then to the mode key, and evicts the oldest context. Checkpoint file hard cap: 4 MiB; declared
total budget for all scope files: 16 MiB (a constant in `gorca-layer`; with only one global scope
in 0.8.0 it is not reached). Checkpoint I/O runs on a blocking thread with a 750 ms deadline; the
worker saves at most every 5 minutes of activity (300 s) while dirty, on an explicit save request,
and attempts one bounded final save on clean cancellation. A save failure keeps the previous file
and records `exp_checkpoint_failures`.

**Reset.** `experience.reset` is an explicit command. When the experience layer is enabled it
opens a confirmation chooser with two items: reset experience data for this scope, and reset all
experience data. Applying a choice cancels pending work, clears the published aggregates and asks
the worker to delete the checkpoint file(s), including the `.exp.1` rollback generation; the
confirmation "experience data reset" / "all experience data reset" is subject to
`report.experience_reset` (true, toggle `report.experience_reset_toggle`). When the layer is off,
the command answers "experience data is not enabled" subject to `report.experience_unavailable`
(true, toggle `report.experience_unavailable_toggle`). Uninstalling removes the state directory;
safe mode loads nothing. The install key is not deleted by a reset.

**Heuristic policy `exp.heur.v1`.** Scores are integer milli units and combine five terms with
fixed small weights — prior (10,000 milli for the first baseline candidate, stepped down by 500
per later candidate), frequency (weight 4, shrinkage `k_s = 8`), recency (weight 2, 14-day
half-life table capped at 60 days), transition from the previous command (weight 3, shrinkage
`k_t = 4`) and outcome (weight 2, activate/advance over repeat/skip using the user's own outcome
distribution, shrinkage 4). The context key is a deterministic hash of (mode, role bucket, depth
bucket, previous command, status, landmark). Ties resolve by command id ascending. A context with
no history scores equal to the prior, so a cold start reproduces the baseline order; no model, no
exploration and no content are involved. Explain contributions (prior, frequency bucket, recency
day bucket, transition count, outcome split) are computed by the pure `gorca-exp` crate; the
chooser exposes only the localized reason wording, never scores.

## Content map (`browse.map`)

With `representation`, `semantic_graph` and `map_surface` effective, `browse.map` (focus,
browse or review context) opens a chooser of the non-empty cells of a deterministic Kohonen SOM built from
the already-built content backend `node_views`: every eligible block with a fused unit vector
(512 dimensions, active 448) is an item. The map is RAM-only, text-free and advisory; it never
writes facts, the field, `phi`, `psi`, status or exports, and it is not persisted.

- **Algorithm and parameters (`map.v1`):** rectangular grid sized by
  `side = clamp(round(sqrt(N / 24)), 4, 8)` (so 8×8 for large scopes), deterministic PCA
  initialisation on the top two principal axes (power iteration, fixed sign, largest absolute
  loading positive; no RNG), batch SOM for 30 iterations with a Gaussian neighbourhood on grid
  Euclidean distance annealed geometrically from `side/2` to `0.5`, fixed-order accumulation and
  BMU tie-break by cell index ascending. Prototypes stay means. Limits: at most 65,536 items and
  512 dimensions per map.
- **Updates:** anchored incremental updates use sufficient statistics and the anchored prototype
  `W' = (Σ h_σ x + λ W) / (Σ h_σ + λ)` with `λ = 0.1 · N / K`, and hysteresis that keeps an item
  in its cell unless `d²(x, W_c) > d²(x, W_best) + ε` with `ε = 0.25 · median(QE²)`. The
  content-map runtime coalesces updates with a 500 ms debounce, latest scope revision wins, the
  previous ready generation is served while updating, and deadlines are 2 s for a build and
  200 ms for an update.
- **Memory and cache:** one active map per scope is at most 2 MiB accounted (codebook K×D f32,
  norms, sufficient statistics, assignments, member lists); the cache holds at most four scopes
  and 8 MiB. Maps are dropped on scope close, privacy epoch bump or revocation, which also closes
  an open map chooser.
- **Chooser and navigation:** cells are listed in row-major order. Each item's label is resolved
  live from the current document or mirror, never stored in the snapshot; it names up to four
  eligible terms, the member count and the dominant role (or count and role when no terms are
  available). Secret, redacted, non-speakable and vanished nodes are excluded; a cell with no
  valid live member is omitted. The chooser supports the usual type-to-filter and paging. Enter
  jumps to the first live member through the existing `JumpTo` effect and speaks it with normal
  wording; numeric scores and distances are never spoken.
- **Cold start and fallback:** a missing map queues a bounded background build from the content
  index (or requests the content index first when it is not ready). In a web browse document it
  falls back explicitly to the elements list; in native, desktop and terminal scopes there is no
  elements list, so it says "content map is not available" instead of the web-only "not in a web
  page". A pending, failed or fallback map follows the same path. The fallback notice is subject
  to `report.map_fallback` (true, toggle `report.map_fallback_toggle`). A scope with fewer than 12
  items, fewer than 2 filled cells, zero variance/rank below two axes, or no eligible items
  produces a structural fallback reason (`empty`, `small-data`, `degenerate`, `few-cells`) and
  says "map not useful for this scope" (plus "showing the elements list" in a web browse
  document) under the same report key. With `map_surface` ineffective, `browse.map` answers
  "content map is not enabled". Terminal content (X-7 off) reports the terminal privacy boundary
  for coverage, related and the content map instead of a map result.
- **Metrics:** QE, median squared QE, topographic error, empty-cell fraction, maximum load ratio,
  filled cells and item count are diagnostics/tests only; `map_builds`, `map_updates`,
  `map_failures` and `map_bytes` are counters. The pure `gorca-map` crate exposes a non-text
  cell explanation (cell id, row, column, member count, distance bucket label) and `trust@10`.
  Final D=512 fixture measurements (`gates-20261223T184002Z-TAZPkX`): build 2k p95 58.75 ms
  (target ≤ 100 ms) and 10k p95 363.13 ms (target ≤ 500 ms); anchored update 2k p95 8.20 ms and
  10k p95 43.64 ms (target ≤ 200 ms); 2k fixture: 64 cells, 23 filled, empty fraction 0.6406,
  `trust@10` 0.9700; prediction p99 0.109 µs (target ≤ 100 µs); 168-byte experience checkpoint (`0600` file,
  `0700` directory), canary hits 0. LC-G6 remains partial because no comparison against the
  2026-10-12 QE/TE/trust baseline fixture or public Python SOM reference file was recorded.

## 0.9.0 additions: model, experience map, full map mode and v2 weights

- **GRU experience model (0.9a).** With `experience = true` and `experience_model = true`,
  `gorca-exp` adds a closed 48-command vocabulary, frozen 10-field text-free feature vector,
  GRU (hidden 32 default, 64 alternative; 11,036 or 26,492 parameters), a 4 MiB RAM-only replay
  ring (131,072 entries), Adam training in sliced steps with cancellation, validation guard and
  rollback, and the `gorca.exp.v2` checkpoint (80-byte header plus v1 tables, weights/moments and
  SHA-256; `exp.gru.v1`). Heuristics remain the cold-start and fallback order; models are
  local-only, text-free and on by default with a `false` kill-switch.
- **Experience map and `Mode::Map` (0.9b).** `experience_map = true` adds a 24-dimensional
  text-free context SOM built from the replay entries and a compact map section inside
  `gorca.exp.v2` (≤ 64 KiB). The full ADR-0002 §8 map mode is active: `map.open` opens the
  content map when ready (or the experience map when only that is ready), otherwise falls back
  to the elements list; arrows skip empty cells in O(1); `map.zoom_in` opens a zoom sub-map or
  member list; `map.zoom_out` steps back or exits; `map.members_next/prev`, `map.activate`,
  `map.where`, `map.lens` (Topic → Kind → Mixed), `map.focus` and `map.exit` work on both map
  sources. `map.source` chooses the content or experience map when both are ready, opens the one
  that is ready, or delegates to `map.open` when neither is ready. A ready experience map also
  answers `browse.experience_map`. Members are live, observed items, never secret; labels follow
  the source order and scores are never spoken.
- **Learned v2, grouped Related, gist and plugin hints (0.9c).** `gorca.weights.v2` adds
  `learned.v2`/`similarity.v4` and 27-tensor packs (attention `W`/`a` are identity/zero in the
  0.9 candidate), with fail-closed fallback to the closed-form path on missing/malformed/version
  mismatch. Related is grouped by structural sections when available, else deterministic
  Louvain communities, else the flat category. `browse.gist` is implemented (`gist.v1` MMR,
  scope/length disclosure, repeat expands, secrets dropped fail-closed). Advisory plugin hints
  are attributed in elements and suggestions with provenance, hedging and retraction, never
  override observed labels/order and never add behaviour. The 2-hop content alternative exists
  as an offline evaluation helper; the runtime still rejects `max_content_hops > 1`. The v2
  candidate pack is local-only, not bundled, and attention training was not run.
- **Counters and report keys:** the six `report.*` toggles and the `exp_*`/`map_*`/
  `exp_layer_*` counters remain. In 0.9.0 only `report.map_fallback` has an active map emit
  path; `report.map_partial` and `report.map_cell` are persisted keys and toggles (but no map
  path emits a partial-map or cell-member summary yet). See
  `docs/config-reference.md` for the full key list and `docs/user-guide/commands.md` for every
  command and its context/gate.

## Own weights pack (`gorca.weights.v1`)

The content backend still works without any model: the closed-form 0.7 path remains the fallback.
A learned pack is optional data loaded behind the existing projection/fusion/enrichment/ranking
hooks.

- **Training pipeline:** `tools/research/weights/train_weights.py` is a deterministic,
  standard-library-only script. It mirrors the Rust `gorca-features` feature extraction over the
  synthetic multiview fixture corpus (`crates/gorca-testkit/fixtures/related_quality_multiview.json`),
  chooses fusion logits, enrichment beta and RRF weights by a fixed deterministic search on one
  cluster split, calibrates `similarity.v3`, and writes a byte-deterministic pack plus an
  evaluation report:

```sh
python3 tools/research/weights/train_weights.py \
  --out-pack crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt \
  --out-report tools/research/weights/eval_report.json
```

  The shipped fixture pack is 944,864 bytes, SHA-256
  `d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a`, seed `20261223`,
  corpus `gorca.fixture.related_quality_multiview.v1`, licence `GPL-3.0-or-later`. No network, no
  user data and no wall-clock values enter the pack. The corpus is synthetic and small (50 nodes,
  48 labelled quality queries, four training and four held-out clusters), and the projections are
  fixed block embeddings with identity LayerNorm affine — not a trained text encoder. The report
  records held-out metrics separately; the Rust quality/determinism gate is
  `crates/gorca-testkit/tests/weights_gates.rs`. **The bundled pack fails that gate's held-out
  quality check and is not quality-qualified.** In the recorded run (`gate_w1`):
  `in_sample_met = true`, `held_out_structural_met = true`, `held_out_met = false`,
  `no_enrich_gate_met = false`, `pack_gate_qualified = false`; the held-out degraded MRR@10 delta
  against the no-enrichment baseline has mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12.
  The pack is a fixture and provenance example only: it must not be shipped or enabled as a
  production pack, and `learned_weights` stays off by default. Using learned weights requires
  training and validating on your own corpus with the included pipeline. The v2→v3 gains shown on
  this small synthetic fixture are not held-out wins on real documents and must not be cited as
  such.
- **Real-corpus pipeline and candidate pack (0.8.1):** `tools/research/weights/train_weights_v2.py`
  is a deterministic, numpy-only script (project venv) that trains a `gorca.weights.v1` pack on
  the local real-app corpus collected by `collect_corpus.py` (with `atspi_extract.py` and
  `corpus_gtk_app.py`). Collection runs one app per private headless session (Chromium, Firefox
  ESR, GTK 4, GTK 3, AccessKit dual_app and fakeapp) over synthetic multilingual scenario
  documents: 16 topics × 5 languages (en, ru, de, zh, ar), 3,708 selected nodes, 81 clusters,
  with fit/validation/held-out topic splits and a privacy canary. Every generated node is
  exported through gorca's own `debug graph-export` and `debug content-export`; the Python view
  masks matched the Rust `view_mask` on all 3,708 nodes (0 mismatches). The pipeline is
  data-free at runtime (no network); the raw corpus stays local outside the repository and is
  never committed. The commands are:

```sh
python3 tools/research/weights/collect_corpus.py \
  --out ~/.local/share/gorca-training/corpus-v1
python3 tools/research/weights/train_weights_v2.py \
  --corpus ~/.local/share/gorca-training/corpus-v1/corpus.json \
  --out-pack ~/.local/share/gorca-training/artifacts/gorca-weights-real-v1c.gwgt \
  --out-report ~/.local/share/gorca-training/artifacts/eval-report-real-v1c.json
```

  The local candidate pack `gorca-own-weights-real-v1` is 945,440 bytes, SHA-256
  `e20b5959b6c5818a9e08422711eebe219f4898241486b66c65e4ef603dfddaa4`, 19 tensors, licence
  `GPL-3.0-or-later`, written byte-deterministically (an independent rerun reproduced the same
  SHA-256). On held-out topics t13–t16 (n = 928; bootstrap 95% CI, 2,000 samples) it reached all
  MRR@10 0.8503 / P@5 0.7638 vs 0.2275 / 0.1769 for the closed-form hash baseline, degraded
  MRR@10 0.6797 vs 0.1900 baseline and 0.4520 no-enrichment ablation (+0.2278, 95% CI
  [0.1792, 0.2834]); per-language MRR@10 was en 0.8605, ru 0.8531, de 0.8316, zh 0.8716,
  ar 0.8055. It clears all 14 checks of the strict held-out gate (`pack_gate_qualified = true`,
  `failed_checks = []`), and a temporary Rust runtime test re-encoded the corpus with the real
  `gorca-features` encoders and matched the Python learned metrics to floating-point precision.
  **The candidate is not bundled in the release, no raw corpus or personal data is committed,
  and `learned_weights` remains off by default.** It is an opt-in research result trained on
  synthetic scenario text rendered by real applications, not real user documents; held-out has
  only four topics and 196 balanced degraded queries, LibreOffice was not collected, GTK4
  collapses custom roles, AccessKit was collected only through the AT-SPI side of `dual_app`, and
  textless images share geometry so all models score MRR 0 on that subset. To try it, copy the
  verified pack to `$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt` (default
  `~/.local/share/gorca/weights/gorca-weights-v1.gwgt`), check it with
  `gorca weights verify --json`, enable `[experimental]` `representation = true`,
  `semantic_graph = true` and `learned_weights = true`, and restart gorca. `gorca config check`
  still emits its warning for `learned_weights = true` because it cannot inspect a pack; that
  warning is expected. Full details and iteration history are in
  [`docs/reports/2026-12-24-python-engineer-real-corpus-weights.md`](../reports/2026-12-24-python-engineer-real-corpus-weights.md);
  the sanitized public sample fixture is
  `tools/research/weights/fixtures/real_corpus_public_sample.json` (105 Chromium held-out nodes,
  synthetic text only).
- **Pack format:** one binary file. Layout: magic `GWGT` (4 bytes), binary format version `1`
  (little-endian u16), kind byte (`0` = own, `1` = Degtyar adapter), flags byte `0`, header length
  (u32), a deterministic UTF-8 JSON header with sorted keys, zero padding to a 64-byte boundary,
  64-byte-aligned little-endian finite f32 tensors in sorted id order, zero padding to 64 bytes,
  and a trailing SHA-256 over every preceding byte. Header fields: `format`
  (`gorca.weights.v1`), `pack_id`, `pack_version`, `kind`, `operator_version` (`learned.v1`),
  `feature_schema`, `encoders` (per view), `contracts` (`fusion.v1`, `similarity.v3`, `enrich.v1`,
  `related.v2`), `corpus_id`, `corpus_sha256`, `seed`, `script`, `git_id`, `licence`,
  `provenance_note`, `similarity` rows and the `tensors` table (id, dims, offset). There are no
  executable payloads, pickle, ONNX or code. Limits: at most 64 tensors, dimensions up to 2 axes
  and 2^20 per axis, header up to 256 KiB, hard file cap 64 MiB, and a 16 MiB cap for own packs.
  The verifier rejects bad magic/version/kind/flags, non-JSON or invalid headers, a non-GPL-3.0
  licence, missing/wrong-shaped/overlapping/misaligned/non-finite tensors, non-zero padding,
  checksum mismatch, and any contract/operator/similarity mismatch; all failures are typed and
  the caller stays on the closed-form baseline.
- **Verification CLI:** `gorca weights verify --weights-pack=PATH [--json]` (a positional
  `PATH` and `--weights-pack PATH` are also accepted) verifies one pack and prints metadata only
  (never tensor values, never logs or copies them into speech). Without a path it resolves
  `$GORCA_WEIGHTS_PACK`, then
  `$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt` (fallback `$HOME/.local/share/gorca/weights/...`);
  the daemon's own `--weights-pack=PATH` option is separate from this standalone command.
  The daemon loads the configured pack at startup only when `representation`, `semantic_graph`
  and `learned_weights` are effective; a missing, unreadable or rejected pack leaves the
  closed-form baseline and records `repr_learned_pack_failures` / `repr_learned_fallbacks`.
  `gorca weights verify` is a standalone check and does not contact the daemon.
- **Learned operators and `similarity.v3`:** a verified pack supplies required tensors
  `projection.W.<view>` (D=512 × view dim), `projection.b.<view>`, `layernorm.gamma.<view>`,
  `layernorm.beta.<view>` for text, struct, layout and code; optional paired
  `attention.W.<view>` / `attention.a.<view>`; `fusion.logits` (5 values); `enrich.beta_milli`
  (5 values); and `rank.rrf_weights` (6 values). Projection and fusion are deterministic
  fixed-order f32/f64 operators with explicit-mask masked softmax; enrichment is a residual
  one-step step; ranking uses learned fused/related parameters with the explicit `similarity.v3`
  calibration rows carried in the pack. The frozen `similarity.v3` table mirrors the shipped pack:
  text `tau_q16 = 42598` (cosine 0.65), struct `58982` (0.90), layout `58982` (0.90), code
  `62258` (0.95), fusion `45875` (0.70), all `kmax = 16`, directed. A pack that changes the vector
  space ships its own calibrated table; `similarity.v2` is never reused for it. When no pack is
  loaded, related ranking and content similarity remain the 0.7 closed-form path.
- **Degtyar adapter (optional external):** `kind = "degtyar_adapter"` is accepted by the same
  loader and mapped into the same tensor names/dims. Nothing is bundled or downloaded: a pack
  exists only if the owner places a file in the user weights directory and enables the flag; its
  provenance/licence must be in the manifest; a mismatch or missing file falls back to the
  closed-form path. No adapter validation report exists yet, so the adapter kind is untested in
  0.8.0.

## Compute layer and CPU dispatch

`gorca-cpu` detects the CPU at process start (`init` is the first statement of the daemon's
`main`, before argument or config parsing runs any kernel) and resolves a function-pointer table.
Detection and disable handling are unchanged from ADR-0027; `--cpu-disable=LIST` or
`GORCA_CPU_DISABLE=LIST` (comma-separated feature names, or `all`/`portable`) forces the named
extensions off transitively. One INFO log line is emitted per missing or disabled feature; unknown
names are reported once. No new environment variables are introduced. `gorca --version
--verbose` prints the CPU fingerprint, detected/disabled/in-use features, the resolver source and
one line per kernel with its chosen implementation and numeric class.

- **Numeric classes:** every kernel declares `Exact` (bit-identical to portable; the text
  kernels), `ExactOrder` (same order over the same scores; `f32-topk`) or `Bounded { max_ulp,
  max_abs }` (within the declared bound of an f64 oracle). `Exact`/`ExactOrder` may be used
  anywhere; a `Bounded` kernel is used only by advisory layers (SOM, future model) or inside an
  exact-preserving screening wrapper that rescores every candidate with the canonical scalar
  specification. `gorca-vector` keeps its scalar `dot`/`cosine` as the canonical path and adds
  `knn_screen_exact` and a blocked-SoA `ExactF32` screen over `f32-dot-fast`/`f32-matvec-t`;
  `gorca-content` screens fused kNN and semantic-alternative candidates with the same rule and
  Q16 near-zero guard, while `rank_related_v2` full lists stay canonical. The fast path runs only
  when the resolved kernel is non-portable; under `GORCA_CPU_DISABLE=all` the original scalar scan
  runs unchanged, so content outputs and goldens are bit-identical.
- **Kernels and tiers:** safe slice modules `gorca_cpu::vector` (`dot`, `axpy`, `l2sq`, advisory
  `cosine_fast`), `::matrix` (`matvec`, `matvec_t`, `gemm_small`), `::elem` (`exp`, `tanh`,
  `sigmoid` scalar canonical and slice-dispatched, `softmax_masked`), `::topk`, and `AlignedF32`
  (64-byte aligned safe buffer; kernels use unaligned loads so alignment is never a precondition).
  x86_64 tiers are portable (baseline SSE2) → SSE4.1 → AVX → AVX2 → AVX2+FMA (preferred; FMA is
  a separate requirement). aarch64 uses baseline NEON through the same table. AVX-512 and
  AVX10.1 are detected and listed but have no kernel implementation until a measured p99 win on
  real hardware with no loss on AVX2 hosts. No `std::arch` or `#[target_feature]` exists outside
  `gorca-cpu/src/arch/` and the existing `gorca-input-xkb`; `xtask deps` rule 18 enforces it.
- **Deterministic elementary functions:** `exp`, `tanh` and `sigmoid` have published in-crate
  polynomial/rational approximations with golden bit checks and no libm calls; training/checkpoint
  arithmetic uses the portable canonical functions, inference may use the dispatched kernels.
- **What is faster (measured on the 0.8b1/0.8b2 host, AVX2+FMA, shared host load):** dot 14.9×,
  matvec ~7.5×, gemm ~5.3×, l2sq ~5.4×, softmax ~5.8×, topk ~5.5× at 10k, tanh ~4.0×, sigmoid
  ~2.1×, exp ~1.9× at 1024. `axpy` and `matvec-t` are memory-bound against an autovectorised SSE2
  body (axpy 1.0–1.15×; matvec-t 2.1–2.2× at 64×64 and 8×512, ~1.4× at 64×384). Final run
  `gates-20261223T184002Z-TAZPkX` (release, `powersave`, load ~4.8–6.1) caller bench host vs
  `GORCA_CPU_DISABLE=all`: fused lazy scan 10k p99 0.670 ms vs 1.261 ms (earlier recorded
  0.640/1.226 and 0.913/1.769 ms; 0.8b2 0.954/1.628 ms), 100k p99 9.375 ms vs 12.762 ms,
  semantic alternative 10k 0.700 vs 1.269 ms, warm Related rank 10k 4.709 vs 5.053 ms. Direct
  CB-6 gate host: fused lazy scan 10k p99 1.078 ms / 100k 10.353 ms pass; portable: 10k
  2.484 ms pass, but 100k 21.062 ms > 20 ms limit fail (mean 14.656, p50 12.725 ms; isolated
  rerun 13.49 ms pass); semantic alternative 10k host 0.714 vs portable 1.877 ms; runtime warm
  content query 10k p99 host 12.508 vs portable 17.205 ms; cold content build 10k p95 host
  431.3 vs portable 426.8 ms; host RSS/VmHWM 48,696 KiB.
  Dispatch overhead through the table on 8 floats measured 1.98–2.28 ns against 1.36–1.64 ns
  inline (CD-B0 gate ≤ 3 ns). `f32-gemm-small` is implemented and tested but remains deferred by
  ADR-0038 Q-C5.
- **Fallback:** missing or disabled features choose the next lower tier or portable; there is no
  fault and no error to the user beyond the INFO log line. Wrong dimensions, short masks and
  non-finite inputs fail closed or follow the documented per-kernel rules. CI runs the workspace
  under `GORCA_CPU_DISABLE=all` and a `cpu-matrix` job over `""`, `all`, `avx2`, `avx2,fma`,
  `avx2,fma,sse4.1`; Intel SDE (`-nhm`, `-hsw`, `-skx`, `-icx`) and `qemu-aarch64` jobs are manual
  and unverified, so they claim no coverage and never benchmark.

## Virtual checkable controls (0.11.0)

WIT 0.12 / manifest 4 adds a virtual checkable control (`show = checkbox`, ADR-0028 r5,
ADR-0029 r2) for first-party `Toggle`/`Select` non-destructive actions. It is a model-only
synthetic `Checkable` leaf (role checkbox) placed after its real host; it never owns state,
never creates DOM and is never sent to a connector or the Web Bridge. Its checked value is a
read-only mirror of the host's published `Check`/`Select` state: it is withheld or dissolved
when the state is absent or conflicting, when the host is secret, or when a native checkable is
already present. Third-party offers degrade to an attached action (no synthetic node). The
accessible name is the stable action label plus a bounded host-name context (for example
"Select message, …, checkbox, not checked" / «Выделить сообщение, …»); the label does not flip
between select/unselect.

Activation (Enter on the control, the host's primary action, the actions menu or
`actions.perform`) runs the action's normal plan through the source-neutral `Activate` ladder
(engine action → bridge → pointer fallback) and verifies that the host's published state
reaches the expected value within 300 ms; timeout speaks "No effect" once with no retry and no
optimistic flip. An action that uses a WIT 0.12 `activate` step must hold the manifest-4
`web-events` grant (first-party T2 only), including for bridge dispatch. `report.virtual_buttons` governs whether the stop appears in browse, object
navigation, elements list and quick nav (`quicknav.*.checkbox`); silencing it keeps the action
in the actions menu and the host's own `Select` state. In Telegram Web, selection mode offers
the **Select message** checkbox backed by the real `.Message` row click and `Select` facts;
the selection count, toolbar and batch actions remain the real page controls. It appears only
in selection mode and dissolves on exit. See also the [Web Bridge guide](webbridge.md) for
activation through the optional browser bridge.

## Known limitations

- **Block 0.8.0 was released in 0.8.0 as a preview; from schema 13 the implemented preview flags
  are on by default with `false` kill-switches.**
  Slices 0.8a–0.8f are implemented; the must-fix round is done and the final gate run is
  recorded (`gates-20261223T184002Z-TAZPkX`, overall **PARTIAL**, conditions above); reviewer
  re-check is complete (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed,
  R2-2 disclosed). `docs/design/layers.md` was planned in the 0.8a slice and is not written
  yet; this guide and the ADR carry the layer contract description.
- **0.9.0 model and map scope.** The GRU model, `gorca.exp.v2` checkpoint, experience SOM and
  full `Mode::Map` are implemented in 0.9.0 (see the additions above) and on by default from
  schema 13. The four keyboard presets ship a `[keymap.map]` table (arrows, Return/KP_Enter,
  Space, Escape/Backspace, Tab/Shift+Tab, L/W/F, `q`/`gorca+alt+shift+m` for `map.exit`);
  `map.open` and `map.source` are bound in focus/browse/review.
  Attention tensors in the v2 weights candidate are identity/zero (uniform attention); attention
  training is deferred. Earcons for map edges are not implemented: map moves and zoom speak and
  an edge uses the boundary cue. A zoom sub-map for a large cell (more than 30 members) is built
  synchronously on the Reader lane from at most 256 live members; only an explicit `map.zoom_in`
  triggers it. Experience scope is still global only; checkpoints are `0600` and not encrypted;
  there is no per-site experience scope or cross-device sync, and model cold-start/shrinkage
  counters and session disable are not persisted (a reload starts cold and revalidates).
- **Experience heuristics are fixed and simple.** Weights (`4/2/3/2`) and shrinkage constants are
  versioned integers chosen by design, not calibrated on user data; the context table is bounded
  and folds overflow; only the global scope exists (no per-site scopes); the 16 MiB total budget
  is a declared constant not exercised with one scope; checkpoints are protected by `0600` file /
  `0700` directory permissions and contain no text, but are not encrypted (Secret Service
  encryption is deferred); there is no cross-device sync, export or network path. Expect baseline
  order until enough local navigation exists, and modest, explainable reorderings rather than
  learning. `.exp.1` is kept for rollback but is not loaded automatically. LC-G5 is partial: the
  offline held-out replay evaluation (top-1/top-3/MRR with bootstrap CI vs static baseline) is
  not implemented or recorded in 0.8.0.
- **Map quality is empirical.** SOM topology preservation is measured on fixtures, not guaranteed;
  the grid is at most 8×8 (64 cells), small scopes fall back to the elements list, and empty
  cells are skipped. The content map is built only from the content backend's fused vectors (so
  it requires `representation && semantic_graph && map_surface` and inherits their scope and
  vector limits); 0.9.0 adds the experience map, zoom sub-map, lens and `Mode::Map`. Map quality
  is empirical and small scopes still fall back to the elements list; cell labels are resolved
  live and may change as the document changes; a member that becomes secret or disappears is
  dropped before activation.
- **Own weights pack is not quality-qualified.** The bundled pack is trained only on the
  50-node synthetic multiview fixture with fixed block embeddings and identity LayerNorm; there
  is no trained text encoder, no external data, no user content and no runtime network. Its
  recorded Rust quality gate FAILED the held-out qualification (`pack_gate_qualified = false`,
  `held_out_met = false`, `no_enrich_gate_met = false`; held-out degraded MRR@10 delta mean
  −0.01111, 95% CI [−0.03196, +0.00974], n = 12), so the pack is a fixture/provenance example
  only and must **not** be shipped or enabled as a production pack. `learned_weights` stays off
  by default; production use requires training and held-out validation on your own corpus with
  `tools/research/weights/train_weights.py` (synthetic fixture pipeline) or
  `tools/research/weights/train_weights_v2.py` (real-app corpus pipeline, 0.8.1). The 0.8.1
  real-corpus candidate `gorca-own-weights-real-v1` clears the strict 14-check held-out gate on
  its synthetic real-app corpus (all MRR@10 0.8503 vs 0.2275 baseline; degraded 0.6797 vs 0.4520
  no-enrichment) but is **not bundled** and remains an opt-in research result with the corpus
  limitations listed above (synthetic scenario text, four held-out topics, no LibreOffice, GTK4
  role collapse, MRR 0 on textless); it is installed manually under
  `$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt`, and `gorca config check` always warns
  about `learned_weights = true` because it cannot inspect the pack (expected). The Degtyar
  adapter kind exists in the codec but has no validation path or shipped pack. A pack is
  installed manually, verified at startup, and never fetched.
- **Compute evidence is partial.** ADR-0038 CD-P (the profile-first audit of storm/typing/browse
  and content/SOM/GRU workloads) remains open and the full CD-B1 PX-7 v3-vs-default measurement
  is partial in the final run (`CD-B1/bench: partial`, `CD-P: open`); the 0.8b2 caller-bench v3
  comparison was mixed/within noise and justified no v3 variant. In the final loaded run the
  portable fused scan met the 10k budget (2.484 ms p99 pass) but missed the 100k 20 ms budget
  (21.062 ms p99; host 10.353 ms pass; isolated rerun 13.49 ms pass), disclosed here.
  `axpy` and `matvec-t` do not meet the 2× CD-B2 median gate at every size, so they stay under the
  owner's hardware-aware directive without claiming that gate. `f32-gemm-small` is deferred. The
  dedicated `cpu_f32_equiv` fuzz target is not added; proptest suites and the 10^5 screening fuzz
  tests cover the current kernels/wrappers. The SDE and qemu-aarch64 CI jobs are manual and have
  not been run; NEON code was not compiled locally (the project toolchain has x86_64 targets
  only) and is unverified. AVX-512/AVX10.1 have no implementations.
- **Carried 0.7 residuals.** Nested CB-7 remains partial: an allocation profiler for flag-off zero
  allocations and a snapshot-level soak over repeated content rebuilds are still unmeasured
  (flag-off is verified behaviourally); LC-G4 key-to-speech A/B uses the 0.6 v1-background test
  (baseline 0.135 ms / loaded 0.121 ms p99, Δp99 0.014 ms) and the full chooser suggestion query
  and checkpoint reader-stall timings are unmeasured; LC-G8 does not inject SIGSTOP/SIGKILL of a
  subprocess or disk-full checkpoint writes; LC-G9 has no single per-result explain record for
  learned-weights semantic-alt; CB-8 full GTK3/GTK4 daemon transcripts remain partial. See
  [`docs/user-guide/content-backend.md`](content-backend.md#known-limitations).
- **Deferred block items.** The 2-hop content semantic alternative is offline-evaluation only
  (runtime still rejects `max_content_hops > 1`); attention training, checkpoint encryption,
  Secret-Service key management, cross-device sharing and any adaptive reading order are deferred
  or rejected. Plugin hint runtime, grouped Related, learned v2 format and extractive gist
  landed in 0.9.0. There is no blind-user study yet; every layer keeps a `false`
  kill-switch (safe mode forces preview layers off), and the 0.9.0 RC has no 72 h
  soak/security/licence audit (moved to backlog).

## Where the code lives

- Layer contracts, envelopes, DAG validation, augmentation groups, event codes, truth separation,
  schema-12 flag types and bounds: `crates/gorca-layer/src/`.
- Experience heuristics, `gorca.exp.v1`/`gorca.exp.v2` codec, GRU model and context SOM:
  `crates/gorca-exp/src/`; core experience runtime/worker/commands:
  `crates/gorca-core/src/experience/`; map mode and map commands:
  `crates/gorca-core/src/map/{mode,commands,source}.rs`; experience-map chooser source:
  `crates/gorca-core/src/chooser/sources/experience_map.rs`.
- SOM engine, anchored update and metrics: `crates/gorca-map/src/`; core content-map runtime and
  worker: `crates/gorca-core/src/map/`; map chooser source:
  `crates/gorca-core/src/chooser/sources/map.rs`; suggestions/reset chooser sources:
  `crates/gorca-core/src/chooser/sources/suggestions.rs`.
- Weights codec, learned operators and `similarity.v3`/`v4`: `crates/gorca-content/src/{weights,learned,similarity,hierarchy}.rs`;
  training pipeline and report: `tools/research/weights/`; fixture pack:
  `crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt`; CLI: `crates/gorca-daemon/src/weights.rs`.
- CPU kernels and dispatch: `crates/gorca-cpu/src/{vector,matrix,elem,topk,table,class,defs,arch}`;
  design and recipe: [`docs/design/cpu-kernels.md`](../design/cpu-kernels.md).
- Schema 12/13 keys, migration and config check: `crates/gorca-config/src/{settings,load,patch,save}.rs`;
  commands and gates: `crates/gorca-core/src/commands/{table,compile,handlers}.rs`; English/Russian
  catalogs: `crates/gorca-i18n/catalog/{en,ru}/{commands,settings,system}.msg`.
