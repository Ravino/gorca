# Reviewer Block 8 — M15 S-7..S-10 (`d013332b`) and M23-0 fact runtime (`5f8ceb23`)

Date: 2026-12-21 (report path per plan; run 2026-12-19)
Scope: adversarial review of commit `d013332b` (find, elements list, virtual selection/clipboard,
daemon sink, S-10 harness) and commit `5f8ceb23` (M23-0 fact runtime). No code was modified; no
commit; no live session or live bus was touched. Root disk had ~4.3 GB free, so only a small
temporary target under `/tmp` was used for `gorca-fact-api` tests and a temporary probe; both were
removed afterwards.

## Verdict

**BLOCK** on `d013332b`: find in a web document cannot work in the production runtime (MF-1),
secret content leaks past the 64-ancestor depth cap across every CH4 sink (MF-2), the X-11 line
filter loses prompt context at secret nodes and selection boundaries (MF-3), the elements list
rescans all keys synchronously on the Reader (MF-4), the review find index builds synchronously on
the Reader (MF-5), and the committed acceptance evidence does not exercise find results (MF-10).

**M23-0 (`5f8ceb23`) is not ready to wire into core/daemon**: reattach during the Detach grace is a
no-op (MF-6), event ordering is nondeterministic despite the module's deterministic contract (MF-7),
sequence-collision detection uses a craftable non-keyed 64-bit FNV (MF-8), and `GrantPolicy` passes
caller-controlled limits/groups through without validation (MF-9).

Must-fix: **10** (6 M15/acceptance, 4 M23-0). Should-fix: **11**. Nit: **5**.

Suggestions for the release-cancel and depth bugs are small; the main rework is elements filtering
and review-index building on the worker, plus the M23-0 attach/ordering/grant fixes.

---

## Must-fix

### MF-1 — Any key **release** cancels a pending find; production web-doc find never returns
Severity: **Critical (blocking)**

- `crates/gorca-core/src/commands/keys.rs:20` — `on_key` calls `self.find_cancel_pending()`
  unconditionally, before checking `intent.event.pressed` or `PressKind`.
- `crates/gorca-core/src/find/flow.rs:71-76` — `find_cancel_pending` clears `pending` and bumps
  the generation atomic.
- `crates/gorca-core/src/find/flow.rs:212-240` — cold document index (with a listener) submits a
  `FindJob` and stores `pending`; `flow.rs:532-542` drops the answer if the generation changed.
- `crates/gorca-core/src/runtime.rs:1250-1252` — production always installs `ChannelFindListener`.
- Input path: `crates/gorca-input-api/src/lane.rs:252-255, 597-605` emits a `KeyIntent` with
  `kind: Release` for every release; `crates/gorca-daemon/src/input.rs:96` forwards every intent
  to the Reader without filtering releases.

Failure scenario (production): user opens find (`gorca+Ctrl+F`), types a query, presses Enter.
The Enter press runs `submit_prompt` → `find_start` → cold document job pending. 3–50 ms later
the Enter **release** reaches `on_key`, calls `find_cancel_pending`, clears `pending` and bumps the
generation. The worker finishes, `find_on_done` sees a stale generation, drops the result, and the
index is never cached. Every first find on any web document fails silently; the same happens for
review searches on cold `ReviewBuild` or >16 K models (worker/pool path). Only inline synchronous
searches (small cached docs/review models) survive because they complete before the release.

Why tests/S-10 missed it: `find/tests.rs` and `browse/tests.rs` inject only `pressed: true`
intents; the S-10 CH4 rig has no `FindListener` and therefore uses the synchronous cold path
(`flow.rs:243-266`); the committed e2e `EL.find` never types or presses Enter (see MF-10).

Fix: call `find_cancel_pending()` only for non-release events (e.g. `if intent.event.pressed`, or
skip `PressKind::Release`); add a regression test driving press **and release** `KeyIntent`s
through `Reader::handle` for a cold doc with `with_find_listener`. The release of the submitting
key must not cancel the request it just started.

### MF-2 — `speakable::secret` stops at 64 ancestors; documents allow depth 512 → secret subtree leaks to all CH4 sinks
Severity: **Critical (security, CH4 S-1/S-2/S-3)**

- `crates/gorca-core/src/speakable.rs:24-34` — walks at most 64 parents (`for _ in 0..64`), then
  returns `false`.
- `crates/gorca-core/src/doc_actor/translate.rs:60` and
  `crates/gorca-doc-source-api/src/limits.rs:7` — `MAX_DEPTH = 512`.
- Consumers of the helper:
  - `crates/gorca-core/src/find/doc.rs:44` (find index mask),
  - `crates/gorca-core/src/browse/copy.rs:244` (copy projection),
  - `crates/gorca-core/src/browse/present.rs:248` (`element_label`), and `element_detail` /
    `item_state` (`chooser/sources/elements.rs:330`),
  - `crates/gorca-core/src/speakable.rs:38-64` (`text_in`, used by speech and labels).

Failure scenario: a hostile page puts a secret-marked node (e.g. `role=password` or a secret
fused entry with a text child) inside 65+ wrapper elements. For a secret node at depth 70, its
text child at depth 71 runs `secret()` for 64 steps and stops at depth 8, never reaching the
secret ancestor → returns `false`. The canary is then merged into the find index (and searchable),
shown in the elements-list label/key/detail, copied by `CopyProjection`, and spoken by
`text_in`. CH4 requires 0 occurrences in every output.

Fix: walk to the root (`while let Some(n) = cur`, bounded only by document depth 512) or carry a
per-node secret-subtree flag computed once during build/preorder; add a regression test with the
secret field nested 70 levels deep across find, elements list, copy and speech.

### MF-3 — X-11 prompt context is lost across secret nodes and at selection start; prompt-following lines remain searchable/copyable
Severity: **High (security, CH4 X-11)**

- `crates/gorca-core/src/find/doc.rs:80-95` — `push_excluded` appends NULs for a secret node,
  including embedded `\n`, without flushing the current line. The surrounding visible text and
  the following visible line are merged into one `line` buffer before `flush_line`
  (`doc.rs:135-182`).
- `crates/gorca-core/src/browse/copy.rs:244-247` — secret nodes are skipped entirely (their
  breaks too); `copy.rs:299-313` runs `SecretLines` only over the final projected text of the
  selection, starting with fresh state (`SecretLines::default()`).

Failure scenario: page text `<label>Enter PIN: <input type=password></label><div>hunter2</div>`
(or any inline prompt immediately followed by a secret field and then a visible line). In
`find/doc.rs` the line buffer becomes `"Enter PIN: \0\0\0…"`; `flush_line` replaces NUL with `x`,
so `SecretLines::is_secret("Enter PIN: xxxx")` fails (`is_secret_prompt` requires a trailing
colon/question mark) and `prompt_following` is never armed. The next line `"hunter2"` stays in the
folded search index. In copy projection the secret field is dropped and the visible text becomes
`"Enter PIN: hunter2"` on one line, which also does not match `is_secret_prompt` or the
assignment rules, so `hunter2` is copied. Separately, a selection starting on the line **after** a
password prompt loses the prompt state entirely because `SecretLines` starts fresh at `lo`.

Fix: (a) in `DocBuilder`, flush/detect prompt state on visible text before excluded sentinels and
flush at embedded newlines; when classifying a line, test the visible prefix before sentinel runs
as well; (b) in `CopyProjection`, seed `SecretLines` from preceding document lines (or reuse a
per-document secret mask), and do not merge text across a skipped secret node without preserving
line context. Add the inline-prompt case and a "selection starts after prompt" case to the CH4
canary tests.

### MF-4 — Elements source rescans every cached key synchronously on the Reader under `DocRead::with`
Severity: **High (latency/W4/CH1 and ADR-0034 §2.3/§2.4 O(log n + page) violation)**

- `crates/gorca-core/src/chooser/sources/elements.rs:467-479` — `cached_or_build_keys` builds
  all keys synchronously when missing.
- `elements.rs:676-691` — `count()` with a filter and `total > COLD_FILTER_ITEMS` takes cached
  keys and calls `match_keys(&keys.keys, …)` over the whole category while holding
  `shared.read.with`; for `total <= COLD_FILTER_ITEMS` it also builds keys and scans synchronously.
- `elements.rs:712-738` — `page()` returns `Pending` only when the key cache is missing; once
  cached, **every** filtered page/filter keystroke runs `match_keys` over all keys inside
  `shared.read.with` on the Reader. `ChooserEngine::filter_changed`/`next_nonempty` call `count()`
  on the Reader as well (`chooser/engine.rs:567-616`).

Failure scenario: a document with 10k–100k links/form fields and long labels. The first filter
builds keys on the worker, but the next keystroke (or page-turn) scans the full key vector on the
Reader while holding the document read lock: O(total × key length), tens to hundreds of ms,
blocking mirror writes and violating W4/CH1. Memory also grows with all labels/details retained in
`CatKeys`; `key_of_node` computes `element_label` twice (`elements.rs:319-325` plus
`present.rs:287`). The committed W4 test measures only unfiltered opening.

Fix: keep filtered order/page derivation in the background worker or maintain a compact index
(prefix-sorted/trie or cached filtered order per generation), and have `count()`/`page()` on the
Reader only serve a ready result (or the provisional inline page as the engine already supports).
Never call `build_keys_cancellable` or scan the full key list inside `DocRead::with` on the
Reader; add a filtered-page latency test at 10k items.

### MF-5 — Review find builds its index (and flat offsets) synchronously on the Reader
Severity: **High (latency CH1 / Reader responsiveness)**

- `crates/gorca-core/src/find/flow.rs:364-392` — `find_run_review` calls `build_review_index`
  inline on the Reader before checking `index.inline_window()`/pool; the pool path is used only
  for the search, not the build.
- `crates/gorca-core/src/find/review.rs:36-109` — `build_review_index` folds every line, allocates
  `FoldedText`/maps and runs `SecretLines` over the whole model.
- `crates/gorca-core/src/find/review.rs:98-117` — `review_flat_at` recomputes the line base by
  iterating all earlier lines (`model.lines.iter().take(line_idx)`), called on prompt submit
  (`flow.rs:296-301`) and validation (`flow.rs:657-660`).

Failure scenario: find in a large review/geometry/terminal model (e.g. 8k lines, ~500k scalars) on
a key press blocks the Reader for the full build + fold (potentially tens–hundreds of ms) before
speech, and every origin/validation walks O(lines) on the Reader. Only the subsequent search of
>16 K folded scalars goes to the pool. Report S-7's W5 latency covers inline ≤16 K only.

Fix: build the review index on the worker with generation cancellation (cold build returns the
index like a doc cold build, or cache after build), and cache line prefix lengths (binary search) or
derive flat offsets incrementally for `review_flat_at`/origin validation. Add a large-review
latency test.

### MF-6 — M23-0 `attach` is a no-op when the attachment already exists, so reattach inside the 30 s Detach grace never reactivates the scope
Severity: **High (M23-0 contract, ADR-0024 §2.6 state table)**

- `crates/gorca-fact-api/src/runtime.rs:558-560` — if `attachments` already contains
  `(source, scope)`, `attach` returns `Ok(())` without sending `Hello` or reopening the port.
- `crates/gorca-fact-api/src/runtime.rs:642-647` — `transport_closed` only marks the scope
  `Detached`; the attachment (and closed port) remains until the 30 s `DetachExpired` purge
  (`remove_attachment`, `runtime.rs:1468-1489`).
- `crates/gorca-fact-api/tests/runtime.rs:654-706` — the only reattach test reattaches **after**
  the purge, when the attachment was removed.

Measured probe (temporary crate against this workspace; removed afterwards):
```
after close: state=Some(Detached { purged: false }) open=false
reattach in grace: state=Some(Detached { purged: false }) open=false events=[]
```
Failure scenario: transport reconnects inside the 30 s grace and calls `attach(source, scope,
grant, now)`; the scope stays `Detached`, port stays closed, offers are rejected `PortClosed`,
and no `Unmask`/epoch event is emitted. It only recovers after the purge (or caller calls
`apply_event(Hello)` directly, which `attach`'s contract says it does).

Fix: when an attachment exists, validate/reconfigure the grant as needed and apply
`SourceEvent::Hello` (or return an explicit `AlreadyAttached` error plus a documented
`reattach`/`Hello` path); emit `Unmask` and reopen the port. Add a test reattaching during the
grace.

### MF-7 — M23-0 runtime event order and scope attribution depend on randomized `FastMap` iteration
Severity: **High (M23-0 deterministic contract / order independence)**

- `crates/gorca-fact-api/src/runtime.rs:1278-1294` — `before` is collected by iterating
  `self.attachments.keys()` (`FastMap`, per-process random seed).
- `crates/gorca-fact-api/src/state.rs:551-569` — wide quarantine collects `others` by iterating
  `self.states.keys()` (`FastMap`), appending effects in random order.
- `crates/gorca-fact-api/src/runtime.rs:1835-1846` — `sync_all_port_signals` iterates
  `self.ports` (`FastMap`) and appends per-port events in that order.
- `crates/gorca-fact-api/src/runtime.rs:1179-1188` — `health()` picks the source tier from the
  first attachment found in a `FastMap` scan (attachments may hold different grants because
  `attach` only checks class).
- `crates/gorca-fact-api/src/hash.rs:1-9` says the hasher is "never use for observable ordering";
  `runtime.rs:5-8` states "The runtime is deterministic".

Measured probe (5 runs, same input): run 1 produced
`["EMask@30","N@30","EMask@31","N@31","EMask@33","N@33","EMask@32"]` (33 before 32); runs 2–5
produced 32 before 33. `Notice` events are deduplicated by `(SourceId, Notice)` in
`runtime.rs:1297-1305`, so a single wide-quarantine notice picks whichever scope happens to be
visited first.

Failure scenario: a wide quarantine or multi-port tick emits `Epoch`/`Notice` events in a
process-dependent order and attributes the notice to an arbitrary peer scope; integration tests
and writers comparing event vectors or persisting order see flakes. `health()` can report a
different tier for the same source across runs when attachments differ.

Fix: collect and sort peer attachments/states/ports by `(SourceId, Scope)`; choose the notice
scope deterministically (e.g. minimum scope) and dedupe on it; sort `before`; make `health` derive
tier from the registered/verified source descriptor or the minimum grant, and reject inconsistent
grants in `attach`. Add a wide-quarantine event-order test.

### MF-8 — M23-0 sequence-collision detection uses an unkeyed FNV-1a 64-bit fingerprint; collisions can suppress a `SeqCollision` violation
Severity: **High (M23-0 protocol/strike bypass)**

- `crates/gorca-fact-api/src/runtime.rs:349-367` — `Fnv` constant and `value_fp(fact)` hash
  value/basis/conf/ttl with fixed-seed FNV-1a.
- `crates/gorca-fact-api/src/runtime.rs:1633-1639` — equal `seq` and equal `value_fp` is treated
  as `Duplicate`; only a different fingerprint becomes `Collision` → `Violation` strike
  (`runtime.rs:1672-1683`).
- `crates/gorca-fact-api/src/hash.rs` — randomized hasher is used only for internal maps.

Failure scenario: a malicious source sends two different facts with the same `(subject, group,
seq)` whose `value_fp` collides (FNV-1a is invertible; an attacker can append collision bytes to
a `Name` string). The second is classified as `Duplicate` rather than `SeqCollision`/`Violation`,
so it never receives strikes/quarantine and the "one seq, one value" invariant is silently
violated (the writer's SideTable keeps the old max-seq value). 64-bit birthday collisions among
honest sources are unlikely; this matters for adversarial sources that the state machine exists
to contain.

Fix: compare the full value/basis/conf/ttl (store a compact canonical representation or the small
fact fields in `RegMeta`) or use a keyed 128-bit hash with a per-runtime random key; add a test
using two different values that share a fingerprint. The randomized internal `FastHasher` is
acceptable for private tables, but not for this protocol-visible decision.

### MF-9 — `GrantPolicy` passes caller-controlled grants through unvalidated; plugin bridge ignores manifest group/class restrictions and admits primary-only groups
Severity: **High (M23-0 trust boundary, ADR-0024 §2.6/§2.10, TP-5)**

- `crates/gorca-fact-api/src/policy.rs:102-135` — after class/tier/safe-mode checks, `grant()`
  copies `request.semantic_groups`, `evidence_groups`, `min_bind`, `conf_floor`, `rate`,
  `max_registers`, `synthetic`, `privacy` verbatim; there is no tier cap or primary-only filter.
- `crates/gorca-fact-api/src/grant.rs:193-204` (`class_allows`) allows any Semantic group for
  Secondary/Inferred; `admit.rs:380-393` does not check `is_primary_only` either.
- `crates/gorca-plugin-host/src/fact_grant.rs:32-38` always builds `GrantRequest::default()`
  (all non-primary semantic groups, all evidence, 4096 registers) and ignores any manifest
  `contribute-facts { groups, class }` request; `Perms::CONTRIBUTE_FACTS` is a single bit
  (`crates/gorca-plugin-host/src/trust.rs:44,90`).
- `crates/gorca-fact-api/src/runtime.rs:555-557` — `attach` checks only `grant.class`, not that
  the grant tier/limits match the verified source identity.

Measured probe:
```
grant: tier=T3Untrusted max_regs=4294967295 port_cap=1073741823 rate_cap=4294967295 restricted=true primary_only_granted=6
```
Failure scenario: a T3 request (future manifest/settings wiring, or any caller of public
`GrantPolicy::grant`) with `max_registers = u32::MAX`, `rate = TokenBucket::new(u32::MAX,
u32::MAX)`, `allow_restricted = true`, and primary-only semantic groups receives all of them;
TP-5 boundedness and the rare-text primary-only rule are bypassed. Today the plugin bridge only
uses defaults, so every add-on with `contribute-facts` gets all non-primary semantic/evidence
groups and 4096 registers, more than its manifest asks for; a caller mistake in `attach` can
also supply a T2 grant for an untrusted source.

Fix: make `GrantPolicy` validate/clamp every field from a tier/class ceiling (rate, registers,
port cap, parked, groups including primary-only exclusion, min bind/floor, privacy, synthetic);
parse and pass manifest `{groups, class}`; in `attach`, verify the grant tier matches the
verified identity/tier and reject mismatches. Add unit tests for oversized T3 requests and a
manifest requesting a subset.

### MF-10 — Committed e2e/acceptance evidence does not exercise find results; several harness changes are uncommitted and stale XFAILs remain
Severity: **High (acceptance honesty; commit message claims "complete M15 find acceptance")**

Committed `d013332b` state:
- `crates/gorca-bench/src/e2e/m8_steps.rs:604` — `EL.open` still `.xf("browse.elements_list is
  Planned(M7): not implemented on main")` although S-8 landed `browse.elements_list`.
- `m8_steps.rs:605-607` — committed `EL.find` only opens the prompt and presses Escape; it never
  types a query or presses Enter, so no find result is verified. `:586` `RD.copy.say` still has a
  stale XFAIL reason ("system clipboard read (gorca+C) is not implemented") after S-9a/S-9b.
- `crates/gorca-bench/src/e2e/web.rs:831-833` (commit) — `Web::press` uses `key_ex(..., unichar =
  0)`, so printable keys never classify as `KeyClass::Entry` in the prompt; S-10 itself reports
  typing blocked. The typing fix (`key_text`/`press_unichar`) exists only as an **uncommitted**
  working-tree change, together with `EL.open`/`EL.type`/`EL.find.go`/`RD.copy.say` edits.
- `tests/chooser/s10_find_ch4.rs` is appended only inside the snapshot by `run_s10.sh`; it is not
  compiled by the normal gate. The additional S-10 harness files (`s10_m15_gates.rs`,
  `s10_private_shell.sh`, `s10_shell_rig.rs`, `s10_shell_watch.py`) are untracked.
- Working-tree `EL.find.go` (presses Enter) would fail against the committed runtime because of
  MF-1 once releases are delivered; it could not have passed the real e2e flow.

S-10's own report already lists CH4/CH5/SM-3..SM-7/W6/full P0/P1 M8 as blocked or unrun. The
S-10 measured `EL.find` 3/3 is only prompt-open + Escape (and a no-op Enter from an empty query
if the working-tree steps are used), not a successful find result.

Fix: commit the typing fix; remove stale XFAILs only after running the rows against fixed code
(MF-1 first); add a query/Enter/result assertion for Firefox and Chromium; make the CH4 canary
sweep part of a normal gate/test (not only the snapshot overlay); rerun and record all M15 gate
rows, preserving failures.

---

## Should-fix

### SF-1 — M23-0 expired registers are never reclaimed; a long-lived scope eventually hits `RegisterCap` forever
`crates/gorca-fact-api/src/runtime.rs:961-980` marks `expires_sent = true` and emits `Expired` but
never removes the `RegMeta`; `admit.rs:424-428` counts expired tombstones against
`max_registers`. Measured probe with `max_registers = 1`, TTL 1000:
```
first offer: Accepted ... health regs=1
tick expiry: expired=1 events=1 ... state=Active
new subject after expiry: offer=Accepted ... state=Throttled ... health regs=1 metrics=[(RegisterCap, 1)]
```
A dynamic page (Inferred facts, 5 min TTL, new node ids) fills the cap with expired registers;
subsequent new subjects are rejected `RegisterCap` → `RateExceeded` → `Throttled`, even though no
live facts remain, until the scope is forgotten. If tombstones must stay to reject late seqs,
define bounded retention/eviction (e.g. per-register expiry epoch, reclaim after quiet window, or
cap tombstones separately) and document the cap semantics; add a test that expired registers do
not permanently block new subjects.

### SF-2 — M23-0 `next_pending` can starve other sources/scopes and scans all ports/scopes per batch
`crates/gorca-fact-api/src/runtime.rs:1769-1804`: when the writer queue is empty it selects the
lowest `(SourceId, Scope)` with pending work every time. A continuously refilling low-slot source
sharing the same `WriterKey` always wins; the M-15 isolation test uses separate writer keys.
`FactPort::first_pending_scope` (`port.rs:372-381`) scans all scopes under the port lock for each
port; with many scopes per writer this is O(scopes) per batch. Fix with round-robin/FIFO fairness
across scopes/ports and a maintained pending-scope queue; add a shared-writer isolation test.

### SF-3 — `apply_book_event` touches every peer attachment on every event
`crates/gorca-fact-api/src/runtime.rs:1278-1375` builds `before` over all attachments of the same
peer and loops them for every event (including ordinary violations/quiet/rate events), calling
`port.open`/`close`, `drop_queued`, `clear_parked`, cancel-token cancellation and timer state for
non-target scopes. Idempotent today, but O(peer scopes) per event on the admission path and
fragile if non-target state ever holds live work. Compute only the target scope for non-wide
events; for wide events iterate a sorted affected set (also fixes MF-7).

### SF-4 — `RuntimeConfig::slice_micros` is not clamped to `MAX_SLICE_MICROS`; `pump_round` can run 4096 slices
`crates/gorca-fact-api/src/runtime.rs:741-744` caps by `self.cfg.slice_micros.max(1)` rather than
`MAX_SLICE_MICROS`; `runtime.rs:789-813` allows up to 4096 slices (`interactive_busy` is caller
supplied). A config/public field mistake or a caller passing `false` can hold the writer for
~200 ms, contrary to the "always ≤ 50 µs" contract. Clamp to `MAX_SLICE_MICROS` (or validate
config) and bound `pump_round` total wall time as well as slice count.

### SF-5 — Find document index cache is unbounded
`crates/gorca-core/src/find/mod.rs:553` holds `HashMap<DocId, (u64, Arc<FindIndex>)>` with no
size/LRU cap; `find/flow.rs:248`/`530-572` stores up to `MAX_INDEX_SCALARS` (8 M scalars, tens of
MB per index) per doc; invalidation only on `Changed`/`Gone` (`browse/commands.rs:2325-2327`).
Many tabs/pages searched in one session can retain hundreds of MB. Cap cached indexes (total
scalars or a small LRU; invalidate on mode exit/doc close), keeping review's single slot.

### SF-6 — Clipboard owner watch renewal has a blind window (up to 5 s) and no overlap
`crates/gorca-daemon/src/clipboard.rs:37, 85-125`: every `WATCH_RENEW = 5 s` the loop drops the
old subscription and installs a new one (up to `WATCH_DEADLINE = 2 s`); helper disable/re-enable
(new unique owner) or a change during resubscription is missed, and a Native-mode Ctrl+C inside
that window never gets the "copied" announcement. The comment/report acknowledge best-effort
owner-change, but the gap is avoidable: keep the old subscription active while installing the new
(overlap) or watch `NameOwnerChanged` for the helper/Shell names and re-subscribe on change.
No privacy/correctness impact beyond a missed announcement.

### SF-7 — Find backward search with `skip_origin = false` returns the wrong match
`crates/gorca-core/src/find/mod.rs:281-303`: for `Backward`, a match at `origin` updates
`last_after`, and later matches > origin overwrite it; `last_before` only collects strictly
before origin. From origin 0 with matches at 0 and 9 and `skip_origin = false`, it returns the
match at 9 (`wrapped = true`) instead of origin; with a match before origin it returns the
previous one. Current callers only use `skip_origin = false` with Forward/prompt submit or
synthetic origin `u32::MAX`, so it is latent, but `search_folded` is public and the contract
says `skip_origin` only excludes the exact origin. Prefer an explicit origin-match candidate
before `last_before`/`last_after` and add backward tests with `skip_origin = false`.

### SF-8 — `ChannelFindListener` silently drops results when the channel is full
`crates/gorca-core/src/find/sources.rs:159-162`: `let _ = self.tx.try_send(msg);` drops the
`FindDone`, leaving `FindState.pending` set until another key cancels it (after MF-1, user sees no
answer and no retry). Use a bounded `send` with a timeout/log, or have the listener send an
explicit cancelled/overloaded answer so the pending state clears and a counter increments.

### SF-9 — Chooser secondary activation on a vanished item is silent
`crates/gorca-core/src/chooser/engine.rs:421-434`: `actions()` is called before `validate()`. For
an Elements/Link item that vanished while the chooser is open, `actions` returns only `Move`, so
`actions.get(1)?` returns `None` and `activate(secondary = true)` returns silence instead of
`ChooserEvent::ItemUnavailable`. Validate before selecting the action (or make `actions` always
include a placeholder), and test Shift+Enter on a detached node.

### SF-10 — Native-copy detection only recognizes Latin/Cyrillic `C` keysyms
`crates/gorca-core/src/clipboard.rs:468` checks `0x63 | 0x43 | 0x6d3 | 0x6f3`; on keyboard
layouts where Ctrl+C produces another keysym (e.g. Greek `χ`), an unswallowed native copy is not
recorded and the owner-change announcement is skipped (the browser copy still happens). Use the
physical keycode/chord resolution or the command keymap's `browse.copy` chord for the active
layout; add a layout test if practical. Low impact (announcement only).

### SF-11 — Clipboard read errors are collapsed to "not available" for every failure class
`crates/gorca-core/src/clipboard.rs:578-580` maps every `Read` `Err(_)` to
`say_clipboard_unavailable`, including `Timeout`, `Busy`, `RateLimited`, `Failed`, `TooLarge`
(write path distinguishes unavailable via `is_unavailable`). This loses the clean-failure
distinction ADR-0034 §2.6/CH5 expects (e.g. an over-4 MiB read or a timeout). Map unavailable
variants to "not available" and transient/failed ones to a failed-read message (still no
content); add tests for `Failed`/`Timeout` read answers.

---

## Nits

1. **Gated grabs are merged across Focus and Browse per gate** — `config_task.rs:207-236` loops
   `[Focus, Browse]` into one `GatedGrabs` per gate, and `Mode::grab_set` adds all open-gate
   chords regardless of mode (`mode.rs:210-216, 290-297`). Standard presets are safe and tested,
   but a custom keymap binding a gated command in the other mode can over-grab in a mode where
   that gate is open. Consider keeping `HatchGrabs`-style per-mode gated entries or filtering by
   mode when merging.
2. **`key_of_node` computes `element_label` twice per node** (`chooser/sources/elements.rs:319-325`
   plus `browse/present.rs:287`), and `table_dims` rescans every table subtree per label/detail
   (`present.rs:341-378`). Minor CPU on cold key builds.
3. **Elements worker panic path drops the queued job** — `elements.rs:548-553` resets `running`
   on panic but leaves `queued`/pending engine request stuck until the next key; clear/reply an
   error and reset `queued`.
4. **`review_flat_at` clamps zone offset with `zlen.saturating_sub(1)`** (`find/review.rs:109-113,
   127-129`), so an offset at the end of an empty zone maps to 0; fine for current models but
   document/validate empty zones.
5. **ADR-0034 status line still says S-7 in progress/S-8..10 not started** (docs-only, ignored
   per brief; update when the work is actually accepted).

---

## Contract / scope checks (requested cautions)

- **No WIT changes** in `d013332b` or `5f8ceb23` (`git diff ... -- '*.wit'` empty). The plugin-host
  Cargo dependency addition and `fact_grant.rs` are host-side only.
- **PresIr FieldKinds unchanged**: `gorca-present-ir` was not touched; the elements list test at
  `crates/gorca-core/src/chooser/sources/elements.rs:1440+` asserts only existing list kinds.
- **Model changes are additive `Hash` derives** (`Fact`, `PropValue`, `EvidenceValue`, `Basis`,
  `Confidence`, `Subject`, `AnchorKey`, `Rect`, `Live`, `Politeness`); no field/semantic change.
  FUSE/fact-api compatibility tests pass.
- **No new non-test `unwrap`/`expect`/`panic` found** in the new production paths (the matches in
  `clipboard.rs`, `find`, `elements`, daemon `clipboard.rs` are under `#[cfg(test)]` or test
  helpers). Mutex poisoning is handled (`lock` helpers). All new async clipboard/fact operations
  carry deadlines; DBus method calls use the deadlines passed from the core. No blocking IPC
  without a deadline found in the new code.
- **Uncommitted working-tree changes exist** in `crates/gorca-bench/src/e2e/{apps,web,m8_steps}.rs`
  and untracked `tests/chooser/s10_{m15_gates.rs,private_shell.sh,shell_rig.rs,shell_watch.py}`
  plus a modified `s10_inside.sh`; these are not part of `d013332b` and were not treated as
  committed code (see MF-10). `git status` also shows expected agent/settings changes, ignored.

## Verification performed and cross-check of reports

- `cargo test -p gorca-fact-api --offline --lib --tests` in a temporary `/tmp` target (debug info
  off, `CARGO_BUILD_JOBS=6`): **47 lib + 4 fuse_runtime + 17 runtime = 68 passed, 0 failed**.
- Temporary public-API probe built against the same target (removed afterwards): measured
  reattach-in-grace behavior, TTL-expired register blocking, `GrantPolicy` oversized/primary-only
  grant acceptance, and wide-quarantine event order across 5 processes (MF-6..MF-9 above).
- No `gorca-core`/`gorca-daemon` full or targeted test run was performed: root disk was at
  96 % (~4.3 GB free) and the brief requested avoiding full rebuilds; those findings were
  established by exact call-chain inspection and cross-checked against the committed tests.
  Therefore S-9a/S-9b/S-10 test counts and timings (p99 23.1 ms W6, 84 µs W4, 1486 core tests,
  EL.find 3/3) are recorded as reported, not independently rerun.
- Cross-check: S-7/S-8/S-9a/S-9b/S-10 reports agree on what was implemented and their own
  blocked rows; S-10 explicitly says typing was blocked and EL.find only opened the prompt, which
  matches MF-10. The commits' "complete M15 find acceptance" message is not supported.
- M23-0 report's benches (M-14 slice p99 49 µs, M-15 flood, M-16 revoke p50 14.3 µs) and its
  "not wired into core/daemon" note are consistent with the code; the must/should findings above
  are in the runtime contract itself and should be fixed before M23 integration.
