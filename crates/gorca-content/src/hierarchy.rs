// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic Louvain and structural community helpers (ADR-0039 §6, 0.9c).
//!
//! The helper is pure, bounded and deterministic: input nodes are visited in ascending index
//! order, communities are compared with an exact integer gain and ties keep the current
//! community when it is maximal, otherwise the lowest community id. Community ids are always
//! renumbered by their smallest member index. No floating point is used in the optimisation,
//! so results are identical across hosts.

use std::collections::BTreeMap;

use crate::error::ContentError;

/// Version of the deterministic hierarchy helper.
pub const HIERARCHY_VERSION: &str = "hierarchy.v1";
/// Default bound on nodes accepted by the helper.
pub const MAX_HIERARCHY_NODES: usize = 4096;
/// Default bound on input edges accepted by the helper.
pub const MAX_HIERARCHY_EDGES: usize = 65_536;
/// Default resolution (1.0 in per-mille).
pub const DEFAULT_RESOLUTION_MILLI: u32 = 1000;
/// Default level and sweep bounds.
pub const DEFAULT_MAX_LEVELS: u8 = 8;
/// Default sweeps per level.
pub const DEFAULT_MAX_SWEEPS: u8 = 32;

/// Bounded, explicit hierarchy parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HierarchyParams {
    /// Parameter/table version.
    pub version: &'static str,
    /// Resolution in per-mille (`1..=4000`).
    pub resolution_milli: u32,
    /// Maximum aggregation levels (`1..=16`).
    pub max_levels: u8,
    /// Maximum local-moving sweeps per level (`1..=64`).
    pub max_sweeps: u8,
    /// Maximum node count (`<= MAX_HIERARCHY_NODES`).
    pub max_nodes: usize,
    /// Maximum input edge count (`<= MAX_HIERARCHY_EDGES`).
    pub max_edges: usize,
}

impl HierarchyParams {
    /// Default deterministic parameters used by Related grouping.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            version: HIERARCHY_VERSION,
            resolution_milli: DEFAULT_RESOLUTION_MILLI,
            max_levels: DEFAULT_MAX_LEVELS,
            max_sweeps: DEFAULT_MAX_SWEEPS,
            max_nodes: MAX_HIERARCHY_NODES,
            max_edges: MAX_HIERARCHY_EDGES,
        }
    }

    fn valid(self) -> bool {
        self.version == HIERARCHY_VERSION
            && (1..=4000).contains(&self.resolution_milli)
            && (1..=16).contains(&self.max_levels)
            && (1..=64).contains(&self.max_sweeps)
            && self.max_nodes > 0
            && self.max_nodes <= MAX_HIERARCHY_NODES
            && self.max_edges <= MAX_HIERARCHY_EDGES
    }
}

impl Default for HierarchyParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// One undirected weighted edge (endpoint order is normalised internally; self edges ignored).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WeightedEdge {
    /// First endpoint (0-based node index).
    pub a: u32,
    /// Second endpoint (0-based node index).
    pub b: u32,
    /// Positive integer weight.
    pub weight: u32,
}

/// One deterministic community.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Community {
    /// Contiguous community id (`0..communities.len()`), ordered by smallest member.
    pub id: u32,
    /// Ascending member node indexes.
    pub members: Vec<u32>,
    /// Sum of original undirected edge weights inside this community.
    pub internal_weight: u64,
}

/// Deterministic partition of bounded nodes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Communities {
    /// Helper version.
    pub version: &'static str,
    /// Community id per input node (ascending node order).
    pub assignment: Vec<u32>,
    /// Communities ordered by smallest member index.
    pub communities: Vec<Community>,
    /// Modularity scaled by 1000 (signed; structural fallback reports 0).
    pub modularity_milli: i64,
    /// True when the graph had no edges or structural fallback was used.
    pub fallback: bool,
}

impl Communities {
    /// Number of communities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.communities.len()
    }

    /// Whether there are no nodes/communities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.communities.is_empty()
    }

    /// Community id of a node, if in range.
    #[must_use]
    pub fn community_of(&self, node: u32) -> Option<u32> {
        usize::try_from(node)
            .ok()
            .and_then(|i| self.assignment.get(i).copied())
    }

    /// Members of a community id.
    #[must_use]
    pub fn members(&self, id: u32) -> Option<&[u32]> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.communities.get(i))
            .map(|c| c.members.as_slice())
    }
}

/// Original undirected graph (no self loops) used for final modularity/community weights.
struct OriginalGraph {
    n: usize,
    edges: BTreeMap<(usize, usize), u64>,
}

impl OriginalGraph {
    fn internal_weights(&self, assignment: &[u32], count: usize) -> Vec<u64> {
        let mut out = vec![0u64; count];
        for (&(a, b), &w) in &self.edges {
            if assignment[a] == assignment[b]
                && let Some(slot) = out.get_mut(assignment[a] as usize)
            {
                *slot = slot.saturating_add(w);
            }
        }
        out
    }

    #[allow(clippy::cast_precision_loss)]
    fn modularity_milli(&self, assignment: &[u32], count: usize, resolution_milli: u32) -> i64 {
        let mut degree = vec![0u64; self.n];
        let mut total2 = 0u128;
        for (&(a, b), &w) in &self.edges {
            degree[a] = degree[a].saturating_add(w);
            degree[b] = degree[b].saturating_add(w);
            total2 = total2.saturating_add(u128::from(w) * 2);
        }
        if total2 == 0 {
            return 0;
        }
        let mut comm_tot = vec![0u128; count];
        for (i, &d) in degree.iter().enumerate() {
            if let Some(slot) = comm_tot.get_mut(assignment[i] as usize) {
                *slot = slot.saturating_add(u128::from(d));
            }
        }
        let internal = self.internal_weights(assignment, count);
        // Q = sum_c [in_c / m - res * (tot_c / 2m)^2], with 2m = total2 and in_c = 2*edge_c.
        let mut q = 0.0f64;
        for (c, &w) in internal.iter().enumerate() {
            let in_term = 2.0 * w as f64 / total2 as f64;
            let tot = comm_tot[c] as f64 / total2 as f64;
            let res = f64::from(resolution_milli) / 1000.0;
            q += in_term - res * tot * tot;
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            (q * 1000.0).round() as i64
        }
    }
}

/// Deterministic weighted Louvain over `node_count` nodes. Edges with equal endpoints are
/// ignored; duplicate undirected edges are summed; zero-weight edges are ignored.
///
/// # Errors
/// [`ContentError::InvalidHierarchy`] for invalid parameters/endpoints or exceeding the
/// configured node/edge bounds.
pub fn louvain_communities(
    node_count: usize,
    edges: &[WeightedEdge],
    params: HierarchyParams,
) -> Result<Communities, ContentError> {
    if !params.valid() {
        return Err(ContentError::InvalidHierarchy);
    }
    if node_count > params.max_nodes || node_count > u32::MAX as usize {
        return Err(ContentError::InvalidHierarchy);
    }
    if edges.len() > params.max_edges {
        return Err(ContentError::InvalidHierarchy);
    }
    if node_count == 0 {
        return Ok(Communities {
            version: HIERARCHY_VERSION,
            assignment: Vec::new(),
            communities: Vec::new(),
            modularity_milli: 0,
            fallback: false,
        });
    }
    let mut edge_map: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    for edge in edges {
        let a = usize::try_from(edge.a).map_err(|_| ContentError::InvalidHierarchy)?;
        let b = usize::try_from(edge.b).map_err(|_| ContentError::InvalidHierarchy)?;
        if a >= node_count || b >= node_count {
            return Err(ContentError::InvalidHierarchy);
        }
        if a == b || edge.weight == 0 {
            continue;
        }
        let key = if a < b { (a, b) } else { (b, a) };
        let slot = edge_map.entry(key).or_insert(0);
        *slot = slot.saturating_add(u64::from(edge.weight));
    }
    if edge_map.is_empty() {
        let communities = (0..node_count)
            .map(|i| {
                let id = u32::try_from(i).map_err(|_| ContentError::InvalidHierarchy)?;
                Ok(Community {
                    id,
                    members: vec![id],
                    internal_weight: 0,
                })
            })
            .collect::<Result<Vec<_>, ContentError>>()?;
        return Ok(Communities {
            version: HIERARCHY_VERSION,
            assignment: (0..node_count)
                .map(|i| u32::try_from(i).map_err(|_| ContentError::InvalidHierarchy))
                .collect::<Result<Vec<_>, _>>()?,
            communities,
            modularity_milli: 0,
            fallback: true,
        });
    }
    let original = OriginalGraph {
        n: node_count,
        edges: edge_map.clone(),
    };

    // Current level graph.
    let mut cur_n = node_count;
    let mut cur_self = vec![0u64; node_count];
    let mut cur_adj: Vec<Vec<(usize, u64)>> = vec![Vec::new(); node_count];
    for (&(a, b), &w) in &edge_map {
        cur_adj[a].push((b, w));
        cur_adj[b].push((a, w));
    }
    for list in &mut cur_adj {
        list.sort_unstable_by_key(|&(j, _)| j);
    }
    // Maps each original node to the current level node containing it.
    let mut orig_to_cur: Vec<usize> = (0..node_count).collect();
    let mut levels = 0u8;
    loop {
        let (comm, moved) = local_moving(cur_n, &cur_adj, &cur_self, params);
        if moved {
            for slot in &mut orig_to_cur {
                *slot = comm[*slot];
            }
        }
        let mut new_ids = vec![u32::MAX; cur_n];
        let mut next_id = 0u32;
        let mut remap = vec![0usize; cur_n];
        for (node, &c) in comm.iter().enumerate() {
            if new_ids[c] == u32::MAX {
                new_ids[c] = next_id;
                next_id += 1;
            }
            remap[node] = new_ids[c] as usize;
        }
        if moved {
            for slot in &mut orig_to_cur {
                *slot = remap[*slot];
            }
        }
        let count = next_id as usize;
        levels = levels.saturating_add(1);
        if !moved || count == cur_n || levels >= params.max_levels {
            break;
        }
        // Aggregate to the community graph.
        let mut next_self = vec![0u64; count];
        let mut next_edges: BTreeMap<(usize, usize), u64> = BTreeMap::new();
        for node in 0..cur_n {
            let c = remap[node];
            next_self[c] = next_self[c].saturating_add(cur_self[node]);
            for &(other, w) in &cur_adj[node] {
                if other <= node {
                    continue;
                }
                let d = remap[other];
                if c == d {
                    next_self[c] = next_self[c].saturating_add(w);
                } else {
                    let key = if c < d { (c, d) } else { (d, c) };
                    let slot = next_edges.entry(key).or_insert(0);
                    *slot = slot.saturating_add(w);
                }
            }
        }
        let mut next_adj: Vec<Vec<(usize, u64)>> = vec![Vec::new(); count];
        for (&(a, b), &w) in &next_edges {
            next_adj[a].push((b, w));
            next_adj[b].push((a, w));
        }
        for list in &mut next_adj {
            list.sort_unstable_by_key(|&(j, _)| j);
        }
        cur_n = count;
        cur_self = next_self;
        cur_adj = next_adj;
    }

    // Renumber final communities by smallest member index.
    let mut raw: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (node, &c) in orig_to_cur.iter().enumerate() {
        let id = u32::try_from(c).map_err(|_| ContentError::InvalidHierarchy)?;
        let node = u32::try_from(node).map_err(|_| ContentError::InvalidHierarchy)?;
        raw.entry(id).or_default().push(node);
    }
    let mut groups: Vec<Vec<u32>> = raw.into_values().collect();
    groups.sort_by_key(|members| members.first().copied().unwrap_or(u32::MAX));
    let mut assignment = vec![0u32; node_count];
    for (id, members) in groups.iter().enumerate() {
        let id_u = u32::try_from(id).map_err(|_| ContentError::InvalidHierarchy)?;
        for &node in members {
            if let Some(slot) = assignment.get_mut(node as usize) {
                *slot = id_u;
            }
        }
    }
    let internal = original.internal_weights(&assignment, groups.len());
    let communities = groups
        .into_iter()
        .enumerate()
        .map(|(id, members)| {
            Ok(Community {
                id: u32::try_from(id).map_err(|_| ContentError::InvalidHierarchy)?,
                members,
                internal_weight: internal[id],
            })
        })
        .collect::<Result<Vec<_>, ContentError>>()?;
    let modularity_milli =
        original.modularity_milli(&assignment, communities.len(), params.resolution_milli);
    Ok(Communities {
        version: HIERARCHY_VERSION,
        assignment,
        communities,
        modularity_milli,
        fallback: false,
    })
}

/// Local moving phase with exact integer gain comparison.
fn local_moving(
    n: usize,
    adj: &[Vec<(usize, u64)>],
    self_weight: &[u64],
    params: HierarchyParams,
) -> (Vec<usize>, bool) {
    let mut comm: Vec<usize> = (0..n).collect();
    if n == 0 {
        return (comm, false);
    }
    let mut degree = vec![0u64; n];
    let mut total2 = 0u64;
    for i in 0..n {
        let mut d = self_weight[i].saturating_mul(2);
        for &(_, w) in &adj[i] {
            d = d.saturating_add(w);
        }
        degree[i] = d;
        total2 = total2.saturating_add(d);
    }
    if total2 == 0 {
        return (comm, false);
    }
    let mut tot = vec![0u64; n];
    for (c, &d) in degree.iter().enumerate() {
        tot[c] = d;
    }
    let mut moved_any = false;
    for _ in 0..params.max_sweeps {
        let mut moved = false;
        for i in 0..n {
            let ci = comm[i];
            let ki = degree[i];
            if ki == 0 {
                continue;
            }
            tot[ci] = tot[ci].saturating_sub(ki);
            let mut neigh: BTreeMap<usize, u64> = BTreeMap::new();
            for &(j, w) in &adj[i] {
                if j == i {
                    continue;
                }
                let cj = comm[j];
                let slot = neigh.entry(cj).or_insert(0);
                *slot = slot.saturating_add(w);
            }
            let gain = |c: usize, kin: u64| -> i128 {
                let left = i128::from(total2) * 1000 * i128::from(kin);
                let right =
                    i128::from(params.resolution_milli) * i128::from(ki) * i128::from(tot[c]);
                left - right
            };
            let stay = gain(ci, neigh.get(&ci).copied().unwrap_or(0));
            let mut best_c = ci;
            let mut best_gain = stay;
            for (&c, &kin) in &neigh {
                let g = gain(c, kin);
                if g > best_gain || (g == best_gain && c != ci && best_c == ci && g > stay) {
                    best_gain = g;
                    best_c = c;
                }
            }
            comm[i] = best_c;
            tot[best_c] = tot[best_c].saturating_add(ki);
            if best_c != ci {
                moved = true;
                moved_any = true;
            }
        }
        if !moved {
            break;
        }
    }
    (comm, moved_any)
}

/// Deterministic structural fallback partition: nodes with the same `Some(key)` are grouped;
/// all `None` nodes form one trailing fallback community. Communities are ordered by their
/// smallest member index. This never reads text labels or invents ids.
///
/// # Errors
/// [`ContentError::InvalidHierarchy`] for invalid parameters, mismatched key length or bounds.
pub fn structural_communities(
    node_count: usize,
    keys: &[Option<u32>],
    params: HierarchyParams,
) -> Result<Communities, ContentError> {
    if !params.valid() || node_count > params.max_nodes || keys.len() != node_count {
        return Err(ContentError::InvalidHierarchy);
    }
    if node_count == 0 {
        return Ok(Communities {
            version: HIERARCHY_VERSION,
            assignment: Vec::new(),
            communities: Vec::new(),
            modularity_milli: 0,
            fallback: false,
        });
    }
    let mut groups: BTreeMap<Option<u32>, Vec<u32>> = BTreeMap::new();
    for (i, key) in keys.iter().enumerate() {
        let node = u32::try_from(i).map_err(|_| ContentError::InvalidHierarchy)?;
        groups.entry(*key).or_default().push(node);
    }
    let mut group_list: Vec<(Option<u32>, Vec<u32>)> = groups.into_iter().collect();
    group_list.sort_by_key(|(_, members)| members.first().copied().unwrap_or(u32::MAX));
    let mut assignment = vec![0u32; node_count];
    for (id, (_, members)) in group_list.iter().enumerate() {
        let id_u = u32::try_from(id).map_err(|_| ContentError::InvalidHierarchy)?;
        for &node in members {
            if let Some(slot) = assignment.get_mut(node as usize) {
                *slot = id_u;
            }
        }
    }
    let communities = group_list
        .into_iter()
        .enumerate()
        .map(|(id, (_, members))| {
            Ok(Community {
                id: u32::try_from(id).map_err(|_| ContentError::InvalidHierarchy)?,
                members,
                internal_weight: 0,
            })
        })
        .collect::<Result<Vec<_>, ContentError>>()?;
    Ok(Communities {
        version: HIERARCHY_VERSION,
        fallback: keys.iter().any(Option::is_none),
        assignment,
        communities,
        modularity_milli: 0,
    })
}
