# Content backend and Related v2 (Block 0.7.0 preview)

gorca 0.7.0 adds a model-free **content backend** on top of the 0.6.0 presentation field:
multi-view content vectors, calibrated content similarity, one-step neighbour enrichment, an
upgraded **Related v2** chooser and a separately scored semantic alternative for `Uncovered`
nodes (ADR-0037, Block 0.7.0, schema 11). It is the same research preview as the
[representation guide](representation.md): on by default from schema 13 with a `false`
kill-switch per key, restart-scoped, forced off in safe mode, with no automatic announcements.

The backend is deliberately separate from the presentation field. The presentation field
answers *what a scope contains and what the enabled output channels can convey* (`phi`, `psi`,
statuses, `M*`, `gorca.field.v1`). The content backend answers *which content blocks are similar
to this block or could stand in for it*. Its view masks, fusion weights, cosines, inferred views
and semantic-alternative scores never feed `phi`, `psi`, status, `M*`, the field export, facts,
speech/braille selection or reading output. Nothing here is a learned model: there is no neural
encoder, no training, no model download, no network, no sidecar and no persistence in 0.7.0.

- Settings reference: [`docs/config-reference.md`](../config-reference.md#experimental-representation-preview)
- Presentation-field guide: [`docs/user-guide/representation.md`](representation.md)
- Design record: [`docs/adr/0037-content-backend-070.md`](../adr/0037-content-backend-070.md)
- Acceptance checklist: [`docs/plan/checklists/content-backend.md`](../plan/checklists/content-backend.md)

## Enable the content backend

Schema 11 adds two `[experimental]` keys next to the four 0.6.0 keys:

```toml
[experimental]
representation = true         # required parent: presentation field and coverage
related = true                # needed for Related v2 (browse.related)
semantic_graph = true         # content backend: Layout/Code views, fusion, similarity.v2, Related v2
semantic_alternative = true   # separately scored Uncovered semantic alternative
```

Effective rules:

- `semantic_graph` is effective only when `representation` is also true
  (`representation && semantic_graph`). It enables the multi-view content pipeline, the warm
  content-view count line in `info.coverage`, and Related v2 when `related` is also true
  (`representation && related && semantic_graph`).
- `semantic_alternative` is effective only when `representation` and `semantic_graph` are also
  true (`representation && semantic_graph && semantic_alternative`). It activates the semantic
  alternative for `Uncovered` nodes in `browse.coverage_alternative`.
- Both keys are `Base` privacy keys with restart semantics: edit the global file and restart
  gorca. `gorca config check` warns (never fails startup) when a dependent key is set without
  its parent. Safe mode forces all six `[experimental]` effective values off while the file
  stays editable, and logs one info line; no content worker, store or session key is created.
- Schema bumps are stamp-only edits that keep comments, unknown keys and explicit values; in
  schema 13 the implemented preview keys default to `true` and setting any of them to `false`
  turns that layer off. Following the 0.7.0 folded fix, `gorca ctl
  commands bind` validates the command name and its context against the command table and
  installed extension commands: an unknown command or a context the command does not allow is
  refused with a localized diagnostic and no config mutation.

With the kill-switches off, every 0.6.0 transcript, counter and golden is byte-identical.

## Views, vectors and fusion

The backend describes a node by which content representations exist for it, using a 5-bit
availability mask over `Text`, `Struct`, `Layout`, `Code`, `Ocr` (in that fixed order; `Ocr` is
reserved and has no vector in 0.7.0). Vectors are deterministic hashed n-grams keyed with the
RAM-only per-process session key, directly comparable to the 0.6.0 related vectors:

| View | Dimensions | Encoder | What it encodes |
|---|---:|---|---|
| Text | 256 | `HashNgramV1` text (unchanged from 0.6.0) | eligible name/description/leaf text |
| Struct | 64 | `HashNgramV1` structure (unchanged from 0.6.0) | role, depth, children, flags, app class |
| Layout | 64 | `HashLayout` v1 (new) | text-free geometry/structure tokens only |
| Code | 64 | `HashCode` v1 (new) | eligible `Code`/`Math` text with a symbol-preserving tokenizer |
| Ocr | 64 reserved | none in 0.7.0 | reserved block, never synthesized |

Multi-view encoding evaluates the privacy policy per view:

- **Policy-level exclusions** (`unknown`, password roles and descendants, editable content,
  sensitive apps, private/incognito windows, system secret prompts, terminal content, X-11
  secret lines, redacted nodes) exclude the node from **all** views, before any normalisation,
  hash or key is derived.
- **Text** keeps the 0.6.0 eligibility and normalisation rules, including the 4096-scalar cap.
  An empty text field drops only the Text bit; the node can still have Struct/Layout.
- **Layout** is built only from text-free features: role, selected flag bits, depth bucket,
  children bucket and coarse bounds shape/size buckets (`role:<u16> depth:<0|1|2|3|4+>
  children:<0|1|2-3|4-7|8+> flags:<bits> bounds:<absent|degenerate|square|wide|tall>
  size:<0|1..=8|9..=32|33..=128|>128>`). It contains no names, descriptions, text lengths,
  hashes, app class, raw coordinates or pixels; a textless figure can therefore still be
  indexed by Layout/Struct.
- **Code** is built only for nodes whose role is `Code` or `Math` and only from **non-empty,
  eligible, non-editable code text** that passed the same privacy and X-11 filtering as Text;
  names and descriptions never synthesize a Code view. Tokens are lowercase alphanumeric word
  runs (`u:`) and symbol runs (`s:`).
- **Fusion** (`fusion.v1`) is an explicit-mask convex combination: positive uniform per-mille
  priors over present views are renormalised over the available views (`sum w = 1`), and each
  block is scaled by `sqrt(w)` into a 512-d space (448 active dimensions). An empty mask yields
  no vector; there is no zero-vector query and no finite-shift softmax fallback.

That renormalisation is never coverage: missing views do not reduce fused weight mass, whereas
fixed-denominator `phi` decreases when a required channel/view is unavailable.

## Content similarity and `similarity.v2`

`cos_q16` quantises cosine similarity to `0..=65535` with round-half-up. A content similarity
edge is self-excluded, directed top-`kmax`, excludes duplicate Text/Code keys (duplicates expand
after ranking instead), and is admitted only when the cosine meets the space's calibrated
threshold. Thresholds are **per space**, frozen in `similarity.v2`, and never copied from the
dissertation's `0.6`:

| Space | `tau_q16` | Cosine | `kmax` |
|---|---:|---:|---:|
| Text | 19661 | 0.30 | 16 |
| Struct | 58982 | 0.90 | 16 |
| Layout | 58982 | 0.90 | 16 |
| Code | 58982 | 0.90 | 16 |
| Fusion | 58982 | 0.90 | 16 |

In the **fusion** space the calibrated base threshold is compared against a **mask-adjusted
effective threshold** (`similarity.v2`): two nodes with masks `A` and `B` can only reach a fused
cosine up to the mask ceiling `mcap(A, B)` (for uniform priors, `|A∩B| / sqrt(|A||B|)`; for
example 4 views vs 3 views reach at most 0.866 and 4 vs 1 at most 0.5). An edge or fused
neighbour is admitted iff `cos_q16 >= round_half_up(tau_base * mcap(A, B))`; disjoint masks
admit nothing, and full-mask pairs keep the base value. This keeps the calibrated base and still
lets cross-mask pairs (for example a 3-view block and a 4-view block with code) be neighbours.
Single-view spaces keep the plain threshold. An **uncalibrated** space fails closed: graph
construction and enrichment return no edges or inferred views; related ranking by cosine still
works without a threshold. No threshold is guessed.

At runtime gorca does **not** build a scope-wide content graph or store fused vectors: content
neighbours are computed lazily per query over the prebuilt per-view vectors (the block formula),
and the full all-pairs graph exists only in the fixture/offline export path. The diagnostic
counter `repr_graph_edges` is therefore 0 in the running daemon by design.

## Related v2 (`browse.related`)

With `representation`, `related` and `semantic_graph` effective, `browse.related` keeps its name,
contexts, "Related here" chooser, filter, paging and JumpTo behaviour, but ranks with **Related
v2** instead of 0.6.0 Related v1:

- **Query views.** The query is the current block's observed views. A block may have any
  non-empty subset: a textless figure can be queried by Layout/Struct, a structure-only block by
  Struct, a code block by Code. An empty mask answers "no related content".
- **Degraded-query ranking.** Candidates are eligible blocks in the same scope with a non-empty
  mask, excluding the query and blocks sharing its Text key (and Code key when both have Code).
  Ranking fuses, in fixed order, a fused multi-view cosine list, a per-view cosine list for each
  query view, and the 0.6 UI-graph proximity list (at most two hops over positive-accessibility
  `psi > 0` edges) by weighted reciprocal rank (fused 1.0, text 0.5, struct 0.3, layout 0.3, code
  0.3, graph 0.25; K = 60). Scores and cosines are never stored in labels, exported or spoken;
  labels and roles resolve live when the chooser pages.
- **Neighbour enrichment and provenance.** When the calibrated fused space admits top-k
  neighbours for the query, one-step enrichment (`enrich.v1`) can supply a missing view from
  those neighbours (uniform weight 0.25 per view; self excluded; neighbours lacking the view
  excluded). Inferred views are ranking hints with provenance only: the chooser speaks the
  notice "ranking inferred missing content views from related blocks" before the list when
  `inferred_mask != 0`. Inferred views never become stored views, facts, descriptions or status,
  and the stored query vector is never modified.
- **Boundaries.** "no related content" when the current node is the desktop, outside the index
  or has no non-empty view mask; "related index partial" when the snapshot was truncated or the
  RAM store cap prevented encoding everything; "related unavailable" when the worker failed or
  the feature is unusable; a cold build or query waits through the existing pending chooser and
  resolves or fails by the absolute deadline (800 ms build, 50 ms query).
- **Grouping.** In 0.7.0 Related showed one flat ranked list. 0.9.0 adds deterministic hierarchy
  grouping (`hierarchy.v1`): document structural sections when the warm index has at least two
  non-empty groups and one view, otherwise bounded deterministic Louvain communities, otherwise
  the historical flat category. Categories partition the ranked items; cold indexes stay flat.
- **Coverage counts.** With `semantic_graph` effective, a second press of `info.coverage`
  appends one localized line with counts of eligible nodes per content view ("content views: N
  text, N structure, N layout, N code"). If the content index is warm it shows the counts; if
  cold it requests a build and says "content views not ready yet" (no late speech; the next
  press shows counts); if the build failed it says "content views unavailable".

## Semantic alternative for `Uncovered`

By default (and whenever `semantic_alternative` is off) `browse.coverage_alternative` keeps the
0.6.0 rule: the nearest covered alternative is defined for `Partial` nodes only, and `Uncovered`
nodes answer "no covered alternative". With `semantic_alternative` effective as well, an
`Uncovered` source gets a **separately scored** alternative computed lazily by the worker (250 ms
deadline; no field change, no `psi` relaxation, no `NodeField` bit):

1. **`ContentSimilar`** — direct content similarity (one content hop). The semantic-alt job is
   started regardless of the Related index state: if a content index is warm it uses the
   prebuilt views, otherwise it runs with no index so the structural fallback is still
   available when the Related cache is cold, pending, failed or disabled (one press warms the
   alternative, the next jumps when ready). If the source has a
   non-empty content view mask, gorca scans eligible candidates with non-empty masks for a
   `Covered`, non-redacted target whose mask-adjusted fused cosine meets the calibrated
   `semantic_alt.v1` threshold (base equal to the fused `tau_q16`, same mask-ceiling scaling;
   optional enrichment as above). Content candidates always win over structural ones. If
   enrichment inferred a missing view, the wording says so.
2. **`StructuralRelated`** — when no content candidate exists (including when the Related
   index is unavailable), a breadth-first search up to two hops over the undirected UI
   topology (forward and reversed edges), ignoring `psi` (which is
   zero at an `Uncovered` node) but respecting redaction and policy exclusions. Targets must be
   `Covered` and eligible; intermediates may be structural containers. Ordering is ordinal
   (hops, weight-table tier, edge-kind priority, target `phi`, index); there is no invented
   numeric score. It finds e.g. a covered caption, sibling or described-by target without
   claiming the target describes or explains the source.

It is never `psi`, never a graph edge, and never claims a typed relation. On a hit the destination
is jumped to and spoken through the normal review presentation plus a distinct phrase:

- `ContentSimilar`: "similar covered content: \<label\>, \<role\>" (or "similar covered content,
  inferred from related blocks: ..." when inferred);
- `StructuralRelated`: "nearby covered content: \<label\>, \<role\>".

Wording never uses "described by"/"labelled by" and never shows scores. Cold or pending states
answer "coverage not ready yet" or "semantic alternative not ready yet" and warm the cache without
speaking later on their own; no candidate answers "no covered alternative"; a target that
disappeared, stopped being Covered or became secret before activation is refused. `Partial`
nodes and the `psi` score are untouched.

## Privacy and data

- **Eligibility before key.** The existing privacy policy and X-1..X-11 exclusions run before
  any normalisation, hash or key for Text, Struct, Layout and Code. Password roles and their
  descendants, editable content, sensitive applications, private/incognito windows, system secret
  prompts, terminal content, X-11 secret lines and redacted/unknown nodes get no key, no vector
  and no view at all.
- **Text-free Layout.** Layout tokens come only from text-free node features; no name,
  description, text length, hash, app class, raw coordinate or pixel can enter a Layout vector.
  Code vectors cover only eligible `Code`/`Math` text after the same filtering.
- **RAM only.** All views live in the same RAM-only keyed store with the same per-process random
  session key (zeroised on drop), the 96 MiB logical store budget, no disk, sockets, models,
  network or logs of text/keys/vectors; diagnostics are counts, bytes and milliseconds only.
  Inferred views are ephemeral per query and never written back to the base store.
- **Revocation and cancellation.** Scope close, app gone, document close, private-window/
  sensitive change, privacy epoch bump, revocation or safe mode drop content entries, per-view
  indices, the semantic-alternative side cache and grouped data immediately, and signal the
  worker's cancellation token so an in-flight detached job stops at its next check; no stale
  inference survives. Pending builds reserve only the remaining cache headroom, so two
  concurrent scope builds stay within the 96 MiB logical budget.
- **Memory accounting.** The 96 MiB store cap is logical accounting, not process RSS: at the cap
  measured RSS/VmHWM is ~124.3–124.5 MiB with roughly 28.5 MiB of allocator/Arc/posting-map
  overhead and glibc retention after drop. Four-view nodes cost about 2.1 KB each (~21 MB per
  10k, ~105 MB per 50k), so a live 50k scope can hit the 96 MiB logical cap and report
  "related index partial". The content overlay (query/top-k and semantic-alternative side
  caches) is capped at 16 MiB on top of the field cache (32 MiB) and the store; the
  semantic-alternative cache expires and evicts Ready, Pending and Failed entries before/at the
  budget and exposes logical `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges
  for tests and tooling; the snapshot is still capped at 50 000 nodes.
- **Exports.** `gorca debug content-export` is fixture-only, never contains text, names, keys or
  vectors, and writes an explicit `--out` file with mode 0600 (an existing file is forced to
  0600 and a symlink `--out` path is refused).

## Diagnostics and export

New `repr_*` counters (forwarded to `gorca ctl status` and `counters.toml`) report content
activity without content: `repr_views_{text,struct,layout,code}_{entries,bytes}` (per-view entry
counts and bytes), `repr_content_builds`, `repr_content_queries`, `repr_content_failures`,
`repr_enrich_queries`, `repr_enrich_inferred`, `repr_graph_edges`, `repr_semantic_alt_queries`,
`repr_semantic_alt_hits`, `repr_content_evictions`, `repr_content_safe_off`, and
`repr_keys_blocked` for policy exclusions before key derivation. `repr_graph_edges` is 0 in the
daemon runtime by design (lazy kNN; a full graph is built only by the fixture/offline export).

The offline content dump is:

```sh
gorca debug content-export --fixture PATH [--scope surface:<c>:<s>:<l>|doc:<id>|desktop] \
  [--format jsonl] [--out PATH] [--max-nodes N] [--state-dir DIR] [--include-eval]
```

It reads the same fixture format as `gorca debug graph-export` and `field-export`, builds the
multi-view encodings and the calibrated fused similarity graph in a short-lived process, and
writes deterministic, byte-equal `gorca.content.v1` JSONL: a header line with scope, revision,
epoch, truncation flag, view/encoder/fusion/similarity/enrichment parameters, calibrated
`tau_q16`/`kmax` per space and node/edge counts; node lines with role, depth, redacted flag,
view mask, field status and class, and inferred mask; edge lines with `graph: "similarity"`,
from/to, `cos_q16`, per-mille weight and the shared `views_mask`. `--include-eval` appends a
text-free `metrics` object with IR metrics for labelled fixtures only. The export has no timestamps and never
contains text, names, keys or vectors; `--out` is created with mode 0600, an existing file is
forced to 0600, and a symlink target is refused. It is fixture-only like
the other debug exports: without `--fixture` it fails closed and names the flag (no live-scope
source is attached yet).

`gorca-content` also exposes pure structured `explain` diagnostics (view masks, normalised
weights, calibrated parameters, mask-ceiling thresholds, lazy kNN top-k neighbours,
enrichment provenance and Related v2 rank traces), the `channels.v1` diagnostic crosswalk
between views and output channels, and offline evaluation helpers (IR metrics, `L_mask`,
`L_cls`, `L_con`, combined loss, label-leak diagnostic, cross-modal F1, recovery cosine) for
tests and tooling; there is no user-facing explain command and nothing here is spoken.

## Known limitations

- **Lexical hashed vectors.** All four views are deterministic hashed n-grams keyed per session.
  They capture surface spelling/structure, not meaning, synonyms or cross-language semantics.
  The 0.6.0 corpus numbers still apply (hashed MRR@10 0.9477 / P@5 0.6267 vs lexical
  0.8684/0.5533; ru P@5 0.5733 below the 0.60 target), so fused/enriched gains on real content
  can be modest. No semantic improvement is promised without a learned sidecar.
- **Synthetic calibration for non-text spaces.** Text keeps the 60-block calibrated threshold,
  but Struct/Layout/Code/Fusion at `0.90` were selected on synthetic/small fixtures (the
  structure/layout/code token spaces have a high cross-cluster baseline, so the calibration
  grid was extended to 0.95). These are calibrated heuristics, not user-validated defaults;
  changing a threshold bumps `similarity.v2` with new goldens. `kmax = 16` and enrichment beta
  are provisional/calibrated values.
- **0.7.0 evidence is partial on CB-7.** The latest complete gate run
  (`gates-20261223T100330Z-u3BRYc`) is PARTIAL: CB-1..CB-6 and CB-8..CB-10 pass on the fixtures
  (including the multimodal quality corpus and ablations), while **CB-7 is partial** — store
  cap/partial, flag-off zero, runtime index bytes and direct semantic-alt overlay bytes
  (168 B / 1 entry of 16 MiB) pass, but an allocation profiler for flag-off zero allocations and
  a snapshot-level soak over repeated content rebuilds remain unmeasured (flag-off is verified
  behaviourally); CB-6 key→speech A/B is the 0.6 Reader test with background Related v1 builds
  (Δp99 0.027 ms; an independent v2-content-worker key→speech A/B is not measured); CB-8 full
  GTK3/GTK4 daemon transcripts are partial. See the
  [content-backend checklist](../plan/checklists/content-backend.md) for the disclosed
  conditions and evidence paths.
- **R-8 / RSS.** As for Related v1, the 96 MiB store cap is logical accounting; the 0.6.0
  baseline measured ~124.3–124.5 MiB RSS/VmHWM at the logical cap (glibc retention after drop),
  and the four-view content store adds per-view payload, so physical RSS is higher than the
  logical cap. The 50 000-node snapshot cap bounds live scopes; the 16 MiB content overlay is
  logical too. On the synthetic gate fixture RSS/VmHWM measured 48,504 KiB; the direct
  semantic-alt overlay measured 168 B / 1 entry within the 16 MiB budget, while a
  snapshot-level soak over repeated rebuilds remains unmeasured and is never conflated with
  logical bytes.
- **No runtime content graph or fused index.** Runtime uses lazy per-query kNN with no
  scope-wide content graph and no stored fused vectors; full all-pairs graph construction
  (approximately 25.6 GFLOP and ~200 MB of pair scores at 10k/D=256; ~640 GFLOP and ~5 GB at
  50k) is fixture/offline only. Builds still have the 800 ms production deadline: cold 2k is
  expected within target, 30k–50k scopes can time out and answer "related unavailable" instead
  of a partial list. Content queries have a 50 ms deadline (target ≤30 ms p99) and the semantic
  alternative a 250 ms deadline (target ≤50 ms p99 warm).
- **Coverage of views.** Layout is a coarse role/geometry profile, not a spatial map (position
  `x,y` is deliberately not encoded); Code covers only `Code`/`Math` roles; Ocr is reserved and
  no OCR/pixel capture exists; Struct is navigation/orientation information, not content.
- **Later slices (0.8–0.9).** Grouped Related (structural sections / Louvain) and extractive
  gist (`browse.gist`, `gist.v1` MMR) landed in 0.9.0, as did `gorca.weights.v2` packs
  (`learned.v2`/`similarity.v4`; attention `W`/`a` are identity/zero in the 0.9 candidate and
  attention training is deferred) and the content/experience `Mode::Map` (see
  [adaptive-layers.md](adaptive-layers.md)). Still deferred: 2-hop content similarity in the
  runtime (`max_content_hops > 1` is rejected; the two-hop helper is offline-only), abstractive
  summaries, a local model sidecar with explicit user-invoked model fetch, OCR/visual/
  description views via facts, and trained text encoders. No network code is added.
- **Kill-switch.** Set the `[experimental]` keys to `false` to turn the layers off; safe mode
  forces them off. A blind-user study with a pre-registered protocol remains planned; thesis
  effect sizes are not gorca targets.

## Where the code lives

The pure content math (views, fusion, `similarity.v2`, enrichment, Related v2 ranking, semantic
alternative helper, evaluation, export, explain) is in `crates/gorca-content`; Layout/Code/Ocr
views and the multi-view pipeline are in `crates/gorca-features/src/views.rs` (encoders in
`encoder.rs`); the core worker integration, Related v2 index/query, semantic alternative and
commands are in `crates/gorca-core/src/representation/{related,semantic_alt,mod,commands}.rs`
and `crates/gorca-core/src/chooser/sources/related.rs`; schema 11 keys, migration, config check
and safe mode are in `crates/gorca-config`; the offline export is
`crates/gorca-daemon/src/content_export.rs`; the Python reference is
`tools/research/representation/backend_reference.py` with goldens in `content_vectors.json`.
