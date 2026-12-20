# Cut-over gate: window

result: PASS
surface: window
date: 2026-10-24
languages: en, ru
rev: 4f32f01c6023d44fa58d237266690583f5ef3eb3
dirty: no
inputs: a05336c181ce3ad1
shuffle_seed: 0x5eed
loadavg: 14.43 12.68 9.01 17/1801 2142118
governor: powersave
records-en: 9cb750309f522dbb
records-ru: 2bcc65f308954d5e

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| window | en | 7/7 families | 106 | 105 | 1 | 0 | 6968 | 0 | yes |
| window | ru | 7/7 families | 106 | 105 | 1 | 0 | 6968 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 106 nodes: 105 equal (including 0 where both presenters say nothing), 1 intended, 0 unclassified; 6968 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 9 | 9 | 0 | 0 |
| firefox | covered (7 corpora) | 13 | 13 | 0 | 0 |
| chromium | covered (7 corpora) | 14 | 13 | 1 | 0 |
| gtk3 | covered (5 corpora) | 10 | 10 | 0 | 0 |
| electron | covered (5 corpora) | 10 | 10 | 0 | 0 |
| gnome-shell | covered (13 corpora) | 37 | 37 | 0 | 0 |
| vte | covered (6 corpora) | 13 | 13 | 0 | 0 |

### Dropped nodes and cases (en)

| family | reason | count | explanation |
|---|---|---|---|
| chromium | not-a-window-role | 2101 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| electron | not-a-window-role | 736 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| firefox | not-a-window-role | 1373 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gnome-shell | not-a-window-role | 1559 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gtk3 | not-a-window-role | 91 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gtk4 | not-a-window-role | 366 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| telegram | not-a-window-role | 357 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| vte | not-a-window-role | 385 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |

total dropped: 6968; unexplained: 0 (must be 0 to PASS).

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `role-word-improved@window [m22b4]`: 1

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 106 nodes: 105 equal (including 0 where both presenters say nothing), 1 intended, 0 unclassified; 6968 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 9 | 9 | 0 | 0 |
| firefox | covered (7 corpora) | 13 | 13 | 0 | 0 |
| chromium | covered (7 corpora) | 14 | 13 | 1 | 0 |
| gtk3 | covered (5 corpora) | 10 | 10 | 0 | 0 |
| electron | covered (5 corpora) | 10 | 10 | 0 | 0 |
| gnome-shell | covered (13 corpora) | 37 | 37 | 0 | 0 |
| vte | covered (6 corpora) | 13 | 13 | 0 | 0 |

### Dropped nodes and cases (ru)

| family | reason | count | explanation |
|---|---|---|---|
| chromium | not-a-window-role | 2101 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| electron | not-a-window-role | 736 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| firefox | not-a-window-role | 1373 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gnome-shell | not-a-window-role | 1559 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gtk3 | not-a-window-role | 91 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| gtk4 | not-a-window-role | 366 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| telegram | not-a-window-role | 357 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |
| vte | not-a-window-role | 385 | a node that is no window, dialog, alert or application top level: the Reader builds a window lead-in only for the activated window |

total dropped: 6968; unexplained: 0 (must be 0 to PASS).

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `role-word-improved@window [m22b4]`: 1

### Unclassified differences (ru)

None.

