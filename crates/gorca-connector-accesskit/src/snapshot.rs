// SPDX-License-Identifier: GPL-3.0-or-later
//! Model snapshot construction and the synthetic app root (ADR-0014 sections 4.4, 5.1, 6.3).
//!
//! Real nodes are built by the one pure normaliser in `gorca-sem-accesskit` (`node_snapshot`).
//! The synthetic application root is `LocalId(0)`, owns every live tree root as its children,
//! and is never a focus target. Connector diagnostics (counters and close reasons) never carry
//! node text.

use std::sync::Arc;
use std::time::Instant;

use gorca_connector_api::BackendError;
use gorca_model::sem::{Group, GroupMask, NameFrom, SemRole, SrcRecord};
use gorca_model::{
    AppId, ChildList, Freshness, LocalId, NodeKey, NodeSem, NodeSnapshot, Role, StateSet,
};
use gorca_sem_accesskit::{APP_ROOT_LOCAL, NodeView, TreeState, node_snapshot};

/// The synthetic app-root key of `app`.
pub(crate) fn app_root_key(app: AppId) -> NodeKey {
    NodeKey {
        app,
        local: APP_ROOT_LOCAL,
    }
}

/// The root keys of all live trees, ordered by `TreeId` for determinism.
pub(crate) fn tree_root_keys(app: AppId, state: &TreeState) -> Vec<NodeKey> {
    let mut trees: Vec<_> = state.tree_ids().collect();
    trees.sort_unstable();
    trees
        .into_iter()
        .filter_map(|tree| {
            let root = state.root(tree)?;
            let local = state.local_of(tree, root)?;
            Some(NodeKey { app, local })
        })
        .collect()
}

fn child_keys(app: AppId, state: &TreeState, view: &NodeView<'_>) -> Vec<NodeKey> {
    view.children
        .iter()
        .filter_map(|child| {
            let local = state.local_of(view.tree, *child)?;
            Some(NodeKey { app, local })
        })
        .collect()
}

/// Build a snapshot for one live `LocalId` of `app`.
pub(crate) fn snapshot_for_local(
    app: AppId,
    state: &TreeState,
    local: LocalId,
    app_name: &Arc<str>,
    now: Instant,
) -> Option<Arc<NodeSnapshot>> {
    if local == APP_ROOT_LOCAL {
        return Some(app_root_snapshot(app, state, app_name, now));
    }
    let view = state.node_by_local(local)?;
    let key = NodeKey { app, local };
    let parent = if view.is_root {
        Some(app_root_key(app))
    } else {
        view.parent
            .and_then(|p| state.local_of(view.tree, p))
            .map(|p| NodeKey { app, local: p })
    };
    let children: Vec<NodeKey> = child_keys(app, state, &view);
    let mut snap = node_snapshot(
        key,
        parent,
        ChildList::Known(children.into_iter().collect()),
        &view,
        Freshness::Fresh { at: now },
    );
    if view.is_secret() {
        snap = snap.force_secret();
    }
    Some(Arc::new(snap))
}

/// Build the synthetic application root snapshot.
pub(crate) fn app_root_snapshot(
    app: AppId,
    state: &TreeState,
    app_name: &Arc<str>,
    now: Instant,
) -> Arc<NodeSnapshot> {
    let key = app_root_key(app);
    let children: Vec<NodeKey> = tree_root_keys(app, state);
    let mut rec = SrcRecord::default();
    rec.sem.role = SemRole::Application;
    rec.sem.name_from = NameFrom::Author;
    rec.name = Some(Arc::clone(app_name)).filter(|s| !s.is_empty());
    let mut known = GroupMask::EMPTY;
    for g in [Group::Role, Group::Name, Group::Description, Group::Flags] {
        known.set(g, true);
    }
    rec.known = known;
    let snap = NodeSnapshot::new(key, Freshness::Fresh { at: now })
        .with_name(rec.name.clone())
        .with_parent(None)
        .with_children(ChildList::Known(children.into_iter().collect()))
        .with_have(
            gorca_model::PropMask::NAME
                | gorca_model::PropMask::ROLE
                | gorca_model::PropMask::STATES
                | gorca_model::PropMask::CHILDREN
                | gorca_model::PropMask::PARENT,
        )
        .with_source(Role::Application, StateSet::empty())
        .with_sem(NodeSem {
            rec: Some(Arc::new(rec)),
            entry: None,
        });
    Arc::new(snap)
}

/// Direct child keys of `key` (app root -> tree roots; node -> children).
pub(crate) fn children_keys(
    app: AppId,
    state: &TreeState,
    key: NodeKey,
) -> Result<Vec<NodeKey>, BackendError> {
    if key.app != app {
        return Err(BackendError::Gone);
    }
    if key.local == APP_ROOT_LOCAL {
        return Ok(tree_root_keys(app, state));
    }
    let view = state.node_by_local(key.local).ok_or(BackendError::Gone)?;
    Ok(child_keys(app, state, &view))
}

/// Rough snapshot size estimate for the bounded snapshot outbox/chunks (not exact allocation).
pub(crate) fn approx_snapshot_bytes(snap: &NodeSnapshot) -> usize {
    let mut n = 192;
    if let Some(name) = snap.name() {
        n += name.len();
    }
    if let Some(desc) = snap.description() {
        n += desc.len();
    }
    if let Some(gorca_model::Value::Text(t)) = snap.value() {
        n += t.len();
    }
    if let ChildList::Known(children) = snap.children() {
        n += children.len() * std::mem::size_of::<NodeKey>();
    }
    if let Some(rec) = &snap.sem().rec
        && let Some(name) = &rec.name
    {
        n += name.len();
    }
    n
}

/// All live local keys in deterministic tree order (for app-root CacheDump and collection),
/// stopping with `Busy` at the request deadline.
pub(crate) fn all_live_local_keys(
    state: &TreeState,
    deadline: Instant,
) -> Result<Vec<LocalId>, BackendError> {
    let mut out = Vec::new();
    out.push(APP_ROOT_LOCAL);
    let mut ids: Vec<_> = state.tree_ids().collect();
    ids.sort_unstable();
    let mut steps = 0usize;
    for tree in ids {
        let mut stack: Vec<_> = state.root(tree).into_iter().collect();
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps.is_multiple_of(64) && Instant::now() >= deadline {
                return Err(BackendError::Busy);
            }
            let Some(view) = state.node(tree, id) else {
                continue;
            };
            out.push(view.local);
            for child in view.children.iter().rev() {
                stack.push(*child);
            }
        }
    }
    Ok(out)
}
