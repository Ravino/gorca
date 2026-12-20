# Browse mode: name-only nodes, fused names, field names (2026-10-27, r2 after review)

Three generic bugs, one root cause family: the mirror carried the observed name and the
presenter had per-role special cases. The first version (458befd7) went beyond NVDA in two rules
and its re-blessed goldens hid regressions (review r1, F-1..F-8). This revision re-derives both
rules from NVDA's Gecko buffer (`refs/nvda/nvdaHelper/vbufBackends/gecko_ia2/gecko_ia2.cpp`).

## NVDA rules the code now follows
- `nameIsContent` (l.786-797): link, button, toggle button, menu item, graphic, non-editable text,
  heading, tab, button menu, and check/radio without a visible label. Their name is their content.
- `alwaysReportName` (l.798-806): an explicit name on any other role (edit, list item, article,
  group, separator, region ...) is reported on its line only when the label is NOT visible
  elsewhere (`isLabelVisible`, from the label relation). The mirror has no label relation yet, so
  r3 uses an exact match only: the text runs immediately before and after the field (a run is the
  text between two controls or line breaks; up to three each side, joined), compared on letters
  and digits only, must equal the whole name. A substring or a word of the name in nearby text is
  never a label (R2-1: "send" in "Send a message", "research" for "Search", an option "One" for
  "Phone"); when unsure the name is spoken.
- `renderChildren = false` (l.834-856) for combo boxes, interactive lists and trees: nothing below
  them is a line (F-1).
- l.1291-1330: a node with no useful content renders its name (nameIsContent / section roles) or a
  space (everything else) so it can be reached: gorca's U+FFFC anchor, with the name spoken.

## Fixes
- **Bug 1, anchor rule (translate.rs).** `name_only_role` gives a named, contentless, visible node
  an anchor unless it sits under a combo box, list box or tree (`inside_unrendered`, F-1). The
  anchor is created with the node when it is a leaf (no second pass, no `SetText` per node) and
  recorded in `Translator::anchored`; `markers` recomputes it for every touched node and all its
  ancestors with no depth limit (F-4) and takes back an anchor *the translator made* when text
  arrives at any depth, the name is cleared, the role changes, the node is hidden or ends up under
  a combo box (F-5). Source-given U+FFFC text is never removed. The "has descendant text" test
  reads 128 characters at a time and stops at the first word (a named landmark over a big page is
  not read whole).
- **F-3.** A named empty container keeps its type word: the marker branch uses `container_fields`
  (search landmark, region, dialog, grouping) before `marker_fields`.
- **F-2, field names.** `marker_fields(entry, label_visible)` and the field lead name a control
  only when the label is not visible (see above). Quick navigation, which speaks the node alone,
  says the name unless it was already spoken. A generic container has no role word, a
  link/heading/tab/menu item says its role first (F-8.3). Chromium date sub-fields are verbose
  again (`Month Date of birth`): the r2 rule that kept them terse was the same substring rule
  that silenced real names, and a redundant name beats a missing one.
- **Bug 2, fused names.** `spec_of` and `patch_sem` write the fused entry name into the mirror
  node name; `patch_sem` also clears it when a plugin retracts the name and compares clipped with
  clipped, so an over-long name is not patched on every update (F-8.1, F-8.2).
- **F-7.** `takes_authored_name` accepts a Patch or User name only when the name's taint is below
  T3 (`entry.taint`): a third-party name may name a control that has no visible text, never replace
  the text of a link or button.
- **R2-2.** The two Enter checks (`announced_change`, `content_sig` refresh) compare the name
  the source reported with `observed_name`, not the fused one.
- **F-6.** `NodeData::observed_name` keeps the source's name; `ArmedClick::observed` is what
  `ClickAnnounced` sends, so the source compares the live object with the observed name while the
  mirror's fused name is what is spoken and compared for `announced_change`.

## Tests added or kept
Review probes (F-1, F-4, F-5) kept as tests; new: retracted plugin name and capped name
(`a_retracted_plugin_name_leaves_the_mirror`), observed name next to a plugin name
(`a_plugin_name_reaches_the_browse_line_and_quick_navigation`), T3 taint
(`a_tainted_plugin_name_never_replaces_visible_text`), marker names
(`marker_names_follow_the_label_rule`), empty landmark word
(`a_named_empty_container_keeps_its_type_word`), multi-run label
(`a_visible_multi_run_label_is_not_said_twice`), plus the earlier fixtures.

## Performance (release, `review_probe_many_name_only_items_build_cost`, host load ~18)
Build of N list items in one batch, ms:

| N | named, empty (anchored) | unnamed, empty | each with a text child |
|---|---|---|---|
| 2 000 | 8-14 | 1.3 | 3.9 |
| 10 000 | 32-45 | 7 | 34 |
| 40 000 | 94-126 | 62-69 | 265 |

An anchor costs about what a real text child costs (less at 40k); it is paid once at build, with no
per-node post pass. The empty-unnamed case is cheap only because it renders nothing.

## Golden audit
Aligned per page and kind against main (ignoring offsets): 425 changed groups in browse.en, 48 in
quicknav.en (r3); ru mirrors them 1:1 (same engine, catalog words only). Every group is listed, tagged
and justified in `docs/reports/2026-10-27-browse-name-only-and-fused-names-golden-audit.txt`.

| Tag | Groups (browse / quicknav) | Meaning and NVDA reference |
|---|---|---|
| A | 141 / 1 | A field says its name on the line (aria-label, title, placeholder, aria-labelledby without a text label): `alwaysReportName`, gecko_ia2.cpp:798-806 |
| B | 216 / 37 | A named empty node (toolbar, dialog, grouping, separator, progress bar, live region, empty link with a title) or control now says its name: gecko_ia2.cpp:1291-1330 |
| C | 68 / 10 | The same two causes in one group, together with line shifts: new anchored lines change the offsets, so `line`, `range-from` and "leaving" words (`out of table`) of the neighbours pair differently in the diff. Inspected by sampling and by token delta (removed tokens are only fields/blank/collapsed words that re-appear in the added lines under their name) |

Regressions of r1 now gone: Firefox `<select>` options are no lines again (`Country combo box
collapsed`, F-1); `Label A | Label B | Label A Label B | edit` and `Wrap | Wrap tail` say the
label once (F-2); `search landmark`, `complementary landmark`, `region` keep their word (F-3);
Chromium date fields are verbose again, see r3. Remaining visible new words, all A or B:
`Month` (Firefox date sub-field without a visible label), `Today separator`, `Disk progress bar`,
`Fruit combobox combo box collapsed Apple` (aria-label, no visible label).
`GATE_BROWSE_RECORDS` re-derived by the gate test: 17853 (unchanged by the F-1 fix: the select lines
removed equal the lines added elsewhere); `GATE_QUICKNAV_RECORDS` 3496.

## Gates (this worktree, main checkout's toolchain for the wasm target)
fmt clean; clippy `--workspace --all-targets -D warnings` clean; xtask deps, strings, legacy ok;
gorca-core 1109 passed, gorca-present 81, gorca-daemon lib+tests passed (one run failed
`the_compiled_in_pin_list_has_no_malformed_line` with an empty pin list after another agent had
rebuilt the shared target; passes after `touch crates/gorca-daemon/build.rs`); two plugin timing
tests in gorca-core failed once under load 20 and pass alone. E2E, private headless Firefox
(`tests/web/m8/run_m8.sh r2 --only M8-NO,M8-CEA` and `r2b --only M8-FM,M8-QN,M8-BFB,M8-FLB`):
M8-NO 9/9, M8-CEA 31/31, M8-FM 41/41, M8-QN 66/66, M8-BFB 15/15, M8-FLB 26/26, 3 repeats, 0 fail.
Results in `bench/results/e2e/{no-fix,no-fix2,no-fix3,r2,r2b}` (no-fix and no-fix2 are fixture
mistakes of the first version, kept).

## r3 (R2-1, R2-2)
Delta against 105e01ce: 75 browse and 11 quicknav groups (en; ru mirrors), all listed in
`docs/reports/2026-10-27-browse-name-only-and-fused-names-golden-delta-r3.txt`:
- names regained (fields whose name had been dropped as a "visible label"): `Send a message` (Signal
  compose, browse and quick nav), `Phone` (Chromium and Firefox forms, quick nav and browse blocks),
  and the fields of `forms`, `m8b-forms`, `m8-shadow` of the same kind: 41 groups, tag A/B, NVDA
  `alwaysReportName`;
- Chromium date/time/month sub-fields say `Month Date of birth`, `Hours Alarm` ... again (about 40
  groups in exotic-date, -datetime, -month, -time): the label is a text run followed by other
  controls, not an exact match of the name, so the name is spoken;
- nothing else changed. The Signal and Chromium Phone cases are asserted in the probe
  `review_r2_probe_substring_text_is_not_a_visible_label` (research/Search, new messages/Message)
  and visible in the delta file. Doctests were run in a clean target (`/var/tmp/a3c12-doctarget`,
  deleted): 0 failures. M8-NO 9/9, M8-FM 41/41, M8-QN 66/66, M8-CEA 31/31 (`bench/results/e2e/r3`).
  The full golden audit file against main was regenerated.

## Not done / open
- No label relation in the mirror: "label visible" is an exact-match text rule (200 chars back, 100 after).
  A real `labelled-by` relation from the source would be exact (R2-1 asked for it; the mirror
  carries none, so it needs a source change).
- A name cleared on a node whose anchor came from the source (U+FFFC text the source gave) is left
  alone by design.
- Plugin names are covered by unit tests only, not e2e (needs a loaded plugin).
