# Cut-over gate: whereami

result: PASS
surface: whereami
date: 2026-10-25
languages: en, ru
rev: 89436100dd466972fbd35da7aef3708472655885
dirty: yes (gate ran before the commit)
inputs: 4a9aff2e4228b6c7
shuffle_seed: 0x5eed
loadavg: 14.32 11.95 11.29 2/1689 2915813
governor: powersave
records-en: 6dbc7a82240c6495
records-ru: cd7d6ea2b1279097

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| whereami | en | 8/8 families | 28296 | 19140 | 9156 | 0 | 0 | 0 | yes |
| whereami | ru | 8/8 families | 28296 | 19474 | 8822 | 0 | 0 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 28296 nodes: 19140 equal (including 0 where both presenters say nothing), 9156 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 1500 | 1433 | 67 | 0 |
| firefox | covered (27 corpora) | 5544 | 3896 | 1648 | 0 |
| chromium | covered (27 corpora) | 8460 | 5917 | 2543 | 0 |
| gtk3 | covered (5 corpora) | 404 | 359 | 45 | 0 |
| electron | covered (5 corpora) | 2984 | 1428 | 1556 | 0 |
| telegram | covered (3 corpora) | 1428 | 1424 | 4 | 0 |
| gnome-shell | covered (13 corpora) | 6384 | 3190 | 3194 | 0 |
| vte | covered (6 corpora) | 1592 | 1493 | 99 | 0 |

### Dropped nodes and cases (en)

None.

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `content-derived-name@whereami [m22b4]`: 2878
- `marker-stripped-name@whereami [m22b4]`: 102
- `more-words@whereami [m22b4]`: 866
- `name-cap-differs@whereami [m22b4]`: 8
- `name-whitespace@whereami [m22b4]`: 445
- `role-not-in-table@whereami [m22b4]`: 36
- `role-word-improved@whereami [m22b4]`: 1686
- `state-not-applicable@whereami [m22b4]`: 3
- `unavailable-static@whereami [m22b4]`: 3057
- `value-from-attrs@whereami [m22b4]`: 24
- `value-text-spoken@whereami [m22b4]`: 51

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 28296 nodes: 19474 equal (including 0 where both presenters say nothing), 8822 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 1500 | 1433 | 67 | 0 |
| firefox | covered (27 corpora) | 5544 | 3986 | 1558 | 0 |
| chromium | covered (27 corpora) | 8460 | 6073 | 2387 | 0 |
| gtk3 | covered (5 corpora) | 404 | 359 | 45 | 0 |
| electron | covered (5 corpora) | 2984 | 1516 | 1468 | 0 |
| telegram | covered (3 corpora) | 1428 | 1424 | 4 | 0 |
| gnome-shell | covered (13 corpora) | 6384 | 3190 | 3194 | 0 |
| vte | covered (6 corpora) | 1592 | 1493 | 99 | 0 |

### Dropped nodes and cases (ru)

None.

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `content-derived-name@whereami [m22b4]`: 2791
- `marker-stripped-name@whereami [m22b4]`: 123
- `more-words@whereami [m22b4]`: 884
- `name-cap-differs@whereami [m22b4]`: 8
- `name-whitespace@whereami [m22b4]`: 488
- `role-not-in-table@whereami [m22b4]`: 36
- `role-word-improved@whereami [m22b4]`: 1357
- `state-not-applicable@whereami [m22b4]`: 3
- `unavailable-static@whereami [m22b4]`: 3057
- `value-from-attrs@whereami [m22b4]`: 24
- `value-text-spoken@whereami [m22b4]`: 51

### Unclassified differences (ru)

None.

