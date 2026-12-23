// SPDX-License-Identifier: GPL-3.0-or-later
//! Empirical map-quality metrics (diagnostics/tests only; scores are never spoken or exported).

use crate::error::MapError;
use crate::som::SomMap;
use crate::vectors::Vectors;

/// Standard trustworthiness@k in `[0, 1]` (k nearest data neighbours against the map-cell
/// grid order). Intended for small fixtures; O(N^2 D).
///
/// # Errors
/// [`MapError::IncompatibleUpdate`] when the vectors do not match the map dimension/count.
pub fn trust_at_k(map: &SomMap, vectors: &Vectors, k: usize) -> Result<f64, MapError> {
    if vectors.dim() != map.dim() || vectors.len() != map.item_count() {
        return Err(MapError::IncompatibleUpdate);
    }
    let n = vectors.len();
    if n <= 1 || k == 0 {
        return Ok(1.0);
    }
    let k = k.min(n - 1);
    let grid = map.grid();
    let mut penalty = 0.0f64;
    let mut data_order: Vec<(f64, usize)> = Vec::with_capacity(n);
    let mut map_order: Vec<(i64, usize)> = Vec::with_capacity(n);
    for i in 0..n {
        let Some(ri) = vectors.row(i) else {
            continue;
        };
        data_order.clear();
        map_order.clear();
        let ci = map.cell_of(i).unwrap_or_default();
        let (ir, ic) = grid.row_col(ci);
        for j in 0..n {
            if i == j {
                continue;
            }
            let Some(rj) = vectors.row(j) else {
                continue;
            };
            let mut d2 = 0.0f64;
            for d in 0..vectors.dim() {
                let diff = f64::from(ri[d]) - f64::from(rj[d]);
                d2 += diff * diff;
            }
            data_order.push((d2, j));
            let cj = map.cell_of(j).unwrap_or_default();
            let (jr, jc) = grid.row_col(cj);
            let dr = i64::from(ir) - i64::from(jr);
            let dc = i64::from(ic) - i64::from(jc);
            map_order.push((dr * dr + dc * dc, j));
        }
        data_order.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        map_order.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        // Inverse map rank for this item's map ordering.
        for (map_rank, &(_, neighbor)) in map_order.iter().enumerate() {
            if map_rank < k {
                continue;
            }
            if data_order
                .iter()
                .take(k)
                .any(|&(_, data_neighbor)| data_neighbor == neighbor)
            {
                penalty += (map_rank - k + 1) as f64;
            }
        }
    }
    let denominator = 2.0 / ((n as f64) * (k as f64) * ((2 * n).saturating_sub(3 * k + 1) as f64));
    let trust = 1.0 - denominator * penalty;
    Ok(trust.clamp(0.0, 1.0))
}
