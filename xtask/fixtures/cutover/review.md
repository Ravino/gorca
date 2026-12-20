# Cut-over gate: review

result: PASS
surface: review
date: 2026-10-25
languages: en, ru
rev: 02987c2cdf19a79e0bd4f9c6beae0362a3dd1ad5
dirty: no
inputs: 950808cb0badab97
shuffle_seed: 0x5eed
loadavg: 5.68 8.39 11.25 1/1704 2587057
governor: powersave
records-en: eea694c8623c7440
records-ru: 08cdbc1dd8fea52c

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| review | en | 8/8 families | 35270 | 31592 | 3678 | 0 | 120 | 0 | yes |
| review | ru | 8/8 families | 35270 | 31592 | 3678 | 0 | 120 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 35270 nodes: 31592 equal (including 1011 where both presenters say nothing), 3678 intended, 0 unclassified; 120 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 1615 | 1559 | 56 | 0 |
| firefox | covered (27 corpora) | 7310 | 6889 | 421 | 0 |
| chromium | covered (27 corpora) | 11124 | 10302 | 822 | 0 |
| gtk3 | covered (5 corpora) | 447 | 435 | 12 | 0 |
| electron | covered (5 corpora) | 3495 | 3256 | 239 | 0 |
| telegram | covered (3 corpora) | 1879 | 1878 | 1 | 0 |
| gnome-shell | covered (13 corpora) | 7674 | 5598 | 2076 | 0 |
| vte | covered (6 corpora) | 1726 | 1675 | 51 | 0 |

### Dropped nodes and cases (en)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | unreadable-node | 15 | the recorder's calls on the node failed (dead object or timeout): there is no role to present |

total dropped: 120; unexplained: 0 (must be 0 to PASS).

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `blank-name-not-spoken@review-web [m22b3]`: 66
- `class-role-from-model@review [m22b3]`: 10
- `class-role-from-model@review-web [m22b3]`: 126
- `content-derived-name@review [m22b3]`: 68
- `content-derived-name@review-web [m22b3]`: 382
- `layout-table-class@review-web [m22b3]`: 2
- `marker-stripped-name@review-web [m22b3]`: 126
- `name-cap-differs@review-web [m22b3]`: 4
- `name-whitespace@review [m22b3]`: 26
- `name-whitespace@review-web [m22b3]`: 200
- `pressed-without-toggle@review [m22b3]`: 2
- `role-from-model@review [m22b3]`: 38
- `role-from-model@review-web [m22b3]`: 161
- `role-word-improved@review-web [m22b3]`: 41
- `static-text-word@review-web [m22b3]`: 64
- `toggle-state-word@review [m22b3]`: 10
- `unavailable-static@review [m22b3]`: 2006
- `unavailable-static@review-web [m22b3]`: 6
- `unworded-role-is-object@review-web [m22b3]`: 33
- `value-from-attrs@review-web [m22b3]`: 16
- `value-text-spoken@review-web [m22b3]`: 34
- `walk-follows-class@review [m22b3]`: 35
- `walk-follows-class@review-web [m22b3]`: 176
- `wrapper-word-dropped@review-web [m22b3]`: 46

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 35270 nodes: 31592 equal (including 1011 where both presenters say nothing), 3678 intended, 0 unclassified; 120 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 1615 | 1559 | 56 | 0 |
| firefox | covered (27 corpora) | 7310 | 6889 | 421 | 0 |
| chromium | covered (27 corpora) | 11124 | 10302 | 822 | 0 |
| gtk3 | covered (5 corpora) | 447 | 435 | 12 | 0 |
| electron | covered (5 corpora) | 3495 | 3256 | 239 | 0 |
| telegram | covered (3 corpora) | 1879 | 1878 | 1 | 0 |
| gnome-shell | covered (13 corpora) | 7674 | 5598 | 2076 | 0 |
| vte | covered (6 corpora) | 1726 | 1675 | 51 | 0 |

### Dropped nodes and cases (ru)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | unreadable-node | 15 | the recorder's calls on the node failed (dead object or timeout): there is no role to present |

total dropped: 120; unexplained: 0 (must be 0 to PASS).

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `blank-name-not-spoken@review-web [m22b3]`: 66
- `class-role-from-model@review [m22b3]`: 10
- `class-role-from-model@review-web [m22b3]`: 126
- `content-derived-name@review [m22b3]`: 68
- `content-derived-name@review-web [m22b3]`: 382
- `layout-table-class@review-web [m22b3]`: 2
- `marker-stripped-name@review-web [m22b3]`: 126
- `name-cap-differs@review-web [m22b3]`: 4
- `name-whitespace@review [m22b3]`: 26
- `name-whitespace@review-web [m22b3]`: 200
- `pressed-without-toggle@review [m22b3]`: 2
- `role-from-model@review [m22b3]`: 38
- `role-from-model@review-web [m22b3]`: 161
- `role-word-improved@review-web [m22b3]`: 41
- `static-text-word@review-web [m22b3]`: 64
- `toggle-state-word@review [m22b3]`: 10
- `unavailable-static@review [m22b3]`: 2006
- `unavailable-static@review-web [m22b3]`: 6
- `unworded-role-is-object@review-web [m22b3]`: 33
- `value-from-attrs@review-web [m22b3]`: 16
- `value-text-spoken@review-web [m22b3]`: 34
- `walk-follows-class@review [m22b3]`: 35
- `walk-follows-class@review-web [m22b3]`: 176
- `wrapper-word-dropped@review-web [m22b3]`: 46

### Unclassified differences (ru)

None.

