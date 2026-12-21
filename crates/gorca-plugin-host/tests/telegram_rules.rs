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
use gorca_plugin_host::host::{Effect, VStep, VTarget, Value};
use gorca_plugin_host::instance::{DirtyNode, EngineOptions, Loaded, build_engine};
use gorca_plugin_host::limits::{B1_BACKGROUND, KAPPA_PROVISIONAL};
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

#[derive(Default)]
struct Node {
    role: u16,
    name: Option<String>,
    tag: Option<String>,
    class: Option<String>,
    dom_id: Option<String>,
    parent: Option<u32>,
    children: Vec<u32>,
}

#[derive(Default)]
struct Fixture {
    nodes: Vec<Node>,
}

impl Fixture {
    fn add(&mut self, parent: Option<u32>, role: u16, tag: &str, class: &str, name: &str) -> u32 {
        self.add_with_id(parent, role, tag, class, name, "")
    }

    fn add_with_id(
        &mut self,
        parent: Option<u32>,
        role: u16,
        tag: &str,
        class: &str,
        name: &str,
        dom_id: &str,
    ) -> u32 {
        let id = u32::try_from(self.nodes.len()).unwrap();
        self.nodes.push(Node {
            role,
            name: (!name.is_empty()).then(|| name.to_owned()),
            tag: (!tag.is_empty()).then(|| tag.to_owned()),
            class: (!class.is_empty()).then(|| class.to_owned()),
            dom_id: (!dom_id.is_empty()).then(|| dom_id.to_owned()),
            parent,
            children: Vec::new(),
        });
        if let Some(p) = parent {
            self.nodes[usize::try_from(p).unwrap()].children.push(id);
        }
        id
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
        self.nodes.get(usize::try_from(index).ok()?).map(|n| n.role)
    }
    fn states(&self, _index: u32) -> u64 {
        0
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

/// The sanitized Web A tree, with contiguous indices: a group of two messages (one with a quote
/// and a title leaf, one voice message with play/canvas/transcribe/duration), two rows in
/// selection mode, the shown and hidden selection toolbar, the menu containers, the chat header
/// info and the RightColumn profile panel.
fn fixture() -> Fixture {
    let mut f = Fixture::default();
    let root = f.add(None, 1, "div", "", "");
    let group = f.add(Some(root), 1, "div", "sender-group-container", "");
    let m1 = f.add(
        Some(group),
        1,
        "div",
        "Message message-list-item first-in-group has-reply",
        "",
    );
    let w1 = f.add(
        Some(m1),
        1,
        "div",
        "message-content-wrapper can-select-text",
        "",
    );
    let quote = f.add(Some(w1), 1, "div", "EmbeddedMessage no-selection", "");
    let qtext = f.add(Some(quote), 1, "div", "message-text", "");
    let qtitle = f.add(Some(qtext), 1, "div", "message-title", "");
    let qsender = f.add(Some(qtitle), 1, "span", "embedded-sender-wrapper", "");
    let qsender2 = f.add(Some(qsender), 1, "span", "embedded-sender", "");
    f.add(Some(qsender2), 81, "", "", "Alice Example");
    f.add(Some(qtext), 81, "", "", "quoted text");
    let body = f.add(Some(w1), 1, "div", "text-content clearfix with-meta", "");
    f.add(Some(body), 81, "", "", "reply text");
    // A real message title leaf outside the quote is still the sender link.
    f.add(Some(w1), 1, "div", "message-title", "Alice");
    let m2 = f.add(
        Some(group),
        1,
        "div",
        "Message message-list-item last-in-group",
        "",
    );
    let w2 = f.add(
        Some(m2),
        1,
        "div",
        "message-content-wrapper can-select-text",
        "",
    );
    let inner = f.add(Some(w2), 1, "div", "content-inner", "");
    let audio = f.add(Some(inner), 1, "div", "Audio", "");
    let play = f.add(
        Some(audio),
        8,
        "button",
        "Button toggle-play smaller primary round has-ripple",
        "Play",
    );
    let morph = f.add(Some(play), 1, "div", "play-pause-morph kEWAvOoF", "");
    f.add(Some(morph), 29, "canvas", "tlottie-canvas", "");
    f.add(Some(audio), 29, "canvas", "", "");
    let transcribe = f.add(Some(audio), 8, "button", "Button default primary", "");
    f.add(Some(audio), 81, "", "", "0:42");
    let sel_on = f.add(
        Some(root),
        1,
        "div",
        "Message message-list-item is-in-selection-mode is-selected",
        "",
    );
    let sel_off = f.add(
        Some(root),
        1,
        "div",
        "Message message-list-item is-in-selection-mode",
        "",
    );
    let toolbar = f.add(
        Some(root),
        1,
        "div",
        "MessageSelectToolbar with-composer shown",
        "",
    );
    f.add(
        Some(toolbar),
        8,
        "div",
        "Button HtxjjRCC default secondary round",
        "Delete",
    );
    f.add(
        Some(toolbar),
        8,
        "div",
        "Button HtxjjRCC default secondary round",
        "Copy",
    );
    let toolbar_hidden = f.add(
        Some(root),
        1,
        "div",
        "MessageSelectToolbar with-composer hidden",
        "",
    );
    let header_menu = f.add(Some(root), 1, "div", "HeaderMenuContainer", "");
    f.add(Some(header_menu), 42, "div", "MenuItem", "Select messages");
    let context = f.add(Some(root), 1, "div", "MessageContextMenu", "");
    f.add(Some(context), 42, "div", "MenuItem", "Select");
    f.add(
        Some(root),
        1,
        "div",
        "Menu compact AttachMenu--menu fluid",
        "",
    );
    let chat_info = f.add(Some(root), 1, "div", "chat-info-wrapper", "");
    f.add(
        Some(chat_info),
        8,
        "h3",
        "fullName _8IVW0azL",
        "Alice Example",
    );
    f.add_with_id(Some(root), 1, "div", "RightColumn", "", "RightColumn");
    // The watch is keyed by class, so the hidden toolbar has a distinct name for selection.
    let _ = (play, transcribe, sel_on, sel_off, toolbar_hidden);
    f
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

#[test]
fn the_telegram_guest_derives_the_rnd_rules_from_the_sanitized_tree() {
    let (_engine, loaded, _dir) = env();
    let perms = Perms::READ_NAMES
        | Perms::READ_ATTRIBUTES
        | Perms::CONTRIBUTE_FACTS
        | Perms::STRUCTURE
        | Perms::OFFER_ACTIONS
        | Perms::ACT
        | Perms::POINTER;
    let mut x = PluginExec::new(loaded, perms, TrustTier::FirstParty, 16);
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
    ];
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
        epoch: 1,
        nodes,
        view: Arc::new(f),
        grant: gorca_plugin_host::limits::FuelGrant::for_time(B1_BACKGROUND, KAPPA_PROVISIONAL),
        queued_at: Instant::now(),
    };
    let reply = x.run(&job);
    let PluginReply::Done { effects, .. } = reply else {
        panic!("derive did not finish: {reply:?}");
    };

    // 1. Message menu is not primary; messages keep ListItem; selection state is Select On/Off.
    assert_eq!(assert_on(&effects, 2, 0), Some(Value::Code(34)));
    assert_eq!(assert_on(&effects, 24, 6), Some(Value::Code(2)));
    assert_eq!(assert_on(&effects, 25, 6), Some(Value::Code(1)));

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

    // 4. Toolbar: named toolbar when shown, presentation when hidden.
    assert_eq!(assert_on(&effects, 26, 0), Some(Value::Code(73)));
    assert!(assert_msg(&effects, 26, 1, "selection-toolbar"));
    assert_eq!(assert_on(&effects, 29, 0), Some(Value::Code(93)));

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
}
