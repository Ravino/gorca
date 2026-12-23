// SPDX-License-Identifier: GPL-3.0-or-later
//! Flat finite f32 item vectors used by the SOM build and update paths.

use gorca_vector::norm_f64;

use crate::error::MapError;

/// Flat row-major item vectors (`count = data.len() / dim`). Validation happens once on
/// construction and again in each build/update entry point so callers cannot bypass bounds.
#[derive(Clone, Debug, PartialEq)]
pub struct Vectors {
    dim: usize,
    data: Vec<f32>,
}

impl Vectors {
    /// Construct from flat row-major data, validating shape, bounds and finiteness.
    ///
    /// # Errors
    /// [`MapError::InvalidDim`], [`MapError::TooManyItems`], [`MapError::ShapeMismatch`] or
    /// [`MapError::NonFinite`].
    pub fn from_flat(dim: usize, data: Vec<f32>) -> Result<Self, MapError> {
        validate_dim(dim)?;
        if !data.len().is_multiple_of(dim) {
            return Err(MapError::ShapeMismatch {
                len: data.len(),
                dim,
            });
        }
        validate_items(data.len() / dim)?;
        for (index, &value) in data.iter().enumerate() {
            if !value.is_finite() {
                return Err(MapError::NonFinite {
                    item: index / dim,
                    component: index % dim,
                });
            }
        }
        Ok(Self { dim, data })
    }

    /// Construct from rows, each of length `dim`.
    ///
    /// # Errors
    /// The same bounds as [`Vectors::from_flat`], plus a shape error for ragged rows.
    pub fn from_rows(dim: usize, rows: &[Vec<f32>]) -> Result<Self, MapError> {
        validate_dim(dim)?;
        validate_items(rows.len())?;
        let mut data = Vec::with_capacity(rows.len().saturating_mul(dim));
        for row in rows {
            if row.len() != dim {
                return Err(MapError::ShapeMismatch {
                    len: row.len(),
                    dim,
                });
            }
            data.extend_from_slice(row);
        }
        Self::from_flat(dim, data)
    }

    /// Empty vector storage of the given dimension.
    ///
    /// # Errors
    /// [`MapError::InvalidDim`].
    pub fn empty(dim: usize) -> Result<Self, MapError> {
        validate_dim(dim)?;
        Ok(Self {
            dim,
            data: Vec::new(),
        })
    }

    /// Row dimension.
    #[must_use]
    pub const fn dim(&self) -> usize {
        self.dim
    }

    /// Number of items.
    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len() / self.dim
    }

    /// Whether no items are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Flat row-major data slice.
    #[must_use]
    pub(crate) fn data(&self) -> &[f32] {
        &self.data
    }

    /// One item slice, or `None` when the index is out of range.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<&[f32]> {
        let start = index.checked_mul(self.dim)?;
        self.data.get(start..start.checked_add(self.dim)?)
    }

    /// f64 Euclidean norm of one item (0 for out-of-range).
    #[must_use]
    pub fn norm(&self, index: usize) -> f64 {
        self.row(index).map_or(0.0, norm_f64)
    }

    /// Validate all invariants again; cheap enough for external entry points.
    pub(crate) fn validate(&self) -> Result<(), MapError> {
        validate_dim(self.dim)?;
        if !self.data.len().is_multiple_of(self.dim) {
            return Err(MapError::ShapeMismatch {
                len: self.data.len(),
                dim: self.dim,
            });
        }
        validate_items(self.len())?;
        for (index, &value) in self.data.iter().enumerate() {
            if !value.is_finite() {
                return Err(MapError::NonFinite {
                    item: index / self.dim,
                    component: index % self.dim,
                });
            }
        }
        Ok(())
    }
}

/// Validate a map vector dimension.
pub(crate) fn validate_dim(dim: usize) -> Result<(), MapError> {
    if dim == 0 || dim > crate::MAX_DIM {
        return Err(MapError::InvalidDim { dim });
    }
    Ok(())
}

/// Validate a map item count.
pub(crate) fn validate_items(items: usize) -> Result<(), MapError> {
    if items > crate::MAX_ITEMS {
        return Err(MapError::TooManyItems { items });
    }
    Ok(())
}
