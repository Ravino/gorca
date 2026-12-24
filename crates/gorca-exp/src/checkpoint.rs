// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca.exp.v2` checkpoint codec (ADR-0039 §4.4, `exp.gru.v1`): 80-byte header, v1
//! heuristic aggregates, theta + Adam moments and trailing SHA-256.
//!
//! The file contains no text, event trace, replay buffer or node ids. Loading is fail-closed:
//! magic/version/schema/flags/checksum, dimensions, counts, ordering, finiteness, bounds and
//! exact section length are all checked before state is accepted.

use gorca_layer::bounds::{
    MAX_CHECKPOINT_BYTES, MAX_HEURISTIC_BYTES, MAX_MODEL_PARAMS, MAX_REPLAY_BYTES,
};
use gorca_layer::experience::{
    EXP_FLAG_EXPERIENCE_MAP, EXP_FLAG_HEURISTICS, EXP_FLAG_MODEL, EXP_FORMAT_V1, EXP_FORMAT_V2,
};
use gorca_layer::{
    CheckpointTable, ChecksumKind, EXP_V2, Endianness, ExpCheckpointMeta, ExpModelMeta,
    HashedScopeKey, TrainerId,
};
use sha2::{Digest as _, Sha256};

use crate::codec::{
    CHECKPOINT_HEADER_BYTES, Reader, Writer, decode_exp_v1, decode_tables_body, encode_tables_body,
};
use crate::error::ExpError;
use crate::features::{FEATURE_SCHEMA_V1, MODEL_INPUT_DIM, MODEL_VOCAB};
use crate::map::{EXP_MAP_MAX_BYTES, ExperienceMapState};
use crate::model::{GruConfig, ModelState};
use crate::train::{ADAM_BETA1, ADAM_BETA2, VALIDATION_GUARD_CHECKS};

/// Trailing SHA-256 length.
const CHECKSUM_BYTES: usize = 32;
/// Model metadata block after the 56-byte common header.
const MODEL_META_BYTES: usize = 24;
/// Full v2 header length (`56 + 24`).
pub const EXP_V2_HEADER_BYTES: usize = CHECKPOINT_HEADER_BYTES + MODEL_META_BYTES;
/// Trainer discriminant for `TrainerId::GruV1`.
const TRAINER_GRU_V1: u8 = 1;
/// Sanity cap on load for sequential Adam power recomputation.
const MAX_ADAM_STEP: u32 = 1_000_000;

/// Decoded checkpoint of either format version.
///
/// The v2 variant carries the heuristics, model and optional map inline so callers pattern-match
/// the decoded state directly; boxing would make the public shape awkward for little gain.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum ExpCheckpoint {
    /// `gorca.exp.v1` (heuristics only).
    V1 {
        /// Validated metadata.
        meta: Box<ExpCheckpointMeta>,
        /// Heuristic aggregate store.
        store: crate::heuristics::HeuristicStore,
    },
    /// `gorca.exp.v2` (heuristics + recurrent model).
    V2 {
        /// Validated metadata.
        meta: Box<ExpCheckpointMeta>,
        /// Heuristic aggregate store.
        store: crate::heuristics::HeuristicStore,
        /// Model weights, Adam moments and integer metadata (no replay).
        model: ModelState,
        /// Optional experience-map codebook and counts (length-prefixed v2 section).
        map: Option<ExperienceMapState>,
    },
}

/// Encode a deterministic `gorca.exp.v2` checkpoint.
///
/// # Errors
/// Returns [`ExpError`] if the model state is invalid or the file would exceed the 4 MiB cap.
pub fn encode_exp_v2(
    store: &crate::heuristics::HeuristicStore,
    state: &ModelState,
) -> Result<Vec<u8>, ExpError> {
    encode_exp_v2_with_map(store, state, None)
}

/// Encode a deterministic `gorca.exp.v2` checkpoint with an optional length-prefixed experience
/// map section. `None` produces the exact 0.9a bytes (no map flag, no section).
///
/// # Errors
/// Returns [`ExpError`] if the model/map state is invalid or the file would exceed the 4 MiB cap.
pub fn encode_exp_v2_with_map(
    store: &crate::heuristics::HeuristicStore,
    state: &ModelState,
    map: Option<&ExperienceMapState>,
) -> Result<Vec<u8>, ExpError> {
    state.validate()?;
    let map_section = match map {
        Some(map) => Some(map.encode_checkpoint_section()?),
        None => None,
    };
    let aggregate = store.aggregate_meta();
    let contexts_len = u32::try_from(store.contexts.len()).map_err(|_| ExpError::StoreTooLarge)?;
    if contexts_len > 0xffff {
        return Err(ExpError::StoreTooLarge);
    }
    let transitions_len =
        u32::try_from(store.transitions.len()).map_err(|_| ExpError::StoreTooLarge)?;
    let params =
        u32::try_from(state.param_count()).map_err(|_| ExpError::ModelInvalid("param count"))?;
    if params > MAX_MODEL_PARAMS {
        return Err(ExpError::ModelInvalid("parameter count exceeds bound"));
    }
    let moments = params
        .checked_mul(2)
        .ok_or(ExpError::ModelInvalid("Adam moment count"))?;
    let adam_step = u32::try_from(state.adam_step)
        .map_err(|_| ExpError::ModelInvalid("Adam step exceeds u32"))?;
    if adam_step > MAX_ADAM_STEP {
        return Err(ExpError::ModelInvalid("Adam step exceeds bound"));
    }
    let body = encode_tables_body(store)?;
    let f32_bytes = state
        .param_count()
        .checked_mul(3)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ExpError::TooLarge(usize::MAX))?;
    let map_len = map_section.as_ref().map_or(0, Vec::len);
    let total_len = EXP_V2_HEADER_BYTES
        .checked_add(body.len())
        .and_then(|n| n.checked_add(f32_bytes))
        .and_then(|n| n.checked_add(map_len))
        .and_then(|n| n.checked_add(CHECKSUM_BYTES))
        .ok_or(ExpError::TooLarge(usize::MAX))?;
    if total_len > usize::try_from(MAX_CHECKPOINT_BYTES).unwrap_or(usize::MAX) {
        return Err(ExpError::TooLarge(total_len));
    }
    let config = state.config();
    let mut out = Writer::new();
    // Common header (56 bytes; identical prefix to gorca.exp.v1).
    out.0
        .extend_from_slice(&gorca_layer::bounds::CHECKPOINT_MAGIC);
    out.u16(EXP_FORMAT_V2);
    out.u16(FEATURE_SCHEMA_V1);
    let flags = EXP_FLAG_HEURISTICS
        | EXP_FLAG_MODEL
        | if map_section.is_some() {
            EXP_FLAG_EXPERIENCE_MAP
        } else {
            0
        };
    out.u32(flags);
    out.u32(store.created_day);
    out.u32(store.updated_day);
    out.u64(store.scope.0);
    out.u64(store.total_events);
    out.u64(store.dropped_events);
    out.u32(store.updated_day);
    out.u32(contexts_len);
    out.u32(transitions_len);
    // Model metadata (24 bytes).
    out.u16(config.hidden());
    out.u16(config.input_dim());
    out.u16(config.vocab());
    out.0.push(TRAINER_GRU_V1);
    out.0.push(VALIDATION_GUARD_CHECKS);
    out.u32(params);
    out.u32(moments);
    out.u32(adam_step);
    out.u32(u32::try_from(MAX_REPLAY_BYTES).unwrap_or(u32::MAX));
    debug_assert_eq!(out.0.len(), EXP_V2_HEADER_BYTES);
    out.0.extend_from_slice(&body);
    for v in &state.params {
        out.f32(*v);
    }
    for v in &state.adam_m {
        out.f32(*v);
    }
    for v in &state.adam_v {
        out.f32(*v);
    }
    if let Some(section) = &map_section {
        out.0.extend_from_slice(section);
    }
    let digest = Sha256::digest(&out.0);
    out.0.extend_from_slice(&digest);
    debug_assert_eq!(out.0.len(), total_len);
    debug_assert_eq!(aggregate.last_day, store.updated_day);
    Ok(out.0)
}

/// Decode and validate a `gorca.exp.v2` checkpoint fail-closed.
///
/// # Errors
/// Returns a typed error for corruption, unknown/newer version, bad flags, non-finite weights,
/// dimension/length mismatches, trailing bytes or exceeded bounds.
pub fn decode_exp_v2(
    bytes: &[u8],
) -> Result<
    (
        ExpCheckpointMeta,
        crate::heuristics::HeuristicStore,
        ModelState,
    ),
    ExpError,
> {
    let (meta, store, model, _map) = decode_exp_v2_with_map(bytes)?;
    Ok((meta, store, model))
}

/// Decode a `gorca.exp.v2` checkpoint including the optional map section.
///
/// # Errors
/// Returns a typed error for corruption, unknown/newer version, bad flags, non-finite weights,
/// dimension/length mismatches, trailing bytes or exceeded bounds.
pub fn decode_exp_v2_with_map(
    bytes: &[u8],
) -> Result<
    (
        ExpCheckpointMeta,
        crate::heuristics::HeuristicStore,
        ModelState,
        Option<ExperienceMapState>,
    ),
    ExpError,
> {
    let min_len = EXP_V2_HEADER_BYTES + CHECKSUM_BYTES;
    if bytes.len() < min_len {
        return Err(ExpError::Truncated);
    }
    if bytes.len() > usize::try_from(MAX_CHECKPOINT_BYTES).unwrap_or(usize::MAX) {
        return Err(ExpError::TooLarge(bytes.len()));
    }
    let content_len = bytes.len() - CHECKSUM_BYTES;
    let (content, trailer) = bytes.split_at(content_len);
    let expected = Sha256::digest(content);
    if expected.as_slice() != trailer {
        return Err(ExpError::ChecksumMismatch);
    }
    let mut r = Reader::new(content);
    let magic = r.take(4)?;
    if magic != gorca_layer::bounds::CHECKPOINT_MAGIC {
        return Err(ExpError::BadMagic);
    }
    let format = r.u16()?;
    if format != EXP_FORMAT_V2 {
        return Err(ExpError::UnsupportedVersion(format));
    }
    let feature_schema = r.u16()?;
    if feature_schema != FEATURE_SCHEMA_V1 {
        return Err(ExpError::UnsupportedVersion(feature_schema));
    }
    let flags = r.u32()?;
    let expected_flags = EXP_FLAG_HEURISTICS | EXP_FLAG_MODEL;
    let with_map = flags & EXP_FLAG_EXPERIENCE_MAP != 0;
    if flags != expected_flags && flags != expected_flags | EXP_FLAG_EXPERIENCE_MAP {
        return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
            "v2 flags must be heuristics+model (+ optional experience map)",
        )));
    }
    let created_day = r.u32()?;
    let updated_day = r.u32()?;
    if created_day > updated_day {
        return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
            "created day after updated day",
        )));
    }
    let scope = HashedScopeKey::from_hmac_tag(r.u64()?);
    let total_events = r.u64()?;
    let dropped_events = r.u64()?;
    let last_day = r.u32()?;
    if last_day != updated_day {
        return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
            "last day does not match updated day",
        )));
    }
    let contexts_len = r.u32()?;
    let transitions_len = r.u32()?;

    // Model metadata (24 bytes).
    let hidden = r.u16()?;
    let input_dim = r.u16()?;
    let vocab = r.u16()?;
    let trainer_byte = r.take(1)?[0];
    let guard_checks = r.take(1)?[0];
    let param_count = r.u32()?;
    let moment_count = r.u32()?;
    let adam_step = r.u32()?;
    let replay_bytes = r.u32()?;
    if trainer_byte != TRAINER_GRU_V1 {
        return Err(ExpError::ModelInvalid("unsupported model trainer"));
    }
    if guard_checks == 0 {
        return Err(ExpError::ModelInvalid(
            "validation guard checks must be non-zero",
        ));
    }
    if usize::from(input_dim) != MODEL_INPUT_DIM || usize::from(vocab) != MODEL_VOCAB {
        return Err(ExpError::ModelInvalid(
            "model input/vocabulary dimension mismatch",
        ));
    }
    if u64::from(replay_bytes) > MAX_REPLAY_BYTES {
        return Err(ExpError::ModelInvalid("replay budget exceeds bound"));
    }
    if adam_step > MAX_ADAM_STEP {
        return Err(ExpError::ModelInvalid("Adam step exceeds bound"));
    }
    let config = GruConfig::from_parts(hidden, input_dim, vocab)?;
    let expected_count = config.param_count();
    if usize::try_from(param_count).unwrap_or(usize::MAX) != expected_count {
        return Err(ExpError::ModelInvalid("parameter count mismatch"));
    }
    if param_count > MAX_MODEL_PARAMS {
        return Err(ExpError::ModelInvalid("parameter count exceeds bound"));
    }
    if u64::from(moment_count) != u64::from(param_count).saturating_mul(2) {
        return Err(ExpError::ModelInvalid("Adam moment count mismatch"));
    }

    let store = decode_tables_body(
        &mut r,
        scope,
        created_day,
        updated_day,
        total_events,
        dropped_events,
        contexts_len,
        transitions_len,
    )?;
    let need = expected_count.saturating_mul(4).saturating_mul(3);
    if r.remaining() < need {
        return Err(ExpError::Truncated);
    }
    if !with_map && r.remaining() != need {
        return Err(ExpError::TrailingBytes);
    }
    let mut params = Vec::with_capacity(expected_count);
    for _ in 0..expected_count {
        params.push(r.f32()?);
    }
    let mut adam_m = Vec::with_capacity(expected_count);
    for _ in 0..expected_count {
        adam_m.push(r.f32()?);
    }
    let mut adam_v = Vec::with_capacity(expected_count);
    for _ in 0..expected_count {
        adam_v.push(r.f32()?);
    }
    let map = if with_map {
        let len = usize::try_from(r.u32()?).unwrap_or(usize::MAX);
        if len > EXP_MAP_MAX_BYTES {
            return Err(ExpError::TooLarge(len));
        }
        let section = r.take(len)?;
        if r.remaining() != 0 {
            return Err(ExpError::TrailingBytes);
        }
        Some(ExperienceMapState::decode_section(section)?)
    } else {
        if r.remaining() != 0 {
            return Err(ExpError::TrailingBytes);
        }
        None
    };
    let mut b1_pow = 1.0_f32;
    let mut b2_pow = 1.0_f32;
    for _ in 0..adam_step {
        b1_pow *= ADAM_BETA1;
        b2_pow *= ADAM_BETA2;
    }
    // `observations` and `enabled` are session state, not checkpoint fields: the reference
    // `gorca.exp.v2` layout stores only theta/m/v/adam_step (SPEC.md section 9), cold-start
    // shrinkage counts valid events ingested in the running session, and a rollback disables
    // the model "for the session" (ADR-0039 section 4.3). A reload therefore starts cold and
    // enabled; the next training trigger revalidates before the model is blended.
    let state = ModelState {
        config,
        seed: crate::model::DEFAULT_SEED,
        observations: 0,
        adam_step: u64::from(adam_step),
        b1_pow,
        b2_pow,
        enabled: true,
        params,
        adam_m,
        adam_v,
    };
    state.validate()?;

    let aggregate = store.aggregate_meta();
    if aggregate.bytes_estimate > MAX_HEURISTIC_BYTES
        || store.estimated_bytes() > usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX)
    {
        return Err(ExpError::StoreTooLarge);
    }
    let total_bytes = u32::try_from(bytes.len()).map_err(|_| ExpError::TooLarge(bytes.len()))?;
    let model_meta = ExpModelMeta {
        hidden_size: hidden,
        input_dim,
        vocab_size: vocab,
        param_count,
        adam_moment_count: moment_count,
        adam_step,
        replay_bytes,
        trainer: TrainerId::GruV1,
        validation_guard_checks: guard_checks,
    };
    let table_versions = if map.is_some() {
        vec![
            CheckpointTable::ExpHeurV1,
            CheckpointTable::ExpGruV1,
            CheckpointTable::ExpMapV1,
        ]
    } else {
        vec![CheckpointTable::ExpHeurV1, CheckpointTable::ExpGruV1]
    };
    let meta = ExpCheckpointMeta {
        magic: gorca_layer::bounds::CHECKPOINT_MAGIC,
        format_version: EXP_FORMAT_V2,
        contract: EXP_V2,
        endianness: Endianness::Little,
        scope,
        feature_schema,
        table_versions,
        created_day,
        updated_day,
        aggregate,
        model: Some(model_meta),
        trainer: TrainerId::GruV1,
        flags,
        total_bytes,
        checksum: ChecksumKind::Sha256,
    };
    meta.validate()?;
    Ok((meta, store, state, map))
}

/// Decode either `gorca.exp.v1` or `gorca.exp.v2`, dispatching on the header format version.
///
/// # Errors
/// Returns a typed fail-closed error for corrupt, truncated, oversized or unknown-version files.
pub fn decode_exp_any(bytes: &[u8]) -> Result<ExpCheckpoint, ExpError> {
    if bytes.len() < 6 {
        return Err(ExpError::Truncated);
    }
    let format = u16::from_le_bytes([bytes[4], bytes[5]]);
    match format {
        EXP_FORMAT_V1 => {
            let (meta, store) = decode_exp_v1(bytes)?;
            Ok(ExpCheckpoint::V1 {
                meta: Box::new(meta),
                store,
            })
        }
        EXP_FORMAT_V2 => {
            let (meta, store, model, map) = decode_exp_v2_with_map(bytes)?;
            Ok(ExpCheckpoint::V2 {
                meta: Box::new(meta),
                store,
                model,
                map,
            })
        }
        other => Err(ExpError::UnsupportedVersion(other)),
    }
}

/// Pure migration `gorca.exp.v1` → `gorca.exp.v2`: preserves the heuristic aggregates and
/// creates a freshly initialized, deterministic model state (`observation = 0`, cold start).
///
/// # Errors
/// Returns a typed error if the v1 bytes are invalid or the migrated checkpoint cannot round
/// trip its bounds.
pub fn migrate_exp_v1_to_v2(
    v1_bytes: &[u8],
    config: GruConfig,
    seed: u64,
) -> Result<
    (
        ExpCheckpointMeta,
        crate::heuristics::HeuristicStore,
        ModelState,
    ),
    ExpError,
> {
    let (_, store) = decode_exp_v1(v1_bytes)?;
    let state = ModelState::fresh(config, seed)?;
    let encoded = encode_exp_v2(&store, &state)?;
    decode_exp_v2(&encoded)
}

/// Canonical SHA-256 over a checkpoint file (deterministic for byte-identical encodes).
#[must_use]
pub fn checkpoint_hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Convenience metadata description of an encoded v2 checkpoint.
///
/// # Errors
/// Returns a typed error if the checkpoint is invalid.
pub fn checkpoint_meta_v2(bytes: &[u8]) -> Result<ExpCheckpointMeta, ExpError> {
    decode_exp_v2(bytes).map(|(meta, _, _)| meta)
}
