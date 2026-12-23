// SPDX-License-Identifier: GPL-3.0-or-later
//! Content views, 5-bit availability masks and the common D=512 block layout (ADR-0037 §3.1–3.2).
//!
//! Content views are `M = {Text, Struct, Layout, Code, Ocr}` in fixed order. They are not output
//! channels: a Layout view never sets `u_layout`, never changes `r` and never makes a node
//! Covered. `Ocr` is reserved in 0.7 and is never synthesized.

use std::fmt;
use std::sync::Arc;

use crate::error::ContentError;

/// Number of content views.
pub const VIEW_COUNT: usize = 5;
/// Common fused content dimension.
pub const COMMON_DIM: usize = 512;
/// 5-bit availability mask over [`View`].
pub type ViewMask = u8;
/// All five view bits (including reserved Ocr).
pub const ALL_VIEWS_MASK: ViewMask = 0x1f;
/// The four active 0.7 view bits (`Text|Struct|Layout|Code`).
pub const ACTIVE_VIEWS_MASK: ViewMask = 0x0f;
/// Fixed `(offset, dim)` block of each view in the D=512 common space.
pub const BLOCK: [(usize, usize); VIEW_COUNT] =
    [(0, 256), (256, 64), (320, 64), (384, 64), (448, 64)];
/// Block dimensions in view order.
pub const BLOCK_DIMS: [usize; VIEW_COUNT] = [256, 64, 64, 64, 64];

/// One content view (fixed order `Text=0..Ocr=4`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum View {
    /// Text content (name/description/leaf text), D=256.
    Text = 0,
    /// Structural tokens, D=64.
    Struct = 1,
    /// Text-free layout/geometry profile, D=64.
    Layout = 2,
    /// Code/Math symbol-preserving view, D=64.
    Code = 3,
    /// OCR, reserved in 0.7 (no vector).
    Ocr = 4,
}

impl View {
    /// Views in fixed bit order.
    pub const ALL: [View; VIEW_COUNT] = [
        View::Text,
        View::Struct,
        View::Layout,
        View::Code,
        View::Ocr,
    ];

    /// View index `0..5`.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Single-bit mask of this view.
    #[must_use]
    pub const fn bit(self) -> ViewMask {
        1u8 << (self as u8)
    }

    /// Block offset in the D=512 common space.
    #[must_use]
    pub const fn offset(self) -> usize {
        BLOCK[self.index()].0
    }

    /// Block dimension.
    #[must_use]
    pub const fn dim(self) -> usize {
        BLOCK[self.index()].1
    }

    /// Stable internal name used in diagnostics/goldens.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            View::Text => "text",
            View::Struct => "struct",
            View::Layout => "layout",
            View::Code => "code",
            View::Ocr => "ocr",
        }
    }
}

/// One validated node's available content views. Every present vector is unit-normalised in
/// `f64` fixed order and stored as `f32`; the mask bits match the `Some` slots exactly.
#[derive(Clone)]
pub struct ViewSet {
    mask: ViewMask,
    vectors: [Option<Arc<[f32]>>; VIEW_COUNT],
    /// `f64` norm of each stored vector in fixed order, matching `gorca_vector::norm_f64`.
    /// Precomputed once at construction so a query scan never re-normalises a candidate's
    /// cached vectors; absent views hold zero.
    norms: [f64; VIEW_COUNT],
}

impl fmt::Debug for ViewSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print vector payloads.
        f.debug_struct("ViewSet")
            .field("mask", &self.mask)
            .field("present", &self.present_counts())
            .finish_non_exhaustive()
    }
}

impl ViewSet {
    /// Validate and normalise a mask/vector set. The mask must be non-empty with high bits zero,
    /// each bit must match its `Some` slot, and every present vector must have the block
    /// dimension, finite values and a non-zero norm. Non-unit inputs are normalised in `f64`.
    ///
    /// # Errors
    /// [`ContentError::InvalidMask`], [`ContentError::InvalidVector`] or
    /// [`ContentError::NonFiniteVector`].
    pub fn new(
        mask: ViewMask,
        vectors: [Option<Arc<[f32]>>; VIEW_COUNT],
    ) -> Result<Self, ContentError> {
        if mask == 0 || mask & !ALL_VIEWS_MASK != 0 {
            return Err(ContentError::InvalidMask);
        }
        let mut out: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        let mut norms = [0.0f64; VIEW_COUNT];
        for (view, slot) in View::ALL.into_iter().zip(vectors) {
            let present = mask & view.bit() != 0;
            match (present, slot) {
                (false, None) => {}
                (false, Some(_)) | (true, None) => {
                    return Err(ContentError::InvalidVector(view));
                }
                (true, Some(raw)) => {
                    let normalised = normalise_view_vector(view, &raw)?;
                    norms[view.index()] = stored_norm(&normalised);
                    out[view.index()] = Some(normalised);
                }
            }
        }
        Ok(Self {
            mask,
            vectors: out,
            norms,
        })
    }

    /// Build a set from vectors that are already canonical f32 unit vectors from the feature
    /// encoders, sharing the supplied `Arc<[f32]>` without copying or re-normalising.
    ///
    /// Validation is the same mask/slot/dimension/finite/non-zero check as [`ViewSet::new`],
    /// plus a unit-norm check (f64 norm within `1e-3` of 1). Use this only for trusted encoder
    /// output; arbitrary vectors must go through [`ViewSet::new`].
    ///
    /// # Errors
    /// [`ContentError::InvalidMask`], [`ContentError::InvalidVector`] or
    /// [`ContentError::NonFiniteVector`].
    pub fn from_unit_shared(
        mask: ViewMask,
        vectors: [Option<Arc<[f32]>>; VIEW_COUNT],
    ) -> Result<Self, ContentError> {
        if mask == 0 || mask & !ALL_VIEWS_MASK != 0 {
            return Err(ContentError::InvalidMask);
        }
        let mut out: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        let mut norms = [0.0f64; VIEW_COUNT];
        for (view, slot) in View::ALL.into_iter().zip(vectors) {
            let present = mask & view.bit() != 0;
            match (present, slot) {
                (false, None) => {}
                (false, Some(_)) | (true, None) => {
                    return Err(ContentError::InvalidVector(view));
                }
                (true, Some(raw)) => {
                    if raw.len() != view.dim() {
                        return Err(ContentError::InvalidVector(view));
                    }
                    let norm = stored_norm(&raw);
                    if norm == 0.0 || !norm.is_finite() {
                        return Err(ContentError::NonFiniteVector);
                    }
                    if (norm - 1.0).abs() > 1e-3 {
                        return Err(ContentError::InvalidVector(view));
                    }
                    norms[view.index()] = norm;
                    out[view.index()] = Some(raw);
                }
            }
        }
        Ok(Self {
            mask,
            vectors: out,
            norms,
        })
    }

    /// Build a single-view set.
    ///
    /// # Errors
    /// Propagates [`ViewSet::new`] failures.
    pub fn single(view: View, vector: Arc<[f32]>) -> Result<Self, ContentError> {
        let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        vectors[view.index()] = Some(vector);
        Self::new(view.bit(), vectors)
    }

    /// Availability mask.
    #[must_use]
    pub const fn mask(&self) -> ViewMask {
        self.mask
    }

    /// Whether `view` is present.
    #[must_use]
    pub fn contains(&self, view: View) -> bool {
        self.mask & view.bit() != 0
    }

    /// Unit vector of `view`, if present.
    #[must_use]
    pub fn get(&self, view: View) -> Option<&[f32]> {
        self.vectors[view.index()].as_deref()
    }

    /// Stored vector and precomputed `f64` norm of `view`, if present.
    #[inline]
    #[must_use]
    pub(crate) fn slot(&self, view: View) -> Option<(&[f32], f64)> {
        if self.contains(view) {
            Some((
                self.vectors[view.index()].as_deref()?,
                self.norms[view.index()],
            ))
        } else {
            None
        }
    }

    /// Present views in fixed order with their vectors.
    pub fn iter(&self) -> impl Iterator<Item = (View, &[f32])> {
        View::ALL
            .into_iter()
            .filter_map(move |view| self.get(view).map(|v| (view, v)))
    }

    fn present_counts(&self) -> usize {
        View::ALL
            .into_iter()
            .filter(|view| self.contains(*view))
            .count()
    }
}

/// `f64` norm of a stored f32 vector, accumulated in fixed order like `gorca_vector::norm_f64`.
fn stored_norm(v: &[f32]) -> f64 {
    let mut sum_sq = 0.0f64;
    for &x in v {
        let xf = f64::from(x);
        sum_sq += xf * xf;
    }
    sum_sq.sqrt()
}

#[allow(clippy::cast_possible_truncation)] // f32 storage is the ADR-0002 VI-4 format
fn normalise_view_vector(view: View, raw: &[f32]) -> Result<Arc<[f32]>, ContentError> {
    if raw.len() != view.dim() {
        return Err(ContentError::InvalidVector(view));
    }
    let mut sum_sq = 0.0f64;
    for &x in raw {
        if !x.is_finite() {
            return Err(ContentError::NonFiniteVector);
        }
        let xf = f64::from(x);
        sum_sq += xf * xf;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return Err(ContentError::NonFiniteVector);
    }
    let mut out = Vec::with_capacity(raw.len());
    for &x in raw {
        out.push((f64::from(x) / norm) as f32);
    }
    Ok(out.into())
}
