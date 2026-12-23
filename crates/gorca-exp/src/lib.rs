// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-exp`: pure deterministic experience heuristics (ADR-0039 §4.2, §4.4).
//!
//! The crate owns the text-free context table, integer `exp.heur.v1` scoring, the closed
//! explain record and the `gorca.exp.v1` checkpoint codec plus private-file writer helpers. It
//! is neutral and tokio-free: no runtime, no transport, no raw text.

#![forbid(unsafe_code)]

pub mod codec;
pub mod context;
pub mod error;
pub mod heuristics;
pub mod types;

pub use codec::{
    CHECKPOINT_HEADER_BYTES, InstallKey, PurgeReport, checkpoint_meta, decode_exp_v1,
    encode_exp_v1, hmac_sha256, purge_all_checkpoints, purge_checkpoint_file, read_checkpoint_file,
    remove_all_checkpoints, remove_checkpoint_file, write_checkpoint_file,
};
pub use context::{ContextFeatures, context_key, depth_bucket, role_bucket};
pub use error::ExpError;
pub use heuristics::{
    CmdStats, HeuristicPolicy, HeuristicStore, MAX_CANDIDATES, MAX_COMMANDS_PER_CONTEXT,
    MAX_TRANSITIONS, PRIOR_MILLI, PRIOR_STEP_MILLI, WEIGHT_FREQ, WEIGHT_OUTCOME, WEIGHT_RECENCY,
    WEIGHT_TRANSITION, decay_milli,
};
pub use types::{
    BaselinePolicy, CmdCode, ExperiencePolicy, ExplainItem, ExplainRecord, PolicyId, PolicyVersion,
    Prediction, REASON_OUTCOME, REASON_PRIOR, REASON_RECENCY, REASON_TRANSITION,
    ReasonContribution,
};
