// SPDX-License-Identifier: GPL-3.0-or-later
//! Local query engine over the committed `TreeState` (ADR-0014 section 6.4–6.6).
//!
//! Every query is synchronous over the in-memory tree and never touches the producer: a slow or
//! hung producer cannot delay a reply. Actions are fire-and-forget frames sent to the transport
//! sink; `ActionDone` means the frame entered the bounded buffer, never that the producer applied
//! it. Nodes are only handed to the core; connector diagnostics are counters and close reasons.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use gorca_connector_api::{
    ActionReq, BackendError, BackendOp, BackendReply, LOCATE_COVERED, LocateAim, MatchRule,
};
use gorca_model::text::{TextLine as ModelLine, TextLines, clamp_range};
use gorca_model::{
    AppId, LocalId, NodeKey, NodeSnapshot, Point, Rect, Role, SnapshotBatch, StateSet,
    TextGranularity, TextQuery, TextSelections, TextUnitAt, TextWindowFill, Value,
};
use gorca_rt::mpsc;
use gorca_sem_accesskit::{
    APP_ROOT_LOCAL, Limits, NodeView, RoleInfo, TextData, TreeState, role_of, state_set_of,
};

use crate::protocol::ActionFrame;
use crate::snapshot::{children_keys, snapshot_for_local};

/// Read-only context for one query. `actions` is the bounded producer sink.
pub(crate) struct QueryEnv<'a> {
    pub app: AppId,
    pub state: &'a TreeState,
    pub app_name: &'a Arc<str>,
    pub pid: u32,
    pub limits: &'a Limits,
    pub actions: &'a mpsc::Sender<ActionFrame>,
    pub counters: &'a crate::AccessKitState,
    /// Hard wall-clock deadline for this request (min of its C-2 deadline and the tick budget).
    pub deadline: Instant,
}

impl QueryEnv<'_> {
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn tick(&self, step: usize) -> Result<(), BackendError> {
        if step.is_multiple_of(64) && self.expired() {
            Err(BackendError::Busy)
        } else {
            Ok(())
        }
    }
}

/// Resolve a key to a live node view; `None` means the synthetic application root.
fn resolve<'a>(env: &'a QueryEnv<'_>, key: NodeKey) -> Result<Option<NodeView<'a>>, BackendError> {
    if key.app != env.app {
        return Err(BackendError::Gone);
    }
    if key.local == APP_ROOT_LOCAL {
        return Ok(None);
    }
    env.state
        .node_by_local(key.local)
        .map(Some)
        .ok_or(BackendError::Gone)
}

fn snapshot_of(
    env: &QueryEnv<'_>,
    key: NodeKey,
    now: Instant,
) -> Result<Arc<NodeSnapshot>, BackendError> {
    if key.app != env.app {
        return Err(BackendError::Gone);
    }
    snapshot_for_local(env.app, env.state, key.local, env.app_name, now).ok_or(BackendError::Gone)
}

fn node_key(env: &QueryEnv<'_>, local: LocalId) -> NodeKey {
    NodeKey {
        app: env.app,
        local,
    }
}

fn local_children(env: &QueryEnv<'_>, local: LocalId) -> Result<Vec<LocalId>, BackendError> {
    if local == APP_ROOT_LOCAL {
        return Ok(crate::snapshot::tree_root_keys(env.app, env.state)
            .into_iter()
            .map(|k| k.local)
            .collect());
    }
    let Some(view) = env.state.node_by_local(local) else {
        return Err(BackendError::Gone);
    };
    Ok(view
        .children
        .iter()
        .filter_map(|c| env.state.local_of(view.tree, *c))
        .collect())
}

fn subtree_snapshots(
    env: &QueryEnv<'_>,
    root_local: LocalId,
    max_nodes: usize,
    now: Instant,
) -> Result<SnapshotBatch, BackendError> {
    if root_local != APP_ROOT_LOCAL && env.state.node_by_local(root_local).is_none() {
        return Err(BackendError::Gone);
    }
    let mut nodes = Vec::new();
    let mut stack = vec![root_local];
    let mut truncated = false;
    let mut guard = 0usize;
    let max_guard = max_nodes
        .saturating_add(env.limits.max_tree_nodes)
        .saturating_add(1);
    while let Some(local) = stack.pop() {
        guard += 1;
        env.tick(guard)?;
        if guard > max_guard {
            truncated = true;
            break;
        }
        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }
        let Some(snap) = snapshot_for_local(env.app, env.state, local, env.app_name, now) else {
            continue;
        };
        nodes.push(snap);
        if let Ok(children) = local_children(env, local) {
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    if !stack.is_empty() {
        truncated = true;
    }
    Ok(SnapshotBatch { nodes, truncated })
}

/// The `MatchRule` roles for one node (and app root).
fn matches_rule(role: Role, states: StateSet, rule: &MatchRule) -> bool {
    (rule.roles.is_empty() || rule.roles.contains(&role))
        && states.contains(rule.states_all)
        && !states.intersects(rule.states_none)
}

fn doc_role(role: Role) -> bool {
    matches!(role, Role::Document | Role::DocumentWeb)
}

/// Handle one backend operation synchronously.
pub(crate) fn handle_op(env: &QueryEnv<'_>, op: &BackendOp) -> Result<BackendReply, BackendError> {
    if env.expired() {
        return Err(BackendError::Busy);
    }
    let now = Instant::now();
    match op {
        BackendOp::Fetch { node, .. } => {
            let snap = snapshot_of(env, *node, now)?;
            Ok(BackendReply::Node(snap))
        }
        BackendOp::Children { node, range } => {
            let keys = children_keys(env.app, env.state, *node)?;
            let slice = range_slice(&keys, range);
            Ok(BackendReply::Children(slice.to_vec()))
        }
        BackendOp::ChildSnapshots { node, range, .. } => {
            let keys = children_keys(env.app, env.state, *node)?;
            let slice = range_slice(&keys, range);
            let mut nodes = Vec::with_capacity(slice.len());
            for key in slice {
                nodes.push(snapshot_of(env, *key, now)?);
            }
            Ok(BackendReply::Subtree(SnapshotBatch {
                nodes,
                truncated: false,
            }))
        }
        BackendOp::Subtree { root, max_nodes } => {
            let max = (*max_nodes as usize).min(env.limits.max_tree_nodes);
            if root.app != env.app {
                return Err(BackendError::Gone);
            }
            Ok(BackendReply::Subtree(subtree_snapshots(
                env, root.local, max, now,
            )?))
        }
        BackendOp::Siblings {
            parent,
            node,
            before,
            after,
            want: _,
            indexed: _,
        } => {
            let _ = resolve(env, *node)?;
            let keys = children_keys(env.app, env.state, *parent)?;
            let Some(index) = keys.iter().position(|k| *k == *node) else {
                return Ok(BackendReply::Subtree(SnapshotBatch::default()));
            };
            let start = index.saturating_sub(*before as usize);
            let end = index
                .saturating_add(*after as usize)
                .saturating_add(1)
                .min(keys.len());
            let mut nodes = Vec::with_capacity(end.saturating_sub(start));
            for key in &keys[start..end] {
                nodes.push(snapshot_of(env, *key, now)?);
            }
            Ok(BackendReply::Subtree(SnapshotBatch {
                nodes,
                truncated: false,
            }))
        }
        BackendOp::Ancestry {
            node,
            max_depth,
            want: _,
        } => {
            let mut nodes = Vec::new();
            let mut truncated = false;
            let mut seen: HashSet<LocalId> = HashSet::new();
            let mut cur = *node;
            let mut depth = 0usize;
            let max = usize::from(*max_depth).min(64);
            loop {
                if cur.app != env.app {
                    return Err(BackendError::Gone);
                }
                if !seen.insert(cur.local) {
                    truncated = true;
                    break;
                }
                let snap = snapshot_of(env, cur, now)?;
                nodes.push(snap);
                if cur.local == APP_ROOT_LOCAL {
                    break;
                }
                let Some(view) = env.state.node_by_local(cur.local) else {
                    break;
                };
                let role = role_of(view.role).role;
                let parent = if view.is_root {
                    Some(node_key(env, APP_ROOT_LOCAL))
                } else {
                    view.parent
                        .and_then(|p| env.state.local_of(view.tree, p))
                        .map(|l| node_key(env, l))
                };
                if doc_role(role) {
                    if parent.is_some() {
                        truncated = true;
                    }
                    break;
                }
                let Some(parent) = parent else {
                    break;
                };
                if depth >= max {
                    truncated = true;
                    break;
                }
                depth += 1;
                cur = parent;
            }
            Ok(BackendReply::Subtree(SnapshotBatch { nodes, truncated }))
        }
        BackendOp::CacheDump { max_nodes } => {
            let max = (*max_nodes as usize).min(env.limits.max_tree_nodes);
            let all = crate::snapshot::all_live_local_keys(env.state, env.deadline)?;
            let mut nodes = Vec::with_capacity(all.len().min(max));
            for (step, local) in all.iter().take(max).enumerate() {
                env.tick(step)?;
                if let Some(snap) =
                    snapshot_for_local(env.app, env.state, *local, env.app_name, now)
                {
                    nodes.push(snap);
                }
            }
            Ok(BackendReply::Subtree(SnapshotBatch {
                nodes,
                truncated: all.len() > max,
            }))
        }
        BackendOp::Text(q) => text_query(env, q),
        BackendOp::Action(a) => action_query(env, a),
        BackendOp::Locate {
            node,
            offset,
            strict,
            aim,
        } => locate_query(env, *node, *offset, *strict, aim),
        BackendOp::HitTest { root, point } => hit_test_query(env, *root, *point),
        BackendOp::Collection(rule) => collection_query(env, rule),
        BackendOp::Probe => Ok(BackendReply::ActionDone),
    }
}

fn range_slice<'a, T>(items: &'a [T], range: &Range<u32>) -> &'a [T] {
    let len = items.len();
    let start = (range.start as usize).min(len);
    let end = (range.end as usize).min(len).max(start);
    &items[start..end]
}

fn action_query(env: &QueryEnv<'_>, req: &ActionReq) -> Result<BackendReply, BackendError> {
    let node_key = match req {
        ActionReq::DoDefault { node }
        | ActionReq::Focus { node }
        | ActionReq::SetCaret { node, .. }
        | ActionReq::Select { node }
        | ActionReq::ScrollTo { node }
        | ActionReq::Click { node }
        | ActionReq::ContextMenu { node }
        | ActionReq::SetValue { node, .. } => *node,
    };
    if node_key.app != env.app {
        return Err(BackendError::Gone);
    }
    if node_key.local == APP_ROOT_LOCAL {
        return Err(BackendError::NotSupported);
    }
    let Some(view) = env.state.node_by_local(node_key.local) else {
        return Err(BackendError::Gone);
    };
    let has = |verb: &str| view.actions.iter().any(|a| a == verb);
    let (action, text, range): (&str, Option<String>, Option<(u32, u32)>) = match req {
        ActionReq::DoDefault { .. } | ActionReq::Click { .. } => {
            if !has("click") {
                return Err(BackendError::NotSupported);
            }
            ("click", None, None)
        }
        ActionReq::Focus { .. } => {
            if !has("focus") {
                return Err(BackendError::NotSupported);
            }
            ("focus", None, None)
        }
        ActionReq::SetCaret { offset, .. } => {
            let text_data = view.text;
            if text_data.is_none() && !has("set_text_selection") {
                return Err(BackendError::NotSupported);
            }
            let off = text_data.map_or(*offset, |t| (*offset).min(t.scalar_len()));
            ("set_text_selection", None, Some((off, off)))
        }
        ActionReq::Select { .. } => {
            if has("select") {
                ("select", None, None)
            } else if has("set_text_selection") || view.text.is_some() {
                let range = view.text.map(|t| {
                    if let Some(r) = t.selections.first() {
                        let c = clamp_range(r.clone(), t.scalar_len());
                        (c.start, c.end)
                    } else {
                        let c = t.clamped_caret().unwrap_or(0);
                        (c, c)
                    }
                });
                ("set_text_selection", None, range)
            } else {
                return Err(BackendError::NotSupported);
            }
        }
        ActionReq::ScrollTo { .. } => {
            if !has("scroll_into_view") {
                return Err(BackendError::NotSupported);
            }
            ("scroll_into_view", None, None)
        }
        ActionReq::ContextMenu { .. } => {
            if !has("show_context_menu") {
                return Err(BackendError::NotSupported);
            }
            ("show_context_menu", None, None)
        }
        ActionReq::SetValue { value, .. } => {
            if !has("set_value") {
                return Err(BackendError::NotSupported);
            }
            let text = match value {
                Value::Text(s) => s.to_string(),
                Value::Range { current, .. } => format!("{current}"),
            };
            ("set_value", Some(text), None)
        }
    };
    let frame = ActionFrame {
        tree: view.tree.0,
        node: view.id.0,
        action: action.to_owned(),
        text,
        range,
    };
    match env.actions.try_send(frame) {
        Ok(()) => {
            env.counters.bump_actions_sent();
            Ok(BackendReply::ActionDone)
        }
        Err(mpsc::error::TrySendError::Full(_)) => Err(BackendError::Busy),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(BackendError::Gone),
    }
}

const MAX_TEXT_REPLY: usize = 64 * 1024;
const MAX_VISIBLE_LINES: usize = 200;
const MAX_MATCHES_HARD: usize = 64 * 1024;

fn text_of<'a>(
    env: &'a QueryEnv<'_>,
    node: NodeKey,
) -> Result<(&'a TreeState, NodeView<'a>, &'a TextData), BackendError> {
    let Some(view) = resolve(env, node)? else {
        return Err(BackendError::NotSupported);
    };
    let Some(text) = view.text else {
        return Err(BackendError::NotSupported);
    };
    Ok((env.state, view, text))
}

fn slice_capped(text: &str, start: u32, end: u32, max_bytes: usize) -> Arc<str> {
    let start = start as usize;
    let end = end as usize;
    let mut out = String::new();
    for c in text.chars().skip(start).take(end.saturating_sub(start)) {
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    Arc::from(out)
}

fn text_len(text: &TextData) -> u32 {
    text.scalar_len()
}

fn paragraph_range(text: &str, offset: u32) -> Range<u32> {
    let len = text.chars().count();
    let mut off = (offset as usize).min(len);
    if off == len && len > 0 {
        // At the end, belong to the final paragraph unless an empty trailing one is asked for.
        if !text.ends_with('\n') {
            off = len.saturating_sub(1);
        }
    }
    let chars: Vec<char> = text.chars().collect();
    let mut start = off;
    while start > 0 && chars.get(start - 1).is_some_and(|c| *c != '\n') {
        start -= 1;
    }
    let mut end = off;
    while end < len && chars.get(end).is_some_and(|c| *c != '\n') {
        end += 1;
    }
    u32::try_from(start).unwrap_or(0)..u32::try_from(end).unwrap_or(0)
}

fn at_offset(text: &TextData, offset: u32, unit: TextGranularity) -> Option<Range<u32>> {
    let len = text_len(text);
    let off = offset.min(len);
    match unit {
        TextGranularity::Char => {
            if off < len {
                Some(off..off + 1)
            } else {
                Some(len..len)
            }
        }
        TextGranularity::Word => {
            let starts = text.word_starts.as_ref()?;
            if starts.is_empty() {
                return Some(0..0);
            }
            let idx = match starts.binary_search(&off) {
                Ok(i) => i,
                Err(0) => 0,
                Err(i) => i - 1,
            };
            let start = starts.get(idx).copied().unwrap_or(0).min(len);
            let mut end = starts.get(idx + 1).copied().unwrap_or(len).min(len);
            // `word_starts` marks non-whitespace runs; the end of a word is the next start
            // trimmed back over trailing whitespace (newlines/punctuation gaps included).
            let mut last_non_ws = start;
            for (i, c) in text
                .value
                .chars()
                .skip(start as usize)
                .take(end.saturating_sub(start) as usize)
                .enumerate()
            {
                if !c.is_whitespace() {
                    let pos = start.saturating_add(u32::try_from(i).unwrap_or(u32::MAX));
                    last_non_ws = pos.saturating_add(1);
                }
            }
            if last_non_ws < end {
                end = last_non_ws;
            }
            Some(start..end.max(start))
        }
        TextGranularity::Line => {
            let lines = text.lines.as_ref()?;
            let idx = lines
                .iter()
                .position(|l| off >= l.range.start && off < l.range.end.max(l.range.start))
                .or_else(|| lines.iter().rposition(|l| l.range.start <= off))?;
            let line = lines.get(idx)?;
            let start = line.range.start.min(len);
            let end = line.range.end.min(len).max(start);
            Some(start..end)
        }
        TextGranularity::Paragraph => Some(paragraph_range(&text.value, off)),
        TextGranularity::Sentence => None,
    }
}

fn text_query(env: &QueryEnv<'_>, q: &TextQuery) -> Result<BackendReply, BackendError> {
    match q {
        TextQuery::GetText { node, range } => {
            let (_, _, text) = text_of(env, *node)?;
            let r = clamp_range(range.clone(), text_len(text));
            Ok(BackendReply::Text(slice_capped(
                &text.value,
                r.start,
                r.end,
                MAX_TEXT_REPLY,
            )))
        }
        TextQuery::CaretOffset { node } => {
            let (_, _, text) = text_of(env, *node)?;
            Ok(BackendReply::CaretOffset(text.clamped_caret().unwrap_or(0)))
        }
        TextQuery::Attributes { .. } | TextQuery::Format { .. } => Err(BackendError::NotSupported),
        TextQuery::VisibleLines {
            node,
            clip,
            max_lines,
            max_bytes,
        } => {
            let (_, view, text) = text_of(env, *node)?;
            let lines = text.lines.as_ref().ok_or(BackendError::NotSupported)?;
            let max_lines = usize::from(*max_lines).min(MAX_VISIBLE_LINES);
            let max_bytes = (*max_bytes as usize).min(MAX_TEXT_REPLY);
            let mut out = Vec::new();
            let mut bytes = 0usize;
            let mut truncated = false;
            for (step, line) in lines.iter().enumerate() {
                env.tick(step)?;
                if out.len() >= max_lines {
                    truncated = true;
                    break;
                }
                let rect = line.bounds.and_then(|b| b.to_logical_rect(view.scale));
                if let Some(rect) = rect
                    && !rects_intersect(rect, *clip)
                {
                    continue;
                }
                if bytes.saturating_add(line.text.len()) > max_bytes {
                    truncated = true;
                    break;
                }
                bytes = bytes.saturating_add(line.text.len());
                out.push(ModelLine {
                    range: line.range.clone(),
                    text: Arc::from(line.text.as_str()),
                    rect,
                });
            }
            Ok(BackendReply::Lines(TextLines {
                lines: out,
                truncated,
            }))
        }
        TextQuery::AtOffset { node, offset, unit } => {
            let (_, _, text) = text_of(env, *node)?;
            let range = at_offset(text, *offset, *unit).ok_or(BackendError::NotSupported)?;
            let slice = slice_capped(&text.value, range.start, range.end, MAX_TEXT_REPLY);
            Ok(BackendReply::Unit(TextUnitAt { range, text: slice }))
        }
        TextQuery::Selections { node } => {
            let (_, _, text) = text_of(env, *node)?;
            let len = text_len(text);
            let mut ranges = Vec::new();
            for r in text.selections.iter().take(8) {
                let c = clamp_range(r.clone(), len);
                let scalar_len = c.end.saturating_sub(c.start);
                let s = if scalar_len > gorca_model::MAX_SELECTION_TEXT {
                    Arc::from("")
                } else {
                    slice_capped(&text.value, c.start, c.end, MAX_TEXT_REPLY)
                };
                ranges.push((c, s));
            }
            Ok(BackendReply::Selections(TextSelections { ranges }))
        }
        TextQuery::Window {
            node,
            around,
            radius,
        } => {
            let (_, _, text) = text_of(env, *node)?;
            let len = text_len(text);
            let center = around.map_or_else(|| text.clamped_caret().unwrap_or(0), |a| a.min(len));
            let start = center.saturating_sub(*radius);
            let end = center.saturating_add(*radius).min(len);
            let slice = slice_capped(&text.value, start, end, MAX_TEXT_REPLY);
            let caret = if around.is_none() {
                Some(text.clamped_caret().unwrap_or(0))
            } else {
                None
            };
            Ok(BackendReply::Window(TextWindowFill {
                base: start,
                text: slice,
                len,
                caret,
            }))
        }
        TextQuery::Screen { node } => {
            let (_, _, text) = text_of(env, *node)?;
            let len = text_len(text);
            let caret = Some(text.clamped_caret().unwrap_or(0));
            if text.value.len() <= MAX_TEXT_REPLY {
                return Ok(BackendReply::Window(TextWindowFill {
                    base: 0,
                    text: Arc::from(text.value.as_str()),
                    len,
                    caret,
                }));
            }
            let mut kept: Vec<char> = Vec::new();
            let mut bytes = 0usize;
            for (step, c) in text.value.chars().rev().enumerate() {
                env.tick(step)?;
                if bytes + c.len_utf8() > MAX_TEXT_REPLY {
                    break;
                }
                bytes += c.len_utf8();
                kept.push(c);
            }
            kept.reverse();
            let base = len.saturating_sub(u32::try_from(kept.len()).unwrap_or(0));
            Ok(BackendReply::Window(TextWindowFill {
                base,
                text: Arc::from(kept.into_iter().collect::<String>()),
                len,
                caret,
            }))
        }
    }
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    let ar = i64::from(a.x) + i64::from(a.w);
    let ab = i64::from(a.y) + i64::from(a.h);
    let br = i64::from(b.x) + i64::from(b.w);
    let bb = i64::from(b.y) + i64::from(b.h);
    i64::from(a.x) < br && i64::from(b.x) < ar && i64::from(a.y) < bb && i64::from(b.y) < ab
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x1 = i64::from(a.x).max(i64::from(b.x));
    let y1 = i64::from(a.y).max(i64::from(b.y));
    let ar = i64::from(a.x) + i64::from(a.w);
    let ab = i64::from(a.y) + i64::from(a.h);
    let br = i64::from(b.x) + i64::from(b.w);
    let bb = i64::from(b.y) + i64::from(b.h);
    let x2 = ar.min(br);
    let y2 = ab.min(bb);
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let x = i32::try_from(x1).ok()?;
    let y = i32::try_from(y1).ok()?;
    let w = u32::try_from(x2 - x1).ok()?;
    let h = u32::try_from(y2 - y1).ok()?;
    Some(Rect { x, y, w, h })
}

/// Clip `rect` by every ancestor's bounds (including the node) and the tree window rect.
fn clip_visible(env: &QueryEnv<'_>, view: &NodeView<'_>, rect: Rect) -> Option<Rect> {
    let mut clipped = rect;
    let mut cur = Some(view.id);
    let mut guard = 0usize;
    while let Some(id) = cur {
        guard += 1;
        if guard > env.limits.max_depth + 1 {
            break;
        }
        let Some(v) = env.state.node(view.tree, id) else {
            break;
        };
        if let Some(b) = v.bounds_rect() {
            clipped = intersect(clipped, b)?;
        }
        if v.is_root {
            break;
        }
        cur = v.parent;
    }
    if let Some(w) = env
        .state
        .tree_info(view.tree)
        .and_then(|i| i.window.as_ref())
    {
        let width = w.size.0.round();
        let height = w.size.1.round();
        if width > 0.0
            && height > 0.0
            && width <= f64::from(i32::MAX)
            && height <= f64::from(i32::MAX)
        {
            let win = Rect {
                x: 0,
                y: 0,
                w: round_u32(width),
                h: round_u32(height),
            };
            clipped = intersect(clipped, win)?;
        }
    }
    Some(clipped)
}

#[allow(clippy::cast_possible_truncation)]
fn round_i32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_u32(v: f64) -> u32 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    v.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

fn toplevel_hint(
    env: &QueryEnv<'_>,
    view: &NodeView<'_>,
) -> Option<gorca_output_api::ToplevelHint> {
    let info = env.state.tree_info(view.tree)?;
    let w = info.window.as_ref()?;
    Some(gorca_output_api::ToplevelHint {
        pid: env.pid,
        title: Arc::from(w.title.as_str()),
        atspi_origin: (round_i32(w.origin.0), round_i32(w.origin.1)),
        atspi_size: (round_i32(w.size.0), round_i32(w.size.1)),
        child_space: gorca_output_api::ChildSpace::Toplevel,
        pid_is_proxy: false,
        active: w.active,
    })
}

fn centre(rect: Rect) -> (f64, f64) {
    (
        f64::from(rect.x) + f64::from(rect.w) / 2.0,
        f64::from(rect.y) + f64::from(rect.h) / 2.0,
    )
}

fn aim_point(rect: Rect, excluded: Option<Rect>, aim: &LocateAim) -> Option<(f64, f64)> {
    match aim {
        LocateAim::Centre => Some(centre(rect)),
        LocateAim::At { x, y } => {
            if rect.w == 0 || rect.h == 0 {
                return None;
            }
            let px = f64::from((*x).min(1000));
            let py = f64::from((*y).min(1000));
            let max_x = f64::from(rect.w.saturating_sub(1));
            let max_y = f64::from(rect.h.saturating_sub(1));
            let dx = (f64::from(rect.w) * px / 1000.0).floor().min(max_x);
            let dy = (f64::from(rect.h) * py / 1000.0).floor().min(max_y);
            Some((f64::from(rect.x) + dx, f64::from(rect.y) + dy))
        }
        LocateAim::Outside { .. } => {
            let Some(excluded) = excluded else {
                return Some(centre(rect));
            };
            let Some(overlap) = intersect(rect, excluded) else {
                return Some(centre(rect));
            };
            let rx = i64::from(rect.x) + i64::from(rect.w);
            let ry = i64::from(rect.y) + i64::from(rect.h);
            let ox = i64::from(overlap.x) + i64::from(overlap.w);
            let oy = i64::from(overlap.y) + i64::from(overlap.h);
            let strips: [(i64, i64, i64, i64); 4] = [
                (
                    i64::from(rect.x),
                    i64::from(overlap.x),
                    i64::from(rect.y),
                    ry,
                ),
                (ox, rx, i64::from(rect.y), ry),
                (
                    i64::from(rect.x),
                    rx,
                    i64::from(rect.y),
                    i64::from(overlap.y),
                ),
                (i64::from(rect.x), rx, oy, ry),
            ];
            let best = strips
                .into_iter()
                .filter(|(x1, x2, y1, y2)| x2 > x1 && y2 > y1)
                .max_by_key(|(x1, x2, y1, y2)| (x2 - x1) * (y2 - y1))?;
            Some((midpoint(best.0, best.1), midpoint(best.2, best.3)))
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn midpoint(a: i64, b: i64) -> f64 {
    (a + b) as f64 / 2.0
}

fn locate_rect<'a>(
    env: &'a QueryEnv<'_>,
    key: NodeKey,
    offset: Option<u32>,
) -> Result<(NodeView<'a>, Rect), BackendError> {
    let Some(view) = resolve(env, key)? else {
        return Err(BackendError::NotSupported);
    };
    let rect = if let Some(offset) = offset {
        let text = view.text.ok_or(BackendError::NotSupported)?;
        let lines = text.lines.as_ref().ok_or(BackendError::NotSupported)?;
        let len = text_len(text);
        let off = offset.min(len);
        let line = lines
            .iter()
            .find(|l| off >= l.range.start && off < l.range.end.max(l.range.start))
            .or_else(|| {
                lines
                    .iter()
                    .rposition(|l| l.range.start <= off)
                    .and_then(|i| lines.get(i))
            })
            .ok_or(BackendError::NotSupported)?;
        let b = line.bounds.ok_or(BackendError::NotSupported)?;
        b.to_logical_rect(view.scale)
            .ok_or(BackendError::NotSupported)?
    } else {
        view.bounds_rect().ok_or(BackendError::NotSupported)?
    };
    let clipped = clip_visible(env, &view, rect).ok_or(BackendError::NotSupported)?;
    Ok((view, clipped))
}

fn locate_query(
    env: &QueryEnv<'_>,
    key: NodeKey,
    offset: Option<u32>,
    strict: bool,
    aim: &LocateAim,
) -> Result<BackendReply, BackendError> {
    if key.app != env.app {
        return Err(BackendError::Gone);
    }
    if key.local == APP_ROOT_LOCAL {
        return Err(BackendError::NotSupported);
    }
    if strict {
        return Err(BackendError::Protocol(LOCATE_COVERED.to_owned()));
    }
    let (view, rect) = locate_rect(env, key, offset)?;
    let excluded = match aim {
        LocateAim::Outside { node } => {
            if node.app != env.app {
                return Err(BackendError::Gone);
            }
            let (_, r) = locate_rect(env, *node, None)?;
            Some(r)
        }
        LocateAim::Centre | LocateAim::At { .. } => None,
    };
    let (x, y) = aim_point(rect, excluded, aim).ok_or(BackendError::NotSupported)?;
    let top = toplevel_hint(env, &view).ok_or(BackendError::NotSupported)?;
    Ok(BackendReply::Target(
        gorca_output_api::PointTarget::Window { top, x, y },
    ))
}

fn hit_test_query(
    env: &QueryEnv<'_>,
    root: NodeKey,
    point: Point,
) -> Result<BackendReply, BackendError> {
    if root.app != env.app {
        return Err(BackendError::Gone);
    }
    if root.local == APP_ROOT_LOCAL {
        return Ok(BackendReply::Hit(None));
    }
    let Some(_) = env.state.node_by_local(root.local) else {
        return Err(BackendError::Gone);
    };
    let mut hit: Option<LocalId> = None;
    let mut stack = vec![root.local];
    let mut steps = 0usize;
    let max_steps = env.limits.max_tree_nodes.saturating_add(1);
    while let Some(local) = stack.pop() {
        steps += 1;
        env.tick(steps)?;
        if steps > max_steps {
            break;
        }
        let Some(view) = env.state.node_by_local(local) else {
            continue;
        };
        if view.states & (gorca_sem_accesskit::STATE_HIDDEN | gorca_sem_accesskit::STATE_OFFSCREEN)
            != 0
        {
            continue;
        }
        if let Some(rect) = view.bounds_rect()
            && rect.contains(point)
        {
            hit = Some(local);
        }
        for child in view.children.iter().rev() {
            if let Some(l) = env.state.local_of(view.tree, *child) {
                stack.push(l);
            }
        }
    }
    Ok(BackendReply::Hit(hit.map(|l| node_key(env, l))))
}

fn collection_query(env: &QueryEnv<'_>, rule: &MatchRule) -> Result<BackendReply, BackendError> {
    let root = rule.root;
    if root.app != env.app {
        return Err(BackendError::Gone);
    }
    if root.local != APP_ROOT_LOCAL && env.state.node_by_local(root.local).is_none() {
        return Err(BackendError::Gone);
    }
    let limit = (rule.max_results as usize)
        .min(env.limits.max_tree_nodes)
        .min(MAX_MATCHES_HARD);
    let mut matches = Vec::new();
    if limit == 0 {
        return Ok(BackendReply::Matches(matches));
    }
    let mut stack = vec![root.local];
    let mut steps = 0usize;
    let max_steps = env.limits.max_tree_nodes.saturating_add(1);
    while let Some(local) = stack.pop() {
        steps += 1;
        env.tick(steps)?;
        if steps > max_steps || matches.len() >= limit {
            break;
        }
        if local == APP_ROOT_LOCAL {
            if matches_rule(Role::Application, StateSet::empty(), rule) {
                matches.push(node_key(env, APP_ROOT_LOCAL));
            }
            for root in crate::snapshot::tree_root_keys(env.app, env.state)
                .into_iter()
                .rev()
            {
                stack.push(root.local);
            }
        } else if let Some(view) = env.state.node_by_local(local) {
            let info: RoleInfo = role_of(view.role);
            if matches_rule(info.role, state_set_of(&view), rule) {
                matches.push(node_key(env, local));
            }
            for child in view.children.iter().rev() {
                if let Some(l) = env.state.local_of(view.tree, *child) {
                    stack.push(l);
                }
            }
        }
    }
    Ok(BackendReply::Matches(matches))
}
