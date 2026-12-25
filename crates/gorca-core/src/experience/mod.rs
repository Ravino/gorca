// SPDX-License-Identifier: GPL-3.0-or-later
//! Local experience layer runtime (ADR-0039 §4): text-free event collection, the deterministic
//! heuristics worker, checkpoint I/O and the layer health/status view.
//!
//! The master flag is on by default with a `false` kill-switch: an off runtime allocates no
//! ring, worker, channel, cache or file. Events are collected on explicit eligible navigation commands only, after the
//! fail-closed privacy gate; no raw text, node id, URL or timestamp enters the event.

mod commands;
mod runtime;
mod worker;

pub use commands::{
    context_name_of_base, is_navigation_candidate, navigation_candidates,
    navigation_candidates_for_context,
};
pub use gorca_exp::{
    BaselinePolicy, CmdCode, ContextFeatures, ExperiencePolicy, ExplainItem, ExplainRecord,
    HeuristicPolicy, HeuristicStore, ModelPolicy, PolicyId, PolicyVersion, Prediction,
};
pub(crate) use runtime::ExperienceMapSnapshot;
pub use runtime::{
    CHECKPOINT_IO_DEADLINE, CHECKPOINT_SAVE_INTERVAL, EVENT_RING_CAPACITY, EXP_QUERY_DEADLINE,
    EXPERIENCE_QUEUE, ExperienceCounters, ExperienceCountersSnapshot, ExperienceRequest,
    ExperienceRuntime, MODEL_REPLAY_MAX_BYTES, MODEL_TRAIN_EVENTS, MODEL_TRAIN_IDLE,
    MODEL_TRAIN_SLICE, ResetDispatch, ResetOutcome, current_day,
};
pub use worker::run_worker_supervised;
