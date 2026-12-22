// SPDX-License-Identifier: GPL-3.0-or-later
//! `D(A)` and task metrics (ADR-0036 §3.10), evaluation only.
//!
//! Thesis Eq. (8) (pp. 49–50):
//! `delta_i = (a_i - a_i,max) / (a_i,max - a_i,min)`, `D(A) = sqrt(sum_i w_i delta_i^2)`,
//! `sum_i w_i = 1`, `A = (ILT, IRS, FASR, SCI, MRE)`. Boundaries and weights are explicit
//! evaluation config (never baked thesis numbers); Table 4 effect sizes are not used as
//! targets. `D(A)` is a reporting metric: never runtime, never used to rank nodes or configure
//! the field, and NASA-TLX is reported separately. This module is not part of the field math;
//! it uses `f64` because the thesis metric is a Euclidean norm.

use std::fmt;

/// Number of metrics in `A`.
pub const EVAL_METRIC_COUNT: usize = 5;

/// Task metrics of the dissertation study (ADR-0036 §3.10).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum EvalMetric {
    /// Interface learning time (minutes, lower better).
    Ilt,
    /// Item retrieval speed (seconds, lower better).
    Irs,
    /// Fragment access success rate (ratio, higher better).
    Fasr,
    /// Structural comprehension index (ratio, higher better).
    Sci,
    /// 7-day material retention estimate (ratio, higher better).
    Mre,
}

impl EvalMetric {
    /// Metrics in `A` order.
    pub const ALL: [EvalMetric; EVAL_METRIC_COUNT] = [
        EvalMetric::Ilt,
        EvalMetric::Irs,
        EvalMetric::Fasr,
        EvalMetric::Sci,
        EvalMetric::Mre,
    ];

    /// Stable name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            EvalMetric::Ilt => "ilt",
            EvalMetric::Irs => "irs",
            EvalMetric::Fasr => "fasr",
            EvalMetric::Sci => "sci",
            EvalMetric::Mre => "mre",
        }
    }
}

/// Measured task values; NASA-TLX (0–100, lower better) is reported separately.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TaskMetrics {
    pub ilt: f64,
    pub irs: f64,
    pub fasr: f64,
    pub sci: f64,
    pub mre: f64,
    pub nasa_tlx: Option<f64>,
}

impl TaskMetrics {
    /// Value of one metric.
    #[must_use]
    pub const fn value(&self, metric: EvalMetric) -> f64 {
        match metric {
            EvalMetric::Ilt => self.ilt,
            EvalMetric::Irs => self.irs,
            EvalMetric::Fasr => self.fasr,
            EvalMetric::Sci => self.sci,
            EvalMetric::Mre => self.mre,
        }
    }
}

/// Explicit boundary of one metric: `best` (`a_max` in the thesis notation, `D = 0`) and
/// `boundary` (`a_min`, the acceptability boundary, `D = 1`); either may be numerically larger
/// depending on the metric direction (e.g. ILT best 8, boundary 14; FASR best 0.84, boundary
/// 0.62). Values beyond either end are flagged out of range, never clipped.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MetricBoundary {
    pub metric: EvalMetric,
    pub best: f64,
    pub boundary: f64,
}

/// Evaluation config: explicit boundaries and weights (`sum w_i = 1`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EvalConfig {
    boundaries: [MetricBoundary; EVAL_METRIC_COUNT],
    weights: [f64; EVAL_METRIC_COUNT],
}

/// Invalid evaluation config or non-finite metric value.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EvalError {
    NonFinite,
    DegenerateBoundary,
    NegativeWeight,
    BadWeightSum,
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvalError::NonFinite => f.write_str("non-finite value in evaluation config or metrics"),
            EvalError::DegenerateBoundary => {
                f.write_str("metric best and boundary must be finite and different")
            }
            EvalError::NegativeWeight => f.write_str("metric weight must be non-negative"),
            EvalError::BadWeightSum => f.write_str("metric weights must sum to 1"),
        }
    }
}

impl std::error::Error for EvalError {}

impl EvalConfig {
    /// Equal weights (`0.2` each) with explicit per-metric boundaries.
    pub fn equal_weights(
        boundaries: [MetricBoundary; EVAL_METRIC_COUNT],
    ) -> Result<EvalConfig, EvalError> {
        EvalConfig::with_weights(boundaries, [0.2; EVAL_METRIC_COUNT])
    }

    /// Explicit weights; validates finite boundaries/weights, non-degenerate boundaries and
    /// `sum w = 1` (within `1e-9`).
    pub fn with_weights(
        boundaries: [MetricBoundary; EVAL_METRIC_COUNT],
        weights: [f64; EVAL_METRIC_COUNT],
    ) -> Result<EvalConfig, EvalError> {
        let mut sum = 0.0f64;
        for b in &boundaries {
            if !b.best.is_finite() || !b.boundary.is_finite() {
                return Err(EvalError::NonFinite);
            }
            if (b.best - b.boundary).abs() <= f64::EPSILON {
                return Err(EvalError::DegenerateBoundary);
            }
        }
        for &w in &weights {
            if !w.is_finite() {
                return Err(EvalError::NonFinite);
            }
            if w < 0.0 {
                return Err(EvalError::NegativeWeight);
            }
            sum += w;
        }
        if (sum - 1.0).abs() > 1e-9 {
            return Err(EvalError::BadWeightSum);
        }
        Ok(EvalConfig {
            boundaries,
            weights,
        })
    }

    /// Configured boundaries.
    #[must_use]
    pub const fn boundaries(&self) -> &[MetricBoundary; EVAL_METRIC_COUNT] {
        &self.boundaries
    }

    /// Configured weights.
    #[must_use]
    pub const fn weights(&self) -> &[f64; EVAL_METRIC_COUNT] {
        &self.weights
    }
}

/// One normalized metric term of `D(A)`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MetricDeviation {
    pub metric: EvalMetric,
    pub value: f64,
    /// Oriented normalized deviation: `(value - best) / (boundary - best)`; 0 at best, 1 at
    /// the boundary, > 1 when worse than the boundary, < 0 when better than best.
    pub deviation: f64,
    pub weight: f64,
    /// True when `deviation` lies outside `[0, 1]` (no silent clipping).
    pub out_of_range: bool,
}

/// Result of `D(A)`: Euclidean norm of weighted deviations, with per-metric terms.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DaResult {
    pub d: f64,
    /// True when any metric term is outside the normalized interval.
    pub out_of_range: bool,
    pub terms: [MetricDeviation; EVAL_METRIC_COUNT],
}

/// Evaluate `D(A)` (ADR-0036 §3.10). No clipping: a value worse than the boundary yields
/// `D > 1` and `out_of_range = true`.
pub fn evaluate_da(config: &EvalConfig, metrics: &TaskMetrics) -> Result<DaResult, EvalError> {
    let mut terms = [MetricDeviation {
        metric: EvalMetric::Ilt,
        value: 0.0,
        deviation: 0.0,
        weight: 0.0,
        out_of_range: false,
    }; EVAL_METRIC_COUNT];
    let mut sum_sq = 0.0f64;
    let mut any_out = false;
    for (i, boundary) in config.boundaries.iter().enumerate() {
        let value = metrics.value(boundary.metric);
        if !value.is_finite() {
            return Err(EvalError::NonFinite);
        }
        let weight = config.weights[i];
        // Magnitude equals |(a - a_max)/(a_max - a_min)| from Eq. (8); the orientation makes
        // the normalized interval [0, 1] run from best (0) to boundary (1) for either metric
        // direction, with the same squared term.
        let deviation = (value - boundary.best) / (boundary.boundary - boundary.best);
        let out_of_range = deviation < 0.0 || deviation > 1.0;
        any_out |= out_of_range;
        sum_sq += weight * deviation * deviation;
        terms[i] = MetricDeviation {
            metric: boundary.metric,
            value,
            deviation,
            weight,
            out_of_range,
        };
    }
    Ok(DaResult {
        d: sum_sq.sqrt(),
        out_of_range: any_out,
        terms,
    })
}
