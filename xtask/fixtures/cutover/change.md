# Cut-over gate: change

result: PASS
surface: change
date: 2026-10-24
languages: en, ru
rev: 91ab9198a351dc51470948e95c493480866e0cdc
dirty: yes (gate ran before the commit)
inputs: 64d75a4bbc7d0810
shuffle_seed: 0x5eed
loadavg: 5.56 7.76 9.37 2/1454 1292089
governor: performance
records-en: 9300c36a13b61fe1
records-ru: 91ab77d9ff83e772

| surface | lang | corpora | compared | equal | intended | unclassified | dropped | unexplained drops | deterministic |
|---|---|---|---|---|---|---|---|---|---|
| change | en | 8/8 families | 3750 | 3312 | 438 | 0 | 8184 | 0 | yes |
| change | ru | 8/8 families | 3750 | 3312 | 438 | 0 | 8184 | 0 | yes |

The gate runs the replay once per UI language (English and Russian, the owner's) and passes only when both pass. Nodes the replay did not compare are counted per reason below; a drop with no explanation fails the gate. A row that rests on a fused model fact the source record contradicts is not accepted as intended.

## Language: en (PASS)

compared 3750 nodes: 3312 equal (including 40 where both presenters say nothing), 438 intended, 0 unclassified; 8184 dropped, 0 unexplained.

### Corpora (en)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (19 corpora) | 223 | 201 | 22 | 0 |
| firefox | covered (48 corpora) | 1161 | 1060 | 101 | 0 |
| chromium | covered (47 corpora) | 1117 | 1040 | 77 | 0 |
| gtk3 | covered (21 corpora) | 98 | 90 | 8 | 0 |
| electron | covered (5 corpora) | 315 | 276 | 39 | 0 |
| telegram | covered (3 corpora) | 108 | 105 | 3 | 0 |
| gnome-shell | covered (13 corpora) | 689 | 511 | 178 | 0 |
| vte | covered (6 corpora) | 39 | 29 | 10 | 0 |

### Dropped nodes and cases (en)

| family | reason | count | explanation |
|---|---|---|---|
| chromium | case-without-change | 1 | known: Chromium 154 does not republish the Value reading of an <input type=range> after a script sets .value (checked with input and change events and a 5 s wait); the ARIA slider and number input cases do change |
| chromium | mutation-no-target | 144 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| chromium | mutation-not-focusable | 2450 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| chromium | node-added | 16 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| chromium | node-removed | 2 | the real change removed the node; there is nothing left to speak about |
| chromium | trigger-button | 320 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| electron | mutation-no-target | 24 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| electron | mutation-not-focusable | 803 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| electron | native-node-in-web-family | 75 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | mutation-no-target | 139 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| firefox | mutation-not-focusable | 1305 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| firefox | node-added | 8 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| firefox | trigger-button | 320 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| gnome-shell | mutation-no-target | 88 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gnome-shell | mutation-not-focusable | 17 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk3 | mutation-no-target | 29 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gtk3 | mutation-not-focusable | 97 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk3 | node-added | 2 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| gtk3 | trigger-button | 128 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| gtk4 | mutation-no-target | 6 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gtk4 | mutation-not-focusable | 507 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk4 | node-added | 7 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| gtk4 | trigger-button | 256 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| telegram | mutation-no-target | 18 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| telegram | mutation-not-focusable | 518 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| vte | mutation-no-target | 44 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| vte | mutation-not-focusable | 860 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |

total dropped: 8184; unexplained: 0 (must be 0 to PASS).

### Determinism (en)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (en, deviations.toml, epoch change)

- `marker-stripped-name@change-web [m22b1]`: 7
- `mixed-switch-ignored@change-web [m22b1]`: 10
- `pressed-without-toggle@change [m22b1]`: 8
- `pressed-without-toggle@change-web [m22b1]`: 60
- `toggle-state-word@change [m22b1]`: 8
- `unavailable-static@change [m22b1]`: 202
- `unavailable-static@change-web [m22b1]`: 140
- `value-text-spoken@change-web [m22b1]`: 3

### Unclassified differences (en)

None.

## Language: ru (PASS)

compared 3750 nodes: 3312 equal (including 40 where both presenters say nothing), 438 intended, 0 unclassified; 8184 dropped, 0 unexplained.

### Corpora (ru)

| family | status | compared | equal | intended | unclassified |
|---|---|---|---|---|---|
| gtk4 | covered (19 corpora) | 223 | 201 | 22 | 0 |
| firefox | covered (48 corpora) | 1161 | 1060 | 101 | 0 |
| chromium | covered (47 corpora) | 1117 | 1040 | 77 | 0 |
| gtk3 | covered (21 corpora) | 98 | 90 | 8 | 0 |
| electron | covered (5 corpora) | 315 | 276 | 39 | 0 |
| telegram | covered (3 corpora) | 108 | 105 | 3 | 0 |
| gnome-shell | covered (13 corpora) | 689 | 511 | 178 | 0 |
| vte | covered (6 corpora) | 39 | 29 | 10 | 0 |

### Dropped nodes and cases (ru)

| family | reason | count | explanation |
|---|---|---|---|
| chromium | case-without-change | 1 | known: Chromium 154 does not republish the Value reading of an <input type=range> after a script sets .value (checked with input and change events and a 5 s wait); the ARIA slider and number input cases do change |
| chromium | mutation-no-target | 144 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| chromium | mutation-not-focusable | 2450 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| chromium | node-added | 16 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| chromium | node-removed | 2 | the real change removed the node; there is nothing left to speak about |
| chromium | trigger-button | 320 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| electron | mutation-no-target | 24 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| electron | mutation-not-focusable | 803 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| electron | native-node-in-web-family | 75 | application or browser chrome around the web content (menus, frame buttons): the family is fused with the web tables, so a native comparison would be unsound |
| firefox | mutation-no-target | 139 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| firefox | mutation-not-focusable | 1305 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| firefox | node-added | 8 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| firefox | trigger-button | 320 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| gnome-shell | mutation-no-target | 88 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gnome-shell | mutation-not-focusable | 17 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk3 | mutation-no-target | 29 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gtk3 | mutation-not-focusable | 97 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk3 | node-added | 2 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| gtk3 | trigger-button | 128 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| gtk4 | mutation-no-target | 6 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| gtk4 | mutation-not-focusable | 507 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| gtk4 | node-added | 7 | the real change added the node (children of an expanded item, a popup); a new node is not a change of an existing one |
| gtk4 | trigger-button | 256 | the do:* button the recorder pressed to make the change; its own focus change is not the change under test |
| telegram | mutation-no-target | 18 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| telegram | mutation-not-focusable | 518 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |
| vte | mutation-no-target | 44 | synthetic mutation: no focusable node of the page has a state of that kind to flip |
| vte | mutation-not-focusable | 860 | synthetic mutation: the state could flip on a node that is not focusable; a change utterance is spoken for the focused node, so it is not replayed |

total dropped: 8184; unexplained: 0 (must be 0 to PASS).

### Determinism (ru)

Two plain runs and one run with shuffled arrival order and batching produced byte-identical records.

### Intended differences (ru, deviations.toml, epoch change)

- `marker-stripped-name@change-web [m22b1]`: 7
- `mixed-switch-ignored@change-web [m22b1]`: 10
- `pressed-without-toggle@change [m22b1]`: 8
- `pressed-without-toggle@change-web [m22b1]`: 60
- `toggle-state-word@change [m22b1]`: 8
- `unavailable-static@change [m22b1]`: 202
- `unavailable-static@change-web [m22b1]`: 140
- `value-text-spoken@change-web [m22b1]`: 3

### Unclassified differences (ru)

None.

