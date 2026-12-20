# Cut-over gate: docflags

result: PASS
surface: docflags
date: 2026-10-25
languages: en, ru
rev: 469b85bf68b20f14cc0067efebf732d6d48604e4
dirty: no
inputs: 90bebef8f326b112
shuffle_seed: 0x5eed
loadavg: 8.53 7.63 9.54 2/1642 3613070
governor: powersave
records-en: ef85a78275534564
records-ru: ef85a78275534564

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| docflags | en | 4/4 families | 10314 | 10309 | 5 | 0 | 0 | 0 | yes |
| docflags | ru | 4/4 families | 10314 | 10309 | 5 | 0 | 0 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 10314 nodes: 10309 equal (including 5619 where both presenters say nothing), 5 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (27 corpora) | 3895 | 3891 | 4 | 0 |
| chromium | covered (27 corpora) | 4375 | 4374 | 1 | 0 |
| electron | covered (5 corpora) | 1373 | 1373 | 0 | 0 |
| telegram | covered (3 corpora) | 671 | 671 | 0 | 0 |

### Dropped nodes and cases (en)

None.

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `alert-live-flag@docflags [m22b4]`: 1
- `alertdialog-not-live@docflags [m22b4]`: 2
- `status-atomic@docflags [m22b4]`: 2

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 10314 nodes: 10309 equal (including 5619 where both presenters say nothing), 5 intended, 0 unclassified; 0 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| firefox | covered (27 corpora) | 3895 | 3891 | 4 | 0 |
| chromium | covered (27 corpora) | 4375 | 4374 | 1 | 0 |
| electron | covered (5 corpora) | 1373 | 1373 | 0 | 0 |
| telegram | covered (3 corpora) | 671 | 671 | 0 | 0 |

### Dropped nodes and cases (ru)

None.

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `alert-live-flag@docflags [m22b4]`: 1
- `alertdialog-not-live@docflags [m22b4]`: 2
- `status-atomic@docflags [m22b4]`: 2

### Unclassified differences (ru)

None.

