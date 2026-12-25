// SPDX-License-Identifier: GPL-3.0-or-later
//! Block C: `info.details`, `info.link_destination`, `info.focus_shortcut` and `gorca.quit`.

use super::*;
use gorca_mirror::ApplyOrigin;
use gorca_model::sem::{Group, GroupMask, SemEntry, SemFlags, SemText};

fn entry_node(
    n: u64,
    role: Role,
    name: &str,
    parent: Option<u64>,
    text: SemText,
    flags: SemFlags,
) -> Arc<NodeSnapshot> {
    let mut s = (*snap(n, role, name, parent)).clone();
    let e = SemEntry {
        name: Some(Arc::from(name)),
        sem: gorca_model::sem::Semantics {
            role: gorca_model::testing::sem_role(role),
            flags,
            text: Some(Arc::new(text)),
            ..Default::default()
        },
        known: GroupMask::EMPTY.with(Group::Role).with(Group::Name),
        ..Default::default()
    };
    s.sem_mut().entry = Some(Arc::new(e));
    Arc::new(s)
}

fn focus_nodes(f: &mut Fx, nodes: Vec<Arc<NodeSnapshot>>, focus: u64) {
    f.writer.apply(
        SnapshotBatch {
            nodes,
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(focus) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
}

fn has_quit(fx: &ReaderEffects) -> bool {
    fx.iter()
        .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::Quit)))
}

#[test]
fn info_link_destination_focus_shortcut_and_details_answer_from_the_entry() {
    let mut f = fixture();
    let target = entry_node(
        4,
        Role::StaticText,
        "More info",
        Some(2),
        SemText {
            description: Some(Arc::from("Detailed explanation")),
            ..SemText::default()
        },
        SemFlags::empty(),
    );
    let link = entry_node(
        3,
        Role::Link,
        "Docs",
        Some(2),
        SemText {
            description: Some(Arc::from("Long description")),
            link_destination: Some(Arc::from("https://example.com/docs")),
            key_shortcuts: Some(Arc::from("Alt+K")),
            details_target: Some(key(4)),
            ..SemText::default()
        },
        SemFlags::HAS_DETAILS,
    );
    let fallback = entry_node(
        6,
        Role::Button,
        "Fallback",
        Some(2),
        SemText {
            description: Some(Arc::from("Fallback details")),
            ..SemText::default()
        },
        SemFlags::empty(),
    );
    let bare = entry_node(
        5,
        Role::Button,
        "Bare",
        Some(2),
        SemText::default(),
        SemFlags::empty(),
    );
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Page", Some(1)),
            link,
            target,
            bare,
            fallback,
        ],
        3,
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoLinkDestination, 1)),
        ["https://example.com/docs"]
    );
    assert_eq!(spoken(&f.run(CoreCmd::InfoFocusShortcut, 1)), ["Alt+K"]);
    // The details target's description is preferred over the node's own.
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoDetails, 1)),
        ["Detailed explanation"]
    );
    // A node with only a description answers details with it.
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![entry_node(
                6,
                Role::Button,
                "Fallback",
                Some(2),
                SemText {
                    description: Some(Arc::from("Fallback details")),
                    ..SemText::default()
                },
                SemFlags::empty(),
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoDetails, 1)),
        ["Fallback details"]
    );
    // A node with none of the three answers each with its own message.
    f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoLinkDestination, 1)),
        ["no link destination"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoFocusShortcut, 1)),
        ["no keyboard shortcut"]
    );
    assert_eq!(spoken(&f.run(CoreCmd::InfoDetails, 1)), ["no details"]);
}

/// Every `info.*` command that can repeat node metadata; none may leak a secret canary.
fn assert_no_info_canaries(f: &mut Fx, canaries: &[&str]) {
    for cmd in [
        CoreCmd::InfoLinkDestination,
        CoreCmd::InfoFocusShortcut,
        CoreCmd::InfoDetails,
        CoreCmd::DebugNodeInfo,
    ] {
        let said = spoken(&f.run(cmd, 1)).join(" | ");
        for c in canaries {
            assert!(!said.contains(c), "{cmd:?} leaked {c:?}: {said:?}");
        }
    }
    for repeat in 1..=3 {
        let said = spoken(&f.run(CoreCmd::InfoWhereAmI, repeat)).join(" | ");
        assert!(!said.is_empty(), "repeat {repeat} says something");
        for c in canaries {
            assert!(
                !said.contains(c),
                "InfoWhereAmI repeat {repeat} leaked {c:?}: {said:?}"
            );
        }
    }
}

#[test]
fn the_new_info_commands_never_leak_a_secret_fields_value() {
    const VALUE: &str = "m7-secret-value-canary";
    const NAME: &str = "m7-secret-name-canary";
    const DESC: &str = "m7-secret-desc-canary";
    const LINK: &str = "https://secret.invalid/m7-link-canary";
    const SHORT: &str = "Ctrl+Alt+M7";
    const TARGET_NAME: &str = "m7-target-name-canary";
    const TARGET_DESC: &str = "m7-target-desc-canary";
    let canaries = [VALUE, NAME, DESC, LINK, SHORT, TARGET_NAME, TARGET_DESC];

    let mut f = fixture();
    let target = entry_node(
        4,
        Role::StaticText,
        TARGET_NAME,
        Some(2),
        SemText {
            description: Some(Arc::from(TARGET_DESC)),
            ..SemText::default()
        },
        SemFlags::empty(),
    );
    let mut pw = (*entry_node(
        3,
        Role::PasswordEntry,
        NAME,
        Some(2),
        SemText {
            description: Some(Arc::from(DESC)),
            link_destination: Some(Arc::from(LINK)),
            key_shortcuts: Some(Arc::from(SHORT)),
            details_target: Some(key(4)),
            ..SemText::default()
        },
        SemFlags::SECRET,
    ))
    .clone();
    pw.set_value(Some(gorca_model::Value::Text(Arc::from(VALUE))));
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Login", Some(1)),
            Arc::new(pw),
            target,
        ],
        3,
    );
    assert_no_info_canaries(&mut f, &canaries);

    // X-5 sensitive application / X-10 private window: the shared sticky secret mark on a
    // non-password node must withhold the same metadata, including record/web fallback values.
    let mut f = fixture();
    let target = entry_node(
        4,
        Role::StaticText,
        TARGET_NAME,
        Some(2),
        SemText {
            description: Some(Arc::from(TARGET_DESC)),
            ..SemText::default()
        },
        SemFlags::empty(),
    );
    let secret_node = (*entry_node(
        3,
        Role::Link,
        NAME,
        Some(2),
        SemText {
            description: Some(Arc::from(DESC)),
            link_destination: Some(Arc::from(LINK)),
            key_shortcuts: Some(Arc::from(SHORT)),
            details_target: Some(key(4)),
            ..SemText::default()
        },
        SemFlags::HAS_DETAILS,
    ))
    .clone()
    .force_secret();
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "Vault", None),
            snap(2, Role::Window, "Private", Some(1)),
            Arc::new(secret_node),
            target,
        ],
        3,
    );
    assert_no_info_canaries(&mut f, &canaries);
}

#[test]
fn info_link_destination_never_falls_back_to_a_secret_record_link() {
    const RECORD_LINK: &str = "https://record-secret.invalid/m7-link-canary";
    let mut f = fixture();
    let mut s = (*entry_node(
        3,
        Role::Link,
        "Secret link",
        Some(2),
        SemText::default(),
        SemFlags::SECRET,
    ))
    .clone();
    let mut rec = (**s.sem().rec.as_ref().expect("test source record")).clone();
    rec.link_destination = Some(Arc::from(RECORD_LINK));
    s.sem_mut().rec = Some(Arc::new(rec));
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Login", Some(1)),
            Arc::new(s),
        ],
        3,
    );
    let said = spoken(&f.run(CoreCmd::InfoLinkDestination, 1)).join(" | ");
    assert_eq!(said, "no link destination");
    assert!(!said.contains(RECORD_LINK));
}

#[test]
fn details_never_reads_a_secret_target_node() {
    const CANARY: &str = "m7-details-secret-canary";
    let mut f = fixture();
    let mut secret_target = (*entry_node(
        4,
        Role::StaticText,
        "Secret target",
        Some(2),
        SemText {
            description: Some(Arc::from("Secret target description")),
            ..SemText::default()
        },
        SemFlags::SECRET,
    ))
    .clone();
    secret_target.set_value(Some(gorca_model::Value::Text(Arc::from(CANARY))));
    let secret_target = Arc::new(secret_target);
    let link = entry_node(
        3,
        Role::Link,
        "Docs",
        Some(2),
        SemText {
            description: Some(Arc::from("Unrelated tooltip")),
            details_target: Some(key(4)),
            ..SemText::default()
        },
        SemFlags::HAS_DETAILS,
    );
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Page", Some(1)),
            link,
            secret_target,
        ],
        3,
    );
    let said = spoken(&f.run(CoreCmd::InfoDetails, 1)).join(" | ");
    assert_eq!(said, "details are unavailable");
    assert!(!said.contains(CANARY));
    assert!(!said.contains("Secret target description"));
    assert!(!said.contains("Secret target"));
    assert!(!said.contains("Unrelated tooltip"));
}

#[test]
fn details_uses_has_details_for_real_nodes_without_a_resolved_target() {
    let mut f = fixture();
    let target = entry_node(
        4,
        Role::StaticText,
        "More info",
        Some(2),
        SemText {
            description: Some(Arc::from("Detailed explanation")),
            ..SemText::default()
        },
        SemFlags::empty(),
    );
    let with_tooltip = entry_node(
        3,
        Role::Link,
        "Details link",
        Some(2),
        SemText {
            description: Some(Arc::from("Unrelated tooltip")),
            ..SemText::default()
        },
        SemFlags::HAS_DETAILS,
    );
    let bare_details = entry_node(
        5,
        Role::Button,
        "Bare details",
        Some(2),
        SemText::default(),
        SemFlags::HAS_DETAILS,
    );
    let plain = entry_node(
        6,
        Role::Button,
        "Plain",
        Some(2),
        SemText::default(),
        SemFlags::empty(),
    );
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Page", Some(1)),
            with_tooltip,
            target,
            bare_details,
            plain,
        ],
        3,
    );
    // A real `aria-details` node whose relation target is not resolved must not answer "no
    // details", and must not speak its own unrelated tooltip/description as the details.
    let said = spoken(&f.run(CoreCmd::InfoDetails, 1)).join(" | ");
    assert_eq!(said, "details are unavailable");
    assert!(!said.contains("Unrelated tooltip"));
    assert!(!said.contains("no details"));
    for n in [5, 6] {
        f.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
            f.now,
        );
        f.reader.handle(ReaderMsg::Timer, f.now);
        let said = spoken(&f.run(CoreCmd::InfoDetails, 1)).join(" | ");
        if n == 5 {
            assert_eq!(said, "details are unavailable");
            assert!(!said.contains("no details"));
        } else {
            assert_eq!(said, "no details");
        }
    }
}

#[test]
fn gorca_quit_confirms_once_and_requests_a_clean_daemon_stop_on_the_second_press() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::GorcaQuit, 1);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    assert!(!has_quit(&fx), "one press never quits: {fx:?}");
    let fx = f.run(CoreCmd::GorcaQuit, 2);
    assert_eq!(spoken(&fx), ["quitting gorca"]);
    assert!(
        has_quit(&fx),
        "the second press asks the daemon to quit: {fx:?}"
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, ReaderEffect::Daemon(DaemonRequest::LeaveSafeMode))),
        "quit is not the safe-mode restart path"
    );
}

#[test]
fn the_new_info_and_quit_messages_are_russian_in_russian() {
    let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
    let mut f = fixture();
    f.reader.cmd.file.speech.language = "ru".to_owned();
    f.reader.cmd.republish();
    assert_eq!(
        spoken(&f.run(CoreCmd::GorcaQuit, 1)),
        ["нажмите ещё раз для выхода"]
    );
    assert_eq!(spoken(&f.run(CoreCmd::GorcaQuit, 2)), ["выход из gorca"]);
    focus_nodes(
        &mut f,
        vec![
            snap(1, Role::Application, "App", None),
            snap(2, Role::Window, "Окно", Some(1)),
            entry_node(
                3,
                Role::Button,
                "Кнопка",
                Some(2),
                SemText::default(),
                SemFlags::empty(),
            ),
        ],
        3,
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoLinkDestination, 1)),
        ["нет адреса ссылки"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoFocusShortcut, 1)),
        ["нет сочетания клавиш"]
    );
    assert_eq!(
        spoken(&f.run(CoreCmd::InfoDetails, 1)),
        ["нет подробностей"]
    );
}

/// A real `InputLane` over the shipped NVDA keymap and Focus grabs, to drive `gorca.quit`
/// with actual key events and timing.
struct QuitLane {
    lane: gorca_input_api::InputLane,
    t0: Instant,
}

impl QuitLane {
    fn new(t0: Instant) -> Self {
        use gorca_input_api::{GrabView, InputLane, KeysymTable, LaneLinks, StaticResolver};
        let loaded = gorca_config::load(
            Some("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n"),
            &gorca_config::Presets::builtin(),
        );
        let c = crate::commands::compile(
            &loaded,
            &crate::commands::PlatformFacts::default(),
            &StaticResolver,
        );
        let (commands, exact) = crate::commands::chord_grabs(
            &c.keymap,
            gorca_input_api::ModeKind::Focus,
            &KeysymTable::us(),
        );
        let keys = crate::mode::ModeKeys {
            modifiers: c.keymap.modifiers.clone(),
            commands,
            exact,
            ..crate::mode::ModeKeys::default()
        };
        let set = crate::mode::Mode::Focus.grab_set(&keys);
        let links = LaneLinks::new();
        links.keymap.store(Arc::new(c.keymap));
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(set),
            wanted_gen: None,
            wanted: None,
        }));
        Self {
            lane: InputLane::new(links, Arc::new(gorca_rt::EpochCell::new()), t0),
            t0,
        }
    }

    /// Press gorca+q at `at_ms` and feed the resulting command to `reader` at the same time.
    /// Returns the reader effects and the lane's repeat count for the command.
    fn press_quit(&mut self, reader: &mut Reader, at_ms: u64) -> (ReaderEffects, u8) {
        use gorca_input_api::{KeyClass, KeyEvent, Modifiers, static_keycode, static_keysym};
        let mut fx = ReaderEffects::new();
        let mut repeat = 0;
        for (name, pressed, t) in [
            ("insert", true, at_ms),
            ("q", true, at_ms + 40),
            ("q", false, at_ms + 70),
            ("insert", false, at_ms + 100),
        ] {
            let ev = KeyEvent {
                keycode: static_keycode(name).expect("keycode"),
                keysym: static_keysym(name).expect("keysym"),
                unichar: if name == "q" { u32::from(b'q') } else { 0 },
                modifiers: Modifiers::empty(),
                pressed,
            };
            let at = self.t0 + Duration::from_millis(t);
            let out = self.lane.on_key(ev, at);
            if let KeyClass::Command(id) = out.intent.class
                && id == CoreCmd::GorcaQuit.id()
            {
                repeat = out.intent.repeat;
                fx.extend(reader.handle(ReaderMsg::Key(out.intent), at));
            }
        }
        (fx, repeat)
    }
}

#[test]
fn gorca_quit_slow_second_press_after_the_spoken_prompt_quits() {
    let mut f = fixture();
    let mut lane = QuitLane::new(f.now);
    let (fx, repeat) = lane.press_quit(&mut f.reader, 1000);
    assert_eq!(repeat, 1);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    assert!(!has_quit(&fx));
    // 2.6 s later — the prompt has finished and the lane's 500 ms multi-press window has long
    // expired (repeat is 1 again) — the Reader's own deadline still accepts the confirmation.
    let (fx, repeat) = lane.press_quit(&mut f.reader, 3600);
    assert_eq!(repeat, 1, "the input lane restarted the multi-press count");
    assert_eq!(spoken(&fx), ["quitting gorca"]);
    assert!(
        has_quit(&fx),
        "the second press inside the deadline quits: {fx:?}"
    );
}

#[test]
fn gorca_quit_confirmation_expires_and_another_command_disarms_it() {
    use gorca_input_api::{KeyClass, KeyEvent, Modifiers, static_keycode, static_keysym};
    let mut f = fixture();
    let mut lane = QuitLane::new(f.now);
    let (fx, _) = lane.press_quit(&mut f.reader, 1000);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    // Another command disarms the pending confirmation.
    let fx = f.run(CoreCmd::InfoWhereAmI, 1);
    assert!(!has_quit(&fx));
    let (fx, repeat) = lane.press_quit(&mut f.reader, 2500);
    assert_eq!(repeat, 1);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    assert!(!has_quit(&fx), "a disarmed confirmation must ask again");

    // Typing into the application between the two presses also disarms it.
    let mut f = fixture();
    let mut lane = QuitLane::new(f.now);
    let (fx, _) = lane.press_quit(&mut f.reader, 1000);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    let at = f.now + Duration::from_millis(1400);
    let out = lane.lane.on_key(
        KeyEvent {
            keycode: static_keycode("a").expect("keycode"),
            keysym: static_keysym("a").expect("keysym"),
            unichar: u32::from(b'a'),
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        at,
    );
    assert!(matches!(out.intent.class, KeyClass::PassToApp));
    let fx = f.reader.handle(ReaderMsg::Key(out.intent), at);
    assert!(!has_quit(&fx));
    let (fx, repeat) = lane.press_quit(&mut f.reader, 2500);
    assert_eq!(repeat, 1);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    assert!(!has_quit(&fx), "a typed key disarms the quit confirmation");

    // Expiry: the default deadline is longer than the prompt but finite.
    let mut f = fixture();
    let mut lane = QuitLane::new(f.now);
    let (fx, _) = lane.press_quit(&mut f.reader, 1000);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    let after = 1000
        + u64::try_from(crate::commands::handlers::QUIT_CONFIRM_TIMEOUT.as_millis())
            .unwrap_or(5000)
        + 500;
    let (fx, repeat) = lane.press_quit(&mut f.reader, after);
    assert_eq!(repeat, 1);
    assert_eq!(spoken(&fx), ["press again to quit"]);
    assert!(!has_quit(&fx), "an expired confirmation asks again");
}
