// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic batch SOM (PCA initialisation, geometric annealing) and the immutable map
//! surface (cells, members, metrics, O(1) queries; ADR-0039 §5.1, ADR-0002 §8).

use std::sync::atomic::{AtomicBool, Ordering};

use gorca_cpu::{elem, matrix, vector};

use crate::error::MapError;
use crate::types::{
    ArithmeticProfile, BuildOutcome, CellExplanation, CellId, MAP_VERSION, MapDir, MapFallback,
    MapGrid, MapMetrics, MapParams, PARAMS_VERSION,
};
use crate::vectors::Vectors;

const EPS: f64 = 1e-12;
const DEGENERATE_VARIANCE: f64 = 1e-10;

/// Immutable trained map for one scope generation. Contains no text, labels, keys or item
/// vectors: only prototypes, sufficient statistics, assignments and cell member indices.
#[derive(Clone, Debug)]
pub struct SomMap {
    grid: MapGrid,
    dim: usize,
    prototypes: Vec<f32>,
    /// Sufficient statistics `S_j = sum_{b(i)=j} x_i` in f64 for anchored updates.
    stats: Vec<f64>,
    /// Sufficient counts `n_j = |{i: b(i)=j}|` in f64 for anchored updates.
    stat_counts: Vec<f64>,
    assignments: Vec<u16>,
    offsets: Vec<u32>,
    members: Vec<u32>,
    cell_buckets: Vec<u8>,
    metrics: MapMetrics,
}

impl SomMap {
    /// Build a deterministic map from item vectors.
    ///
    /// # Errors
    /// [`MapError::InvalidDim`], [`MapError::TooManyItems`], [`MapError::NonFinite`],
    /// [`MapError::Cancelled`] or [`MapError::OverBudget`].
    pub fn build(
        vectors: &Vectors,
        params: &MapParams,
        profile: ArithmeticProfile,
        cancel: Option<&AtomicBool>,
    ) -> Result<BuildOutcome, MapError> {
        vectors.validate()?;
        params.validate()?;
        check_cancel(cancel)?;
        let n = vectors.len();
        if n == 0 {
            return Ok(BuildOutcome::Fallback(MapFallback::Empty));
        }
        if n < params.min_items {
            return Ok(BuildOutcome::Fallback(MapFallback::SmallData {
                items: n,
                minimum: params.min_items,
            }));
        }
        let dim = vectors.dim();
        let grid = MapGrid::square_for_items(n);
        let cells = grid.cell_count();
        let runtime = profile == ArithmeticProfile::Runtime;
        let (mean, variance) = mean_and_variance(vectors, cancel)?;
        let total_variance = variance.iter().sum::<f64>();
        if total_variance <= DEGENERATE_VARIANCE {
            return Ok(BuildOutcome::Fallback(MapFallback::Degenerate));
        }
        let centered = if runtime {
            Some(center_vectors(vectors, &mean, cancel)?)
        } else {
            None
        };
        let item_norms = if runtime {
            Some(compute_item_norms(vectors))
        } else {
            None
        };
        let (axis1, axis2, var1, axis1_f32, axis2_f32) = if let Some(centered) = centered.as_deref()
        {
            let Some((a1, a2, v1)) =
                principal_axes_runtime(centered, n, dim, &variance, params, cancel)?
            else {
                return Ok(BuildOutcome::Fallback(MapFallback::Degenerate));
            };
            let a1f = f64_to_f32(&a1);
            let a2f = f64_to_f32(&a2);
            (a1, a2, v1, a1f, a2f)
        } else {
            let Some((a1, a2, v1)) = principal_axes(vectors, &mean, &variance, params, cancel)?
            else {
                return Ok(BuildOutcome::Fallback(MapFallback::Degenerate));
            };
            (a1, a2, v1, Vec::new(), Vec::new())
        };
        check_cancel(cancel)?;
        let projections = if let Some(centered) = centered.as_deref() {
            projections_2d_runtime(centered, n, dim, &axis1_f32, &axis2_f32, cancel)?
        } else {
            projections_2d(vectors, &mean, &axis1, &axis2, cancel)?
        };
        let (min1, max1, min2, max2) = projection_ranges(&projections);
        if max1 - min1 <= DEGENERATE_VARIANCE || max2 - min2 <= DEGENERATE_VARIANCE {
            return Ok(BuildOutcome::Fallback(MapFallback::Degenerate));
        }
        let _ = var1;
        let mut prototypes =
            init_prototypes(grid, dim, &mean, &axis1, &axis2, min1, max1, min2, max2);
        let mut assignments: Vec<u16> = vec![0; n];
        let mut sum_by_cell = vec![0.0f64; cells * dim];
        let mut count_by_cell = vec![0.0f64; cells];
        let mut sum32 = vec![0.0f32; cells * dim];
        let mut counts32 = vec![0.0f32; cells];
        let mut kernel = vec![0.0f64; cells * cells];
        let mut kernel32 = vec![0.0f32; cells * cells];
        let side = f32::from(grid.rows());
        let sigma0 = params
            .initial_sigma
            .unwrap_or(side / 2.0)
            .max(params.final_sigma);
        for iter in 0..params.iterations {
            check_cancel(cancel)?;
            let sigma = if params.iterations <= 1 {
                params.final_sigma
            } else {
                let t = f64::from(iter) / f64::from(params.iterations - 1);
                let ratio = f64::from(params.final_sigma) / f64::from(sigma0);
                (f64::from(sigma0) * ratio.powf(t)) as f32
            };
            bmu_all(
                vectors,
                &prototypes,
                grid,
                dim,
                profile,
                &mut assignments,
                cancel,
                item_norms.as_deref(),
            )?;
            if runtime {
                sum32.fill(0.0);
                counts32.fill(0.0);
                for (item, &cell) in assignments.iter().enumerate() {
                    if item % 64 == 0 {
                        check_cancel(cancel)?;
                    }
                    let cell_index = usize::from(cell);
                    let Some(row) = vectors.row(item) else {
                        continue;
                    };
                    vector::axpy(
                        &mut sum32[cell_index * dim..(cell_index + 1) * dim],
                        1.0,
                        row,
                    );
                    counts32[cell_index] += 1.0;
                }
                fill_kernel_f32(grid, sigma, &mut kernel32);
                let mut next = vec![0.0f32; cells * dim];
                for j in 0..cells {
                    if j % 8 == 0 {
                        check_cancel(cancel)?;
                    }
                    let row_off = j * cells;
                    let mut denom = 0.0f32;
                    for b in 0..cells {
                        if counts32[b] > 0.0 {
                            denom += kernel32[row_off + b] * counts32[b];
                        }
                    }
                    if denom <= EPS as f32 {
                        next[j * dim..(j + 1) * dim]
                            .copy_from_slice(&prototypes[j * dim..(j + 1) * dim]);
                        continue;
                    }
                    let row_dst = &mut next[j * dim..(j + 1) * dim];
                    for b in 0..cells {
                        if counts32[b] <= 0.0 {
                            continue;
                        }
                        let weight = kernel32[row_off + b] / denom;
                        let src = &sum32[b * dim..(b + 1) * dim];
                        vector::axpy(row_dst, weight, src);
                    }
                }
                prototypes = next;
                continue;
            }
            sum_by_cell.fill(0.0);
            count_by_cell.fill(0.0);
            for (item, &cell) in assignments.iter().enumerate() {
                if item % 64 == 0 {
                    check_cancel(cancel)?;
                }
                let base = usize::from(cell) * dim;
                if let Some(row) = vectors.row(item) {
                    for (d, &value) in row.iter().enumerate() {
                        sum_by_cell[base + d] += f64::from(value);
                    }
                    count_by_cell[usize::from(cell)] += 1.0;
                }
            }
            fill_kernel(grid, sigma, &mut kernel);
            let mut next = vec![0.0f32; cells * dim];
            for j in 0..cells {
                if j % 8 == 0 {
                    check_cancel(cancel)?;
                }
                let row_off = j * cells;
                let mut denom = 0.0f64;
                for b in 0..cells {
                    if count_by_cell[b] == 0.0 {
                        continue;
                    }
                    denom += kernel[row_off + b] * count_by_cell[b];
                }
                if denom <= EPS {
                    next[j * dim..(j + 1) * dim]
                        .copy_from_slice(&prototypes[j * dim..(j + 1) * dim]);
                    continue;
                }
                for d in 0..dim {
                    let mut sum = 0.0f64;
                    for b in 0..cells {
                        let count = count_by_cell[b];
                        if count == 0.0 {
                            continue;
                        }
                        sum += kernel[row_off + b] * sum_by_cell[b * dim + d];
                    }
                    next[j * dim + d] = (sum / denom) as f32;
                }
            }
            prototypes = next;
        }
        check_cancel(cancel)?;
        bmu_all(
            vectors,
            &prototypes,
            grid,
            dim,
            profile,
            &mut assignments,
            cancel,
            item_norms.as_deref(),
        )?;
        build_from_assignments(
            grid,
            dim,
            prototypes,
            assignments,
            vectors,
            profile,
            params,
            cancel,
        )
    }

    /// Grid shape.
    #[must_use]
    pub const fn grid(&self) -> MapGrid {
        self.grid
    }

    /// Vector dimension.
    #[must_use]
    pub const fn dim(&self) -> usize {
        self.dim
    }

    /// Number of mapped items.
    #[must_use]
    pub fn item_count(&self) -> usize {
        self.assignments.len()
    }

    /// Number of cells (`K`).
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.grid.cell_count()
    }

    /// Parameter version of this map.
    #[must_use]
    pub const fn params_version(&self) -> &'static str {
        PARAMS_VERSION
    }

    /// Contract version of this map.
    #[must_use]
    pub const fn version(&self) -> &'static str {
        MAP_VERSION
    }

    /// Quality and stability metrics of this map.
    #[must_use]
    pub const fn metrics(&self) -> MapMetrics {
        self.metrics
    }

    /// Assigned cell of one item.
    #[must_use]
    pub fn cell_of(&self, item: usize) -> Option<CellId> {
        self.assignments.get(item).copied().map(CellId)
    }

    /// Prototype vector of a cell.
    #[must_use]
    pub fn prototype(&self, cell: CellId) -> Option<&[f32]> {
        let index = cell.index();
        if index >= self.cell_count() {
            return None;
        }
        self.prototypes
            .get(index * self.dim..(index + 1) * self.dim)
    }

    /// Number of items assigned to a cell.
    #[must_use]
    pub fn cell_member_count(&self, cell: CellId) -> u32 {
        let index = cell.index();
        let Some(start) = self.offsets.get(index).copied() else {
            return 0;
        };
        let Some(end) = self.offsets.get(index + 1).copied() else {
            return 0;
        };
        end.saturating_sub(start)
    }

    /// Member item indices of a cell in document/item order.
    #[must_use]
    pub fn cell_members(&self, cell: CellId) -> &[u32] {
        let index = cell.index();
        let Some(&start) = self.offsets.get(index) else {
            return &[];
        };
        let Some(&end) = self.offsets.get(index + 1) else {
            return &[];
        };
        let start = start as usize;
        let end = end as usize;
        self.members.get(start..end).unwrap_or(&[])
    }

    /// First member item index of a cell.
    #[must_use]
    pub fn first_member(&self, cell: CellId) -> Option<u32> {
        self.cell_members(cell).first().copied()
    }

    /// Non-empty cells in row-major order (chooser order).
    pub fn non_empty_cells(&self) -> impl Iterator<Item = CellId> + '_ {
        let cells = self.cell_count();
        (0..cells)
            .filter(move |&i| self.cell_member_count(CellId(i as u16)) > 0)
            .map(|i| CellId(i as u16))
    }

    /// Skip empty cells in one direction; returns the nearest non-empty cell strictly in that
    /// direction, or `None` at the boundary (ADR-0002 §8.2).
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
            if self.cell_member_count(cell) > 0 {
                return Some(cell);
            }
        }
    }

    /// Non-text explanation of one cell; `None` when the cell id is out of range.
    #[must_use]
    pub fn explain_cell(&self, cell: CellId) -> Option<CellExplanation> {
        let (row, col) = self.grid.row_col(cell);
        if cell.index() >= self.cell_count() {
            return None;
        }
        Some(CellExplanation {
            version: MAP_VERSION,
            cell,
            row,
            col,
            member_count: self.cell_member_count(cell),
            distance_bucket: self.cell_buckets.get(cell.index()).copied().unwrap_or(15),
            params_version: PARAMS_VERSION,
        })
    }

    /// Return the prototype display name for diagnostics (no content): `map.v1 KxD`.
    #[must_use]
    pub fn shape_name(&self) -> String {
        format!(
            "map.v1 {}x{}x{}",
            self.grid.rows(),
            self.grid.cols(),
            self.dim
        )
    }

    /// Accounted heap bytes against the 2 MiB per-map budget (ADR-0039 §5.2).
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        base.saturating_add(self.prototypes.len() * std::mem::size_of::<f32>())
            .saturating_add(self.stats.len() * std::mem::size_of::<f64>())
            .saturating_add(self.stat_counts.len() * std::mem::size_of::<f64>())
            .saturating_add(self.assignments.len() * std::mem::size_of::<u16>())
            .saturating_add(self.offsets.len() * std::mem::size_of::<u32>())
            .saturating_add(self.members.len() * std::mem::size_of::<u32>())
            .saturating_add(self.cell_buckets.len())
    }

    /// Read-only assignments for anchored updates/tests.
    #[must_use]
    pub(crate) fn assignments(&self) -> &[u16] {
        &self.assignments
    }

    /// Read-only prototypes for anchored updates/tests.
    #[must_use]
    pub(crate) fn prototypes(&self) -> &[f32] {
        &self.prototypes
    }

    /// Construct an updated map from precomputed state (update module only).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        grid: MapGrid,
        dim: usize,
        prototypes: Vec<f32>,
        stats: Vec<f64>,
        stat_counts: Vec<f64>,
        assignments: Vec<u16>,
        metrics: MapMetrics,
        cell_buckets: Vec<u8>,
    ) -> Result<Self, MapError> {
        let cells = grid.cell_count();
        let n = assignments.len();
        if cells == 0 || stats.len() != cells * dim || prototypes.len() != cells * dim {
            return Err(MapError::IncompatibleUpdate);
        }
        let (offsets, members) = build_members(grid, &assignments, n);
        Ok(Self {
            grid,
            dim,
            prototypes,
            stats,
            stat_counts,
            assignments,
            offsets,
            members,
            cell_buckets,
            metrics,
        })
    }
}

pub(crate) fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), MapError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(MapError::Cancelled);
    }
    Ok(())
}

fn mean_and_variance(
    vectors: &Vectors,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<f64>, Vec<f64>), MapError> {
    let dim = vectors.dim();
    let n = vectors.len();
    let inv_n = 1.0 / (n.max(1) as f64);
    let mut mean = vec![0.0f64; dim];
    for item in 0..n {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        if let Some(row) = vectors.row(item) {
            for (d, &value) in row.iter().enumerate() {
                mean[d] += f64::from(value);
            }
        }
    }
    for m in &mut mean {
        *m *= inv_n;
    }
    let mut variance = vec![0.0f64; dim];
    for item in 0..n {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        if let Some(row) = vectors.row(item) {
            for (d, &value) in row.iter().enumerate() {
                let diff = f64::from(value) - mean[d];
                variance[d] += diff * diff;
            }
        }
    }
    for v in &mut variance {
        *v *= inv_n;
    }
    Ok((mean, variance))
}

fn center_vectors(
    vectors: &Vectors,
    mean: &[f64],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<f32>, MapError> {
    let dim = vectors.dim();
    let n = vectors.len();
    let data = vectors.data();
    let mut out = Vec::with_capacity(n * dim);
    let mut row = vec![0.0f32; dim];
    for item in 0..n {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        let src = &data[item * dim..(item + 1) * dim];
        for d in 0..dim {
            row[d] = (f64::from(src[d]) - mean[d]) as f32;
        }
        out.extend_from_slice(&row);
    }
    Ok(out)
}

fn f64_to_f32(values: &[f64]) -> Vec<f32> {
    values.iter().map(|&v| v as f32).collect()
}

/// One covariance-matrix-vector product `C v` over centered data, accumulated in fixed order.
fn cov_mul(
    vectors: &Vectors,
    mean: &[f64],
    axis: &[f64],
    out: &mut [f64],
    cancel: Option<&AtomicBool>,
) -> Result<(), MapError> {
    let dim = vectors.dim();
    let n = vectors.len();
    let inv_n = 1.0 / (n.max(1) as f64);
    out.fill(0.0);
    for item in 0..n {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        let Some(row) = vectors.row(item) else {
            continue;
        };
        let mut dot = 0.0f64;
        for d in 0..dim {
            dot += (f64::from(row[d]) - mean[d]) * axis[d];
        }
        for d in 0..dim {
            out[d] += dot * (f64::from(row[d]) - mean[d]);
        }
    }
    for value in out.iter_mut() {
        *value *= inv_n;
    }
    Ok(())
}

fn project_out(axis: &mut [f64], orth: &[f64]) {
    let dot = axis.iter().zip(orth).map(|(a, b)| a * b).sum::<f64>();
    for (a, b) in axis.iter_mut().zip(orth) {
        *a -= dot * b;
    }
}

fn normalize(axis: &[f64]) -> Option<f64> {
    let norm = axis.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm <= EPS || !norm.is_finite() {
        return None;
    }
    Some(norm)
}

fn normalize_into(axis: &mut [f64]) -> Option<f64> {
    let norm = normalize(axis)?;
    for value in axis.iter_mut() {
        *value /= norm;
    }
    Some(norm)
}

fn canonical_sign(axis: &mut [f64]) {
    let mut best_index = 0usize;
    let mut best_abs = 0.0f64;
    for (index, &value) in axis.iter().enumerate() {
        let abs = value.abs();
        if abs > best_abs {
            best_abs = abs;
            best_index = index;
        }
    }
    if axis.get(best_index).is_some_and(|&v| v < 0.0) {
        for value in axis.iter_mut() {
            *value = -*value;
        }
    }
}

fn power_axis(
    vectors: &Vectors,
    mean: &[f64],
    start: usize,
    orth: Option<&[f64]>,
    iterations: u32,
    cancel: Option<&AtomicBool>,
) -> Result<Option<(Vec<f64>, f64)>, MapError> {
    let dim = vectors.dim();
    let mut axis = vec![0.0f64; dim];
    if let Some(slot) = axis.get_mut(start) {
        *slot = 1.0;
    }
    if let Some(o) = orth {
        project_out(&mut axis, o);
        if normalize_into(&mut axis).is_none() {
            return Ok(None);
        }
    }
    let mut out = vec![0.0f64; dim];
    let mut eigenvalue = 0.0f64;
    for _ in 0..iterations {
        check_cancel(cancel)?;
        cov_mul(vectors, mean, &axis, &mut out, cancel)?;
        if let Some(o) = orth {
            project_out(&mut out, o);
        }
        let Some(norm) = normalize_into(&mut out) else {
            return Ok(None);
        };
        eigenvalue = norm;
        std::mem::swap(&mut axis, &mut out);
    }
    canonical_sign(&mut axis);
    Ok(Some((axis, eigenvalue)))
}

type PrincipalAxes = (Vec<f64>, Vec<f64>, f64);

fn principal_axes(
    vectors: &Vectors,
    mean: &[f64],
    variance: &[f64],
    params: &MapParams,
    cancel: Option<&AtomicBool>,
) -> Result<Option<PrincipalAxes>, MapError> {
    check_cancel(cancel)?;
    let mut start1 = 0usize;
    let mut max_var = 0.0f64;
    for (index, &v) in variance.iter().enumerate() {
        if v > max_var {
            max_var = v;
            start1 = index;
        }
    }
    if max_var <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    let Some((axis1, var1)) =
        power_axis(vectors, mean, start1, None, params.pca_iterations, cancel)?
    else {
        return Ok(None);
    };
    check_cancel(cancel)?;
    let mut start2 = 0usize;
    let mut best_residual = 0.0f64;
    for (index, &v) in variance.iter().enumerate() {
        let residual = v - var1 * axis1[index] * axis1[index];
        if residual > best_residual {
            best_residual = residual;
            start2 = index;
        }
    }
    if best_residual <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    let Some((axis2, var2)) = power_axis(
        vectors,
        mean,
        start2,
        Some(&axis1),
        params.pca_iterations,
        cancel,
    )?
    else {
        return Ok(None);
    };
    if var2 <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    Ok(Some((axis1, axis2, var1)))
}

fn projections_2d(
    vectors: &Vectors,
    mean: &[f64],
    axis1: &[f64],
    axis2: &[f64],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<(f64, f64)>, MapError> {
    let dim = vectors.dim();
    let mut out = Vec::with_capacity(vectors.len());
    for item in 0..vectors.len() {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        let Some(row) = vectors.row(item) else {
            continue;
        };
        let mut p1 = 0.0f64;
        let mut p2 = 0.0f64;
        for d in 0..dim {
            let centered = f64::from(row[d]) - mean[d];
            p1 += centered * axis1[d];
            p2 += centered * axis2[d];
        }
        out.push((p1, p2));
    }
    Ok(out)
}

fn cov_mul_runtime(
    centered: &[f32],
    n: usize,
    dim: usize,
    axis: &[f32],
    out: &mut [f32],
    cancel: Option<&AtomicBool>,
) -> Result<(), MapError> {
    out.fill(0.0);
    for item in 0..n {
        if item % 64 == 0 {
            check_cancel(cancel)?;
        }
        let row = &centered[item * dim..(item + 1) * dim];
        let dot = vector::dot(row, axis);
        vector::axpy(out, dot, row);
    }
    Ok(())
}

fn project_out_f32(axis: &mut [f32], orth: &[f32]) {
    let dot = vector::dot(axis, orth);
    for (a, b) in axis.iter_mut().zip(orth) {
        *a -= dot * *b;
    }
}

fn normalize_f32(axis: &mut [f32]) -> Option<f64> {
    let norm = vector::l2sq(axis).sqrt();
    if norm <= EPS || !norm.is_finite() {
        return None;
    }
    let inv = 1.0 / norm;
    for value in axis.iter_mut() {
        *value = (f64::from(*value) * inv) as f32;
    }
    Some(norm)
}

fn canonical_sign_f32(axis: &mut [f32]) {
    let mut best_index = 0usize;
    let mut best_abs = 0.0f32;
    for (index, &value) in axis.iter().enumerate() {
        let abs = value.abs();
        if abs > best_abs {
            best_abs = abs;
            best_index = index;
        }
    }
    if axis.get(best_index).is_some_and(|&v| v < 0.0) {
        for value in axis.iter_mut() {
            *value = -*value;
        }
    }
}

fn power_axis_runtime(
    centered: &[f32],
    n: usize,
    dim: usize,
    start: usize,
    orth: Option<&[f32]>,
    iterations: u32,
    cancel: Option<&AtomicBool>,
) -> Result<Option<(Vec<f64>, f64)>, MapError> {
    let mut axis = vec![0.0f32; dim];
    if let Some(slot) = axis.get_mut(start) {
        *slot = 1.0;
    }
    if let Some(o) = orth {
        project_out_f32(&mut axis, o);
        if normalize_f32(&mut axis).is_none() {
            return Ok(None);
        }
    }
    let mut out = vec![0.0f32; dim];
    let mut eigenvalue = 0.0f64;
    let inv_n = 1.0 / (n.max(1) as f64);
    for _ in 0..iterations {
        check_cancel(cancel)?;
        cov_mul_runtime(centered, n, dim, &axis, &mut out, cancel)?;
        if let Some(o) = orth {
            project_out_f32(&mut out, o);
        }
        let Some(norm) = normalize_f32(&mut out) else {
            return Ok(None);
        };
        eigenvalue = norm * inv_n;
        std::mem::swap(&mut axis, &mut out);
    }
    canonical_sign_f32(&mut axis);
    let axis64: Vec<f64> = axis.into_iter().map(f64::from).collect();
    Ok(Some((axis64, eigenvalue)))
}

type PrincipalAxesRuntime = (Vec<f64>, Vec<f64>, f64);

fn principal_axes_runtime(
    centered: &[f32],
    n: usize,
    dim: usize,
    variance: &[f64],
    params: &MapParams,
    cancel: Option<&AtomicBool>,
) -> Result<Option<PrincipalAxesRuntime>, MapError> {
    check_cancel(cancel)?;
    let mut start1 = 0usize;
    let mut max_var = 0.0f64;
    for (index, &v) in variance.iter().enumerate() {
        if v > max_var {
            max_var = v;
            start1 = index;
        }
    }
    if max_var <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    let Some((axis1, var1)) = power_axis_runtime(
        centered,
        n,
        dim,
        start1,
        None,
        params.pca_iterations,
        cancel,
    )?
    else {
        return Ok(None);
    };
    check_cancel(cancel)?;
    let mut start2 = 0usize;
    let mut best_residual = 0.0f64;
    for (index, &v) in variance.iter().enumerate() {
        let residual = v - var1 * axis1[index] * axis1[index];
        if residual > best_residual {
            best_residual = residual;
            start2 = index;
        }
    }
    if best_residual <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    let axis1f = f64_to_f32(&axis1);
    let Some((axis2, var2)) = power_axis_runtime(
        centered,
        n,
        dim,
        start2,
        Some(&axis1f),
        params.pca_iterations,
        cancel,
    )?
    else {
        return Ok(None);
    };
    if var2 <= DEGENERATE_VARIANCE {
        return Ok(None);
    }
    Ok(Some((axis1, axis2, var1)))
}

fn projections_2d_runtime(
    centered: &[f32],
    n: usize,
    dim: usize,
    axis1: &[f32],
    axis2: &[f32],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<(f64, f64)>, MapError> {
    let mut out = Vec::with_capacity(n);
    for item in 0..n {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        let row = &centered[item * dim..(item + 1) * dim];
        let p1 = f64::from(vector::dot(row, axis1));
        let p2 = f64::from(vector::dot(row, axis2));
        out.push((p1, p2));
    }
    Ok(out)
}

fn projection_ranges(points: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let mut min1 = f64::INFINITY;
    let mut max1 = f64::NEG_INFINITY;
    let mut min2 = f64::INFINITY;
    let mut max2 = f64::NEG_INFINITY;
    for &(p1, p2) in points {
        min1 = min1.min(p1);
        max1 = max1.max(p1);
        min2 = min2.min(p2);
        max2 = max2.max(p2);
    }
    (min1, max1, min2, max2)
}

#[allow(clippy::too_many_arguments)]
fn init_prototypes(
    grid: MapGrid,
    dim: usize,
    mean: &[f64],
    axis1: &[f64],
    axis2: &[f64],
    min1: f64,
    max1: f64,
    min2: f64,
    max2: f64,
) -> Vec<f32> {
    let cells = grid.cell_count();
    let mut prototypes = vec![0.0f32; cells * dim];
    let cols = grid.cols();
    let rows = grid.rows();
    for row in 0..rows {
        for col in 0..cols {
            let cell = grid.cell(row, col).map_or(0usize, CellId::index);
            let fc = if cols <= 1 {
                0.5
            } else {
                f64::from(col) / f64::from(cols - 1)
            };
            let fr = if rows <= 1 {
                0.5
            } else {
                f64::from(row) / f64::from(rows - 1)
            };
            let u = min1 + (max1 - min1) * fc;
            let v = min2 + (max2 - min2) * fr;
            for d in 0..dim {
                let value = mean[d] + u * axis1[d] + v * axis2[d];
                prototypes[cell * dim + d] = value as f32;
            }
        }
    }
    prototypes
}

pub(crate) fn fill_kernel_f32(grid: MapGrid, sigma: f32, kernel: &mut [f32]) {
    let cells = grid.cell_count();
    let denom = 2.0 * sigma * sigma;
    for j in 0..cells {
        let gj = CellId(j as u16);
        for b in 0..cells {
            let gb = CellId(b as u16);
            let dist = grid.grid_distance(gj, gb);
            let d2 = dist * dist;
            let h = if denom <= f32::EPSILON {
                f32::from(u8::from(j == b))
            } else {
                elem::exp(-d2 / denom)
            };
            kernel[j * cells + b] = h;
        }
    }
}

pub(crate) fn fill_kernel(grid: MapGrid, sigma: f32, kernel: &mut [f64]) {
    let cells = grid.cell_count();
    let denom = 2.0 * sigma * sigma;
    for j in 0..cells {
        let gj = CellId(j as u16);
        for b in 0..cells {
            let gb = CellId(b as u16);
            let dist = grid.grid_distance(gj, gb);
            let d2 = dist * dist;
            let h = if denom <= f32::EPSILON {
                f64::from(u8::from(j == b))
            } else {
                f64::from(elem::exp(-d2 / denom))
            };
            kernel[j * cells + b] = h;
        }
    }
}

fn compute_item_norms(vectors: &Vectors) -> Vec<f32> {
    let data = vectors.data();
    let dim = vectors.dim();
    (0..vectors.len())
        .map(|item| {
            let row = &data[item * dim..(item + 1) * dim];
            vector::dot(row, row)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn bmu_runtime_range(
    data: &[f32],
    prototypes: &[f32],
    norms: &[f32],
    x_norms: &[f32],
    start: usize,
    end: usize,
    dim: usize,
    cells: usize,
    assignments: &mut [u16],
    cancel: Option<&AtomicBool>,
) -> Result<(), MapError> {
    const BLOCK: usize = 64;
    const TILE: usize = 128;
    let mut tmp = vec![0.0f32; cells];
    let mut dots_block = vec![0.0f32; BLOCK * cells];
    let mut block_start = start;
    while block_start < end {
        check_cancel(cancel)?;
        let block_len = (end - block_start).min(BLOCK);
        let dots = &mut dots_block[..block_len * cells];
        let mut tile_start = 0usize;
        while tile_start < dim {
            let len = TILE.min(dim - tile_start);
            let mut packed = vec![0.0f32; cells * len];
            for j in 0..cells {
                let src = &prototypes[j * dim + tile_start..j * dim + tile_start + len];
                packed[j * len..(j + 1) * len].copy_from_slice(src);
            }
            for local in 0..block_len {
                let item = block_start + local;
                let row = &data[item * dim + tile_start..item * dim + tile_start + len];
                matrix::matvec(&packed, row, &mut tmp, cells, len);
                let dst = &mut dots[local * cells..(local + 1) * cells];
                if tile_start == 0 {
                    dst.copy_from_slice(&tmp);
                } else {
                    for j in 0..cells {
                        dst[j] += tmp[j];
                    }
                }
            }
            tile_start += len;
        }
        for local in 0..block_len {
            let item = block_start + local;
            let xnorm = x_norms[item];
            let dst = &dots[local * cells..(local + 1) * cells];
            let mut best = 0usize;
            let mut best_cost = f32::INFINITY;
            for j in 0..cells {
                let cost = xnorm - 2.0 * dst[j] + norms[j];
                if cost < best_cost {
                    best_cost = cost;
                    best = j;
                }
            }
            if let Some(slot) = assignments.get_mut(item - start) {
                *slot = best as u16;
            }
        }
        block_start += block_len;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn bmu_all(
    vectors: &Vectors,
    prototypes: &[f32],
    grid: MapGrid,
    dim: usize,
    profile: ArithmeticProfile,
    assignments: &mut [u16],
    cancel: Option<&AtomicBool>,
    item_norms: Option<&[f32]>,
) -> Result<(), MapError> {
    let n = vectors.len();
    let cells = grid.cell_count();
    match profile {
        ArithmeticProfile::Canonical => {
            for item in 0..n {
                if item % 64 == 0 {
                    check_cancel(cancel)?;
                }
                let Some(row) = vectors.row(item) else {
                    continue;
                };
                let best = bmu_scalar(row, prototypes, cells, dim);
                if let Some(slot) = assignments.get_mut(item) {
                    *slot = best as u16;
                }
            }
        }
        ArithmeticProfile::Runtime => {
            let norms = prototype_norms(prototypes, cells, dim);
            let data = vectors.data();
            let fallback;
            let x_norms: &[f32] = if let Some(values) = item_norms {
                values
            } else {
                fallback = compute_item_norms(vectors);
                &fallback
            };
            let workers = std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .min(4);
            if workers <= 1 || n < 512 {
                bmu_runtime_range(
                    data,
                    prototypes,
                    &norms,
                    x_norms,
                    0,
                    n,
                    dim,
                    cells,
                    assignments,
                    cancel,
                )?;
            } else {
                let per = n.div_ceil(workers);
                std::thread::scope(|scope| -> Result<(), MapError> {
                    let mut handles = Vec::with_capacity(workers);
                    let mut offset = 0usize;
                    for chunk in assignments.chunks_mut(per) {
                        let start = offset;
                        let end = start + chunk.len();
                        offset = end;
                        let norms = &norms;
                        handles.push(scope.spawn(move || {
                            bmu_runtime_range(
                                data, prototypes, norms, x_norms, start, end, dim, cells, chunk,
                                cancel,
                            )
                        }));
                    }
                    for handle in handles {
                        match handle.join() {
                            Ok(result) => result?,
                            Err(_) => return Err(MapError::Cancelled),
                        }
                    }
                    Ok(())
                })?;
            }
        }
    }
    Ok(())
}

fn prototype_norms(prototypes: &[f32], cells: usize, dim: usize) -> Vec<f32> {
    (0..cells)
        .map(|j| {
            let row = prototypes.get(j * dim..(j + 1) * dim).unwrap_or(&[]);
            vector::dot(row, row)
        })
        .collect()
}

pub(crate) fn bmu_scalar(row: &[f32], prototypes: &[f32], cells: usize, dim: usize) -> usize {
    let mut best = 0usize;
    let mut best_d2 = f64::INFINITY;
    for j in 0..cells {
        let Some(w) = prototypes.get(j * dim..(j + 1) * dim) else {
            continue;
        };
        let mut d2 = 0.0f64;
        for d in 0..dim {
            let diff = f64::from(row[d]) - f64::from(w[d]);
            d2 += diff * diff;
        }
        if d2 < best_d2 {
            best_d2 = d2;
            best = j;
        }
    }
    best
}

pub(crate) fn best_two(
    row: &[f32],
    prototypes: &[f32],
    cells: usize,
    dim: usize,
) -> (usize, usize) {
    let mut first = 0usize;
    let mut second = 0usize;
    let mut d1 = f64::INFINITY;
    let mut d2 = f64::INFINITY;
    for j in 0..cells {
        let Some(w) = prototypes.get(j * dim..(j + 1) * dim) else {
            continue;
        };
        let mut dist = 0.0f64;
        for d in 0..dim {
            let diff = f64::from(row[d]) - f64::from(w[d]);
            dist += diff * diff;
        }
        if dist < d1 {
            d2 = d1;
            second = first;
            d1 = dist;
            first = j;
        } else if dist < d2 {
            d2 = dist;
            second = j;
        }
    }
    (first, second)
}

pub(crate) fn is_adjacent(grid: MapGrid, a: usize, b: usize) -> bool {
    let (ar, ac) = grid.row_col(CellId(a as u16));
    let (br, bc) = grid.row_col(CellId(b as u16));
    ar.abs_diff(br) <= 1 && ac.abs_diff(bc) <= 1
}

#[allow(clippy::too_many_arguments)]
fn build_from_assignments(
    grid: MapGrid,
    dim: usize,
    prototypes: Vec<f32>,
    assignments: Vec<u16>,
    vectors: &Vectors,
    profile: ArithmeticProfile,
    params: &MapParams,
    cancel: Option<&AtomicBool>,
) -> Result<BuildOutcome, MapError> {
    let cells = grid.cell_count();
    let mut stats = vec![0.0f64; cells * dim];
    let mut stat_counts = vec![0.0f64; cells];
    for (item, &cell) in assignments.iter().enumerate() {
        if item % 128 == 0 {
            check_cancel(cancel)?;
        }
        let cell_index = usize::from(cell);
        if cell_index >= cells {
            return Err(MapError::IncompatibleUpdate);
        }
        let Some(row) = vectors.row(item) else {
            continue;
        };
        for (d, &value) in row.iter().enumerate() {
            stats[cell_index * dim + d] += f64::from(value);
        }
        stat_counts[cell_index] += 1.0;
    }
    let filled = stat_counts.iter().filter(|&&c| c > 0.0).count();
    if filled < params.min_filled_cells {
        return Ok(BuildOutcome::Fallback(MapFallback::TooFewCells {
            filled,
            minimum: params.min_filled_cells,
        }));
    }
    let (metrics, cell_buckets) = metrics_for(
        grid,
        dim,
        &prototypes,
        &assignments,
        vectors,
        profile,
        cancel,
    )?;
    let map = SomMap::from_parts(
        grid,
        dim,
        prototypes,
        stats,
        stat_counts,
        assignments,
        metrics,
        cell_buckets,
    )?;
    if map.estimated_bytes() > crate::MAX_MAP_BYTES {
        return Err(MapError::OverBudget {
            bytes: map.estimated_bytes(),
            budget: crate::MAX_MAP_BYTES,
        });
    }
    Ok(BuildOutcome::Ready(Box::new(map)))
}

/// Compute quality metrics and per-cell distance buckets from final prototypes/assignments.
pub(crate) fn metrics_for(
    grid: MapGrid,
    dim: usize,
    prototypes: &[f32],
    assignments: &[u16],
    vectors: &Vectors,
    profile: ArithmeticProfile,
    cancel: Option<&AtomicBool>,
) -> Result<(MapMetrics, Vec<u8>), MapError> {
    let cells = grid.cell_count();
    let n = assignments.len();
    let mut cell_counts = vec![0u32; cells];
    let mut cell_d2_sum = vec![0.0f64; cells];
    let mut qe_sum = 0.0f64;
    let mut qe2: Vec<f64> = Vec::with_capacity(n);
    let mut topo_errors = 0u32;
    match profile {
        ArithmeticProfile::Canonical => {
            for (item, &cell) in assignments.iter().enumerate() {
                if item % 128 == 0 {
                    check_cancel(cancel)?;
                }
                let cell_index = usize::from(cell);
                if cell_index >= cells {
                    return Err(MapError::IncompatibleUpdate);
                }
                let Some(row) = vectors.row(item) else {
                    continue;
                };
                let Some(w) = prototypes.get(cell_index * dim..(cell_index + 1) * dim) else {
                    return Err(MapError::IncompatibleUpdate);
                };
                let mut d2 = 0.0f64;
                for d in 0..dim {
                    let diff = f64::from(row[d]) - f64::from(w[d]);
                    d2 += diff * diff;
                }
                cell_counts[cell_index] = cell_counts[cell_index].saturating_add(1);
                cell_d2_sum[cell_index] += d2;
                qe_sum += d2.sqrt();
                qe2.push(d2);
                let (first, second) = best_two(row, prototypes, cells, dim);
                if !is_adjacent(grid, first, second) {
                    topo_errors = topo_errors.saturating_add(1);
                }
            }
        }
        ArithmeticProfile::Runtime => {
            let norms = prototype_norms(prototypes, cells, dim);
            let mut dots = vec![0.0f32; cells];
            for (item, &cell) in assignments.iter().enumerate() {
                if item % 16 == 0 {
                    check_cancel(cancel)?;
                }
                let cell_index = usize::from(cell);
                if cell_index >= cells {
                    return Err(MapError::IncompatibleUpdate);
                }
                let Some(row) = vectors.row(item) else {
                    continue;
                };
                matrix::matvec(prototypes, row, &mut dots, cells, dim);
                let xnorm = vector::dot(row, row);
                let d2 = f64::from((xnorm - 2.0 * dots[cell_index] + norms[cell_index]).max(0.0));
                cell_counts[cell_index] = cell_counts[cell_index].saturating_add(1);
                cell_d2_sum[cell_index] += d2;
                qe_sum += d2.sqrt();
                qe2.push(d2);
                let mut first = 0usize;
                let mut second = 0usize;
                let mut d1 = f32::INFINITY;
                let mut d2v = f32::INFINITY;
                for j in 0..cells {
                    let cost = xnorm - 2.0 * dots[j] + norms[j];
                    if cost < d1 {
                        d2v = d1;
                        second = first;
                        d1 = cost;
                        first = j;
                    } else if cost < d2v {
                        d2v = cost;
                        second = j;
                    }
                }
                if !is_adjacent(grid, first, second) {
                    topo_errors = topo_errors.saturating_add(1);
                }
            }
        }
    }
    let filled = cell_counts.iter().filter(|&&c| c > 0).count();
    qe2.sort_by(f64::total_cmp);
    let median_qe2 = if qe2.is_empty() {
        0.0
    } else if !qe2.len().is_multiple_of(2) {
        qe2.get(qe2.len() / 2).copied().unwrap_or(0.0)
    } else {
        let mid = qe2.len() / 2;
        f64::midpoint(
            qe2.get(mid - 1).copied().unwrap_or(0.0),
            qe2.get(mid).copied().unwrap_or(0.0),
        )
    };
    let items_f = n.max(1) as f64;
    let max_load = cell_counts.iter().copied().max().unwrap_or(0);
    let mean_load = items_f / (cells.max(1) as f64);
    let metrics = MapMetrics {
        qe: qe_sum / items_f,
        median_qe2,
        topographic_error: f64::from(topo_errors) / items_f,
        empty_fraction: f64::from(u32::try_from(cells - filled).unwrap_or(0))
            / (cells.max(1) as f64),
        max_load_ratio: if mean_load > 0.0 {
            f64::from(max_load) / mean_load
        } else {
            0.0
        },
        filled_cells: u32::try_from(filled).unwrap_or(u32::MAX),
        total_cells: u32::try_from(cells).unwrap_or(u32::MAX),
        items: u32::try_from(n).unwrap_or(u32::MAX),
    };
    let scale = if median_qe2 > EPS { median_qe2 } else { 1.0 };
    let cell_buckets = cell_counts
        .iter()
        .zip(&cell_d2_sum)
        .map(|(&count, &sum)| {
            if count == 0 {
                return 15u8;
            }
            let mean = sum / f64::from(count);
            let ratio = (mean / scale * 7.0).max(0.0);
            if ratio >= 14.0 { 14 } else { ratio as u8 }
        })
        .collect();
    Ok((metrics, cell_buckets))
}

fn build_members(grid: MapGrid, assignments: &[u16], n: usize) -> (Vec<u32>, Vec<u32>) {
    let cells = grid.cell_count();
    let mut offsets = vec![0u32; cells + 1];
    for &cell in assignments {
        let index = usize::from(cell);
        if index < cells {
            offsets[index + 1] = offsets[index + 1].saturating_add(1);
        }
    }
    for i in 0..cells {
        offsets[i + 1] = offsets[i + 1].saturating_add(offsets[i]);
    }
    let mut cursor = offsets[..cells].to_vec();
    let mut members = vec![0u32; n];
    for (item, &cell) in assignments.iter().enumerate() {
        let index = usize::from(cell);
        if index >= cells {
            continue;
        }
        let slot = cursor[index] as usize;
        if let Some(out) = members.get_mut(slot) {
            *out = u32::try_from(item).unwrap_or(u32::MAX);
        }
        cursor[index] = cursor[index].saturating_add(1);
    }
    (offsets, members)
}
