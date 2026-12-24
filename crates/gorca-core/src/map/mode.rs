// SPDX-License-Identifier: GPL-3.0-or-later
//! Map mode state and labels (ADR-0002 §8, ADR-0039 §4.5–§5.3): Reader-owned navigation state
//! over immutable content or experience map generations, live privacy-resolved labels, zoom
//! submaps and deterministic O(1) cell steps.

use std::sync::Arc;

use gorca_content::{COMMON_DIM, FuseParams, fuse};
use gorca_doc::web::DocRead;
use gorca_exp::ExperienceMapState;
use gorca_graph::GraphScope;
use gorca_i18n::{MsgId as M, msg, t};
use gorca_input_api::CmdId;
use gorca_map::{
    ArithmeticProfile, BuildOutcome, CellId, MapDir, MapGrid, MapParams, MapPath, SomMap, Vectors,
};
use gorca_model::sem::{SemEntry, SemRole, Semantics};
use gorca_model::{DocId, Lookup};
use gorca_present::role_word_of;

use crate::chooser::sources::map::{
    LiveMember, MAX_CELL_MEMBERS, dominant_role, live_member, top_terms,
};
use crate::commands::CoreCmd;
use crate::directory::MirrorDirectory;
use crate::map::MapSnapshot;
use crate::present::entry_of;
use crate::present::node::is_secret;
use crate::representation::{RelatedIndex, RelatedKey, ScopeNodeRef};
use crate::review::cursor::ReviewNode;
use crate::speakable;

/// Zoom sub-map threshold from ADR-0002 §8: cells with more live members open a sub-map.
pub(crate) const MAP_ZOOM_THRESHOLD: usize = 30;
/// Bound on synchronous sub-map construction (Reader lane protection).
const MAX_ZOOM_MEMBERS: usize = 256;

/// Label lens of `Mode::Map` (ADR-0002 §8.1): topic terms, role kind or mixed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Lens {
    Topic,
    Kind,
    Mixed,
}

impl Lens {
    pub(crate) const fn next(self) -> Self {
        match self {
            Lens::Topic => Lens::Kind,
            Lens::Kind => Lens::Mixed,
            Lens::Mixed => Lens::Topic,
        }
    }
}

/// Reader-owned map navigation state (ADR-0002 §8.1). Pure data; commands implement transitions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MapNav {
    Overview { cell: CellId },
    Members { cell: CellId, idx: u32 },
}

/// Source of one map session; refresh/last-ready generations follow this identity.
#[derive(Clone)]
pub(crate) enum MapSource {
    Content {
        key: RelatedKey,
        generation: u64,
        index: Option<Arc<RelatedIndex>>,
    },
    Experience {
        generation: u64,
    },
}

impl std::fmt::Debug for MapSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapSource::Content {
                key, generation, ..
            } => f
                .debug_struct("Content")
                .field("scope", &key.scope)
                .field("generation", generation)
                .finish_non_exhaustive(),
            MapSource::Experience { generation } => f
                .debug_struct("Experience")
                .field("generation", generation)
                .finish(),
        }
    }
}

/// One nested map level: top or zoom sub-map for content, or the experience codebook.
#[derive(Clone)]
pub(crate) enum MapLevel {
    Content {
        map: Arc<SomMap>,
        targets: Arc<[ScopeNodeRef]>,
    },
    Experience {
        map: Arc<ExperienceMapState>,
        generation: u64,
    },
}

impl std::fmt::Debug for MapLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapLevel::Content { map, targets } => f
                .debug_struct("Content")
                .field("cells", &map.cell_count())
                .field("targets", &targets.len())
                .finish(),
            MapLevel::Experience { map, generation } => f
                .debug_struct("Experience")
                .field("cells", &map.cell_count())
                .field("generation", generation)
                .finish(),
        }
    }
}

impl MapLevel {
    pub(crate) fn grid(&self) -> MapGrid {
        match self {
            MapLevel::Content { map, .. } => map.grid(),
            MapLevel::Experience { map, .. } => map.grid(),
        }
    }

    pub(crate) fn step(&self, from: CellId, dir: MapDir) -> Option<CellId> {
        match self {
            MapLevel::Content { map, .. } => map.step(from, dir),
            MapLevel::Experience { map, .. } => map.step(from, dir),
        }
    }

    fn is_non_empty(&self, cell: CellId) -> bool {
        match self {
            MapLevel::Content { map, .. } => map.cell_member_count(cell) > 0,
            MapLevel::Experience { map, .. } => map.is_non_empty(cell),
        }
    }

    fn non_empty_cells(&self) -> Vec<CellId> {
        match self {
            MapLevel::Content { map, .. } => map.non_empty_cells().collect(),
            MapLevel::Experience { map, .. } => map.non_empty_cells().collect(),
        }
    }
}

/// Member of a map cell: a live content target or an experience command habit.
#[derive(Clone, Debug)]
pub(crate) enum MapMember {
    Content { target: ScopeNodeRef, label: String },
    Experience { command: u16, label: String },
}

impl MapMember {
    pub(crate) fn label(&self) -> &str {
        match self {
            MapMember::Content { label, .. } | MapMember::Experience { label, .. } => label,
        }
    }
}

/// One active `Mode::Map` session in the Reader.
pub(crate) struct MapSession {
    pub(crate) source: MapSource,
    pub(crate) nav: MapNav,
    pub(crate) lens: Lens,
    pub(crate) anchor: Option<ReviewNode>,
    pub(crate) doc: Option<(DocId, DocRead)>,
    pub(crate) scope: Option<GraphScope>,
    pub(crate) path: MapPath,
    pub(crate) levels: Vec<MapLevel>,
}

impl std::fmt::Debug for MapSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapSession")
            .field("source", &self.source)
            .field("nav", &self.nav)
            .field("lens", &self.lens)
            .field("depth", &(self.levels.len().saturating_sub(1)))
            .finish_non_exhaustive()
    }
}

impl MapSession {
    /// Open a content map session at the anchor item's cell (or the first helpful cell).
    pub(crate) fn content(
        key: RelatedKey,
        snapshot: &MapSnapshot,
        index: Option<Arc<RelatedIndex>>,
        anchor: Option<ReviewNode>,
        doc: Option<(DocId, DocRead)>,
    ) -> Option<Self> {
        let map = snapshot.map_arc();
        let anchor_cell = anchor
            .and_then(|node| snapshot.cell_of_target(node))
            .filter(|cell| map.cell_member_count(*cell) > 0);
        let cell = anchor_cell.or_else(|| map.non_empty_cells().next())?;
        let targets: Arc<[ScopeNodeRef]> = Arc::from(snapshot.targets());
        Some(Self {
            source: MapSource::Content {
                key,
                generation: snapshot.generation(),
                index,
            },
            nav: MapNav::Overview { cell },
            lens: Lens::Mixed,
            anchor,
            doc,
            scope: Some(key.scope),
            path: MapPath::new(),
            levels: vec![MapLevel::Content { map, targets }],
        })
    }

    /// Open an experience map session at the first helpful cell.
    pub(crate) fn experience(snapshot: &crate::experience::ExperienceMapSnapshot) -> Option<Self> {
        let map = Arc::clone(&snapshot.state);
        let cell = map.non_empty_cells().next()?;
        Some(Self {
            source: MapSource::Experience {
                generation: snapshot.generation,
            },
            nav: MapNav::Overview { cell },
            lens: Lens::Mixed,
            anchor: None,
            doc: None,
            scope: None,
            path: MapPath::new(),
            levels: vec![MapLevel::Experience {
                map,
                generation: snapshot.generation,
            }],
        })
    }

    pub(crate) fn level(&self) -> Option<&MapLevel> {
        self.levels.last()
    }

    pub(crate) fn current_cell(&self) -> CellId {
        match self.nav {
            MapNav::Overview { cell } | MapNav::Members { cell, .. } => cell,
        }
    }

    pub(crate) fn in_members(&self) -> bool {
        matches!(self.nav, MapNav::Members { .. })
    }

    pub(crate) fn index(&self) -> Option<Arc<RelatedIndex>> {
        match &self.source {
            MapSource::Content { index, .. } => index.clone(),
            MapSource::Experience { .. } => None,
        }
    }

    /// Adopt a newer ready content generation; keep the anchored cell if still non-empty.
    pub(crate) fn refresh_content(&mut self, snapshot: &MapSnapshot) {
        let generation = snapshot.generation();
        if let MapSource::Content {
            generation: current,
            ..
        } = &mut self.source
        {
            if *current == generation {
                return;
            }
            *current = generation;
        }
        let map = snapshot.map_arc();
        let targets: Arc<[ScopeNodeRef]> = Arc::from(snapshot.targets());
        let next = MapLevel::Content {
            map: Arc::clone(&map),
            targets: Arc::clone(&targets),
        };
        let old_cell = self.current_cell();
        let cell = if next.is_non_empty(old_cell) {
            old_cell
        } else {
            nearest_non_empty(&next, old_cell).unwrap_or(old_cell)
        };
        self.levels = vec![MapLevel::Content { map, targets }];
        self.path.clear();
        self.nav = MapNav::Overview { cell };
    }

    /// Adopt a newer ready experience generation; keep the anchored cell when populated.
    pub(crate) fn refresh_experience(
        &mut self,
        snapshot: &crate::experience::ExperienceMapSnapshot,
    ) {
        let generation = snapshot.generation;
        if let MapSource::Experience {
            generation: current,
        } = &mut self.source
        {
            if *current == generation {
                return;
            }
            *current = generation;
        }
        let map = Arc::clone(&snapshot.state);
        let next = MapLevel::Experience {
            map: Arc::clone(&map),
            generation,
        };
        let old_cell = self.current_cell();
        let cell = if next.is_non_empty(old_cell) {
            old_cell
        } else {
            nearest_non_empty(&next, old_cell).unwrap_or(old_cell)
        };
        self.levels = vec![MapLevel::Experience { map, generation }];
        self.path.clear();
        self.nav = MapNav::Overview { cell };
    }

    /// Push a zoom sub-map anchored to `parent` and move to its first helpful cell.
    pub(crate) fn push_submap(&mut self, parent: CellId, level: MapLevel) -> bool {
        let Some(first) = level.non_empty_cells().into_iter().next() else {
            return false;
        };
        self.path.push(parent);
        self.levels.push(level);
        self.nav = MapNav::Overview { cell: first };
        true
    }

    /// Pop one zoom level; returns the parent cell when a level was popped.
    pub(crate) fn pop_level(&mut self) -> Option<CellId> {
        if self.levels.len() <= 1 {
            return None;
        }
        let parent = self.path.pop();
        self.levels.pop();
        if let Some(cell) =
            parent.filter(|cell| self.level().is_some_and(|level| level.is_non_empty(*cell)))
        {
            self.nav = MapNav::Overview { cell };
            Some(cell)
        } else {
            let first = self
                .level()
                .and_then(|level| level.non_empty_cells().into_iter().next())
                .unwrap_or_default();
            self.nav = MapNav::Overview { cell: first };
            Some(first)
        }
    }
}

fn nearest_non_empty(level: &MapLevel, from: CellId) -> Option<CellId> {
    let grid = level.grid();
    let (fr, fc) = grid.row_col(from);
    let mut best: Option<((u32, CellId), CellId)> = None;
    for cell in level.non_empty_cells() {
        let (r, c) = grid.row_col(cell);
        let dr = i32::from(r) - i32::from(fr);
        let dc = i32::from(c) - i32::from(fc);
        let dist = u32::try_from(dr * dr + dc * dc).unwrap_or(u32::MAX);
        let key = (dist, cell);
        match best {
            Some((current, _)) if current <= key => {}
            _ => best = Some((key, cell)),
        }
    }
    best.map(|(_, cell)| cell)
}

/// Live members of a content cell level, privacy-filtered and bounded.
pub(crate) fn content_cell_members(
    level: &MapLevel,
    cell: CellId,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> Vec<LiveMember> {
    let MapLevel::Content { map, targets } = level else {
        return Vec::new();
    };
    let mut members = Vec::new();
    for &item in map.cell_members(cell).iter().take(MAX_CELL_MEMBERS) {
        let Some(target) = usize::try_from(item)
            .ok()
            .and_then(|i| targets.get(i))
            .copied()
        else {
            continue;
        };
        if let Some(member) = live_member(target, dir, doc) {
            members.push(member);
        }
    }
    members
}

/// Localized content cell label for one lens.
pub(crate) fn content_cell_label(members: &[LiveMember], lens: Lens) -> String {
    if members.is_empty() {
        return String::new();
    }
    let count = u64::try_from(members.len()).unwrap_or(u64::MAX);
    let terms = top_terms(members.iter().map(|m| m.label.as_str()));
    let role = dominant_role(members);
    match lens {
        Lens::Topic if !terms.is_empty() => {
            let text = terms.join(", ");
            msg!(MapCellLabelTopic, terms = text.as_str(), n = count)
        }
        Lens::Kind => msg!(MapCellLabelKind, n = count, role = role.as_str()),
        Lens::Topic => msg!(MapCellLabelRole, n = count, role = role.as_str()),
        Lens::Mixed if terms.is_empty() => {
            msg!(MapCellLabelRole, n = count, role = role.as_str())
        }
        Lens::Mixed => {
            let text = terms.join(", ");
            msg!(
                MapCellLabel,
                terms = text.as_str(),
                n = count,
                role = role.as_str()
            )
        }
    }
}

/// Localized mode name from a raw `mode` feature row (0..=6; 6 is unknown).
pub(crate) fn mode_label(code: u8) -> String {
    match code {
        0 => msg!(MapModeFocus),
        1 => msg!(MapModeBrowse),
        2 => msg!(MapModeReview),
        3 => msg!(MapModeChooser),
        4 => msg!(MapModeMap),
        5 => msg!(MapModePrompt),
        _ => msg!(MapModeUnknown),
    }
    .to_owned()
}

/// Localized role name from a raw role feature row (0..=95).
pub(crate) fn role_label(code: u16) -> String {
    let role = SemRole::from_code(code).unwrap_or(SemRole::Generic);
    let entry = SemEntry {
        sem: Semantics {
            role,
            ..Semantics::default()
        },
        ..SemEntry::default()
    };
    role_word_of(&entry, false).map_or_else(|| t(M::WordObject).to_owned(), |id| t(id).to_owned())
}

/// Localized short label for a closed command id (catalog help text, no user text).
pub(crate) fn command_label(command: u16) -> String {
    let id = CmdId(u32::from(command));
    CoreCmd::from_id(id).map_or_else(
        || t(M::MapCommandUnknown).to_owned(),
        |cmd| cmd.spec().help_text().to_owned(),
    )
}

/// Command habits of one experience cell, in persisted order (count desc, command asc).
pub(crate) fn experience_cell_members(state: &ExperienceMapState, cell: CellId) -> Vec<(u16, u32)> {
    state.command_counts(cell).to_vec()
}

/// Localized experience cell label for one lens (mode/role/command names and count).
pub(crate) fn experience_cell_label(
    state: &ExperienceMapState,
    cell: CellId,
    lens: Lens,
) -> String {
    let count = u64::from(state.cell_total(cell));
    let mode = mode_label(state.dominant_mode(cell).unwrap_or(6));
    let role = role_label(state.dominant_role(cell).unwrap_or(95));
    let command = state.top_command(cell).map_or_else(
        || t(M::MapCommandUnknown).to_owned(),
        |(id, _)| command_label(id),
    );
    match lens {
        Lens::Topic => msg!(MapExperienceCellTopic, mode = mode.as_str(), n = count),
        Lens::Kind => msg!(MapExperienceCellKind, role = role.as_str(), n = count),
        Lens::Mixed => msg!(
            MapExperienceCellMixed,
            mode = mode.as_str(),
            role = role.as_str(),
            command = command.as_str(),
            n = count
        ),
    }
}

/// Localized description of one experience member (command habit).
pub(crate) fn experience_member_label(command: u16, count: u32) -> String {
    let name = command_label(command);
    msg!(
        MapExperienceMember,
        command = name.as_str(),
        n = u64::from(count)
    )
}

/// Build an explicit zoom sub-map from the live members of a content cell (ADR-0002 §8).
/// Returns `None` when the index is incompatible, too few vectors exist or the SOM falls back.
pub(crate) fn build_content_submap(
    level: &MapLevel,
    cell: CellId,
    index: &RelatedIndex,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> Option<MapLevel> {
    let MapLevel::Content { map, targets } = level else {
        return None;
    };
    let fuse_params = FuseParams::v1();
    let mut data: Vec<f32> = Vec::new();
    let mut kept: Vec<ScopeNodeRef> = Vec::new();
    for &item in map.cell_members(cell).iter().take(MAX_ZOOM_MEMBERS) {
        let Some(target) = usize::try_from(item)
            .ok()
            .and_then(|i| targets.get(i))
            .copied()
        else {
            continue;
        };
        if live_member(target, dir, doc).is_none() {
            continue;
        }
        let Some(node_index) = index.index_of(target.node) else {
            continue;
        };
        let Some(index_target) = index.target(node_index) else {
            continue;
        };
        if index_target.scope != target.scope {
            continue;
        }
        let Some(view) = usize::try_from(node_index)
            .ok()
            .and_then(|i| index.content_views().get(i))
            .and_then(Option::as_ref)
        else {
            continue;
        };
        let Some(fused) = fuse(view, &fuse_params) else {
            continue;
        };
        if fused.len() != COMMON_DIM {
            return None;
        }
        data.extend_from_slice(&fused);
        kept.push(target);
    }
    if kept.is_empty() {
        return None;
    }
    let vectors = Vectors::from_flat(COMMON_DIM, data).ok()?;
    let outcome =
        SomMap::build(&vectors, &MapParams::v1(), ArithmeticProfile::Runtime, None).ok()?;
    match outcome {
        BuildOutcome::Ready(sub) => Some(MapLevel::Content {
            map: Arc::new(*sub),
            targets: Arc::from(kept),
        }),
        BuildOutcome::Fallback(_) => None,
    }
}

/// Build the live member list of the current map cell.
pub(crate) fn map_cell_member_list(session: &MapSession, dir: &MirrorDirectory) -> Vec<MapMember> {
    let Some(level) = session.level() else {
        return Vec::new();
    };
    let cell = session.current_cell();
    match level {
        MapLevel::Content { .. } => content_cell_members(level, cell, dir, session.doc.as_ref())
            .into_iter()
            .map(|m| MapMember::Content {
                target: m.target,
                label: m.label,
            })
            .collect(),
        MapLevel::Experience { map, .. } => experience_cell_members(map, cell)
            .into_iter()
            .map(|(command, count)| MapMember::Experience {
                command,
                label: experience_member_label(command, count),
            })
            .collect(),
    }
}

/// Whether a cell of `level` has at least one live member (privacy-filtered for content).
pub(crate) fn cell_visible_at(
    level: &MapLevel,
    cell: CellId,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> bool {
    match level {
        MapLevel::Content { map, targets } => {
            for &item in map.cell_members(cell).iter().take(MAX_CELL_MEMBERS) {
                let Some(target) = usize::try_from(item)
                    .ok()
                    .and_then(|i| targets.get(i))
                    .copied()
                else {
                    continue;
                };
                if content_target_visible(target, dir, doc) {
                    return true;
                }
            }
            false
        }
        MapLevel::Experience { map, .. } => map.is_non_empty(cell),
    }
}

/// Preferred cell when it has a live member, else the first visible cell in row-major order.
pub(crate) fn find_visible_cell(
    level: &MapLevel,
    preferred: CellId,
    mirror: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> Option<CellId> {
    if cell_visible_at(level, preferred, mirror, doc) {
        return Some(preferred);
    }
    let grid = level.grid();
    for index in 0..grid.cell_count() {
        let Ok(cell) = u16::try_from(index).map(CellId) else {
            continue;
        };
        if cell_visible_at(level, cell, mirror, doc) {
            return Some(cell);
        }
    }
    None
}

/// Step one level, skipping empty cells and cells without live members; returns the new cell
/// and how many live-invisible cells were skipped.
pub(crate) fn step_visible(
    level: &MapLevel,
    from: CellId,
    dir: MapDir,
    mirror: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> Option<(CellId, usize)> {
    let mut cursor = from;
    let mut skipped = 0usize;
    for _ in 0..level.grid().cell_count() {
        let next = level.step(cursor, dir)?;
        if cell_visible_at(level, next, mirror, doc) {
            return Some((next, skipped));
        }
        skipped = skipped.saturating_add(1);
        cursor = next;
    }
    None
}

fn content_target_visible(
    target: ScopeNodeRef,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> bool {
    match target.node {
        ReviewNode::Doc { doc: doc_id, node } => {
            let Some((source_doc, read)) = doc else {
                return false;
            };
            if *source_doc != doc_id {
                return false;
            }
            read.with(|d| {
                let Some(view) = d.node(node) else {
                    return false;
                };
                !speakable::secret(d, node) && !speakable::node_is_secret(&view)
            })
        }
        ReviewNode::Node(k) => match dir.view(k) {
            Lookup::Hit(v) => !is_secret(&entry_of(&v.snap), &v.snap),
            Lookup::Miss | Lookup::Gone => false,
        },
        ReviewNode::Desktop => false,
    }
}
