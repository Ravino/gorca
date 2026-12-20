# Cut-over gate: quicknav

result: PASS
surface: quicknav
date: 2026-10-24
languages: en, ru
rev: c6c26c7d14e1f60b43926063531992e3367e1c5e
dirty: yes (gate ran before the commit)
inputs: e09bb2e69e80b3f9
shuffle_seed: 0x5eed
loadavg: 9.73 10.98 10.62 3/1521 1572655
governor: performance
records-en: 2ced28657e76ef62
records-ru: 21e7b25def1f4d80

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| quicknav | en | 4/4 families | 3026 | 3020 | 6 | 0 | 0 | 0 | yes |
| quicknav | ru | 4/4 families | 3026 | 3020 | 6 | 0 | 0 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 3026 nodes: 3020 equal (including 42 where both presenters say nothing), 6 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (24 corpora) | 1218 | 1216 | 2 | 0 |
| chromium | covered (24 corpora) | 1242 | 1238 | 4 | 0 |
| electron | covered (5 corpora) | 378 | 378 | 0 | 0 |
| telegram | covered (3 corpora) | 188 | 188 | 0 | 0 |

### Dropped nodes and cases (en)

None.

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `alert-dialog-parity@quicknav [m22b2]`: 2
- `name-cap-differs@quicknav [m22b2]`: 4

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 3026 nodes: 3020 equal (including 42 where both presenters say nothing), 6 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (24 corpora) | 1218 | 1216 | 2 | 0 |
| chromium | covered (24 corpora) | 1242 | 1238 | 4 | 0 |
| electron | covered (5 corpora) | 378 | 378 | 0 | 0 |
| telegram | covered (3 corpora) | 188 | 188 | 0 | 0 |

### Dropped nodes and cases (ru)

None.

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `alert-dialog-parity@quicknav [m22b2]`: 2
- `name-cap-differs@quicknav [m22b2]`: 4

### Unclassified differences (ru)

None.

