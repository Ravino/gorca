# Review: browse name-only nodes, fused names, field names (r1, 458befd7)

Branch `worktree-agent-a3c12f3ed05760118` at 458befd7, on main 28911256. Probes:
`docs/reports/2026-10-27-browse-name-only-and-fused-names-review-probes.patch`. They are tests in
`gorca-core` `doc_actor::translate::tests::review_probe_*`.

**Verdict: MERGE AFTER FIXES.** The fused-name plumbing is sound. The anchor rule and the
field-name rule are wider than NVDA's, and the re-blessed goldens contain real regressions:
F-1, F-2, F-3.

## Gates (rerun by the reviewer)
- fmt: clean. clippy `--workspace --all-targets -D warnings`: clean. xtask deps, strings and legacy: all 0.
- gorca-core lib: 1103 passed. gorca-present: ok.
- gorca-daemon: 15 tests fail with the worktree's own `.toolchain` (`error[E0463]: can't find crate
  for core`, from `tools/build-plugins.sh`). That toolchain has no `wasm32-wasip2`
  (`rustup target list --installed` = x86_64 only). With the main checkout's `env.sh`, the whole
  gorca-daemon suite passes (rc=0), including `plugin_call_cost::one_call_in_isolation`. gorca-bench: 64 passed.
  **The implementer's `plugin_call_cost` failure is environmental, not a branch or main defect.**

## Golden diff audit
The diff is aligned per page and kind (`difflib` on contents, offsets ignored). That leaves 87 changed
line groups in en; ru mirrors them 1:1. The changes fall into these classes:

| Class | Examples | Ruling |
|---|---|---|
| Field names for aria-label, title or placeholder fields, label not on the line | `Search | edit`, `Subject`, `Rich editor`, `Aria spin`, `Query` | justified (NVDA `alwaysReportName`) |
| Named empty toolbar, dialog, group, separator, iframe or live region gets a line | `H | tool bar`, `Modal | dialog`, `Today | separator`, `Empty frame` | justified (NVDA renders a space and the explicit name) |
| **Firefox `<select>` renders its options** | firefox/forms, disabled, m8-forms, m8-quicknav, m8b-forms, names | **regression, F-1** |
| **Name repeated after a visible multi-run label** | `Label A | Label B | Label A Label B | edit`, `Wrap | Wrap tail | edit | inner value | tail`, `Shipping | address | Shipping address | edit` | **regression, F-2** |
| **Named empty landmark loses its type** | `Find | search landmark` -> `Find | landmark`, `complementary landmark` -> `landmark`, `Contents | region` -> `landmark` | **regression, F-3** |
| Chromium date/time subfields | `Month Date of birth | spin button | slash | Day Date of birth ...` | acceptable; verbose, the label is said 3-6 times per line (F-8) |
| Empty link with a title: `link | Link title` -> `Link title | link` | names | minor order inconsistency with other links (F-8) |
| Generic named live region says `panel` | `Polite region | panel` | minor: NVDA renders a section's name as content with no role (F-8) |

No named link with text, list, table or landmark with content gained a second name or a stray
line in the corpus. Icon-only buttons and images are unchanged.

## Findings

### F-1 HIGH: a collapsed Firefox `<select>` renders every option as a browse line
- Code: `translate.rs` `name_only_role` gives each named, empty `MenuItem` under a combo box the U+FFFC
  anchor. The combo box's own anchor then disappears, because its subtree now has text.
- Golden, firefox/m8-quicknav, before: `Country combo box collapsed`. After, three lines:
  `Country`, then `Country combo box collapsed Albania menu item`, then `Belgium menu item`.
- Quick nav, before: `Country combo box collapsed Albania`. After:
  `Country combo box collapsed menu item Belgium menu item Albania`.
- The label is split off its control, and every option is read. This affects every Firefox select
  (forms, disabled, m8-forms, m8b-forms, names).
- NVDA: `gecko_ia2.cpp:849` sets `renderChildren = false` for `ROLE_SYSTEM_COMBOBOX`. Interactive
  lists render only the selected item (`:843`).
- Probe: `review_probe_collapsed_select_options_get_no_anchor` fails with `option anchors: [Some("￼"), Some("￼")]`.
- Fix: give no name-only anchor inside a combo box, or a non-readonly listbox, menu or tree (walk to
  the nearest such ancestor). Better still, mark these subtrees as not rendered, as NVDA does.

### F-2 MEDIUM-HIGH: the field name is said twice after a visible label made of several text runs
- `field_name_lead` and `marker_fields` add the name whenever one exists. `dedupe_names` drops the
  name only if a single TEXT field contains it, so labels split across runs or wrapped around the
  input escape the dedupe.
- NVDA speaks the name on a line only with `alwaysReportName`: an explicit name whose label is not
  visible (`gecko_ia2.cpp:798-806`, `speech.py:2309`).
- Real pages hit this often, e.g. `<label>Email <span>*</span></label>` or `<label><b>First</b> name</label>`.
- Fix: lead with the name only when no label is visible. Use the `labelled-by` relation (a target
  inside or adjacent to the line range), or at least dedupe against the concatenated line text
  instead of each run on its own.

### F-3 MEDIUM: a named empty landmark or region says only "landmark"
- `marker_fields` uses `role_phrase` (the coarse `native_role` word) and not
  `container_fields`/`landmark_word`. Both browse lines and quick nav (`D`) lose "search",
  "complementary" and "region".
- Fix: in `marker_fields`, fall back to the container phrase for container roles.

### F-4 MEDIUM: stale anchor when text arrives more than 4 levels below a named empty node
- `markers()` walks only 4 ancestors from a touched node. Before this branch that limit was
  harmless, because only controls had anchors. Now dialogs, articles and regions get them, and their
  content often renders deep inside later (React shells).
- Probe `review_probe_deep_content_removes_the_name_only_anchor` fails with
  `stale anchor: "\n￼\n\n\n\n\nDark theme"`. The dialog keeps a name line next to its content, and
  its name is said again on entry.
- Fix: when a node gains text, walk up to the nearest anchored ancestor (stop at the first block
  that has its own text), or remove the anchors in the subtree text-range update.

### F-5 MEDIUM: an anchor stays after the name is cleared, the role changes, or the node is hidden
- Disclosed by the implementer. `markers()` does `continue` on `!marker_role && !name_only_role`
  and on `HIDDEN`, so it never removes the anchor in those cases.
- Probe `review_probe_cleared_name_removes_the_anchor` fails with `stale anchor: "\n￼"`.
- Fix: when an anchor exists and the node no longer qualifies (or is hidden), apply
  `SetText { text: None }`.

### F-6 MEDIUM: plugin or user names and the armed-click guard (code-traced, not probed)
- `ClickAnnounced { name }` now carries the fused name. `source.rs` `displaced()`
  (`gorca-doc-source-atspi/src/source.rs:2507-2518`) compares it with the live AT-SPI name.
- For a node whose observed name is Some and different, every armed Enter after a displacement is
  refused. The user hears the observed name. The next Enter's `announced_change` check then
  compares the mirror's fused name with that observed name, fails again and speaks again, so it
  takes 3 presses to click.
- Fix: carry the observed name (`NodeData`/ident sig) in `ArmedClick` for the source check, and
  keep the fused name for speech.

### F-7 LOW-MEDIUM: T3-tainted names replace page text
- `takes_authored_name` now treats `ProvCode::Patch` as deliberate, whatever the tier. A local
  third-party (T3) plugin's tainted name now hides a link's or button's visible text in browse
  lines. Before, it only reached the entry.
- ADR-0031 lets a T3 plugin issue S1 patches but tainted. A tainted name that replaces visible
  content is a spoofing vector (for example, the text "Delete account" spoken as "Cancel").
- Fix: deliberate only if `entry.taint` for `Group::Name` is below the T3 tier. Otherwise speak the
  content and the name (or the content only).

### F-8 LOW: smaller issues
1. `patch_sem` never clears a mirror name. If a plugin retracts its name and there is no observed
   name, the mirror keeps the plugin name.
2. `view.name != e.name` compares a clipped mirror name with an unclipped entry name. A name over
   `MAX_NAME_BYTES` is re-patched (SetProps plus touched) on every `patch_sem`.
3. Verbosity: Chromium date fields repeat the label per segment. `panel` is added to named generic
   live regions. An empty link with a title is spoken name-first.

## Performance (probe `review_probe_many_name_only_items_build_cost`, debug, host loaded)
These are build times for N list items with aria-label and no text, in one batch:

| N | named, anchored | unnamed |
|---|---|---|
| 2 000 | 41 ms | 11 ms |
| 10 000 | 131 ms | 54 ms |
| 40 000 | 500 ms | 261 ms |

- The cost is linear: 2-4x on this shape in debug, one `SetText` per anchor. It runs on the doc
  actor, not the key path. Acceptable, but the anchors could be batched into the subtree spec at
  build time (`.text("\u{FFFC}")`) instead of a post-pass `SetText` per node.
- `GATE_BROWSE_RECORDS` +6 is consistent with the new toolbar, dialog and group lines. After the F-1
  fix it must be re-derived, because the select changes shift records.

## NVDA reference
- `refs/nvda/nvdaHelper/vbufBackends/gecko_ia2/gecko_ia2.cpp`:
  - 786-806: `nameIsContent` and `alwaysReportName`;
  - 834-856: `renderChildren`;
  - 1291-1330: a name renders as content only for nameIsContent, section and text-frame roles;
    any other role gets a space.
- `refs/nvda/source/speech/speech.py:2309`: the name is spoken on a line only with `alwaysReportName`.

---

# Round 2 (105e01ce)

**Verdict: MERGE AFTER FIXES. One must-fix remains: R2-1.** F-1..F-5, F-7 and F-8 are fixed. F-6 is
fixed for the source check, with a residual (R2-2). Probes for this round:
`2026-10-27-browse-name-only-and-fused-names-review-r2-probes.patch` (gorca-core
`browse::present::tests::review_r2_*`).

## Gates (reviewer rerun, main toolchain, shared review target)
- fmt 0, clippy 0, xtask deps/strings/legacy 0.
- gorca-core, gorca-present and gorca-daemon: 1365 passed, 0 failed.
- Only the three doctest targets fail, with `E0463 can't find crate` in rustdoc. This is the known
  artefact of the shared review target (several same-name rlibs), not a branch defect.

## r1 probes
The implementer imported all four probes. The assertions are unchanged (checked against the r1
patch), and all pass because the anchors are now really absent or removed:
- the `inside_unrendered` and `unrendered` build flag cover combo boxes, list boxes and trees;
- the `markers()` walk to the root is deduped by the candidate set;
- a node that no longer qualifies has its anchor taken away.

## Golden spot-check (main -> r2)
I diffed lines and quick-nav nodes per page with difflib, ignoring offsets, and read every changed
group (277 and 211 diff lines).
- Firefox selects: unchanged from main.
- Multi-run and wrapped labels: no repeat.
- Landmarks keep their type: `Find | search landmark`, `Contents | region`.
- Generic live regions: no `panel`.
- Chromium date fields: as on main.

**One class of unintended change remains, R2-1:**
- `electron/signal-compose` 793: `edit | On my way…`. The name is lost (r1 had `Send a message | edit`).
- `chromium/forms` 127: the Phone field has no name, while firefox/forms 149 keeps `Phone`.

## R2-1 MEDIUM (must fix for the messenger): label heuristic false positives
`label_match` treats the field's label as visible in two cases:
1. **Holds:** the squashed (whitespace-free) text in a window of 200 characters before and 100 after
   contains the name.
2. **Extends:** any nearby text run of at least 3 characters is a substring of the name.

Measured (debug probe `review_r2_debug_recorded_labels`):
- Signal compose: `Extends`, from the send-button icon text run `send` in "Send a message".
- Chromium Phone: `Extends`, from a select option `One`, two lines later, in "Phone".

Probe `review_r2_probe_substring_text_is_not_a_visible_label` fails:
- the line before reads "Read the research notes first.";
- the field `Search` is then announced as `edit blank`;
- `left: "edit blank" right: "Search edit blank"`.

In a messenger, short runs nearby ("send", "new", "chat", "All", "age") routinely silence the
compose box and search field names.

Fix, in order of preference:
- (a) Carry the real label relation from the source (Gecko and Chromium expose `labelled-by`, and
  NVDA's `getLabelInfo` uses it).
- (b) Otherwise:
  - match whole words, not squashed substrings;
  - accept only the text run immediately before or after the field, on the same line;
  - for Extends, require the run to be a word-aligned prefix or suffix of the name and at least one
    whole word.

## R2-2 LOW: F-6 residual
The source check now uses `observed` (correct). Two comparisons still compare the mirror's fused
`v.name` with the observed name the source reported back:
- the `announced_change` check in `web_activate` (commands.rs ~3255);
- the `content_sig` refresh check (~2494).

After a real displacement of a plugin-renamed node, the user hears the observed name, and the next
Enter announces again instead of clicking (one extra press). Fix: compare with
`data.observed_name` in both places.

## F-7
`taint(Name) < T3Untrusted` is correct: T3 is the highest code, and T3-trusted facts are tainted T3
(ADR-0031 PF-5).

## Performance
Build cost from the debug probe (reviewer):

| N | named, empty (anchored) | unnamed, empty | text child |
|---|---|---|---|
| 10k | 110 ms | 72 ms | 407 ms |
| 40k | 393 ms | 348 ms | 1.70 s |

A name-only item now costs less than an item with real text. The implementer's release figures
(10k items in 32–45 ms with anchors, 34 ms with real text) are consistent with this: **acceptable**.
