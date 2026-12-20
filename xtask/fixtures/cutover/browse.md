# Cut-over gate: browse

result: PASS
surface: browse
date: 2026-10-24
languages: en, ru
rev: c6c26c7d14e1f60b43926063531992e3367e1c5e
dirty: yes (gate ran before the commit)
inputs: e09bb2e69e80b3f9
shuffle_seed: 0x5eed
loadavg: 9.42 11.07 10.63 3/1544 1569916
governor: performance
records-en: ceca2cb893c41774
records-ru: 068763685f9e9451

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| browse | en | 4/4 families | 15910 | 15735 | 175 | 0 | 0 | 0 | yes |
| browse | ru | 4/4 families | 15910 | 15735 | 175 | 0 | 0 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 15910 nodes: 15735 equal (including 1942 where both presenters say nothing), 175 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (24 corpora) | 6466 | 6384 | 82 | 0 |
| chromium | covered (24 corpora) | 5980 | 5887 | 93 | 0 |
| electron | covered (5 corpora) | 2238 | 2238 | 0 | 0 |
| telegram | covered (3 corpora) | 1226 | 1226 | 0 | 0 |

### Dropped nodes and cases (en)

None.

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `alert-dialog-parity@browse [m22b2]`: 3
- `canvas-graphic@browse [m22b2]`: 22
- `name-cap-differs@browse [m22b2]`: 14
- `unavailable-item@browse [m22b2]`: 136

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 15910 nodes: 15735 equal (including 1942 where both presenters say nothing), 175 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (24 corpora) | 6466 | 6384 | 82 | 0 |
| chromium | covered (24 corpora) | 5980 | 5887 | 93 | 0 |
| electron | covered (5 corpora) | 2238 | 2238 | 0 | 0 |
| telegram | covered (3 corpora) | 1226 | 1226 | 0 | 0 |

### Dropped nodes and cases (ru)

None.

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `alert-dialog-parity@browse [m22b2]`: 3
- `canvas-graphic@browse [m22b2]`: 22
- `name-cap-differs@browse [m22b2]`: 14
- `unavailable-item@browse [m22b2]`: 136

### Unclassified differences (ru)

None.

