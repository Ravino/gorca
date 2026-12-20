# Review: ADR-0030 slices LP-a and LP-b (list and set positions)

Date: 2026-10-28. Reviewer: reviewer (r1). Branch `worktree-agent-a4ff4f010b217452d`, tip `ab287ad2`,
base main `27e2fd58`. Implementer report: `docs/reports/2026-10-27-adr-0030-lp-a-b.md`.
Probes: `docs/reports/2026-10-27-adr-0030-lp-a-b-review-probes.patch` (apply with `git apply`; 4 probes
fail on the branch, 1 coverage probe passes). M-2 rerun data: `bench/results/lp-m2-ab-review-2026-10-28.txt`.

**Verdict: MERGE AFTER FIXES.** The treap index (design A) is correct and well tested; M-2 holds.
The resolver glue has one functional gap that the ADR's own text forbids (R-1: web tabs, menus, tree
items and radios lose their declared positions, and where-am-I regresses for them) and three
coherence bugs where one list gives two different numberings (R-2..R-4).

## Gates (rerun by the reviewer at `ab287ad2`)

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test -p gorca-doc --lib --tests` | 32 + 7 (`list_rank`) + 5 (`web_model`) pass |
| `cargo test -p gorca-present --lib --tests` | 94 + 19 pass (1 ignored) |
| `cargo test -p gorca-core --lib --tests` | 1127 + 7 + 7 pass (6 ignored) |
| `cargo test -p gorca-daemon --lib --tests` | 79 + 0 + 3 + 3 pass |
| `xtask deps` / `strings` / `legacy` | ok / ok (335 literals, 140 allowed) / ok |

Target `/var/tmp/gorca-review-target`, `CARGO_INCREMENTAL=0`, debug info off.

## Findings (ranked)

### R-1 (High) Web items outside the list family lose their declared position; where-am-I regresses

`crates/gorca-core/src/present/position.rs:170-176` (`Reader::position_of`): for any node the web join
knows, the function returns `WebIndex(d).item_pos(id)` and never reaches `sem.pos`. `web_item_answer`
starts with `d.list_rank(id)?`, which is `None` for every node whose cats are not `LIST_ITEM`
(`setrank.rs:163`). So a web `Tab`, `MenuItem*`, `TreeItem`, `Radio` or `Article` that Gecko or Chromium
declares as "2 of 4" gets no position at all.

- **Focus mode:** ADR-0030 §2.3: "The other families in the table keep declared values". On the branch,
  Tab in an ARIA tab list on Firefox says nothing; NVDA says "2 of 4".
- **Where-am-I regression:** main's `where_am_i_parts` said the index in the parent's child list for any
  container in the chain (web and native). The branch gates on `is_collection` and takes the position
  only from `position_of`, so web tab lists, menus and trees lose ", 2 of 4". Native toolbars, tables
  and rows lose it too (`family()` has no entry for them; this one is arguably intended by the ADR's
  §4 "stops counting non-items", but it is not stated and has no test).
- Probe `probe_r4_a_web_tab_keeps_its_declared_position` fails: `left: None, right: Some(OfTotal { at: 2, of: 4 })`.
- **Fix:** in the web branch, fall back to `resolve_position(declared, None)` when `item_pos` is `None`
  and the node carries `sem.pos` (precedence step 1 with no count; the declared-only path). Add a
  Reader-level test for a web tab and a web menu item, and a where-am-I test for a web tab list.

### R-2 (Medium) One patched member splits a declared list into two numberings

`present/position.rs:31-37,62-63` (`role_patched` per item): precedence step 1 in the ADR is per *list*
(`struct_patched(owner) == 0`). The accepted deviation replaces it with "this item or its owner is
role-patched". Siblings of the patched item keep their declared numbers, so a re-roled item 2 of a list
declared 9..10 of 12 makes the user hear "9 of 12", then "2 of 12". The branch's own test
`a_role_patch_makes_the_declared_position_stale_but_the_size_survives` asserts exactly this sequence.
Probe `probe_r1_...` fails: `Some(OfTotal { at: 9, of: 12 }) then Some(OfTotal { at: 2, of: 12 })`.
Plugin `hide` of members is also missed (a hidden member drops out of the count but the remaining
items keep declared positions with a gap: "1, 2, 5 of 5" with 3 visible).

- **Fix (cheap, keeps the accepted approximation's cost):** when an item is not patched, still
  look at the owner's first and last members (already fetched for the span check) and the neighbours:
  if any of them is role-patched, drop the declared position for this item too. That catches the
  common case at no extra descent. The exact fix is the ADR's `struct_patched` signed weight
  (+8 B/node); the coordinator deferred it to LP-c, which should be recorded as a known
  user-visible incoherence, not only as "not detected".

### R-3 (Medium) RL-1 is local, not per list: one list says two totals

`present/position.rs:44-57` checks the item against its neighbours and the two ends only; the ADR's RL-1
makes a failed check mark the *list* `decl_inconsistent`. Declared sizes `[9, 9, 4, 9, 9]` give totals
`[9, 5, 5, 5, 9]` (probe `probe_r2_...`): items 2–4 fall back to the count, items 1 and 5 keep the
declaration, and the list entry says "list with 9 items". Implementer deviation 5 calls this
"not cached", but it is a different rule, not a cache. Authors produce this (stale `aria-setsize` after
a partial re-render), engines rarely do.

- **Fix:** compute list consistency once per list per document revision (a small
  `HashMap<(DocId, list), (rev, bool)>` in the Reader, or a per-revision memo in `WebIndex`); with no
  memo, at least make the entry and every item use the same verdict by deriving it from the same
  fixed samples (first, second, last, and the item's neighbours all must pass for *any* item to use the
  declaration).

### R-4 (Low) Entry and items disagree for inconsistent position-only declarations

`present/position.rs:84-96` (`web_list_extent`): `windowed = first.is_some() && size.is_none()` ignores
`consistent`. Declared positions `5, 3` with no sizes: items fall back to the count ("1 of 2", "2 of 2")
while the entry says just "list". Probe `probe_r3_...` fails (`left: Some(2), right: None`).
**Fix:** `windowed = consistent && first.is_some() && size.is_none()`.

### R-5 (Low) Browse `always`: the outer item's position on a line that starts a nested list

`browse/present.rs:440-442`: the ancestor walk runs outermost first, so `pos_item` is the outermost
entered item. For `<li><ul><li>Sub</li>…` the line says "list with 2 items Sub 2 of 3", where the
count is the inner list's and the position the outer item's. Default is off (Q-3), so only `always`
users hear it. **Fix:** prefer the innermost entered item (overwrite instead of `is_none()` in the
ancestor loop, keep first-wins in the preorder loop).

### R-6 (Low) Native: list-family parents over 256 children get no computed position

`present/position.rs:195-218`: `list.len() > 256` returns `None` for every family, including
`List`/`Listbox`/`Tree`, where ADR §2.4 makes a `ChildList::Known` parent `Complete` and the 256 bound
applies only to patched non-list families. A GtkListBox with 300 rows and no declared `posinset` says
nothing. `TreeItem` siblings are also counted across levels (the ADR's family is "same level").
**Fix:** for item-only parents above the cap, use `shortcut_facts` (index in parent, child count);
filter `TreeItem` by `level`.

### R-7 (Low) Defence in depth: the resolver trusts `sem.pos` whatever its provenance

`declared_of` takes `e.sem.pos` without checking `prov.get(Group::SetPos)`. Today no plugin path writes
`SetPos` (the WIT host drops `Position`, `gorca-plugin-host/src/host.rs:650`), but
`gorca-fact-api::class_allows` admits any semantic group for Secondary/Inferred sources, so a granted
`setpos` would be spoken as declared. LP-c makes it `NotAdmitted`; until then a one-line provenance
check (`ObservedPrimary | User`) in `declared_of` enforces LP-1 locally.

### R-8 (Info) Presentation

- Focus speech is "Beta list item 2 of 3"; NVDA keeps `LISTITEM`, `MENUITEM` and `TREEVIEWITEM` silent
  on focus (`refs/nvda/source/controlTypes/role.py:538-551`), so NVDA says "Beta 2 of 3". The role word
  is pre-existing gorca behaviour, not this branch's, but with the position appended it now costs more.
- With an open-ended list the item says "Beta list item item 1003" (the role word, then
  `position-no-total`). The stutter comes from the ADR's message text; suggest the architect change the
  message to "number {at}" or `{at}` alone.
- The ADR presets ("Beginner", "Terse") do not exist in the repo yet; nothing to wire.
- `describe_from_fields` computes the position (up to 5 descents, about 1–4 µs at 100k nodes) for every
  browse line that enters an item even when `always` is off. Negligible against the 15 ms budget.

## Treap correctness (design A)

Checked all mutation paths by reading the code: `insert_spec` (`init_weights` before the treap build,
bump of the owner after the link), `detach_core` (owner found before unlink, exported = `wsum(mid)`),
`attach_core` (owner after link), `patch_slot` (`reweigh` on a kind change, including List→Item and
Other→List with the inside sum taken as `wincl(last_desc) - wincl(s)`, which nets nested lists to 0),
`op_sync` hoists and dissolves (compositions of detach/attach), `Reap` (detached only, no main-weight
effect), `ReorderChildren` (detach/attach of whole subtrees; list subtrees export 0). Root is a fixed
sentinel (`set_kind(root) = List` regardless of role; a role patch on the root cannot change it).
`list_kth` stays inside the list's range because a nested list's negative weight precedes its items, so
the prefix never reaches the target early.

- `validate()` checks every weight against a recount, the `wsum`/`wmax` summaries at every node, the
  document sum 0 and each detached piece's sum against its exported items. Comprehensive.
- The random suite (120 seeds × 70 ops) covers re-parenting (move, reattach of defunct subtrees), role
  flips of any node including lists themselves, hide toggles, wraps and dissolves, and checks `validate`
  plus an oracle after every step. Gap: it never patches a node *inside* a detached subtree (`SetProps`
  resolves detached ids). The coverage probe `probe_patches_inside_a_detached_subtree_keep_the_weights`
  (200 seeds, role and hide patches on a removed piece, then reattach) **passes**: no drift.
- Hidden list semantics: a hidden list (own `HIDDEN` flag) becomes `Other` and its visible items fall
  to the outer list (test `a_hidden_list_stops_owning_...`). The translator sets `HIDDEN` per node from
  the source's `visible`, and CSS visibility is inherited, so in practice the items are hidden too.
  Acceptable; worth a line in the ADR.

## M-2 (hot-path cost)

| | main `27e2fd58` | branch | change |
|---|---|---|---|
| batch apply p50, median of 5 interleaved runs | 302.7 µs | 318.6 µs | +5.2 % |
| batch apply p99, median of 5 | 406.5 µs | 424.8 µs | +4.5 % |
| replay + apply + publish p50, median of 5 | 703.9 µs | 733.7 µs | +4.2 % |
| callgrind Ir per `apply` call (load-independent) | 13,594 | 14,765 | +8.6 % |
| callgrind Ir per call in `pull` | | | +15.8 % |

Host load 18–21 throughout (`doc_mb --sizes 100000`, release binaries of both commits). The
implementer's +10.6 % p99 is noise: in my rerun the p99 delta is +4.5 % and the min..max ranges overlap
completely. The instruction count is the honest upper bound (+8.6 %, inside the 10 % budget). M-2 is a
throughput metric and holds. **No optimisation is required.** If one is wanted later: `pull` already
computes `mask`; when `mask` has no `LIST | LIST_ITEM` bit and the node's own `w == 0`, set
`wsum = wmax = 0` without reading the children's weight fields. Do not move to lazy weights: `list_kth`
and `list_rank` need fresh summaries on the key path, and a per-DocOp batch already bounds updates to
three nodes. The `TNode` grew from 48 to 56 B (still one cache line).

## Declared vs counted, the span check

The implementer's first/last check (`span_consistent`) is right and needed: the e2e run on Firefox
showed an engine that numbers wrapped items per wrapper ("3 of 3" then "4 of 4"), and without the ends
the answer depended on which item was asked first. It does not over-reject legitimate windows
(`1003..1004 of 30000` passes). It is still local (R-3).

## Probes

`docs/reports/2026-10-27-adr-0030-lp-a-b-review-probes.patch`:

| Probe | File | Branch result |
|---|---|---|
| `probe_r1_a_patched_sibling_must_not_split_one_list_into_two_numberings` | `gorca-core/src/present/position.rs` | FAIL (R-2) |
| `probe_r2_one_odd_size_in_the_middle_must_not_give_two_totals_in_one_list` | same | FAIL (R-3) |
| `probe_r3_list_entry_and_items_must_agree_on_whether_a_total_is_known` | same | FAIL (R-4) |
| `probe_r4_a_web_tab_keeps_its_declared_position` | same | FAIL (R-1) |
| `probe_patches_inside_a_detached_subtree_keep_the_weights` | `gorca-doc/tests/review_probe_detached.rs` | pass (coverage) |

Run: `cargo test -p gorca-core --lib present::position::tests::probe_r` and
`cargo test -p gorca-doc --test review_probe_detached`.

## Round 2 (40af809c, delta from ab287ad2)

Verdict: MERGE-WITH-FOLLOWUPS.

- Probes: the 4 `probe_r*` tests and the detached-subtree coverage probe pass. Each now passes through
  the single `ListVerdict` (entry and items share one total), not through a special case. R-1..R-7 are
  each addressed as the ADR requires (web other-family positions, one verdict per list, innermost
  browse item, native 256 cap, SetPos provenance).
- Cache staleness: none found. `WebDoc::revision` bumps on every successful `apply`, which is the
  only mutation path (SetProps role patches included). `DocId` is monotonic (`next_doc`) and `DocNodeId`
  carries a generation, so reuse cannot alias. The memo is capped at 64 entries with a clear-all,
  and verdict and revision are read from the same `&WebDoc`.
- F-1 (Low): measured `list_verdict` on 100k items, release, loaded host: 2.8 ms (4096 sampled
  `list_kth` + `sem_of`). Under an edit storm every focus query on a list recomputes it, so p99 is
  bounded but not free; the 64-entry clear-all can also thrash on pages with more than 64 lists.
  Suggest an LRU or per-list eviction.
- F-2 (Low): `a_list_judged_on_a_sample_still_has_one_verdict` declares no odd size (all 5000 equal
  size), so it never exercises a sample miss. My probe (odd size at item 50001 of 100k, unsampled)
  gave the consistent total 100000 for the odd item and its neighbour: behaviour is right, the test is
  vacuous. A role-patched member outside the sample is also invisible to `patched`.
- Merge: `git merge-tree` against main cf3eb824 conflicts only in docs/decisions.md (append-only,
  trivial union). Clippy workspace --all-targets -D warnings on the merged tree: clean.
