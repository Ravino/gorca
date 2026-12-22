// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-2/GV-3 snapshot builder: a deterministic CSR snapshot from any [`NodeProvider`].
//! Pure CPU, no IPC, bounded by [`GraphLimits`].

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use std::time::Instant;

use gorca_model::Epoch;

use crate::hash;
use crate::keys::GraphKeys;
use crate::privacy::{SecretLines, node_redacted_stream};
use crate::stable::persistent_name_hash;
use crate::types::{
    EdgeKind, GEOMETRY_NODE_LIMIT, GraphLimits, GraphScope, GraphSnapshot, NodeFeatures,
    NodeProvider, Privacy, STABLE_PATH_MAX_DEPTH, StableStep, SurfaceSig, pack_flags,
};

/// Fast non-cryptographic hasher for the temporary provider-id -> index map (never exported).
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self
                .0
                .wrapping_mul(0x100_0000_01b3)
                .wrapping_add(u64::from(b));
        }
    }
    fn write_u16(&mut self, i: u16) {
        self.write(&i.to_le_bytes());
    }
    fn write_u32(&mut self, i: u32) {
        self.write(&i.to_le_bytes());
    }
    fn write_u64(&mut self, i: u64) {
        self.write(&i.to_le_bytes());
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

type IdMap<Id> = HashMap<Id, u32, BuildHasherDefault<FastHasher>>;

#[derive(Copy, Clone, Default)]
struct PathState {
    steps: [StableStep; STABLE_PATH_MAX_DEPTH],
    /// First root-down step index (0..=12) whose name hash and all below are zero; 12 = none.
    secret_from: u8,
    redacted: bool,
}

struct Ctx {
    keys: GraphKeys,
    app_class: u32,
    surface: SurfaceSig,
    toolkit: u8,
    privacy: Privacy,
}

struct Pending<Id> {
    id: Id,
    parent: Option<u32>,
    depth: u32,
    sibling_index: u16,
    parent_redacted: bool,
    parent_path: PathState,
}

/// Build a snapshot stamped with the current time.
pub fn build_snapshot<P: ?Sized + NodeProvider>(
    provider: &P,
    scope: GraphScope,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: Epoch,
) -> GraphSnapshot {
    build_snapshot_at(provider, scope, limits, keys, epoch, Instant::now())
}

/// Build a snapshot with an explicit `built_at` (deterministic tests).
pub fn build_snapshot_at<P: ?Sized + NodeProvider>(
    provider: &P,
    scope: GraphScope,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: Epoch,
    built_at: Instant,
) -> GraphSnapshot {
    build_snapshot_at_with_ids(provider, scope, limits, keys, epoch, built_at).0
}

/// Build a snapshot and return the provider ids aligned with `snapshot.nodes` (ADR-0036
/// §5.1): same deterministic pre-order traversal and byte-identical snapshot content as
/// [`build_snapshot`]. The id slice is empty when the snapshot is empty.
pub fn build_snapshot_with_ids<P: ?Sized + NodeProvider>(
    provider: &P,
    scope: GraphScope,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: Epoch,
) -> (GraphSnapshot, Arc<[P::Id]>) {
    build_snapshot_at_with_ids(provider, scope, limits, keys, epoch, Instant::now())
}

/// Build a snapshot with explicit `built_at`, returning provider ids aligned with nodes.
pub fn build_snapshot_at_with_ids<P: ?Sized + NodeProvider>(
    provider: &P,
    scope: GraphScope,
    limits: GraphLimits,
    keys: GraphKeys,
    epoch: Epoch,
    built_at: Instant,
) -> (GraphSnapshot, Arc<[P::Id]>) {
    let max_nodes = limits
        .max_nodes
        .min(usize::try_from(u32::MAX).unwrap_or(usize::MAX));
    let revision = provider.revision();
    let empty = |truncated: bool| {
        (
            GraphSnapshot {
                scope,
                built_at,
                epoch,
                revision,
                nodes: Arc::from(Vec::<NodeFeatures>::new()),
                edge_offsets: Arc::from(vec![0u32]),
                edge_targets: Arc::from(Vec::<u32>::new()),
                edge_kinds: Arc::from(Vec::<EdgeKind>::new()),
                truncated,
            },
            Arc::from(Vec::<P::Id>::new()),
        )
    };
    let Some(root_id) = provider.root() else {
        return empty(false);
    };
    if max_nodes == 0 {
        return empty(true);
    }

    let privacy = provider.privacy();
    let app = provider.app();
    let Some(surface) = surface_sig(provider, root_id, keys.persistent(), privacy, app) else {
        return empty(false);
    };
    let ctx = Ctx {
        keys,
        app_class: app_class(keys.per_run(), app),
        surface,
        toolkit: provider.toolkit(),
        privacy,
    };

    let cap = max_nodes.min(1 << 16);
    let mut nodes: Vec<NodeFeatures> = Vec::with_capacity(cap);
    let mut ids: Vec<P::Id> = Vec::with_capacity(cap);
    let mut parents: Vec<Option<u32>> = Vec::with_capacity(cap);
    let mut id_index: IdMap<P::Id> =
        HashMap::with_capacity_and_hasher(cap, BuildHasherDefault::default());
    let mut stack: Vec<Pending<P::Id>> = vec![Pending {
        id: root_id,
        parent: None,
        depth: 0,
        sibling_index: 0,
        parent_redacted: false,
        parent_path: PathState::default(),
    }];
    let mut truncated = false;
    let mut children: Vec<Pending<P::Id>> = Vec::new();
    let mut role_counts: Vec<(u16, u16)> = Vec::new();
    // One X-11 stream over the node fields in pre-order: a prompt/PEM header covers the
    // following lines across siblings and descendants, matching ADR-0002 X-11(a).
    let mut x11 = SecretLines::default();

    while let Some(item) = stack.pop() {
        if nodes.len() >= max_nodes {
            truncated = true;
            break;
        }
        let Some((features, path)) = build_node(
            provider,
            item.id,
            item.depth,
            item.parent_redacted,
            &item.parent_path,
            item.sibling_index,
            &ctx,
            &mut x11,
        ) else {
            continue;
        };
        let idx = u32::try_from(nodes.len()).unwrap_or(u32::MAX - 1);
        id_index.insert(item.id, idx);
        nodes.push(features);
        ids.push(item.id);
        parents.push(item.parent);

        let stack_len = stack.len();
        children.clear();
        role_counts.clear();
        let mut stop = false;
        let depth = item.depth.saturating_add(1);
        provider.children(item.id, &mut |cid| {
            if stop {
                return;
            }
            if nodes.len() + stack_len + children.len() >= max_nodes {
                truncated = true;
                stop = true;
                return;
            }
            let role = provider.role(cid).unwrap_or(0);
            let sibling_index =
                if let Some((_, n)) = role_counts.iter_mut().find(|(r, _)| *r == role) {
                    let old = *n;
                    *n = n.saturating_add(1);
                    old
                } else {
                    role_counts.push((role, 1));
                    0
                };
            children.push(Pending {
                id: cid,
                parent: Some(idx),
                depth,
                sibling_index,
                parent_redacted: path.redacted,
                parent_path: path,
            });
        });
        stack.extend(children.drain(..).rev());
    }

    let n = nodes.len();
    // Build the CSR directly: every node has few outgoing edges, so sorting a small reusable
    // buffer per node beats sorting one global edge vector and keeps determinism exact.
    let mut child_counts: Vec<u32> = vec![0; n];
    for parent in parents.iter().flatten() {
        if let Some(c) = child_counts.get_mut(*parent as usize) {
            *c = c.saturating_add(1);
        }
    }
    let mut child_offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut total_children = 0u32;
    for c in &child_counts {
        child_offsets.push(total_children);
        total_children = total_children.saturating_add(*c);
    }
    child_offsets.push(total_children);
    let mut child_adj: Vec<u32> = vec![0; total_children as usize];
    let mut child_fill: Vec<u32> = vec![0; n];
    for (i, parent) in parents.iter().enumerate() {
        let Some(p) = parent else { continue };
        let pi = *p as usize;
        let slot = child_offsets[pi].saturating_add(child_fill[pi]) as usize;
        if let Some(cell) = child_adj.get_mut(slot) {
            *cell = u32::try_from(i).unwrap_or(u32::MAX - 1);
        }
        child_fill[pi] = child_fill[pi].saturating_add(1);
    }
    let mut geom: Vec<(u32, u32, EdgeKind)> = Vec::new();
    if limits.include_geometry {
        add_geometry_edges(&nodes, &mut geom);
    }
    geom.sort_unstable_by_key(|&(from, to, kind)| (from, to, kind.ordinal()));
    geom.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1 && a.2 == b.2);
    let mut geom_at = 0usize;

    let mut edge_offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut edge_targets: Vec<u32> = Vec::with_capacity(n.saturating_mul(2));
    let mut edge_kinds: Vec<EdgeKind> = Vec::with_capacity(n.saturating_mul(2));
    let mut buf: Vec<(u32, EdgeKind)> = Vec::with_capacity(8);
    for i in 0..n {
        edge_offsets.push(u32::try_from(edge_targets.len()).unwrap_or(u32::MAX));
        buf.clear();
        let from = u32::try_from(i).unwrap_or(u32::MAX - 1);
        let lo = child_offsets[i] as usize;
        let hi = child_offsets[i + 1] as usize;
        for &c in &child_adj[lo..hi] {
            buf.push((c, EdgeKind::Child));
        }
        if i + 1 < n {
            buf.push((
                u32::try_from(i + 1).unwrap_or(u32::MAX - 1),
                EdgeKind::FlowNext,
            ));
        }
        provider.relations(ids[i], &mut |kind, target| {
            if !matches!(
                kind,
                EdgeKind::LabelledBy
                    | EdgeKind::DescribedBy
                    | EdgeKind::Controls
                    | EdgeKind::FlowsTo
            ) {
                return;
            }
            if let Some(&to) = id_index.get(&target)
                && to != from
            {
                buf.push((to, kind));
            }
        });
        while geom_at < geom.len() && geom[geom_at].0 == from {
            let (_, to, kind) = geom[geom_at];
            buf.push((to, kind));
            geom_at += 1;
        }
        buf.sort_unstable_by_key(|&(to, kind)| (to, kind.ordinal()));
        buf.dedup();
        for &(to, kind) in &buf {
            edge_targets.push(to);
            edge_kinds.push(kind);
        }
    }
    edge_offsets.push(u32::try_from(edge_targets.len()).unwrap_or(u32::MAX));
    (
        GraphSnapshot {
            scope,
            built_at,
            epoch,
            revision,
            nodes: Arc::from(nodes),
            edge_offsets: Arc::from(edge_offsets),
            edge_targets: Arc::from(edge_targets),
            edge_kinds: Arc::from(edge_kinds),
            truncated,
        },
        Arc::from(ids),
    )
}

fn app_class(per_run: &crate::hash::Key, app: crate::types::AppStableId) -> u32 {
    let h = hash::hash64(per_run, b"appclass", &app.as_u64().to_le_bytes());
    u32::try_from(h & u64::from(u32::MAX)).unwrap_or(0)
}

fn surface_sig<P: ?Sized + NodeProvider>(
    provider: &P,
    root: P::Id,
    persistent: &crate::hash::Key,
    privacy: Privacy,
    app: crate::types::AppStableId,
) -> Option<SurfaceSig> {
    let mut sig = SurfaceSig {
        app,
        role: 0,
        name_hash: 0,
    };
    let mut got = false;
    let mut x11 = SecretLines::default();
    let ok = provider.with_info(root, &mut |info| {
        got = true;
        let secret = node_redacted_stream(info, privacy, &mut x11);
        sig.role = info.role;
        sig.name_hash = if secret {
            0
        } else {
            persistent_name_hash(persistent, info.name.unwrap_or(""))
        };
    });
    (ok && got).then_some(sig)
}

#[allow(clippy::too_many_arguments)]
fn build_node<P: ?Sized + NodeProvider>(
    provider: &P,
    id: P::Id,
    depth: u32,
    parent_redacted: bool,
    parent_path: &PathState,
    sibling_index: u16,
    ctx: &Ctx,
    x11: &mut SecretLines,
) -> Option<(NodeFeatures, PathState)> {
    let child_count = provider.child_count(id);
    let mut out: Option<(NodeFeatures, PathState)> = None;
    let mut got = false;
    let ok = provider.with_info(id, &mut |info| {
        got = true;
        let own_redacted = node_redacted_stream(info, ctx.privacy, x11);
        let redacted = parent_redacted || own_redacted;
        // The persistent stable-path step hash and the per-run export name hash share the input
        // bytes; computing them as a pair interleaves the two SipHash states. Redacted records
        // carry zero hashes, so neither is computed for them.
        let (persistent_step, per_run_name) = if redacted {
            (0u32, 0u64)
        } else {
            let name = info.name.unwrap_or("");
            let (p, r) = hash::hash64_pair(
                ctx.keys.persistent(),
                ctx.keys.per_run(),
                b"name",
                name.as_bytes(),
            );
            (u32::try_from(p >> 32).unwrap_or(0), r)
        };
        let path = if depth == 0 {
            PathState {
                steps: [StableStep::default(); STABLE_PATH_MAX_DEPTH],
                secret_from: if redacted { 0 } else { 12 },
                redacted,
            }
        } else {
            let mut p = *parent_path;
            p.redacted = redacted;
            if depth <= STABLE_PATH_MAX_DEPTH as u32 {
                let step = usize::try_from(depth - 1)
                    .unwrap_or(0)
                    .min(STABLE_PATH_MAX_DEPTH - 1);
                let ancestor_secret = usize::from(p.secret_from) <= step;
                if own_redacted && usize::from(p.secret_from) > step {
                    p.secret_from = u8::try_from(step).unwrap_or(12);
                }
                let role = info.role;
                let name_hash = if own_redacted || ancestor_secret {
                    0
                } else {
                    persistent_step
                };
                p.steps[step] = StableStep {
                    role,
                    index: sibling_index,
                    name_hash,
                };
            }
            p
        };
        let stable_hash = if redacted {
            0
        } else {
            stable_hash_of(ctx, &path, depth)
        };
        let name_len = if redacted { 0 } else { chars_u16(info.name) };
        let desc_len = if redacted {
            0
        } else {
            chars_u16(info.description)
        };
        let text_len = if redacted { 0 } else { chars_u32(info.text) };
        let name_hash = if redacted || info.name.is_none() {
            0
        } else {
            per_run_name
        };
        let desc_hash = if redacted {
            0
        } else {
            info.description.map_or(0, |s| {
                hash::hash64(ctx.keys.per_run(), b"desc", s.as_bytes())
            })
        };
        let features = NodeFeatures {
            role: info.role,
            flags: pack_flags(info.struct_flags, info.struct_known, info.sem_flags),
            depth: u8::try_from(depth.min(u32::from(u8::MAX))).unwrap_or(u8::MAX),
            toolkit: ctx.toolkit,
            redacted,
            sibling_index: if depth == 0 { 0 } else { sibling_index },
            child_count,
            name_len,
            desc_len,
            text_len,
            app_class: ctx.app_class,
            sem_rev: info.sem_rev,
            bounds: info.bounds.map(clamp_bounds),
            name_hash,
            desc_hash,
            stable_hash,
        };
        out = Some((features, path));
    });
    if ok && got { out } else { None }
}

#[inline]
fn mix_step(h: u64, x: u64) -> u64 {
    let z = h ^ x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    (z ^ (z >> 32))
        .wrapping_mul(0xd6e8_feb8_6659_fd93)
        .rotate_left(27)
}

/// Per-run keyed stable-path hash (`NodeFeatures::stable_hash`): a fast keyed chain over the
/// surface signature, depth and 12 steps. It is a deterministic record hash, not a persistent
/// identity (that is [`crate::StablePath`] under the persistent key).
pub(crate) fn stable_path_hash(
    key: &crate::hash::Key,
    surface: &crate::SurfaceSig,
    depth: u32,
    steps: &[crate::StableStep; STABLE_PATH_MAX_DEPTH],
) -> u64 {
    let k0 = u64::from_le_bytes([
        key[0], key[1], key[2], key[3], key[4], key[5], key[6], key[7],
    ]);
    let k1 = u64::from_le_bytes([
        key[8], key[9], key[10], key[11], key[12], key[13], key[14], key[15],
    ]);
    let mut h = mix_step(k0 ^ 0x7374_6162_6c65_7061, k1);
    h = mix_step(h, surface.app.as_u64());
    h = mix_step(
        h,
        (u64::from(surface.role) << 48) ^ (surface.name_hash & 0x0000_ffff_ffff_ffff),
    );
    h = mix_step(h, u64::from(depth));
    let depth_usize = usize::try_from(depth).unwrap_or(usize::MAX);
    let count = depth_usize.min(STABLE_PATH_MAX_DEPTH);
    for step in &steps[..count] {
        let x = (u64::from(step.role) << 48)
            | (u64::from(step.index) << 32)
            | u64::from(step.name_hash);
        h = mix_step(h, x);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

fn stable_hash_of(ctx: &Ctx, path: &PathState, depth: u32) -> u64 {
    stable_path_hash(ctx.keys.per_run(), &ctx.surface, depth, &path.steps)
}

#[inline]
fn char_count(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

fn chars_u16(s: Option<&str>) -> u16 {
    s.map_or(0, |s| u16::try_from(char_count(s)).unwrap_or(u16::MAX))
}

fn chars_u32(s: Option<&str>) -> u32 {
    s.map_or(0, |s| u32::try_from(char_count(s)).unwrap_or(u32::MAX))
}

fn clamp_i16(v: i32) -> i16 {
    i16::try_from(v).unwrap_or(if v < 0 { i16::MIN } else { i16::MAX })
}

fn clamp_bounds(b: [i32; 4]) -> [i16; 4] {
    [
        clamp_i16(b[0]),
        clamp_i16(b[1]),
        clamp_i16(b[2]),
        clamp_i16(b[3]),
    ]
}

struct GeomNode {
    from: u32,
    x: i32,
    y: i32,
    right: i32,
    bottom: i32,
}

fn add_geometry_edges(nodes: &[NodeFeatures], edges: &mut Vec<(u32, u32, EdgeKind)>) {
    let mut geom: Vec<GeomNode> = Vec::with_capacity(GEOMETRY_NODE_LIMIT);
    for (i, n) in nodes.iter().enumerate() {
        let Some(b) = n.bounds else { continue };
        if geom.len() >= GEOMETRY_NODE_LIMIT {
            break;
        }
        geom.push(GeomNode {
            from: u32::try_from(i).unwrap_or(u32::MAX - 1),
            x: i32::from(b[0]),
            y: i32::from(b[1]),
            right: i32::from(b[0]).saturating_add(i32::from(b[2])),
            bottom: i32::from(b[1]).saturating_add(i32::from(b[3])),
        });
    }
    let len = geom.len();
    for ai in 0..len {
        let a = &geom[ai];
        let (ax, ay, ar, ab) = (a.x, a.y, a.right, a.bottom);
        let mut below: Option<((i32, i32, usize), u32)> = None;
        let mut right: Option<((i32, i32, usize), u32)> = None;
        for (bi, b) in geom.iter().enumerate() {
            let ov_x = ar.min(b.right) - ax.max(b.x);
            let dy = b.y - ay;
            if dy > 0 && ov_x > 0 {
                let key = (dy, -ov_x, bi);
                if below.is_none_or(|(k, _)| key < k) {
                    below = Some((key, b.from));
                }
            }
            let ov_y = ab.min(b.bottom) - ay.max(b.y);
            let dx = b.x - ax;
            if dx > 0 && ov_y > 0 {
                let key = (dx, -ov_y, bi);
                if right.is_none_or(|(k, _)| key < k) {
                    right = Some((key, b.from));
                }
            }
        }
        if let Some((_, to)) = below {
            edges.push((a.from, to, EdgeKind::GeomBelow));
        }
        if let Some((_, to)) = right {
            edges.push((a.from, to, EdgeKind::GeomRightOf));
        }
    }
}
