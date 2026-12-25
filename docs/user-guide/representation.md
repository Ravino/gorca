# Math and immersive representation (research preview)

gorca 0.6.0 introduced a research preview of richer reading representations based on the
deferred representation study and the typed weighted-graph accessibility model (ADR-0036); 0.7.0
extends it with the model-free content backend (ADR-0037, schema 11); 0.8.0 added the
experience and map preview, and 0.9.0 adds grouped Related, extractive gist (`browse.gist`) and
the learned v2 pack format. From schema 13 the implemented preview keys are on by default with
per-key `false` kill-switches. It is not a new reading
mode and it does not change normal speech, braille, focus, browse or review output. It adds
explicit commands that (a) tell you what the current scope contains and what your currently
enabled output channels can and cannot convey, (b) let you jump to the nearest covered
alternative through the existing review and chooser interface, and (c) optionally open a RAM-only
list of related content blocks.

The preview is **on by default** from schema 13; setting `experimental.representation = false`
(or any child key) turns it off, changes need a gorca restart, and safe mode forces it off. Its
tables are heuristic and its related vectors lexical; a blind-user study has not been run. The
preview never turns speech or braille on, off
or into a different format, and it adds no automatic announcements.

- Settings reference: [`docs/config-reference.md`](../config-reference.md#experimental-representation-preview)
- Design records: [`docs/adr/0036-math-representation-preview.md`](../adr/0036-math-representation-preview.md) (presentation field) and [`docs/adr/0037-content-backend-070.md`](../adr/0037-content-backend-070.md) (content backend)
- Acceptance checklists: [`docs/plan/checklists/representation.md`](../plan/checklists/representation.md) (Block 0.6.0) and [`docs/plan/checklists/content-backend.md`](../plan/checklists/content-backend.md) (Block 0.7.0)
- Content backend and Related v2 guide: [`docs/user-guide/content-backend.md`](content-backend.md)

## Enable the preview

The preview lives in `[experimental]` (schema 13); every implemented key defaults to `true`
and is a kill-switch when set to `false`:

```toml
[experimental]
representation = true         # coverage summary, coverage chooser, nearest covered alternative
related = true                # RAM-only related index and Related chooser
semantic_graph = true         # content backend, Related v2, content-view counts
semantic_alternative = true   # semantic alternative for Uncovered nodes
summaries = true              # extractive gist (browse.gist), needs representation + related
map_surface = true            # content map (see adaptive-layers.md)
# Set any key to false to turn that layer off; learned_weights stays false without a pack.
```

Each key is a `Base` privacy setting with restart semantics: edit the global file and restart
gorca (the settings app and `gorca ctl` show the keys; a live change does not take effect until
restart). `related` only works when `representation` is also true; `semantic_graph` needs
`representation` (Related v2 also needs `related`); `semantic_alternative` needs
`representation` and `semantic_graph`. `gorca config check` warns when a dependent key is set
without its parent, but never fails startup. In safe mode (`--safe-mode` or the automatic
safe-mode marker) all six effective values are forced off while the configuration file stays
editable; gorca logs one info line and starts no preview worker. Schema bumps are stamp-only edits
that keep comments, unknown keys and explicit values; schema 12 migrates to schema 13 where the
implemented `[experimental]` keys are on by default and explicit `false` values survive. The
schema 11 content backend (views, calibrated similarity, Related v2 and the `Uncovered` semantic
alternative) is described in
[`docs/user-guide/content-backend.md`](content-backend.md); with `semantic_graph` and
`semantic_alternative` off everything below behaves exactly as in 0.6.0.

The preview commands are **bound in the shipped presets** in `focus`, `browse` and `review`
(`gorca+alt+c` `info.coverage`, `gorca+alt+l` `browse.coverage_list`, `gorca+alt+a`
`browse.coverage_alternative`, `gorca+alt+r` `browse.related`, `gorca+alt+s` `info.suggestions`,
`gorca+alt+e` `browse.experience_map`, `gorca+alt+g` `browse.gist`; `gorca+alt+m`
`browse.map`). Override or unbind them in `[keymap.<context>]` or with
`gorca ctl commands bind`; a binding outside a command's allowed contexts is refused. A
user-bound non-gorca chord is grabbed only while the corresponding kill-switch is on, and while
it is off the key reaches the application. Invoking a preview command while its flag is off
answers "preview disabled" and does nothing.

| Command | What it does | Contexts |
|---|---|---|
| `info.coverage` | Speak the orientation summary of the current scope; press twice for role-class counts and the nearest covered alternative of the current node (plus content-view counts when `semantic_graph` is effective). | Focus, Browse, Review |
| `browse.coverage_list` | Open the "Scope coverage" chooser over the current scope. | Focus, Browse, Review |
| `browse.coverage_alternative` | Jump to the current node's nearest covered alternative (a separately scored content or nearby target for `Uncovered` when `semantic_alternative` is effective) and speak the destination through the normal review presentation. | Focus, Browse, Review |
| `browse.related` | Open the "Related here" chooser for the current node or block (needs `representation` and `related`; uses Related v2 when `semantic_graph` is also effective). | Focus, Browse, Review |
| `browse.gist` | Speak a deterministic extractive gist of the current scope (`gist.v1` MMR; needs `representation`, `related` and `summaries`). It always states scope and length, pressing twice expands, secret/redacted candidates are dropped fail-closed and counted, and the order follows source sentences. | Focus, Browse, Review |

## Coverage summary and orientation

`info.coverage` reports a compact summary of the current scope:

> document: 120 nodes, 85 covered, 10 partial, 20 uncovered, 5 unknown

The scope is chosen from where you are: browse mode and a document review node use that
document; a native review node uses its window surface; Review on the desktop uses the desktop;
Focus uses the focused window surface (or the desktop when no window surface is focused). If no
scope is available it says "no coverage available".

The statuses mean:

- **Covered** — the scope content can mostly be conveyed by the output channels that are active
  now (currently speech and/or braille; layout has no gorca output channel in 0.6.0).
- **Partial** — some, but not most, of the requirement is met by the active channels.
- **Uncovered** — the active channels convey none of the requirement; for example an
  undescribed figure, which requires a visual/layout channel.
- **Unknown** — the node's states were never fetched. Unknown is not proof of a missing
  description: a fetched node with an empty description is scored as uncovered, while an
  unfetched node stays unknown.
- **Redacted/structural** — redacted and structural container nodes are not counted as content
  gaps and never appear in the chooser; redacted content remains readable and navigable as
  before. When the current node is in a terminal widget (X-7 off) or every content node in the
  scope is redacted (for example a sensitive application), coverage, related and the content map
  report that content is excluded for privacy instead of showing zero counts or a generic empty
  result.

If no output channel is active (speech off/muted and no ready braille display), the summary adds
"no active output channel" instead of presenting that as a content failure. If the scope was
larger than the graph snapshot limit (50 000 nodes), it adds "truncated scope" and counts cover
the built prefix.

A second press of `info.coverage` adds role-class counts (text content, code, table structure,
math, described figure, figure with name only, undescribed figure, fallback text) and, when the
current node is Partial, its nearest covered alternative as a relation word, label and role (for
example "nearest described by alternative: ..."); otherwise it says "no covered alternative"
(ADR-0036 r1.1 defines the nearest covered alternative for Partial nodes only). When
`semantic_graph` is effective, the second press also appends one localized content-view count
line ("content views: N text, N structure, N layout, N code") from a warm content index, or
requests a build and says "content views not ready yet" / "content views unavailable" without
late speech (see the [content backend guide](content-backend.md)).

The first request for a scope builds the derived field on a background worker. If it is not
ready yet, the command says "coverage not ready yet" and warms the cache; it never speaks the
result later on its own. A failed build says "coverage unavailable". When the next command runs
after the build completes, the summary is spoken and rendered to braille if braille is active,
through the same presentation pipeline as every other gorca message.

## Coverage chooser and nearest covered alternative

`browse.coverage_list` opens the "Scope coverage" chooser with categories in this order:
**Uncovered**, **Partial**, **Unknown**, **Covered**. Empty categories are omitted once the scope
is ready; a cold scope opens with the categories present while the build runs. Items show the
node's normal live label and role plus its status word, never a numeric score. The chooser
supports the usual type-to-filter and paging. Pressing Enter on an item moves to that node
through the normal review/browse destination and speaks it like any other jump; the chooser
closes. Secret, redacted and structural entries are never listed, and a target that disappeared
or became secret before activation is refused.

`browse.coverage_alternative` jumps directly to the precomputed nearest covered alternative of
the current node (at most two hops through the graph, preferring semantic relations such as
described-by, labelled-by and controls over containment and sequence/geometry). It is an
explicit command: the destination is spoken through the normal review presentation, with no new
wording or score. It answers "no covered alternative" when the node is already Covered,
Uncovered, redacted, unknown or structural, or has no precomputed alternative; cold or failed
scopes answer "coverage not ready yet" or "coverage unavailable". With `semantic_alternative`
effective, an `Uncovered` node instead gets a separately scored `ContentSimilar` (one content
hop) or `StructuralRelated` (up to two UI hops) covered target, worded "similar covered content"
or "nearby covered content" — never a typed relation and never `psi`; the alternative job starts
independently of the Related index, so the structural fallback works even when Related is cold,
pending, failed or disabled; see
[`docs/user-guide/content-backend.md`](content-backend.md).

The field math is exact integer arithmetic: requirements and channel availability are per-mille
integers, coverage is fixed-point with 0 and 1 exact, and rounding is round-half-up. The
channel-optimisation diagnostic in the design (mean-normalised objective over the presentable
layer) is diagnostic only, never spoken and never applied to speech or braille settings.

## Related content

With `representation = true` and `related = true`, `browse.related` opens the "Related here"
chooser for the current content node or block. Candidates are eligible content blocks in the
same scope; the query is the current block's text vector and blocks with the same content key
are excluded. Ranking fuses three lists by weighted reciprocal rank: text cosine, structure
cosine and graph proximity of at most two hops over positive-accessibility edges. Labels and
roles are resolved from the live document or mirror when the chooser pages, never stored in the
index. Enter jumps to the selected block and speaks it through the normal destination
presentation; scores and cosines are never spoken.

Boundary outcomes are explicit: "no related content" when the current node is the desktop, has
no eligible text vector or is outside the index; "related index partial" before the list when
the scope was truncated or the RAM store cap prevented encoding everything; "related
unavailable" when the worker failed or the related feature is unusable.

The related index is built on demand for the active scope: eligible nodes get a deterministic
hashed n-gram text vector (256 dimensions) and structure vector (64 dimensions) after
eligibility is checked. There is no model, no network, no sidecar and no pretrained vocabulary.

With `semantic_graph` also effective, `browse.related` ranks with **Related v2** (ADR-0037):
eligible nodes additionally get text-free Layout (64 dimensions) and symbol-preserving Code (64
dimensions, `Code`/`Math` roles only) views, the query may have any non-empty subset of views,
ranking fuses a mask-scaled fused multi-view list and per-view lists with UI-graph proximity,
and one-step neighbour enrichment can supply missing query views with an explicit
"ranking inferred missing content views from related blocks" disclosure. The chooser title,
filter, paging, JumpTo, boundary messages and no-score rule are unchanged. Details, calibrated
thresholds and limitations are in [`docs/user-guide/content-backend.md`](content-backend.md).

## What is spoken and brailled

All preview output is an explicit result of an explicit command, composed through the existing
presentation pipeline: counts and status/role/relation words only, no `phi`, `psi`, `M*`, cosine
or rank numbers, and no hidden ranking in normal reading. Braille receives the same presentation
through the existing braille renderer when a display is ready. There are no ambient or automatic
preview announcements, no new `report.*` keys, and no mode change: coverage and related are
ordinary chooser sources and use the existing chooser JumpTo effect.

The preview never enables, disables, mutes, reformats or reconfigures speech or braille.
Channel availability is read from the live speech and braille state; the design's channel
diagnostic is advisory only and is not written back to settings. Normal reading, alerts, find,
review and browse output are untouched whether the flags are off or on.

## Privacy and data

- **Field (coverage):** built only from the graph snapshot's text-free node features (role,
  flags, depth, lengths, structure) with the existing redaction rules already applied. It stores
  no raw text, no accessible names, no hashes and no timestamps. Redacted and structural nodes
  are not listed in the coverage chooser, are never described as content gaps and are excluded
  from the summary's counted content nodes; secret or sensitive content is masked fail-closed; edges
  incident to redacted nodes have zero accessibility weight. The field cache is in RAM (up to
  32 MiB, LRU) and is cleared
  when a scope closes, an application goes away, privacy state changes, a revocation or masking
  occurs, or the preview restarts.
- **Related (vectors):** eligibility is checked before any normalisation, hash or key is derived.
  Password roles and their subtrees are excluded including their name; editable text content is
  excluded (the accessible name/description of an editable field itself may be used only where
  the existing rules allow); sensitive applications, private/incognito windows and modal secret
  prompts are excluded; terminal content is excluded in 0.6.0; secret lines caught by the X-11
  filter are dropped before hashing; redacted nodes are excluded; unfetched/unknown nodes get no
  vector. The session key is 32 random bytes read from `/dev/urandom` at process start (a
  deterministic fallback is used only if that read fails), kept only in RAM and zeroised on
  drop. Vectors live only in RAM in a bounded store (96 MiB logical accounting across cached
  scopes, LRU eviction, partial-index disclosure when full; see Known limitations for the
  measured physical RSS) and are dropped on scope close,
  privacy epoch bump or revocation. Nothing is written to disk, no sockets or models are opened,
  no network call is made, and no text, key or vector is logged; diagnostics expose counts and
  byte sizes only.
- **Content backend (schema 11):** the same eligibility-before-key rules apply to all four
  encoding views; policy-level exclusions exclude the node from every view. Code views use
  only non-empty eligible non-editable `Code`/`Math` code text (names/descriptions never create
  a Code view). Layout vectors are text-free (role, selected flags, depth/children buckets and coarse bounds shape/size only — no
  names, descriptions, text lengths, hashes, app class, raw coordinates or pixels). Views stay
  in the same RAM-only 96 MiB logical store (two-scope build reservations stay within it) and
  session-key scheme; an additional content overlay of query/top-k and semantic-alternative
  side caches is capped at 16 MiB, and the semantic-alt cache expires/evicts Ready, Pending and
  Failed entries within budget with public `semantic_alt_cache_bytes`/`semantic_alt_cache_entries`
  gauges. Revocation and worker abort signal cancellation; inferred views are ephemeral per
  query and never written back to the store; the semantic alternative uses no field bits and
  never relaxes `psi`. See [`docs/user-guide/content-backend.md`](content-backend.md).
- **Field export:** the JSONL export is text-free and never contains keys or hashes. It is a
  local file you ask for explicitly; the `--out` file is created with mode 600. Redacted nodes
  keep role and structure with zero requirement/coverage and `status: "redacted"`.

## Diagnostics and export

With the preview enabled, diagnostics counters appear as `repr_*` in `gorca ctl status` and in
`counters.toml` (and the diagnostics bundle): field builds/hits/misses/failures/stale drops/
evictions, node/edge/byte counts, build p99 in milliseconds, `repr_safe_off`, and the related
counters (builds, queries, failures, vector entries and bytes, encode failures, keys blocked,
revocations). With `semantic_graph` effective, content counters are added: per-view entries and
bytes (`repr_views_{text,struct,layout,code}_{entries,bytes}`), content builds/queries/failures,
enrichment queries and inferred ones, `repr_graph_edges` (0 in the daemon runtime by design —
lazy kNN; a full graph is fixture/offline only), semantic-alternative queries/hits, content
evictions and `repr_content_safe_off`. They carry no content, text, keys or vector values.

The offline **content** dump is:

```sh
gorca debug content-export --fixture PATH [--scope surface:<c>:<s>:<l>|doc:<id>|desktop] \
  [--format jsonl] [--out PATH] [--max-nodes N] [--state-dir DIR] [--include-eval]
```

It reads the same fixture format, builds the multi-view encodings and the calibrated fused
similarity graph in a short-lived process, and writes deterministic, text-free `gorca.content.v1`
JSONL (header parameters/calibrated thresholds/counts, node view masks, similarity edges;
`--out` mode 0600 with existing files forced to 0600 and symlink paths refused; `--include-eval`
adds a text-free `metrics` object on labelled fixtures). It is fixture-only and fails closed
naming `--fixture` when omitted. The pure crate also exposes full `explain` (weights,
thresholds, kNN, enrichment provenance, rank traces), `channels.v1` and offline loss/label-leak/
cross-modal/recovery evaluation helpers. There is no live content export and no user-facing
explain command. See the [content backend guide](content-backend.md).

The offline field dump is:

```sh
gorca debug field-export --fixture PATH [--scope surface:<c>:<s>:<l>|doc:<id>|desktop] \
  [--format jsonl] [--out PATH] [--max-nodes N] [--state-dir DIR]
```

It reads a graph snapshot fixture (the same fixture format as `gorca debug graph-export`),
builds the presentation field with speech and braille active and layout inactive, and writes
deterministic `gorca.field.v1` JSONL: a header line with scope, revision, epoch, truncation flag,
table and field versions, channel mask, availability and context; node lines with role, depth,
redacted flag, requirement vector, coverage, status, class and optional alternative; and edge
lines with from/to, edge kind, weight and edge accessibility. The same fixture and parameters
produce byte-equal output, with no timestamps. In 0.6.0 field export is **fixture-only**: there
is no live-scope source attached to the short-lived CLI, and running it without `--fixture`
fails with a message naming the flag rather than guessing at the live desktop.

The pure `gorca-represent` crate also exposes structured `explain`/`explain_node` diagnostics
(scope metadata, counts, configuration diagnostic and per-node requirement/coverage/status/
class/alternative) for tests and tooling. There is no separate user-facing `explain` command in
0.6.0, and no score or channel diagnostic is ever spoken.

## Known limitations

- **Heuristic tables.** Requirement and edge-weight tables (`req.v1`, `wt.v1`) and the
  thresholds `theta = 0.5`, `lambda = 0.15` are heuristic priors, not calibrated against
  user data. Misclassification is possible on virtualised lists, name-only figures, CSS
  backgrounds, JSON/ARIA roles and unfetched states. A table change is a versioned data change
  with new golden tests, and calibration on a fixture corpus is required before such a change.
- **Lexical related vectors.** `HashNgramV1` is a deterministic hashed word unigram/character
  trigram encoder: it captures surface spelling, not meaning, synonyms or cross-language
  semantics. On the 60-query ru+en quality corpus the aggregate gate passes (hashed MRR@10
  0.9477, P@5 0.6267; lexical baseline 0.8684, 0.5533), and the regression floors are pooled
  P@5 >= 0.60, English >= 0.60 and Russian >= 0.55. Russian P@5 alone is 0.5733, below the 0.60
  target (English 0.6800); this risk is accepted for the research preview, not solved.
- **Related memory is logical, not RSS.** The 96 MiB cap is logical store accounting: at the
  cap the store is charged 100,662,744 B (552 B under budget) deterministically, but measured
  process RSS/VmHWM is ~124.3–124.5 MiB (+~28.5 MiB allocator/Arc/posting-map overhead) and
  glibc retains ~124.5 MiB after the store is dropped; the LRU soak stayed bounded with no
  growth past ~130.7 MiB. The field cache cap (32 MiB) and the 50 000-node graph snapshot cap
  also bound live use. Treat the 96 MiB figure as store accounting, not as a process RSS
  ceiling.
- **Related scope limits.** The related index is built over the graph snapshot, which is
  truncated at 50 000 nodes (50 000 measured entries: 54.8 MB store / 64.8 MB accounted, so a
  live scope cannot reach the full 96 MiB store cap; the cap is verified directly on the
  store). The production related build deadline is 800 ms: cold 2k builds in 59–66 ms (p95),
  but measured 30k builds took 935–944 ms and 50k took 1,556 ms with the deadline extended to
  120 s, so oversized scopes time out and show "related unavailable" instead of a partial list.
  Practical related scopes are well below 30 000 blocks in 0.6.0.
- **R-9 load sensitivity.** On the shared host (powersave governor, loadavg ~1.4–2.8) the
  100k exact scan measured 6.07 ms p99 (gate <= 10 ms) and the 10k scan 0.818 ms; an earlier
  gates run under heavier load measured 14.948 ms p99 and failed, so the 100k scan budget is
  load-sensitive and not guaranteed on an arbitrary loaded desktop.
- **Exact candidate blocks.** Related candidates are individual eligible content blocks ranked
  by an exact linear scan over all blocks; there is no section-level grouping, no multi-scale
  block embedding and no approximate index (HNSW/ANN is deferred). The text view is truncated at
  4096 Unicode scalars before hashing.
- **Uncovered alternatives.** ADR-0036 r1.1 rules that under the literal edge-accessibility
  formula (`psi = 0` on any edge incident to an `Uncovered` node with `phi = 0`) the precomputed
  nearest covered alternative is defined for `Partial` nodes only (including paths through
  transparent structural containers); `Uncovered` nodes answer "no covered alternative" unless
  the separate schema 11 `semantic_alternative` flag is effective, which adds a separately scored
  `ContentSimilar` (one content hop) or `StructuralRelated` (up to two UI hops) alternative
  without changing `psi` or the field (see [`docs/user-guide/content-backend.md`](content-backend.md)).
- **Content backend limits (0.7.0).** The content backend uses the same lexical hashed vectors
  (surface spelling/structure, not meaning), calibrates non-text thresholds on synthetic
  fixtures, keeps Related as one flat list (structural section grouping, Louvain/SOM, 2-hop
  content similarity and HNSW/ANN are deferred). The layers are on by default from schema 13
  with `false` kill-switches. Latest complete
  gate evidence is PARTIAL: CB-7 (allocation profiler for flag-off zero and repeated-rebuild
  soak unmeasured; direct semantic-alt overlay 168 B/1 entry and RSS/VmHWM 48,504 KiB measured),
  CB-6 key→speech A/B under v1 Related background builds and full GTK daemon CB-8 remain
  partial/disclosed. See the [content backend guide](content-backend.md#known-limitations) for
  the full list.
- **Field and content exports are fixture-only**; live-scope sources are not wired (the same
  open item as `gorca debug graph-export`). `browse.gist` and `experimental.summaries` are
  implemented in 0.9.0 (deterministic extractive MMR with scope/length disclosure); grouped
  Related (structural sections or deterministic Louvain communities) is also 0.9.0. The content
  map is active from schema 12 and full `Mode::Map` navigation is described in
  [adaptive-layers.md](adaptive-layers.md).
- **No automatic channel changes.** The preview reports what the current channels can convey;
  it never switches channels or changes speech/braille settings, and its optimisation diagnostic
  is never applied.
- **Deferred work.** ONNX/`gorca-perceive` sidecar and e5 semantic find, learned content
  encoders/weight packs (conditional 0.8.0, ADR-0037 §10), OCR/SigLIP/pixel capture,
  HNSW/ANN, label memory/persistence, RDF/OWL/SHACL, FLF/DLF output switching, abstractive
  summaries, learned attention tensor training and a blind-user study are all outside
  0.6.0–0.9.0 (extractive gist landed in 0.9.0; SOM/map is in adaptive-layers.md; the preview is
  on by default from schema 13).
  Every `[experimental]` key has a `false` kill-switch; safe mode forces the preview off.

## Where the code lives

The pure math and field tables are in `crates/gorca-represent` (with a Python reference under
`tools/research/representation/`); the content backend math is in `crates/gorca-content`; the
related/content vectors and RAM store are in `crates/gorca-vector` and `crates/gorca-features`;
the core worker, cache, commands and chooser sources are in
`crates/gorca-core/src/representation/` (including `related.rs` and `semantic_alt.rs`) and
`crates/gorca-core/src/chooser/sources/{coverage,related}.rs`; the offline exports are
`crates/gorca-daemon/src/{field_export,content_export}.rs`. Tests are in the crates and in
`crates/gorca-core/tests/related_quality.rs`; the quality corpus is
`crates/gorca-testkit/fixtures/related_quality.json`.
