// SPDX-License-Identifier: GPL-3.0-or-later
//! Experience-map context SOM and `gorca.exp.v2` map section (ADR-0039 §4.5, §5).
//!
//! A deterministic SOM over 24-dimensional text-free context vectors built from the replay
//! feature rows, with per-cell mode, exact-role and top-command histograms. The codebook and
//! counts are persisted in a length-prefixed v2 checkpoint section (codebook + counts only, no
//! text, raw events or vectors); the map never predicts or speaks automatically.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use gorca_map::{
    ArithmeticProfile, BuildOutcome, CellId, MapDir, MapFallback, MapGrid, MapParams, SomMap,
    Vectors,
};
use smallvec::SmallVec;

use crate::codec::{Reader, Writer};
use crate::error::ExpError;
use crate::features::{FEATURE_FIELDS, FeatureIndices};
use crate::train::ReplayEntry;

/// Map section format version inside `gorca.exp.v2`.
pub const EXP_MAP_VERSION: u16 = 1;
/// Context-vector dimension (16..=32 per ADR-0039 §4.5).
pub const EXP_MAP_DIM: usize = 24;
/// Mode feature buckets (6 known modes + unknown).
pub const EXP_MAP_MODES: usize = 7;
/// Exact semantic-role rows (0..=93 + reserved/overflow).
pub const EXP_MAP_ROLES: usize = 96;
/// Top command entries kept per cell.
pub const EXP_MAP_MAX_COMMANDS: usize = 8;
/// Maximum context vectors used for one build (latest window).
pub const EXP_MAP_MAX_ITEMS: usize = 1024;
/// Hard bound on one encoded map section (ADR-0039 §5.2: codebook + counts < 64 KiB).
pub const EXP_MAP_MAX_BYTES: usize = 64 * 1024;
/// Hard bound on prototype magnitudes.
pub const EXP_MAP_PARAM_ABS_MAX: f32 = 1_000_000.0;

/// Section magic inside the length-prefixed v2 map section.
pub const EXP_MAP_MAGIC: [u8; 4] = *b"EMAP";

/// One text-free experience-map sample: context feature rows plus the chosen command id.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ExperienceMapSample {
    /// The ten frozen feature row indices.
    pub feats: FeatureIndices,
    /// Chosen core command id (numeric discriminant).
    pub command: u16,
}

impl ExperienceMapSample {
    /// Build from one RAM replay entry (target command resolved through the closed slots).
    #[must_use]
    pub fn from_replay(entry: &ReplayEntry) -> Self {
        Self {
            feats: entry.feats,
            command: entry.target_command(),
        }
    }
}

/// Outcome of one context-SOM build.
#[derive(Clone, Debug)]
pub enum ExperienceMapBuild {
    /// A useful map with codebook and counts.
    Ready(Box<ExperienceMapState>),
    /// Explicit structural/list fallback (empty, small-data, degenerate or few cells).
    Fallback(MapFallback),
}

/// Deterministic 24-dimensional context vector of one feature-index row set.
///
/// Layout: mode one-hot `[0..7)`, exact role class `[7..15)` (`role / 12`), depth class
/// `[15..19)` (`depth >> 1`), previous-command class `[19..22)` (`slot / 16`), previous-outcome
/// class `[22..24)` (`outcome / 4`); each field has a fixed weight and the vector is L2-normalised.
/// It is a pure integer-to-f32 map with no text, timestamps or node ids.
#[must_use]
pub fn context_vector(feats: FeatureIndices) -> [f32; EXP_MAP_DIM] {
    let mut v = [0.0_f32; EXP_MAP_DIM];
    let mode = usize::from(feats[0].min(6));
    v[mode] = 1.0;
    let role = usize::from(feats[1].min(95));
    v[7 + role / 12] = 0.75;
    let depth = usize::from(feats[2].min(7) >> 1);
    v[15 + depth] = 0.5;
    let prev_cmd = usize::from(feats[3].min(47) / 16);
    v[19 + prev_cmd] = 0.5;
    let prev_outcome = usize::from(feats[4].min(7) / 4);
    v[22 + prev_outcome] = 0.5;
    let norm = v.iter().fold(0.0_f32, |acc, x| acc + x * x).sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

fn samples_valid(samples: &[ExperienceMapSample]) -> Result<(), ExpError> {
    for sample in samples {
        for (field, &row) in sample.feats.iter().enumerate().take(FEATURE_FIELDS) {
            let rows = crate::features::FIELD_ROWS[field];
            if usize::from(row) >= rows {
                return Err(ExpError::MapInvalid("feature row out of range"));
            }
        }
    }
    Ok(())
}

/// Build a deterministic experience map from text-free samples using `gorca-map`.
///
/// Only the latest [`EXP_MAP_MAX_ITEMS`] samples are used. Below the SOM minimum, or on a
/// degenerate vector set, the outcome is an explicit [`ExperienceMapBuild::Fallback`].
///
/// # Errors
/// Returns [`ExpError::MapInvalid`] for invalid feature rows or a map-engine failure.
pub fn build_experience_map(
    samples: &[ExperienceMapSample],
    profile: ArithmeticProfile,
    cancel: Option<&AtomicBool>,
) -> Result<ExperienceMapBuild, ExpError> {
    samples_valid(samples)?;
    let start = samples.len().saturating_sub(EXP_MAP_MAX_ITEMS);
    let used = &samples[start..];
    let mut data = Vec::with_capacity(used.len().saturating_mul(EXP_MAP_DIM));
    for sample in used {
        data.extend_from_slice(&context_vector(sample.feats));
    }
    let vectors = Vectors::from_flat(EXP_MAP_DIM, data)
        .map_err(|_| ExpError::MapInvalid("context vectors invalid"))?;
    let outcome = SomMap::build(&vectors, &MapParams::v1(), profile, cancel)
        .map_err(|_| ExpError::MapInvalid("context SOM build failed"))?;
    match outcome {
        BuildOutcome::Fallback(reason) => Ok(ExperienceMapBuild::Fallback(reason)),
        BuildOutcome::Ready(map) => {
            let state = state_from_map(&map, used)?;
            Ok(ExperienceMapBuild::Ready(Box::new(state)))
        }
    }
}

fn state_from_map(
    map: &SomMap,
    samples: &[ExperienceMapSample],
) -> Result<ExperienceMapState, ExpError> {
    let grid = map.grid();
    let cells = grid.cell_count();
    if samples.len() != map.item_count() {
        return Err(ExpError::MapInvalid("map item count mismatch"));
    }
    let mut prototypes = Vec::with_capacity(cells * EXP_MAP_DIM);
    for index in 0..cells {
        let cell = CellId(u16::try_from(index).map_err(|_| ExpError::MapInvalid("cell id"))?);
        let proto = map
            .prototype(cell)
            .ok_or(ExpError::MapInvalid("missing prototype"))?;
        prototypes.extend_from_slice(proto);
    }
    let mut mode_counts = vec![0_u32; cells * EXP_MAP_MODES];
    let mut role_counts = vec![0_u32; cells * EXP_MAP_ROLES];
    let mut full_commands: Vec<BTreeMap<u16, u32>> = vec![BTreeMap::new(); cells];
    for (item, sample) in samples.iter().enumerate() {
        let cell = map
            .cell_of(item)
            .ok_or(ExpError::MapInvalid("missing assignment"))?
            .index();
        if cell >= cells {
            return Err(ExpError::MapInvalid("assignment out of range"));
        }
        let mode = usize::from(sample.feats[0].min(6));
        let role = usize::from(sample.feats[1].min(95));
        mode_counts[cell * EXP_MAP_MODES + mode] =
            mode_counts[cell * EXP_MAP_MODES + mode].saturating_add(1);
        role_counts[cell * EXP_MAP_ROLES + role] =
            role_counts[cell * EXP_MAP_ROLES + role].saturating_add(1);
        if sample.command != 0 {
            let entry = full_commands[cell].entry(sample.command).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }
    let command_counts = full_commands
        .into_iter()
        .map(|counts| top_commands(&counts))
        .collect();
    let state = ExperienceMapState {
        version: EXP_MAP_VERSION,
        grid,
        prototypes,
        mode_counts,
        role_counts,
        command_counts,
        total_items: u32::try_from(samples.len())
            .map_err(|_| ExpError::MapInvalid("item count"))?,
    };
    state.validate()?;
    Ok(state)
}

fn top_commands(counts: &BTreeMap<u16, u32>) -> SmallVec<[(u16, u32); EXP_MAP_MAX_COMMANDS]> {
    let mut ranked: Vec<(u16, u32)> = counts.iter().map(|(&cmd, &n)| (cmd, n)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(EXP_MAP_MAX_COMMANDS);
    ranked.into_iter().collect()
}

/// Persisted experience-map codebook and per-cell counts (no text, raw events or vectors).
#[derive(Clone, Debug, PartialEq)]
pub struct ExperienceMapState {
    version: u16,
    grid: MapGrid,
    prototypes: Vec<f32>,
    mode_counts: Vec<u32>,
    role_counts: Vec<u32>,
    command_counts: Vec<SmallVec<[(u16, u32); EXP_MAP_MAX_COMMANDS]>>,
    total_items: u32,
}

impl ExperienceMapState {
    /// Format version.
    #[must_use]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Grid shape.
    #[must_use]
    pub const fn grid(&self) -> MapGrid {
        self.grid
    }

    /// Total cells.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.grid.cell_count()
    }

    /// Total samples folded into the map.
    #[must_use]
    pub const fn total_items(&self) -> u32 {
        self.total_items
    }

    /// Prototype vector of one cell.
    #[must_use]
    pub fn prototype(&self, cell: CellId) -> Option<&[f32]> {
        let index = cell.index();
        if index >= self.cell_count() {
            return None;
        }
        self.prototypes
            .get(index * EXP_MAP_DIM..(index + 1) * EXP_MAP_DIM)
    }

    /// Samples assigned to one cell.
    #[must_use]
    pub fn cell_total(&self, cell: CellId) -> u32 {
        let index = cell.index();
        let base = index.saturating_mul(EXP_MAP_MODES);
        self.mode_counts
            .get(base..base + EXP_MAP_MODES)
            .map_or(0, |row| row.iter().copied().sum())
    }

    /// Whether a cell holds at least one sample.
    #[must_use]
    pub fn is_non_empty(&self, cell: CellId) -> bool {
        cell.index() < self.cell_count() && self.cell_total(cell) > 0
    }

    /// Non-empty cells in row-major order.
    pub fn non_empty_cells(&self) -> impl Iterator<Item = CellId> + '_ {
        (0..self.cell_count()).filter_map(move |index| {
            let cell = CellId(u16::try_from(index).ok()?);
            self.is_non_empty(cell).then_some(cell)
        })
    }

    /// Dominant mode code of one cell (also the index of the mode bucket).
    #[must_use]
    pub fn dominant_mode(&self, cell: CellId) -> Option<u8> {
        let base = cell.index().checked_mul(EXP_MAP_MODES)?;
        let row = self.mode_counts.get(base..base + EXP_MAP_MODES)?;
        argmax(row).map(|(index, _)| u8::try_from(index).unwrap_or(6))
    }

    /// Dominant exact role row of one cell.
    #[must_use]
    pub fn dominant_role(&self, cell: CellId) -> Option<u16> {
        let base = cell.index().checked_mul(EXP_MAP_ROLES)?;
        let row = self.role_counts.get(base..base + EXP_MAP_ROLES)?;
        argmax(row).map(|(index, _)| u16::try_from(index).unwrap_or(95))
    }

    /// Top command entries of one cell (count descending, command id ascending).
    #[must_use]
    pub fn command_counts(&self, cell: CellId) -> &[(u16, u32)] {
        self.command_counts
            .get(cell.index())
            .map_or(&[], SmallVec::as_slice)
    }

    /// Top command and count of one cell.
    #[must_use]
    pub fn top_command(&self, cell: CellId) -> Option<(u16, u32)> {
        self.command_counts(cell).first().copied()
    }

    /// Skip empty cells in one direction (nearest non-empty cell or `None` at the edge).
    #[must_use]
    pub fn step(&self, from: CellId, dir: MapDir) -> Option<CellId> {
        let (mut row, mut col) = self.grid.row_col(from);
        let rows = self.grid.rows();
        let cols = self.grid.cols();
        loop {
            let next = match dir {
                MapDir::Left => col.checked_sub(1).map(|c| (row, c)),
                MapDir::Right => (col + 1 < cols).then_some((row, col + 1)),
                MapDir::Up => row.checked_sub(1).map(|r| (r, col)),
                MapDir::Down => (row + 1 < rows).then_some((row + 1, col)),
            };
            let (nr, nc) = next?;
            row = nr;
            col = nc;
            let cell = self.grid.cell(row, col)?;
            if self.is_non_empty(cell) {
                return Some(cell);
            }
        }
    }

    /// Nearest non-empty cell to a context vector (tie by cell index ascending).
    #[must_use]
    pub fn nearest_cell(&self, vector: &[f32; EXP_MAP_DIM]) -> Option<CellId> {
        let mut best: Option<(CellId, f32)> = None;
        for cell in self.non_empty_cells() {
            let Some(proto) = self.prototype(cell) else {
                continue;
            };
            let mut d = 0.0_f32;
            for (a, b) in vector.iter().zip(proto) {
                let diff = a - b;
                d += diff * diff;
            }
            match best {
                Some((_, bd)) if d >= bd => {}
                _ => best = Some((cell, d)),
            }
        }
        best.map(|(cell, _)| cell)
    }

    /// Validate dimensions, bounds, finiteness, ordering and count consistency.
    ///
    /// # Errors
    /// Returns [`ExpError::MapInvalid`] or [`ExpError::NonFinite`] on any invariant violation.
    pub fn validate(&self) -> Result<(), ExpError> {
        if self.version != EXP_MAP_VERSION {
            return Err(ExpError::UnsupportedVersion(self.version));
        }
        let cells = self.grid.cell_count();
        if cells == 0 || cells > gorca_map::MAX_SIDE * gorca_map::MAX_SIDE {
            return Err(ExpError::MapInvalid("grid cell count"));
        }
        if self.prototypes.len() != cells * EXP_MAP_DIM
            || self.mode_counts.len() != cells * EXP_MAP_MODES
            || self.role_counts.len() != cells * EXP_MAP_ROLES
            || self.command_counts.len() != cells
        {
            return Err(ExpError::MapInvalid("section length mismatch"));
        }
        for &v in &self.prototypes {
            if !v.is_finite() {
                return Err(ExpError::NonFinite);
            }
            if v.abs() > EXP_MAP_PARAM_ABS_MAX {
                return Err(ExpError::MapInvalid("prototype bound"));
            }
        }
        let mut mode_total = 0_u64;
        for chunk in self.mode_counts.as_chunks::<EXP_MAP_MODES>().0 {
            mode_total += chunk.iter().map(|&n| u64::from(n)).sum::<u64>();
        }
        let mut role_total = 0_u64;
        for chunk in self.role_counts.as_chunks::<EXP_MAP_ROLES>().0 {
            role_total += chunk.iter().map(|&n| u64::from(n)).sum::<u64>();
        }
        let total = u64::from(self.total_items);
        if total == 0 || mode_total != total || role_total != total {
            return Err(ExpError::MapInvalid("count totals disagree"));
        }
        for row in &self.command_counts {
            if row.len() > EXP_MAP_MAX_COMMANDS {
                return Err(ExpError::MapInvalid("too many commands per cell"));
            }
            let mut prev: Option<(u32, u16)> = None;
            for &(cmd, count) in row {
                if count == 0 || cmd == 0 {
                    return Err(ExpError::MapInvalid("command entry invalid"));
                }
                if let Some((pc, pid)) = prev
                    && (count > pc || (count == pc && cmd <= pid))
                {
                    return Err(ExpError::MapInvalid("command order"));
                }
                prev = Some((count, cmd));
            }
        }
        Ok(())
    }

    /// Encode the length-prefixed section payload (magic, metadata, codebook, counts).
    ///
    /// # Errors
    /// Returns [`ExpError::MapInvalid`] on invalid state and [`ExpError::TooLarge`] past the cap.
    pub fn encode_section(&self) -> Result<Vec<u8>, ExpError> {
        self.validate()?;
        let mut w = Writer::new();
        w.0.extend_from_slice(&EXP_MAP_MAGIC);
        w.u16(self.version);
        w.0.push(self.grid.rows());
        w.0.push(self.grid.cols());
        w.0.push(u8::try_from(EXP_MAP_DIM).map_err(|_| ExpError::MapInvalid("dim"))?);
        w.0.push(0);
        w.u32(self.total_items);
        for &v in &self.prototypes {
            w.f32(v);
        }
        for &v in &self.mode_counts {
            w.u32(v);
        }
        for &v in &self.role_counts {
            w.u32(v);
        }
        for row in &self.command_counts {
            w.u16(u16::try_from(row.len()).map_err(|_| ExpError::MapInvalid("command len"))?);
            for &(cmd, count) in row {
                w.u16(cmd);
                w.u32(count);
            }
        }
        if w.0.len() > EXP_MAP_MAX_BYTES {
            return Err(ExpError::TooLarge(w.0.len()));
        }
        Ok(w.0)
    }

    /// Decode and validate a map section payload (without the outer length prefix).
    ///
    /// # Errors
    /// Returns a typed error for truncation, magic/version/dimension/bound failures or trailing
    /// bytes.
    pub fn decode_section(bytes: &[u8]) -> Result<Self, ExpError> {
        if bytes.len() > EXP_MAP_MAX_BYTES {
            return Err(ExpError::TooLarge(bytes.len()));
        }
        let mut r = Reader::new(bytes);
        let magic = r.take(4)?;
        if magic != EXP_MAP_MAGIC {
            return Err(ExpError::BadMagic);
        }
        let version = r.u16()?;
        if version != EXP_MAP_VERSION {
            return Err(ExpError::UnsupportedVersion(version));
        }
        let rows = r.take(1)?[0];
        let cols = r.take(1)?[0];
        let dim = r.take(1)?[0];
        let reserved = r.take(1)?[0];
        if reserved != 0 || usize::from(dim) != EXP_MAP_DIM {
            return Err(ExpError::MapInvalid("section header"));
        }
        let grid = MapGrid::new(rows, cols).map_err(|_| ExpError::MapInvalid("grid"))?;
        let cells = grid.cell_count();
        let total_items = r.u32()?;
        let mut prototypes = Vec::with_capacity(cells * EXP_MAP_DIM);
        for _ in 0..cells * EXP_MAP_DIM {
            prototypes.push(r.f32()?);
        }
        let mut mode_counts = Vec::with_capacity(cells * EXP_MAP_MODES);
        for _ in 0..cells * EXP_MAP_MODES {
            mode_counts.push(r.u32()?);
        }
        let mut role_counts = Vec::with_capacity(cells * EXP_MAP_ROLES);
        for _ in 0..cells * EXP_MAP_ROLES {
            role_counts.push(r.u32()?);
        }
        let mut command_counts = Vec::with_capacity(cells);
        for _ in 0..cells {
            let n = usize::from(r.u16()?);
            if n > EXP_MAP_MAX_COMMANDS {
                return Err(ExpError::MapInvalid("too many commands per cell"));
            }
            let mut row = SmallVec::new();
            for _ in 0..n {
                row.push((r.u16()?, r.u32()?));
            }
            command_counts.push(row);
        }
        if r.remaining() != 0 {
            return Err(ExpError::TrailingBytes);
        }
        let state = Self {
            version,
            grid,
            prototypes,
            mode_counts,
            role_counts,
            command_counts,
            total_items,
        };
        state.validate()?;
        Ok(state)
    }

    /// Encode the full checkpoint section: outer `u32` length prefix plus payload.
    ///
    /// # Errors
    /// Same as [`Self::encode_section`].
    pub fn encode_checkpoint_section(&self) -> Result<Vec<u8>, ExpError> {
        let payload = self.encode_section()?;
        let len = u32::try_from(payload.len()).map_err(|_| ExpError::TooLarge(payload.len()))?;
        let mut out = Vec::with_capacity(payload.len() + 4);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }
}

fn argmax(row: &[u32]) -> Option<(usize, u32)> {
    let mut best: Option<(usize, u32)> = None;
    for (index, &count) in row.iter().enumerate() {
        if count == 0 {
            continue;
        }
        match best {
            Some((_, bc)) if count <= bc => {}
            _ => best = Some((index, count)),
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(mode: u8, role: u16, command: u16, outcome: Option<u8>) -> ExperienceMapSample {
        ExperienceMapSample {
            feats: crate::features::feature_indices(
                mode,
                role,
                4,
                Some(command),
                outcome,
                1,
                0,
                0,
                0,
                0,
            ),
            command,
        }
    }

    #[test]
    fn context_vectors_are_normalised_and_deterministic() {
        let a = context_vector(sample(1, 31, 117, Some(0)).feats);
        let b = context_vector(sample(1, 31, 117, Some(0)).feats);
        assert_eq!(a, b);
        let norm = a.iter().fold(0.0_f32, |acc, x| acc + x * x).sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "norm {norm}");
        assert_eq!(a[1], a[1].max(0.0));
        assert!(a[1] > 0.0);
        let c = context_vector(sample(2, 8, 55, Some(0)).feats);
        assert_ne!(a, c);
    }

    #[test]
    fn small_data_falls_back_and_useful_data_builds_deterministically() {
        let few = vec![sample(1, 31, 117, Some(0)); 4];
        assert!(matches!(
            build_experience_map(&few, ArithmeticProfile::Canonical, None).unwrap(),
            ExperienceMapBuild::Fallback(MapFallback::SmallData { .. })
        ));
        let mut samples = Vec::new();
        for i in 0..48_u16 {
            let mode = u8::try_from(i % 4).unwrap();
            let role = (i % 20) * 4 + 4;
            let cmd = crate::features::command_of_slot((i % 16 + 1).try_into().unwrap());
            samples.push(sample(mode, role, cmd, Some(u8::try_from(i % 7).unwrap())));
        }
        let a = match build_experience_map(&samples, ArithmeticProfile::Canonical, None).unwrap() {
            ExperienceMapBuild::Ready(state) => state,
            other @ ExperienceMapBuild::Fallback(_) => panic!("expected ready, got {other:?}"),
        };
        let b = match build_experience_map(&samples, ArithmeticProfile::Canonical, None).unwrap() {
            ExperienceMapBuild::Ready(state) => state,
            other @ ExperienceMapBuild::Fallback(_) => panic!("expected ready, got {other:?}"),
        };
        assert_eq!(a, b);
        assert!(a.validate().is_ok());
        assert_eq!(a.total_items(), 48);
        assert!(a.non_empty_cells().count() >= 2);
        let cell = a.non_empty_cells().next().unwrap();
        assert!(a.dominant_mode(cell).is_some());
        assert!(a.dominant_role(cell).is_some());
        assert!(a.top_command(cell).is_some());
    }

    #[test]
    fn section_roundtrip_and_corruption_fail_closed() {
        let mut samples = Vec::new();
        for i in 0..64_u16 {
            samples.push(sample(
                u8::try_from(i % 4).unwrap(),
                (i % 30) * 3,
                crate::features::command_of_slot((i % 16 + 1).try_into().unwrap()),
                Some(u8::try_from(i % 7).unwrap()),
            ));
        }
        let state =
            match build_experience_map(&samples, ArithmeticProfile::Canonical, None).unwrap() {
                ExperienceMapBuild::Ready(state) => state,
                other @ ExperienceMapBuild::Fallback(_) => panic!("expected ready, got {other:?}"),
            };
        let payload = state.encode_section().unwrap();
        assert!(payload.len() < EXP_MAP_MAX_BYTES);
        assert_eq!(
            ExperienceMapState::decode_section(&payload).unwrap(),
            *state
        );

        let mut bad_magic = payload.clone();
        bad_magic[0] ^= 0xff;
        assert!(matches!(
            ExperienceMapState::decode_section(&bad_magic),
            Err(ExpError::BadMagic)
        ));
        assert!(matches!(
            ExperienceMapState::decode_section(&payload[..payload.len() - 1]),
            Err(ExpError::Truncated)
        ));
        let mut trailing = payload.clone();
        trailing.push(0);
        assert!(matches!(
            ExperienceMapState::decode_section(&trailing),
            Err(ExpError::TrailingBytes)
        ));
        let mut nan = payload.clone();
        let proto_at = 4 + 2 + 4 + 4;
        nan[proto_at..proto_at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(matches!(
            ExperienceMapState::decode_section(&nan),
            Err(ExpError::NonFinite)
        ));
    }
}
