// SPDX-License-Identifier: GPL-3.0-or-later
//! Mapping of contract v1 node records onto the gorca model (ADR-0014 section 6).
//!
//! One normaliser builds `SrcRecord` from AccessKit values (`SM-4`, ADR-0022 section 2.2); the
//! role/state/property helpers are pure functions of a validated [`NodeView`]. `FUSE` in the app
//! actor remains the only writer of effective semantics.

use std::num::NonZeroU32;
use std::sync::Arc;

use gorca_model::event::Politeness;
use gorca_model::sem::{
    Avail, Check, Current as SemCurrent, Expand, Group, GroupMask, Invalid, Live, NameFrom,
    Orientation as SemOrientation, Popup, PosSrc, Press, Relevant, Select, SemFlags, SemRole,
    SemText, Semantics, SetPos, Sort as SemSort, SrcRecord,
};
use gorca_model::{
    ChildList, Freshness, Ifaces, NodeCaps, NodeKey, NodeSem, NodeSnapshot, PropMask, Role,
    StateSet, Value,
};

use crate::contract::{
    Current, Expanded, InvalidKind, LivePoliteness, LiveProps, LiveRelevant, NameFromKind,
    NodeProps, Orientation, PopupKind, STATE_ACTIVE, STATE_BUSY, STATE_COLLAPSED, STATE_DISABLED,
    STATE_EXPANDED, STATE_FOCUSABLE, STATE_FOCUSED, STATE_HAS_POPUP, STATE_HIDDEN, STATE_INVALID,
    STATE_MANAGES_DESCENDANTS, STATE_MIXED, STATE_MODAL, STATE_MULTILINE, STATE_OFFSCREEN,
    STATE_READ_ONLY, STATE_REQUIRED, STATE_SELECTABLE, STATE_SELECTED, STATE_TOGGLED,
    STATE_TRANSIENT, STATE_VISITED, Sort, TextData, Toggled, ValueData,
};
use crate::roles::{RoleInfo, raw_role_hash, role_of};
use crate::state::NodeView;

/// The canonical check group for a node (ADR-0014 section 6.3: role-dependent tri-state).
pub fn mapped_check(info: RoleInfo, states: u64, props: &NodeProps) -> Check {
    if !info.checkable {
        return Check::NotCheckable;
    }
    if let Some(t) = props.toggled {
        return match t {
            Toggled::Off => Check::Off,
            Toggled::On => Check::On,
            Toggled::Mixed => Check::Mixed,
        };
    }
    if states & STATE_MIXED != 0 {
        Check::Mixed
    } else if states & STATE_TOGGLED != 0 {
        Check::On
    } else {
        Check::Off
    }
}

/// The canonical press group for a node (toggle buttons, buttons and menu items).
///
/// Only an intrinsic `toggle_button`, or a node that actually carries `toggled`/`TOGGLED`/
/// `MIXED`, has a pressed state: a plain button with nothing carried is `Press::NotToggle`, not
/// `Press::Off` (ADR-0014 section 6.3, "not carried is not off"; parity with AT-SPI's
/// `map_press`).
pub fn mapped_press(info: RoleInfo, states: u64, props: &NodeProps) -> Press {
    if !info.pressable {
        return Press::NotToggle;
    }
    if let Some(t) = props.toggled {
        return match t {
            Toggled::Off => Press::Off,
            Toggled::On => Press::On,
            Toggled::Mixed => Press::Mixed,
        };
    }
    if states & STATE_MIXED != 0 {
        Press::Mixed
    } else if states & STATE_TOGGLED != 0 {
        Press::On
    } else if info.role == Role::ToggleButton {
        Press::Off
    } else {
        Press::NotToggle
    }
}

/// The `aria-expanded` group: `EXPANDED` wins over `COLLAPSED` when both bits are set (SM-2).
pub fn mapped_expand(states: u64, props: &NodeProps) -> Expand {
    if matches!(props.expanded, Some(Expanded::Expanded)) || states & STATE_EXPANDED != 0 {
        Expand::Expanded
    } else if matches!(props.expanded, Some(Expanded::Collapsed)) || states & STATE_COLLAPSED != 0 {
        Expand::Collapsed
    } else {
        Expand::NotExpandable
    }
}

/// The `aria-selected` group. Roles with a selection model are selectable even without the bit.
pub fn mapped_select(info: RoleInfo, states: u64) -> Select {
    if !info.selectable && states & STATE_SELECTABLE == 0 {
        return Select::NotSelectable;
    }
    if states & STATE_SELECTED != 0 {
        Select::On
    } else {
        Select::Off
    }
}

fn mapped_invalid(states: u64, props: &NodeProps) -> Invalid {
    match props.invalid {
        Some(InvalidKind::True) => Invalid::True,
        Some(InvalidKind::Grammar) => Invalid::Grammar,
        Some(InvalidKind::Spelling) => Invalid::Spelling,
        None if states & STATE_INVALID != 0 => Invalid::True,
        None => Invalid::No,
    }
}

fn mapped_popup(states: u64, props: &NodeProps) -> Popup {
    match props.has_popup {
        Some(PopupKind::Menu) => Popup::Menu,
        Some(PopupKind::Listbox) => Popup::Listbox,
        Some(PopupKind::Tree) => Popup::Tree,
        Some(PopupKind::Grid) => Popup::Grid,
        Some(PopupKind::Dialog) => Popup::Dialog,
        None if states & STATE_HAS_POPUP != 0 => Popup::Menu,
        None => Popup::No,
    }
}

fn mapped_avail(info: RoleInfo, states: u64) -> Avail {
    if !info.sem_role.is_disableable() {
        Avail::NotApplicable
    } else if states & STATE_DISABLED != 0 {
        Avail::Disabled
    } else {
        Avail::Enabled
    }
}

fn mapped_orientation(props: &NodeProps) -> SemOrientation {
    match props.orientation {
        Some(Orientation::Horizontal) => SemOrientation::Horizontal,
        Some(Orientation::Vertical) => SemOrientation::Vertical,
        None => SemOrientation::NotApplicable,
    }
}

fn mapped_current(c: Current) -> SemCurrent {
    match c {
        Current::No => SemCurrent::No,
        Current::True => SemCurrent::True,
        Current::Page => SemCurrent::Page,
        Current::Step => SemCurrent::Step,
        Current::Location => SemCurrent::Location,
        Current::Date => SemCurrent::Date,
        Current::Time => SemCurrent::Time,
    }
}

fn mapped_sort(s: Sort) -> SemSort {
    match s {
        Sort::None => SemSort::None,
        Sort::Ascending => SemSort::Ascending,
        Sort::Descending => SemSort::Descending,
        Sort::Other => SemSort::Other,
    }
}

fn mapped_name_from(kind: NameFromKind) -> NameFrom {
    match kind {
        NameFromKind::None => NameFrom::None,
        NameFromKind::Content => NameFrom::Content,
        NameFromKind::Author => NameFrom::Author,
        NameFromKind::Placeholder => NameFrom::Placeholder,
    }
}

fn map_live(l: LiveProps) -> Option<Live> {
    match l.politeness {
        LivePoliteness::Off => None,
        LivePoliteness::Polite | LivePoliteness::Assertive => {
            let politeness = match l.politeness {
                LivePoliteness::Assertive => Politeness::Assertive,
                LivePoliteness::Polite | LivePoliteness::Off => Politeness::Polite,
            };
            let mut relevant = Relevant::empty();
            let LiveRelevant {
                additions,
                removals,
                text,
            } = l.relevant;
            if additions {
                relevant |= Relevant::ADDITIONS;
            }
            if removals {
                relevant |= Relevant::REMOVALS;
            }
            if text {
                relevant |= Relevant::TEXT;
            }
            Some(Live {
                politeness,
                atomic: l.atomic,
                relevant,
                root: l.root,
            })
        }
    }
}

/// The flat connector-normalised state set of one node (the snapshot and log form).
pub fn state_set_of(view: &NodeView<'_>) -> StateSet {
    let info = role_of(view.role);
    let states = view.states;
    let props = &view.props;
    let mut out = StateSet::empty();
    if states & STATE_FOCUSED != 0 || view.is_tree_focus {
        out |= StateSet::FOCUSED;
    }
    if states & STATE_FOCUSABLE != 0 {
        out |= StateSet::FOCUSABLE;
    }
    if states & STATE_DISABLED != 0 {
        out |= StateSet::DISABLED;
    } else {
        out |= StateSet::ENABLED;
    }
    if states & STATE_HIDDEN == 0 && states & STATE_OFFSCREEN == 0 {
        out |= StateSet::SHOWING | StateSet::VISIBLE;
    }
    if states & STATE_SELECTED != 0 {
        out |= StateSet::SELECTED;
    }
    match mapped_check(info, states, props) {
        Check::On => out |= StateSet::CHECKED,
        Check::Mixed => out |= StateSet::MIXED,
        Check::Off | Check::NotCheckable => {}
    }
    match mapped_press(info, states, props) {
        Press::On => out |= StateSet::PRESSED,
        Press::Mixed => out |= StateSet::MIXED,
        Press::Off | Press::NotToggle => {}
    }
    if states & STATE_MIXED != 0 {
        out |= StateSet::MIXED;
    }
    match mapped_expand(states, props) {
        Expand::Expanded => out |= StateSet::EXPANDED,
        Expand::Collapsed => out |= StateSet::COLLAPSED,
        Expand::NotExpandable => {}
    }
    if states & STATE_READ_ONLY != 0 {
        out |= StateSet::READ_ONLY;
    }
    if states & STATE_REQUIRED != 0 {
        out |= StateSet::REQUIRED;
    }
    if states & STATE_INVALID != 0 || props.invalid.is_some() {
        out |= StateSet::INVALID;
    }
    if states & STATE_BUSY != 0 {
        out |= StateSet::BUSY;
    }
    if states & STATE_MODAL != 0 {
        out |= StateSet::MODAL;
    }
    if states & STATE_MULTILINE != 0 || info.multiline {
        out |= StateSet::MULTILINE;
    }
    if states & STATE_HAS_POPUP != 0 || props.has_popup.is_some() {
        out |= StateSet::HAS_POPUP;
    }
    if states & STATE_ACTIVE != 0 || (view.is_root && view.window_active) {
        out |= StateSet::ACTIVE;
    }
    if states & STATE_VISITED != 0 {
        out |= StateSet::VISITED;
    }
    if states & STATE_SELECTABLE != 0 || info.selectable {
        out |= StateSet::SELECTABLE;
    }
    if states & STATE_TRANSIENT != 0 {
        out |= StateSet::TRANSIENT;
    }
    if states & STATE_MANAGES_DESCENDANTS != 0 {
        out |= StateSet::MANAGES_DESCENDANTS;
    }
    if info.text_field && states & STATE_READ_ONLY == 0 {
        out |= StateSet::EDITABLE;
    }
    out
}

/// The model value of a contract value, or `None` for an absent/invalid one.
pub fn model_value(v: &ValueData) -> Option<Value> {
    match v {
        ValueData::Range {
            current, min, max, ..
        } => {
            if current.is_finite() && min.is_finite() && max.is_finite() && min <= max {
                Some(Value::Range {
                    current: *current,
                    min: *min,
                    max: *max,
                })
            } else {
                None
            }
        }
        ValueData::Text(s) => {
            if s.is_empty() {
                None
            } else {
                Some(Value::Text(Arc::from(s.as_str())))
            }
        }
    }
}

/// Advisory interface bits of a node (never used for decisions).
pub fn ifaces_of(view: &NodeView<'_>) -> Ifaces {
    let info = role_of(view.role);
    let mut out = Ifaces::empty();
    let textual = info.text_field
        || view.text.is_some()
        || matches!(
            info.sem_role,
            SemRole::Terminal | SemRole::Paragraph | SemRole::StaticText | SemRole::Heading
        );
    if textual {
        out |= Ifaces::TEXT;
    }
    if info.text_field && view.states & STATE_READ_ONLY == 0 {
        out |= Ifaces::EDITABLE_TEXT;
    }
    if matches!(
        info.sem_role,
        SemRole::Table | SemRole::Grid | SemRole::TreeGrid
    ) {
        out |= Ifaces::TABLE | Ifaces::COLLECTION;
    }
    if !view.actions.is_empty() {
        out |= Ifaces::ACTION;
    }
    if info.selectable || view.props.multiselectable.is_some() {
        out |= Ifaces::SELECTION;
    }
    if view.value.is_some() {
        out |= Ifaces::VALUE;
    }
    if matches!(info.sem_role, SemRole::Link) {
        out |= Ifaces::HYPERTEXT;
    }
    if matches!(
        info.sem_role,
        SemRole::Document | SemRole::DocumentWeb | SemRole::Iframe
    ) {
        out |= Ifaces::DOCUMENT;
    }
    out
}

/// Normalise one validated node record to its semantic source record (SM-4).
pub fn normalise(view: &NodeView<'_>) -> SrcRecord {
    let info = role_of(view.role);
    let states = view.states;
    let props = &view.props;
    let mut known = GroupMask::EMPTY;
    let mut notes = view.notes;
    notes.add(info.notes);

    let mut sem = Semantics {
        role: info.sem_role,
        check: mapped_check(info, states, props),
        press: mapped_press(info, states, props),
        expand: mapped_expand(states, props),
        select: mapped_select(info, states),
        current: props.current.map_or(SemCurrent::No, mapped_current),
        invalid: mapped_invalid(states, props),
        popup: mapped_popup(states, props),
        avail: mapped_avail(info, states),
        orientation: mapped_orientation(props),
        sort: props.sort.map_or(SemSort::None, mapped_sort),
        level: props
            .level
            .map_or(0, |n| u8::try_from(n.min(255)).unwrap_or(u8::MAX)),
        pos: props.pos_in_set.filter(|p| *p >= 1).map(|pos| SetPos {
            pos,
            size: props.set_size.and_then(NonZeroU32::new),
            src: PosSrc::Author,
        }),
        grid: map_grid(props),
        live: props.live.and_then(map_live),
        text: None,
        flags: SemFlags::empty(),
        name_from: NameFrom::None,
    };

    let mut flags = SemFlags::empty();
    flags.set(SemFlags::REQUIRED, states & STATE_REQUIRED != 0);
    flags.set(SemFlags::READ_ONLY, states & STATE_READ_ONLY != 0);
    flags.set(SemFlags::BUSY, states & STATE_BUSY != 0);
    flags.set(SemFlags::MODAL, states & STATE_MODAL != 0);
    flags.set(
        SemFlags::MULTILINE,
        states & STATE_MULTILINE != 0 || info.multiline,
    );
    flags.set(SemFlags::VISITED, states & STATE_VISITED != 0);
    flags.set(SemFlags::FOCUSABLE, states & STATE_FOCUSABLE != 0);
    flags.set(
        SemFlags::MULTISELECTABLE,
        props.multiselectable == Some(true),
    );
    flags.set(
        SemFlags::EDITABLE,
        info.text_field && states & STATE_READ_ONLY == 0,
    );
    let secret = info.secret || props.secret == Some(true);
    flags.set(SemFlags::SECRET, secret);
    flags.set(
        SemFlags::LIVE_OFF,
        matches!(
            props.live,
            Some(LiveProps {
                politeness: LivePoliteness::Off,
                ..
            })
        ),
    );
    flags.set(
        SemFlags::CLICKABLE,
        view.actions.iter().any(|a| a == "click"),
    );
    if view.role == "label" {
        flags.set(SemFlags::TEXT_LABEL, true);
    }
    sem.flags = flags;

    let label_empty = view.label.is_none_or(str::is_empty);
    let name_from = match props.name_from {
        Some(kind) => mapped_name_from(kind),
        None if info.takes_name_from_content() => NameFrom::Content,
        None if label_empty => NameFrom::None,
        None => NameFrom::Author,
    };
    sem.name_from = name_from;

    // Rare strings and the description share one Arc; value_text falls back to a valid range
    // value (the native-focus convention of the AT-SPI normaliser).
    let mut value_text = props.value_text.clone();
    if value_text.is_none()
        && let Some(ValueData::Range { current, .. }) = view.value
        && current.is_finite()
    {
        value_text = Some(format!("{current}"));
    }
    let st = SemText {
        description: view.description.filter(|s| !s.is_empty()).map(Arc::from),
        role_description: props.role_description.clone().map(Arc::from),
        error_text: None,
        placeholder: props.placeholder.clone().map(Arc::from),
        key_shortcuts: props.keyshortcuts.clone().map(Arc::from),
        value_text: value_text.map(Arc::from),
        col_index_text: None,
        row_index_text: None,
        details_target: None,
        link_destination: None,
        dom_id: None,
    };
    let has_value_text = st.value_text.is_some();
    let has_role_description = st.role_description.is_some();
    let has_placeholder = st.placeholder.is_some();
    let has_key_shortcuts = st.key_shortcuts.is_some();
    if !st.is_empty() {
        sem.text = Some(Arc::new(st));
    }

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
    ] {
        known.set(g, true);
    }
    if props.current.is_some() {
        known.set(Group::Current, true);
    }
    if props.sort.is_some() {
        known.set(Group::Sort, true);
    }
    if props.orientation.is_some() {
        known.set(Group::Orientation, true);
    }
    if props.live.is_some() {
        known.set(Group::Live, true);
    }
    if props.level.is_some() {
        known.set(Group::Level, true);
    }
    if props.pos_in_set.is_some() || props.set_size.is_some() {
        known.set(Group::SetPos, true);
    }
    if props.row.is_some()
        || props.column.is_some()
        || props.row_span.is_some()
        || props.column_span.is_some()
    {
        known.set(Group::Grid, true);
    }
    if has_role_description {
        known.set(Group::RoleDescription, true);
    }
    if has_placeholder {
        known.set(Group::Placeholder, true);
    }
    if has_key_shortcuts {
        known.set(Group::KeyShortcuts, true);
    }
    if has_value_text {
        known.set(Group::ValueText, true);
    }

    SrcRecord {
        sem,
        name: view.label.filter(|s| !s.is_empty()).map(Arc::from),
        known,
        raw_role: raw_role_hash(view.role),
        role_source: gorca_model::sem::RoleSource::Engine,
        tag: gorca_model::sem::TagName::default(),
        dom_id: view.accessible_id.map(Arc::from),
        class: None,
        aria_role: None,
        link_destination: None,
        notes,
    }
}

fn map_grid(props: &NodeProps) -> Option<gorca_model::sem::GridPos> {
    if props.row.is_none()
        && props.column.is_none()
        && props.row_span.is_none()
        && props.column_span.is_none()
    {
        return None;
    }
    let span = |v: Option<u32>| u16::try_from(v.unwrap_or(1).max(1)).unwrap_or(u16::MAX);
    Some(gorca_model::sem::GridPos {
        row: props.row.unwrap_or(0),
        col: props.column.unwrap_or(0),
        row_span: span(props.row_span),
        col_span: span(props.column_span),
    })
}

/// Build the immutable snapshot of one tree node from its validated view. The boundary fields
/// (`parent`, `children`) come from the caller's interner (`NodeKey`s).
pub fn node_snapshot(
    key: NodeKey,
    parent: Option<NodeKey>,
    children: ChildList,
    view: &NodeView<'_>,
    fresh: Freshness,
) -> NodeSnapshot {
    let rec = normalise(view);
    let info = role_of(view.role);
    let states = state_set_of(view);
    let value = view.value.and_then(model_value);
    let bounds = view.bounds_rect();
    let mut have = PropMask::NAME
        | PropMask::DESCRIPTION
        | PropMask::ROLE
        | PropMask::STATES
        | PropMask::CHILDREN
        | PropMask::PARENT;
    if value.is_some() {
        have |= PropMask::VALUE;
    }
    if bounds.is_some() {
        have |= PropMask::BOUNDS;
    }
    if view.accessible_id.is_some() {
        have |= PropMask::ACCESSIBLE_ID;
    }
    let description = view.description.filter(|s| !s.is_empty()).map(Arc::from);
    let name = rec.name.clone();
    let sem = NodeSem {
        rec: Some(Arc::new(rec)),
        entry: None,
    };
    NodeSnapshot::new(key, fresh)
        .with_name(name)
        .with_description(description)
        .with_value(value)
        .with_parent(parent)
        .with_children(children)
        .with_caps(NodeCaps::new(ifaces_of(view)))
        .with_bounds(bounds)
        .with_have(have)
        .with_source(info.role, states)
        .with_sem(sem)
}

/// True when `view` is a secret node (X-1: the toolkit's password role or an explicit secret
/// property); the shared core pipeline decides what to mask.
pub fn is_secret_view(view: &NodeView<'_>) -> bool {
    role_of(view.role).secret || view.props.secret == Some(true)
}

/// The declared toolkit-claim classification of ADR-0014 section 5.1.
pub fn web_engine_of_toolkit(toolkit: Option<&str>) -> gorca_model::WebEngine {
    let Some(t) = toolkit else {
        return gorca_model::WebEngine::None;
    };
    if t.eq_ignore_ascii_case("gecko") {
        gorca_model::WebEngine::Gecko
    } else if t.eq_ignore_ascii_case("blink")
        || t.eq_ignore_ascii_case("chromium")
        || t.eq_ignore_ascii_case("electron")
    {
        gorca_model::WebEngine::Blink
    } else {
        gorca_model::WebEngine::None
    }
}

/// The role info of a node view.
pub fn role_of_view(view: &NodeView<'_>) -> RoleInfo {
    role_of(view.role)
}

/// The model `Role` of a raw contract role name.
pub fn model_role(raw: &str) -> Role {
    role_of(raw).role
}

/// A convenience for tests and the connector: the text container's [`TextData`] if any.
pub fn text_of<'a>(view: &'a NodeView<'a>) -> Option<&'a TextData> {
    view.text
}
