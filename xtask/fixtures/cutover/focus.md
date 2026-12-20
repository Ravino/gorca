# Cut-over gate: focus

result: PASS
surface: focus
date: 2026-10-24
languages: en, ru
rev: 91ab9198a351dc51470948e95c493480866e0cdc
dirty: yes (gate ran before the commit)
inputs: 64d75a4bbc7d0810
shuffle_seed: 0x5eed
loadavg: 4.56 7.75 9.41 2/1472 1291097
governor: performance
records-en: d1732f8870c5c34f
records-ru: 1bd41d76fc8456d6

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| focus | en | 8/8 families | 6497 | 4798 | 1699 | 0 | 120 | 0 | yes |
| focus | ru | 8/8 families | 6497 | 4798 | 1699 | 0 | 120 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 6497 nodes: 4798 equal (including 50 where both presenters say nothing), 1699 intended, 0 unclassified; 120 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 375 | 364 | 11 | 0 |
| firefox | covered (24 corpora) | 1195 | 979 | 216 | 0 |
| chromium | covered (24 corpora) | 1834 | 1559 | 275 | 0 |
| gtk3 | covered (5 corpora) | 101 | 95 | 6 | 0 |
| electron | covered (5 corpora) | 641 | 503 | 138 | 0 |
| telegram | covered (3 corpora) | 357 | 356 | 1 | 0 |
| gnome-shell | covered (13 corpora) | 1596 | 558 | 1038 | 0 |
| vte | covered (6 corpora) | 398 | 384 | 14 | 0 |

### Dropped nodes and cases (en)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | unreadable-node | 15 | the recorder's calls on the node failed (dead object or timeout): there is no role to present |

total dropped: 120; unexplained: 0 (must be 0 to PASS).

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `content-derived-name@focus [m22b1]`: 34
- `content-derived-name@focus-web [m22b1]`: 180
- `grouping-word@focus-web [m22b1]`: 18
- `marker-stripped-name@focus-web [m22b1]`: 52
- `name-cap-differs@focus-web [m22b1]`: 2
- `name-whitespace@focus [m22b1]`: 13
- `name-whitespace@focus-web [m22b1]`: 84
- `pressed-without-toggle@focus [m22b1]`: 1
- `read-only-from-model@focus-web [m22b1]`: 6
- `role-from-model@focus [m22b1]`: 13
- `role-from-model@focus-web [m22b1]`: 64
- `role-not-in-table@focus-web [m22b1]`: 78
- `role-word-improved@focus-web [m22b1]`: 5
- `static-text-word@focus-web [m22b1]`: 113
- `toggle-state-word@focus [m22b1]`: 5
- `unavailable-static@focus [m22b1]`: 1003
- `unavailable-static@focus-web [m22b1]`: 3
- `value-from-attrs@focus-web [m22b1]`: 8
- `value-text-spoken@focus-web [m22b1]`: 17

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 6497 nodes: 4798 equal (including 50 where both presenters say nothing), 1699 intended, 0 unclassified; 120 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 375 | 364 | 11 | 0 |
| firefox | covered (24 corpora) | 1195 | 979 | 216 | 0 |
| chromium | covered (24 corpora) | 1834 | 1559 | 275 | 0 |
| gtk3 | covered (5 corpora) | 101 | 95 | 6 | 0 |
| electron | covered (5 corpora) | 641 | 503 | 138 | 0 |
| telegram | covered (3 corpora) | 357 | 356 | 1 | 0 |
| gnome-shell | covered (13 corpora) | 1596 | 558 | 1038 | 0 |
| vte | covered (6 corpora) | 398 | 384 | 14 | 0 |

### Dropped nodes and cases (ru)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | unreadable-node | 15 | the recorder's calls on the node failed (dead object or timeout): there is no role to present |

total dropped: 120; unexplained: 0 (must be 0 to PASS).

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `content-derived-name@focus [m22b1]`: 34
- `content-derived-name@focus-web [m22b1]`: 180
- `grouping-word@focus-web [m22b1]`: 18
- `marker-stripped-name@focus-web [m22b1]`: 52
- `name-cap-differs@focus-web [m22b1]`: 2
- `name-whitespace@focus [m22b1]`: 13
- `name-whitespace@focus-web [m22b1]`: 84
- `pressed-without-toggle@focus [m22b1]`: 1
- `read-only-from-model@focus-web [m22b1]`: 6
- `role-from-model@focus [m22b1]`: 13
- `role-from-model@focus-web [m22b1]`: 64
- `role-not-in-table@focus-web [m22b1]`: 78
- `role-word-improved@focus-web [m22b1]`: 5
- `static-text-word@focus-web [m22b1]`: 113
- `toggle-state-word@focus [m22b1]`: 5
- `unavailable-static@focus [m22b1]`: 1003
- `unavailable-static@focus-web [m22b1]`: 3
- `value-from-attrs@focus-web [m22b1]`: 8
- `value-text-spoken@focus-web [m22b1]`: 17

### Unclassified differences (ru)

None.

