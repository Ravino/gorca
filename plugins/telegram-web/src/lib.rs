// SPDX-License-Identifier: MIT OR Apache-2.0
//! First-party plugin P-3, Telegram Web A and K (ADR-0026 section 2.8).
//!
//! * A chat row gets a computed name (title, unread count, preview, time) without the avatar's
//!   initials or its doubled label (study findings T2, T3).
//! * In an open Web A chat the message list is a `list` and each `div.Message` a `listitem`
//!   (own messages are described as "Your message"), the chat title is a level-1 heading, date
//!   separators are level-2 headings, and the chat list, message area and composer are landmarks.
//! * Reply/quote blocks are blockquotes with a jump action, menu containers are named menus,
//!   the selection toolbar is a named toolbar, selection state is the real `Select` fact of the
//!   message list item, and the voice-message transcribe button gets a name.
//!
//! All are facts about nodes the host calls `derive` for (the `[[watch]]` selectors of the
//! manifest); the result is a function of the rows handed over, nothing else (PF-1).

mod chat;
mod rules;

#[cfg(target_arch = "wasm32")]
mod guest {
    wit_bindgen::generate!({ path: "../../wit/gorca-ext-0.12", world: "app-module" });

    use super::chat::{Cell, chat_name, has_class};
    use super::rules as tg_rules;
    use exports::gorca::ext::{commands, reactor, rules, warmup};
    use gorca::ext::{facts, model, structure, types, vactions, vtypes};

    /// Registry codes (`gorca-model`): groups `role` 0, `name` 1, `description` 2, `select` 6,
    /// `level` 12; roles `blockquote` 7, `button` 8, `complementary` 15, `heading` 28,
    /// `link` 31, `list` 32, `listitem` 34, `menu` 40, `region` 53, `toolbar` 73,
    /// `status` 63.
    const GROUP_ROLE: u16 = 0;
    const GROUP_NAME: u16 = 1;
    const GROUP_DESCRIPTION: u16 = 2;
    const GROUP_SELECT: u16 = 6;
    const GROUP_LEVEL: u16 = 12;
    const ROLE_BLOCKQUOTE: u16 = 7;
    const ROLE_BUTTON: u16 = 8;
    const ROLE_COMPLEMENTARY: u16 = 15;
    const ROLE_HEADING: u16 = 28;
    const ROLE_LINK: u16 = 31;
    const ROLE_LIST: u16 = 32;
    const ROLE_LISTITEM: u16 = 34;
    const ROLE_MENU: u16 = 40;
    const ROLE_REGION: u16 = 53;
    const ROLE_STATUS: u16 = 63;
    const ROLE_TOOLBAR: u16 = 73;

    /// `ActionClass::Click` (registry code 0) of a connector `invoke` step.
    const ACTION_CLICK: u16 = 0;
    /// `VActKind::Activate` (registry code 1).
    const VACT_ACTIVATE: u8 = 1;
    /// `VActKind::Select` (registry code 11).
    const VACT_SELECT: u8 = 11;

    const WATCH_CHAT_A: u16 = 1;
    const WATCH_CHAT_K: u16 = 2;
    const WATCH_MESSAGE_A: u16 = 3;
    const WATCH_MESSAGES_A: u16 = 4;
    const WATCH_HEADER_A: u16 = 5;
    const WATCH_DATE_A: u16 = 6;
    const WATCH_DIVIDER_A: u16 = 7;
    const WATCH_DIVIDER_A2: u16 = 8;
    const WATCH_COMPOSER_A: u16 = 10;
    const WATCH_SENDER_A: u16 = 12;
    const WATCH_ENTITY_A: u16 = 13;
    const WATCH_TITLE_A: u16 = 14;
    const WATCH_CHAT_LIST_A: u16 = 15;
    const WATCH_CHAT_LIST_K: u16 = 16;
    const WATCH_MENU_A: u16 = 17;
    const WATCH_QUOTE_A: u16 = 18;
    const WATCH_SELECT_TOOLBAR_A: u16 = 19;
    const WATCH_HEADER_MENU_A: u16 = 20;
    const WATCH_MENU_PORTAL_A: u16 = 21;
    const WATCH_CHAT_INFO_A: u16 = 22;
    const WATCH_RIGHT_COLUMN_A: u16 = 23;
    const WATCH_BUTTON_A: u16 = 24;
    const WATCH_SELECT_COUNT_A: u16 = 25;
    const WATCH_SELECT_CONTROL_A: u16 = 26;

    struct Plugin;

    /// A message of the plugin's catalog (`i18n/*.msg`): the host resolves it in the UI language.
    fn msg_ref(id: &str) -> types::MsgRef {
        types::MsgRef {
            id: id.to_owned(),
            args: Vec::new(),
        }
    }

    fn class_of(n: u64) -> String {
        model::attr(n, "class").unwrap_or_default()
    }

    fn assert_node(n: u64, group: u16, value: types::PropValue) {
        facts::assert(
            facts::FactTarget::Node(n),
            group,
            &value,
            facts::Layer::Patch,
            900,
            None,
        );
    }

    fn assert_message(n: u64, group: u16, key: &str) {
        assert_node(n, group, types::PropValue::Message(msg_ref(key)));
    }

    /// Give a link an accessible name when the engine left it empty (Gecko's `a` without a
    /// href often has no name, only a text run): the text of its subtree. A link that already
    /// has a name is left alone, and the name never replaces visible text into a duplicate.
    fn link_name(n: u64) {
        let own = model::name(n);
        let nodes = model::subtree(n, 3, 16);
        let texts: Vec<String> = nodes
            .iter()
            .filter_map(|vn| vn.name.clone().or_else(|| vn.text.clone()))
            .collect();
        let parts: Vec<&str> = texts.iter().map(String::as_str).collect();
        if let Some(name) = tg_rules::link_text(own.as_deref(), &parts, 160) {
            assert_node(n, GROUP_NAME, types::PropValue::Text(name));
        }
    }

    /// An entity link of a message: a URL is a link by its href; an @mention (an anchor without
    /// one, static text for Gecko) becomes one.
    fn entity_link(n: u64) {
        if model::role(n) != Some(ROLE_LINK) {
            assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_LINK));
        }
        link_name(n);
    }

    /// True when `n` sits inside a reply/quote block (`EmbeddedMessage`): the quote's title and
    /// sender spans are not the message's sender link.
    fn in_embedded(n: u64) -> bool {
        let mut cur = Some(n);
        for _ in 0..=8 {
            let Some(x) = cur else {
                break;
            };
            if tg_rules::is_quote_class(&class_of(x)) {
                return true;
            }
            cur = model::parent(x);
        }
        false
    }

    /// A message title whose inner spans have no accessible object (Gecko): the title itself is
    /// the sender name (a leaf with its text run), so it is the link. A title that keeps a
    /// `sender-title` descendant is handled by that watch; a title inside a quote is not a link.
    fn title_leaf(n: u64) {
        if in_embedded(n) {
            return;
        }
        let kept = model::subtree(n, 6, 32).iter().any(|vn| {
            vn.node != n
                && has_class(
                    &model::attr(vn.node, "class").unwrap_or_default(),
                    "sender-title",
                )
        });
        if !kept {
            if model::role(n) != Some(ROLE_LINK) {
                assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_LINK));
            }
            link_name(n);
        }
    }

    fn sender_link(n: u64) {
        if !in_embedded(n) {
            assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_LINK));
            link_name(n);
        }
    }

    fn chat_row(n: u64) {
        let nodes = model::subtree(n, 6, 64);
        let mut cells: Vec<Cell> = Vec::with_capacity(nodes.len());
        for vn in &nodes {
            let class = model::attr(vn.node, "class").unwrap_or_default();
            let leaf = vn.child_count == 0;
            let text = if leaf {
                vn.name
                    .clone()
                    .or_else(|| vn.text.clone())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            cells.push(Cell {
                parent: vn.parent_index.map(usize::from),
                class,
                text,
            });
        }
        if let Some(name) = chat_name(&cells) {
            // A message of the plugin's catalog (`i18n/*.msg`): the host resolves it in the
            // UI language, so "unread" is not an English literal.
            let msg = types::MsgRef {
                id: name.key(),
                args: name.args(),
            };
            facts::assert(
                facts::FactTarget::Node(n),
                GROUP_NAME,
                &types::PropValue::Message(msg),
                facts::Layer::Patch,
                900,
                None,
            );
        }
    }

    fn heading(n: u64, level: u32) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_HEADING));
        assert_node(n, GROUP_LEVEL, types::PropValue::Number(level));
    }

    /// Nearest ancestor (within six hops) whose class marks Telegram's selection mode.
    fn ancestor_in_selection_mode(n: u64) -> bool {
        let mut cur = model::parent(n);
        for _ in 0..6 {
            let Some(x) = cur else {
                break;
            };
            if has_class(&class_of(x), "is-in-selection-mode") {
                return true;
            }
            cur = model::parent(x);
        }
        false
    }

    /// A voice message's play button: the first `button.toggle-play` in the message subtree,
    /// and its parent (`Audio` or the content wrapper) as the action host. The host must not be
    /// the whole Message: a message's Enter gesture belongs to its native content.
    fn offer_audio_action(n: u64) {
        let nodes = model::subtree(n, 5, 48);
        let Some(play) = nodes.iter().find(|vn| {
            vn.node != n
                && vn.role == ROLE_BUTTON
                && tg_rules::is_toggle_play(&model::attr(vn.node, "class").unwrap_or_default())
        }) else {
            return;
        };
        let Some(host) = play
            .parent_index
            .and_then(|i| nodes.get(usize::from(i)))
            .map(|vn| vn.node)
        else {
            return;
        };
        if host == n {
            return;
        }
        vactions::offer(
            facts::FactTarget::Node(host),
            &vtypes::Vaction {
                id: 1,
                label: msg_ref("vact-play-audio"),
                kind: VACT_ACTIVATE,
                primary: true,
                show: vtypes::ShowAs::Attached,
                steps: vec![vtypes::Step::Invoke((
                    vtypes::StepTarget::Sub(play.node),
                    ACTION_CLICK,
                ))],
            },
        );
    }

    /// In selection mode a click on the message toggles the row's real selected state
    /// (`is-selected`); Telegram Web A has no per-message checkbox/radio object (the
    /// `message-select-control` div is decorative, pointer-events: none and has no check state).
    /// Offer one stable, non-destructive selection action on the real host row (never the
    /// decorative control): kind Select, primary for Enter, `show = checkbox` so the core builds a
    /// virtual checkable mirroring the row's published `Select` state, and an `activate` step
    /// with intent Toggle verified by that state within 300 ms. The label never flips: checked
    /// state is carried by the state fact, not by renaming the control. Outside selection mode
    /// the action is not offered and the retracted `Select` dissolves the virtual checkable.
    fn offer_selection_action(n: u64) {
        vactions::offer(
            facts::FactTarget::Node(n),
            &vtypes::Vaction {
                id: 3,
                label: msg_ref("vact-select-message"),
                kind: VACT_SELECT,
                primary: true,
                show: vtypes::ShowAs::Checkbox,
                steps: vec![vtypes::Step::Activate(vtypes::ActivationStep {
                    target: vtypes::StepTarget::Host,
                    intent: vtypes::ActivateIntent::Toggle,
                    verify: Some(vtypes::VerifySpec {
                        kind: vtypes::VerifyKind::State,
                        within_ms: 300,
                    }),
                })],
            },
        );
    }

    /// The selection state of one message row: `Select` On/Off in selection mode and the
    /// checkbox selection action backed by the row's real activation; outside selection mode the
    /// plugin retracts `Select` and offers no action, so the virtual checkable dissolves.
    fn selection_state(n: u64) {
        let class = class_of(n);
        match tg_rules::selection_code(&class, ancestor_in_selection_mode(n)) {
            Some(code) => {
                assert_node(n, GROUP_SELECT, types::PropValue::Code(code));
                offer_selection_action(n);
            }
            None => facts::retract(
                facts::FactTarget::Node(n),
                GROUP_SELECT,
                facts::Layer::Patch,
            ),
        }
    }

    /// A message of the open chat is an item of the message list; an outgoing one (`own`) says so
    /// in its description, from the catalog. In selection mode the real selection state is the
    /// `Select` fact (On/Off) plus a select action backed by the row's real click; outside it the
    /// plugin's `Select` fact is retracted.
    fn message_row(n: u64) {
        let class = class_of(n);
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_LISTITEM));
        if has_class(&class, "own") {
            assert_message(n, GROUP_DESCRIPTION, "own-message");
        }
        selection_state(n);
        offer_audio_action(n);
    }

    /// A `.message-select-control` node: Web A's decorative div with an icon has no role, no
    /// check state and no action of its own, so hide it from browse/quick nav/review (the row
    /// carries `Select` and the select action). A real interactive control (button, link,
    /// checkbox/radio/switch, menu item, text box) or any node with a click action or focus is
    /// kept; an empty-named check control or button is named with the selection label.
    fn selection_control(n: u64) {
        let role = model::role(n);
        let states = model::states(n);
        if tg_rules::decorative_select_control(role, states) {
            facts::hide(facts::FactTarget::Node(n));
        } else {
            facts::unhide(facts::FactTarget::Node(n));
            let selection_role =
                role.is_some_and(|r| tg_rules::is_native_check_role(r) || r == ROLE_BUTTON);
            if selection_role && model::name(n).unwrap_or_default().trim().is_empty() {
                assert_message(n, GROUP_NAME, "vact-select-message");
            }
        }
    }

    /// A landmark: `role` with a name from the catalog.
    fn landmark(n: u64, role: u16, name: &str) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(role));
        assert_message(n, GROUP_NAME, name);
    }

    /// The message list is an open-ended list (a window of the history: ADR-0030 RL-2); its parent
    /// (the message area: the list and, below it, the composer's footer) is the "Messages" region.
    fn message_list(n: u64) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_LIST));
        assert_message(n, GROUP_NAME, "messages-list");
        structure::set_extent(facts::FactTarget::Node(n), structure::Extent::OpenEnded);
        if let Some(area) = model::parent(n) {
            landmark(area, ROLE_REGION, "messages");
        }
    }

    /// A virtual chat-list container: no role change (owner decision follow-up 8), only the
    /// open-ended extent so the core never speaks a window count if it is a list.
    fn chat_list(n: u64) {
        structure::set_extent(facts::FactTarget::Node(n), structure::Extent::OpenEnded);
    }

    /// The chat's title in the header (an `h3.fullName` that is a direct child of the chat view,
    /// with `role=button` instead of a heading role) is the page's first-level heading. The
    /// chat-list rows' titles are deeper, below `a.ListItem-button`, and are never touched here.
    fn chat_header(n: u64) {
        for vn in model::subtree(n, 1, 24) {
            let class = model::attr(vn.node, "class").unwrap_or_default();
            if has_class(&class, "fullName") {
                heading(vn.node, 1);
                return;
            }
        }
    }

    /// A menu container: role `menu` with a catalog name so the core's generic menu rules
    /// announce it (ADR-0028 L3/VA-TG1).
    fn menu(n: u64, name: &str) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_MENU));
        assert_message(n, GROUP_NAME, name);
    }

    /// A reply/quote block: blockquote semantics with a readable name; its quoted sender and text
    /// remain the children. The manifest vaction on this watch invokes the host's click action.
    fn quote_block(n: u64) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_BLOCKQUOTE));
        assert_message(n, GROUP_NAME, "reply-quote");
    }

    /// The selection toolbar: a named toolbar while `shown`; otherwise hidden through the
    /// existence patch (its subtree and buttons leave browse, quick nav and review) instead of a
    /// presentation role that leaves the real controls reachable.
    fn selection_toolbar(n: u64) {
        let class = class_of(n);
        if tg_rules::toolbar_shown(&class) {
            facts::unhide(facts::FactTarget::Node(n));
            assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_TOOLBAR));
            assert_message(n, GROUP_NAME, "selection-toolbar");
        } else {
            facts::hide(facts::FactTarget::Node(n));
        }
    }

    /// The selection count of the selection toolbar. Gecko prunes the toolbar container from
    /// AT-SPI and exposes only this span (a generic section whose name is the client's own
    /// localized count); make it a status so count changes are announced as a live status.
    fn selection_count(n: u64) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_STATUS));
    }

    /// The chat header info opens the chat profile side panel: a button with a readable name.
    fn chat_info(n: u64) {
        assert_node(n, GROUP_ROLE, types::PropValue::Code(ROLE_BUTTON));
        assert_message(n, GROUP_NAME, "chat-info");
    }

    /// The unnamed transcribe button of a voice message (`div.Button.default.primary` next to
    /// `button.toggle-play`) gets a name; no synthetic node.
    fn transcribe_button(n: u64) {
        let class = class_of(n);
        if !tg_rules::transcribe_candidate(&class) || tg_rules::is_toggle_play(&class) {
            return;
        }
        if !model::name(n).unwrap_or_default().trim().is_empty() {
            return;
        }
        let Some(parent) = model::parent(n) else {
            return;
        };
        let has_play = model::subtree(parent, 3, 32).iter().any(|vn| {
            vn.node != n
                && vn.role == ROLE_BUTTON
                && tg_rules::is_toggle_play(&model::attr(vn.node, "class").unwrap_or_default())
        });
        if has_play {
            assert_message(n, GROUP_NAME, "transcribe-voice");
        }
    }

    impl rules::Guest for Plugin {
        fn attach(_ctx: rules::RuleCtx) {}

        fn derive(_ctx: rules::RuleCtx, batch: Vec<rules::Dirty>) {
            for d in batch {
                match d.watch {
                    WATCH_CHAT_A | WATCH_CHAT_K => chat_row(d.node),
                    WATCH_SENDER_A => sender_link(d.node),
                    WATCH_ENTITY_A => entity_link(d.node),
                    WATCH_TITLE_A => title_leaf(d.node),
                    WATCH_MESSAGE_A => message_row(d.node),
                    WATCH_MESSAGES_A => message_list(d.node),
                    WATCH_CHAT_LIST_A | WATCH_CHAT_LIST_K => chat_list(d.node),
                    WATCH_COMPOSER_A => landmark(d.node, ROLE_REGION, "composer"),
                    WATCH_HEADER_A => chat_header(d.node),
                    WATCH_DATE_A | WATCH_DIVIDER_A | WATCH_DIVIDER_A2 => heading(d.node, 2),
                    WATCH_MENU_A => menu(d.node, "menu-message"),
                    WATCH_QUOTE_A => quote_block(d.node),
                    WATCH_SELECT_TOOLBAR_A => selection_toolbar(d.node),
                    WATCH_HEADER_MENU_A => menu(d.node, "menu-header"),
                    WATCH_MENU_PORTAL_A => menu(d.node, "menu"),
                    WATCH_CHAT_INFO_A => chat_info(d.node),
                    WATCH_RIGHT_COLUMN_A => landmark(d.node, ROLE_COMPLEMENTARY, "chat-profile"),
                    WATCH_BUTTON_A => transcribe_button(d.node),
                    WATCH_SELECT_COUNT_A => selection_count(d.node),
                    WATCH_SELECT_CONTROL_A => selection_control(d.node),
                    _ => {}
                }
            }
        }

        fn removed(_nodes: Vec<types::NodeRef>) {}
    }

    impl commands::Guest for Plugin {
        fn run(_id: u32, _ctx: commands::CmdCtx) {}
    }

    impl reactor::Guest for Plugin {
        fn deliver(_id: u32, _r: reactor::Reply) {}
        fn tick(_token: u32) {}
        fn settings_changed(_keys: Vec<String>) {}
    }

    impl warmup::Guest for Plugin {
        fn warm(_kind: u8) {}
    }

    export!(Plugin);
}
