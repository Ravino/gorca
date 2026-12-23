// SPDX-License-Identifier: GPL-3.0-or-later
//! Anchored incremental SOM update with hysteresis (ADR-0039 §5.1, report §6.4).
//!
//! Existing assignments are kept unless `d^2(x,W_c) > d^2(x,W_best) + eps` with
//! `eps = 0.25 * median(QE^2)`; prototypes are refitted from sufficient statistics with the
//! anchored term `lambda * W_j`, `lambda = 0.1 * N / K`.

use std::sync::atomic::AtomicBool;

use crate::error::MapError;
use crate::som::{self, SomMap};
use crate::types::{
    ANCHOR_LAMBDA_PER_ITEM_CELL, ArithmeticProfile, FINAL_SIGMA, HYSTERESIS_FRACTION, MapParams,
};
use crate::vectors::Vectors;

/// Parameters of one anchored update.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct UpdateParams {
    /// Anchor weight `lambda`.
    pub anchor_lambda: f64,
    /// Hysteresis fraction of `median(QE^2)`.
    pub hysteresis_fraction: f64,
    /// Fixed Gaussian sigma of the anchored refit (cell units).
    pub sigma: f32,
}

impl UpdateParams {
    /// Versioned defaults for an item count and grid cell count.
    #[must_use]
    pub fn v1(items: usize, cells: usize) -> Self {
        let ratio = if cells == 0 {
            0.0
        } else {
            (items as f64) / (cells as f64)
        };
        Self {
            anchor_lambda: ANCHOR_LAMBDA_PER_ITEM_CELL * ratio,
            hysteresis_fraction: HYSTERESIS_FRACTION,
            sigma: FINAL_SIGMA,
        }
    }

    fn validate(self) -> Result<(), MapError> {
        if !self.anchor_lambda.is_finite()
            || self.anchor_lambda < 0.0
            || !self.hysteresis_fraction.is_finite()
            || self.hysteresis_fraction < 0.0
            || !self.sigma.is_finite()
            || self.sigma <= 0.0
        {
            return Err(MapError::IncompatibleUpdate);
        }
        Ok(())
    }
}

/// Counts of an anchored update.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct UpdateStats {
    /// Existing items whose cell changed beyond hysteresis.
    pub moved: u32,
    /// Newly inserted items.
    pub inserted: u32,
    /// Removed old items.
    pub removed: u32,
    /// Items kept in their previous cell by hysteresis.
    pub kept: u32,
}

/// Result of an anchored update (new immutable generation).
#[derive(Clone, Debug)]
pub struct UpdateOutcome {
    /// The updated map.
    pub map: SomMap,
    /// Update movement counts.
    pub stats: UpdateStats,
}

/// Apply an anchored update to `previous`.
///
/// `correspondence` is aligned with `new_vectors`: `Some(old_index)` maps a new item to its
/// old item, `None` marks an insertion. When `None`, identity is used for the common prefix.
///
/// # Errors
/// Map validation, correspondence, cancellation, insufficient cells or byte budget errors.
#[allow(clippy::too_many_arguments)]
pub fn anchored_update(
    previous: &SomMap,
    old_vectors: &Vectors,
    new_vectors: &Vectors,
    correspondence: Option<&[Option<u32>]>,
    params: &MapParams,
    update: UpdateParams,
    profile: ArithmeticProfile,
    cancel: Option<&AtomicBool>,
) -> Result<UpdateOutcome, MapError> {
    old_vectors.validate()?;
    if old_vectors.dim() != previous.dim() || old_vectors.len() != previous.item_count() {
        return Err(MapError::IncompatibleUpdate);
    }
    anchored_update_impl(
        previous,
        new_vectors,
        correspondence,
        params,
        update,
        profile,
        cancel,
    )
}

/// Anchored incremental update when the previous generation's item vectors are not retained.
/// Sufficient statistics are rebuilt from `new_vectors` for the final hysteresis assignments,
/// which is algebraically identical to subtracting removed/moved old vectors and adding new
/// ones; hysteresis and the anchored refit still use the previous map's prototypes and
/// assignments. This is the core map-worker mutation path (RAM-only maps never retain vectors).
///
/// # Errors
/// Same as [`anchored_update`], without old-vector validation.
#[allow(clippy::too_many_arguments)]
pub fn anchored_update_without_old_vectors(
    previous: &SomMap,
    new_vectors: &Vectors,
    correspondence: Option<&[Option<u32>]>,
    params: &MapParams,
    update: UpdateParams,
    profile: ArithmeticProfile,
    cancel: Option<&AtomicBool>,
) -> Result<UpdateOutcome, MapError> {
    anchored_update_impl(
        previous,
        new_vectors,
        correspondence,
        params,
        update,
        profile,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn anchored_update_impl(
    previous: &SomMap,
    new_vectors: &Vectors,
    correspondence: Option<&[Option<u32>]>,
    params: &MapParams,
    update: UpdateParams,
    profile: ArithmeticProfile,
    cancel: Option<&AtomicBool>,
) -> Result<UpdateOutcome, MapError> {
    new_vectors.validate()?;
    params.validate()?;
    update.validate()?;
    som::check_cancel(cancel)?;
    let grid = previous.grid();
    let dim = previous.dim();
    let cells = grid.cell_count();
    let old_n = previous.item_count();
    let new_n = new_vectors.len();
    if new_vectors.dim() != dim || previous.assignments().len() != old_n {
        return Err(MapError::IncompatibleUpdate);
    }
    let old_assignments = previous.assignments();
    if old_assignments.iter().any(|&c| usize::from(c) >= cells) {
        return Err(MapError::IncompatibleUpdate);
    }
    let map_old_indices = match correspondence {
        Some(list) => {
            if list.len() != new_n {
                return Err(MapError::InvalidCorrespondence { item: new_n });
            }
            list.to_vec()
        }
        None => (0..new_n)
            .map(|i| (i < old_n).then_some(u32::try_from(i).unwrap_or(u32::MAX)))
            .collect(),
    };
    let mut used_old = vec![false; old_n];
    for (item, &old) in map_old_indices.iter().enumerate() {
        if let Some(old_index) = old {
            let index = old_index as usize;
            let Some(used) = used_old.get_mut(index) else {
                return Err(MapError::InvalidCorrespondence { item });
            };
            if *used {
                return Err(MapError::InvalidCorrespondence { item });
            }
            *used = true;
        }
    }
    let prev_prototypes = previous.prototypes();
    let mut stats = vec![0.0f64; cells * dim];
    let mut counts = vec![0.0f64; cells];
    let mut stats_update = UpdateStats::default();
    // Removed old items are the ones without a successor in the new generation.
    for &used in &used_old {
        if !used {
            stats_update.removed = stats_update.removed.saturating_add(1);
        }
    }
    let eps = update.hysteresis_fraction * previous.metrics().median_qe2;
    let runtime = profile == ArithmeticProfile::Runtime;
    let prev_norms = (0..cells)
        .map(|j| {
            let row = prev_prototypes.get(j * dim..(j + 1) * dim).unwrap_or(&[]);
            gorca_cpu::vector::dot(row, row)
        })
        .collect::<Vec<f32>>();
    let mut dots = vec![0.0f32; cells];
    let mut assignments = vec![0u16; new_n];
    for (item, &old_option) in map_old_indices.iter().enumerate() {
        if item % 16 == 0 {
            som::check_cancel(cancel)?;
        }
        let Some(new_vec) = new_vectors.row(item) else {
            return Err(MapError::IncompatibleUpdate);
        };
        let (best, current_d2, best_d2) = if runtime {
            gorca_cpu::matrix::matvec(prev_prototypes, new_vec, &mut dots, cells, dim);
            let xnorm = gorca_cpu::vector::dot(new_vec, new_vec);
            let mut best = 0usize;
            let mut best_cost = f32::INFINITY;
            for j in 0..cells {
                let cost = xnorm - 2.0 * dots[j] + prev_norms[j];
                if cost < best_cost {
                    best_cost = cost;
                    best = j;
                }
            }
            let old_cell = old_option.map_or(0usize, |old_index| {
                usize::from(old_assignments[old_index as usize])
            });
            let current_cost = xnorm - 2.0 * dots[old_cell] + prev_norms[old_cell];
            (
                best,
                f64::from(current_cost.max(0.0)),
                f64::from(best_cost.max(0.0)),
            )
        } else {
            let best = som::bmu_scalar(new_vec, prev_prototypes, cells, dim);
            let (current_d2, best_d2) = if let Some(old_index) = old_option {
                let old_cell = usize::from(old_assignments[old_index as usize]);
                (
                    squared_distance(new_vec, prev_prototypes, old_cell, dim),
                    squared_distance(new_vec, prev_prototypes, best, dim),
                )
            } else {
                (0.0, 0.0)
            };
            (best, current_d2, best_d2)
        };
        if let Some(old_index) = old_option {
            let old_cell = usize::from(old_assignments[old_index as usize]);
            let keep = current_d2 <= best_d2 + eps;
            let new_cell = if keep { old_cell } else { best };
            if new_cell == old_cell {
                stats_update.kept = stats_update.kept.saturating_add(1);
            } else {
                stats_update.moved = stats_update.moved.saturating_add(1);
            }
            assignments[item] = new_cell as u16;
            add_vector(&mut stats, &mut counts, new_cell, dim, new_vec);
        } else {
            add_vector(&mut stats, &mut counts, best, dim, new_vec);
            assignments[item] = best as u16;
            stats_update.inserted = stats_update.inserted.saturating_add(1);
        }
    }
    if counts.iter().all(|&c| c <= 0.0) {
        return Err(MapError::InsufficientCells {
            filled: 0,
            minimum: params.min_filled_cells,
        });
    }
    som::check_cancel(cancel)?;
    let mut kernel = vec![0.0f64; cells * cells];
    som::fill_kernel(grid, update.sigma, &mut kernel);
    let mut prototypes = vec![0.0f32; cells * dim];
    for j in 0..cells {
        som::check_cancel(cancel)?;
        let row_off = j * cells;
        let mut denom = update.anchor_lambda;
        for b in 0..cells {
            let count = counts[b];
            if count > 0.0 {
                denom += kernel[row_off + b] * count;
            }
        }
        if denom <= 1e-12 {
            prototypes[j * dim..(j + 1) * dim]
                .copy_from_slice(&prev_prototypes[j * dim..(j + 1) * dim]);
            continue;
        }
        for d in 0..dim {
            if d % 64 == 0 {
                som::check_cancel(cancel)?;
            }
            let mut sum = update.anchor_lambda * f64::from(prev_prototypes[j * dim + d]);
            for b in 0..cells {
                if counts[b] > 0.0 {
                    sum += kernel[row_off + b] * stats[b * dim + d];
                }
            }
            prototypes[j * dim + d] = (sum / denom) as f32;
        }
    }
    // Rebuild assignments against the refitted prototypes only for inserted items; existing
    // items keep their hysteresis decision for this generation (the next update re-evaluates).
    let filled = counts.iter().filter(|&&c| c > 0.0).count();
    if filled < params.min_filled_cells {
        return Err(MapError::InsufficientCells {
            filled,
            minimum: params.min_filled_cells,
        });
    }
    let (metrics, buckets) = som::metrics_for(
        grid,
        dim,
        &prototypes,
        &assignments,
        new_vectors,
        profile,
        cancel,
    )?;
    let map = SomMap::from_parts(
        grid,
        dim,
        prototypes,
        stats,
        counts,
        assignments,
        metrics,
        buckets,
    )?;
    if map.estimated_bytes() > crate::MAX_MAP_BYTES {
        return Err(MapError::OverBudget {
            bytes: map.estimated_bytes(),
            budget: crate::MAX_MAP_BYTES,
        });
    }
    Ok(UpdateOutcome {
        map,
        stats: stats_update,
    })
}

fn squared_distance(row: &[f32], prototypes: &[f32], cell: usize, dim: usize) -> f64 {
    let Some(w) = prototypes.get(cell * dim..(cell + 1) * dim) else {
        return f64::INFINITY;
    };
    let mut d2 = 0.0f64;
    for d in 0..dim {
        let diff = f64::from(row[d]) - f64::from(w[d]);
        d2 += diff * diff;
    }
    d2
}

fn add_vector(stats: &mut [f64], counts: &mut [f64], cell: usize, dim: usize, row: &[f32]) {
    let base = cell * dim;
    if base + dim > stats.len() || cell >= counts.len() {
        return;
    }
    for (d, &value) in row.iter().enumerate() {
        stats[base + d] += f64::from(value);
    }
    counts[cell] += 1.0;
}
