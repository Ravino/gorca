# Cut-over gate: explain

result: PASS
surface: explain
date: 2026-10-25
languages: en, ru
rev: 469b85bf68b20f14cc0067efebf732d6d48604e4
dirty: yes (gate ran before the commit)
inputs: 90bebef8f326b112
shuffle_seed: 0x5eed
loadavg: 6.37 7.24 9.30 1/1641 3615599
governor: powersave
records-en: 3b5dd372571ddabd
records-ru: 3b5dd372571ddabd

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| explain | en | 8/8 families | 6969 | 6969 | 0 | 0 | 105 | 0 | yes |
| explain | ru | 8/8 families | 6969 | 6969 | 0 | 0 | 105 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 6969 nodes: 6969 equal (including 0 where both presenters say nothing), 0 intended, 0 unclassified; 105 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 375 | 375 | 0 | 0 |
| firefox | covered (27 corpora) | 1386 | 1386 | 0 | 0 |
| chromium | covered (27 corpora) | 2115 | 2115 | 0 | 0 |
| gtk3 | covered (5 corpora) | 101 | 101 | 0 | 0 |
| electron | covered (5 corpora) | 641 | 641 | 0 | 0 |
| telegram | covered (3 corpora) | 357 | 357 | 0 | 0 |
| gnome-shell | covered (13 corpora) | 1596 | 1596 | 0 | 0 |
| vte | covered (6 corpora) | 398 | 398 | 0 | 0 |

### Dropped nodes and cases (en)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |

total dropped: 105; unexplained: 0 (must be 0 to PASS).

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

None.

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 6969 nodes: 6969 equal (including 0 where both presenters say nothing), 0 intended, 0 unclassified; 105 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (3 corpora) | 375 | 375 | 0 | 0 |
| firefox | covered (27 corpora) | 1386 | 1386 | 0 | 0 |
| chromium | covered (27 corpora) | 2115 | 2115 | 0 | 0 |
| gtk3 | covered (5 corpora) | 101 | 101 | 0 | 0 |
| electron | covered (5 corpora) | 641 | 641 | 0 | 0 |
| telegram | covered (3 corpora) | 357 | 357 | 0 | 0 |
| gnome-shell | covered (13 corpora) | 1596 | 1596 | 0 | 0 |
| vte | covered (6 corpora) | 398 | 398 | 0 | 0 |

### Dropped nodes and cases (ru)

| family | reason | count | explanation |
|---|---|---|---|
| electron | native-node-in-web-family | 105 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |

total dropped: 105; unexplained: 0 (must be 0 to PASS).

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

None.

### Unclassified differences (ru)

None.

