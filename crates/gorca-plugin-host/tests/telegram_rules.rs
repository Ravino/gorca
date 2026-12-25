// SPDX-License-Identifier: GPL-3.0-or-later
//! Replay of the Telegram Web A rules against the real first-party guest component, over a
//! sanitized tree shaped like the live Gecko AT-SPI output (`tests/web/telegram/rnd-fixture.json`).
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use gorca_plugin_host::cache::CwasmCache;
use gorca_plugin_host::call::{DeriveJob, Exec, PluginExec, PluginReply};
use gorca_plugin_host::host::{
    ActivateIntent, Effect, VActionData, VActivate, VStep, VTarget, Value, VerifyKind, VerifySpec,
};
use gorca_plugin_host::instance::{DirtyNode, EngineOptions, Loaded, build_engine};
use gorca_plugin_host::limits::{B1_BACKGROUND, KAPPA_PROVISIONAL};
use gorca_plugin_host::package::{
    AimRow, AwaitRow, ButtonRow, PointerRow, ShowRow, VActionOn, VStepRow, VTargetRow,
    parse_manifest,
};
use gorca_plugin_host::trust::{Perms, TrustTier};
use gorca_plugin_host::view::ModelView;
use sha2::{Digest, Sha256};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn wasm() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let st = Command::new(root().join("tools/build-plugins.sh"))
            .arg("telegram-web")
            .status()
            .expect("run tools/build-plugins.sh");
        assert!(st.success(), "plugin build failed");
        std::fs::read(root().join("plugins/dist/gorca.telegram-web/plugin.wasm")).unwrap()
    })
}

fn env() -> (wasmtime::Engine, Loaded, tempfile::TempDir) {
    let engine = build_engine(EngineOptions::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = CwasmCache::open(&dir.path().join("cwasm")).unwrap();
    let sha: [u8; 32] = Sha256::digest(wasm()).into();
    let comp = cache.load(&engine, wasm(), &sha).unwrap();
    let loaded = Loaded::new(&engine, &comp).unwrap();
    (engine, loaded, dir)
}

#[derive(Clone, Default)]
struct Node {
    role: Option<u16>,
    states: u64,
    name: Option<String>,
    tag: Option<String>,
    class: Option<String>,
    dom_id: Option<String>,
    parent: Option<u32>,
    children: Vec<u32>,
}

#[derive(Clone, Default)]
struct Fixture {
    nodes: Vec<Node>,
}

impl Fixture {
    fn by_class_exact(&self, class: &str) -> u32 {
        let found: Vec<u32> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.class.as_deref() == Some(class))
            .map(|(i, _)| u32::try_from(i).unwrap())
            .collect();
        assert_eq!(found.len(), 1, "fixture class {class:?}");
        found[0]
    }

    fn set_class(&mut self, index: u32, class: &str) {
        self.nodes[usize::try_from(index).unwrap()].class =
            (!class.is_empty()).then(|| class.to_owned());
    }
}

impl std::fmt::Debug for Fixture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fixture")
            .field("nodes", &self.nodes.len())
            .finish()
    }
}

impl ModelView for Fixture {
    fn generation(&self, index: u32) -> Option<u16> {
        (usize::try_from(index).ok()? < self.nodes.len()).then_some(1)
    }
    fn role(&self, index: u32) -> Option<u16> {
        self.nodes
            .get(usize::try_from(index).ok()?)
            .and_then(|n| n.role)
    }
    fn states(&self, index: u32) -> u64 {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.nodes.get(i))
            .map_or(0, |n| n.states)
    }
    fn name(&self, index: u32) -> Option<String> {
        self.nodes
            .get(usize::try_from(index).ok()?)
            .and_then(|n| n.name.clone())
    }
    fn text(&self, _index: u32, _start: u32, _len: u32) -> Option<String> {
        None
    }
    fn attr(&self, index: u32, key: &str) -> Option<String> {
        let n = self.nodes.get(usize::try_from(index).ok()?)?;
        match key {
            "tag" => n.tag.clone(),
            "class" => n.class.clone(),
            "id" | "accessible-id" => n.dom_id.clone(),
            _ => None,
        }
    }
    fn parent(&self, index: u32) -> Option<u32> {
        self.nodes
            .get(usize::try_from(index).ok()?)
            .and_then(|n| n.parent)
    }
    fn children(&self, index: u32, max: u16) -> Vec<u32> {
        let Ok(i) = usize::try_from(index) else {
            return Vec::new();
        };
        let Some(n) = self.nodes.get(i) else {
            return Vec::new();
        };
        let mut v = n.children.clone();
        v.truncate(usize::from(max));
        v
    }
}

/// The small JSON reader for the fixture's flat
/// `{i,p,role,states,tag,class,name,text,id}` objects (a missing `role` is a role-less node). The
/// host crate has no JSON dependency, and the fixture is a test input: parse only its schema.
struct Json<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Json<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.bytes.get(self.pos) {
            if !b.is_ascii_whitespace() {
                break;
            }
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn expect(&mut self, want: u8) {
        self.skip_ws();
        assert_eq!(self.take(), Some(want), "fixture JSON at byte {}", self.pos);
    }

    fn string(&mut self) -> String {
        self.expect(b'"');
        let mut out = Vec::new();
        loop {
            match self.take().expect("unterminated fixture string") {
                b'"' => break,
                b'\\' => match self.take().expect("escaped fixture character") {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    other => panic!("unsupported fixture escape \\{}", char::from(other)),
                },
                b => out.push(b),
            }
        }
        String::from_utf8(out).expect("fixture string UTF-8")
    }

    fn integer(&mut self) -> i64 {
        self.skip_ws();
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.bytes.get(self.pos).is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .expect("fixture number")
            .parse()
            .expect("fixture integer")
    }
}

fn nonempty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

#[derive(Default)]
struct RawNode {
    i: u32,
    p: Option<u32>,
    role: Option<u16>,
    states: u64,
    tag: Option<String>,
    class: Option<String>,
    name: Option<String>,
    dom_id: Option<String>,
}

/// Loads `tests/web/telegram/rnd-fixture.json`, the sanitized Web A tree with contiguous indices:
/// a group of two messages (one with a quote and a title leaf, one voice message with
/// play/canvas/transcribe/duration), two rows in selection mode, shown and hidden selection
/// toolbars, menus, header info/profile, and the live Gecko shapes (static @mention anchor,
/// pruned Audio wrapper, count span). The tests also mutate this loaded tree to drive transitions.
fn parse_fixture(text: &str) -> Fixture {
    let mut json = Json::new(text);
    let mut raw = Vec::new();
    json.expect(b'[');
    loop {
        match json.peek().expect("fixture array") {
            b']' => {
                json.expect(b']');
                break;
            }
            b'{' => {
                json.expect(b'{');
                let mut node = RawNode::default();
                let mut parent = -1i64;
                loop {
                    let key = json.string();
                    json.expect(b':');
                    match key.as_str() {
                        "i" => {
                            node.i = u32::try_from(json.integer()).expect("fixture node index");
                        }
                        "p" => parent = json.integer(),
                        "role" => {
                            node.role = Some(u16::try_from(json.integer()).expect("fixture role"));
                        }
                        "states" => {
                            node.states = u64::try_from(json.integer()).expect("fixture states");
                        }
                        "tag" => node.tag = nonempty(json.string()),
                        "class" => node.class = nonempty(json.string()),
                        "name" => node.name = nonempty(json.string()),
                        "text" => {
                            let _ = json.string();
                        }
                        "id" => node.dom_id = nonempty(json.string()),
                        other => panic!("unknown fixture key {other}"),
                    }
                    match json.peek().expect("fixture object") {
                        b',' => json.expect(b','),
                        b'}' => {
                            json.expect(b'}');
                            break;
                        }
                        other => panic!("unexpected fixture token {other}"),
                    }
                }
                node.p = (parent >= 0).then(|| u32::try_from(parent).expect("fixture parent"));
                raw.push(node);
            }
            other => panic!("unexpected fixture token {other}"),
        }
        match json.peek().expect("fixture array") {
            b',' => json.expect(b','),
            b']' => {
                json.expect(b']');
                break;
            }
            other => panic!("unexpected fixture token {other}"),
        }
    }
    let mut f = Fixture::default();
    for raw in raw {
        let idx = u32::try_from(f.nodes.len()).expect("fixture length");
        assert_eq!(raw.i, idx, "fixture node indices must be contiguous");
        if let Some(parent) = raw.p {
            assert!(parent < idx, "fixture parent {parent} of {idx}");
            f.nodes[usize::try_from(parent).unwrap()].children.push(idx);
        }
        f.nodes.push(Node {
            role: raw.role,
            states: raw.states,
            name: raw.name,
            tag: raw.tag,
            class: raw.class,
            dom_id: raw.dom_id,
            parent: raw.p,
            children: Vec::new(),
        });
    }
    f
}

fn fixture() -> Fixture {
    parse_fixture(include_str!("../../../tests/web/telegram/rnd-fixture.json"))
}

fn assert_on(ops: &[Effect], node: u32, group: u16) -> Option<Value> {
    ops.iter().find_map(|e| match e {
        Effect::Assert {
            target: gorca_plugin_host::host::Target::Node(n),
            group: g,
            value,
            ..
        } if *n == node && *g == group => Some(value.clone()),
        _ => None,
    })
}

fn assert_msg(ops: &[Effect], node: u32, group: u16, key: &str) -> bool {
    matches!(
        assert_on(ops, node, group),
        Some(Value::Msg { id, .. }) if id == key
    )
}

fn assert_text(ops: &[Effect], node: u32, group: u16, want: &str) -> bool {
    matches!(
        assert_on(ops, node, group),
        Some(Value::Text(t)) if t == want
    )
}

/// The last existence effect for `node` (`Some(true)` hidden, `Some(false)` unhidden), if any.
fn hidden(ops: &[Effect], node: u32) -> Option<bool> {
    ops.iter().rev().find_map(|e| match e {
        Effect::Hide {
            target: gorca_plugin_host::host::Target::Node(n),
            hide,
        } if *n == node => Some(*hide),
        _ => None,
    })
}

fn telegram_perms() -> Perms {
    Perms::READ_NAMES
        | Perms::READ_ATTRIBUTES
        | Perms::CONTRIBUTE_FACTS
        | Perms::STRUCTURE
        | Perms::OFFER_ACTIONS
        | Perms::ACT
        | Perms::WEB_EVENTS
        | Perms::POINTER
}

fn derive_effects(
    x: &mut PluginExec,
    fixture: &Fixture,
    epoch: u64,
    batches: &[(u32, u16)],
) -> Vec<Effect> {
    let nodes: Vec<DirtyNode> = batches
        .iter()
        .map(|&(index, watch)| DirtyNode {
            index,
            watch,
            cause: 0,
        })
        .collect();
    let job = DeriveJob {
        plugin: 0,
        job: 1,
        slot_epoch: 0,
        interactive: false,
        epoch,
        nodes,
        view: Arc::new(fixture.clone()),
        grant: gorca_plugin_host::limits::FuelGrant::for_time(B1_BACKGROUND, KAPPA_PROVISIONAL),
        queued_at: Instant::now(),
    };
    match x.run(&job) {
        PluginReply::Done { effects, .. } => effects,
        reply => panic!("derive did not finish: {reply:?}"),
    }
}

fn toggle_step() -> VStep {
    VStep::Activate(VActivate {
        target: VTarget::Host,
        intent: ActivateIntent::Toggle,
        verify: Some(VerifySpec {
            kind: VerifyKind::State,
            within_ms: 300,
        }),
    })
}

fn select_offer(ops: &[Effect], node: u32) -> Option<&VActionData> {
    ops.iter().find_map(|e| match e {
        Effect::VActionOffer { node: n, action } if *n == node && action.id == 3 => Some(action),
        _ => None,
    })
}

fn selection_retracted(ops: &[Effect], node: u32) -> bool {
    ops.iter().any(|e| {
        matches!(
            e,
            Effect::Retract {
                target: gorca_plugin_host::host::Target::Node(n),
                group: 6,
            } if *n == node
        )
    })
}

#[test]
fn the_telegram_guest_derives_the_rnd_rules_from_the_sanitized_tree() {
    let (_engine, loaded, _dir) = env();
    let mut x = PluginExec::new(loaded, telegram_perms(), TrustTier::FirstParty, 16);
    let f = fixture();
    let batches: &[(u32, u16)] = &[
        (2, 3),   // quote message row
        (14, 3),  // voice message row
        (24, 3),  // selected row
        (25, 3),  // unselected row in selection mode
        (4, 18),  // quote block
        (6, 14),  // title leaf inside the quote: must NOT become a link
        (13, 14), // title leaf outside the quote: a sender link
        (22, 24), // transcribe button
        (26, 19), // shown toolbar
        (29, 19), // hidden toolbar
        (30, 20), // header menu
        (32, 17), // context menu
        (34, 21), // portal menu
        (35, 22), // chat header info
        (37, 23), // RightColumn profile
        (38, 13), // @mention anchor (static text, no href)
        (39, 3),  // live voice message row (pruned Audio wrapper)
        (44, 24), // live transcribe button under content-inner
        (45, 25), // selection toolbar count span
        (46, 26), // Web A's decorative selection control
        (48, 26), // a real checkbox exposed by an engine instead
        (49, 13), // href-less mention whose anchor has an empty name and a text child
        (51, 26), // a real button carrying the selection-control class
        (52, 26), // a real link carrying the selection-control class
        (53, 26), // role-less decorative selection-control node
        (54, 26), // generic node with a click action
    ];
    let effects = derive_effects(&mut x, &f, 1, batches);

    // 1. Message menu is not primary; messages keep ListItem; selection state is Select On/Off.
    assert_eq!(assert_on(&effects, 2, 0), Some(Value::Code(34)));
    assert_eq!(assert_on(&effects, 24, 6), Some(Value::Code(2)));
    assert_eq!(assert_on(&effects, 25, 6), Some(Value::Code(1)));
    assert!(
        effects
            .iter()
            .all(|e| !matches!(e, Effect::VActionOffer { node, .. } if *node == 2)),
        "plain message content must not offer a primary action"
    );

    // 2. Voice message: audio action offered on the Audio container with the play button Sub;
    // transcribe button named.
    let audio_offer = effects.iter().find_map(|e| match e {
        Effect::VActionOffer { node, action } if *node == 17 => Some(action),
        _ => None,
    });
    let audio = audio_offer.expect("audio vaction offered");
    assert_eq!(audio.label_id, "vact-play-audio");
    assert!(audio.primary);
    assert_eq!(audio.steps, vec![VStep::Invoke(VTarget::Sub(18), 0)]);
    assert!(assert_msg(&effects, 22, 1, "transcribe-voice"));

    // 3. Links: the quote's inner title is not a link; the message title leaf is.
    assert_eq!(assert_on(&effects, 6, 0), None);
    assert_eq!(assert_on(&effects, 13, 0), Some(Value::Code(31)));

    // 4. Toolbar: named toolbar while shown, hidden through the existence patch otherwise.
    assert_eq!(assert_on(&effects, 26, 0), Some(Value::Code(73)));
    assert!(assert_msg(&effects, 26, 1, "selection-toolbar"));
    assert_eq!(hidden(&effects, 26), Some(false));
    assert_eq!(hidden(&effects, 29), Some(true));
    assert_eq!(assert_on(&effects, 29, 0), None);
    assert_eq!(assert_on(&effects, 29, 1), None);

    // Menus: context, header and portal menus are menus with names.
    for (node, name) in [(30, "menu-header"), (32, "menu-message"), (34, "menu")] {
        assert_eq!(assert_on(&effects, node, 0), Some(Value::Code(40)));
        assert!(assert_msg(&effects, node, 1, name), "menu {node}");
    }

    // 5. Quote: blockquote with a readable name.
    assert_eq!(assert_on(&effects, 4, 0), Some(Value::Code(7)));
    assert!(assert_msg(&effects, 4, 1, "reply-quote"));

    // Chat header info opens the profile; RightColumn is a named complementary landmark.
    assert_eq!(assert_on(&effects, 35, 0), Some(Value::Code(8)));
    assert!(assert_msg(&effects, 35, 1, "chat-info"));
    assert_eq!(assert_on(&effects, 37, 0), Some(Value::Code(15)));
    assert!(assert_msg(&effects, 37, 1, "chat-profile"));

    // 6. Selection mode: each row keeps Select On/Off and offers one stable non-destructive
    // selection action, shown as a virtual checkbox on the real host row, activated through the
    // source ladder and verified by the published state; the label never flips.
    let selected = select_offer(&effects, 24).expect("selected row toggle");
    assert_eq!(selected.kind, 11);
    assert_eq!(selected.label_id, "vact-select-message");
    assert!(selected.primary);
    assert!(selected.show_checkbox, "selection is a virtual checkbox");
    assert!(!selected.show_button);
    assert_eq!(selected.steps, vec![toggle_step()]);
    let unselected = select_offer(&effects, 25).expect("unselected row toggle");
    assert_eq!(unselected.label_id, "vact-select-message");
    assert_eq!(unselected.steps, vec![toggle_step()]);
    assert!(
        select_offer(&effects, 2).is_none(),
        "no selection action outside selection mode"
    );
    assert!(
        effects.iter().all(|e| !matches!(
            e,
            Effect::VActionOffer { node, .. } if *node == 46 || *node == 48
        )),
        "the decorative selection control and a native checkbox get no offered action"
    );

    // The count span Gecko exposes in place of the pruned toolbar container is a live status and
    // keeps the client's own localized count name.
    assert_eq!(assert_on(&effects, 45, 0), Some(Value::Code(63)));
    assert_eq!(assert_on(&effects, 45, 1), None);

    // 7. Selection controls: Web A's decorative div (and its svg child) as well as a role-less or
    // click-less generic node are hidden, while real controls (checkbox, button, link, clickable
    // generic) are kept; an empty engine checkbox is named, a named button/link keeps its name.
    assert_eq!(hidden(&effects, 46), Some(true));
    assert_eq!(assert_on(&effects, 46, 0), None);
    assert_eq!(assert_on(&effects, 46, 1), None);
    assert!(
        effects.iter().all(|e| !matches!(
            e,
            Effect::Hide {
                target: gorca_plugin_host::host::Target::Node(47),
                ..
            }
        )),
        "the svg icon inside the hidden div is never touched on its own"
    );
    assert_eq!(hidden(&effects, 48), Some(false));
    assert_eq!(assert_on(&effects, 48, 0), None);
    assert!(assert_msg(&effects, 48, 1, "vact-select-message"));
    assert_eq!(hidden(&effects, 51), Some(false));
    assert_eq!(assert_on(&effects, 51, 0), None);
    assert_eq!(assert_on(&effects, 51, 1), None);
    assert_eq!(hidden(&effects, 52), Some(false));
    assert_eq!(assert_on(&effects, 52, 0), None);
    assert_eq!(assert_on(&effects, 52, 1), None);
    assert_eq!(hidden(&effects, 53), Some(true));
    assert_eq!(hidden(&effects, 54), Some(false));
    assert_eq!(assert_on(&effects, 54, 0), None);
    assert_eq!(assert_on(&effects, 54, 1), None);

    // 8. Live Gecko shapes: the @mention static anchor becomes a link; an anchor with an empty
    // observed name gets its text run as the link name; the voice message offers play on
    // content-inner (the pruned Audio wrapper's live host) and names the transcribe button.
    assert_eq!(assert_on(&effects, 38, 0), Some(Value::Code(31)));
    assert_eq!(assert_on(&effects, 49, 0), Some(Value::Code(31)));
    assert!(assert_text(&effects, 49, 1, "@bob"));
    let live_audio = effects
        .iter()
        .find_map(|e| match e {
            Effect::VActionOffer { node, action } if *node == 41 => Some(action),
            _ => None,
        })
        .expect("live audio vaction on content-inner");
    assert_eq!(live_audio.label_id, "vact-play-audio");
    assert_eq!(live_audio.steps, vec![VStep::Invoke(VTarget::Sub(42), 0)]);
    assert!(assert_msg(&effects, 44, 1, "transcribe-voice"));
}

#[test]
fn selection_mode_transitions_toggle_offers_and_retract() {
    let (_engine, loaded, _dir) = env();
    let mut x = PluginExec::new(loaded, telegram_perms(), TrustTier::FirstParty, 16);
    let mut f = fixture();
    let selected = f.by_class_exact("Message message-list-item is-in-selection-mode is-selected");
    let plain = f.by_class_exact("Message message-list-item first-in-group has-reply");
    let checkbox_step = vec![toggle_step()];

    // Selected row in selection mode: Select On, one stable checkbox action on the host row.
    let ops = derive_effects(&mut x, &f, 1, &[(selected, 3)]);
    assert_eq!(assert_on(&ops, selected, 6), Some(Value::Code(2)));
    let action = select_offer(&ops, selected).expect("selected row toggle");
    assert_eq!(action.kind, 11);
    assert_eq!(action.label_id, "vact-select-message");
    assert!(action.primary);
    assert!(action.show_checkbox);
    assert!(!action.show_button);
    assert_eq!(action.steps, checkbox_step);

    // Toggle selected -> unselected: the real row state changes, the label and the action stay
    // the same (checked/not checked is carried by Select, not by renaming the control).
    f.set_class(selected, "Message message-list-item is-in-selection-mode");
    let ops = derive_effects(&mut x, &f, 2, &[(selected, 3)]);
    assert_eq!(assert_on(&ops, selected, 6), Some(Value::Code(1)));
    assert!(!selection_retracted(&ops, selected));
    let action = select_offer(&ops, selected).expect("unselected row toggle");
    assert_eq!(action.label_id, "vact-select-message");
    assert!(action.primary);
    assert!(action.show_checkbox);
    assert_eq!(action.steps, checkbox_step);

    // Toggle unselected -> selected again.
    f.set_class(
        selected,
        "Message message-list-item is-in-selection-mode is-selected",
    );
    let ops = derive_effects(&mut x, &f, 3, &[(selected, 3)]);
    assert_eq!(assert_on(&ops, selected, 6), Some(Value::Code(2)));
    assert_eq!(
        select_offer(&ops, selected)
            .expect("selected row toggle")
            .label_id,
        "vact-select-message"
    );

    // Exit selection mode: retract Select and do not offer a stale select action. The core drops
    // the previous token's vaction when the re-derive no longer offers it.
    f.set_class(selected, "Message message-list-item");
    let ops = derive_effects(&mut x, &f, 4, &[(selected, 3)]);
    assert_eq!(assert_on(&ops, selected, 6), None);
    assert!(
        selection_retracted(&ops, selected),
        "exit must retract Select"
    );
    assert!(select_offer(&ops, selected).is_none());
    assert_eq!(assert_on(&ops, selected, 0), Some(Value::Code(34)));

    // Enter and leave selection mode through an ancestor class while the row's own class is
    // unchanged: the row is selectable and offers the click action only while the ancestor says so.
    f.set_class(0, "is-in-selection-mode");
    let ops = derive_effects(&mut x, &f, 5, &[(plain, 3)]);
    assert_eq!(assert_on(&ops, plain, 6), Some(Value::Code(1)));
    assert_eq!(
        select_offer(&ops, plain)
            .expect("ancestor mode select")
            .label_id,
        "vact-select-message"
    );
    f.set_class(0, "");
    let ops = derive_effects(&mut x, &f, 6, &[(plain, 3)]);
    assert!(selection_retracted(&ops, plain));
    assert!(select_offer(&ops, plain).is_none());
}

#[test]
fn toolbar_visibility_and_count_transitions_update_derived_state() {
    let (_engine, loaded, _dir) = env();
    let mut x = PluginExec::new(loaded, telegram_perms(), TrustTier::FirstParty, 16);
    let mut f = fixture();
    let toolbar = f.by_class_exact("MessageSelectToolbar with-composer shown");

    // Shown: named toolbar and not hidden.
    let ops = derive_effects(&mut x, &f, 1, &[(toolbar, 19)]);
    assert_eq!(assert_on(&ops, toolbar, 0), Some(Value::Code(73)));
    assert!(assert_msg(&ops, toolbar, 1, "selection-toolbar"));
    assert_eq!(hidden(&ops, toolbar), Some(false));

    // Hidden: the existence patch hides the toolbar and its controls, no role or name is stated.
    f.set_class(toolbar, "MessageSelectToolbar with-composer hidden");
    let ops = derive_effects(&mut x, &f, 2, &[(toolbar, 19)]);
    assert_eq!(hidden(&ops, toolbar), Some(true));
    assert_eq!(assert_on(&ops, toolbar, 0), None);
    assert_eq!(assert_on(&ops, toolbar, 1), None);

    // Shown again: the toolbar is unhidden, its role and name return.
    f.set_class(toolbar, "MessageSelectToolbar with-composer shown");
    let ops = derive_effects(&mut x, &f, 3, &[(toolbar, 19)]);
    assert_eq!(hidden(&ops, toolbar), Some(false));
    assert_eq!(assert_on(&ops, toolbar, 0), Some(Value::Code(73)));
    assert!(assert_msg(&ops, toolbar, 1, "selection-toolbar"));

    // The real count span stays a live status when its localized count text changes; the plugin
    // does not overwrite the client's name.
    let count = f.by_class_exact("MessageSelectToolbar-count");
    let ops = derive_effects(&mut x, &f, 4, &[(count, 25)]);
    assert_eq!(assert_on(&ops, count, 0), Some(Value::Code(63)));
    assert_eq!(assert_on(&ops, count, 1), None);
    f.nodes[usize::try_from(count).unwrap()].name = Some("2 messages selected".to_owned());
    let ops = derive_effects(&mut x, &f, 5, &[(count, 25)]);
    assert_eq!(assert_on(&ops, count, 0), Some(Value::Code(63)));
    assert_eq!(assert_on(&ops, count, 1), None);
}

#[test]
fn telegram_manifest_keeps_action_button_quote_jump_and_menu_watches() {
    let manifest = parse_manifest(include_str!("../../../plugins/telegram-web/manifest.toml"))
        .expect("telegram manifest");
    assert_eq!(manifest.manifest_version, 4, "manifest v4 for WIT 0.12");
    assert!(manifest.offer_kinds.contains(&11), "select action kind");
    assert!(
        manifest
            .offer_effects
            .contains(&gorca_plugin_host::package::StepKind::Activate),
        "the selection checkbox step needs the activate effect"
    );

    // The message menu is an explicit virtual button after the message content, never the
    // message's Enter primary; it targets the real wrapper and awaits the real menu item.
    let message_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 3)
        .expect("message watch");
    assert!(message_watch.matches(Some("div"), Some("Message message-list-item"), None));
    let menu_action = manifest
        .vaction_rows
        .iter()
        .find(|r| r.on == VActionOn::Watch(3) && r.id == 1)
        .expect("message menu action");
    assert_eq!(menu_action.kind, 2);
    assert!(!menu_action.primary);
    assert_eq!(menu_action.show, ShowRow::Button);
    assert_eq!(
        menu_action.steps,
        vec![
            VStepRow::Pointer(PointerRow {
                target: VTargetRow::Host,
                button: ButtonRow::Right,
                clicks: 1,
                aim: AimRow::Centre,
            }),
            VStepRow::Await(AwaitRow {
                selector: 11,
                within_ms: 800,
            }),
            VStepRow::Focus(VTargetRow::Awaited),
        ]
    );

    // The reply/quote block is a primary action invoking the host's real `click` action.
    let quote_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 18)
        .expect("quote watch");
    assert_eq!(quote_watch.class.as_deref(), Some("EmbeddedMessage"));
    assert!(quote_watch.matches(Some("div"), Some("EmbeddedMessage no-selection"), None));
    let jump = manifest
        .vaction_rows
        .iter()
        .find(|r| r.on == VActionOn::Watch(18) && r.id == 1)
        .expect("quote jump action");
    assert_eq!(jump.kind, 4);
    assert!(jump.primary);
    assert_eq!(jump.steps, vec![VStepRow::Invoke(VTargetRow::Host, 0)]);

    // Menus are mapped while their real container is in the client tree. Closing a popup
    // unmounts it, so no derive call is made for a closed menu; the open watches are distinct
    // from the portal `Menu` watch and from the pruned count-span watch.
    let context_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 17)
        .expect("context menu watch");
    assert!(context_watch.matches(Some("div"), Some("MessageContextMenu"), None));
    assert!(!context_watch.matches(Some("div"), Some("MessageContextMenuClosed"), None));
    assert!(!context_watch.matches(Some("div"), Some(""), None));
    let header_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 20)
        .expect("header menu watch");
    assert!(header_watch.matches(Some("div"), Some("HeaderMenuContainer"), None));
    let portal_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 21)
        .expect("portal menu watch");
    assert!(portal_watch.matches(
        Some("div"),
        Some("Menu compact AttachMenu--menu fluid"),
        None
    ));
    let toolbar_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 19)
        .expect("toolbar watch");
    assert!(toolbar_watch.matches(
        Some("div"),
        Some("MessageSelectToolbar with-composer shown"),
        None
    ));
    assert!(!toolbar_watch.matches(Some("span"), Some("MessageSelectToolbar-count"), None));
    let count_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 25)
        .expect("count watch");
    assert!(count_watch.matches(Some("span"), Some("MessageSelectToolbar-count"), None));
    let control_watch = manifest
        .watches
        .iter()
        .find(|w| w.id == 26)
        .expect("selection control watch");
    assert!(control_watch.matches(Some("div"), Some("message-select-control"), None));
    // No fake action/button on a link or on the decorative control: mentions are links named by
    // the guest, and the select action lives on the real message row with a real host click.
    assert!(
        manifest
            .vaction_rows
            .iter()
            .all(|r| r.on != VActionOn::Watch(13)
                && r.on != VActionOn::Watch(26)
                && r.on != VActionOn::Watch(19)
                && r.on != VActionOn::Watch(25))
    );
    // Toolbar, its count and the real buttons/menus stay native: no synthetic toolbar, menu or
    // checkbox is declared in the manifest; the selection checkbox is a runtime guest offer on
    // the message row (watch 3 action id 3) only while selection mode is on.
    assert!(
        manifest
            .vaction_rows
            .iter()
            .all(|r| r.show != ShowRow::Checkbox)
    );
    assert!(
        manifest
            .vaction_rows
            .iter()
            .all(|r| r.on != VActionOn::Watch(3) || r.id != 3),
        "the selection checkbox is not a static manifest row"
    );
}
