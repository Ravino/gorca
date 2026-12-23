// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure SOM map contracts, bounded parameters and deterministic grid identifiers.

use smallvec::SmallVec;

/// Map contract version (`gorca.map.v1`).
pub const MAP_VERSION: &str = "gorca.map.v1";
/// SOM parameter version (`map.v1`, versioned sizing/annealing recipe).
pub const PARAMS_VERSION: &str = "map.v1";

/// Hard dimension bound (the fused content block space is D=512).
pub const MAX_DIM: usize = 512;
/// Hard item bound per map.
pub const MAX_ITEMS: usize = 65_536;
/// Smallest grid side.
pub const MIN_SIDE: usize = 4;
/// Largest grid side (8x8 = 64 cells).
pub const MAX_SIDE: usize = 8;
/// Default batch iterations.
pub const DEFAULT_ITERATIONS: u32 = 30;
/// Final neighbourhood sigma in cell units.
pub const FINAL_SIGMA: f32 = 0.5;
/// Grid sizing denominator from ADR-0039 §5.1: `side = clamp(round(sqrt(N/24)), 4, 8)`.
pub const ITEMS_PER_CELL_TARGET: usize = 24;
/// Minimum items for a useful map; below it the caller falls back to sections/list.
pub const MIN_MAP_ITEMS: usize = 12;
/// Minimum non-empty cells for a useful map; below it the caller uses a list.
pub const MIN_FILLED_CELLS: usize = 2;
/// Accounted RAM bound of one active content map (ADR-0039 §5.2): 2 MiB.
pub const MAX_MAP_BYTES: usize = 2 * 1024 * 1024;
/// Hysteresis threshold as a fraction of the median squared quantization error.
pub const HYSTERESIS_FRACTION: f64 = 0.25;
/// Default anchored sufficient-statistics weight `lambda = 0.1 * N / K`.
pub const ANCHOR_LAMBDA_PER_ITEM_CELL: f64 = 0.1;

/// Deterministically indexed grid cell (row-major, `row * cols + col`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct CellId(pub u16);

impl CellId {
    /// Raw row-major index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Row and column for a grid of `cols` columns.
    #[must_use]
    pub const fn row_col(self, cols: u8) -> (u8, u8) {
        let c = cols as u16;
        if c == 0 {
            return (0, 0);
        }
        ((self.0 / c) as u8, (self.0 % c) as u8)
    }
}

/// Rectangular grid shape.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct MapGrid {
    rows: u8,
    cols: u8,
}

impl MapGrid {
    /// Validate a rectangular grid (`1..=MAX_SIDE` on each side).
    ///
    /// # Errors
    /// Returns a map error when a side is zero or exceeds [`MAX_SIDE`].
    pub fn new(rows: u8, cols: u8) -> Result<Self, crate::MapError> {
        let max = u8::try_from(MAX_SIDE).unwrap_or(u8::MAX);
        if rows == 0 || cols == 0 || rows > max || cols > max {
            return Err(crate::MapError::InvalidDim {
                dim: usize::from(rows).max(usize::from(cols)),
            });
        }
        Ok(Self { rows, cols })
    }

    /// Grid side chosen for `items` by the versioned `map.v1` rule.
    #[must_use]
    pub fn side_for_items(items: usize) -> u8 {
        let scaled = (items as f64) / (ITEMS_PER_CELL_TARGET as f64);
        let rounded = scaled.sqrt().round();
        let bounded = rounded.clamp(MIN_SIDE as f64, MAX_SIDE as f64);
        // The clamp bounds the value to 4..=8, so the cast is exact and lossless.
        bounded as u8
    }

    /// Square grid for `items`.
    #[must_use]
    pub fn square_for_items(items: usize) -> Self {
        let side = Self::side_for_items(items);
        Self {
            rows: side,
            cols: side,
        }
    }

    /// Number of rows.
    #[must_use]
    pub const fn rows(self) -> u8 {
        self.rows
    }

    /// Number of columns.
    #[must_use]
    pub const fn cols(self) -> u8 {
        self.cols
    }

    /// Total cells (rows x cols).
    #[must_use]
    pub const fn cell_count(self) -> usize {
        (self.rows as usize) * (self.cols as usize)
    }

    /// Cell id at row and column, or `None` when out of range.
    #[must_use]
    pub const fn cell(self, row: u8, col: u8) -> Option<CellId> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        Some(CellId((row as u16) * (self.cols as u16) + col as u16))
    }

    /// Row and column of a cell id.
    #[must_use]
    pub const fn row_col(self, cell: CellId) -> (u8, u8) {
        cell.row_col(self.cols)
    }

    /// Grid Euclidean distance between two cells (in cell units).
    #[must_use]
    pub fn grid_distance(self, a: CellId, b: CellId) -> f32 {
        let (ar, ac) = self.row_col(a);
        let (br, bc) = self.row_col(b);
        let dr = f32::from(ar) - f32::from(br);
        let dc = f32::from(ac) - f32::from(bc);
        (dr * dr + dc * dc).sqrt()
    }
}

/// Movement direction on the rectangular map grid (0.9 `Mode::Map` seam).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MapDir {
    /// Previous column.
    Left,
    /// Next column.
    Right,
    /// Previous row.
    Up,
    /// Next row.
    Down,
}

/// Zoom path of cell ids (bounded to the ADR-0002 §8 nesting depth).
pub type MapPath = SmallVec<[CellId; 3]>;

/// Arithmetic profile of a SOM operation (ADR-0039 §3.6).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ArithmeticProfile {
    /// Canonical deterministic scalar profile used for goldens and fixtures.
    #[default]
    Canonical,
    /// Runtime profile: bounded `gorca-cpu` kernels for BMU cost vectors, deterministic tie
    /// rules, same parameter version.
    Runtime,
}

/// Versioned SOM algorithm parameters. Defaults are `map.v1`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MapParams {
    /// Batch iterations.
    pub iterations: u32,
    /// Initial Gaussian sigma in cell units (`side / 2` when `None`).
    pub initial_sigma: Option<f32>,
    /// Final Gaussian sigma in cell units.
    pub final_sigma: f32,
    /// Power-iteration steps for the two deterministic PCA axes.
    pub pca_iterations: u32,
    /// Minimum items for the map surface.
    pub min_items: usize,
    /// Minimum non-empty cells for the map surface.
    pub min_filled_cells: usize,
}

impl MapParams {
    /// Versioned defaults from ADR-0039 §5.1.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            iterations: DEFAULT_ITERATIONS,
            initial_sigma: None,
            final_sigma: FINAL_SIGMA,
            pca_iterations: 24,
            min_items: MIN_MAP_ITEMS,
            min_filled_cells: MIN_FILLED_CELLS,
        }
    }

    /// Validate parameter bounds.
    ///
    /// # Errors
    /// Returns [`crate::MapError::InvalidDim`] for invalid iterations/sigma settings.
    pub fn validate(&self) -> Result<(), crate::MapError> {
        if self.iterations == 0
            || self.iterations > 1024
            || self.pca_iterations == 0
            || self.pca_iterations > 256
            || !self.final_sigma.is_finite()
            || self.final_sigma <= 0.0
            || self.min_items < MIN_FILLED_CELLS
        {
            return Err(crate::MapError::InvalidDim {
                dim: self.iterations as usize,
            });
        }
        Ok(())
    }
}

impl Default for MapParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// Why a scope has no SOM surface. Each variant maps to an explicit fallback; never an error
/// without an alternative.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MapFallback {
    /// No eligible items.
    Empty,
    /// Too few items for a mostly filled grid.
    SmallData {
        /// Available items.
        items: usize,
        /// Minimum required.
        minimum: usize,
    },
    /// Zero variance or rank below two axes.
    Degenerate,
    /// The trained grid filled fewer than the minimum number of cells.
    TooFewCells {
        /// Filled cells.
        filled: usize,
        /// Minimum required.
        minimum: usize,
    },
}

impl MapFallback {
    /// Stable diagnostics name (no user text).
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            MapFallback::Empty => "empty",
            MapFallback::SmallData { .. } => "small-data",
            MapFallback::Degenerate => "degenerate",
            MapFallback::TooFewCells { .. } => "few-cells",
        }
    }
}

/// Outcome of a batch SOM build.
#[derive(Clone, Debug)]
pub enum BuildOutcome {
    /// A useful map.
    Ready(Box<crate::som::SomMap>),
    /// An explicit structural/list fallback.
    Fallback(MapFallback),
}

/// Quality and stability metrics of one map (diagnostics/tests only; never spoken).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MapMetrics {
    /// Mean Euclidean quantization error `mean ||x - W_bmu||`.
    pub qe: f64,
    /// Median squared quantization error used by the hysteresis threshold.
    pub median_qe2: f64,
    /// Standard topographic error fraction (BMU and second BMU not adjacent).
    pub topographic_error: f64,
    /// Fraction of empty cells.
    pub empty_fraction: f64,
    /// Maximum cell load divided by mean load.
    pub max_load_ratio: f64,
    /// Number of non-empty cells.
    pub filled_cells: u32,
    /// Total cells in the grid.
    pub total_cells: u32,
    /// Number of mapped items.
    pub items: u32,
}

/// Non-text explanation record of one cell (ADR-0039 LC-6). Contains identity, counts and a
/// distance bucket only; never raw content or scores.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CellExplanation {
    /// Stable implementation/version label (`gorca.map.v1`).
    pub version: &'static str,
    /// Cell id.
    pub cell: CellId,
    /// Row.
    pub row: u8,
    /// Column.
    pub col: u8,
    /// Number of members.
    pub member_count: u32,
    /// Nearest-member distance bucket (quantized 0..=15; 15 means far/empty).
    pub distance_bucket: u8,
    /// Parameter version.
    pub params_version: &'static str,
}

impl CellExplanation {
    /// Stable diagnostics code for a distance bucket without speaking a score.
    #[must_use]
    pub const fn distance_bucket_code(self) -> &'static str {
        match self.distance_bucket {
            0 => "near",
            1..=3 => "close",
            4..=7 => "mid",
            8..=14 => "far",
            _ => "none",
        }
    }
}
