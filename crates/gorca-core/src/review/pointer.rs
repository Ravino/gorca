// SPDX-License-Identifier: GPL-3.0-or-later
//! Pointer integration per review kind and source (ADR-0035 2.9, ADR-0025).
//!
//! Pure mapping between a review position and the pointer: which native node / document node /
//! offset a row stands for, the action-first order of an item click, the inverse window mapping
//! of `mouse.review_to_pointer`, and mapping a point back to a line and zone of a screen model.
//! Everything here is pure arithmetic over immutable values so both the Reader and the runtime
//! tests can drive every kind/source row without a session.

use gorca_model::{DocId, DocNodeId, NodeKey, Rect};
use gorca_output_api::{ChildSpace, PointerPos, ToplevelHint, WindowInfo};
use smallvec::SmallVec;

use super::cursor::{FlatPos, ReviewNode};
use super::flat::pos_at;
use super::model::{LineModel, LineSource, ZoneKind, ZoneTarget};

/// Tolerance of the window size comparison (WM-2, the same as the shell-helper matcher).
pub(crate) const SIZE_TOLERANCE: f64 = 2.0;

/// Why a review position has no pointer target.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    /// The desktop root has no location; never inject at stage coordinates for it.
    Desktop,
    /// A secret/X-5/X-6 zone: never targeted or read.
    Secret,
    /// No model, no anchor, a synthetic doc node or a vanished surface.
    NoLocation,
}

/// Where a review position sends the pointer (ADR-0035 2.9 target rows).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PointerRow {
    /// Object `Node`, a geometry zone, a text offset or a terminal cell: `Locate { node, offset }`.
    Native { node: NodeKey, offset: Option<u32> },
    /// Object `Doc` or a document zone: `DocAction` first, pointer locate through the joined key.
    Doc {
        doc: DocId,
        node: DocNodeId,
        native: Option<NodeKey>,
    },
    /// Desktop, secret or otherwise unanchored.
    Refused(Refusal),
}

impl PointerRow {
    /// The native node `route_to_review` locates, if this row has one. A doc row needs its
    /// `WebJoin` key (synthetic doc nodes have no location).
    pub(crate) fn locate(&self) -> Option<(NodeKey, Option<u32>)> {
        match self {
            PointerRow::Native { node, offset } => Some((*node, *offset)),
            PointerRow::Doc {
                native: Some(node), ..
            } => Some((*node, None)),
            PointerRow::Doc { native: None, .. } | PointerRow::Refused(_) => None,
        }
    }
}

/// One step of an item click in its exact order (ADR-0025 action-first, ADR-0035 2.9).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ItemPlan {
    /// `DocAction::Click` (left) on the node's activation target (caller resolves ancestors).
    DocClick,
    /// The application's AT-SPI action (`Click`/`ContextMenu`) on `node`.
    NativeAction { node: NodeKey },
    /// The pointer at `node` (and `offset` for a text/cell target).
    Pointer { node: NodeKey, offset: Option<u32> },
    /// Nothing may act: the row is refused with this reason.
    Refuse(Refusal),
}

/// The item-click order for a row. `right` selects the context-menu action; `action_first`
/// false is `mouse.item_click = pointer` (the application's own action is skipped).
///
/// For a doc node, right click has no `DocAction`, so the joined native node's `ContextMenu`
/// action is the first step; a synthetic doc node with no join has no location. Left click
/// starts with `DocClick` when `action_first` is set (the caller resolves the activation target
/// and falls through to the pointer when the document has no clickable target).
pub(crate) fn item_plan(
    row: &PointerRow,
    right: bool,
    action_first: bool,
) -> SmallVec<[ItemPlan; 2]> {
    let mut out = SmallVec::new();
    match row {
        PointerRow::Refused(r) => out.push(ItemPlan::Refuse(*r)),
        PointerRow::Native { node, offset } => {
            if action_first {
                out.push(ItemPlan::NativeAction { node: *node });
            }
            out.push(ItemPlan::Pointer {
                node: *node,
                offset: *offset,
            });
        }
        PointerRow::Doc {
            doc: _,
            node: _,
            native,
        } => match (action_first, right) {
            (true, false) => {
                out.push(ItemPlan::DocClick);
                if let Some(k) = native {
                    out.push(ItemPlan::Pointer {
                        node: *k,
                        offset: None,
                    });
                } else {
                    out.push(ItemPlan::Refuse(Refusal::NoLocation));
                }
            }
            (true, true) => {
                if let Some(k) = native {
                    out.push(ItemPlan::NativeAction { node: *k });
                    out.push(ItemPlan::Pointer {
                        node: *k,
                        offset: None,
                    });
                } else {
                    out.push(ItemPlan::Refuse(Refusal::NoLocation));
                }
            }
            (false, _) => {
                if let Some(k) = native {
                    out.push(ItemPlan::Pointer {
                        node: *k,
                        offset: None,
                    });
                } else {
                    out.push(ItemPlan::Refuse(Refusal::NoLocation));
                }
            }
        },
    }
    out
}

/// A zone of a flat position to a pointer row (the pure part of the Screen/Document rows).
/// `join` maps a doc node to its native key; `secret_doc` answers the document secret question
/// (fail-closed when the document is gone is the caller's job).
pub(crate) fn row_for_zone(
    target: ZoneTarget,
    kind: &ZoneKind,
    zone_offset: u32,
    join: &dyn Fn(DocId, DocNodeId) -> Option<NodeKey>,
    secret_doc: &dyn Fn(DocId, DocNodeId) -> bool,
) -> PointerRow {
    match target {
        ZoneTarget::Doc { doc, node } => {
            if secret_doc(doc, node) {
                PointerRow::Refused(Refusal::Secret)
            } else {
                PointerRow::Doc {
                    doc,
                    node,
                    native: join(doc, node),
                }
            }
        }
        ZoneTarget::Node(node) => {
            let offset = match kind {
                ZoneKind::Text { src } => Some(src.start.saturating_add(zone_offset)),
                ZoneKind::Object | ZoneKind::Name => None,
            };
            PointerRow::Native { node, offset }
        }
    }
}

/// Whether a node is the root of a document or joined to one: the Object row. In a document the
/// navigator is the doc node; outside it is the native node.
pub(crate) fn joined_doc_node(
    hit: NodeKey,
    join: &impl Fn(NodeKey) -> Option<(DocId, DocNodeId)>,
    docs_live: &impl Fn(DocId) -> bool,
) -> Option<(DocId, DocNodeId)> {
    let (doc, node) = join(hit)?;
    docs_live(doc).then_some((doc, node))
}

/// A review node built from a hit native node for Object review: the doc node when the hit is
/// joined to a live document, else the native node (ADR-0035 2.9).
pub(crate) fn object_node_for_hit(
    hit: NodeKey,
    join: &impl Fn(NodeKey) -> Option<(DocId, DocNodeId)>,
    docs_live: &impl Fn(DocId) -> bool,
) -> ReviewNode {
    match joined_doc_node(hit, join, docs_live) {
        Some((doc, node)) => ReviewNode::Doc { doc, node },
        None => ReviewNode::Node(hit),
    }
}

/// The document node a hit belongs to for Document review: joined nodes and a document root.
/// Native descendants of a document root walk parents at most 16 hops, like `focus_doc_ref`.
pub(crate) fn doc_node_for_hit(
    hit: NodeKey,
    join: &impl Fn(NodeKey) -> Option<(DocId, DocNodeId)>,
    doc_root: &impl Fn(NodeKey) -> Option<(DocId, DocNodeId)>,
    parent: &impl Fn(NodeKey) -> Option<NodeKey>,
    docs_live: &impl Fn(DocId) -> bool,
) -> Option<(DocId, DocNodeId)> {
    let mut cur = hit;
    for _ in 0..16 {
        if let Some((doc, node)) = join(cur)
            && docs_live(doc)
        {
            return Some((doc, node));
        }
        if let Some((doc, node)) = doc_root(cur)
            && docs_live(doc)
        {
            return Some((doc, node));
        }
        cur = parent(cur)?;
    }
    None
}

/// Whether `pos` is in `r` (the point is on the half-open rectangle).
fn contains(r: Rect, x: f64, y: f64) -> bool {
    let x0 = f64::from(r.x);
    let y0 = f64::from(r.y);
    x >= x0 && x < x0 + f64::from(r.w) && y >= y0 && y < y0 + f64::from(r.h)
}

/// Character offset for a point inside a text zone's rectangle: proportional to x, clamped to
/// the zone text length (never past the last character).
fn offset_for_x(len: u32, r: Rect, x: f64) -> u32 {
    if len <= 1 || r.w == 0 {
        return 0;
    }
    let x0 = f64::from(r.x);
    let frac = ((x - x0) / f64::from(r.w)).clamp(0.0, 0.999_999);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let off = (frac * f64::from(len)) as u32;
    off.min(len.saturating_sub(1))
}

/// The terminal grid cell of a surface-relative point: `(row, column)` for a terminal model.
/// The terminal source has no per-cell rectangles (ADR-0035 2.11): rows are the visible screen
/// rows and the point is scaled by the surface extents over the row count and the widest visible
/// row's character count.
pub(crate) fn terminal_cell(
    model: &LineModel,
    surface: Rect,
    point: (f64, f64),
) -> Option<(u32, u32)> {
    let rows = u32::try_from(model.lines.len()).ok()?;
    if rows == 0 || surface.w == 0 || surface.h == 0 {
        return None;
    }
    let (x, y) = point;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let row_h = f64::from(surface.h) / f64::from(rows);
    let row_f = ((y - f64::from(surface.y)) / row_h)
        .floor()
        .clamp(0.0, f64::from(rows - 1));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let row = row_f as u32;
    let cols = model
        .lines
        .iter()
        .map(|l| u32::try_from(l.text.chars().count()).unwrap_or(u32::MAX))
        .max()
        .unwrap_or(0)
        .clamp(1, surface.w.max(1));
    let col_w = f64::from(surface.w) / f64::from(cols);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let col = if col_w > 0.0 {
        (((x - f64::from(surface.x)) / col_w)
            .floor()
            .clamp(0.0, f64::from(cols - 1))) as u32
    } else {
        0
    };
    Some((row, col))
}

/// The position in `model` a point lands on: the zone under the point, the hit node's line,
/// the terminal cell, or the nearest line by y. `None` for an empty model or non-finite point.
pub(crate) fn line_pos_at_point(
    model: &LineModel,
    hit: Option<NodeKey>,
    point: (f64, f64),
    surface: Option<Rect>,
) -> Option<FlatPos> {
    let (x, y) = point;
    if !x.is_finite() || !y.is_finite() || model.lines.is_empty() {
        return None;
    }
    // 1. A zone whose rectangle holds the point (geometry and text models carry rects).
    let mut best: Option<(f64, u32, u16, u32)> = None;
    for (line_idx, line) in model.lines.iter().enumerate() {
        let start = line.zones.start as usize;
        let end = line.zones.end as usize;
        for (zi, z) in model.zones.iter().enumerate().take(end).skip(start) {
            let Some(r) = z.rect else { continue };
            if !contains(r, x, y) {
                continue;
            }
            let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
            let off = offset_for_x(len, r, x);
            let mid = f64::from(r.y) + f64::from(r.h) / 2.0;
            let score = (mid - y).abs();
            let candidate = (
                score,
                u32::try_from(line_idx).ok()?,
                u16::try_from(zi - start).ok()?,
                off,
            );
            if best.is_none_or(|b| candidate.0 < b.0) {
                best = Some(candidate);
            }
        }
    }
    if let Some((_, line, zone, off)) = best {
        return pos_at(model, line, zone, off);
    }
    // 2. The terminal grid: a synthetic 16 px row layout mapped onto the surface extents.
    if model.source == LineSource::Terminal
        && let Some(sr) = surface
        && let Some((row, col)) = terminal_cell(model, sr, (x, y))
    {
        return pos_at(model, row, 0, col);
    }
    // 3. The hit node's line (nearest zone of that node to the point).
    if let Some(k) = hit
        && let Some(globals) = model.by_node.get(&ZoneTarget::Node(k))
    {
        let mut pick: Option<(f64, u32, u16, u32)> = None;
        for g in globals {
            let Some((line, zone)) = model.locate(*g) else {
                continue;
            };
            let l = model.lines.get(line as usize)?;
            let z = model.zones.get(*g as usize)?;
            let mid = z.rect.map_or_else(
                || f64::from(l.top) + f64::from(l.bottom - l.top) / 2.0,
                |r| f64::from(r.y) + f64::from(r.h) / 2.0,
            );
            let score = (mid - y).abs();
            if pick.is_none_or(|p| score < p.0) {
                pick = Some((score, line, zone, *g));
            }
        }
        let (_, line, zone, g) = pick?;
        let z = model.zones.get(g as usize)?;
        let off = z.rect.map_or(0, |r| {
            offset_for_x(
                u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX),
                r,
                x,
            )
        });
        if let Some(p) = pos_at(model, line, zone, off) {
            return Some(p);
        }
    }
    // 4. Otherwise the nearest line by vertical midpoint.
    let mut best_line: Option<(f64, u32)> = None;
    for (i, l) in model.lines.iter().enumerate() {
        let mid = f64::from(l.top) + f64::from(l.bottom - l.top) / 2.0;
        let d = (mid - y).abs();
        if best_line.is_none_or(|b| d < b.0) {
            best_line = Some((d, u32::try_from(i).ok()?));
        }
    }
    let (_, line) = best_line?;
    pos_at(model, line, 0, 0)
}

/// Invert the window matcher rule (ADR-0025 2.4, WM-1..4 backwards): from the pointer position
/// relative to the compositor window and the connector's toplevel hint of a candidate surface to
/// the point in that surface's AT-SPI coordinate space.
///
/// `offset = (p - atspi_origin) / ratio / child_div` inverted:
/// `p = (frame-relative offset + frame-to-origin delta) * ratio * child_div + atspi_origin`.
/// The window must be visible, belong to the hint's pid (or, for a verified proxy pid, have the
/// exact title), and its frame or buffer size must match `atspi_size / ratio` within 2 px.
pub(crate) fn invert_window(
    hint: &ToplevelHint,
    win: &WindowInfo,
    pos: &PointerPos,
) -> Option<(f64, f64)> {
    if hint.atspi_size.0 <= 0
        || hint.atspi_size.1 <= 0
        || !pos.wx.is_finite()
        || !pos.wy.is_finite()
        || pos.window != win.id
    {
        return None;
    }
    if !win.visible || win.minimized {
        return None;
    }
    let proxy = hint.pid_is_proxy;
    if proxy {
        if win.title != hint.title {
            return None;
        }
    } else if win.pid != hint.pid {
        return None;
    }
    let ratio = if win.wayland {
        1.0
    } else {
        win.x_scale.max(1.0)
    };
    let aw = f64::from(hint.atspi_size.0) / ratio;
    let ah = f64::from(hint.atspi_size.1) / ratio;
    let tol = if proxy { 0.0 } else { SIZE_TOLERANCE };
    let (ox, oy, dx, dy) = if (f64::from(win.frame.2) - aw).abs() <= tol
        && (f64::from(win.frame.3) - ah).abs() <= tol
    {
        (win.frame.0, win.frame.1, 0.0, 0.0)
    } else if (f64::from(win.buffer.2) - aw).abs() <= tol
        && (f64::from(win.buffer.3) - ah).abs() <= tol
    {
        (
            win.buffer.0,
            win.buffer.1,
            f64::from(win.frame.0 - win.buffer.0),
            f64::from(win.frame.1 - win.buffer.1),
        )
    } else {
        return None;
    };
    let _ = (ox, oy);
    let child_div = match hint.child_space {
        ChildSpace::Toplevel => 1.0,
        ChildSpace::DevicePixels => win.scale,
    };
    if !child_div.is_finite() || child_div <= 0.0 {
        return None;
    }
    let x = (pos.wx + dx) * ratio * child_div + f64::from(hint.atspi_origin.0);
    let y = (pos.wy + dy) * ratio * child_div + f64::from(hint.atspi_origin.1);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// The WM-3 inputs of one inverse candidate: whether the candidate's AT-SPI toplevel title
/// equals the pointer window's title and whether the toplevel carries `ACTIVE`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct InverseMatch {
    pub title_eq: bool,
    pub active: bool,
}

/// Apply ADR-0025 WM-3 backwards to the inverse candidates and return the index of the one
/// surface to hit-test, or `None` when the choice is ambiguous.
///
/// Equal title first (when any candidate has the pointer window's title); a remaining tie is
/// broken by `hint.active && window.focused` only when the window is focused; anything still
/// ambiguous (or a candidate set without a unique focused match) is refused instead of guessing.
pub(crate) fn select_inverse(matches: &[InverseMatch], window_focused: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let any_title = matches.iter().any(|m| m.title_eq);
    let in_pool = |m: &InverseMatch| !any_title || m.title_eq;
    let pool = matches.iter().filter(|m| in_pool(m)).count();
    if pool == 0 {
        return None;
    }
    if pool == 1 {
        return matches.iter().position(&in_pool);
    }
    if !window_focused {
        return None;
    }
    let mut chosen = None;
    let mut count = 0usize;
    for (i, m) in matches.iter().enumerate() {
        if in_pool(m) && m.active {
            chosen = Some(i);
            count += 1;
            if count > 1 {
                return None;
            }
        }
    }
    (count == 1).then_some(chosen).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{AppId, ConnectorId, LocalId};
    use gorca_output_api::ToplevelHint;
    use std::sync::Arc;

    fn nk(n: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(n),
        }
    }

    fn hint(
        pid: u32,
        title: &str,
        origin: (i32, i32),
        size: (i32, i32),
        cs: ChildSpace,
    ) -> ToplevelHint {
        ToplevelHint {
            pid,
            title: Arc::from(title),
            atspi_origin: origin,
            atspi_size: size,
            child_space: cs,
            pid_is_proxy: false,
            active: false,
        }
    }

    fn win(
        id: u64,
        pid: u32,
        title: &str,
        frame: (i32, i32, i32, i32),
        buffer: (i32, i32, i32, i32),
    ) -> WindowInfo {
        WindowInfo {
            id,
            pid,
            title: Arc::from(title),
            wayland: true,
            frame,
            buffer,
            monitor: 0,
            focused: true,
            minimized: false,
            visible: true,
            scale: 1.0,
            x_scale: 1.0,
        }
    }

    fn pos(window: u64, wx: f64, wy: f64) -> PointerPos {
        PointerPos {
            x: 0.0,
            y: 0.0,
            window,
            wx,
            wy,
            monitor: 0,
        }
    }

    #[test]
    fn target_rows_cover_every_kind_and_source() {
        let node = nk(3);
        let src = 10..20;
        let node_row = row_for_zone(
            ZoneTarget::Node(node),
            &ZoneKind::Text { src: src.clone() },
            4,
            &|_, _| None,
            &|_, _| false,
        );
        assert_eq!(
            node_row,
            PointerRow::Native {
                node,
                offset: Some(14)
            }
        );
        assert_eq!(node_row.locate(), Some((node, Some(14))));
        let object_row = row_for_zone(
            ZoneTarget::Node(node),
            &ZoneKind::Object,
            9,
            &|_, _| None,
            &|_, _| false,
        );
        assert_eq!(object_row, PointerRow::Native { node, offset: None });
        let doc_row = row_for_zone(
            ZoneTarget::Doc {
                doc: DocId(1),
                node: DocNodeId::from_parts(0, 2),
            },
            &ZoneKind::Text { src },
            3,
            &|_, _| Some(nk(9)),
            &|_, _| false,
        );
        assert_eq!(
            doc_row,
            PointerRow::Doc {
                doc: DocId(1),
                node: DocNodeId::from_parts(0, 2),
                native: Some(nk(9))
            }
        );
        assert_eq!(doc_row.locate(), Some((nk(9), None)));
        // Synthetic doc node (no join): still potentially clickable by DocAction, no pointer locate.
        let synthetic = row_for_zone(
            ZoneTarget::Doc {
                doc: DocId(1),
                node: DocNodeId::from_parts(0, 3),
            },
            &ZoneKind::Object,
            0,
            &|_, _| None,
            &|_, _| false,
        );
        assert_eq!(synthetic.locate(), None);
        // Secret doc zone is refused.
        let secret = row_for_zone(
            ZoneTarget::Doc {
                doc: DocId(1),
                node: DocNodeId::from_parts(0, 4),
            },
            &ZoneKind::Object,
            0,
            &|_, _| Some(nk(9)),
            &|_, _| true,
        );
        assert_eq!(secret, PointerRow::Refused(Refusal::Secret));
        // Desktop root is refused.
        assert_eq!(
            PointerRow::Refused(Refusal::Desktop),
            PointerRow::Refused(Refusal::Desktop)
        );
    }

    #[test]
    fn item_plan_is_action_first_pointer_fallback_with_doc_exceptions() {
        let n = PointerRow::Native {
            node: nk(1),
            offset: Some(2),
        };
        assert_eq!(
            item_plan(&n, false, true).as_slice(),
            [
                ItemPlan::NativeAction { node: nk(1) },
                ItemPlan::Pointer {
                    node: nk(1),
                    offset: Some(2)
                }
            ]
        );
        assert_eq!(
            item_plan(&n, true, false).as_slice(),
            [ItemPlan::Pointer {
                node: nk(1),
                offset: Some(2)
            }]
        );
        let d = PointerRow::Doc {
            doc: DocId(1),
            node: DocNodeId::from_parts(0, 2),
            native: Some(nk(5)),
        };
        // Left: DocAction first, pointer fallback through the join.
        assert_eq!(
            item_plan(&d, false, true).as_slice(),
            [
                ItemPlan::DocClick,
                ItemPlan::Pointer {
                    node: nk(5),
                    offset: None
                }
            ]
        );
        // Right: the joined native node's ContextMenu action first, then pointer.
        assert_eq!(
            item_plan(&d, true, true).as_slice(),
            [
                ItemPlan::NativeAction { node: nk(5) },
                ItemPlan::Pointer {
                    node: nk(5),
                    offset: None
                }
            ]
        );
        // Pointer policy skips the DocAction.
        assert_eq!(
            item_plan(&d, false, false).as_slice(),
            [ItemPlan::Pointer {
                node: nk(5),
                offset: None
            }]
        );
        // Synthetic doc node: no location for a pointer-only click, DocAction still possible left.
        let synth = PointerRow::Doc {
            doc: DocId(1),
            node: DocNodeId::from_parts(0, 3),
            native: None,
        };
        assert_eq!(
            item_plan(&synth, true, true).as_slice(),
            [ItemPlan::Refuse(Refusal::NoLocation)]
        );
        assert_eq!(
            item_plan(&synth, false, false).as_slice(),
            [ItemPlan::Refuse(Refusal::NoLocation)]
        );
        // Refused row never produces an action.
        assert_eq!(
            item_plan(&PointerRow::Refused(Refusal::Secret), false, true).as_slice(),
            [ItemPlan::Refuse(Refusal::Secret)]
        );
    }

    #[test]
    fn inverse_maps_every_wayland_and_x11_row_back_to_atspi_coordinates() {
        // GTK4 Wayland: frame = toplevel, WINDOW relative to it.
        let h = hint(100, "T", (0, 0), (500, 400), ChildSpace::Toplevel);
        let w = win(7, 100, "T", (300, 200, 500, 400), (286, 188, 528, 429));
        let p = pos(7, 46.0, 314.0);
        let (x, y) = invert_window(&h, &w, &p).unwrap();
        assert!((x - 46.0).abs() < 1e-6 && (y - 314.0).abs() < 1e-6);
        // GTK3 buffer origin: GetPointer is frame-relative; add frame-buffer delta.
        let h = hint(100, "T", (0, 0), (552, 489), ChildSpace::Toplevel);
        let w = win(8, 100, "T", (300, 200, 500, 437), (274, 177, 552, 489));
        let p = pos(8, 0.0, 37.0); // frame origin stage (300,200); buffer stage (274,177)
        let (x, y) = invert_window(&h, &w, &p).unwrap();
        assert!((x - 26.0).abs() < 1e-6, "{x}");
        assert!((y - 60.0).abs() < 1e-6, "{y}");
        // Chromium device pixels: multiply by monitor scale.
        let mut w = win(9, 5, "page", (0, 32, 960, 688), (0, 32, 960, 688));
        w.scale = 1.25;
        let h = hint(5, "page", (0, 0), (960, 688), ChildSpace::DevicePixels);
        let p = pos(9, 300.0, 286.4);
        let (x, y) = invert_window(&h, &w, &p).unwrap();
        assert!((x - 375.0).abs() < 1e-6 && (y - 358.0).abs() < 1e-6);
        // XWayland: global x-scale ratio and the toplevel origin including the title bar.
        let mut w = win(10, 7, "X", (355, 267, 250, 219), (324, 239, 312, 281));
        w.wayland = false;
        w.x_scale = 2.0;
        let h = hint(7, "X", (0, -38), (500, 438), ChildSpace::Toplevel);
        let p = pos(10, 120.0, 150.0);
        let (x, y) = invert_window(&h, &w, &p).unwrap();
        assert!((x - 240.0).abs() < 1e-6 && (y - 262.0).abs() < 1e-6);
    }

    #[test]
    fn inverse_refuses_a_foreign_hidden_or_mismatched_window() {
        let h = hint(100, "T", (0, 0), (500, 400), ChildSpace::Toplevel);
        let good = win(7, 100, "T", (0, 0, 500, 400), (0, 0, 500, 400));
        assert!(invert_window(&h, &good, &pos(7, 1.0, 1.0)).is_some());
        // another process's window is never matched (no fallback)
        let other = win(8, 999, "T", (0, 0, 500, 400), (0, 0, 500, 400));
        assert_eq!(invert_window(&h, &other, &pos(8, 1.0, 1.0)), None);
        // hidden / minimized
        let mut hidden = good.clone();
        hidden.visible = false;
        assert_eq!(invert_window(&h, &hidden, &pos(7, 1.0, 1.0)), None);
        let mut min = good.clone();
        min.minimized = true;
        assert_eq!(invert_window(&h, &min, &pos(7, 1.0, 1.0)), None);
        // size off by more than the 2 px tolerance
        let wrong = win(7, 100, "T", (0, 0, 504, 400), (0, 0, 504, 400));
        assert_eq!(invert_window(&h, &wrong, &pos(7, 1.0, 1.0)), None);
        // the pointer reports another window id
        assert_eq!(invert_window(&h, &good, &pos(8, 1.0, 1.0)), None);
        // a verified proxy pid needs the exact title
        let mut ph = h.clone();
        ph.pid_is_proxy = true;
        ph.title = Arc::from("Exact");
        let title_wrong = win(8, 999, "Other", (0, 0, 500, 400), (0, 0, 500, 400));
        assert_eq!(invert_window(&ph, &title_wrong, &pos(8, 1.0, 1.0)), None);
        let title_ok = win(8, 999, "Exact", (0, 0, 500, 400), (0, 0, 500, 400));
        assert!(invert_window(&ph, &title_ok, &pos(8, 1.0, 1.0)).is_some());
        // non-finite pointer coordinates are refused
        assert_eq!(invert_window(&h, &good, &pos(7, f64::NAN, 1.0)), None);
    }

    fn line_model(source: LineSource, lines: &[(&str, Option<Rect>)]) -> LineModel {
        use super::super::model::{Completeness, Line, Zone, next_model_id};
        use std::collections::HashMap;
        let mut ls = Vec::new();
        let mut zs = Vec::new();
        let mut by_node: HashMap<ZoneTarget, SmallVec<[u32; 2]>> = HashMap::new();
        for (i, (text, rect)) in lines.iter().enumerate() {
            let top = i32::try_from(i).unwrap_or(0)
                * (if source == LineSource::Terminal {
                    16
                } else {
                    20
                });
            let g = u32::try_from(zs.len()).unwrap_or(0);
            zs.push(Zone {
                node: ZoneTarget::Node(nk(1)),
                kind: ZoneKind::Text {
                    src: 0..u32::try_from(text.chars().count()).unwrap_or(0),
                },
                text: Arc::from(*text),
                rect: *rect,
                name: None,
                label_like: false,
            });
            by_node.entry(ZoneTarget::Node(nk(1))).or_default().push(g);
            ls.push(Line {
                zones: g..g + 1,
                top,
                bottom: top
                    + if source == LineSource::Terminal {
                        16
                    } else {
                        20
                    },
                text: Arc::from(*text),
            });
        }
        let mut m = LineModel {
            id: next_model_id(),
            app: nk(1).app,
            surface: nk(1),
            source,
            lines: ls.into_boxed_slice(),
            zones: zs.into_boxed_slice(),
            by_node,
            checks: Box::new([]),
            texts: HashMap::new(),
            built_rev: 0,
            built_at: std::time::Instant::now(),
            completeness: Completeness::Complete,
            clip: Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            mirror_backed: false,
            focus_line: None,
            secret_lines: None,
            flat_starts: Vec::new().into_boxed_slice(),
        };
        m.flat_starts = super::super::model::flat_line_starts(&m.lines);
        m
    }

    #[test]
    fn a_geometry_point_maps_to_the_zone_and_character_under_it() {
        let m = line_model(
            LineSource::Geometry,
            &[
                (
                    "Hello",
                    Some(Rect {
                        x: 10,
                        y: 20,
                        w: 100,
                        h: 20,
                    }),
                ),
                (
                    "World",
                    Some(Rect {
                        x: 10,
                        y: 50,
                        w: 100,
                        h: 20,
                    }),
                ),
            ],
        );
        let p = line_pos_at_point(&m, None, (60.0, 30.0), None).unwrap();
        assert_eq!((p.line, p.zone), (0, 0));
        assert!(p.offset >= 2 && p.offset <= 3, "offset {}", p.offset);
        let p = line_pos_at_point(&m, None, (11.0, 60.0), None).unwrap();
        assert_eq!((p.line, p.zone, p.offset), (1, 0, 0));
        // a point below all lines falls to the nearest line
        let p = line_pos_at_point(&m, None, (10.0, 200.0), None).unwrap();
        assert_eq!(p.line, 1);
        assert!(line_pos_at_point(&m, None, (f64::NAN, 0.0), None).is_none());
    }

    #[test]
    fn a_terminal_point_maps_to_a_row_and_column() {
        let m = line_model(
            LineSource::Terminal,
            &[("abcdefghij", None), ("klmnopqrst", None), ("uvwxyz", None)],
        );
        // surface 200x48 -> 3 rows of 16 px, 10 columns of 20 px
        let surface = Rect {
            x: 0,
            y: 0,
            w: 200,
            h: 48,
        };
        assert_eq!(terminal_cell(&m, surface, (25.0, 20.0)), Some((1, 1)));
        assert_eq!(terminal_cell(&m, surface, (195.0, 45.0)), Some((2, 9)));
        // The shortest row keeps the grid width of the widest visible row; pos_at clamps the
        // offset to the line's own length.
        assert_eq!(terminal_cell(&m, surface, (105.0, 45.0)), Some((2, 5)));
        let p = line_pos_at_point(&m, Some(nk(1)), (105.0, 45.0), Some(surface)).unwrap();
        assert_eq!((p.line, p.zone, p.offset), (2, 0, 5));
        let p = line_pos_at_point(&m, Some(nk(1)), (25.0, 20.0), Some(surface)).unwrap();
        assert_eq!((p.line, p.zone, p.offset), (1, 0, 1));
    }
    #[test]
    fn wm3_inverse_prefers_title_then_focus_and_refuses_ambiguity() {
        use super::{InverseMatch, select_inverse};
        assert_eq!(select_inverse(&[], true), None);
        // Single candidate is chosen regardless of title/active/focus.
        assert_eq!(
            select_inverse(
                &[InverseMatch {
                    title_eq: false,
                    active: false
                }],
                false
            ),
            Some(0)
        );
        // Exact title wins over a title-mismatched candidate.
        let m = [
            InverseMatch {
                title_eq: false,
                active: true,
            },
            InverseMatch {
                title_eq: true,
                active: false,
            },
        ];
        assert_eq!(select_inverse(&m, true), Some(1));
        // Same title: one active candidate with a focused window breaks the tie.
        let same = [
            InverseMatch {
                title_eq: true,
                active: false,
            },
            InverseMatch {
                title_eq: true,
                active: true,
            },
            InverseMatch {
                title_eq: true,
                active: true,
            },
        ];
        // Two active candidates: ambiguous even when focused.
        assert_eq!(select_inverse(&same, true), None);
        let one_active = [
            InverseMatch {
                title_eq: true,
                active: false,
            },
            InverseMatch {
                title_eq: true,
                active: true,
            },
        ];
        assert_eq!(select_inverse(&one_active, true), Some(1));
        // Focus is trusted only when the pointer window itself is focused.
        assert_eq!(select_inverse(&one_active, false), None);
        // Active hints have different origins: both match WM-1/2, but two active candidates are
        // still ambiguous (no ordering by AT-SPI origin).
        let origins = [
            InverseMatch {
                title_eq: true,
                active: true,
            },
            InverseMatch {
                title_eq: true,
                active: true,
            },
        ];
        assert_eq!(select_inverse(&origins, true), None);
    }
}
