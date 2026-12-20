// SPDX-License-Identifier: GPL-3.0-or-later
//! The synthetic desktop root (ADR-0035 2.1, 2.6): its children are the current surfaces in
//! deterministic directory order. It is never written into the mirror and never sent to a
//! connector; every read is served from the directory and the mirror alone (zero IPC).

use gorca_model::{ChildList, Lookup, NodeKey, PropMask};

use super::ReviewNode;
use super::collect::is_surface_role;
use super::objnav::{NavMove, is_app_root};
use crate::directory::MirrorDirectory;
use crate::nodekind::is_app_node;

/// Upper bound on surfaces listed for the desktop root (a hostile directory cannot make the
/// walk unbounded).
pub(crate) const MAX_SURFACES: usize = 64;
/// Upper bound on children examined under one application root. A Known child list may be
/// arbitrarily long; surfaces beyond this scan are refused (documented overflow).
const MAX_CHILD_SCAN: usize = MAX_SURFACES * 4;

/// The current surfaces in deterministic stacking order: each application root from the
/// directory, expanded to its top-level window roots when the mirror knows them. Rootless apps
/// and gone nodes are skipped; the walk is bounded by [`MAX_SURFACES`] (`64`) and
/// [`MAX_CHILD_SCAN`] (`256`). When an application has no listed window child the fallback may
/// yield non-window children; the pointer merge places scanned surfaces first and searches the
/// listing after them under the 500 ms command budget (R10-S4).
pub(crate) fn surfaces(dir: &MirrorDirectory) -> Vec<NodeKey> {
    let mut out: Vec<NodeKey> = Vec::new();
    for root in dir.app_roots_ordered() {
        if out.len() >= MAX_SURFACES {
            break;
        }
        let Lookup::Hit(v) = dir.view(root) else {
            continue;
        };
        if !is_app_root(&v.snap) {
            if !out.contains(&root) {
                out.push(root);
            }
            continue;
        }
        let remaining = MAX_SURFACES.saturating_sub(out.len());
        let mut windows: Vec<NodeKey> = Vec::new();
        let mut kids: Vec<NodeKey> = Vec::new();
        if let ChildList::Known(list) = &v.snap.children() {
            for &k in list.iter().take(MAX_CHILD_SCAN) {
                let Lookup::Hit(kv) = dir.view(k) else {
                    continue;
                };
                if is_surface_role(crate::present::entry_of(&kv.snap).sem.role) {
                    if windows.len() < remaining {
                        windows.push(k);
                    }
                    if windows.len() >= remaining {
                        break;
                    }
                } else if kids.len() < remaining {
                    kids.push(k);
                }
            }
        }
        let chosen = if windows.is_empty() { kids } else { windows };
        if chosen.is_empty() {
            if !out.contains(&root) {
                out.push(root);
            }
        } else {
            for k in chosen {
                if out.len() >= MAX_SURFACES {
                    break;
                }
                if !out.contains(&k) {
                    out.push(k);
                }
            }
        }
    }
    out
}

/// Whether `k` is one of the desktop root's direct children: a listed surface, an application
/// root, or a top-level child of an application root (a window or the Shell's surface). The
/// last case matters when the application root's child list is only a count or was never
/// expanded: `surfaces` falls back to the root itself, yet the window under it is still a
/// surface whose parent is `Desktop` (BUG-D, ADR-0035 2.6).
fn parent_is_desktop(dir: &MirrorDirectory, k: NodeKey, list: &[NodeKey]) -> bool {
    if list.contains(&k) {
        return true;
    }
    let Lookup::Hit(v) = dir.view(k) else {
        return false;
    };
    if is_app_root(&v.snap) {
        return true;
    }
    if !v.snap.have().contains(PropMask::PARENT) {
        return false;
    }
    let Some(parent) = v.snap.parent() else {
        return false;
    };
    if parent.app != k.app {
        return false;
    }
    matches!(dir.view(parent), Lookup::Hit(pv) if is_app_root(&pv.snap) || is_app_node(&pv.snap))
}

/// The next/previous surface in directory order, wrapping once when `wrap` is set.
/// `current` is the surface the cursor is on (`None` on the desktop root or when unknown).
pub(crate) fn step_surface(
    dir: &MirrorDirectory,
    current: Option<NodeKey>,
    next: bool,
    wrap: bool,
) -> Option<NodeKey> {
    let list = surfaces(dir);
    if list.is_empty() {
        return None;
    }
    let at = current.and_then(|k| list.iter().position(|s| *s == k));
    let len = list.len();
    match at {
        None => Some(if next { list[0] } else { list[len - 1] }),
        Some(i) => {
            let target = if next {
                if i + 1 < len {
                    i + 1
                } else if wrap {
                    0
                } else {
                    return None;
                }
            } else if i > 0 {
                i - 1
            } else if wrap {
                len - 1
            } else {
                return None;
            };
            Some(list[target])
        }
    }
}

/// The surface in the directory that contains `node` (the node itself or an ancestor at most
/// 64 hops up), without IPC.
pub(crate) fn surface_containing(dir: &MirrorDirectory, node: NodeKey) -> Option<NodeKey> {
    let list = surfaces(dir);
    surface_under(dir, &list, node)
}

/// The surface in `list` that contains `node` (walking parents at most 64 hops).
fn surface_under(dir: &MirrorDirectory, list: &[NodeKey], mut node: NodeKey) -> Option<NodeKey> {
    for _ in 0..64 {
        if list.contains(&node) {
            return Some(node);
        }
        match dir.view(node) {
            Lookup::Hit(v) => {
                let has_parent = v.snap.have().contains(gorca_model::PropMask::PARENT);
                if !has_parent {
                    return None;
                }
                node = v.snap.parent()?;
            }
            Lookup::Miss | Lookup::Gone => return None,
        }
    }
    None
}

/// What a desktop-aware object move produced before the mirror walk.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DesktopStep {
    /// The move was handled: the target (or `None` for an empty answer).
    Done(Option<ReviewNode>),
    /// Walk the native / document tree as usual.
    Fallthrough,
}

/// Object navigation over the desktop root and across its surface children (ADR-0035 2.6).
pub(crate) fn step(dir: &MirrorDirectory, nav: ReviewNode, mv: NavMove) -> DesktopStep {
    match nav {
        ReviewNode::Desktop => {
            let list = surfaces(dir);
            let found = match mv {
                NavMove::Parent => None,
                NavMove::FirstChild | NavMove::Next | NavMove::NextInFlow => list.first().copied(),
                NavMove::Prev | NavMove::PrevInFlow => list.last().copied(),
            };
            DesktopStep::Done(found.map(ReviewNode::Node))
        }
        ReviewNode::Node(k) => {
            let list = surfaces(dir);
            let at = list.iter().position(|s| *s == k);
            let Some(i) = at else {
                // A window whose application root is only a count or was never expanded is
                // not in `surfaces` (the root stands in for it), yet its parent is still the
                // Desktop root. Only `parent` is taken from the desktop; child and sibling
                // moves fall through to the native walk, which descends into the window.
                if parent_is_desktop(dir, k, &list) && matches!(mv, NavMove::Parent) {
                    return DesktopStep::Done(Some(ReviewNode::Desktop));
                }
                return DesktopStep::Fallthrough;
            };
            match mv {
                NavMove::Parent => DesktopStep::Done(Some(ReviewNode::Desktop)),
                NavMove::Next | NavMove::NextInFlow => {
                    DesktopStep::Done(list.get(i + 1).copied().map(ReviewNode::Node))
                }
                NavMove::Prev | NavMove::PrevInFlow => {
                    let prev = i.checked_sub(1).and_then(|j| list.get(j).copied());
                    DesktopStep::Done(prev.map(ReviewNode::Node))
                }
                NavMove::FirstChild => DesktopStep::Fallthrough,
            }
        }
        ReviewNode::Doc { .. } => DesktopStep::Fallthrough,
    }
}
