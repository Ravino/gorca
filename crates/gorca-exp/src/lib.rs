// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-exp`: pure deterministic experience heuristics, online recurrent model and
//! `gorca.exp.v1`/`gorca.exp.v2` checkpoint codecs (ADR-0039 §4).
//!
//! The crate owns the text-free context table, integer `exp.heur.v1` scoring, the GRU `gru.v1`
//! model (features, masked candidate head, canonical training/Adam, validation guard, RAM-only
//! replay), explain records and the checkpoint codecs plus private-file writer helpers. It is
//! neutral and tokio-free: no runtime, no transport, no raw text.

#![forbid(unsafe_code)]

pub mod checkpoint;
pub mod codec;
pub mod context;
pub mod error;
pub mod eval;
pub mod features;
pub mod heuristics;
pub mod map;
pub mod model;
pub mod train;
pub mod types;

pub use checkpoint::{
    EXP_V2_HEADER_BYTES, ExpCheckpoint, checkpoint_hash, checkpoint_meta_v2, decode_exp_any,
    decode_exp_v2, decode_exp_v2_with_map, encode_exp_v2, encode_exp_v2_with_map,
    migrate_exp_v1_to_v2,
};
pub use codec::{
    CHECKPOINT_HEADER_BYTES, CheckpointGate, InstallKey, PurgeReport, SaveToken, checkpoint_meta,
    decode_exp_v1, encode_exp_v1, hmac_sha256, purge_all_checkpoints, purge_checkpoint_file,
    read_checkpoint_file, remove_all_checkpoints, remove_checkpoint_file, write_checkpoint_file,
    write_checkpoint_file_guarded,
};
pub use context::{ContextFeatures, context_key, depth_bucket, role_bucket};
pub use error::ExpError;
pub use eval::{
    EntryScore, ReplayMetrics, bootstrap_delta_ci, context_from_entry, evaluate_entries_with,
    evaluate_heuristic, evaluate_model, evaluate_prior, evaluate_with, score_entry, top1_vectors,
};
pub use features::{
    EMBED_PARAMS, EMBED_ROWS, FEATURE_FIELDS, FEATURE_SCHEMA_V1, FIELD_DIMS, FIELD_EMBED_OFFSETS,
    FIELD_OFFSETS, FIELD_ORDER, FIELD_ROWS, FeatureField, MAX_CANDIDATES, MODEL_INPUT_DIM,
    MODEL_VOCAB, ModelInput, VOCAB_IDS, candidate_mask, command_of_slot, context_feature_indices,
    event_feature_indices, feature_indices, mask_slots, mask_to_bools, slot_of_command,
};
pub use heuristics::{
    CmdStats, HeuristicPolicy, HeuristicStore, MAX_CANDIDATES as HEUR_MAX_CANDIDATES,
    MAX_COMMANDS_PER_CONTEXT, MAX_TRANSITIONS, PRIOR_MILLI, PRIOR_STEP_MILLI, WEIGHT_FREQ,
    WEIGHT_OUTCOME, WEIGHT_RECENCY, WEIGHT_TRANSITION, decay_milli,
};
pub use map::{
    EXP_MAP_DIM, EXP_MAP_MAX_BYTES, EXP_MAP_MAX_COMMANDS, EXP_MAP_MAX_ITEMS, EXP_MAP_MODES,
    EXP_MAP_ROLES, EXP_MAP_VERSION, ExperienceMapBuild, ExperienceMapSample, ExperienceMapState,
    build_experience_map, context_vector,
};
pub use model::{
    BatchInput, DEFAULT_HIDDEN, DEFAULT_SEED, ExplainField, ExplainHidden, ExplainRaw,
    ForwardDetails, GruCache, GruConfig, GruModel, INIT_BOUND, INPUT_DIM, LEARNING_RATE,
    MAX_HIDDEN, MODEL_MILLI_SCALE, MODEL_MIN_EVENTS, MODEL_PARAM_ABS_MAX, MODEL_POLICY_ID,
    MODEL_SCHEMA, MODEL_SHRINK_K, MODEL_TABLE_VERSION, ModelPolicy, ModelState, ParamLayout,
    SECTION_NAMES, Section, SplitMix64, TRAIN_SEED, TrainDiagnostics, blend_weight, init_params,
    shrinkage_milli,
};
pub use train::{
    ADAM_BETA1, ADAM_BETA2, ADAM_EPS, ADAM_LR, BATCH_SIZE, BPTT_LEN, BatchJob, Divergence,
    GRAD_CLIP_NORM, GuardAction, GuardCheck, ModelTrainer, ONE_MINUS_BETA1, ONE_MINUS_BETA2,
    REPLAY_ENTRY_BYTES, REPLAY_MAX_BYTES, REPLAY_MAX_ENTRIES, ReplayBuffer, ReplayEntry,
    STEPS_PER_TRIGGER, TRAIN_EVENT_TRIGGER, TRAIN_IDLE, TRAIN_SLICE_BUDGET, TrainOutcome,
    VALIDATION_FRACTION, VALIDATION_GUARD_CHECKS, ValidationGuard, ce_from_milli_scores, ln_det,
    outcome_weight, prior_baseline_ce, replay_entry_from_commands,
};
pub use types::{
    BaselinePolicy, CmdCode, ExperiencePolicy, ExplainItem, ExplainRecord, FeatureAttribution,
    ModelExplain, PolicyId, PolicyVersion, Prediction, REASON_MODEL, REASON_OUTCOME, REASON_PRIOR,
    REASON_RECENCY, REASON_TRANSITION, ReasonContribution,
};
