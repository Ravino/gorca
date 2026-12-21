#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::single_range_in_vec_init,
    clippy::reversed_empty_ranges,
    clippy::cast_possible_truncation,
    clippy::default_trait_access,
    clippy::assertions_on_constants
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! Mapping onto the gorca model, source profile, privacy and the ADR-0014 section 13 test matrix.

mod common;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;

use common::*;
use gorca_fuse::{PrimarySlot, Profile, QuirkSet, Rules, parse_inexpressible, parse_pi};
use gorca_model::event::Politeness;
use gorca_model::sem::{
    Avail, Check, Current as SemCurrent, Expand, GridPos, Group, Invalid, Live, NameFrom, Notes,
    Orientation as SemOrientation, Popup, PosSrc, Press, Relevant, RoleSource, Select, SemFlags,
    SemRole, SetPos, Sort as SemSort,
};
use gorca_model::{
    AppId, ChildList, ConnectorId, Freshness, Ifaces, LocalId, NodeCaps, NodeKey, PropMask, Rect,
    Role, StateSet, Value, WebEngine, is_secret_node,
};
use gorca_sem_accesskit::roles::{all_contract_roles, is_contract_role};
use gorca_sem_accesskit::{
    AccessKitCaps, Current, DerivedEvent, Expanded, INEXPRESSIBLE, LivePoliteness, LiveProps,
    LiveRelevant, NameFromKind, NodeId, NodeProps, NodeUpdate, Orientation, PI,
    PRIVATE_WINDOW_DETECTION, PROFILE_NAME, PopupKind, QUIRKS, STATE_COLLAPSED, STATE_DISABLED,
    STATE_EXPANDED, STATE_FOCUSABLE, STATE_HIDDEN, STATE_INVALID, STATE_MIXED, STATE_READ_ONLY,
    STATE_REQUIRED, STATE_SELECTABLE, STATE_SELECTED, STATE_TOGGLED, STATE_VISITED, Sort, TextData,
    TextDiff, TextLine, Toggled, TreeId, TreeInfo, TreeState, TreeUpdate, ValueData, WindowInfo,
    ifaces_of, is_secret_view, mapped_check, mapped_expand, mapped_press, mapped_select,
    model_role, model_value, node_snapshot, normalise, profile_tables, raw_role_hash, role_of,
    state_set_of, web_engine_of_toolkit,
};

fn full_update(tree: u64, root: u64, nodes: Vec<NodeUpdate>) -> TreeUpdate {
    TreeUpdate::new(Some(tree_info(tree, root, true)), nodes)
}

fn node(id: u64, role: &str) -> NodeUpdate {
    NodeUpdate::new(NodeId(id), role)
}

fn mapped(n: NodeUpdate) -> (gorca_model::sem::SrcRecord, StateSet, Ifaces) {
    let mut st = TreeState::new();
    let u = full_update(1, 1, vec![n]);
    st.apply(&u, &limits()).expect("mapped node");
    let view = st.node(TreeId(1), NodeId(1)).expect("view");
    (normalise(&view), state_set_of(&view), ifaces_of(&view))
}

#[test]
fn role_table_covers_contract_roles_and_documents_unmapped_roles() {
    let b = role_of("button");
    assert_eq!(b.role, Role::Button);
    assert_eq!(b.sem_role, SemRole::Button);
    assert!(!b.unmapped && b.pressable && !b.checkable && !b.selectable);
    assert!(!b.text_field && !b.multiline && !b.secret && !b.level);
    assert!(b.notes.is_empty());
    assert!(b.takes_name_from_content());

    let tb = role_of("toggle_button");
    assert_eq!(tb.role, Role::ToggleButton);
    assert_eq!(tb.sem_role, SemRole::Button);
    assert!(tb.pressable && !tb.checkable);

    let cb = role_of("check_box");
    assert_eq!(cb.role, Role::CheckBox);
    assert_eq!(cb.sem_role, SemRole::Checkbox);
    assert!(cb.checkable && !cb.pressable && !cb.text_field);

    let rb = role_of("radio_button");
    assert_eq!(rb.role, Role::RadioButton);
    assert_eq!(rb.sem_role, SemRole::Radio);
    assert!(rb.checkable);

    let sw = role_of("switch");
    assert_eq!(sw.role, Role::Switch);
    assert_eq!(sw.sem_role, SemRole::Switch);
    assert!(sw.checkable);

    let ti = role_of("text_input");
    assert_eq!(ti.role, Role::TextEntry);
    assert_eq!(ti.sem_role, SemRole::TextBox);
    assert!(ti.text_field && !ti.multiline);

    let mti = role_of("multiline_text_input");
    assert_eq!(mti.role, Role::TextEntry);
    assert_eq!(mti.sem_role, SemRole::TextBox);
    assert!(mti.text_field && mti.multiline);

    let si = role_of("search_input");
    assert_eq!(si.role, Role::TextEntry);
    assert_eq!(si.sem_role, SemRole::SearchBox);
    assert!(si.text_field);

    let pw = role_of("password_input");
    assert_eq!(pw.role, Role::PasswordEntry);
    assert_eq!(pw.sem_role, SemRole::PasswordBox);
    assert!(pw.text_field && pw.secret);

    let h = role_of("heading");
    assert_eq!(h.role, Role::Heading);
    assert_eq!(h.sem_role, SemRole::Heading);
    assert!(h.level);

    let tree_item = role_of("tree_item");
    assert_eq!(tree_item.role, Role::TreeItem);
    assert_eq!(tree_item.sem_role, SemRole::TreeItem);
    assert!(tree_item.selectable && tree_item.level);

    let list_item = role_of("list_item");
    assert_eq!(list_item.role, Role::ListItem);
    assert_eq!(list_item.sem_role, SemRole::ListItem);
    assert!(list_item.selectable && !list_item.level);

    let slider = role_of("slider");
    assert_eq!(slider.role, Role::Slider);
    assert_eq!(slider.sem_role, SemRole::Slider);
    assert!(!slider.text_field);

    let w = role_of("window");
    assert_eq!(w.role, Role::Window);
    assert_eq!(w.sem_role, SemRole::Window);
    assert!(!w.takes_name_from_content());

    assert_eq!(model_role("button"), Role::Button);
    assert_eq!(model_role("nope"), Role::Unknown);
    assert_eq!(raw_role_hash("button"), raw_role_hash("button"));
    assert_ne!(raw_role_hash("button"), raw_role_hash("link"));

    for name in [
        "text_run",
        "inline_text_box",
        "color_well",
        "mathml_fraction",
        "graphics_object",
        "embedded_object",
    ] {
        let info = role_of(name);
        assert_eq!(info.role, Role::Unknown, "{name}");
        assert_eq!(info.sem_role, SemRole::Unknown, "{name}");
        assert!(info.unmapped, "{name}");
        assert!(info.notes.contains(Notes::UNMAPPED_ENGINE_ROLE), "{name}");
        assert!(is_contract_role(name), "{name}");
    }
    let unknown = role_of("definitely_not_a_role");
    assert_eq!(unknown.role, Role::Unknown);
    assert_eq!(unknown.sem_role, SemRole::Unknown);
    assert!(unknown.unmapped);
    assert!(!is_contract_role("definitely_not_a_role"));

    let all = all_contract_roles();
    assert!(all.windows(2).all(|w| w[0] < w[1]));
    assert!(all.contains(&"multiline_text_input"));
    assert!(all.contains(&"text_run"));
}

#[test]
fn state_mapping_helpers_are_role_dependent() {
    let default = NodeProps::default();
    let cb = role_of("check_box");
    assert_eq!(mapped_check(cb, 0, &default), Check::Off);
    assert_eq!(mapped_check(cb, STATE_TOGGLED, &default), Check::On);
    assert_eq!(mapped_check(cb, STATE_MIXED, &default), Check::Mixed);
    let mut on = default.clone();
    on.toggled = Some(Toggled::On);
    assert_eq!(mapped_check(cb, 0, &on), Check::On);
    let mut off = default.clone();
    off.toggled = Some(Toggled::Off);
    assert_eq!(mapped_check(cb, STATE_TOGGLED, &off), Check::Off);
    let mut mixed = default.clone();
    mixed.toggled = Some(Toggled::Mixed);
    assert_eq!(mapped_check(cb, STATE_TOGGLED, &mixed), Check::Mixed);

    let tb = role_of("toggle_button");
    assert_eq!(
        mapped_check(tb, STATE_TOGGLED, &default),
        Check::NotCheckable
    );
    // An intrinsic toggle button always has a pressed state: off when nothing says otherwise.
    assert_eq!(mapped_press(tb, 0, &default), Press::Off);
    assert_eq!(mapped_press(tb, 0, &off), Press::Off);
    assert_eq!(mapped_press(tb, 0, &on), Press::On);
    assert_eq!(mapped_press(tb, STATE_TOGGLED, &default), Press::On);
    assert_eq!(mapped_press(tb, 0, &mixed), Press::Mixed);
    // A plain button carries no pressed state unless toggled/TOGGLED/MIXED is carried.
    let btn = role_of("button");
    assert_eq!(mapped_press(btn, 0, &default), Press::NotToggle);
    assert_eq!(mapped_press(btn, 0, &off), Press::Off);
    assert_eq!(mapped_press(btn, 0, &on), Press::On);
    assert_eq!(mapped_press(btn, STATE_TOGGLED, &default), Press::On);
    assert_eq!(mapped_press(btn, STATE_MIXED, &default), Press::Mixed);
    let default_btn = role_of("default_button");
    assert_eq!(mapped_press(default_btn, 0, &default), Press::NotToggle);
    let menu_item = role_of("menu_item");
    assert_eq!(mapped_press(menu_item, 0, &default), Press::NotToggle);
    let ti = role_of("text_input");
    assert_eq!(mapped_press(ti, STATE_TOGGLED, &default), Press::NotToggle);

    assert_eq!(mapped_expand(0, &default), Expand::NotExpandable);
    assert_eq!(mapped_expand(STATE_EXPANDED, &default), Expand::Expanded);
    assert_eq!(mapped_expand(STATE_COLLAPSED, &default), Expand::Collapsed);
    assert_eq!(
        mapped_expand(STATE_EXPANDED | STATE_COLLAPSED, &default),
        Expand::Expanded
    );
    let mut exp = default.clone();
    exp.expanded = Some(Expanded::Expanded);
    assert_eq!(mapped_expand(0, &exp), Expand::Expanded);
    let mut col = default.clone();
    col.expanded = Some(Expanded::Collapsed);
    assert_eq!(mapped_expand(0, &col), Expand::Collapsed);

    let li = role_of("list_item");
    assert_eq!(mapped_select(li, 0), Select::Off);
    assert_eq!(mapped_select(li, STATE_SELECTED), Select::On);
    assert_eq!(mapped_select(btn, 0), Select::NotSelectable);
    assert_eq!(mapped_select(btn, STATE_SELECTABLE), Select::Off);
    assert_eq!(
        mapped_select(btn, STATE_SELECTABLE | STATE_SELECTED),
        Select::On
    );
}

#[test]
fn plain_button_and_toggle_button_press_semantics() {
    let mut plain = node(1, "button");
    plain.label = Some("Submit".into());
    let (rec, states, _) = mapped(plain);
    assert_eq!(rec.sem.role, SemRole::Button);
    assert_eq!(rec.sem.press, Press::NotToggle);
    assert!(!states.contains(StateSet::PRESSED));

    let mut toggle_off = node(1, "toggle_button");
    toggle_off.label = Some("Bold".into());
    let (rec, states, _) = mapped(toggle_off);
    assert_eq!(rec.sem.role, SemRole::Button);
    assert_eq!(rec.sem.press, Press::Off);
    assert!(!states.contains(StateSet::PRESSED));

    let mut toggle_on = node(1, "toggle_button");
    toggle_on.label = Some("Italic".into());
    toggle_on.props.toggled = Some(Toggled::On);
    let (rec, states, _) = mapped(toggle_on);
    assert_eq!(rec.sem.press, Press::On);
    assert!(states.contains(StateSet::PRESSED));

    let mut toggle_state = node(1, "toggle_button");
    toggle_state.states = STATE_TOGGLED;
    let (rec, states, _) = mapped(toggle_state);
    assert_eq!(rec.sem.press, Press::On);
    assert!(states.contains(StateSet::PRESSED));

    let mut explicit_plain = node(1, "button");
    explicit_plain.props.toggled = Some(Toggled::Off);
    let (rec, states, _) = mapped(explicit_plain);
    assert_eq!(rec.sem.press, Press::Off);
    assert!(!states.contains(StateSet::PRESSED));
}

#[test]
fn normalise_maps_semantic_groups_flags_known_mask_and_dom_id() {
    let mut n = node(1, "text_input");
    n.label = Some("Name".into());
    n.description = Some("Your name".into());
    n.value = Some(ValueData::Text("Ada".into()));
    n.accessible_id = Some("id-name".into());
    n.states = STATE_FOCUSABLE | STATE_REQUIRED;
    n.props.placeholder = Some("Your name".into());
    n.props.keyshortcuts = Some("Alt+N".into());
    n.props.role_description = Some("entry".into());
    n.props.level = Some(2);
    n.props.name_from = Some(NameFromKind::Author);
    n.props.orientation = Some(Orientation::Vertical);
    n.props.sort = Some(Sort::Ascending);
    n.props.current = Some(Current::Page);
    let (rec, states, ifaces) = mapped(n);
    assert_eq!(rec.sem.role, SemRole::TextBox);
    assert_eq!(rec.sem.check, Check::NotCheckable);
    assert_eq!(rec.sem.press, Press::NotToggle);
    assert_eq!(rec.sem.expand, Expand::NotExpandable);
    assert_eq!(rec.sem.select, Select::NotSelectable);
    assert_eq!(rec.sem.current, SemCurrent::Page);
    assert_eq!(rec.sem.invalid, Invalid::No);
    assert_eq!(rec.sem.popup, Popup::No);
    assert_eq!(rec.sem.avail, Avail::Enabled);
    assert_eq!(rec.sem.orientation, SemOrientation::Vertical);
    assert_eq!(rec.sem.sort, SemSort::Ascending);
    assert_eq!(rec.sem.level, 2);
    assert_eq!(rec.sem.pos, None);
    assert_eq!(rec.sem.grid, None);
    assert_eq!(rec.sem.live, None);
    assert_eq!(rec.sem.name_from, NameFrom::Author);
    assert!(rec.sem.flags.contains(SemFlags::REQUIRED));
    assert!(rec.sem.flags.contains(SemFlags::FOCUSABLE));
    assert!(rec.sem.flags.contains(SemFlags::EDITABLE));
    assert!(!rec.sem.flags.contains(SemFlags::SECRET));
    assert_eq!(rec.name.as_deref(), Some("Name"));
    let text = rec.sem.text.as_deref().expect("rare text");
    assert_eq!(text.description.as_deref(), Some("Your name"));
    assert_eq!(text.placeholder.as_deref(), Some("Your name"));
    assert_eq!(text.key_shortcuts.as_deref(), Some("Alt+N"));
    assert_eq!(text.role_description.as_deref(), Some("entry"));
    assert_eq!(text.value_text, None);
    for g in [
        Group::Role,
        Group::Name,
        Group::Description,
        Group::Check,
        Group::Press,
        Group::Expand,
        Group::Select,
        Group::Invalid,
        Group::Popup,
        Group::Avail,
        Group::Flags,
        Group::NameFrom,
        Group::Current,
        Group::Sort,
        Group::Orientation,
        Group::Level,
        Group::RoleDescription,
        Group::Placeholder,
        Group::KeyShortcuts,
    ] {
        assert!(rec.known.has(g), "{g:?} should be known");
    }
    for g in [
        Group::Live,
        Group::SetPos,
        Group::Grid,
        Group::ValueText,
        Group::ErrorText,
    ] {
        assert!(!rec.known.has(g), "{g:?} should be unknown");
    }
    assert_eq!(rec.dom_id.as_deref(), Some("id-name"));
    assert_eq!(rec.role_source, RoleSource::Engine);
    assert_eq!(rec.raw_role, raw_role_hash("text_input"));
    assert!(rec.tag.is_empty());
    assert_eq!(rec.class, None);
    assert_eq!(rec.aria_role, None);
    assert!(rec.notes.is_empty());
    assert!(states.contains(StateSet::FOCUSABLE));
    assert!(states.contains(StateSet::REQUIRED));
    assert!(states.contains(StateSet::EDITABLE));
    assert!(states.contains(StateSet::ENABLED));
    assert!(states.contains(StateSet::SHOWING | StateSet::VISIBLE));
    assert!(!states.contains(StateSet::DISABLED));
    assert_eq!(ifaces, Ifaces::TEXT | Ifaces::EDITABLE_TEXT | Ifaces::VALUE);
    assert_eq!(
        model_value(&ValueData::Text("Ada".into())),
        Some(Value::Text(Arc::<str>::from("Ada")))
    );
    assert_eq!(model_value(&ValueData::Text(String::new())), None);
    assert_eq!(
        model_value(&ValueData::Range {
            current: 4.0,
            min: 0.0,
            max: 10.0,
            step: Some(1.0)
        }),
        Some(Value::Range {
            current: 4.0,
            min: 0.0,
            max: 10.0
        })
    );
}

#[test]
fn normalise_maps_values_grid_positions_live_and_property_derived_groups() {
    let mut n = node(1, "grid_cell");
    n.states = STATE_SELECTABLE | STATE_INVALID | STATE_HIDDEN;
    n.value = Some(ValueData::Range {
        current: 4.0,
        min: 0.0,
        max: 10.0,
        step: None,
    });
    n.props.orientation = Some(Orientation::Horizontal);
    n.props.level = Some(3);
    n.props.pos_in_set = Some(2);
    n.props.set_size = Some(5);
    n.props.row = Some(1);
    n.props.column = Some(2);
    n.props.row_span = Some(2);
    n.props.column_span = Some(3);
    n.props.sort = Some(Sort::Descending);
    n.props.current = Some(Current::Location);
    n.props.invalid = Some(gorca_sem_accesskit::InvalidKind::Spelling);
    n.props.has_popup = Some(PopupKind::Dialog);
    n.props.expanded = Some(Expanded::Collapsed);
    n.props.multiselectable = Some(true);
    let (rec, states, ifaces) = mapped(n);
    assert_eq!(rec.sem.role, SemRole::GridCell);
    assert_eq!(rec.sem.select, Select::Off);
    assert_eq!(rec.sem.invalid, Invalid::Spelling);
    assert_eq!(rec.sem.popup, Popup::Dialog);
    assert_eq!(rec.sem.expand, Expand::Collapsed);
    assert_eq!(rec.sem.orientation, SemOrientation::Horizontal);
    assert_eq!(rec.sem.sort, SemSort::Descending);
    assert_eq!(rec.sem.current, SemCurrent::Location);
    assert_eq!(rec.sem.level, 3);
    assert_eq!(
        rec.sem.pos,
        Some(SetPos {
            pos: 2,
            size: NonZeroU32::new(5),
            src: PosSrc::Author
        })
    );
    assert_eq!(
        rec.sem.grid,
        Some(GridPos {
            row: 1,
            col: 2,
            row_span: 2,
            col_span: 3
        })
    );
    assert_eq!(
        rec.sem
            .text
            .as_deref()
            .and_then(|t| t.value_text.as_deref()),
        Some("4")
    );
    assert!(rec.known.has(Group::ValueText));
    assert!(rec.known.has(Group::SetPos));
    assert!(rec.known.has(Group::Grid));
    assert!(rec.known.has(Group::Orientation));
    assert!(rec.known.has(Group::Level));
    assert!(!rec.known.has(Group::Live));
    assert!(rec.sem.flags.contains(SemFlags::MULTISELECTABLE));
    assert!(states.contains(StateSet::SELECTABLE));
    assert!(states.contains(StateSet::INVALID));
    assert!(states.contains(StateSet::HAS_POPUP));
    assert!(states.contains(StateSet::COLLAPSED));
    assert!(!states.contains(StateSet::SHOWING));
    assert!(!states.contains(StateSet::VISIBLE));
    // HIDDEN clears showing/visible; availability still reads ENABLED (no DISABLED bit).
    assert!(states.contains(StateSet::ENABLED));
    assert!(!states.contains(StateSet::DISABLED));
    assert_eq!(ifaces, Ifaces::SELECTION | Ifaces::VALUE);

    // Grid defaults and set-size normalization.
    let mut n = node(1, "row");
    n.props.row = Some(5);
    n.props.pos_in_set = Some(1);
    n.props.set_size = Some(0);
    let (rec, _, _) = mapped(n);
    assert_eq!(
        rec.sem.grid,
        Some(GridPos {
            row: 5,
            col: 0,
            row_span: 1,
            col_span: 1
        })
    );
    assert_eq!(
        rec.sem.pos,
        Some(SetPos {
            pos: 1,
            size: None,
            src: PosSrc::Author
        })
    );
    assert!(rec.known.has(Group::SetPos));
    assert!(rec.known.has(Group::Grid));

    // Explicit value_text wins over the range fallback.
    let mut n = node(1, "slider");
    n.value = Some(ValueData::Range {
        current: 7.0,
        min: 0.0,
        max: 10.0,
        step: None,
    });
    n.props.value_text = Some("seven".into());
    let (rec, _, _) = mapped(n);
    assert_eq!(
        rec.sem
            .text
            .as_deref()
            .and_then(|t| t.value_text.as_deref()),
        Some("seven")
    );

    // Live region mapping and LIVE_OFF.
    let mut n = node(1, "status");
    n.label = Some("Status".into());
    n.props.live = Some(LiveProps {
        politeness: LivePoliteness::Assertive,
        atomic: true,
        relevant: LiveRelevant {
            additions: true,
            removals: false,
            text: true,
        },
        root: false,
    });
    let (rec, _, _) = mapped(n);
    assert_eq!(
        rec.sem.live,
        Some(Live {
            politeness: Politeness::Assertive,
            atomic: true,
            relevant: Relevant::ADDITIONS | Relevant::TEXT,
            root: false
        })
    );
    assert!(rec.known.has(Group::Live));
    assert!(!rec.sem.flags.contains(SemFlags::LIVE_OFF));
    assert_eq!(
        rec.sem
            .text
            .as_deref()
            .and_then(|t| t.value_text.as_deref()),
        None
    );

    let mut n = node(1, "status");
    n.label = Some("Status".into());
    n.props.live = Some(LiveProps {
        politeness: LivePoliteness::Off,
        atomic: false,
        relevant: LiveRelevant::default(),
        root: false,
    });
    let (rec, _, _) = mapped(n);
    assert_eq!(rec.sem.live, None);
    assert!(rec.sem.flags.contains(SemFlags::LIVE_OFF));
    assert!(rec.known.has(Group::Live));
}

#[test]
fn normalise_maps_role_dependent_flags_disabled_readonly_multiline_secret() {
    let mut n = node(1, "check_box");
    n.label = Some("Accept".into());
    n.states = STATE_TOGGLED | STATE_FOCUSABLE | STATE_DISABLED;
    n.props.toggled = Some(Toggled::Mixed);
    let (rec, states, ifaces) = mapped(n);
    assert_eq!(rec.sem.check, Check::Mixed);
    assert_eq!(rec.sem.press, Press::NotToggle);
    assert_eq!(rec.sem.avail, Avail::Disabled);
    assert_eq!(rec.sem.name_from, NameFrom::Content);
    assert!(rec.sem.flags.contains(SemFlags::FOCUSABLE));
    assert!(!rec.sem.flags.contains(SemFlags::EDITABLE));
    assert!(states.contains(StateSet::MIXED));
    assert!(!states.contains(StateSet::CHECKED));
    assert!(states.contains(StateSet::DISABLED));
    assert!(!states.contains(StateSet::ENABLED));
    assert!(states.contains(StateSet::SHOWING | StateSet::VISIBLE));
    assert!(ifaces.is_empty());

    // Toggle button maps toggled to press, not check.
    let mut n = node(1, "toggle_button");
    n.label = Some("Bold".into());
    n.states = STATE_TOGGLED;
    let (rec, states, _ifaces) = mapped(n);
    assert_eq!(rec.sem.check, Check::NotCheckable);
    assert_eq!(rec.sem.press, Press::On);
    assert!(states.contains(StateSet::PRESSED));
    assert!(!states.contains(StateSet::CHECKED));

    // Disabled on a non-disableable role is NotApplicable.
    let mut n = node(1, "paragraph");
    n.states = STATE_DISABLED;
    let (rec, _, _) = mapped(n);
    assert_eq!(rec.sem.avail, Avail::NotApplicable);

    // Read-only text input: known READ_ONLY, no EDITABLE.
    let mut n = node(1, "text_input");
    n.label = Some("Name".into());
    n.states = STATE_FOCUSABLE | STATE_READ_ONLY;
    let (rec, states, ifaces) = mapped(n);
    assert!(rec.sem.flags.contains(SemFlags::READ_ONLY));
    assert!(!rec.sem.flags.contains(SemFlags::EDITABLE));
    assert_eq!(rec.sem.name_from, NameFrom::Author);
    assert!(states.contains(StateSet::READ_ONLY));
    assert!(!states.contains(StateSet::EDITABLE));
    assert!(ifaces.contains(Ifaces::TEXT));
    assert!(!ifaces.contains(Ifaces::EDITABLE_TEXT));
    assert!(!ifaces.contains(Ifaces::VALUE));

    // Multiline role sets MULTILINE and EDITABLE without a state bit.
    let mut n = node(1, "multiline_text_input");
    n.label = Some("Notes".into());
    let (rec, states, ifaces) = mapped(n);
    assert!(rec.sem.flags.contains(SemFlags::MULTILINE));
    assert!(rec.sem.flags.contains(SemFlags::EDITABLE));
    assert!(states.contains(StateSet::MULTILINE));
    assert!(states.contains(StateSet::EDITABLE));
    assert_eq!(ifaces, Ifaces::TEXT | Ifaces::EDITABLE_TEXT);

    // Explicit secret property marks a non-password role secret; a false property never unmarks a
    // password role.
    let mut st = TreeState::new();
    let mut n = node(1, "text_input");
    n.label = Some("PIN".into());
    n.props.secret = Some(true);
    st.apply(&full_update(1, 1, vec![n]), &limits())
        .expect("secret prop");
    let view = st.node(TreeId(1), NodeId(1)).expect("view");
    assert!(view.is_secret());
    assert!(is_secret_view(&view));
    let rec = normalise(&view);
    assert!(rec.sem.flags.contains(SemFlags::SECRET));
    assert_eq!(state_set_of(&view) & StateSet::EDITABLE, StateSet::EDITABLE);

    let mut st = TreeState::new();
    let mut n = node(1, "password_input");
    n.props.secret = Some(false);
    st.apply(&full_update(1, 1, vec![n]), &limits())
        .expect("password role");
    let view = st.node(TreeId(1), NodeId(1)).expect("view");
    assert!(view.is_secret(), "the password role stays secret");
    assert!(normalise(&view).sem.flags.contains(SemFlags::SECRET));

    // Label role carries TEXT_LABEL, clickable comes from the action name, visited from state.
    let mut n = node(1, "label");
    n.label = Some("Caption".into());
    n.states = STATE_VISITED;
    let (rec, states, _) = mapped(n);
    assert!(rec.sem.flags.contains(SemFlags::TEXT_LABEL));
    assert!(rec.sem.flags.contains(SemFlags::VISITED));
    assert!(states.contains(StateSet::VISITED));

    let mut n = node(1, "button");
    n.label = Some("Go".into());
    n.actions = vec!["click".into()];
    let (rec, _, ifaces) = mapped(n);
    assert!(rec.sem.flags.contains(SemFlags::CLICKABLE));
    assert!(ifaces.contains(Ifaces::ACTION));
    let mut n = node(1, "button");
    n.label = Some("Go".into());
    n.actions = vec!["focus".into()];
    let (rec, _, _) = mapped(n);
    assert!(!rec.sem.flags.contains(SemFlags::CLICKABLE));
}

#[test]
fn normalise_maps_modal_password_and_the_golden_password_fixture() {
    let u = fixture_update("password.json");
    let mut st = TreeState::new();
    st.apply(&u, &limits()).expect("password fixture");
    assert_eq!(st.focus(TreeId(2)), Some(NodeId(2)));

    let dialog = st.node(TreeId(2), NodeId(1)).expect("dialog");
    assert_eq!(dialog.role, "dialog");
    assert!(!dialog.is_secret());
    let drec = normalise(&dialog);
    assert_eq!(drec.sem.role, SemRole::Dialog);
    assert_eq!(drec.sem.avail, Avail::NotApplicable);
    assert!(drec.sem.flags.contains(SemFlags::MODAL));
    let dstates = state_set_of(&dialog);
    assert!(dstates.contains(StateSet::MODAL));
    assert!(dstates.contains(StateSet::SHOWING));

    let pwd = st.node(TreeId(2), NodeId(2)).expect("password");
    assert_eq!(pwd.local, LocalId(2));
    assert!(pwd.is_tree_focus);
    assert!(pwd.is_secret());
    assert!(is_secret_view(&pwd));
    let prec = normalise(&pwd);
    assert_eq!(prec.sem.role, SemRole::PasswordBox);
    assert!(prec.sem.flags.contains(SemFlags::SECRET));
    assert!(prec.sem.flags.contains(SemFlags::EDITABLE));
    assert!(prec.sem.flags.contains(SemFlags::REQUIRED));
    assert!(prec.sem.flags.contains(SemFlags::FOCUSABLE));
    assert!(!prec.sem.flags.contains(SemFlags::MULTILINE));
    assert_eq!(prec.sem.avail, Avail::Enabled);
    assert_eq!(
        prec.sem
            .text
            .as_deref()
            .and_then(|t| t.placeholder.as_deref()),
        None
    );
    let pstates = state_set_of(&pwd);
    assert!(pstates.contains(StateSet::EDITABLE | StateSet::REQUIRED | StateSet::FOCUSABLE));
    assert!(pstates.contains(StateSet::ENABLED | StateSet::SHOWING | StateSet::VISIBLE));
    assert!(!pstates.contains(StateSet::READ_ONLY));
    assert!(!pstates.contains(StateSet::MULTILINE));
    let pifaces = ifaces_of(&pwd);
    assert_eq!(
        pifaces,
        Ifaces::TEXT | Ifaces::EDITABLE_TEXT | Ifaces::VALUE
    );

    let app = AppId {
        connector: ConnectorId(7),
        serial: 3,
    };
    let key = NodeKey {
        app,
        local: pwd.local,
    };
    let snap = node_snapshot(
        key,
        None,
        ChildList::Known(Default::default()),
        &pwd,
        Freshness::Fresh { at: Instant::now() },
    );
    assert!(snap.native_password());
    assert!(is_secret_node(&snap));
    assert!(snap.is_sensitive());
    assert_eq!(snap.name().as_deref(), Some("Password"));
    assert_eq!(
        snap.value(),
        &Some(Value::Text(Arc::<str>::from("hunter2-canary")))
    );
    assert_eq!(snap.role_log_name(), "password_entry");

    let button = st.node(TreeId(2), NodeId(3)).expect("button");
    assert!(!button.is_secret());
    assert!(!is_secret_view(&button));
    let brec = normalise(&button);
    assert_eq!(brec.sem.role, SemRole::Button);
    assert!(!brec.sem.flags.contains(SemFlags::SECRET));
    assert_eq!(state_set_of(&button) & StateSet::FOCUSED, StateSet::empty());
}

#[test]
fn node_snapshot_sets_have_caps_bounds_and_optional_accessible_id() {
    let u = fixture_update("window.json");
    let mut st = TreeState::new();
    st.apply(&u, &limits()).expect("window fixture");
    let app = AppId {
        connector: ConnectorId(1),
        serial: 42,
    };
    let now = Freshness::Fresh { at: Instant::now() };

    let root = st.node(TreeId(1), NodeId(1)).expect("root");
    let root_key = NodeKey {
        app,
        local: root.local,
    };
    let root_snap = node_snapshot(root_key, None, ChildList::Count(3), &root, now);
    assert_eq!(root_snap.children(), &ChildList::Count(3));
    assert_eq!(
        root_snap.bounds(),
        Some(Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600
        })
    );
    assert!(root_snap.have().contains(PropMask::BOUNDS));
    assert!(!root_snap.have().contains(PropMask::ACCESSIBLE_ID));
    assert_eq!(root_snap.caps(), NodeCaps::new(ifaces_of(&root)));
    assert!(!root_snap.caps().is_known());

    let button = st.node(TreeId(1), NodeId(2)).expect("button");
    assert!(!button.is_secret());
    assert!(!is_secret_view(&button));
    let button_key = NodeKey {
        app,
        local: button.local,
    };
    let button_snap = node_snapshot(
        button_key,
        Some(root_key),
        ChildList::Known(Default::default()),
        &button,
        now,
    );
    assert_eq!(button_snap.key(), button_key);
    assert_eq!(button_snap.parent(), Some(root_key));
    assert_eq!(button_snap.name().as_deref(), Some("Close"));
    assert_eq!(button_snap.description(), &None);
    assert_eq!(button_snap.value(), &None);
    assert_eq!(
        button_snap.bounds(),
        Some(Rect {
            x: 50,
            y: 50,
            w: 100,
            h: 40
        })
    );
    let have = button_snap.have();
    for bit in [
        PropMask::NAME,
        PropMask::DESCRIPTION,
        PropMask::ROLE,
        PropMask::STATES,
        PropMask::CHILDREN,
        PropMask::PARENT,
        PropMask::BOUNDS,
        PropMask::ACCESSIBLE_ID,
    ] {
        assert!(have.contains(bit), "{bit:?}");
    }
    assert!(!have.contains(PropMask::VALUE));
    assert!(button_snap.caps().is_known());
    assert!(button_snap.caps().has_action());
    assert!(!button_snap.caps().has_text());
    assert!(!button_snap.caps().has_value());
    let brec = button_snap.sem().rec.as_deref().expect("src record");
    assert_eq!(brec.dom_id.as_deref(), Some("close-button"));
    assert_eq!(brec, &normalise(&button));
    assert!(button_snap.sem().entry.is_none());
    assert_eq!(button_snap.role_log_name(), "button");
    assert!(!button_snap.native_password());
    assert!(!button_snap.is_sensitive());

    let input = st.node(TreeId(1), NodeId(4)).expect("text input");
    let input_snap = node_snapshot(
        NodeKey {
            app,
            local: input.local,
        },
        Some(root_key),
        ChildList::Known(Default::default()),
        &input,
        now,
    );
    assert!(!input_snap.have().contains(PropMask::ACCESSIBLE_ID));
    assert!(!input_snap.have().contains(PropMask::BOUNDS));
    assert!(input_snap.have().contains(PropMask::VALUE));
    assert_eq!(
        input_snap.value(),
        &Some(Value::Text(Arc::<str>::from("Ada")))
    );
    let irec = input_snap.sem().rec.as_deref().expect("record");
    assert_eq!(irec.dom_id, None);
    assert_eq!(input_snap.caps(), NodeCaps::new(ifaces_of(&input)));
    assert!(input_snap.caps().has_text());
    assert!(input_snap.caps().has_value());
    assert!(!input_snap.caps().has_action());

    // An empty accessible_id is absent, not carried.
    let mut n = node(1, "text_input");
    n.label = Some("Empty".into());
    n.accessible_id = Some(String::new());
    let mut st = TreeState::new();
    st.apply(&full_update(1, 1, vec![n]), &limits())
        .expect("empty id");
    let view = st.node(TreeId(1), NodeId(1)).expect("view");
    assert_eq!(view.accessible_id, None);
    let snap = node_snapshot(
        NodeKey {
            app,
            local: view.local,
        },
        None,
        ChildList::Unknown,
        &view,
        now,
    );
    assert!(!snap.have().contains(PropMask::ACCESSIBLE_ID));
    assert_eq!(snap.bounds(), None);

    // Ifaces for table/link/document/selection-neutral cases.
    assert_eq!(
        mapped({
            let mut n = node(1, "table");
            n.states = STATE_FOCUSABLE;
            n
        })
        .2,
        Ifaces::TABLE | Ifaces::COLLECTION
    );
    assert_eq!(mapped(node(1, "link")).2, Ifaces::HYPERTEXT);
    assert_eq!(mapped(node(1, "link")).0.sem.role, SemRole::Link);
    assert_eq!(mapped(node(1, "root_web_area")).2, Ifaces::DOCUMENT);
    let mut n = node(1, "button");
    n.props.multiselectable = Some(false);
    assert!(mapped(n).2.contains(Ifaces::SELECTION));
    let mut n = node(1, "paragraph");
    n.text = Some(TextData {
        value: "hi".into(),
        ..TextData::default()
    });
    assert!(mapped(n).2.contains(Ifaces::TEXT));
}

#[test]
fn capabilities_and_toolkit_claims_follow_the_adr() {
    let caps = AccessKitCaps::default();
    assert!(caps.full_update);
    assert!(caps.incremental);
    assert!(caps.bounds);
    assert!(caps.actions);
    assert!(caps.text);
    assert!(caps.value);
    assert!(caps.selection);
    assert!(caps.live);
    assert!(caps.accessible_id);
    assert!(!caps.private_window_detection);
    assert!(!PRIVATE_WINDOW_DETECTION);

    assert_eq!(web_engine_of_toolkit(None), WebEngine::None);
    assert_eq!(web_engine_of_toolkit(Some("gecko")), WebEngine::Gecko);
    assert_eq!(web_engine_of_toolkit(Some("Gecko")), WebEngine::Gecko);
    assert_eq!(web_engine_of_toolkit(Some("blink")), WebEngine::Blink);
    assert_eq!(web_engine_of_toolkit(Some("Chromium")), WebEngine::Blink);
    assert_eq!(web_engine_of_toolkit(Some("Electron")), WebEngine::Blink);
    assert_eq!(web_engine_of_toolkit(Some("gtk4")), WebEngine::None);
}

#[test]
fn accesskit_profile_tables_load_through_gorca_fuse() {
    assert_eq!(PROFILE_NAME, "accesskit");
    let tables = profile_tables();
    assert_eq!(tables.name, PROFILE_NAME);
    assert_eq!(tables.quirks, QUIRKS);
    assert_eq!(tables.pi, PI);
    assert_eq!(tables.inexpressible, INEXPRESSIBLE);

    let q = QuirkSet::parse(QUIRKS).expect("accesskit quirks parse");
    assert!(q.is_empty(), "AccessKit has no AT-SPI quirks");
    let pi = parse_pi(PI).expect("accesskit pi parse");
    let inex = parse_inexpressible(INEXPRESSIBLE).expect("accesskit inexpressible parse");
    assert!(inex.is_empty(), "nothing is statically inexpressible");
    q.validate_against(inex)
        .expect("quirks valid against profile");

    let mut profile = Profile::new(&[PrimarySlot::P0], Rules::aria());
    pi.apply(&mut profile);
    assert_eq!(profile.pi(Group::Name), &[PrimarySlot::P0]);
    profile.inexpressible = inex;
    assert!(profile.inexpressible.is_empty());
    assert!(!profile.inexpressible.has(Group::Role));
}

#[test]
fn privacy_debug_impls_redact_text_to_counts() {
    let u = fixture_update("password.json");
    let update_dbg = format!("{u:?}");
    assert!(update_dbg.contains("NodeUpdate"));
    for needle in ["hunter2-canary", "Sign in", "Password", "Unlock", "Login"] {
        assert!(
            !update_dbg.contains(needle),
            "update Debug leaked {needle:?}: {update_dbg}"
        );
    }

    let mut st = TreeState::new();
    let applied = st.apply(&u, &limits()).expect("apply");
    for (name, dbg) in [
        ("state", format!("{st:?}")),
        ("applied", format!("{applied:?}")),
        (
            "password view",
            format!("{:?}", st.node(TreeId(2), NodeId(2)).expect("view")),
        ),
    ] {
        for needle in ["hunter2-canary", "Sign in", "Unlock", "Password"] {
            assert!(!dbg.contains(needle), "{name} Debug leaked {needle:?}");
        }
    }
    assert!(format!("{:?}", st.node(TreeId(2), NodeId(2)).expect("view")).contains("NodeView"));

    let data = TextData {
        value: "hunter2-canary".into(),
        word_starts: Some(vec![0]),
        caret: Some(3),
        selections: vec![0..2],
        lines: None,
    };
    let data_dbg = format!("{data:?}");
    assert!(!data_dbg.contains("hunter2-canary"));
    assert!(data_dbg.contains("chars"));
    let line = TextLine {
        range: 0..3,
        text: "canary-line".into(),
        bounds: None,
    };
    assert!(!format!("{line:?}").contains("canary-line"));
    let diff = TextDiff::Replace {
        offset: 1,
        deleted: 2,
        inserted: "canary-insert".into(),
    };
    let diff_dbg = format!("{diff:?}");
    assert!(!diff_dbg.contains("canary-insert"));
    assert!(diff_dbg.contains("chars"));
    assert!(
        !format!(
            "{:?}",
            gorca_sem_accesskit::TextRun::Text("canary-run".into())
        )
        .contains("canary-run")
    );
    let announcement = DerivedEvent::Announcement {
        node: LocalId(3),
        text: "secret announcement".into(),
        politeness: Politeness::Assertive,
    };
    let adbg = format!("{announcement:?}");
    assert!(!adbg.contains("secret announcement"));
    assert!(adbg.contains("chars"));

    let window = WindowInfo {
        title: "secret-title".into(),
        origin: (0.0, 0.0),
        size: (100.0, 100.0),
        active: true,
    };
    let info = TreeInfo {
        id: TreeId(1),
        root: NodeId(1),
        app_name: Some("secret-app".into()),
        toolkit: Some("secret-toolkit".into()),
        window: Some(window),
        scale: Some(1.0),
        full: true,
    };
    let info_dbg = format!("{info:?}");
    for needle in ["secret-title", "secret-app", "secret-toolkit"] {
        assert!(!info_dbg.contains(needle), "TreeInfo leaked {needle:?}");
    }

    let mut n = node(1, "text_input");
    n.label = Some("secret-label".into());
    n.description = Some("secret-description".into());
    n.value = Some(ValueData::Text("secret-value".into()));
    n.accessible_id = Some("secret-id".into());
    n.actions = vec!["secret-action".into()];
    n.props.placeholder = Some("secret-placeholder".into());
    n.props.keyshortcuts = Some("secret-keys".into());
    n.props.role_description = Some("secret-role".into());
    n.props.value_text = Some("secret-value-text".into());
    n.text = Some(TextData {
        value: "secret-text".into(),
        ..TextData::default()
    });
    let node_dbg = format!("{n:?}");
    for needle in [
        "secret-label",
        "secret-description",
        "secret-value",
        "secret-id",
        "secret-action",
        "secret-placeholder",
        "secret-keys",
        "secret-role",
        "secret-value-text",
        "secret-text",
    ] {
        assert!(!node_dbg.contains(needle), "NodeUpdate leaked {needle:?}");
    }
}
