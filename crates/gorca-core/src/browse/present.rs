// SPDX-License-Identifier: GPL-3.0-or-later
//! Line and node presentation (browse-mode design 8.2, LP-1 to LP-4): what the user hears for a
//! range of the flat text. Everything is built from one published `WebDoc` snapshot, so it costs
//! no IPC and finishes in microseconds (LP-3).
//!
//! A range is described by walking the nodes it covers in document order: text runs give text;
//! a node *entered* on the range whose role is announced inline adds a prefix ("link", "heading
//! level 2", "button", "edit"); a control that has no text of its own (FFFC marker, FT-6) is
//! spoken as its role, state and value; containers (lists, tables, landmarks) are the field diff
//! of M7b. The walk is geometry; every word comes from the node's fused entry through
//! `gorca_present::browse` (M22b2), is collected as `PresIr` fields, deduplicated on the fields
//! and rendered once.

use std::sync::Arc;

use gorca_doc::web::{Cat, NodeFlags, NodeView, WebDoc};
use gorca_i18n::MsgId as M;
use gorca_model::sem::{Select, SemEntry, SemRole};
use gorca_model::{DocNodeId, NodeKey, Segment, SegmentKind};
use gorca_present::browse as pb;
use gorca_present::{
    Content, Field, FieldKind, PresIr, Reason, RenderOpts, TokenText, render_fields,
};
use gorca_speech::{How, VerbalizeOpts, Verbalizer};

use crate::present::position;
use crate::vact::{VactAvail, node_has_available_vacts};
use smallvec::SmallVec;

/// Quick navigation speaks at most this many scalars of the target (LP-4).
pub const QUICK_NAV_CAP: u32 = 400;
/// A line is cut here when it is spoken (LP-3 guard bound).
pub const LINE_CAP: u32 = 2048;

/// One thing to say.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Item {
    Text(String),
    /// "link", "heading level 2", "button"...
    Role(String),
    State(&'static str),
    /// The "clickable" word (`report.clickable`): an item of its own kind, so that the setting
    /// can drop it without comparing text.
    Clickable(&'static str),
    Name(String),
    /// Spoken before the focused control (a dialog entered with the focus): placed in front of
    /// the focus utterance by the presenter, not after it.
    Lead(String),
    /// One character read on its own: spoken by name whatever the punctuation level.
    Char(String),
    /// Position and error words that belong to the control spoken just before ("level 2", the
    /// text of an `aria-errormessage`): not content, so they never count as the name.
    Info(String),
    /// The description of the node (`aria-describedby`): said after a short pause
    /// (`SegmentKind::Description`).
    Desc(String),
    /// The item count a list entry says ("list with 5 items"): a role word that
    /// `report.list_item_count = false` takes back to a plain "list".
    ListCount(String),
    /// The position of the list item the line enters ("3 of 30"). Browse mode does not say it
    /// (ADR-0030 Q-3): `report.position = always` keeps it, any other value strips it.
    Position(String),
    /// The "has actions" hint of a node with offered virtual actions (ADR-0028 §2.2). A report
    /// field: `report.actions_hint` strips it unless `word`.
    Actions(&'static str),
}

impl Item {
    pub fn kind(&self) -> SegmentKind {
        match self {
            Item::Text(_)
            | Item::Name(_)
            | Item::Lead(_)
            | Item::Char(_)
            | Item::Info(_)
            | Item::Position(_) => SegmentKind::Text,
            Item::Desc(_) => SegmentKind::Description,
            Item::Role(_) | Item::ListCount(_) => SegmentKind::Role,
            Item::State(_) | Item::Clickable(_) | Item::Actions(_) => SegmentKind::State,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Item::Text(t)
            | Item::Role(t)
            | Item::Name(t)
            | Item::Lead(t)
            | Item::Char(t)
            | Item::Info(t)
            | Item::Desc(t)
            | Item::ListCount(t)
            | Item::Position(t) => t,
            Item::State(s) | Item::Clickable(s) | Item::Actions(s) => s,
        }
    }
}

/// Fields of one description, in speaking order.
type Said = Vec<Field>;

fn sem_of<'a>(v: &NodeView<'a>) -> Option<&'a SemEntry> {
    v.sem_ref()
}

/// The options of a combo box are its value, not items of their own: nothing inside one is
/// announced.
fn within_combobox(doc: &WebDoc, id: DocNodeId) -> bool {
    let mut cur = doc.parent(id);
    for _ in 0..8 {
        let Some(p) = cur else { return false };
        if doc
            .node(p)
            .and_then(|v| sem_of(&v).map(|e| e.sem.role == SemRole::Combobox))
            .unwrap_or(false)
        {
            return true;
        }
        cur = doc.parent(p);
    }
    false
}

/// A text box whose content is spin buttons (a date or time input) is a wrapper: its parts are
/// announced, the box is not.
fn composite_input(doc: &WebDoc, id: DocNodeId, e: &SemEntry) -> bool {
    e.sem.role == SemRole::TextBox
        && doc.subtree(id).skip(1).take(8).any(|c| {
            doc.node(c)
                .and_then(|v| sem_of(&v).map(|x| x.sem.role == SemRole::SpinButton))
                .unwrap_or(false)
        })
}

fn announced_node(doc: &WebDoc, id: DocNodeId, v: &NodeView<'_>) -> bool {
    sem_of(v).is_some_and(|e| pb::announced(e) && !composite_input(doc, id, e))
        && !within_combobox(doc, id)
}

fn origin() -> gorca_present::Origin {
    gorca_present::Origin {
        row: pb::ROW_BROWSE,
        group: gorca_present::Origin::NO_GROUP,
        via: 0,
    }
}

fn text_run(t: &str) -> Field {
    Field::new(FieldKind::TEXT, Content::Text(Arc::from(t)), origin())
}

fn name_field(t: &str) -> Field {
    Field::new(FieldKind::NAME, Content::Text(Arc::from(t)), origin())
}

/// The "has actions" field of a node with offered virtual actions (ADR-0028 §2.2).
fn actions_field() -> Field {
    Field::new(FieldKind::ACTIONS, Content::word(M::VactionsHint), origin())
}

fn has_visible_vacts(doc: &WebDoc, id: DocNodeId, avail: VactAvail) -> bool {
    node_has_available_vacts(doc, id, avail)
}

/// True when the flat range `r` holds nothing a user would hear except the U+FFFC markers of
/// virtual buttons hidden under `avail` (`report.virtual_buttons = false` or the feature gate
/// off). Line movement skips such lines so a hidden button is never a silent stop.
pub(crate) fn hidden_vbutton_line(
    doc: &WebDoc,
    r: &std::ops::Range<u32>,
    avail: VactAvail,
) -> bool {
    if avail.buttons {
        return false;
    }
    let len = doc.text_len();
    let start = r.start.min(len);
    let end = r.end.min(len);
    if start >= end {
        return false;
    }
    let text = crate::speakable::text_in(doc, start, end);
    let mut at = start;
    let mut marker = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            at = at.saturating_add(1);
            continue;
        }
        if ch != '\u{FFFC}' {
            return false;
        }
        let Some((node, _)) = doc.at_offset(at) else {
            return false;
        };
        if !crate::vact::hidden_vbutton(doc, node, avail) {
            return false;
        }
        marker = true;
        at = at.saturating_add(1);
    }
    marker
}

/// Offset where the node's content starts: after its own line break and the blank breaks of
/// the blocks that open inside it.
fn eff_start(doc: &WebDoc, id: DocNodeId) -> Option<u32> {
    super::cursor::content_start(doc, id)
}

/// A click-handler owner that is announced by nothing else: NVDA says "clickable" for it, once
/// per run (the outermost owner entered, until text or another announcement breaks the run). A
/// node announced by its role (a heading, a graphic, a control) or described as a container is
/// not a bare owner; its own words are the announcement.
fn bare_click_owner(
    doc: &WebDoc,
    id: DocNodeId,
    v: &NodeView<'_>,
    pos: Option<&position::PositionLookup<'_>>,
) -> bool {
    v.flags.contains(NodeFlags::CLICKABLE)
        && !announced_node(doc, id, v)
        && container_fields(doc, id, v, pos).is_none()
}

/// Is the flat offset `at` inside the node's text?
fn node_holds(doc: &WebDoc, id: DocNodeId, at: u32) -> bool {
    doc.subtree_text_range(id)
        .is_some_and(|(s, e)| s <= at && at < e)
}

/// Longest label of an elements-list item read from node text when it has no name.
const ELEMENT_LABEL_CAP: usize = 256;

fn clean_element_label(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(ELEMENT_LABEL_CAP).collect()
}

fn landmark_kind(role: SemRole) -> Option<M> {
    const KINDS: [(SemRole, M); 8] = [
        (SemRole::Banner, M::WebLandmarkBanner),
        (SemRole::Main, M::WebLandmarkMain),
        (SemRole::Navigation, M::WebLandmarkNavigation),
        (SemRole::Search, M::WebLandmarkSearch),
        (SemRole::Complementary, M::WebLandmarkComplementary),
        (SemRole::ContentInfo, M::WebLandmarkContentInfo),
        (SemRole::Form, M::WebLandmarkForm),
        (SemRole::Region, M::WebLandmarkRegion),
    ];
    KINDS.iter().find_map(|&(r, id)| (r == role).then_some(id))
}

fn landmark_phrase(role: SemRole) -> Option<String> {
    let kind = landmark_kind(role)?;
    if matches!(role, SemRole::Region | SemRole::Form) {
        Some(gorca_i18n::t(kind).to_owned())
    } else {
        Some(gorca_i18n::msg!(WebLandmark, kind = gorca_i18n::t(kind)))
    }
}

/// The role word of an element-list item: "password field" for a secret field, the landmark
/// phrase for a landmark, otherwise the native role word (ADR-0034 §2.4, §2.7 S-1).
fn element_role_text(v: &NodeView<'_>, e: Option<&SemEntry>) -> String {
    let role = e.map_or(v.role, |e| e.sem.role);
    if gorca_present::is_secret_role(role) {
        return gorca_i18n::t(M::ChooserRolePasswordField).to_owned();
    }
    if let Some(phrase) = landmark_phrase(role) {
        return phrase;
    }
    let press = e.map_or(gorca_model::sem::Press::NotToggle, |e| e.sem.press);
    gorca_present::roles::native_role(role, press)
        .word
        .map_or_else(String::new, |w| gorca_i18n::t(w).to_owned())
}

/// Label of an elements-list item (ADR-0034 §2.4): the fused accessible name, else the node's
/// own or subtree text for text-bearing roles, else its role word. A field's value and the text
/// or detail of a secret node never become a label.
pub(crate) fn element_label(doc: &WebDoc, id: DocNodeId) -> Arc<str> {
    let Some(v) = doc.node(id) else {
        return Arc::from("");
    };
    let e = sem_of(&v);
    let secret = crate::speakable::node_is_secret(&v) || crate::speakable::secret(doc, id);
    if let Some(name) = e
        .and_then(|e| e.name.as_deref())
        .or(v.name)
        .map(clean_element_label)
        .filter(|n| !n.is_empty())
    {
        return Arc::from(name);
    }
    if !secret {
        let role = e.map_or(v.role, |e| e.sem.role);
        if matches!(
            role,
            SemRole::Heading | SemRole::Link | SemRole::Button | SemRole::Tab
        ) {
            if let Some(t) = v.text.filter(|t| *t != "\u{FFFC}") {
                let t = clean_element_label(t);
                if !t.is_empty() {
                    return Arc::from(t);
                }
            }
            if let Some((start, end)) = doc.subtree_text_range(id) {
                let end = end.min(start.saturating_add(QUICK_NAV_CAP));
                let t = clean_element_label(&crate::speakable::text_in(doc, start, end));
                if !t.is_empty() {
                    return Arc::from(t);
                }
            }
        }
    }
    Arc::from(element_role_text(&v, e))
}

/// Detail of an elements-list item: table size, landmark kind, author's role description, link
/// description, else the role word of a control. Never a value and never secret text.
#[cfg(test)]
pub(crate) fn element_detail(doc: &WebDoc, id: DocNodeId) -> Option<Arc<str>> {
    let label = element_label(doc, id);
    element_detail_with_label(doc, id, &label)
}

/// [`element_detail`] when the caller already has [`element_label`] for the same node.
pub(crate) fn element_detail_with_label(
    doc: &WebDoc,
    id: DocNodeId,
    label: &str,
) -> Option<Arc<str>> {
    let v = doc.node(id)?;
    let e = sem_of(&v);
    let secret = crate::speakable::node_is_secret(&v) || crate::speakable::secret(doc, id);
    let role = e.map_or(v.role, |e| e.sem.role);
    if matches!(role, SemRole::Table | SemRole::Grid | SemRole::TreeGrid) {
        let (rows, cols) = table_dims(doc, id);
        let (rows, cols) = match e.and_then(|e| e.sem.grid) {
            Some(g) => (
                if g.row > 0 { g.row as usize } else { rows },
                if g.col > 0 { g.col as usize } else { cols },
            ),
            None => (rows, cols),
        };
        let text = gorca_i18n::msg!(WebTableWith, c = cols, r = rows);
        return (text != label).then(|| Arc::from(text));
    }
    let phrase = if let Some(p) = landmark_phrase(role) {
        p
    } else if role == SemRole::Heading {
        if secret {
            String::new()
        } else {
            e.and_then(|e| e.sem.description())
                .map(clean_element_label)
                .unwrap_or_default()
        }
    } else {
        let described = (!secret)
            .then(|| {
                e.and_then(|e| e.sem.role_description())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .flatten()
            .map(clean_element_label)
            .filter(|s| !s.is_empty());
        match described {
            Some(d) => d,
            None if role == SemRole::Link => (!secret)
                .then(|| e.and_then(|e| e.sem.description()).map(clean_element_label))
                .flatten()
                .unwrap_or_default(),
            None => element_role_text(&v, e),
        }
    };
    let phrase = phrase.trim();
    if phrase.is_empty() || phrase == label {
        None
    } else {
        Some(Arc::from(phrase))
    }
}

/// Rows and columns of a table node, from the tree (rows are `Row` descendants through at most
/// two group levels; columns are the widest row).
pub fn table_dims(doc: &WebDoc, id: DocNodeId) -> (usize, usize) {
    let role_of = |n: DocNodeId| doc.node(n).and_then(|v| sem_of(&v).map(|e| e.sem.role));
    let mut rows = 0usize;
    let mut cols = 0usize;
    let mut stack: Vec<(DocNodeId, u8)> = doc.children(id).map(|c| (c, 0)).collect();
    while let Some((n, depth)) = stack.pop() {
        let Some(v) = doc.node(n) else { continue };
        if role_of(n) == Some(SemRole::Row) {
            rows += 1;
            let w = doc
                .children(n)
                .filter(|c| {
                    doc.node(*c).is_some_and(|cv| {
                        matches!(
                            role_of(*c),
                            Some(
                                SemRole::Cell
                                    | SemRole::GridCell
                                    | SemRole::ColumnHeader
                                    | SemRole::RowHeader
                            )
                        ) && !cv.flags.contains(NodeFlags::HIDDEN)
                    })
                })
                .count();
            cols = cols.max(w);
        } else if depth < 2 && !v.flags.contains(NodeFlags::HIDDEN) {
            stack.extend(doc.children(n).map(|c| (c, depth + 1)));
        }
    }
    (rows, cols)
}

fn facts_of(
    doc: &WebDoc,
    id: DocNodeId,
    e: &SemEntry,
    pos: Option<&position::PositionLookup<'_>>,
) -> pb::ContainerFacts {
    let role = e.sem.role;
    if matches!(role, SemRole::Table | SemRole::Grid | SemRole::TreeGrid) {
        let (rows, cols) = table_dims(doc, id);
        return pb::ContainerFacts {
            rows,
            cols,
            ..pb::ContainerFacts::default()
        };
    }
    if matches!(role, SemRole::List | SemRole::Listbox) {
        // The core counts the items of the nearest list (ADR-0030); an extent it cannot vouch for
        // is no count (an O(1) read of the document index, no scan of the children).
        let extent = match pos {
            Some(p) => p.list_extent(doc, id),
            None => position::web_list_extent(doc, id),
        };
        return pb::ContainerFacts {
            list_items: extent
                .and_then(gorca_present::entry_count)
                .map(|n| n as usize),
            ..pb::ContainerFacts::default()
        };
    }
    if role == SemRole::Feed {
        // RL-3: a feed is suspect, hence OpenEnded: "list", never a count (ADR-0030 section 2.4).
        return pb::ContainerFacts::default();
    }
    pb::ContainerFacts::default()
}

fn container_fields(
    doc: &WebDoc,
    id: DocNodeId,
    v: &NodeView<'_>,
    pos: Option<&position::PositionLookup<'_>>,
) -> Option<Said> {
    if within_combobox(doc, id) {
        return None;
    }
    let e = sem_of(v)?;
    pb::container_fields(e, facts_of(doc, id, e, pos)).map(smallvec::SmallVec::into_vec)
}

/// Is `name` already part of what is said?
fn name_spoken(fields: &[Field], name: &str) -> bool {
    let name = name.trim().to_lowercase();
    fields.iter().any(|f| {
        matches!(f.kind, FieldKind::TEXT | FieldKind::NAME)
            && matches!(&f.content, Content::Text(t) if t.to_lowercase().contains(&name))
    })
}

/// "out of list", "out of table", "out of block quote" for the containers that hold `from` but
/// not `to` (innermost first).
fn leaving_fields(doc: &WebDoc, from: u32, to: u32) -> Said {
    let mut out = Vec::new();
    let Some((mut cur, _)) = doc.at_offset(from.min(doc.text_len().saturating_sub(1))) else {
        return out;
    };
    for _ in 0..64 {
        let Some(v) = doc.node(cur) else { break };
        if let Some(w) = sem_of(&v).and_then(pb::leaving_word)
            && !v.flags.contains(NodeFlags::HIDDEN)
            && node_holds(doc, cur, from)
            && !node_holds(doc, cur, to)
        {
            out.push(pb::role_word_field(w));
        }
        match doc.parent(cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    out
}

/// A node that was just announced and whose name was written by the author: say the name and
/// return the offset where its content ends (the content is not spoken). 0 for no override.
fn authored_name_fields(doc: &WebDoc, id: DocNodeId, v: &NodeView<'_>, out: &mut Said) -> u32 {
    let Some(name) = v.name.map(str::trim).filter(|n| !n.is_empty()) else {
        return 0;
    };
    if !sem_of(v).is_some_and(pb::takes_authored_name) {
        return 0;
    }
    out.push(name_field(name));
    doc.subtree_text_range(id).map_or(0, |(_, e)| e)
}

/// The name of a text field, said before its role (NVDA: name, role, content, states).
///
/// NVDA says it only when no label of the field is visible (`alwaysReportName`).
fn field_name_lead(doc: &WebDoc, e: &SemEntry, name: Option<&str>, id: DocNodeId) -> Option<Field> {
    let name = name.map(str::trim).filter(|n| !n.is_empty())?;
    (pb::leads_with_name(e) && !label_visible(doc, id, name)).then(|| name_field(name))
}

/// Lower case, letters and digits only: "Email:" and "Email *" are the label "email", and inline
/// labels that run together in the flat text ("Label A" "Label B") match the joined name.
fn squash(t: &str) -> String {
    t.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Is the label of the field `id` rendered as text right next to it? NVDA asks the label relation
/// (`getLabelInfo`); the mirror has none, so the nearest thing is an exact match: the text runs
/// immediately before the field and immediately after it (a run is the text between two controls
/// or line breaks), up to three each side, joined, are the whole name. Nothing weaker counts: a
/// word of the name inside some nearby text ("send" in "Send a message", "research" for
/// "Search") is not its label, and a redundant name beats a missing one.
fn label_visible(doc: &WebDoc, id: DocNodeId, name: &str) -> bool {
    let want = squash(name);
    let Some((s, e)) = doc.subtree_text_range(id) else {
        return false;
    };
    if want.is_empty() {
        return false;
    }
    let total = doc.text_len();
    let before = crate::speakable::text_in(doc, s.saturating_sub(LABEL_WINDOW), s);
    let after = crate::speakable::text_in(doc, e, e.saturating_add(LABEL_WINDOW / 2).min(total));
    let runs = |t: &str| -> Vec<String> {
        t.split(['\u{FFFC}', '\n'])
            .map(squash)
            .filter(|r| !r.is_empty())
            .collect()
    };
    let (before, after) = (runs(&before), runs(&after));
    // The runs next to the field only: stop at the first control or line break on each side.
    let near_before = before.len().min(3);
    let near_after = after.len().min(3);
    (0..=near_before).any(|i| {
        (0..=near_after).any(|j| {
            i + j > 0 && {
                let mut joined = String::new();
                before[before.len() - i..]
                    .iter()
                    .for_each(|r| joined.push_str(r));
                after[..j].iter().for_each(|r| joined.push_str(r));
                joined == want
            }
        })
    })
}

/// How far from a field its visible label is looked for (characters of the flat text).
const LABEL_WINDOW: u32 = 200;

/// The roles a control marker stands for (the marker path, not a container's).
fn marker_role_node(e: &SemEntry) -> bool {
    pb::leads_with_name(e)
        || matches!(
            e.sem.role,
            SemRole::Img
                | SemRole::Button
                | SemRole::Checkbox
                | SemRole::Radio
                | SemRole::Switch
                | SemRole::ProgressBar
        )
}

/// The literal text of a field (a name or a text run), `None` for a catalog word.
fn text_of(f: &Field) -> Option<&str> {
    if let Content::Text(t) = &f.content {
        Some(t)
    } else {
        None
    }
}

/// A container's name is dropped when its first line says it already ("Fruit table table"). The
/// error message of an invalid control is dropped when the description already says it: the text
/// of the error element lies in the same range, or the name or description holds the same text.
fn dedupe_names(fields: &mut Said) {
    let texts: Vec<String> = fields
        .iter()
        .filter(|f| f.kind == FieldKind::TEXT)
        .filter_map(|f| text_of(f).map(str::to_lowercase))
        .collect();
    let said: Vec<String> = fields
        .iter()
        .filter(|f| {
            f.kind == FieldKind::TEXT
                || f.kind == FieldKind::NAME
                || f.kind == FieldKind::DESCRIPTION
        })
        .filter_map(|f| text_of(f).map(|t| t.trim().to_lowercase()))
        .collect();
    fields.retain(|f| {
        let Content::Text(n) = &f.content else {
            return true;
        };
        match f.kind {
            FieldKind::NAME => {
                let n = n.trim().to_lowercase();
                n.is_empty() || !texts.iter().any(|t| t.contains(&n))
            }
            FieldKind::ERROR_TEXT => {
                let n = n.trim().to_lowercase();
                n.is_empty() || !said.iter().any(|t| t.contains(&n))
            }
            _ => true,
        }
    });
}

/// Describe the flat-text range `[a, b)` as a move from the cursor at `from` (BM-3 field diff): a
/// container or control that already holds `from` was entered earlier and is not announced again.
fn describe_from_fields(
    doc: &WebDoc,
    a: u32,
    b: u32,
    from: Option<u32>,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Said {
    let mut out: Said = Vec::new();
    let total = doc.text_len();
    let b = b.min(total).min(a.saturating_add(LINE_CAP));
    if a >= total {
        return out;
    }
    let Some((n0, local0)) = doc.at_offset(a) else {
        return out;
    };
    if let Some(f) = from {
        out.extend(leaving_fields(doc, f, a));
    }
    let mut skip_to: u32 = 0;
    // NVDA's run of clickables: the outermost owner entered says "clickable"; text ends the run.
    let mut in_click = false;
    // The list item this description enters first: its position closes the description.
    let mut pos_item: Option<DocNodeId> = None;
    let mut pre_item = false;
    // The selection state of the innermost selectable list item this description enters; a
    // row that is only its name gets it from `marker_fields` instead.
    let mut sel_field: Option<Field> = None;
    let mut chain: Vec<DocNodeId> = Vec::new();
    let mut cur = doc.parent(n0);
    while let Some(p) = cur {
        chain.push(p);
        cur = doc.parent(p);
    }
    for id in chain.into_iter().rev() {
        let Some(v) = doc.node(id) else { continue };
        if crate::vact::hidden_vbutton(doc, id, avail)
            || v.flags.contains(NodeFlags::HIDDEN)
            || eff_start(doc, id) != Some(a)
            || from.is_some_and(|f| node_holds(doc, id, f))
        {
            continue;
        }
        // The ancestors come outermost first: the innermost entered item wins (a line that starts
        // a nested list reads the nested list's position).
        if v.cats.intersects(Cat::LIST_ITEM) {
            pos_item = Some(id);
        }
        if let Some(e) = sem_of(&v)
            && let Some(f) = pb::list_item_selection_field(e)
        {
            sel_field = Some(f);
        }
        if v.flags.contains(NodeFlags::CLICKABLE) {
            if !in_click && bare_click_owner(doc, id, &v, pos) {
                out.push(pb::clickable_field());
            }
            in_click = true;
        }
        if announced_node(doc, id, &v) {
            if let Some(e) = sem_of(&v) {
                out.extend(field_name_lead(doc, e, v.name, id));
                out.extend(pb::enter_fields(e));
                if has_visible_vacts(doc, id, avail) {
                    out.push(actions_field());
                }
            }
            skip_to = skip_to.max(authored_name_fields(doc, id, &v, &mut out));
        } else if let Some(items) = container_fields(doc, id, &v, pos) {
            out.extend(items);
        }
    }
    let mut off = a - local0;
    for id in doc.preorder_from(n0) {
        let Some(v) = doc.node(id) else { continue };
        let own = doc.own_len(id).unwrap_or(0);
        let hidden = v.flags.contains(NodeFlags::HIDDEN);
        let eff = off + v.flags.lead_len();
        let first = id == n0;
        if !first && eff >= b {
            break;
        }
        let entered = if first { eff == a } else { eff >= a };
        let is_marker = v.text == Some("\u{FFFC}");
        let skip_vbutton = crate::vact::hidden_vbutton(doc, id, avail);
        // A node of the range is deeper than every ancestor above: the first one wins over them.
        if entered && !pre_item && v.cats.intersects(Cat::LIST_ITEM) && !skip_vbutton {
            pos_item = Some(id);
            pre_item = true;
        }
        if entered
            && !hidden
            && !is_marker
            && !skip_vbutton
            && let Some(e) = sem_of(&v)
            && let Some(f) = pb::list_item_selection_field(e)
        {
            sel_field = Some(f);
        }
        if entered
            && !hidden
            && !is_marker
            && !skip_vbutton
            && v.flags.contains(NodeFlags::CLICKABLE)
        {
            if !in_click && bare_click_owner(doc, id, &v, pos) {
                out.push(pb::clickable_field());
            }
            in_click = true;
        }
        if entered && announced_node(doc, id, &v) && !hidden && !is_marker && !skip_vbutton {
            if let Some(e) = sem_of(&v) {
                out.extend(field_name_lead(doc, e, v.name, id));
                out.extend(pb::enter_fields(e));
                if has_visible_vacts(doc, id, avail) {
                    out.push(actions_field());
                }
            }
            skip_to = skip_to.max(authored_name_fields(doc, id, &v, &mut out));
        }
        let lo = a.max(off).max(skip_to);
        let hi = b.min(off + own);
        if lo < hi {
            if is_marker {
                if !skip_vbutton
                    && eff >= lo
                    && eff < hi
                    && let Some(e) = sem_of(&v)
                {
                    if let Some(u) = pb::unlabeled_graphic(e) {
                        // The word leads the whole description.
                        out.insert(0, u);
                    }
                    // A named empty container keeps its type word ("search landmark", "region").
                    match container_fields(doc, id, &v, pos) {
                        Some(items) if !marker_role_node(e) => out.extend(items),
                        _ => {
                            let named_by = v.name.map(str::trim).filter(|n| !n.is_empty());
                            let seen = named_by.is_some_and(|n| label_visible(doc, id, n));
                            out.extend(pb::marker_fields(e, seen));
                            if e.sem.role == SemRole::ListItem {
                                // `marker_fields` already said this row's selection state.
                                sel_field = None;
                            }
                        }
                    }
                }
            } else {
                let t = crate::speakable::text_in(doc, lo, hi);
                let t = t.trim_matches('\n');
                // The text under a secret field is never read, by line or by say-all.
                if !t.is_empty() && !crate::speakable::secret(doc, id) {
                    out.push(text_run(t));
                    in_click = false;
                }
            }
        }
        off += own;
    }
    if let Some(f) = sel_field {
        out.push(f);
    }
    dedupe_names(&mut out);
    // Last field (ADR-0030 section 2.5); `report_items` strips it unless `report.position` is
    // `always`.
    if let Some(f) = pos_item
        .and_then(|id| match pos {
            Some(p) => p.item_answer(doc, id),
            None => position::web_item_answer(doc, id),
        })
        .and_then(|a| a.field())
    {
        out.push(f);
    }
    out
}

/// The text of the selected option of a combo box or list box.
fn selected_value(doc: &WebDoc, id: DocNodeId) -> Option<String> {
    for n in doc.subtree(id).skip(1) {
        let v = doc.node(n)?;
        if sem_of(&v).is_some_and(|e| {
            e.sem.select == Select::On
                && matches!(
                    e.sem.role,
                    SemRole::MenuItem | SemRole::ListItem | SemRole::Option
                )
        }) {
            let t = v.name.filter(|t| !t.is_empty()).or(v.text)?;
            return Some(t.trim().to_owned());
        }
    }
    None
}

fn describe_node_from_fields(
    doc: &WebDoc,
    id: DocNodeId,
    from: Option<u32>,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Said {
    let Some(v) = doc.node(id) else {
        return Vec::new();
    };
    if crate::vact::hidden_vbutton(doc, id, avail) {
        return Vec::new();
    }
    let Some(a) = eff_start(doc, id) else {
        return Vec::new();
    };
    let Some((_, end)) = doc.subtree_text_range(id) else {
        return Vec::new();
    };
    let entry = sem_of(&v);
    let container = container_fields(doc, id, &v, pos).is_some();
    let mut b = end.min(a + QUICK_NAV_CAP);
    if container {
        let (_, line_end) = doc.line_range(a);
        b = b.min(line_end.max(a));
    }
    let mut items = if a < b {
        describe_from_fields(doc, a, b, from, pos, avail)
    } else {
        Vec::new()
    };
    if container
        && !from.is_some_and(|f| node_holds(doc, id, f))
        && !items.iter().any(|i| i.kind == FieldKind::ROLE)
        && let Some(mut head) = container_fields(doc, id, &v, pos)
    {
        head.append(&mut items);
        items = head;
    }
    // A secret field is named and announced, never read: whatever text or value the mirror holds
    // under it (the source's bullets included) stays out of the description.
    if crate::speakable::node_is_secret(&v) {
        items.retain(|i| i.kind != FieldKind::TEXT && i.kind != FieldKind::VALUE);
    }
    let announced_here = items.iter().any(|i| i.kind == FieldKind::ROLE);
    if !announced_here
        && announced_node(doc, id, &v)
        && let Some(e) = entry
    {
        let mut pre: Said = pb::enter_fields(e).into_vec();
        if has_visible_vacts(doc, id, avail) {
            pre.push(actions_field());
        }
        pre.append(&mut items);
        items = pre;
    }
    if !announced_here && entry.is_some_and(|e| e.sem.role == SemRole::Separator) {
        items.insert(0, pb::role_word_field(M::RoleSeparator));
    }
    if let Some(e) = entry
        && pb::is_named_control(e)
        && let Some(n) = v.name.filter(|n| !n.is_empty())
        && !name_spoken(&items, n)
    {
        items.insert(0, name_field(n));
    }
    if entry.is_some_and(|e| e.sem.role == SemRole::Combobox)
        && let Some(val) = selected_value(doc, id)
        && !val.is_empty()
    {
        items.push(text_run(&val));
    }
    let mut pre: Said = Vec::new();
    if v.flags.contains(NodeFlags::FRAME) {
        pre.push(pb::role_word_field(M::WebFrame));
        let holder = doc
            .parent(id)
            .and_then(|p| doc.node(p))
            .filter(|p| {
                sem_of(p).is_none_or(|e| {
                    matches!(
                        e.sem.role,
                        SemRole::Unknown | SemRole::Generic | SemRole::Iframe
                    )
                })
            })
            .and_then(|p| p.name)
            .filter(|n| !n.is_empty());
        if let Some(n) = holder.or(v.name.filter(|n| !n.is_empty())) {
            pre.push(name_field(n));
        }
    } else if v.flags.contains(NodeFlags::ARTICLE) {
        pre.push(pb::role_word_field(M::WebArticle));
    }
    if !pre.is_empty() {
        pre.append(&mut items);
        items = pre;
    }
    if let Some(e) = entry
        && let Some(d) = pb::speakable_description(e)
        && let Content::Text(t) = &d.content
        && !name_spoken(&items, t)
    {
        items.push(d);
    }
    dedupe_names(&mut items);
    items
}

fn dummy_key() -> NodeKey {
    NodeKey {
        app: gorca_model::AppId {
            connector: gorca_model::ConnectorId(0),
            serial: 0,
        },
        local: gorca_model::LocalId(0),
    }
}

/// Render the fields of one description into the items the commands speak.
pub fn items_of(fields: Said, reason: Reason) -> Vec<Item> {
    if fields.is_empty() {
        return Vec::new();
    }
    let ir = PresIr::new(reason, dummy_key(), 0, fields.into());
    let opts = RenderOpts {
        description_pause: true,
        lang: gorca_i18n::language(),
        ..RenderOpts::default()
    };
    render_fields(&ir, opts)
        .into_iter()
        .map(|(at, tok)| {
            let field = &ir.fields[at];
            let text = tok.text.as_str().to_owned();
            match field.kind {
                FieldKind::NAME => Item::Name(text),
                FieldKind::ROLE if field.content.msg_key() == Some("web-list-with") => {
                    Item::ListCount(text)
                }
                FieldKind::ROLE => Item::Role(text),
                // A state is always a catalog word.
                FieldKind::STATE => {
                    let word = match tok.text {
                        TokenText::Static(w) => w,
                        TokenText::Shared(_) | TokenText::Owned(_) => "",
                    };
                    if field.origin.row == pb::ROW_BROWSE_CLICKABLE {
                        Item::Clickable(word)
                    } else {
                        Item::State(word)
                    }
                }
                FieldKind::LEVEL | FieldKind::ERROR_TEXT => Item::Info(text),
                FieldKind::DESCRIPTION => Item::Desc(text),
                FieldKind::POSITION => Item::Position(text),
                FieldKind::ACTIONS => {
                    let word = match tok.text {
                        TokenText::Static(w) => w,
                        TokenText::Shared(_) | TokenText::Owned(_) => "",
                    };
                    Item::Actions(word)
                }
                _ => Item::Text(text),
            }
        })
        .collect()
}

/// `report.clickable = false`: the items without the "clickable" word.
pub fn without_clickable(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .filter(|i| !matches!(i, Item::Clickable(_)))
        .cloned()
        .collect()
}

/// `report.actions_hint` is not `word`: the hint Field stays out of browse lines.
pub fn without_actions(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .filter(|i| !matches!(i, Item::Actions(_)))
        .cloned()
        .collect()
}

/// `report.position` is not `always`: browse mode does not say the position (ADR-0030 Q-3).
pub fn without_position(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .filter(|i| !matches!(i, Item::Position(_)))
        .cloned()
        .collect()
}

/// `report.list_item_count = false`: a list entry is just "list".
pub fn without_list_count(items: &[Item]) -> Vec<Item> {
    items
        .iter()
        .map(|i| {
            if matches!(i, Item::ListCount(_)) {
                Item::Role(gorca_i18n::t(gorca_i18n::MsgId::RoleList).to_owned())
            } else {
                i.clone()
            }
        })
        .collect()
}

/// `browse.description_pause = false`: the description follows the other words like any segment.
pub fn strip_pause(u: &mut gorca_model::Utterance) {
    for seg in &mut u.segments {
        if seg.kind == gorca_model::SegmentKind::Description {
            seg.kind = gorca_model::SegmentKind::Text;
        }
    }
}

#[cfg(test)]
/// The items of the range `[a, b)` as a move from the cursor at `from` (BM-3 field diff).
pub fn describe_from(doc: &WebDoc, a: u32, b: u32, from: Option<u32>) -> Vec<Item> {
    describe_from_with(doc, a, b, from, None, VactAvail::all())
}

/// The items of the flat range `[a, b)` as review composes them (ADR-0035 2.2, 2.3): the same
/// fused doc semantics as browse, with `Reason::Review` and no reader-only position memo or
/// virtual actions. A Document review line and its zones are built from this; secret text is
/// never read.
pub(crate) fn review_from(doc: &WebDoc, a: u32, b: u32) -> Vec<Item> {
    items_of(
        describe_from_fields(doc, a, b, None, None, VactAvail::default()),
        Reason::Review,
    )
}

/// [`review_from`] for one node: its own line description with its role announced first (quick
/// navigation and Document object review).
pub(crate) fn review_node_from(doc: &WebDoc, id: DocNodeId) -> Vec<Item> {
    items_of(
        describe_node_from_fields(doc, id, None, None, VactAvail::default()),
        Reason::Review,
    )
}

/// [`describe_from`] with the Reader's position memo (per-list verdict cache and RL-4 memory).
pub(crate) fn describe_from_with(
    doc: &WebDoc,
    a: u32,
    b: u32,
    from: Option<u32>,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Vec<Item> {
    items_of(
        describe_from_fields(doc, a, b, from, pos, avail),
        Reason::BrowseLine {
            entered: from.is_none(),
        },
    )
}

#[cfg(test)]
/// Describe the flat-text range `[a, b)`.
pub fn describe(doc: &WebDoc, a: u32, b: u32) -> Vec<Item> {
    describe_from(doc, a, b, None)
}

/// [`describe`] with the Reader's position memo.
pub(crate) fn describe_with(
    doc: &WebDoc,
    a: u32,
    b: u32,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Vec<Item> {
    describe_from_with(doc, a, b, None, pos, avail)
}

#[cfg(test)]
/// [`describe_node`] for a move from the cursor at `from`: containers the cursor is already in
/// are not announced again.
pub fn describe_node_from(doc: &WebDoc, id: DocNodeId, from: Option<u32>) -> Vec<Item> {
    describe_node_from_with(doc, id, from, None, VactAvail::all())
}

/// [`describe_node_from`] with the Reader's position memo.
pub(crate) fn describe_node_from_with(
    doc: &WebDoc,
    id: DocNodeId,
    from: Option<u32>,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Vec<Item> {
    items_of(
        describe_node_from_fields(doc, id, from, pos, avail),
        Reason::QuickNav,
    )
}

#[cfg(test)]
/// The items for a quick-nav target: its own text range with its role announced first (LP-4).
pub fn describe_node(doc: &WebDoc, id: DocNodeId) -> Vec<Item> {
    describe_node_from(doc, id, None)
}

/// [`describe_node`] with the Reader's position memo.
pub(crate) fn describe_node_with(
    doc: &WebDoc,
    id: DocNodeId,
    pos: Option<&position::PositionLookup<'_>>,
    avail: VactAvail,
) -> Vec<Item> {
    describe_node_from_with(doc, id, None, pos, avail)
}

/// Group items into utterance segments. Text is verbalised with the punctuation level and the
/// symbol table of `o` (a character read alone is always named), so web content speaks its
/// symbols like any other text (VB-1/VB-2).
pub fn segments(items: &[Item], o: &VerbalizeOpts) -> SmallVec<[Segment; 4]> {
    let v = Verbalizer;
    items
        .iter()
        .filter_map(|i| {
            let t = i.text().trim();
            // An icon font's glyph (private use) draws a symbol and speaks as noise.
            if t.is_empty() || t.chars().all(gorca_model::text::is_icon_glyph) {
                return None;
            }
            let text = match i {
                Item::Char(_) => v.unit(t, How::Char, o),
                Item::Text(_) | Item::Name(_) | Item::Lead(_) | Item::Info(_) => {
                    v.unit(t, How::Text, o)
                }
                // A description keeps its own kind and is symbol-processed once, by
                // `Reader::symbolize` at the speech sink (which handles that kind too).
                Item::Role(_)
                | Item::ListCount(_)
                | Item::State(_)
                | Item::Clickable(_)
                | Item::Actions(_)
                | Item::Desc(_)
                | Item::Position(_) => t.to_owned(),
            };
            // A capital read alone gets the capital pitch (`speech.caps = "pitch"`).
            let capital = matches!(i, Item::Char(_))
                && o.caps.marks()
                && t.chars().count() == 1
                && t.chars().all(char::is_uppercase);
            (!text.is_empty()).then(|| {
                Segment::new(
                    Arc::from(text),
                    match i.kind() {
                        _ if capital => SegmentKind::Capital,
                        SegmentKind::Text => SegmentKind::Said,
                        other @ (SegmentKind::Role
                        | SegmentKind::State
                        | SegmentKind::Value
                        | SegmentKind::Description
                        | SegmentKind::Said
                        | SegmentKind::Capital) => other,
                    },
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_doc::web::{DocOp, NodeSpec, SubtreeSpec};
    use gorca_doc_source_api::web_attrs;

    use super::*;
    use crate::doc_actor::legacy_sem_tests::{fuse_spec, hinted};
    use gorca_model::{Role, StateSet};

    fn leaf(role: Role) -> NodeSpec {
        NodeSpec::new(gorca_model::testing::sem_role(role))
    }

    fn with_states(n: NodeSpec, st: StateSet) -> NodeSpec {
        hinted(n, st, &[], None)
    }

    // body: h2 "Products", p ["Go to " link "docs" " now"], a check box and an image "logo".
    fn page() -> WebDoc {
        let mut d = WebDoc::new(5);
        let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
        let h2 = SubtreeSpec::with_children(
            leaf(Role::Heading).level(2).flags(blk),
            vec![SubtreeSpec::leaf(leaf(Role::StaticText).text("Products"))],
        );
        let p = SubtreeSpec::with_children(
            leaf(Role::Paragraph).flags(blk),
            vec![
                SubtreeSpec::leaf(leaf(Role::StaticText).text("Go to ")),
                SubtreeSpec::with_children(
                    with_states(leaf(Role::Link), StateSet::VISITED | StateSet::ENABLED),
                    vec![SubtreeSpec::leaf(leaf(Role::StaticText).text("docs"))],
                ),
                SubtreeSpec::leaf(leaf(Role::StaticText).text(" now")),
            ],
        );
        let cb = SubtreeSpec::leaf(with_states(
            leaf(Role::CheckBox).flags(blk).text("\u{FFFC}"),
            StateSet::ENABLED | StateSet::CHECKED,
        ));
        let img = SubtreeSpec::leaf(leaf(Role::Image).flags(blk).text("\u{FFFC}").name("logo"));
        let root = SubtreeSpec::with_children(leaf(Role::DocumentWeb), vec![h2, p, cb, img]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(fuse_spec(root)),
            })
            .is_ok()
        );
        d
    }

    fn say(items: &[Item]) -> String {
        items
            .iter()
            .flat_map(|i| i.text().split_whitespace())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn line_of(d: &WebDoc, n: u32) -> String {
        let s = d.line_start(n).unwrap();
        let (_, e) = d.line_range(s);
        say(&describe(d, s, e))
    }

    #[test]
    fn a_heading_line_announces_its_level_before_the_text() {
        let d = page();
        assert_eq!(
            d.text_in(0, d.text_len()),
            "\nProducts\nGo to docs now\n\u{FFFC}\n\u{FFFC}"
        );
        assert_eq!(line_of(&d, 1), "heading level 2 Products");
    }

    #[test]
    fn a_link_inside_a_line_is_announced_where_it_starts() {
        let d = page();
        assert_eq!(line_of(&d, 2), "Go to visited link docs now");
        // Starting the range inside the link does not announce it again.
        let s = d.line_start(2).unwrap() + 7;
        let (_, e) = d.line_range(s);
        assert_eq!(say(&describe(&d, s, e)), "ocs now");
    }

    #[test]
    fn markers_speak_role_state_and_name() {
        let d = page();
        assert_eq!(line_of(&d, 3), "check box checked");
        assert_eq!(line_of(&d, 4), "logo graphic");
    }

    #[test]
    fn quick_nav_describes_the_node_with_its_role_first() {
        let d = page();
        let h = d.first_of(gorca_doc::web::Cat::HEADING).unwrap();
        assert_eq!(say(&describe_node(&d, h)), "heading level 2 Products");
        let l = d.first_of(gorca_doc::web::Cat::LINK).unwrap();
        assert_eq!(say(&describe_node(&d, l)), "visited link docs");
    }

    fn named(role: Role, name: &str) -> NodeSpec {
        leaf(role).name(name)
    }

    // main "Main content" > [ul > 2 li], then a form field "Search term", a combo box "Country"
    // with options, a 2x2 table "Fruit".
    fn containers() -> WebDoc {
        let mut d = WebDoc::new(7);
        let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
        let txt = |t: &str| SubtreeSpec::leaf(leaf(Role::StaticText).text(t));
        let li =
            |t: &str| SubtreeSpec::with_children(leaf(Role::ListItem).flags(blk), vec![txt(t)]);
        let ul =
            SubtreeSpec::with_children(leaf(Role::List).flags(blk), vec![li("One"), li("Two")]);
        let main = SubtreeSpec::with_children(
            hinted(
                named(Role::Landmark, "Main content"),
                StateSet::empty(),
                &[(web_attrs::TAG, "main"), (web_attrs::XML_ROLES, "main")],
                None,
            )
            .flags(blk),
            vec![ul],
        );
        let edit = SubtreeSpec::leaf(with_states(
            named(Role::TextEntry, "Search term")
                .flags(blk)
                .text("\u{FFFC}"),
            StateSet::ENABLED | StateSet::EDITABLE,
        ));
        let opt = |n: &str, sel: bool| {
            SubtreeSpec::leaf(with_states(
                named(Role::MenuItem, n),
                if sel {
                    StateSet::SELECTED
                } else {
                    StateSet::empty()
                },
            ))
        };
        let combo = SubtreeSpec::with_children(
            with_states(
                named(Role::ComboBox, "Country").flags(blk).text("\u{FFFC}"),
                StateSet::ENABLED,
            ),
            vec![SubtreeSpec::with_children(
                leaf(Role::Menu),
                vec![opt("Albania", true), opt("Belgium", false)],
            )],
        );
        let cell = |t: &str| SubtreeSpec::with_children(leaf(Role::Cell).flags(blk), vec![txt(t)]);
        let row = |a: &str, b: &str| {
            SubtreeSpec::with_children(leaf(Role::Row).flags(blk), vec![cell(a), cell(b)])
        };
        let table = SubtreeSpec::with_children(
            named(Role::Table, "Fruit").flags(blk),
            vec![row("a", "b"), row("c", "d")],
        );
        let root =
            SubtreeSpec::with_children(leaf(Role::DocumentWeb), vec![main, edit, combo, table]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(fuse_spec(root)),
            })
            .is_ok()
        );
        d
    }

    #[test]
    fn entering_a_landmark_and_a_list_is_announced_on_the_first_line() {
        let d = containers();
        let m = d.first_of(gorca_doc::web::Cat::LANDMARK).unwrap();
        let s = super::super::cursor::content_start(&d, m).unwrap();
        let (_, e) = d.line_range(s);
        // Browse mode does not say the position by default: `report_items` strips it.
        assert_eq!(
            say(&without_position(&describe(&d, s, e))),
            "Main content main landmark list with 2 items One"
        );
        assert_eq!(
            say(&describe(&d, s, e)),
            "Main content main landmark list with 2 items One 1 of 2"
        );
        // The second item enters nothing but itself.
        let (_, e1) = d.line_range(s);
        let (s2, e2) = d.line_range(e1 + 1);
        assert_eq!(say(&without_position(&describe(&d, s2, e2))), "Two");
        assert_eq!(say(&describe(&d, s2, e2)), "Two 2 of 2");
    }

    #[test]
    fn selectable_list_item_text_says_selected_and_not_selected() {
        let mut d = WebDoc::new(7);
        let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
        let txt = |t: &str| SubtreeSpec::leaf(leaf(Role::StaticText).text(t));
        let li =
            |t: &str| SubtreeSpec::with_children(leaf(Role::ListItem).flags(blk), vec![txt(t)]);
        let ul = SubtreeSpec::with_children(
            leaf(Role::List).flags(blk),
            vec![li("First"), li("Second"), li("Plain")],
        );
        let root = SubtreeSpec::with_children(leaf(Role::DocumentWeb), vec![ul]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(fuse_spec(root)),
            })
            .is_ok()
        );
        // A plugin patches the row role to ListItem and its selection state (the Telegram
        // message row shape: Select::On/Off on ListItem with text content of its own).
        let items: Vec<DocNodeId> = d
            .preorder()
            .filter(|id| {
                d.node(*id)
                    .is_some_and(|v| v.cats.intersects(Cat::LIST_ITEM))
            })
            .collect();
        assert_eq!(items.len(), 3);
        for (id, select) in items.iter().zip([
            gorca_model::sem::Select::On,
            gorca_model::sem::Select::Off,
            gorca_model::sem::Select::NotSelectable,
        ]) {
            let mut data = d
                .node(*id)
                .and_then(|v| v.data.cloned())
                .unwrap_or_default();
            let mut sem = gorca_model::sem::SemEntry::default();
            sem.sem.role = SemRole::ListItem;
            sem.sem.select = select;
            data.sem = Some(Arc::new(sem));
            assert!(
                d.apply(&DocOp::SetProps {
                    id: *id,
                    patch: gorca_doc::web::PropsPatch {
                        data: Some(Some(Arc::new(data))),
                        ..gorca_doc::web::PropsPatch::default()
                    },
                })
                .is_ok()
            );
        }
        let said = (0..8)
            .filter_map(|k| d.line_start(k))
            .map(|s| say(&without_position(&describe(&d, s, d.line_range(s).1))))
            .collect::<Vec<_>>();
        assert!(
            said.iter().any(|t| t.ends_with("First selected")),
            "{said:?}"
        );
        assert!(said.iter().any(|t| t == "Second not selected"), "{said:?}");
        assert!(said.iter().any(|t| t == "Plain"), "{said:?}");
        assert_eq!(
            say(&without_position(&describe_node(&d, items[1]))),
            "Second not selected"
        );
    }

    #[test]
    fn a_line_that_starts_a_nested_list_reads_the_nested_items_position() {
        // ul > [li Alpha, li > ul > [li Sub one, li Sub two], li Beta]; with `always` the line of
        // "Sub one" says the nested list's "1 of 2", not the outer item's "2 of 3" (ADR-0030).
        let mut d = WebDoc::new(7);
        let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
        let txt = |t: &str| SubtreeSpec::leaf(leaf(Role::StaticText).text(t));
        let li =
            |t: &str| SubtreeSpec::with_children(leaf(Role::ListItem).flags(blk), vec![txt(t)]);
        let inner = SubtreeSpec::with_children(
            leaf(Role::List).flags(blk),
            vec![li("Sub one"), li("Sub two")],
        );
        let holder = SubtreeSpec::with_children(leaf(Role::ListItem).flags(blk), vec![inner]);
        let outer = SubtreeSpec::with_children(
            leaf(Role::List).flags(blk),
            vec![li("Alpha"), holder, li("Beta")],
        );
        let root = SubtreeSpec::with_children(leaf(Role::DocumentWeb), vec![outer]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(fuse_spec(root)),
            })
            .is_ok()
        );
        let said = (0..12)
            .filter_map(|k| d.line_start(k))
            .map(|s| say(&describe(&d, s, d.line_range(s).1)))
            .find(|t| t.contains("Sub one"))
            .unwrap_or_default();
        assert!(said.ends_with("Sub one 1 of 2"), "{said}");
    }

    #[test]
    fn quick_nav_to_a_list_or_landmark_says_what_it_is_then_one_line() {
        let d = containers();
        let l = d.first_of(gorca_doc::web::Cat::LIST).unwrap();
        assert_eq!(
            say(&without_position(&describe_node(&d, l))),
            "Main content main landmark list with 2 items One"
        );
        let m = d.first_of(gorca_doc::web::Cat::LANDMARK).unwrap();
        assert_eq!(
            say(&without_position(&describe_node(&d, m))),
            "Main content main landmark list with 2 items One"
        );
        let t = d.first_of(gorca_doc::web::Cat::TABLE).unwrap();
        assert_eq!(
            say(&describe_node(&d, t)),
            "Fruit table with 2 columns and 2 rows a"
        );
    }

    #[test]
    fn a_form_control_on_quick_nav_leads_with_its_name_and_a_combo_with_its_value() {
        let d = containers();
        let e = d.first_of(gorca_doc::web::Cat::EDIT).unwrap();
        assert_eq!(say(&describe_node(&d, e)), "Search term edit blank");
        let c = d.first_of(gorca_doc::web::Cat::COMBOBOX).unwrap();
        assert_eq!(say(&describe_node(&d, c)), "Country combo box Albania");
    }

    // ---- M8b: ARIA names, roles, states, descriptions ---------------------------------------

    fn aria_node(
        role: Role,
        st: StateSet,
        attrs: &[(gorca_model::AttrKey, &str)],
        desc: Option<&str>,
    ) -> NodeSpec {
        crate::doc_actor::legacy_sem_tests::hinted_as(Some(role), leaf(role), st, attrs, desc)
    }

    fn blk() -> NodeFlags {
        NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE
    }

    fn doc_of(children: Vec<SubtreeSpec>) -> WebDoc {
        let mut d = WebDoc::new(9);
        let root = SubtreeSpec::with_children(leaf(Role::DocumentWeb), children);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(fuse_spec(root)),
            })
            .is_ok()
        );
        d
    }

    fn txt(t: &str) -> SubtreeSpec {
        SubtreeSpec::leaf(leaf(Role::StaticText).text(t))
    }

    /// A node that is only its name (a chat message, an article) presents the name as its content,
    /// at any role; a named link that has text is not read twice.
    #[test]
    fn a_named_node_without_content_presents_its_name() {
        let item = |role: Role, name: &str| {
            SubtreeSpec::leaf(
                aria_node(role, StateSet::ENABLED, &[], None)
                    .name(name)
                    .flags(blk())
                    .text("\u{FFFC}"),
            )
        };
        let d = doc_of(vec![
            item(Role::ListItem, "Alice, 10:42, hello"),
            item(Role::Panel, "Bob, 10:43, hi"),
        ]);
        assert!(
            line_of(&d, 1).contains("Alice, 10:42, hello"),
            "{}",
            line_of(&d, 1)
        );
        assert!(
            line_of(&d, 2).contains("Bob, 10:43, hi"),
            "{}",
            line_of(&d, 2)
        );
        // A link with a name and the same text says it once.
        let link = SubtreeSpec::with_children(
            aria_node(
                Role::Link,
                StateSet::ENABLED,
                &[(web_attrs::EXPLICIT_NAME, "true"), (web_attrs::TAG, "a")],
                None,
            )
            .name("Reply")
            .flags(blk()),
            vec![txt("Reply")],
        );
        let d = doc_of(vec![link]);
        assert_eq!(
            line_of(&d, 1).matches("Reply").count(),
            1,
            "{}",
            line_of(&d, 1)
        );
    }

    /// A named empty landmark keeps its type word, a group its role word.
    #[test]
    fn a_named_empty_container_keeps_its_type_word() {
        let lm = SubtreeSpec::leaf(
            hinted(
                named(Role::Landmark, "Find"),
                StateSet::empty(),
                &[(web_attrs::TAG, "div"), (web_attrs::XML_ROLES, "search")],
                None,
            )
            .flags(blk())
            .text("\u{FFFC}"),
        );
        let d = doc_of(vec![lm]);
        assert_eq!(line_of(&d, 1), "Find search landmark");
    }

    /// R2 review probe: unrelated nearby text that merely contains the field name as a
    /// substring ("research" holds "search", "New messages" holds "message") is not a label.
    #[test]
    fn review_r2_probe_substring_text_is_not_a_visible_label() {
        let attrs = [(web_attrs::TAG, "input")];
        let field = |name: &str| {
            SubtreeSpec::leaf(
                aria_node(
                    Role::TextEntry,
                    StateSet::ENABLED | StateSet::EDITABLE,
                    &attrs,
                    None,
                )
                .name(name)
                .text("\u{FFFC}"),
            )
        };
        let d = doc_of(vec![
            SubtreeSpec::with_children(
                leaf(Role::Paragraph).flags(blk()),
                vec![txt("Read the research notes first.")],
            ),
            SubtreeSpec::with_children(leaf(Role::Paragraph).flags(blk()), vec![field("Search")]),
            SubtreeSpec::with_children(
                leaf(Role::Paragraph).flags(blk()),
                vec![txt("3 new messages")],
            ),
            SubtreeSpec::with_children(leaf(Role::Paragraph).flags(blk()), vec![field("Message")]),
        ]);
        assert_eq!(line_of(&d, 2), "Search edit blank");
        assert_eq!(line_of(&d, 4), "Message edit blank");
    }

    /// A field says its name on the line only when its label is not visible next to it: a label
    /// split over several runs is the same text.
    #[test]
    fn a_visible_multi_run_label_is_not_said_twice() {
        let attrs = [(web_attrs::TAG, "input")];
        let field = |name: &str| {
            SubtreeSpec::leaf(
                aria_node(
                    Role::TextEntry,
                    StateSet::ENABLED | StateSet::EDITABLE,
                    &attrs,
                    None,
                )
                .name(name)
                .text("\u{FFFC}"),
            )
        };
        let d = doc_of(vec![
            SubtreeSpec::with_children(
                leaf(Role::Paragraph).flags(blk()),
                vec![txt("Email "), txt("address"), field("Email address")],
            ),
            SubtreeSpec::with_children(
                leaf(Role::Paragraph).flags(blk()),
                vec![field("Search words")],
            ),
        ]);
        assert_eq!(line_of(&d, 1), "Email address edit blank");
        assert_eq!(line_of(&d, 2), "Search words edit blank");
    }

    /// NVDA's field line: name, role, content, states.
    #[test]
    fn a_text_field_line_leads_with_its_name() {
        let attrs = [(web_attrs::TAG, "input")];
        let empty = SubtreeSpec::leaf(
            aria_node(
                Role::TextEntry,
                StateSet::ENABLED | StateSet::EDITABLE,
                &attrs,
                None,
            )
            .name("Subject")
            .flags(blk())
            .text("\u{FFFC}"),
        );
        let d = doc_of(vec![empty]);
        assert_eq!(line_of(&d, 1), "Subject edit blank");
        let filled = SubtreeSpec::with_children(
            aria_node(
                Role::TextEntry,
                StateSet::ENABLED | StateSet::EDITABLE,
                &attrs,
                None,
            )
            .name("Subject")
            .flags(blk()),
            vec![txt("hello")],
        );
        let d = doc_of(vec![filled]);
        assert_eq!(line_of(&d, 1), "Subject edit hello");
    }

    #[test]
    fn an_authored_name_replaces_the_visible_text_of_a_button_or_link() {
        let author = [
            (web_attrs::EXPLICIT_NAME, "true"),
            (web_attrs::TAG, "button"),
        ];
        let btn = SubtreeSpec::with_children(
            aria_node(Role::Button, StateSet::ENABLED, &author, None)
                .name("Search the site")
                .flags(blk()),
            vec![txt("magnifier")],
        );
        let plain = SubtreeSpec::with_children(
            aria_node(
                Role::Button,
                StateSet::ENABLED,
                &[(web_attrs::TAG, "button")],
                None,
            )
            .name("Save draft")
            .flags(blk()),
            vec![txt("Save draft")],
        );
        let link = SubtreeSpec::with_children(
            aria_node(
                Role::Link,
                StateSet::ENABLED,
                &[(web_attrs::EXPLICIT_NAME, "true")],
                None,
            )
            .name("Read more about pandas")
            .flags(blk()),
            vec![txt("Read more")],
        );
        let d = doc_of(vec![btn, plain, link]);
        assert_eq!(line_of(&d, 1), "button Search the site");
        assert_eq!(line_of(&d, 2), "button Save draft");
        assert_eq!(line_of(&d, 3), "link Read more about pandas");
        let b = d.first_of(gorca_doc::web::Cat::BUTTON).unwrap();
        assert_eq!(say(&describe_node(&d, b)), "button Search the site");
    }

    #[test]
    fn switches_tabs_and_toggles_say_their_nvda_words() {
        let sw = |on: bool| {
            SubtreeSpec::with_children(
                aria_node(
                    Role::ToggleButton,
                    if on {
                        StateSet::ENABLED | StateSet::CHECKED
                    } else {
                        StateSet::ENABLED
                    },
                    &[(web_attrs::XML_ROLES, "switch"), (web_attrs::TAG, "button")],
                    None,
                )
                .flags(blk()),
                vec![txt("Notifications")],
            )
        };
        let tab = SubtreeSpec::with_children(
            aria_node(
                Role::Tab,
                StateSet::ENABLED | StateSet::SELECTED | StateSet::SELECTABLE,
                &[(web_attrs::XML_ROLES, "tab"), (web_attrs::TAG, "button")],
                None,
            )
            .flags(blk()),
            vec![txt("Nils Frahm")],
        );
        let toggle = SubtreeSpec::with_children(
            aria_node(
                Role::ToggleButton,
                StateSet::ENABLED,
                &[(web_attrs::TAG, "button")],
                None,
            )
            .flags(blk()),
            vec![txt("Italic")],
        );
        let d = doc_of(vec![sw(true), sw(false), tab, toggle]);
        assert_eq!(line_of(&d, 1), "switch on Notifications");
        assert_eq!(line_of(&d, 2), "switch off Notifications");
        assert_eq!(line_of(&d, 3), "tab selected Nils Frahm");
        assert_eq!(line_of(&d, 4), "toggle button not pressed Italic");
    }

    #[test]
    fn tree_items_say_level_and_expansion_and_links_say_current() {
        let ti = |t: &str, st: StateSet, lvl: &str| {
            SubtreeSpec::with_children(
                aria_node(
                    Role::TreeItem,
                    st,
                    &[
                        (web_attrs::XML_ROLES, "treeitem"),
                        (web_attrs::LEVEL, lvl),
                        (web_attrs::TAG, "li"),
                    ],
                    None,
                )
                .flags(blk()),
                vec![txt(t)],
            )
        };
        let cur = SubtreeSpec::with_children(
            aria_node(
                Role::Link,
                StateSet::ENABLED,
                &[(web_attrs::CURRENT, "page"), (web_attrs::TAG, "a")],
                None,
            )
            .flags(blk()),
            vec![txt("Gadgets")],
        );
        let d = doc_of(vec![
            ti("Documents", StateSet::ENABLED | StateSet::EXPANDED, "1"),
            ti("Pictures", StateSet::ENABLED | StateSet::COLLAPSED, "1"),
            cur,
        ]);
        assert_eq!(line_of(&d, 1), "tree view item expanded level 1 Documents");
        assert_eq!(line_of(&d, 2), "tree view item collapsed level 1 Pictures");
        assert_eq!(line_of(&d, 3), "link current page Gadgets");
    }

    #[test]
    fn a_hit_on_a_field_says_its_description_after_a_pause_and_its_error_text() {
        let field = SubtreeSpec::leaf(
            aria_node(
                Role::TextEntry,
                StateSet::ENABLED | StateSet::EDITABLE | StateSet::INVALID | StateSet::REQUIRED,
                &[
                    (web_attrs::TAG, "input"),
                    (
                        web_attrs::ERROR_TEXT,
                        "Enter an address like name@example.com",
                    ),
                ],
                Some("At least six characters"),
            )
            .name("Email address")
            .flags(blk())
            .text("\u{FFFC}"),
        );
        let d = doc_of(vec![field]);
        let e = d.first_of(gorca_doc::web::Cat::EDIT).unwrap();
        let items = describe_node(&d, e);
        assert_eq!(
            say(&items),
            "Email address edit required invalid entry blank Enter an address like name@example.com At least six characters"
        );
        // The description carries the pause; the rest is plain.
        let segs = segments(&items, &test_opts());
        let last = segs.last().unwrap();
        assert_eq!(last.kind, SegmentKind::Description, "{:?}", last.text);
        // A line (arrow keys) says the name and the error but not the description.
        assert_eq!(
            line_of(&d, 1),
            "Email address edit required invalid entry blank Enter an address like name@example.com"
        );
    }

    #[test]
    fn an_error_message_in_the_range_is_spoken_once() {
        let msg = "Enter an address like name@example.com";
        let field = SubtreeSpec::leaf(
            aria_node(
                Role::TextEntry,
                StateSet::ENABLED | StateSet::EDITABLE | StateSet::INVALID,
                &[(web_attrs::TAG, "input"), (web_attrs::ERROR_TEXT, msg)],
                None,
            )
            .name("Email address")
            .flags(blk())
            .text("\u{FFFC}"),
        );
        // The error element sits in the same range as the field: its own text says the message.
        let d = doc_of(vec![field, txt(msg)]);
        let s = d.line_start(1).unwrap();
        let (_, e) = d.line_range(s);
        let (_, end) = d.line_range(d.line_start(d.line_count() - 1).unwrap());
        let said = say(&describe(&d, s, end.max(e)));
        assert_eq!(said.matches("Enter an address").count(), 1, "{said}");
        // Alone, the field still says the message (from the fused entry).
        assert!(
            line_of(&d, 1).contains("Enter an address"),
            "{}",
            line_of(&d, 1)
        );
        // A name or description that holds the same text says it once as well.
        let mut fields = vec![
            name_field("Enter an address"),
            Field::new(
                FieldKind::ERROR_TEXT,
                Content::Text(Arc::from("Enter an address")),
                origin(),
            ),
        ];
        dedupe_names(&mut fields);
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn aria_containers_are_announced_with_name_and_nvda_word() {
        let tl = SubtreeSpec::with_children(
            aria_node(
                Role::TabList,
                StateSet::ENABLED,
                &[(web_attrs::XML_ROLES, "tablist"), (web_attrs::TAG, "div")],
                None,
            )
            .name("Entertainment")
            .flags(blk()),
            vec![txt("First tab text")],
        );
        let toolbar = SubtreeSpec::with_children(
            aria_node(
                Role::Toolbar,
                StateSet::ENABLED,
                &[(web_attrs::XML_ROLES, "toolbar"), (web_attrs::TAG, "div")],
                None,
            )
            .name("Text formatting")
            .flags(blk()),
            vec![txt("Bold")],
        );
        let unnamed = SubtreeSpec::with_children(
            aria_node(
                Role::Panel,
                StateSet::ENABLED,
                &[(web_attrs::XML_ROLES, "group"), (web_attrs::TAG, "div")],
                None,
            )
            .flags(blk()),
            vec![txt("Plain group text")],
        );
        let d = doc_of(vec![tl, toolbar, unnamed]);
        assert_eq!(line_of(&d, 1), "Entertainment tab control First tab text");
        assert_eq!(line_of(&d, 2), "Text formatting tool bar Bold");
        assert_eq!(line_of(&d, 3), "Plain group text");
    }

    fn test_opts() -> VerbalizeOpts {
        use gorca_speech::{Caps, Lang, Punct};
        VerbalizeOpts {
            punct: Punct::Some,
            caps: Caps::PITCH,
            lang: Lang::En.into(),
            text: None,
        }
    }

    #[test]
    fn web_text_is_spoken_with_the_symbol_names_of_the_language_and_level() {
        use gorca_speech::{Caps, Lang, Punct};
        let o = |punct, lang: Lang| VerbalizeOpts {
            punct,
            caps: Caps::PITCH,
            lang: lang.into(),
            text: None,
        };
        let items = [
            Item::Role("link".to_owned()),
            Item::Text("Цена: 5 ₽ (скидка)!".to_owned()),
        ];
        let said = |o| {
            segments(&items, &o)
                .iter()
                .map(|s| s.text.to_string())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        assert_eq!(
            said(o(Punct::Some, Lang::Ru)),
            "link | Цена: 5 рубль (скидка)!"
        );
        assert!(said(o(Punct::All, Lang::Ru)).contains("восклицательный знак!"));
        // A character read alone is named at any level, in the language.
        let c = [Item::Char("(".to_owned())];
        assert_eq!(
            segments(&c, &o(Punct::None, Lang::Ru))[0].text.as_ref(),
            "левая круглая"
        );
    }

    mod probe_m8b {
        // Reviewer probes for M8b browse presentation. Insert as `mod probe_m8b { ... }` at the end of
        // `mod tests` in crates/gorca-core/src/browse/present.rs (needs `use super::*;`).
        use super::*;

        fn blk2() -> NodeFlags {
            NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE
        }

        // P1: a check box named only by aria-label (no visible label). NVDA renders the name
        // (gecko_ia2.cpp nameIsContent for check/radio when the label is not visible).
        #[test]
        fn probe_checkbox_aria_label_in_line() {
            let cb = SubtreeSpec::leaf(
                aria_node(
                    Role::CheckBox,
                    StateSet::ENABLED | StateSet::FOCUSABLE,
                    &[
                        (web_attrs::EXPLICIT_NAME, "true"),
                        (web_attrs::TAG, "input"),
                    ],
                    None,
                )
                .name("Subscribe box")
                .flags(blk2())
                .text("\u{FFFC}"),
            );
            let d = doc_of(vec![cb]);
            eprintln!("P1 line: {}", line_of(&d, 1));
            assert!(
                line_of(&d, 1).contains("Subscribe box"),
                "{}",
                line_of(&d, 1)
            );
        }

        // P2: a heading with aria-label. NVDA: heading is nameIsContent, the label replaces content.
        #[test]
        fn probe_heading_aria_label() {
            let h = SubtreeSpec::with_children(
                aria_node(
                    Role::Heading,
                    StateSet::ENABLED,
                    &[
                        (web_attrs::EXPLICIT_NAME, "true"),
                        (web_attrs::TAG, "h2"),
                        (web_attrs::LEVEL, "2"),
                    ],
                    None,
                )
                .name("Short heading label")
                .flags(blk2()),
                vec![txt("Long visible heading content")],
            );
            let d = doc_of(vec![h]);
            eprintln!("P2 line: {}", line_of(&d, 1));
            assert!(
                line_of(&d, 1).contains("Short heading label"),
                "{}",
                line_of(&d, 1)
            );
        }

        // P4: a tree item with aria-label. NVDA's nameIsContent list has no outline item: content stays.
        #[test]
        fn probe_tree_item_aria_label() {
            let ti = SubtreeSpec::with_children(
                aria_node(
                    Role::TreeItem,
                    StateSet::ENABLED,
                    &[
                        (web_attrs::EXPLICIT_NAME, "true"),
                        (web_attrs::TAG, "li"),
                        (web_attrs::XML_ROLES, "treeitem"),
                    ],
                    None,
                )
                .name("Item label")
                .flags(blk2()),
                vec![txt("Item content")],
            );
            let d = doc_of(vec![ti]);
            eprintln!("P4 line: {}", line_of(&d, 1));
        }

        // P5: page text that starts with ". ". With description_pause=false the strip
        // removes it from content too.
        #[test]
        fn probe_pause_prefix_collides_with_content() {
            let p = SubtreeSpec::with_children(
                leaf(Role::Paragraph).flags(blk2()),
                vec![txt(". Dot leading paragraph")],
            );
            let d = doc_of(vec![p]);
            let s = d.line_start(1).unwrap();
            let (_, e) = d.line_range(s);
            let segs = segments(&describe(&d, s, e), &test_opts());
            let mut u = gorca_model::Utterance {
                id: gorca_model::UttId(1),
                segments: segs,
                lang: None,
                epoch: gorca_model::Epoch(1),
                prio: gorca_model::Prio::Interrupt,
                may_refine: false,
                survives_focus_change: false,
                ttl_secs: 0,
                refines: None,
            };
            eprintln!(
                "P5 before: {:?}",
                u.segments
                    .iter()
                    .map(|s| s.text.to_string())
                    .collect::<Vec<_>>()
            );
            let before = u.segments.clone();
            strip_pause(&mut u);
            eprintln!(
                "P5 after strip: {:?}",
                u.segments
                    .iter()
                    .map(|s| s.text.to_string())
                    .collect::<Vec<_>>()
            );
            assert_eq!(u.segments, before, "content altered");
        }
    }
}
