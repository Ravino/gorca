// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic `gru.v1` recurrent experience model (ADR-0039 §4.3, `exp.gru.v1`).
//!
//! Frozen architecture and arithmetic: ten field-embedding tables form a 48-dim input, a GRU
//! with `h = 32` (default) or `h = 64` produces a hidden state, and a closed 48-slot candidate
//! head scores the caller's masked candidates. Initialisation, forward, truncated BPTT, Adam,
//! validation guard and explain attribution follow `tools/research/experience/model_reference.py`
//! bit-for-bit on the canonical portable profile.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::sync::Arc;

use gorca_cpu::specs::{
    dot_portable, exp_portable, matvec_portable, sigmoid_portable, softmax_masked_portable,
    tanh_portable,
};
use smallvec::SmallVec;

use crate::context::ContextFeatures;
use crate::error::ExpError;
use crate::features::{
    FEATURE_FIELDS, FIELD_DIMS, FIELD_EMBED_OFFSETS, FIELD_OFFSETS, FIELD_ORDER, FIELD_ROWS,
    FeatureIndices, MAX_CANDIDATES, MODEL_INPUT_DIM, MODEL_VOCAB, command_of_slot,
    context_feature_indices, slot_of_command,
};
use crate::heuristics::PRIOR_MILLI;
use crate::types::{
    CmdCode, ExperiencePolicy, ExplainItem, ExplainRecord, FeatureAttribution, ModelExplain,
    PolicyId, PolicyVersion, Prediction, REASON_MODEL, REASON_PRIOR,
};

/// Stable policy id.
pub const MODEL_POLICY_ID: &str = "gru.v1";
/// Table/feature version recorded in explain/checkpoints.
pub const MODEL_TABLE_VERSION: &str = "exp.gru.v1";
/// Feature/model schema version.
pub const MODEL_SCHEMA: u16 = 1;
/// Default hidden size.
pub const DEFAULT_HIDDEN: usize = 32;
/// Maximum configurable hidden size.
pub const MAX_HIDDEN: usize = 64;
/// Input dimension (sum of the ten embedding widths).
pub const INPUT_DIM: usize = MODEL_INPUT_DIM;
/// Closed vocabulary size.
pub const VOCAB_SIZE: usize = MODEL_VOCAB;
/// Deterministic initialisation seed (`"gorca-ex"`).
pub const DEFAULT_SEED: u64 = 0x676F_7263_612D_6578;
/// Deterministic replay sampler seed (`"gorca-tr"`).
pub const TRAIN_SEED: u64 = 0x676F_7263_612D_7472;
/// Uniform initialisation bound (`[-0.1, 0.1)`).
pub const INIT_BOUND: f32 = 0.1;
/// Cold-start shrinkage constant `k` in `w = n / (n + k)`.
pub const MODEL_SHRINK_K: u64 = 256;
/// Minimum observed transitions before the model becomes ready.
pub const MODEL_MIN_EVENTS: u64 = 256;
/// Explain/score display scale (not spoken).
pub const MODEL_MILLI_SCALE: i32 = 10_000;
/// Parameter safety bound for loaded checkpoints.
pub const MODEL_PARAM_ABS_MAX: f32 = 1_000_000.0;
/// Trained learning rate (`exp.gru.v1`).
pub const LEARNING_RATE: f32 = 0.01;

/// Number of parameter sections of the frozen layout.
pub const SECTION_COUNT: usize = 21;
/// Embedding parameter count (the ten field tables).
pub const FIELD_EMBED_PARAMS: usize = 1676;

/// Frozen parameter section names in flat order.
pub const SECTION_NAMES: [&str; SECTION_COUNT] = [
    "E_mode",
    "E_role",
    "E_depth",
    "E_prev_cmd",
    "E_prev_outcome",
    "E_status",
    "E_landmark",
    "E_channel",
    "E_dwell",
    "E_item_class",
    "W_z",
    "W_r",
    "W_n",
    "U_z",
    "U_r",
    "U_n",
    "b_z",
    "b_r",
    "b_n",
    "C_emb",
    "C_bias",
];

/// One parameter section (`rows x cols`, flat row-major).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Section {
    /// Frozen name.
    pub name: &'static str,
    /// Rows.
    pub rows: usize,
    /// Columns.
    pub cols: usize,
    /// Flat parameter offset.
    pub offset: usize,
}

impl Section {
    /// Element count.
    #[must_use]
    pub const fn size(&self) -> usize {
        self.rows * self.cols
    }
}

/// Validated model configuration recorded in the checkpoint.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GruConfig {
    hidden: u16,
    input_dim: u16,
    vocab: u16,
}

impl Default for GruConfig {
    fn default() -> Self {
        Self {
            hidden: u16::try_from(DEFAULT_HIDDEN).unwrap_or(32),
            input_dim: u16::try_from(INPUT_DIM).unwrap_or(48),
            vocab: u16::try_from(VOCAB_SIZE).unwrap_or(48),
        }
    }
}

impl GruConfig {
    /// Build a default configuration with an explicit hidden size (32 or 64).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for an unsupported hidden size.
    pub fn for_hidden(hidden: u16) -> Result<Self, ExpError> {
        Self::from_parts(hidden, 48, 48)
    }

    /// Validate an explicit configuration triple.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if hidden is not 32/64 or input/vocab differ from the
    /// frozen schema.
    pub fn from_parts(hidden: u16, input_dim: u16, vocab: u16) -> Result<Self, ExpError> {
        if hidden != 32 && hidden != 64 {
            return Err(ExpError::ModelInvalid("hidden size must be 32 or 64"));
        }
        if usize::from(input_dim) != INPUT_DIM || usize::from(vocab) != VOCAB_SIZE {
            return Err(ExpError::ModelInvalid(
                "input/vocabulary dimension mismatch",
            ));
        }
        Ok(Self {
            hidden,
            input_dim,
            vocab,
        })
    }

    /// Configured hidden size.
    #[must_use]
    pub const fn hidden(&self) -> u16 {
        self.hidden
    }

    /// Hidden size as `usize`.
    #[must_use]
    pub const fn hidden_usize(&self) -> usize {
        self.hidden as usize
    }

    /// Input dimension.
    #[must_use]
    pub const fn input_dim(&self) -> u16 {
        self.input_dim
    }

    /// Vocabulary size.
    #[must_use]
    pub const fn vocab(&self) -> u16 {
        self.vocab
    }

    /// Flat parameter count.
    #[must_use]
    pub const fn param_count(&self) -> usize {
        param_count_usize(self.hidden as usize)
    }

    /// Flat parameter layout.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for an invalid configuration.
    pub fn layout(&self) -> Result<ParamLayout, ExpError> {
        ParamLayout::new(self.hidden_usize())
    }
}

const fn param_count_usize(hidden: usize) -> usize {
    FIELD_EMBED_PARAMS
        + 3 * hidden * INPUT_DIM
        + 3 * hidden * hidden
        + 3 * hidden
        + VOCAB_SIZE * hidden
        + VOCAB_SIZE
}

/// Flat parameter layout for one hidden size.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParamLayout {
    /// Hidden size.
    pub hidden: usize,
    /// Sections in canonical flat order.
    pub sections: Vec<Section>,
    /// Total parameter count.
    pub count: usize,
}

impl ParamLayout {
    /// Build the layout for hidden size 32 or 64.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for another hidden size.
    pub fn new(hidden: usize) -> Result<Self, ExpError> {
        if hidden != 32 && hidden != 64 {
            return Err(ExpError::ModelInvalid("hidden size must be 32 or 64"));
        }
        let mut sections = Vec::with_capacity(SECTION_COUNT);
        let mut offset = 0usize;
        for fi in 0..FEATURE_FIELDS {
            let rows = FIELD_ROWS[fi];
            let cols = FIELD_DIMS[fi];
            sections.push(Section {
                name: SECTION_NAMES[fi],
                rows,
                cols,
                offset,
            });
            offset += rows * cols;
        }
        for gate in 0..3 {
            sections.push(Section {
                name: SECTION_NAMES[10 + gate],
                rows: hidden,
                cols: INPUT_DIM,
                offset,
            });
            offset += hidden * INPUT_DIM;
        }
        for gate in 0..3 {
            sections.push(Section {
                name: SECTION_NAMES[13 + gate],
                rows: hidden,
                cols: hidden,
                offset,
            });
            offset += hidden * hidden;
        }
        for gate in 0..3 {
            sections.push(Section {
                name: SECTION_NAMES[16 + gate],
                rows: hidden,
                cols: 1,
                offset,
            });
            offset += hidden;
        }
        sections.push(Section {
            name: SECTION_NAMES[19],
            rows: VOCAB_SIZE,
            cols: hidden,
            offset,
        });
        offset += VOCAB_SIZE * hidden;
        sections.push(Section {
            name: SECTION_NAMES[20],
            rows: VOCAB_SIZE,
            cols: 1,
            offset,
        });
        offset += VOCAB_SIZE;
        debug_assert_eq!(sections.len(), SECTION_COUNT);
        debug_assert_eq!(offset, param_count_usize(hidden));
        Ok(Self {
            hidden,
            sections,
            count: offset,
        })
    }

    /// Offset of a named section.
    #[must_use]
    pub fn offset(&self, name: &str) -> Option<usize> {
        self.sections
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.offset)
    }
}

/// SplitMix64 generator used for deterministic initialisation and replay sampling.
#[derive(Copy, Clone, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Seed the generator.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Next 64-bit output (also advances the internal state).
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// One deterministic signed uniform draw in `[-bound, +bound)`.
    pub fn next_signed(&mut self, bound: f32) -> f32 {
        let z = self.next_u64();
        let u24 = (z >> 40) & 0x00FF_FFFF;
        let unit = (u24 as f32) * (1.0_f32 / 8_388_608.0_f32) - 1.0_f32;
        unit * bound
    }
}

/// Deterministic parameter initialisation for `hidden` with `seed`.
#[must_use]
pub fn init_params(hidden: usize, seed: u64) -> Vec<f32> {
    let count = param_count_usize(hidden);
    let mut theta = vec![0.0_f32; count];
    let mut rng = SplitMix64::new(seed);
    // RANDOM_SECTIONS: ten embeddings, W_z/r/n, U_z/r/n, C_emb, in flat order.
    let random_ranges = [(0usize, 0usize, FIELD_EMBED_PARAMS), (0, 0, 0)];
    let _ = random_ranges;
    let mut offset = 0usize;
    for fi in 0..FEATURE_FIELDS {
        let len = FIELD_ROWS[fi] * FIELD_DIMS[fi];
        for i in 0..len {
            theta[offset + i] = rng.next_signed(INIT_BOUND);
        }
        offset += len;
    }
    let w_len = hidden * INPUT_DIM;
    for _ in 0..3 {
        for i in 0..w_len {
            theta[offset + i] = rng.next_signed(INIT_BOUND);
        }
        offset += w_len;
    }
    let u_len = hidden * hidden;
    for _ in 0..3 {
        for i in 0..u_len {
            theta[offset + i] = rng.next_signed(INIT_BOUND);
        }
        offset += u_len;
    }
    // Biases b_z/b_r/b_n and C_bias stay zero; C_emb is random.
    offset += 3 * hidden;
    let c_len = VOCAB_SIZE * hidden;
    for i in 0..c_len {
        theta[offset + i] = rng.next_signed(INIT_BOUND);
    }
    debug_assert_eq!(offset + c_len + VOCAB_SIZE, count);
    theta
}

/// Backward cache of one GRU step (stack sized for h <= 64).
#[derive(Clone, Debug)]
pub struct GruCache {
    /// Input vector.
    pub x: [f32; INPUT_DIM],
    /// Previous hidden state.
    pub h_prev: [f32; MAX_HIDDEN],
    /// Update gate.
    pub z: [f32; MAX_HIDDEN],
    /// Reset gate.
    pub r: [f32; MAX_HIDDEN],
    /// Candidate hidden state.
    pub n: [f32; MAX_HIDDEN],
    /// `r * h_prev`.
    pub rh: [f32; MAX_HIDDEN],
    /// New hidden state.
    pub h: [f32; MAX_HIDDEN],
}

/// Trained model parameters + Adam state (also the serializable `ModelState`).
#[derive(Clone, Debug)]
pub struct ModelState {
    /// Validated configuration.
    pub config: GruConfig,
    /// Initialisation seed (not persisted; informational).
    pub seed: u64,
    /// Number of replay transitions observed by the runtime.
    pub observations: u64,
    /// Completed Adam updates.
    pub adam_step: u64,
    /// Adam bias-correction powers.
    pub b1_pow: f32,
    /// Adam bias-correction powers.
    pub b2_pow: f32,
    /// Whether the model is enabled (rollback/guard disables it for the session).
    pub enabled: bool,
    /// Flat parameter vector in frozen layout order.
    pub params: Vec<f32>,
    /// First Adam moment.
    pub adam_m: Vec<f32>,
    /// Second Adam moment.
    pub adam_v: Vec<f32>,
}

/// Alias matching the public `GruModel` name of the 0.9a contract.
pub type GruModel = ModelState;

impl ModelState {
    /// Fresh deterministic model with zero Adam moments.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if the configuration is invalid.
    pub fn fresh(config: GruConfig, seed: u64) -> Result<Self, ExpError> {
        let count = config.param_count();
        let state = Self {
            config,
            seed,
            observations: 0,
            adam_step: 0,
            b1_pow: 1.0,
            b2_pow: 1.0,
            enabled: true,
            params: init_params(config.hidden_usize(), seed),
            adam_m: vec![0.0; count],
            adam_v: vec![0.0; count],
        };
        state.validate()?;
        Ok(state)
    }

    /// Build a fresh model (alias of [`Self::fresh`]).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if the configuration is invalid.
    pub fn new(config: GruConfig, seed: u64) -> Result<Self, ExpError> {
        Self::fresh(config, seed)
    }

    /// Parameter count.
    #[must_use]
    pub fn param_count(&self) -> usize {
        self.config.param_count()
    }

    /// Adam moment count (first + second).
    #[must_use]
    pub fn adam_moment_count(&self) -> usize {
        self.param_count().saturating_mul(2)
    }

    /// Parameter layout of this model.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if the configuration is invalid.
    pub fn layout(&self) -> Result<ParamLayout, ExpError> {
        self.config.layout()
    }

    /// Configuration reference.
    #[must_use]
    pub fn config(&self) -> &GruConfig {
        &self.config
    }

    /// Hidden size.
    #[must_use]
    pub fn hidden(&self) -> usize {
        self.config.hidden_usize()
    }

    /// Validate dimensions, lengths, finiteness and bounds (fail closed).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] or [`ExpError::NonFinite`].
    pub fn validate(&self) -> Result<(), ExpError> {
        let _ = GruConfig::from_parts(
            self.config.hidden(),
            self.config.input_dim(),
            self.config.vocab(),
        )?;
        let count = self.param_count();
        if self.params.len() != count || self.adam_m.len() != count || self.adam_v.len() != count {
            return Err(ExpError::ModelInvalid("parameter vector length mismatch"));
        }
        for (name, vec) in [
            ("params", &self.params),
            ("adam_m", &self.adam_m),
            ("adam_v", &self.adam_v),
        ] {
            for v in vec {
                if !v.is_finite() {
                    return Err(ExpError::NonFinite);
                }
                if v.abs() > MODEL_PARAM_ABS_MAX {
                    return Err(ExpError::ModelInvalid(name));
                }
            }
        }
        if !self.b1_pow.is_finite() || !self.b2_pow.is_finite() {
            return Err(ExpError::NonFinite);
        }
        if self.adam_step > u64::from(u32::MAX) {
            return Err(ExpError::ModelInvalid("Adam step exceeds u32"));
        }
        Ok(())
    }

    /// Parameter slice of a named section.
    #[must_use]
    pub fn section(&self, name: &str) -> &[f32] {
        for fi in 0..FEATURE_FIELDS {
            if SECTION_NAMES[fi] == name {
                let off = FIELD_EMBED_OFFSETS[fi];
                let len = FIELD_ROWS[fi] * FIELD_DIMS[fi];
                return self.params.get(off..off + len).unwrap_or(&[]);
            }
        }
        let h = self.hidden();
        let w_z = FIELD_EMBED_PARAMS;
        let w_len = h * INPUT_DIM;
        let u_z = w_z + 3 * w_len;
        let u_len = h * h;
        let b_z = u_z + 3 * u_len;
        let c_emb = b_z + 3 * h;
        let c_bias = c_emb + VOCAB_SIZE * h;
        let range = match name {
            "W_z" => (w_z, w_len),
            "W_r" => (w_z + w_len, w_len),
            "W_n" => (w_z + 2 * w_len, w_len),
            "U_z" => (u_z, u_len),
            "U_r" => (u_z + u_len, u_len),
            "U_n" => (u_z + 2 * u_len, u_len),
            "b_z" => (b_z, h),
            "b_r" => (b_z + h, h),
            "b_n" => (b_z + 2 * h, h),
            "C_emb" => (c_emb, VOCAB_SIZE * h),
            "C_bias" => (c_bias, VOCAB_SIZE),
            _ => (0, 0),
        };
        self.params
            .get(range.0..range.0.saturating_add(range.1))
            .unwrap_or(&[])
    }

    fn w_offsets(&self) -> (usize, usize, usize) {
        let h = self.hidden();
        let base = FIELD_EMBED_PARAMS;
        let len = h * INPUT_DIM;
        (base, base + len, base + 2 * len)
    }

    fn u_offsets(&self) -> (usize, usize, usize) {
        let h = self.hidden();
        let base = FIELD_EMBED_PARAMS + 3 * h * INPUT_DIM;
        let len = h * h;
        (base, base + len, base + 2 * len)
    }

    fn b_offsets(&self) -> (usize, usize, usize) {
        let h = self.hidden();
        let base = FIELD_EMBED_PARAMS + 3 * h * INPUT_DIM + 3 * h * h;
        (base, base + h, base + 2 * h)
    }

    fn c_offsets(&self) -> (usize, usize) {
        let h = self.hidden();
        let base = FIELD_EMBED_PARAMS + 3 * h * INPUT_DIM + 3 * h * h + 3 * h;
        (base, base + VOCAB_SIZE * h)
    }

    /// Build the 48-dim input vector by concatenating embedding rows.
    pub fn embed_into(&self, feats: &FeatureIndices, out: &mut [f32; INPUT_DIM]) {
        for fi in 0..FEATURE_FIELDS {
            let offset = FIELD_EMBED_OFFSETS[fi] + usize::from(feats[fi]) * FIELD_DIMS[fi];
            if let Some(src) = self.params.get(offset..offset + FIELD_DIMS[fi]) {
                out[FIELD_OFFSETS[fi]..FIELD_OFFSETS[fi] + FIELD_DIMS[fi]].copy_from_slice(src);
            }
        }
    }

    /// One GRU step with an optional backward cache.
    pub fn gru_step(
        &self,
        x: &[f32; INPUT_DIM],
        h_prev: &[f32],
        h_new: &mut [f32],
        cache: Option<&mut GruCache>,
    ) {
        let h = self.hidden();
        let (wz_off, wr_off, wn_off) = self.w_offsets();
        let (uz_off, ur_off, un_off) = self.u_offsets();
        let (bz_off, br_off, bn_off) = self.b_offsets();
        let wz_x = &self.params[wz_off..wz_off + h * INPUT_DIM];
        let wr_x = &self.params[wr_off..wr_off + h * INPUT_DIM];
        let wn_x = &self.params[wn_off..wn_off + h * INPUT_DIM];
        let uz_h = &self.params[uz_off..uz_off + h * h];
        let ur_h = &self.params[ur_off..ur_off + h * h];
        let un_h = &self.params[un_off..un_off + h * h];
        let bz = &self.params[bz_off..bz_off + h];
        let br = &self.params[br_off..br_off + h];
        let bn = &self.params[bn_off..bn_off + h];

        let mut w_z_x = [0.0_f32; MAX_HIDDEN];
        let mut w_r_x = [0.0_f32; MAX_HIDDEN];
        let mut w_n_x = [0.0_f32; MAX_HIDDEN];
        let mut u_z_h = [0.0_f32; MAX_HIDDEN];
        let mut u_r_h = [0.0_f32; MAX_HIDDEN];
        let mut z = [0.0_f32; MAX_HIDDEN];
        let mut r = [0.0_f32; MAX_HIDDEN];
        let mut rh = [0.0_f32; MAX_HIDDEN];
        let mut un_rh = [0.0_f32; MAX_HIDDEN];
        let mut n = [0.0_f32; MAX_HIDDEN];

        matvec_portable(wz_x, x, &mut w_z_x[..h], h, INPUT_DIM);
        matvec_portable(wr_x, x, &mut w_r_x[..h], h, INPUT_DIM);
        matvec_portable(wn_x, x, &mut w_n_x[..h], h, INPUT_DIM);
        matvec_portable(uz_h, h_prev, &mut u_z_h[..h], h, h);
        matvec_portable(ur_h, h_prev, &mut u_r_h[..h], h, h);
        for i in 0..h {
            let z_pre = (w_z_x[i] + u_z_h[i]) + bz[i];
            let r_pre = (w_r_x[i] + u_r_h[i]) + br[i];
            z[i] = sigmoid_portable(z_pre);
            r[i] = sigmoid_portable(r_pre);
            rh[i] = r[i] * h_prev[i];
        }
        matvec_portable(un_h, &rh[..h], &mut un_rh[..h], h, h);
        for i in 0..h {
            let n_pre = (w_n_x[i] + un_rh[i]) + bn[i];
            n[i] = tanh_portable(n_pre);
            let one_minus_z = 1.0_f32 - z[i];
            let term1 = one_minus_z * h_prev[i];
            let term2 = z[i] * n[i];
            h_new[i] = term1 + term2;
        }
        if let Some(c) = cache {
            c.x = *x;
            c.h_prev[..h].copy_from_slice(&h_prev[..h]);
            c.z[..h].copy_from_slice(&z[..h]);
            c.r[..h].copy_from_slice(&r[..h]);
            c.n[..h].copy_from_slice(&n[..h]);
            c.rh[..h].copy_from_slice(&rh[..h]);
            c.h[..h].copy_from_slice(&h_new[..h]);
        }
    }

    /// Fixed-order linear readout scores over all 48 vocabulary slots.
    pub fn head_scores(&self, hidden: &[f32], scores: &mut [f32; VOCAB_SIZE]) {
        let h = self.hidden();
        let (c_emb_off, c_bias_off) = self.c_offsets();
        let c_emb = &self.params[c_emb_off..c_emb_off + VOCAB_SIZE * h];
        let c_bias = &self.params[c_bias_off..c_bias_off + VOCAB_SIZE];
        for v in 0..VOCAB_SIZE {
            let row = &c_emb[v * h..(v + 1) * h];
            let dot = dot_portable(row, &hidden[..h]);
            scores[v] = dot + c_bias[v];
        }
    }

    /// One inference step: returns `(h_new, scores)` from a previous hidden state.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if the hidden slice length is wrong.
    pub fn forward_step(
        &self,
        h_prev: &[f32],
        feats: &FeatureIndices,
    ) -> Result<([f32; MAX_HIDDEN], [f32; VOCAB_SIZE]), ExpError> {
        let h = self.hidden();
        if h_prev.len() != h {
            return Err(ExpError::ModelInvalid("hidden length mismatch"));
        }
        let mut x = [0.0_f32; INPUT_DIM];
        self.embed_into(feats, &mut x);
        let mut h_new = [0.0_f32; MAX_HIDDEN];
        self.gru_step(&x, h_prev, &mut h_new, None);
        let mut scores = [0.0_f32; VOCAB_SIZE];
        self.head_scores(&h_new[..h], &mut scores);
        Ok((h_new, scores))
    }

    /// Forward inference from zero hidden state for one feature context.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] on internal dimension mismatch.
    pub fn forward_zero(&self, feats: &FeatureIndices) -> Result<[f32; VOCAB_SIZE], ExpError> {
        let h_prev = [0.0_f32; MAX_HIDDEN];
        let (_, scores) = self.forward_step(&h_prev[..self.hidden()], feats)?;
        Ok(scores)
    }

    fn softmax_into(scores: &[f32; VOCAB_SIZE], mask: &[bool; VOCAB_SIZE]) -> [f32; VOCAB_SIZE] {
        let mut probs = *scores;
        let mut p = probs;
        softmax_masked_portable(&mut p, mask);
        probs = p;
        probs
    }

    fn masked_ce(
        scores: &[f32; VOCAB_SIZE],
        mask: &[bool; VOCAB_SIZE],
        target: u8,
    ) -> Result<f32, ExpError> {
        let ti = usize::from(target);
        if ti >= VOCAB_SIZE {
            return Err(ExpError::ModelInvalid("target slot out of range"));
        }
        let mut max = f32::NEG_INFINITY;
        let mut any = false;
        for v in 0..VOCAB_SIZE {
            if mask[v] {
                let s = scores[v];
                if !any || s > max {
                    max = s;
                    any = true;
                }
            }
        }
        if !any {
            return Ok(0.0);
        }
        let mut sum = 0.0_f32;
        for v in 0..VOCAB_SIZE {
            if mask[v] {
                sum += exp_portable(scores[v] - max);
            }
        }
        let lnsum = crate::train::ln_det(sum);
        Ok(lnsum - (scores[ti] - max))
    }

    /// Reference forward-batch details for tests/diagnostics.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for malformed batch dimensions.
    pub fn forward_batch_details(&self, batch: &BatchInput) -> Result<ForwardDetails, ExpError> {
        batch.validate()?;
        let bsz = batch.batch;
        let tlen = batch.horizon;
        let h_dim = self.hidden();
        let mut h_all = vec![0.0_f32; tlen * bsz * h_dim];
        let mut scores_all = vec![0.0_f32; tlen * bsz * VOCAB_SIZE];
        let mut probs_all = vec![0.0_f32; tlen * bsz * VOCAB_SIZE];
        let mut ce = vec![0.0_f32; bsz * tlen];
        let mut h_state = vec![0.0_f32; bsz * h_dim];
        let mut h_new = vec![0.0_f32; bsz * h_dim];
        let mut x = [0.0_f32; INPUT_DIM];
        let mut scores = [0.0_f32; VOCAB_SIZE];
        for t in 0..tlen {
            for b in 0..bsz {
                self.embed_into(&batch.feats[b * tlen + t], &mut x);
                let hp = &h_state[b * h_dim..(b + 1) * h_dim];
                self.gru_step(&x, hp, &mut h_new[b * h_dim..(b + 1) * h_dim], None);
                self.head_scores(&h_new[b * h_dim..(b + 1) * h_dim], &mut scores);
                let idx = (t * bsz + b) * VOCAB_SIZE;
                scores_all[idx..idx + VOCAB_SIZE].copy_from_slice(&scores);
                let mask = &batch.masks[b * tlen + t];
                let probs = Self::softmax_into(&scores, mask);
                probs_all[idx..idx + VOCAB_SIZE].copy_from_slice(&probs);
                let h_idx = (t * bsz + b) * h_dim;
                h_all[h_idx..h_idx + h_dim].copy_from_slice(&h_new[b * h_dim..(b + 1) * h_dim]);
                if batch.valid[b * tlen + t] {
                    ce[b * tlen + t] = Self::masked_ce(&scores, mask, batch.targets[b * tlen + t])?;
                }
            }
            h_state.copy_from_slice(&h_new);
        }
        let n_valid = batch.valid.iter().filter(|v| **v).count();
        let mut wsum = 0.0_f32;
        for t in 0..tlen {
            for b in 0..bsz {
                if batch.valid[b * tlen + t] {
                    wsum += batch.weights[b * tlen + t] * ce[b * tlen + t];
                }
            }
        }
        let loss = wsum / (n_valid.max(1) as f32);
        Ok(ForwardDetails {
            h: h_all,
            scores: scores_all,
            probs: probs_all,
            ce,
            loss,
            n_valid,
        })
    }

    /// Full truncated-BPTT batch step + exact Adam update (or diagnostics-only).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for malformed batch input.
    #[allow(clippy::too_many_lines)]
    pub fn train_step(
        &mut self,
        batch: &BatchInput,
        alpha: f32,
        do_update: bool,
        clip: bool,
    ) -> Result<TrainDiagnostics, ExpError> {
        batch.validate()?;
        let bsz = batch.batch;
        let tlen = batch.horizon;
        let h_dim = self.hidden();
        let count = self.param_count();
        let mut x_hist = vec![[0.0_f32; INPUT_DIM]; tlen * bsz];
        let mut h_prev_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut z_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut r_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut n_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut rh_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut h_hist = vec![[0.0_f32; MAX_HIDDEN]; tlen * bsz];
        let mut probs_hist = vec![[0.0_f32; VOCAB_SIZE]; tlen * bsz];
        let mut ce = vec![0.0_f32; bsz * tlen];
        let mut h_state = vec![0.0_f32; bsz * h_dim];
        let mut h_new = vec![0.0_f32; bsz * h_dim];
        let mut cache = GruCache {
            x: [0.0; INPUT_DIM],
            h_prev: [0.0; MAX_HIDDEN],
            z: [0.0; MAX_HIDDEN],
            r: [0.0; MAX_HIDDEN],
            n: [0.0; MAX_HIDDEN],
            rh: [0.0; MAX_HIDDEN],
            h: [0.0; MAX_HIDDEN],
        };
        let mut scores = [0.0_f32; VOCAB_SIZE];
        // ---- forward ----
        for t in 0..tlen {
            for b in 0..bsz {
                let pos = b * tlen + t;
                self.embed_into(&batch.feats[pos], &mut x_hist[t * bsz + b]);
                let hp = &h_state[b * h_dim..(b + 1) * h_dim];
                self.gru_step(
                    &x_hist[t * bsz + b],
                    hp,
                    &mut h_new[b * h_dim..(b + 1) * h_dim],
                    Some(&mut cache),
                );
                h_prev_hist[t * bsz + b] = cache.h_prev;
                z_hist[t * bsz + b] = cache.z;
                r_hist[t * bsz + b] = cache.r;
                n_hist[t * bsz + b] = cache.n;
                rh_hist[t * bsz + b] = cache.rh;
                h_hist[t * bsz + b] = cache.h;
                self.head_scores(&h_new[b * h_dim..(b + 1) * h_dim], &mut scores);
                let mask = &batch.masks[pos];
                probs_hist[t * bsz + b] = Self::softmax_into(&scores, mask);
                if batch.valid[pos] {
                    ce[pos] = Self::masked_ce(&scores, mask, batch.targets[pos])?;
                }
            }
            h_state.copy_from_slice(&h_new);
        }
        let n_valid = batch.valid.iter().filter(|v| **v).count();
        let mut weighted_loss_sum = 0.0_f32;
        for t in 0..tlen {
            for b in 0..bsz {
                let pos = b * tlen + t;
                if batch.valid[pos] {
                    weighted_loss_sum += batch.weights[pos] * ce[pos];
                }
            }
        }
        let loss_mean = weighted_loss_sum / (n_valid.max(1) as f32);
        if n_valid == 0 {
            return Ok(TrainDiagnostics {
                loss: loss_mean,
                ce,
                n_valid: 0,
                updated: false,
                non_finite: false,
                grad_norm: 0.0,
                grad: None,
            });
        }

        // ---- backward ----
        let mut grad = vec![0.0_f32; count];
        let mut dh_next = vec![0.0_f32; bsz * h_dim];
        let (wz_off, wr_off, wn_off) = self.w_offsets();
        let (uz_off, ur_off, un_off) = self.u_offsets();
        let (bz_off, br_off, bn_off) = self.b_offsets();
        let (c_emb_off, c_bias_off) = self.c_offsets();
        let un_h = &self.params[un_off..un_off + h_dim * h_dim];
        let uz_h = &self.params[uz_off..uz_off + h_dim * h_dim];
        let ur_h = &self.params[ur_off..ur_off + h_dim * h_dim];
        let wz_m = &self.params[wz_off..wz_off + h_dim * INPUT_DIM];
        let wr_m = &self.params[wr_off..wr_off + h_dim * INPUT_DIM];
        let wn_m = &self.params[wn_off..wn_off + h_dim * INPUT_DIM];
        let c_emb = &self.params[c_emb_off..c_emb_off + VOCAB_SIZE * h_dim];

        for t in (0..tlen).rev() {
            let mut dlogits = vec![0.0_f32; bsz * VOCAB_SIZE];
            for b in 0..bsz {
                let pos = b * tlen + t;
                if !batch.valid[pos] {
                    continue;
                }
                let w = batch.weights[pos];
                let tgt = usize::from(batch.targets[pos]);
                let mask = &batch.masks[pos];
                for v in 0..VOCAB_SIZE {
                    let onehot = if v == tgt { 1.0_f32 } else { 0.0_f32 };
                    let diff = probs_hist[t * bsz + b][v] - onehot;
                    let dl = w * diff;
                    dlogits[b * VOCAB_SIZE + v] = if mask[v] { dl } else { 0.0 };
                }
            }
            // C_bias gradient: sum over batch ascending.
            for v in 0..VOCAB_SIZE {
                let mut sum = 0.0_f32;
                for b in 0..bsz {
                    sum += dlogits[b * VOCAB_SIZE + v];
                }
                grad[c_bias_off + v] += sum;
            }
            // C_emb gradient: [v,j] += sum_b dlogits[b,v] * h_t[b,j].
            for v in 0..VOCAB_SIZE {
                for j in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dlogits[b * VOCAB_SIZE + v] * h_hist[t * bsz + b][j];
                    }
                    grad[c_emb_off + v * h_dim + j] += sum;
                }
            }
            // dh_head[b,j] = sum_v dlogits[b,v] * C_emb[v,j], then add dh_next.
            let mut dh = vec![0.0_f32; bsz * h_dim];
            for b in 0..bsz {
                for j in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for v in 0..VOCAB_SIZE {
                        sum += dlogits[b * VOCAB_SIZE + v] * c_emb[v * h_dim + j];
                    }
                    dh[b * h_dim + j] = sum + dh_next[b * h_dim + j];
                }
            }
            let mut dz_pre = vec![0.0_f32; bsz * h_dim];
            let mut dr_pre = vec![0.0_f32; bsz * h_dim];
            let mut dn_pre = vec![0.0_f32; bsz * h_dim];
            let mut x_t = vec![0.0_f32; bsz * INPUT_DIM];
            let mut drh = vec![0.0_f32; h_dim];
            for b in 0..bsz {
                x_t[b * INPUT_DIM..(b + 1) * INPUT_DIM].copy_from_slice(&x_hist[t * bsz + b]);
                let hp = &h_prev_hist[t * bsz + b];
                let z = &z_hist[t * bsz + b];
                let r = &r_hist[t * bsz + b];
                let n = &n_hist[t * bsz + b];
                for i in 0..h_dim {
                    let dh_i = dh[b * h_dim + i];
                    let one_minus_z = 1.0_f32 - z[i];
                    let dn = dh_i * z[i];
                    let dz = dh_i * (n[i] - hp[i]);
                    let sig_deriv_n = 1.0_f32 - n[i] * n[i];
                    dn_pre[b * h_dim + i] = dn * sig_deriv_n;
                    let sig_deriv_z = z[i] * one_minus_z;
                    dz_pre[b * h_dim + i] = dz * sig_deriv_z;
                }
                for i in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for k in 0..h_dim {
                        sum += un_h[k * h_dim + i] * dn_pre[b * h_dim + k];
                    }
                    drh[i] = sum;
                }
                for i in 0..h_dim {
                    let dr = drh[i] * hp[i];
                    let sig_deriv_r = r[i] * (1.0_f32 - r[i]);
                    dr_pre[b * h_dim + i] = dr * sig_deriv_r;
                }
                for j in 0..h_dim {
                    let mut dh_prev = dh[b * h_dim + j] * (1.0_f32 - z[j]);
                    let mut sum_z = 0.0_f32;
                    let mut sum_r = 0.0_f32;
                    for i in 0..h_dim {
                        sum_z += uz_h[i * h_dim + j] * dz_pre[b * h_dim + i];
                        sum_r += ur_h[i * h_dim + j] * dr_pre[b * h_dim + i];
                    }
                    dh_prev += sum_z;
                    dh_prev += sum_r;
                    dh_prev += drh[j] * r_hist[t * bsz + b][j];
                    dh_next[b * h_dim + j] = dh_prev;
                }
            }
            let mut dx = vec![0.0_f32; bsz * INPUT_DIM];
            for b in 0..bsz {
                for j in 0..INPUT_DIM {
                    let mut sum_z = 0.0_f32;
                    let mut sum_r = 0.0_f32;
                    let mut sum_n = 0.0_f32;
                    for k in 0..h_dim {
                        sum_z += wz_m[k * INPUT_DIM + j] * dz_pre[b * h_dim + k];
                        sum_r += wr_m[k * INPUT_DIM + j] * dr_pre[b * h_dim + k];
                        sum_n += wn_m[k * INPUT_DIM + j] * dn_pre[b * h_dim + k];
                    }
                    dx[b * INPUT_DIM + j] = (sum_z + sum_r) + sum_n;
                }
            }
            // W / U / bias gradients.
            for i in 0..h_dim {
                for j in 0..INPUT_DIM {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dz_pre[b * h_dim + i] * x_t[b * INPUT_DIM + j];
                    }
                    grad[wz_off + i * INPUT_DIM + j] += sum;
                }
                for j in 0..INPUT_DIM {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dr_pre[b * h_dim + i] * x_t[b * INPUT_DIM + j];
                    }
                    grad[wr_off + i * INPUT_DIM + j] += sum;
                }
                for j in 0..INPUT_DIM {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dn_pre[b * h_dim + i] * x_t[b * INPUT_DIM + j];
                    }
                    grad[wn_off + i * INPUT_DIM + j] += sum;
                }
                for j in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dz_pre[b * h_dim + i] * h_prev_hist[t * bsz + b][j];
                    }
                    grad[uz_off + i * h_dim + j] += sum;
                }
                for j in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dr_pre[b * h_dim + i] * h_prev_hist[t * bsz + b][j];
                    }
                    grad[ur_off + i * h_dim + j] += sum;
                }
                for j in 0..h_dim {
                    let mut sum = 0.0_f32;
                    for b in 0..bsz {
                        sum += dn_pre[b * h_dim + i] * rh_hist[t * bsz + b][j];
                    }
                    grad[un_off + i * h_dim + j] += sum;
                }
                let mut sum_z = 0.0_f32;
                let mut sum_r = 0.0_f32;
                let mut sum_n = 0.0_f32;
                for b in 0..bsz {
                    sum_z += dz_pre[b * h_dim + i];
                    sum_r += dr_pre[b * h_dim + i];
                    sum_n += dn_pre[b * h_dim + i];
                }
                grad[bz_off + i] += sum_z;
                grad[br_off + i] += sum_r;
                grad[bn_off + i] += sum_n;
            }
            // Embedding gradients: field order, batch ascending, j ascending.
            for fi in 0..FEATURE_FIELDS {
                let dim = FIELD_DIMS[fi];
                let off_x = FIELD_OFFSETS[fi];
                for b in 0..bsz {
                    let row = usize::from(batch.feats[b * tlen + t][fi]);
                    let dst = FIELD_EMBED_OFFSETS[fi] + row * dim;
                    for j in 0..dim {
                        grad[dst + j] += dx[b * INPUT_DIM + off_x + j];
                    }
                }
            }
        }
        let inv_valid = n_valid as f32;
        for g in &mut grad {
            *g /= inv_valid;
        }
        let norm_sq = dot_portable(&grad, &grad);
        let norm = norm_sq.sqrt();
        if clip && norm_sq > 1.0_f32 {
            let scale = 1.0_f32 / norm;
            for g in &mut grad {
                *g *= scale;
            }
        }
        if !grad.iter().all(|v| v.is_finite()) || !norm.is_finite() {
            return Ok(TrainDiagnostics {
                loss: loss_mean,
                ce,
                n_valid,
                updated: false,
                non_finite: true,
                grad_norm: norm,
                grad: Some(grad),
            });
        }
        if !do_update {
            return Ok(TrainDiagnostics {
                loss: loss_mean,
                ce,
                n_valid,
                updated: false,
                non_finite: false,
                grad_norm: norm,
                grad: Some(grad),
            });
        }
        // ---- Adam (explicit bias-corrected form, canonical fixed order) ----
        let new_b1_pow = self.b1_pow * crate::train::ADAM_BETA1;
        let new_b2_pow = self.b2_pow * crate::train::ADAM_BETA2;
        let bc1 = 1.0_f32 - new_b1_pow;
        let bc2 = 1.0_f32 - new_b2_pow;
        let mut m_new = vec![0.0_f32; count];
        let mut v_new = vec![0.0_f32; count];
        let mut theta_new = vec![0.0_f32; count];
        for i in 0..count {
            let g = grad[i];
            m_new[i] =
                crate::train::ADAM_BETA1 * self.adam_m[i] + crate::train::ONE_MINUS_BETA1 * g;
            v_new[i] =
                crate::train::ADAM_BETA2 * self.adam_v[i] + crate::train::ONE_MINUS_BETA2 * (g * g);
            let m_hat = m_new[i] / bc1;
            let v_hat = v_new[i] / bc2;
            let denom = v_hat.sqrt() + crate::train::ADAM_EPS;
            let step = m_hat / denom;
            theta_new[i] = self.params[i] - alpha * step;
        }
        if !theta_new
            .iter()
            .chain(&m_new)
            .chain(&v_new)
            .all(|v| v.is_finite())
        {
            return Ok(TrainDiagnostics {
                loss: loss_mean,
                ce,
                n_valid,
                updated: false,
                non_finite: true,
                grad_norm: norm,
                grad: Some(grad),
            });
        }
        self.params = theta_new;
        self.adam_m = m_new;
        self.adam_v = v_new;
        self.adam_step = self.adam_step.saturating_add(1);
        self.b1_pow = new_b1_pow;
        self.b2_pow = new_b2_pow;
        Ok(TrainDiagnostics {
            loss: loss_mean,
            ce,
            n_valid,
            updated: true,
            non_finite: false,
            grad_norm: norm,
            grad: Some(grad),
        })
    }

    /// Evaluate one padded sequence with hidden reset (mean unweighted CE).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for malformed dimensions.
    pub fn eval_sequence(
        &self,
        feats: &[FeatureIndices],
        masks: &[[bool; VOCAB_SIZE]],
        targets: &[u8],
        valid: &[bool],
    ) -> Result<(f32, usize), ExpError> {
        let tlen = feats.len();
        if masks.len() != tlen || targets.len() != tlen || valid.len() != tlen {
            return Err(ExpError::ModelInvalid("sequence length mismatch"));
        }
        let h_dim = self.hidden();
        let mut h = vec![0.0_f32; h_dim];
        let mut h_new = vec![0.0_f32; h_dim];
        let mut x = [0.0_f32; INPUT_DIM];
        let mut scores = [0.0_f32; VOCAB_SIZE];
        let mut ce_sum = 0.0_f32;
        let mut n = 0usize;
        for t in 0..tlen {
            self.embed_into(&feats[t], &mut x);
            self.gru_step(&x, &h, &mut h_new, None);
            h.copy_from_slice(&h_new);
            self.head_scores(&h, &mut scores);
            if valid[t] {
                ce_sum += Self::masked_ce(&scores, &masks[t], targets[t])?;
                n += 1;
            }
        }
        Ok((ce_sum / (n.max(1) as f32), n))
    }

    /// Leave-one-feature-out attribution and output-head weights (reference-shaped).
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] on bad hidden length or slot.
    pub fn explain_chosen(
        &self,
        h_prev: &[f32],
        feats: FeatureIndices,
        chosen_slot: u8,
        top_fields: usize,
        top_hidden: usize,
    ) -> Result<ExplainRaw, ExpError> {
        let h_dim = self.hidden();
        if h_prev.len() != h_dim || usize::from(chosen_slot) >= VOCAB_SIZE {
            return Err(ExpError::ModelInvalid("explain input out of range"));
        }
        let mut x = [0.0_f32; INPUT_DIM];
        self.embed_into(&feats, &mut x);
        let mut h_new = [0.0_f32; MAX_HIDDEN];
        self.gru_step(&x, h_prev, &mut h_new, None);
        let mut scores = [0.0_f32; VOCAB_SIZE];
        self.head_scores(&h_new[..h_dim], &mut scores);
        let slot = usize::from(chosen_slot);
        let score_c = scores[slot];
        let mut field_deltas: Vec<(usize, u16, f32)> = Vec::with_capacity(FEATURE_FIELDS);
        for fi in 0..FEATURE_FIELDS {
            let mut x_mod = x;
            let off = FIELD_OFFSETS[fi];
            let dim = FIELD_DIMS[fi];
            x_mod[off..off + dim].fill(0.0);
            let mut h_mod = [0.0_f32; MAX_HIDDEN];
            self.gru_step(&x_mod, h_prev, &mut h_mod, None);
            let mut s_mod = [0.0_f32; VOCAB_SIZE];
            self.head_scores(&h_mod[..h_dim], &mut s_mod);
            field_deltas.push((fi, u16::from(feats[fi]), score_c - s_mod[slot]));
        }
        field_deltas.sort_by(|a, b| {
            b.2.abs()
                .partial_cmp(&a.2.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let top_fields_vec: Vec<ExplainField> = field_deltas
            .iter()
            .take(top_fields)
            .map(|(fi, code, delta)| ExplainField {
                field_id: *fi,
                field: FIELD_ORDER[*fi],
                feature_code: *code,
                score_delta: *delta,
            })
            .collect();
        let (c_emb_off, c_bias_off) = self.c_offsets();
        let e_c = &self.params[c_emb_off + slot * h_dim..c_emb_off + (slot + 1) * h_dim];
        let mut contribs: Vec<(usize, f32)> = (0..h_dim).map(|k| (k, h_new[k] * e_c[k])).collect();
        contribs.sort_by(|a, b| {
            b.1.abs()
                .partial_cmp(&a.1.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let top_hidden_vec: Vec<ExplainHidden> = contribs
            .iter()
            .take(top_hidden)
            .map(|(k, c)| ExplainHidden {
                dim: *k,
                h: h_new[*k],
                head_weight: e_c[*k],
                contribution: *c,
            })
            .collect();
        let bias = self.params[c_bias_off + slot];
        Ok(ExplainRaw {
            chosen_slot,
            chosen_command: command_of_slot(chosen_slot),
            score: score_c,
            bias,
            top_fields: top_fields_vec,
            top_hidden: top_hidden_vec,
        })
    }

    /// Blend model logits with heuristic milli scores via `w = n/(n+k)`.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] when candidate/heuristic lengths differ or exceed 16.
    pub fn rank_with_shrinkage(
        &self,
        scores: &[f32; VOCAB_SIZE],
        candidate_ids: &[u16],
        heuristic_scores_milli: &[i32],
        n_events: u64,
        model_ready: bool,
    ) -> Result<(Vec<u16>, Vec<f32>, f32), ExpError> {
        if candidate_ids.len() != heuristic_scores_milli.len() {
            return Err(ExpError::ModelInvalid(
                "candidate/heuristic length mismatch",
            ));
        }
        if candidate_ids.len() > MAX_CANDIDATES {
            return Err(ExpError::ModelInvalid("candidate set exceeds 16"));
        }
        let w = if model_ready && self.enabled {
            blend_weight(n_events)
        } else {
            0.0_f32
        };
        let one_minus_w = 1.0_f32 - w;
        let mut combined: Vec<(u16, f32, u8)> = Vec::with_capacity(candidate_ids.len());
        for (&cid, &hs) in candidate_ids.iter().zip(heuristic_scores_milli) {
            let slot = slot_of_command(cid);
            let m = scores[usize::from(slot)];
            let h = (hs as f32) / 1000.0_f32;
            let s = one_minus_w * h + w * m;
            combined.push((cid, s, slot));
        }
        combined.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let order = combined.iter().map(|t| t.0).collect();
        let vals = combined.iter().map(|t| t.1).collect();
        Ok((order, vals, w))
    }
}

/// Exact cold-start blend weight `w = n / (n + k)` in f32.
#[must_use]
pub fn blend_weight(n_events: u64) -> f32 {
    let n = n_events as f32;
    n / (n + MODEL_SHRINK_K as f32)
}

/// Integer milli representation of the blend weight (display/explain only).
#[must_use]
pub fn shrinkage_milli(n_events: u64, k: u64) -> i32 {
    let n = n_events as f32;
    let k = k as f32;
    let w = if n <= 0.0 && k <= 0.0 {
        0.0
    } else {
        n / (n + k)
    };
    (w * 1000.0).round() as i32
}

/// Raw explain attribution of the reference model.
#[derive(Clone, Debug, PartialEq)]
pub struct ExplainRaw {
    /// Chosen vocabulary slot.
    pub chosen_slot: u8,
    /// Chosen command id.
    pub chosen_command: u16,
    /// Raw chosen score (logit).
    pub score: f32,
    /// Chosen head bias.
    pub bias: f32,
    /// Top field attributions.
    pub top_fields: Vec<ExplainField>,
    /// Top hidden-dimensional contributions.
    pub top_hidden: Vec<ExplainHidden>,
}

/// One field attribution of [`ExplainRaw`].
#[derive(Clone, Debug, PartialEq)]
pub struct ExplainField {
    /// Frozen field index.
    pub field_id: usize,
    /// Field name.
    pub field: &'static str,
    /// Raw row index (feature code).
    pub feature_code: u16,
    /// Leave-one-out score delta.
    pub score_delta: f32,
}

/// One hidden contribution of [`ExplainRaw`].
#[derive(Clone, Debug, PartialEq)]
pub struct ExplainHidden {
    /// Hidden dimension.
    pub dim: usize,
    /// Hidden value.
    pub h: f32,
    /// Chosen head weight.
    pub head_weight: f32,
    /// `h * head_weight`.
    pub contribution: f32,
}

/// Flat fixed-shape training/forward batch `(batch, horizon)`.
#[derive(Clone, Debug)]
pub struct BatchInput {
    /// Batch size (`B`).
    pub batch: usize,
    /// Horizon (`T`).
    pub horizon: usize,
    /// Features `[b * horizon + t]`.
    pub feats: Vec<FeatureIndices>,
    /// Candidate masks `[b * horizon + t]`.
    pub masks: Vec<[bool; VOCAB_SIZE]>,
    /// Target vocabulary slots `[b * horizon + t]`.
    pub targets: Vec<u8>,
    /// Outcome weights `[b * horizon + t]`.
    pub weights: Vec<f32>,
    /// Valid mask `[b * horizon + t]`.
    pub valid: Vec<bool>,
}

impl BatchInput {
    /// Allocate zeroed batch dimensions.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] if dimensions exceed bounds.
    pub fn zeros(batch: usize, horizon: usize) -> Result<Self, ExpError> {
        if batch == 0 || horizon == 0 || batch > 64 || horizon > 32 {
            return Err(ExpError::ModelInvalid("batch dimensions out of bounds"));
        }
        let n = batch * horizon;
        Ok(Self {
            batch,
            horizon,
            feats: vec![[0; FEATURE_FIELDS]; n],
            masks: vec![[false; VOCAB_SIZE]; n],
            targets: vec![0; n],
            weights: vec![0.0; n],
            valid: vec![false; n],
        })
    }

    /// Validate shape lengths.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] on mismatch.
    pub fn validate(&self) -> Result<(), ExpError> {
        if self.batch == 0 || self.horizon == 0 {
            return Err(ExpError::ModelInvalid("empty batch"));
        }
        let n = self.batch * self.horizon;
        if self.feats.len() != n
            || self.masks.len() != n
            || self.targets.len() != n
            || self.weights.len() != n
            || self.valid.len() != n
        {
            return Err(ExpError::ModelInvalid("batch length mismatch"));
        }
        Ok(())
    }
}

/// Forward-only details used by golden tests/diagnostics.
#[derive(Clone, Debug)]
pub struct ForwardDetails {
    /// Hidden states `[t, b, h]`.
    pub h: Vec<f32>,
    /// Scores `[t, b, 48]`.
    pub scores: Vec<f32>,
    /// Masked softmax probabilities `[t, b, 48]`.
    pub probs: Vec<f32>,
    /// Per-transition cross entropy `[b, t]`.
    pub ce: Vec<f32>,
    /// Weighted mean loss.
    pub loss: f32,
    /// Number of valid transitions.
    pub n_valid: usize,
}

/// Diagnostics of one training step.
#[derive(Clone, Debug)]
pub struct TrainDiagnostics {
    /// Weighted mean loss.
    pub loss: f32,
    /// Per-transition CE `[b, t]`.
    pub ce: Vec<f32>,
    /// Valid transition count.
    pub n_valid: usize,
    /// Whether Adam committed a step.
    pub updated: bool,
    /// Whether a non-finite gradient/update aborted the step.
    pub non_finite: bool,
    /// Global gradient norm (after clipping when `clip`).
    pub grad_norm: f32,
    /// Averaged gradient (clipped when `clip`).
    pub grad: Option<Vec<f32>>,
}

/// Immutable model snapshot published to the Reader suggestion seam.
#[derive(Clone)]
pub struct ModelPolicy {
    state: Arc<ModelState>,
}

impl std::fmt::Debug for ModelPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelPolicy")
            .field("hidden", &self.state.config.hidden())
            .field("observations", &self.state.observations)
            .field("adam_step", &self.state.adam_step)
            .field("enabled", &self.state.enabled)
            .finish()
    }
}

impl ModelPolicy {
    /// Wrap a model state; observations come from the state.
    ///
    /// # Errors
    /// Returns [`ExpError`] if the state is invalid.
    pub fn new(model: &ModelState, observations: u64) -> Result<Self, ExpError> {
        let mut state = model.clone();
        state.observations = observations;
        state.validate()?;
        Ok(Self {
            state: Arc::new(state),
        })
    }

    /// Build from a state snapshot.
    ///
    /// # Errors
    /// Returns [`ExpError`] if the state is invalid.
    pub fn from_state(state: &ModelState) -> Result<Self, ExpError> {
        state.validate()?;
        Ok(Self {
            state: Arc::new(state.clone()),
        })
    }

    /// Model snapshot.
    #[must_use]
    pub fn model(&self) -> &ModelState {
        &self.state
    }

    /// Observed transition count.
    #[must_use]
    pub fn observations(&self) -> u64 {
        self.state.observations
    }

    /// Whether the model is warm enough to rank (`N >= 256`, one Adam step, enabled).
    #[must_use]
    pub fn is_warm(&self) -> bool {
        self.state.enabled
            && self.state.observations >= MODEL_MIN_EVENTS
            && self.state.adam_step > 0
    }

    fn base_scores_milli(candidates: &[CmdCode], base: Option<&Prediction>) -> Vec<i32> {
        let mut out = Vec::with_capacity(candidates.len());
        for (index, code) in candidates.iter().enumerate() {
            let prior = (PRIOR_MILLI - 500 * i32::try_from(index).unwrap_or(0)).max(0);
            let score = base
                .and_then(|pred| {
                    pred.order
                        .iter()
                        .position(|c| c.0 == code.0)
                        .and_then(|pos| pred.scores_milli.get(pos).copied())
                })
                .unwrap_or(prior);
            out.push(score);
        }
        out
    }

    fn rank_internal(
        &self,
        ctx: &ContextFeatures,
        candidates: &[CmdCode],
        base: Option<&Prediction>,
    ) -> Option<Prediction> {
        if !self.is_warm() || candidates.is_empty() || candidates.len() > MAX_CANDIDATES {
            return None;
        }
        let feats = context_feature_indices(ctx);
        let scores = self.state.forward_zero(&feats).ok()?;
        let ids: Vec<u16> = candidates.iter().map(|c| c.0).collect();
        let heuristic = Self::base_scores_milli(candidates, base);
        let (order_ids, combined, _w) = self
            .state
            .rank_with_shrinkage(&scores, &ids, &heuristic, self.observations(), true)
            .ok()?;
        let order: SmallVec<[CmdCode; 16]> = order_ids.iter().map(|c| CmdCode(*c)).collect();
        let scores_milli: SmallVec<[i32; 16]> = combined
            .iter()
            .map(|s| (s * 1000.0).round() as i32)
            .collect();
        let reason_codes = base.map_or(REASON_PRIOR, |p| p.reason_codes) | REASON_MODEL;
        Some(Prediction {
            order,
            scores_milli,
            reason_codes,
        })
    }

    /// Rank candidates using the warm model blended with heuristic/baseline scores.
    #[must_use]
    pub fn rank_with_base(
        &self,
        ctx: &ContextFeatures,
        candidates: &[CmdCode],
        base: Option<&Prediction>,
    ) -> Option<Prediction> {
        self.rank_internal(ctx, candidates, base)
    }

    /// Explain the model ranking (closed feature codes, no content, no spoken scores).
    #[must_use]
    pub fn explain_with_base(
        &self,
        ctx: &ContextFeatures,
        candidates: &[CmdCode],
        base: Option<&Prediction>,
    ) -> ExplainRecord {
        let scope = ctx.scope;
        let day = ctx.day;
        let version = self.version();
        let Some(pred) = self.rank_internal(ctx, candidates, base) else {
            return ExplainRecord {
                policy: self.id(),
                version,
                scope,
                day,
                items: SmallVec::new(),
                reason_codes: 0,
                model: None,
            };
        };
        let feats = context_feature_indices(ctx);
        let chosen = pred.order.first().copied().unwrap_or(CmdCode(0));
        let chosen_slot = slot_of_command(chosen.0);
        let zero = [0.0_f32; MAX_HIDDEN];
        let raw = self
            .state
            .explain_chosen(&zero[..self.state.hidden()], feats, chosen_slot, 2, 4)
            .ok();
        let w = blend_weight(self.observations());
        let mut model_explain = ModelExplain {
            chosen,
            top_features: SmallVec::new(),
            head_bias_milli: 0,
            head_score_milli: 0,
            observations: self.observations(),
            shrinkage_milli: (w * 1000.0).round() as i32,
        };
        if let Some(raw) = raw {
            model_explain.head_bias_milli = (raw.bias * 1000.0).round() as i32;
            model_explain.head_score_milli = (raw.score * 1000.0).round() as i32;
            for f in &raw.top_fields {
                model_explain.top_features.push(FeatureAttribution {
                    feature_code: f.feature_code,
                    field: u8::try_from(f.field_id).unwrap_or(0),
                    bucket: f.feature_code,
                    weight_milli: (f.score_delta * 10_000.0).round() as i32,
                });
            }
        }
        let mut items: SmallVec<[ExplainItem; 16]> = SmallVec::new();
        for (i, code) in pred.order.iter().enumerate() {
            let prior = (PRIOR_MILLI - 500 * i32::try_from(i).unwrap_or(0)).max(0);
            items.push(ExplainItem {
                command: *code,
                prior,
                freq_norm: 0,
                recency_norm: 0,
                trans_norm: 0,
                outcome_norm: 0,
                score_milli: pred.scores_milli.get(i).copied().unwrap_or(0),
                freq_bucket: 0,
                recency_bucket: None,
                transition_count: 0,
                outcome_split: [0, 0],
            });
        }
        ExplainRecord {
            policy: self.id(),
            version,
            scope,
            day,
            items,
            reason_codes: pred.reason_codes,
            model: Some(model_explain),
        }
    }
}

impl ExperiencePolicy for ModelPolicy {
    fn id(&self) -> PolicyId {
        PolicyId(MODEL_POLICY_ID)
    }

    fn version(&self) -> PolicyVersion {
        PolicyVersion {
            id: self.id(),
            table_version: MODEL_TABLE_VERSION,
            schema: MODEL_SCHEMA,
        }
    }

    fn rank(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> Option<Prediction> {
        self.rank_with_base(ctx, candidates, None)
    }

    fn explain(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> ExplainRecord {
        self.explain_with_base(ctx, candidates, None)
    }
}
