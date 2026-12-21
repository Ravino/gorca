// SPDX-License-Identifier: GPL-3.0-or-later
//! Lazy document review over the browse-mode document mirror (ADR-0035 2.2, 2.3).
//!
//! A [`DocModel`] holds the document handle and the revision it was built at, never a long-lived
//! `Arc<WebDoc>`: every line, zone and move reads the live document inside [`DocRead::with`].
//! Lines are the document's hard lines; their text and zones are composed from the fused doc
//! node semantics through the same presentation helpers browse mode uses (`browse::present`).
//! A small window of recently read lines is cached per revision; a revision change drops every
//! cached line before re-anchoring the position (RA-1).

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use gorca_doc::web::{DocRead, NodeFlags, WebDoc};
use gorca_i18n::{MsgId as M, t};
use gorca_model::sem::SemRole;
use gorca_model::{AppId, DocId, DocNodeId, NodeKey};
use smallvec::SmallVec;

use super::cursor::{FlatPos, ModelId, ZoneAnchor, hash_line};
use super::flat::{FlatMove, FlatOut};
use super::model::ZoneTarget;
use super::model::{LineRef, LineSource, LineView, ReviewLines, SearchRef, ZoneKind, ZoneRef};
use super::objnav::{PresClass, RoleClass, role_class};
use super::segment::{Dir as SegDir, TextUnits, Unit, slice};
use crate::browse::cursor as browse_cursor;
use crate::browse::present::{Item, review_from, review_node_from};
use crate::speakable;

/// Lines kept in the per-revision line window.
const LINE_WINDOW: usize = 16;
/// Bound on parent walks while widening a match (hostile documents can be deep).
const MAX_HOPS: usize = 512;

/// One zone of a document line (internal, richer than [`ZoneRef`]).
#[derive(Clone, Debug)]
pub(crate) struct DocZone {
    pub target: DocNodeId,
    pub kind: ZoneKind,
    pub text: Arc<str>,
    /// Scalars in the owner's subtree flat text (Text zones: the slice this line covers).
    pub src: Range<u32>,
}

/// One line of a document review view.
#[derive(Clone, Debug)]
pub(crate) struct DocLine {
    pub text: Arc<str>,
    pub zones: Arc<[DocZone]>,
    pub top: i32,
    pub bottom: i32,
}

#[derive(Debug, Default)]
struct DocCache {
    rev: u64,
    lines: BTreeMap<u32, Arc<DocLine>>,
}

/// A lazy document review model (ADR-0035 2.3): the document handle and revision only, never a
/// long-held `Arc<WebDoc>`. Each command reads the live snapshot inside [`DocModel::with_doc`].
#[derive(Clone, Debug)]
pub struct DocModel {
    pub doc: DocId,
    pub app: AppId,
    pub surface: NodeKey,
    pub read: DocRead,
    pub seen_rev: u64,
    pub model: ModelId,
    cache: Arc<Mutex<DocCache>>,
}

impl DocModel {
    /// Start a document review at the document's current revision; no snapshot is held and no
    /// IPC is involved.
    pub fn new(doc: DocId, app: AppId, surface: NodeKey, read: DocRead, model: ModelId) -> Self {
        let seen_rev = read.with(WebDoc::revision);
        Self {
            doc,
            app,
            surface,
            read,
            seen_rev,
            model,
            cache: Arc::new(Mutex::new(DocCache {
                rev: seen_rev,
                lines: BTreeMap::new(),
            })),
        }
    }

    /// Run `f` on the live document for the duration of one review call (no await inside).
    pub fn with_doc<R>(&self, f: impl FnOnce(&WebDoc) -> R) -> R {
        self.read.with(f)
    }

    pub fn live_revision(&self) -> u64 {
        self.read.with(WebDoc::revision)
    }

    /// Document validity is revision equality (RE-2): no IPC and no hash check.
    pub fn is_valid(&self) -> bool {
        self.live_revision() == self.seen_rev
    }

    /// Adopt the live revision; `true` when it changed (S-12 re-anchors on the next command).
    pub fn adopt_revision(&mut self) -> bool {
        let rev = self.live_revision();
        let changed = rev != self.seen_rev;
        self.seen_rev = rev;
        if changed {
            self.clear_cache();
        }
        changed
    }

    fn clear_cache(&self) {
        let mut c = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        c.lines.clear();
        c.rev = self.seen_rev;
    }

    /// The live-line count (known total through the treap; an empty document has no lines).
    pub(crate) fn total_lines(&self) -> u32 {
        self.read
            .with(|d| if d.text_len() == 0 { 0 } else { d.line_count() })
    }

    /// One line's text and zones, from the revision window when it is already cached.
    pub(crate) fn line_data(&self, i: u32) -> Option<Arc<DocLine>> {
        self.read.with(|d| {
            if d.text_len() == 0 || i >= d.line_count() {
                return None;
            }
            let rev = d.revision();
            {
                let mut c = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
                if c.rev != rev {
                    c.lines.clear();
                    c.rev = rev;
                }
                if let Some(l) = c.lines.get(&i) {
                    return Some(Arc::clone(l));
                }
            }
            let built = Arc::new(build_doc_line(d, self.doc, i)?);
            let mut c = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if c.rev != rev {
                c.lines.clear();
                c.rev = rev;
            }
            while c.lines.len() >= LINE_WINDOW {
                let Some(first) = c.lines.keys().next().copied() else {
                    break;
                };
                c.lines.remove(&first);
            }
            c.lines.insert(i, Arc::clone(&built));
            Some(built)
        })
    }

    /// Position at `(line, zone, offset)`, clamped to the line's zones.
    pub(crate) fn pos_at(&self, line: u32, zone: u16, offset: u32) -> Option<FlatPos> {
        let l = self.line_data(line)?;
        if l.zones.is_empty() {
            let target = self.empty_target();
            return Some(empty_pos(self.model, self.doc, line, target, &l.text));
        }
        let idx = usize::from(zone).min(l.zones.len() - 1);
        let z = &l.zones[idx];
        Some(zone_pos(
            self.model,
            self.doc,
            line,
            u32::try_from(idx).ok()?,
            z,
            offset,
            &l.text,
        ))
    }

    fn empty_target(&self) -> DocNodeId {
        self.read
            .with(WebDoc::root)
            .unwrap_or_else(|| DocNodeId::from_parts(0, 0))
    }

    /// Re-anchor a position of an older revision or model (RA-1): the anchored node's new line
    /// when it survives, else the nearest line to the old one.
    pub(crate) fn reanchor(&self, anchor: &ZoneAnchor, old_line: u32) -> Option<FlatPos> {
        self.read.with(|d| {
            let lines = d.line_count();
            if lines == 0 {
                return None;
            }
            let fallback = |line: u32| -> Option<FlatPos> {
                let line = line.min(lines.saturating_sub(1));
                let l = build_doc_line(d, self.doc, line)?;
                if let Some(z) = l.zones.first() {
                    return Some(zone_pos(self.model, self.doc, line, 0, z, 0, &l.text));
                }
                let target = d.root().unwrap_or_else(|| DocNodeId::from_parts(0, 0));
                Some(empty_pos(self.model, self.doc, line, target, &l.text))
            };
            if let ZoneTarget::Doc { doc, node } = anchor.node
                && doc == self.doc
                && d.is_attached(node)
            {
                let base = anchor_base(d, node).min(d.text_len());
                let off = base
                    .saturating_add(anchor.src_start)
                    .min(d.text_len().saturating_sub(1));
                let line = d.line_of(off).min(lines.saturating_sub(1));
                if let Some(l) = build_doc_line(d, self.doc, line) {
                    if let Some(idx) = l.zones.iter().position(|z| z.target == node) {
                        let z = &l.zones[idx];
                        return Some(zone_pos(
                            self.model,
                            self.doc,
                            line,
                            u32::try_from(idx).ok()?,
                            z,
                            0,
                            &l.text,
                        ));
                    }
                    // The node's line survives: land on the first zone that belongs to it or
                    // its subtree, else at the line start.
                    if let Some((idx, z)) = l
                        .zones
                        .iter()
                        .enumerate()
                        .find(|(_, z)| z.target == node || tree_contains(d, z.target, node))
                        .or_else(|| l.zones.iter().enumerate().next())
                    {
                        return Some(zone_pos(
                            self.model,
                            self.doc,
                            line,
                            u32::try_from(idx).ok()?,
                            z,
                            0,
                            &l.text,
                        ));
                    }
                    let target = if l.zones.is_empty() {
                        d.root().unwrap_or(node)
                    } else {
                        node
                    };
                    return Some(empty_pos(self.model, self.doc, line, target, &l.text));
                }
            }
            fallback(old_line)
        })
    }

    /// The document flat offset of a review position, for find's origin and validation.
    pub(crate) fn flat_origin(&self, pos: &FlatPos) -> u32 {
        self.read.with(|d| {
            let total = d.text_len();
            if total == 0 {
                return 0;
            }
            match pos.anchor.node {
                ZoneTarget::Doc { doc, node } if doc == self.doc && d.is_attached(node) => {
                    anchor_base(d, node)
                        .saturating_add(pos.anchor.src_start)
                        .saturating_add(pos.offset)
                        .min(total.saturating_sub(1))
                }
                ZoneTarget::Node(_) | ZoneTarget::Doc { .. } => {
                    let line = pos.line.min(d.line_count().saturating_sub(1));
                    d.line_start(line).unwrap_or(0).min(total.saturating_sub(1))
                }
            }
        })
    }

    /// The position of document flat offset `off` (find match landing): its line, the zone
    /// whose target owns the offset, and the scalar inside that zone's text (clamped).
    pub(crate) fn pos_for_flat(&self, off: u32) -> Option<FlatPos> {
        self.read.with(|d| {
            let total = d.text_len();
            if total == 0 || d.line_count() == 0 {
                return None;
            }
            let at = off.min(total.saturating_sub(1));
            let line = d.line_of(at).min(d.line_count() - 1);
            let l = build_doc_line(d, self.doc, line)?;
            if l.zones.is_empty() {
                let target = d.root().unwrap_or_else(|| DocNodeId::from_parts(0, 0));
                return Some(empty_pos(self.model, self.doc, line, target, &l.text));
            }
            // The node whose own text holds `at`, when the offset is inside one.
            let holder = d.at_offset(at).map(|(id, _)| id);
            let idx = holder
                .and_then(|h| {
                    l.zones
                        .iter()
                        .position(|z| z.target == h || tree_contains(d, z.target, h))
                })
                .unwrap_or(0);
            let z = &l.zones[idx];
            let zone_at = anchor_base(d, z.target).saturating_add(z.src.start);
            let in_zone = at.saturating_sub(zone_at);
            Some(zone_pos(
                self.model,
                self.doc,
                line,
                u32::try_from(idx).ok()?,
                z,
                in_zone,
                &l.text,
            ))
        })
    }
}

impl ReviewLines for DocModel {
    fn source(&self) -> LineSource {
        LineSource::Document
    }

    fn line_count(&self) -> usize {
        usize::try_from(self.total_lines()).unwrap_or(usize::MAX)
    }

    fn line(&self, i: u32) -> Option<LineView> {
        let l = self.line_data(i)?;
        Some(LineView {
            text: Arc::clone(&l.text),
            zones: u16::try_from(l.zones.len()).unwrap_or(u16::MAX),
            top: l.top,
            bottom: l.bottom,
        })
    }

    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef> {
        let l = self.line_data(i)?;
        let mut cur = 0u32;
        for (idx, z) in l.zones.iter().enumerate() {
            let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
            let end = cur.saturating_add(len);
            if scalar < end || idx + 1 == l.zones.len() {
                return Some(ZoneRef {
                    target: ZoneTarget::Doc {
                        doc: self.doc,
                        node: z.target,
                    },
                    kind: z.kind.clone(),
                    text: Arc::clone(&z.text),
                    zone: u16::try_from(idx).ok()?,
                    offset: scalar.saturating_sub(cur).min(len.saturating_sub(1)),
                });
            }
            cur = end.saturating_add(1);
        }
        None
    }

    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef> {
        let ZoneTarget::Doc { doc, node } = *target else {
            return None;
        };
        if doc != self.doc {
            return None;
        }
        self.read.with(|d| {
            if !d.is_attached(node) || d.text_len() == 0 {
                return None;
            }
            let off = owner_start(d, node).min(d.text_len().saturating_sub(1));
            let line = d.line_of(off).min(d.line_count().saturating_sub(1));
            let l = build_doc_line(d, self.doc, line)?;
            if let Some(idx) = l.zones.iter().position(|z| z.target == node) {
                return Some(LineRef {
                    line,
                    zone: u16::try_from(idx).ok()?,
                });
            }
            let idx = l.zones.iter().position(|z| {
                z.target == node
                    || tree_contains(d, z.target, node)
                    || tree_contains(d, node, z.target)
            })?;
            Some(LineRef {
                line,
                zone: u16::try_from(idx).ok()?,
            })
        })
    }

    fn search_surface(&self) -> Option<SearchRef> {
        Some(SearchRef::Doc {
            doc: self.doc,
            read: self.read.clone(),
            revision: self.seen_rev,
        })
    }
}

/// `node` is `anc` or a descendant of it (bounded walk).
fn tree_contains(d: &WebDoc, anc: DocNodeId, node: DocNodeId) -> bool {
    if anc == node {
        return true;
    }
    let mut cur = node;
    for _ in 0..MAX_HOPS {
        let Some(p) = d.parent(cur) else {
            return false;
        };
        if p == anc {
            return true;
        }
        cur = p;
    }
    false
}

/// The text offset a zone's `src_start` is relative to: the start of the owner's subtree text
/// as `build_zones` computed it.
fn anchor_base(d: &WebDoc, id: DocNodeId) -> u32 {
    d.subtree_text_range(id)
        .map_or_else(|| owner_start(d, id), |(s, _)| s)
}

/// The content start of a doc node: the browse content start when it has one, else the start of
/// its subtree text (a node whose own text is a break or empty), else 0.
fn owner_start(d: &WebDoc, id: DocNodeId) -> u32 {
    browse_cursor::content_start(d, id)
        .or_else(|| d.subtree_text_range(id).map(|(s, _)| s))
        .or_else(|| d.offset_of(id))
        .unwrap_or(0)
}

fn role_of(d: &WebDoc, id: DocNodeId) -> SemRole {
    d.node(id).map_or(SemRole::Unknown, |v| {
        v.sem_ref().map_or(v.role, |e| e.sem.role)
    })
}

fn is_owner_role(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Link
            | SemRole::Heading
            | SemRole::Button
            | SemRole::Checkbox
            | SemRole::Radio
            | SemRole::Switch
            | SemRole::TextBox
            | SemRole::SearchBox
            | SemRole::PasswordBox
            | SemRole::Combobox
            | SemRole::Slider
            | SemRole::SpinButton
            | SemRole::ProgressBar
            | SemRole::Img
            | SemRole::Tab
            | SemRole::TreeItem
            | SemRole::MenuItemCheckbox
            | SemRole::MenuItemRadio
    )
}

fn is_object_role(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Button
            | SemRole::Checkbox
            | SemRole::Radio
            | SemRole::Switch
            | SemRole::TextBox
            | SemRole::SearchBox
            | SemRole::PasswordBox
            | SemRole::Combobox
            | SemRole::Slider
            | SemRole::SpinButton
            | SemRole::ProgressBar
            | SemRole::Img
            | SemRole::Tab
            | SemRole::TreeItem
            | SemRole::MenuItemCheckbox
            | SemRole::MenuItemRadio
    )
}

/// Inline/layout roles a text run may be wrapped in before its announcing owner (a link's
/// spans, a button's generic wrapper).
fn is_transparent_role(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Generic
            | SemRole::Group
            | SemRole::Presentation
            | SemRole::StaticText
            | SemRole::Emphasis
            | SemRole::Strong
            | SemRole::Mark
            | SemRole::Code
            | SemRole::Time
            | SemRole::Insertion
            | SemRole::Deletion
            | SemRole::Subscript
            | SemRole::Superscript
    )
}

/// The nearest announcing/control owner of a text run, stopping at a structural container (a
/// paragraph, a list item, a landmark, the document).
fn zone_owner(d: &WebDoc, id: DocNodeId) -> DocNodeId {
    let mut cur = id;
    for _ in 0..64 {
        if is_owner_role(role_of(d, cur)) {
            return cur;
        }
        let Some(p) = d.parent(cur) else {
            return id;
        };
        let prole = role_of(d, p);
        if is_owner_role(prole) {
            return p;
        }
        if is_transparent_role(prole) {
            cur = p;
            continue;
        }
        return id;
    }
    id
}

fn join_items(items: &[Item]) -> String {
    let mut out = String::new();
    for it in items {
        if matches!(it, Item::Position(_)) {
            continue;
        }
        let t = it.text().trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
    }
    out
}

/// Text of `[a, b)` with secret nodes omitted (never spelled, not even as bullets).
fn safe_text(d: &WebDoc, a: u32, b: u32) -> String {
    if a >= b || a >= d.text_len() {
        return String::new();
    }
    let Some((n0, local0)) = d.at_offset(a) else {
        return String::new();
    };
    let mut out = String::new();
    let mut off = a - local0.min(a);
    for id in d.preorder_from(n0) {
        if off >= b {
            break;
        }
        let own = d.own_len(id).unwrap_or(0);
        let (lo, hi) = (a.max(off), b.min(off.saturating_add(own)));
        if lo < hi && !speakable::secret(d, id) {
            out.push_str(&d.text_in(lo, hi));
        }
        off = off.saturating_add(own);
    }
    out.trim_matches('\n').trim().to_owned()
}

fn build_doc_line(d: &WebDoc, doc: DocId, i: u32) -> Option<DocLine> {
    let start = d.line_start(i)?;
    let (s, e) = d.line_range(start);
    let mut text = join_items(&review_from(d, s, e));
    if text.is_empty() && s < e {
        text = safe_text(d, s, e);
    }
    let zones = build_zones(d, doc, s, e, &text);
    let top = i32::try_from(i).unwrap_or(i32::MAX);
    Some(DocLine {
        text: Arc::from(text),
        zones: zones.into(),
        top,
        bottom: top.saturating_add(1),
    })
}

fn build_zones(d: &WebDoc, doc: DocId, s: u32, e: u32, line_text: &str) -> Vec<DocZone> {
    let mut zones: Vec<DocZone> = Vec::new();
    if s >= e || s >= d.text_len() {
        return zones;
    }
    let Some((n0, local0)) = d.at_offset(s) else {
        return zones;
    };
    let mut off = s - local0.min(s);
    let mut seen: SmallVec<[DocNodeId; 8]> = SmallVec::new();
    let mut fallback_target = n0;
    for id in d.preorder_from(n0) {
        if off >= e && id != n0 {
            break;
        }
        let own = d.own_len(id).unwrap_or(0);
        let lo = s.max(off);
        let hi = e.min(off.saturating_add(own));
        if lo < hi {
            let Some(v) = d.node(id) else {
                off = off.saturating_add(own);
                continue;
            };
            let is_marker = v.text == Some("\u{FFFC}");
            let _ = doc;
            let secret_self = speakable::secret(d, id);
            let owner = if is_marker { id } else { zone_owner(d, id) };
            if owner == id && secret_self && !is_marker {
                off = off.saturating_add(own);
                continue;
            }
            if !seen.contains(&owner) {
                seen.push(owner);
                let (sub_s, sub_e) = d
                    .subtree_text_range(owner)
                    .unwrap_or((off, off.saturating_add(own)));
                let (zlo, zhi) = if owner == id {
                    (lo, hi)
                } else {
                    (s.max(sub_s), e.min(sub_e))
                };
                if zlo < zhi {
                    let owner_start = owner_start(d, owner);
                    let entered = owner_start >= s && owner_start < e && zlo <= owner_start;
                    let text = if entered || is_marker {
                        join_items(&review_from(d, zlo, zhi))
                    } else {
                        safe_text(d, zlo, zhi)
                    };
                    if !text.is_empty() {
                        let role = role_of(d, owner);
                        let is_obj = is_marker || is_object_role(role);
                        let local = zlo.saturating_sub(sub_s)..zhi.saturating_sub(sub_s);
                        let kind = if is_obj {
                            ZoneKind::Object
                        } else {
                            ZoneKind::Text { src: local.clone() }
                        };
                        zones.push(DocZone {
                            target: owner,
                            kind,
                            text: Arc::from(text),
                            src: local,
                        });
                    }
                }
            }
        }
        off = off.saturating_add(own);
    }
    if zones.is_empty() && !line_text.is_empty() {
        let target = d.root().unwrap_or(fallback_target);
        fallback_target = target;
        zones.push(DocZone {
            target: fallback_target,
            kind: ZoneKind::Object,
            text: Arc::from(line_text),
            src: 0..0,
        });
    }
    zones
}

fn empty_pos(model: ModelId, doc: DocId, line: u32, target: DocNodeId, text: &str) -> FlatPos {
    FlatPos {
        model,
        line,
        zone: 0,
        offset: 0,
        anchor: ZoneAnchor {
            node: ZoneTarget::Doc { doc, node: target },
            src_start: 0,
            y_mid: i32::try_from(line).unwrap_or(i32::MAX),
            line_hash: hash_line(text),
        },
    }
}

fn zone_pos(
    model: ModelId,
    doc: DocId,
    line: u32,
    zone: u32,
    z: &DocZone,
    offset: u32,
    line_text: &str,
) -> FlatPos {
    let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
    FlatPos {
        model,
        line,
        zone: u16::try_from(zone).unwrap_or(u16::MAX),
        offset: offset.min(len.saturating_sub(1)),
        anchor: ZoneAnchor {
            node: ZoneTarget::Doc {
                doc,
                node: z.target,
            },
            src_start: z.src.start,
            y_mid: i32::try_from(line).unwrap_or(i32::MAX),
            line_hash: hash_line(line_text),
        },
    }
}

// ---- moves over a document line model ------------------------------------------------------

fn blank_word() -> String {
    t(M::WordBlank).to_owned()
}

fn top_word() -> String {
    t(M::ReviewTop).to_owned()
}

fn bottom_word() -> String {
    t(M::ReviewBottom).to_owned()
}

fn said_line(model: &DocModel, line: u32) -> (FlatPos, String) {
    let text = model
        .line_data(line)
        .map(|l| l.text.to_string())
        .unwrap_or_default();
    let said = if text.trim().is_empty() {
        blank_word()
    } else {
        text
    };
    let pos = model
        .pos_at(line, 0, 0)
        .or_else(|| model.pos_for_flat(0))
        .unwrap_or_else(|| empty_pos(model.model, model.doc, line, model.empty_target(), ""));
    (pos, said)
}

fn boundary(pos: &FlatPos, said: String) -> FlatOut {
    FlatOut {
        pos: *pos,
        said,
        boundary: true,
    }
}

fn spoken(text: &str, r: &Range<u32>, unit: Unit) -> String {
    let s = slice(text, r);
    match unit {
        Unit::Word => s.trim_end().to_owned(),
        Unit::Char => s,
    }
}

fn current_unit(model: &DocModel, pos: &FlatPos, units: &dyn TextUnits, unit: Unit) -> FlatOut {
    let said = model.line_data(pos.line).map_or_else(String::new, |l| {
        l.zones
            .get(usize::from(pos.zone))
            .and_then(|z| {
                units
                    .at(&z.text, pos.offset, unit)
                    .map(|r| spoken(&z.text, &r, unit))
            })
            .unwrap_or_default()
    });
    FlatOut {
        pos: *pos,
        said,
        boundary: false,
    }
}

/// The column of `pos` in its document line (zones joined by one space).
pub(crate) fn doc_column_of(model: &DocModel, pos: &FlatPos, line: u32) -> u32 {
    let Some(l) = model.line_data(line) else {
        return pos.offset;
    };
    let mut col = 0u32;
    for (i, z) in l.zones.iter().enumerate() {
        if i == usize::from(pos.zone) {
            return col.saturating_add(pos.offset);
        }
        let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
        col = col.saturating_add(len).saturating_add(1);
    }
    col
}

/// The line above/below at the same scalar column, clamped (Terminal/Document rule).
fn doc_vertical(model: &DocModel, pos: &FlatPos, line: u32, last: u32, down: bool) -> FlatOut {
    let target = if down {
        if line >= last {
            return boundary(pos, bottom_word());
        }
        line + 1
    } else {
        if line == 0 {
            return boundary(pos, top_word());
        }
        line - 1
    };
    let col = doc_column_of(model, pos, line);
    let (fallback, said) = said_line(model, target);
    let mut placed: Option<FlatPos> = None;
    if let Some(l) = model.line_data(target) {
        let mut acc = 0u32;
        for (i, z) in l.zones.iter().enumerate() {
            let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
            let end = acc.saturating_add(len);
            if col < end || i + 1 == l.zones.len() {
                let off = col.saturating_sub(acc).min(len.saturating_sub(1));
                if let Ok(zidx) = u16::try_from(i) {
                    placed = model.pos_at(target, zidx, off);
                }
                break;
            }
            acc = end.saturating_add(1);
        }
    }
    FlatOut {
        pos: placed.unwrap_or(fallback),
        said,
        boundary: false,
    }
}

/// One-based line and column of `pos` (zones joined by one space), for `review.where`.
pub(crate) fn doc_line_column(model: &DocModel, pos: &FlatPos) -> (u32, u32) {
    let total = model.total_lines();
    if total == 0 {
        return (1, 1);
    }
    let line = pos.line.min(total.saturating_sub(1));
    (
        line.saturating_add(1),
        doc_column_of(model, pos, line).saturating_add(1),
    )
}

/// Apply one line/word/character move to `pos` over the lazy document model (RV-2: the same
/// moves as every other source; lines are the document's hard lines, zones per doc node).
pub(crate) fn doc_step(
    model: &DocModel,
    pos: &FlatPos,
    mv: FlatMove,
    units: &dyn TextUnits,
) -> FlatOut {
    let total = model.total_lines();
    if total == 0 {
        return boundary(pos, blank_word());
    }
    let last = total.saturating_sub(1);
    let line = pos.line.min(last);
    match mv {
        FlatMove::PrevLine => match line.checked_sub(1) {
            Some(l) => {
                let (p, said) = said_line(model, l);
                FlatOut {
                    pos: p,
                    said,
                    boundary: false,
                }
            }
            None => boundary(pos, top_word()),
        },
        FlatMove::NextLine => {
            if line < last {
                let (p, said) = said_line(model, line + 1);
                FlatOut {
                    pos: p,
                    said,
                    boundary: false,
                }
            } else {
                boundary(pos, bottom_word())
            }
        }
        FlatMove::Top => {
            let (p, said) = said_line(model, 0);
            FlatOut {
                pos: p,
                said,
                boundary: false,
            }
        }
        FlatMove::Bottom => {
            let (p, said) = said_line(model, last);
            FlatOut {
                pos: p,
                said,
                boundary: false,
            }
        }
        FlatMove::CurLine => {
            let said = model.line_data(line).map_or_else(blank_word, |l| {
                if l.text.trim().is_empty() {
                    blank_word()
                } else {
                    l.text.to_string()
                }
            });
            FlatOut {
                pos: *pos,
                said,
                boundary: false,
            }
        }
        FlatMove::PrevPage => {
            if line == 0 {
                boundary(pos, top_word())
            } else {
                let target = line.saturating_sub(crate::browse::cursor::LINES_PER_PAGE);
                let (p, said) = said_line(model, target);
                FlatOut {
                    pos: p,
                    said,
                    boundary: false,
                }
            }
        }
        FlatMove::NextPage => {
            if line >= last {
                boundary(pos, bottom_word())
            } else {
                let target = line
                    .saturating_add(crate::browse::cursor::LINES_PER_PAGE)
                    .min(last);
                let (p, said) = said_line(model, target);
                FlatOut {
                    pos: p,
                    said,
                    boundary: false,
                }
            }
        }
        FlatMove::Above => doc_vertical(model, pos, line, last, false),
        FlatMove::Below => doc_vertical(model, pos, line, last, true),
        FlatMove::StartOfLine => match model.pos_at(line, 0, 0) {
            Some(p) => current_unit(model, &p, units, Unit::Char),
            None => boundary(pos, top_word()),
        },
        FlatMove::EndOfLine => {
            let Some(l) = model.line_data(line) else {
                return boundary(pos, bottom_word());
            };
            let Some(idx) = l.zones.len().checked_sub(1) else {
                return boundary(pos, bottom_word());
            };
            let z = &l.zones[idx];
            let len = u32::try_from(z.text.chars().count()).unwrap_or(0);
            match model.pos_at(line, u16::try_from(idx).unwrap_or(0), len.saturating_sub(1)) {
                Some(p) => current_unit(model, &p, units, Unit::Char),
                None => boundary(pos, bottom_word()),
            }
        }
        FlatMove::CurWord | FlatMove::CurChar => {
            let unit = if mv == FlatMove::CurWord {
                Unit::Word
            } else {
                Unit::Char
            };
            current_unit(model, pos, units, unit)
        }
        FlatMove::NextWord | FlatMove::PrevWord | FlatMove::NextChar | FlatMove::PrevChar => {
            let unit = if matches!(mv, FlatMove::NextWord | FlatMove::PrevWord) {
                Unit::Word
            } else {
                Unit::Char
            };
            let fwd = matches!(mv, FlatMove::NextWord | FlatMove::NextChar);
            let Some(l) = model.line_data(line) else {
                return boundary(pos, if fwd { bottom_word() } else { top_word() });
            };
            let zone = usize::from(pos.zone);
            let here = l.zones.get(zone);
            let in_zone = here.and_then(|z| {
                units.next(
                    &z.text,
                    pos.offset,
                    unit,
                    if fwd { SegDir::Fwd } else { SegDir::Back },
                )
            });
            let target = unit_target(model, line, &l, zone, in_zone, last, fwd, unit, units);
            let Some((tl, tl_line, tz, r)) = target else {
                return boundary(pos, if fwd { bottom_word() } else { top_word() });
            };
            let z = &tl_line.zones[tz];
            let said = spoken(&z.text, &r, unit);
            let p = zone_pos(
                model.model,
                model.doc,
                tl,
                u32::try_from(tz).unwrap_or(0),
                z,
                r.start,
                &tl_line.text,
            );
            FlatOut {
                pos: p,
                said,
                boundary: false,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn unit_target(
    model: &DocModel,
    line: u32,
    l: &Arc<DocLine>,
    zone: usize,
    in_zone: Option<Range<u32>>,
    last: u32,
    fwd: bool,
    unit: Unit,
    units: &dyn TextUnits,
) -> Option<(u32, Arc<DocLine>, usize, Range<u32>)> {
    match in_zone {
        Some(r) => Some((line, Arc::clone(l), zone, r)),
        None if fwd => {
            let (nl, nz) = next_line_with_unit(model, line, last, units, unit)?;
            let idx = nl
                .zones
                .iter()
                .position(|z| units.units(&z.text, unit).into_iter().next().is_some())?;
            let r = units.units(&nl.zones[idx].text, unit).into_iter().next()?;
            Some((nz, nl, idx, r))
        }
        None => {
            if let Some(idx) = (0..zone.min(l.zones.len())).rev().find(|i| {
                units
                    .units(&l.zones[*i].text, unit)
                    .into_iter()
                    .next()
                    .is_some()
            }) {
                let r = units
                    .units(&l.zones[idx].text, unit)
                    .into_iter()
                    .next_back()?;
                Some((line, Arc::clone(l), idx, r))
            } else {
                let (pl, pn) = prev_line_with_unit(model, line, units, unit)?;
                let idx = (0..pl.zones.len()).rev().find(|i| {
                    units
                        .units(&pl.zones[*i].text, unit)
                        .into_iter()
                        .next()
                        .is_some()
                })?;
                let r = units
                    .units(&pl.zones[idx].text, unit)
                    .into_iter()
                    .next_back()?;
                Some((pn, pl, idx, r))
            }
        }
    }
}

fn next_line_with_unit(
    model: &DocModel,
    from: u32,
    last: u32,
    units: &dyn TextUnits,
    unit: Unit,
) -> Option<(Arc<DocLine>, u32)> {
    for l in (from + 1)..=last {
        let dl = model.line_data(l)?;
        if dl
            .zones
            .iter()
            .any(|z| units.units(&z.text, unit).into_iter().next().is_some())
        {
            return Some((dl, l));
        }
    }
    None
}

fn prev_line_with_unit(
    model: &DocModel,
    from: u32,
    units: &dyn TextUnits,
    unit: Unit,
) -> Option<(Arc<DocLine>, u32)> {
    let mut l = from;
    while l > 0 {
        l -= 1;
        let dl = model.line_data(l)?;
        if dl
            .zones
            .iter()
            .any(|z| units.units(&z.text, unit).into_iter().next().is_some())
        {
            return Some((dl, l));
        }
    }
    None
}

/// The object-review text of one document node: its description composed exactly as browse
/// composes a node (role, name, text), secret text never read.
pub(crate) fn doc_node_text(d: &WebDoc, node: DocNodeId) -> String {
    join_items(&review_node_from(d, node))
}

/// Resolve a document node's presentation class for object navigation (shared with `docwalk`).
pub(crate) fn doc_class(d: &WebDoc, id: DocNodeId) -> PresClass {
    let Some(v) = d.node(id) else {
        return PresClass::Unavailable;
    };
    if !d.is_attached(id) || v.flags.contains(NodeFlags::HIDDEN) {
        return PresClass::Unavailable;
    }
    let named = v.name.is_some_and(|n| !n.trim().is_empty())
        || v.sem_ref()
            .and_then(|e| e.name.as_deref())
            .is_some_and(|n| !n.trim().is_empty());
    match role_class(v.sem_ref().map_or(v.role, |e| e.sem.role)) {
        RoleClass::Layout => PresClass::Layout,
        RoleClass::LayoutIfNameless if !named => PresClass::Layout,
        RoleClass::LayoutIfNameless | RoleClass::Content => PresClass::Content,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Arc;

    use gorca_doc::web::{
        DocOp, DocWriter, NodeFlags, NodeSpec, SubtreeSpec, WebDoc, channel, synth,
    };
    use gorca_model::sem::SemRole;
    use gorca_model::{AppId, ConnectorId, DocId, DocNodeId, LocalId, NodeKey};

    use super::*;
    use crate::doc_actor::legacy_sem_tests::fuse_spec;
    use crate::review::flat::FlatMove;
    use crate::review::segment::SimpleUnits;

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn root_key() -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(1),
        }
    }

    fn body() -> SubtreeSpec {
        let link = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Link).name("the docs"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("the docs"),
            )],
        );
        let heading = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading)
                .level(1)
                .flags(NodeFlags::BREAK_AFTER)
                .name("Welcome"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Welcome"),
            )],
        );
        let p1 = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("Read ")),
                link,
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text(" now.")),
            ],
        );
        let p2 = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Second alpha line"),
            )],
        );
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Test page"),
            vec![heading, p1, p2],
        )
    }

    fn doc_of(spec: SubtreeSpec) -> (DocWriter, DocRead) {
        let (mut w, read) = channel(11);
        w.apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(fuse_spec(spec)),
        })
        .unwrap();
        w.publish();
        (w, read)
    }

    fn model_of(read: DocRead) -> DocModel {
        DocModel::new(DocId(1), app(), root_key(), read, ModelId(1))
    }

    fn all_lines(m: &DocModel) -> Vec<String> {
        let n = m.line_count();
        (0..u32::try_from(n).expect("line count fits u32"))
            .filter_map(|i| m.line(i).map(|l| l.text.to_string()))
            .collect()
    }

    fn find_node(d: &WebDoc, test: impl Fn(&gorca_doc::web::NodeView<'_>) -> bool) -> DocNodeId {
        for id in d.preorder() {
            if let Some(v) = d.node(id)
                && test(&v)
            {
                return id;
            }
        }
        panic!("node not found");
    }

    #[test]
    fn document_lines_zones_search_and_secret_masking() {
        let mut spec = body();
        let secret = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox)
                .name("Password")
                .flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("hunter2-canary"),
            )],
        );
        spec.children.push(secret);
        let (_w, read) = doc_of(spec);
        let m = model_of(read);
        let lines = all_lines(&m);
        let joined = lines.join("\n");
        assert!(joined.contains("Welcome"), "{lines:?}");
        assert!(joined.contains("the docs"), "{lines:?}");
        assert!(joined.contains("Second alpha line"), "{lines:?}");
        assert!(
            !joined.contains("hunter2-canary"),
            "secret text never reaches a line: {lines:?}"
        );

        // Zones carry doc node targets and line_of finds them.
        let link = m.with_doc(|d| find_node(d, |v| v.role == SemRole::Link));
        let lr = m.line_of(&ZoneTarget::Doc {
            doc: DocId(1),
            node: link,
        });
        assert!(lr.is_some(), "link zoned: {:?}", all_lines(&m));
        let line = m.line_data(lr.unwrap().line).unwrap();
        let z = line.zones.iter().find(|z| z.target == link).unwrap();
        assert!(z.text.contains("the docs"), "{:?}", z.text);
        let zref = m.zone_at(lr.unwrap().line, 0).unwrap();
        assert!(matches!(zref.target, ZoneTarget::Doc { doc: DocId(1), .. }));

        // The search surface is the live document and masks secret nodes with bullets.
        let s = m.search_surface().unwrap();
        assert_eq!(s.source(), LineSource::Document);
        assert_eq!(s.line_count(), m.line_count());
        let mut out = String::new();
        let mut joined_search = String::new();
        for i in 0..u32::try_from(m.line_count()).expect("line count fits u32") {
            assert!(s.read_line(i, &mut out));
            assert!(!out.contains("hunter2-canary"));
            joined_search.push_str(&out);
            joined_search.push('\n');
        }
        assert!(joined_search.contains("the docs"));
        assert!(
            joined_search.contains('•'),
            "secret line keeps bullets, not text: {joined_search}"
        );
        // Empty / out of range reads fail.
        let past = u32::try_from(m.line_count()).expect("line count fits u32") + 5;
        assert!(!s.read_line(past, &mut out));
    }

    #[test]
    fn revision_change_reanchors_the_anchored_node_and_clears_the_cache() {
        let (mut w, read) = doc_of(body());
        let mut m = model_of(read);
        let p2 = m.with_doc(|d| {
            d.preorder()
                .find(|id| {
                    d.node(*id).is_some_and(|v| v.role == SemRole::Paragraph)
                        && d.subtree_text_range(*id)
                            .is_some_and(|(a, b)| d.text_in(a, b).contains("Second alpha line"))
                })
                .unwrap()
        });
        let lr = m
            .line_of(&ZoneTarget::Doc {
                doc: DocId(1),
                node: p2,
            })
            .expect("paragraph zoned");
        let pos = m.pos_at(lr.line, lr.zone, 3).expect("pos in paragraph");
        let old_line = pos.line;
        assert!(m.line_data(old_line).unwrap().text.contains("Second"));

        // Insert a new first paragraph before the heading; the document revision moves on.
        let heading = m.with_doc(|d| {
            d.preorder()
                .find(|id| d.node(*id).is_some_and(|v| v.role == SemRole::Heading))
                .unwrap()
        });
        let root = m.with_doc(|d| d.root().unwrap());
        let insert = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Inserted first line"),
            )],
        );
        w.apply(DocOp::InsertSubtree {
            parent: Some(root),
            before: Some(heading),
            subtree: Arc::new(fuse_spec(insert)),
        })
        .unwrap();
        w.publish();
        assert!(!m.is_valid());
        assert!(m.adopt_revision());
        assert!(m.is_valid());
        let new_pos = m.reanchor(&pos.anchor, pos.line).expect("reanchored");
        assert!(
            new_pos.line > old_line,
            "inserting a line before the paragraph moves it down: {} -> {}",
            old_line,
            new_pos.line
        );
        let nl = m.line_data(new_pos.line).unwrap();
        assert!(
            nl.text.contains("Second"),
            "re-anchored to the same paragraph: {:?}",
            nl.text
        );
        assert!(
            (0..u32::try_from(m.line_count()).expect("line count fits u32"))
                .any(|i| m.line_data(i).is_some_and(|l| l.text.contains("Inserted"))),
            "the inserted line is visible after the revision change"
        );
    }

    #[test]
    fn flat_document_moves_read_lines_words_and_characters() {
        let (_w, read) = doc_of(body());
        let m = model_of(read);
        let start = m.pos_for_flat(0).expect("start");
        let out = doc_step(&m, &start, FlatMove::CurLine, &SimpleUnits);
        assert!(!out.said.is_empty());
        let out = doc_step(&m, &start, FlatMove::NextLine, &SimpleUnits);
        assert!(!out.boundary, "{out:?}");
        let out = doc_step(&m, &out.pos, FlatMove::NextWord, &SimpleUnits);
        assert!(!out.boundary);
        assert!(!out.said.trim().is_empty(), "{out:?}");
        let out = doc_step(&m, &out.pos, FlatMove::NextChar, &SimpleUnits);
        assert!(!out.boundary);
        let out = doc_step(&m, &out.pos, FlatMove::CurChar, &SimpleUnits);
        assert!(!out.boundary && !out.said.is_empty());
        let out = doc_step(&m, &out.pos, FlatMove::Bottom, &SimpleUnits);
        let bot = doc_step(&m, &out.pos, FlatMove::NextLine, &SimpleUnits);
        assert!(bot.boundary, "below the last line is a boundary");
        let top = doc_step(&m, &start, FlatMove::PrevLine, &SimpleUnits);
        assert!(top.boundary, "above the first line is a boundary");
    }

    /// R2 (ADR-0035 2.2, 2.3): the first Document line of a large document is O(log n) plus
    /// the line itself, with no eager materialisation. The strict release gate is p99 <= 15 ms
    /// and p50 <= 5 ms; a debug build gates only a sane median.
    #[test]
    fn r2_document_first_line_is_fast_and_does_not_hold_a_snapshot() {
        let (mut w, read) = channel(17);
        let spec = fuse_spec(synth::page(10_000, 7));
        w.apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .unwrap();
        w.publish();
        let mut samples = Vec::with_capacity(300);
        for _ in 0..300 {
            let t = std::time::Instant::now();
            let m = model_of(read.clone());
            let p = m.pos_for_flat(0).expect("first pos");
            let l = m.line_data(p.line).expect("first line");
            assert!(!l.text.is_empty());
            samples.push(t.elapsed());
        }
        samples.sort();
        let p50 = samples[samples.len() / 2];
        let p99 = samples[samples.len() * 99 / 100];
        eprintln!("R2 document first line: p50 {p50:?} p99 {p99:?}");
        let (g50, g99) = if cfg!(debug_assertions) {
            (
                std::time::Duration::from_millis(20),
                std::time::Duration::from_millis(40),
            )
        } else {
            (
                std::time::Duration::from_millis(5),
                std::time::Duration::from_millis(15),
            )
        };
        assert!(p50 <= g50, "p50 {p50:?} over {g50:?} (p99 {p99:?})");
        assert!(p99 <= g99, "p99 {p99:?} over {g99:?} (p50 {p50:?})");
    }

    #[test]
    fn a_large_document_is_line_lazy_and_anchors_are_o_log_n() {
        let (mut w, read) = channel(13);
        let spec = fuse_spec(synth::page(10_000, 5));
        w.apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .unwrap();
        w.publish();
        let m = model_of(read);
        let n = m.line_count();
        assert!(n > 1_000, "large page lines: {n}");
        let last = u32::try_from(n - 1).expect("line index fits u32");
        let first = m.line(0).expect("first line");
        let bottom = m.line(last).expect("last line");
        assert!(!first.text.is_empty());
        assert!(!bottom.text.is_empty());
        let pos = m.pos_at(last, 0, 0).expect("last pos");
        assert_eq!(pos.line, last);
        // A model holds no snapshot: the live document is read per call.
        assert!(m.is_valid());
        assert!(!m.with_doc(|d| d.text_len() == 0));
    }

    #[test]
    fn doc_column_of_counts_every_zone_boundary() {
        let (_w, read) = doc_of(body());
        let m = model_of(read);
        // The paragraph "Read the docs now." has three zones: text, link, text.
        let line = (0..u32::try_from(m.line_count()).unwrap())
            .find(|&i| {
                m.line_data(i)
                    .is_some_and(|l| l.zones.len() >= 3 && l.text.contains("the docs"))
            })
            .expect("three-zone paragraph line");
        let l = m.line_data(line).unwrap();
        let z = &l.zones[2];
        let pos = m.pos_at(line, 2, 1).expect("pos in third zone");
        let expected = l
            .zones
            .iter()
            .take(3)
            .enumerate()
            .map(|(i, zone)| u32::try_from(zone.text.chars().count()).unwrap() + u32::from(i < 2))
            .sum::<u32>()
            - u32::try_from(z.text.chars().count()).unwrap()
            + 1;
        assert_eq!(doc_column_of(&m, &pos, line), expected);
        assert!(expected > 1, "third zone column includes both separators");
    }
}
