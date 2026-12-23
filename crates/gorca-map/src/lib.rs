// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic Kohonen SOM engine and `gorca.map.v1` contracts (ADR-0039 §5, ADR-0002 §8).
//!
//! Pure, neutral and tokio-free: batch SOM with deterministic PCA initialisation (no RNG),
//! geometric neighbourhood annealing, fixed-order accumulation, anchored incremental updates
//! with hysteresis, quality metrics and bounded immutable map snapshots. Content maps are
//! RAM-only and text-free: maps store prototypes, sufficient statistics and item indices only;
//! live labels are resolved by the core chooser from the snapshot and never stored here.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod error;
mod metrics;
mod som;
mod types;
mod update;
mod vectors;

pub use error::MapError;
pub use metrics::trust_at_k;
pub use som::SomMap;
pub use types::{
    ANCHOR_LAMBDA_PER_ITEM_CELL, ArithmeticProfile, BuildOutcome, CellExplanation, CellId,
    DEFAULT_ITERATIONS, FINAL_SIGMA, HYSTERESIS_FRACTION, ITEMS_PER_CELL_TARGET, MAP_VERSION,
    MAX_DIM, MAX_ITEMS, MAX_MAP_BYTES, MAX_SIDE, MIN_FILLED_CELLS, MIN_MAP_ITEMS, MIN_SIDE, MapDir,
    MapFallback, MapGrid, MapMetrics, MapParams, MapPath, PARAMS_VERSION,
};
pub use update::{
    UpdateOutcome, UpdateParams, UpdateStats, anchored_update, anchored_update_without_old_vectors,
};
pub use vectors::Vectors;

/// Convenience wrapper for one batch build with versioned defaults.
///
/// # Errors
/// See [`SomMap::build`].
pub fn build_default(
    vectors: &Vectors,
    profile: ArithmeticProfile,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<BuildOutcome, MapError> {
    SomMap::build(vectors, &MapParams::v1(), profile, cancel)
}

#[cfg(test)]
mod tests;
