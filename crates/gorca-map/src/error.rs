// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed fail-closed errors of the pure SOM map layer.

use crate::{MAX_DIM, MAX_ITEMS};

/// Errors of the pure map layer. Invalid input or cancellation fails closed; no partial map is
/// returned.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum MapError {
    /// A vector dimension is zero or above the hard bound.
    #[error("map dimension {dim} out of range 1..={MAX_DIM}")]
    InvalidDim {
        /// Rejected dimension.
        dim: usize,
    },
    /// More items than a single map may hold.
    #[error("map item count {items} exceeds bound {MAX_ITEMS}")]
    TooManyItems {
        /// Rejected item count.
        items: usize,
    },
    /// Flat vector storage length is not a multiple of the dimension.
    #[error("vector buffer length {len} does not match dimension {dim}")]
    ShapeMismatch {
        /// Buffer length.
        len: usize,
        /// Row dimension.
        dim: usize,
    },
    /// An input value was NaN or infinite.
    #[error("non-finite vector value at item {item} component {component}")]
    NonFinite {
        /// Item index.
        item: usize,
        /// Component index.
        component: usize,
    },
    /// A map index or cell id was out of range.
    #[error("map index {index} out of range 0..{len}")]
    OutOfRange {
        /// Requested index.
        index: usize,
        /// Number of valid entries.
        len: usize,
    },
    /// Update correspondence reused an old item or referenced an out-of-range old item.
    #[error("invalid update correspondence at new item {item}")]
    InvalidCorrespondence {
        /// New item index.
        item: usize,
    },
    /// Updating a map with an incompatible dimension, grid or previous item set.
    #[error("map update shape mismatch")]
    IncompatibleUpdate,
    /// Build or update was cancelled cooperatively.
    #[error("map build cancelled")]
    Cancelled,
    /// The map would exceed its accounted byte budget.
    #[error("map memory {bytes} exceeds budget {budget}")]
    OverBudget {
        /// Estimated bytes.
        bytes: usize,
        /// Hard budget.
        budget: usize,
    },
    /// An update left too few non-empty cells for a useful map.
    #[error("map update filled {filled} cells, below minimum {minimum}")]
    InsufficientCells {
        /// Filled cells.
        filled: usize,
        /// Minimum required.
        minimum: usize,
    },
}
