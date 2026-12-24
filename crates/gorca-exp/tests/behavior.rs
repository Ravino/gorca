// SPDX-License-Identifier: GPL-3.0-or-later
//! 0.9a model behavior: replay bounds, determinism, learning, masked head, guard rollback,
//! NaN fault, checkpoint corruption/privacy/disk failures and v1→v2 migration.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::too_many_lines,
    clippy::useless_vec,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::items_after_statements,
    clippy::too_many_arguments,
    clippy::redundant_closure_for_method_calls,
    clippy::field_reassign_with_default,
    clippy::float_cmp
)]

use std::os::unix::fs::PermissionsExt as _;

use gorca_exp::{
    ADAM_BETA1, ExpCheckpoint, ExpError, ExperiencePolicy, GruConfig, GruModel, HeuristicStore,
    MODEL_MIN_EVENTS, ModelPolicy, ModelState, ModelTrainer, REPLAY_ENTRY_BYTES, REPLAY_MAX_BYTES,
    REPLAY_MAX_ENTRIES, ReplayBuffer, ReplayEntry, TrainOutcome, candidate_mask, decode_exp_any,
    decode_exp_v2, encode_exp_v1, encode_exp_v2, feature_indices, migrate_exp_v1_to_v2,
    outcome_weight, prior_baseline_ce, replay_entry_from_commands, write_checkpoint_file,
};
use gorca_layer::{ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, NodeClass, OutcomeCode};
use sha2::{Digest as _, Sha256};

fn feature_rows(mode: u8, role: u16, prev_slot: u8) -> [u8; 10] {
    [
        mode,
        u8::try_from(role).unwrap_or(0),
        1,
        prev_slot,
        7,
        0,
        3,
        0,
        1,
        0,
    ]
}

fn training_entry(target: u8, mask: u64, segment: u32, step: u32) -> ReplayEntry {
    ReplayEntry::from_parts(feature_rows(1, 28, 0), target, 1.0, mask, segment, step)
        .expect("entry")
}

fn learned_replay() -> ReplayBuffer {
    // Habituation: QuicknavNextHeading (slot 23) is the target among browse habits.
    let cands = [
        105u16, 106, 117, 118, 145, 146, 147, 148, 161, 162, 163, 164, 137, 143, 149, 101,
    ];
    let mask = candidate_mask(&cands).expect("mask");
    let target = gorca_exp::slot_of_command(117);
    let mut buf = ReplayBuffer::new();
    for i in 0..300u32 {
        let mut entry = training_entry(target, mask, 1, i);
        entry.feats = feature_rows(1, 28, if i % 2 == 0 { 23 } else { 0 });
        buf.push(entry);
    }
    buf
}

fn policy_from_trainer(trainer: &ModelTrainer) -> ModelPolicy {
    trainer.policy().expect("policy")
}

#[test]
fn replay_records_are_32_bytes_and_bounded_with_drop_oldest() {
    assert_eq!(REPLAY_ENTRY_BYTES, 32);
    assert_eq!(std::mem::size_of::<ReplayEntry>(), 32);
    assert_eq!(REPLAY_MAX_BYTES, 4 * 1024 * 1024);
    assert_eq!(REPLAY_MAX_ENTRIES, 131_072);
    let mut small = ReplayBuffer::with_capacity_bytes(32 * 4);
    assert_eq!(small.capacity_entries(), 4);
    let mask = candidate_mask(&[117]).expect("mask");
    let target = gorca_exp::slot_of_command(117);
    for i in 0..6u32 {
        small.push(training_entry(target, mask, 1, i));
    }
    assert_eq!(small.len(), 4);
    assert_eq!(small.bytes(), 128);
    assert_eq!(small.dropped(), 2);
    assert_eq!(small.entry_at(0).expect("first").step, 2);
    assert_eq!(small.entry_at(3).expect("last").step, 5);
    // Validation split is the last ~10 % temporal tail.
    assert_eq!(small.validation_len(), 0);
    let mut ten = ReplayBuffer::new();
    for i in 0..10u32 {
        ten.push(training_entry(target, mask, 1, i));
    }
    assert_eq!(ten.validation_len(), 1);
    assert_eq!(ten.train_len(), 9);
    assert_eq!(ten.entry_at(ten.validation_start()).expect("val").step, 9);
    let mut maxed = ReplayBuffer::new();
    for i in 0..=(REPLAY_MAX_ENTRIES as u32) {
        maxed.push(training_entry(target, mask, 1, i));
    }
    assert_eq!(maxed.len(), REPLAY_MAX_ENTRIES);
    assert_eq!(maxed.bytes(), REPLAY_MAX_BYTES);
    assert_eq!(maxed.dropped(), 1);
    assert_eq!(maxed.entry_at(0).expect("oldest").step, 1);
}

#[test]
fn outcome_weights_match_frozen_table() {
    assert_eq!(outcome_weight(OutcomeCode::Advanced.code()), 1.0);
    assert_eq!(outcome_weight(OutcomeCode::Repeated.code()), 0.5);
    assert_eq!(outcome_weight(OutcomeCode::Skipped.code()), 0.25);
    assert_eq!(outcome_weight(OutcomeCode::Activated.code()), 1.0);
    assert_eq!(outcome_weight(OutcomeCode::Back.code()), 0.5);
    assert_eq!(outcome_weight(OutcomeCode::Stayed.code()), 0.25);
    assert_eq!(outcome_weight(OutcomeCode::Cancelled.code()), 0.25);
    assert_eq!(outcome_weight(255), 0.25);
}

#[test]
fn training_is_deterministic_and_learns_under_the_mask() {
    let buf = learned_replay();
    let mut a = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("trainer");
    let mut b = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("trainer");
    a.note_observations(300);
    b.note_observations(300);
    let outcome_a = a.train_batch(&buf, &prior_baseline_ce);
    let outcome_b = b.train_batch(&buf, &prior_baseline_ce);
    assert!(matches!(
        outcome_a,
        TrainOutcome::Applied { .. } | TrainOutcome::Diverged(_)
    ));
    assert_eq!(outcome_a, outcome_b, "deterministic trigger outcome");
    assert_eq!(a.state().params.len(), 11_036);
    assert_eq!(
        a.state()
            .params
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        b.state()
            .params
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>()
    );
    assert_eq!(a.adam_step(), b.adam_step());
    assert_eq!(a.adam_step(), u64::from(gorca_exp::STEPS_PER_TRIGGER));

    // A second trigger on a deterministic habit improves held-out model CE.
    let mut trainer =
        ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("trainer");
    trainer.note_observations(300);
    let _ = trainer
        .train_batch(&buf, &prior_baseline_ce)
        .expect_applied();
    let first_ce = trainer.validation_model_ce(&buf).expect("ce");
    for _ in 0..5 {
        let _ = trainer.train_batch(&buf, &prior_baseline_ce);
    }
    let later_ce = trainer.validation_model_ce(&buf).expect("ce");
    assert!(
        later_ce <= first_ce,
        "CE improved: {first_ce} -> {later_ce}"
    );
    let worse_prior = prior_baseline_ce(buf.entry_at(0).expect("entry"));
    assert!(later_ce < worse_prior + 5.0);
    let policy = policy_from_trainer(&trainer);
    assert!(policy.is_warm());
    assert!(
        policy
            .rank_with_base(
                &context(),
                &[cmd(89), cmd(117), cmd(90), cmd(105), cmd(106)],
                None
            )
            .is_some()
    );
}

trait AppliedExpect {
    fn expect_applied(self) -> Self;
}
impl AppliedExpect for TrainOutcome {
    fn expect_applied(self) -> Self {
        assert!(
            !matches!(self, TrainOutcome::NoData),
            "expected training data"
        );
        self
    }
}

#[test]
fn masked_head_ignores_unmasked_slots_and_invalid_targets() {
    let model = GruModel::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("model");
    let mask = candidate_mask(&[117, 137]).expect("mask");
    let mut batch = gorca_exp::BatchInput::zeros(1, 2).expect("batch");
    batch.feats[0] = feature_rows(1, 28, 0);
    batch.masks[0] = gorca_exp::mask_to_bools(mask);
    batch.targets[0] = gorca_exp::slot_of_command(117);
    batch.weights[0] = 1.0;
    batch.valid[0] = true;
    // Second step has no mask and an invalid target: it must not affect the loss.
    batch.feats[1] = feature_rows(1, 49, 23);
    batch.masks[1] = gorca_exp::mask_to_bools(0);
    batch.targets[1] = gorca_exp::slot_of_command(137);
    batch.valid[1] = false;
    let details = model.forward_batch_details(&batch).expect("details");
    assert_eq!(details.n_valid, 1);
    for slot in 0..48 {
        let p = details.probs[slot];
        if slot == 23 || slot == 25 {
            assert!(p > 0.0 && p <= 1.0, "masked prob slot {slot} = {p}");
        } else {
            assert_eq!(p, 0.0, "unmasked prob slot {slot}");
        }
    }
    assert!((details.probs[23] + details.probs[25] - 1.0).abs() < 1e-5);
    assert!(details.ce[1] == 0.0, "invalid step CE stays zero");
    let diag = model
        .clone()
        .train_step(&batch, 0.01, false, false)
        .expect("raw");
    assert_eq!(diag.n_valid, 1);
    assert!(diag.grad.is_some());
    let nan_batch = gorca_exp::BatchInput {
        weights: vec![f32::NAN, 0.0],
        ..batch
    };
    let mut nan_model = model.clone();
    let nan = nan_model
        .train_step(&nan_batch, 0.01, true, true)
        .expect("nan step");
    assert!(
        nan.non_finite || nan.loss.is_nan(),
        "NaN must not commit silently"
    );
    if !nan.non_finite {
        assert!(!nan.updated);
        assert_eq!(nan_model.adam_step, 0);
    }
}

#[test]
fn guard_rolls_back_after_three_bad_checks_and_good_resets_counter() {
    let buf = learned_replay();
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(300);
    let initial = trainer.state();
    // Good validation (huge baseline) updates last_good and resets the bad counter.
    let good = |_e: &ReplayEntry| 1_000_000.0_f32;
    let out = trainer.train_batch(&buf, &good);
    assert!(matches!(
        out,
        TrainOutcome::Applied {
            model_ce: Some(_),
            ..
        }
    ));
    let after_good = trainer.state();
    assert_ne!(after_good.params, initial.params);
    // Two bad triggers are tolerated and do not roll back yet.
    let bad = |_e: &ReplayEntry| 0.0_f32;
    assert!(matches!(
        trainer.train_batch(&buf, &bad),
        TrainOutcome::Applied { .. }
    ));
    assert!(!trainer.is_disabled());
    assert!(matches!(
        trainer.train_batch(&buf, &bad),
        TrainOutcome::Applied { .. }
    ));
    assert!(!trainer.is_disabled());
    // A good check resets the consecutive counter.
    assert!(matches!(
        trainer.train_batch(&buf, &good),
        TrainOutcome::Applied { .. }
    ));
    let last_good = trainer.state();
    // Three consecutive bad triggers roll back to last_good and disable the session.
    assert!(matches!(
        trainer.train_batch(&buf, &bad),
        TrainOutcome::Applied { .. }
    ));
    assert!(matches!(
        trainer.train_batch(&buf, &bad),
        TrainOutcome::Applied { .. }
    ));
    assert_eq!(
        trainer.train_batch(&buf, &bad),
        TrainOutcome::Diverged(gorca_exp::Divergence::ValidationWorse)
    );
    assert!(trainer.is_disabled());
    assert!(trainer.guard().is_tripped());
    assert_eq!(
        trainer.state().params,
        last_good.params,
        "rollback restores last good bit-exactly"
    );
    assert_eq!(trainer.state().adam_m, last_good.adam_m);
    assert_eq!(trainer.state().adam_v, last_good.adam_v);
    assert_eq!(trainer.adam_step(), last_good.adam_step);
    assert!(!trainer.state().enabled);
    assert!(trainer.begin_batch(&buf).is_none());
    assert!(
        ModelPolicy::from_state(&trainer.state())
            .expect("policy")
            .rank(&context(), &[cmd(117)])
            .is_none()
    );
}

#[test]
fn non_finite_fault_restores_last_good_and_disables_without_commit() {
    let buf = learned_replay();
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(300);
    let good = |_e: &ReplayEntry| 1_000_000.0_f32;
    assert!(matches!(
        trainer.train_batch(&buf, &good),
        TrainOutcome::Applied { .. }
    ));
    let last_good = trainer.state();
    trainer.poison_weights();
    let outcome = trainer.train_batch(&buf, &good);
    assert_eq!(
        outcome,
        TrainOutcome::Diverged(gorca_exp::Divergence::NonFinite)
    );
    assert!(trainer.is_disabled());
    assert_eq!(trainer.state().params, last_good.params);
    assert_eq!(trainer.state().adam_m, last_good.adam_m);
    assert_eq!(trainer.state().adam_v, last_good.adam_v);
    assert!(trainer.guard().is_tripped());
    // NaN validation is a separate fault with the same fail-closed result.
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(300);
    let nan = |_e: &ReplayEntry| f32::NAN;
    assert_eq!(
        trainer.train_batch(&buf, &nan),
        TrainOutcome::Diverged(gorca_exp::Divergence::ValidationNonFinite)
    );
    assert!(trainer.is_disabled());
}

#[test]
fn cold_start_policy_is_baseline_until_ready() {
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(MODEL_MIN_EVENTS - 1);
    let mut state = trainer.state();
    state.adam_step = 1;
    state.b1_pow = ADAM_BETA1;
    let policy = ModelPolicy::from_state(&state).expect("policy");
    assert!(!policy.is_warm());
    assert!(policy.rank(&context(), &[cmd(117)]).is_none());
    let mut ready = state.clone();
    ready.observations = MODEL_MIN_EVENTS;
    let policy = ModelPolicy::from_state(&ready).expect("policy");
    assert!(policy.is_warm());
    assert!(policy.rank(&context(), &[cmd(117)]).is_some());
    let mut disabled = ready;
    disabled.enabled = false;
    assert!(!ModelPolicy::from_state(&disabled).expect("p").is_warm());
}

fn context() -> gorca_exp::ContextFeatures {
    gorca_exp::ContextFeatures {
        mode: 1,
        role_bucket: 1,
        depth_bucket: 1,
        role: 28,
        depth: 4,
        prev_command: Some(gorca_exp::CmdCode(117)),
        prev_outcome: Some(0),
        status: 0,
        landmark: 3,
        channel: 0,
        dwell: 1,
        item_class: 0,
        day: 19_000,
        scope: HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788),
    }
}

fn cmd(id: u16) -> gorca_exp::CmdCode {
    gorca_exp::CmdCode(id)
}

fn event(seq: u64, day: u32, command: u16, outcome: u8) -> ExpEvent {
    ExpEvent {
        seq,
        day,
        scope: HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788),
        mode: 1,
        channel: ChannelCode::Key.code(),
        command,
        prev_command: None,
        node: NodeClass {
            role: 28,
            parent_role: 36,
            depth: 8,
            flags: 0,
            children: 2,
            has_text: true,
            view_mask: 3,
            status: 0,
            landmark: 3,
        },
        outcome,
        dwell: DwellBucket::Under1S.code(),
        chooser_rank: None,
        item_class: 0,
    }
}

fn store_fixture() -> HeuristicStore {
    let mut store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788), 0);
    for (i, (cmd_id, outcome)) in [(117u16, 0u8), (137, 0), (117, 1)].iter().enumerate() {
        store
            .apply_event(&event(i as u64 + 1, 19_000 + i as u32, *cmd_id, *outcome))
            .expect("valid event");
    }
    store
}

fn trained_state() -> (HeuristicStore, ModelState) {
    let mut state = GruModel::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("model");
    state.adam_step = 1;
    state.b1_pow = ADAM_BETA1;
    state.params[0] = 0.0123;
    state.adam_m[10] = 0.001;
    state.adam_v[10] = 0.002;
    (store_fixture(), state)
}

fn rehash(mut bytes: Vec<u8>) -> Vec<u8> {
    let content_len = bytes.len() - 32;
    let digest = Sha256::digest(&bytes[..content_len]);
    bytes[content_len..].copy_from_slice(&digest);
    bytes
}

#[test]
fn v1_migration_preserves_aggregates_and_starts_model_cold() {
    let store = store_fixture();
    let v1 = encode_exp_v1(&store).expect("v1");
    let (meta, migrated, state) =
        migrate_exp_v1_to_v2(&v1, GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("migrate");
    assert_eq!(migrated.total_events(), 3);
    assert_eq!(state.observations, 0);
    assert_eq!(state.adam_step, 0);
    assert!(
        meta.table_versions
            .contains(&gorca_layer::CheckpointTable::ExpGruV1)
    );
    assert_eq!(meta.model.as_ref().expect("model").vocab_size, 48);
    let bytes = encode_exp_v2(&migrated, &state).expect("v2");
    assert_eq!(hex(&gorca_exp::checkpoint_hash(&bytes)).len(), 64);
    let decoded = decode_exp_any(&bytes).expect("decode");
    match decoded {
        ExpCheckpoint::V2 {
            store: s, model, ..
        } => {
            assert_eq!(s.total_events(), 3);
            assert_eq!(model.adam_step, 0);
            assert_eq!(model.b1_pow, 1.0);
            assert_eq!(model.b2_pow, 1.0);
        }
        ExpCheckpoint::V1 { .. } => panic!("expected v2"),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[test]
fn checkpoint_corruption_nan_and_bounds_fail_closed() {
    let (store, state) = trained_state();
    let bytes = encode_exp_v2(&store, &state).expect("encode");
    assert!(decode_exp_v2(&bytes).is_ok());

    // Bad checksum / any single bit flip.
    let mut corrupted = bytes.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0x01;
    assert!(matches!(
        decode_exp_v2(&corrupted),
        Err(ExpError::ChecksumMismatch)
    ));

    // Truncation and oversized files.
    assert!(matches!(
        decode_exp_v2(&bytes[..10]),
        Err(ExpError::Truncated)
    ));
    assert!(matches!(
        decode_exp_v2(&vec![0u8; 4 * 1024 * 1024 + 1]),
        Err(ExpError::TooLarge(_))
    ));

    // Header field corruption with a valid recomputed checksum.
    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_exp_v2(&rehash(bad_magic)),
        Err(ExpError::BadMagic)
    ));
    let mut bad_format = bytes.clone();
    bad_format[4] = 3;
    assert!(matches!(
        decode_exp_v2(&rehash(bad_format)),
        Err(ExpError::UnsupportedVersion(3))
    ));
    let mut bad_flags = bytes.clone();
    bad_flags[8] = 1;
    assert!(decode_exp_v2(&rehash(bad_flags)).is_err());
    let mut bad_hidden = bytes.clone();
    bad_hidden[56] = 33;
    assert!(decode_exp_v2(&rehash(bad_hidden)).is_err());
    let mut bad_vocab = bytes.clone();
    bad_vocab[60] = 49;
    assert!(decode_exp_v2(&rehash(bad_vocab)).is_err());
    let mut bad_trainer = bytes.clone();
    bad_trainer[62] = 9;
    assert!(decode_exp_v2(&rehash(bad_trainer)).is_err());
    let mut bad_guard = bytes.clone();
    bad_guard[63] = 0;
    assert!(decode_exp_v2(&rehash(bad_guard)).is_err());
    let mut bad_step = bytes.clone();
    bad_step[72..76].copy_from_slice(&(u32::MAX).to_le_bytes());
    assert!(decode_exp_v2(&rehash(bad_step)).is_err());
    let mut bad_replay = bytes.clone();
    bad_replay[76..80].copy_from_slice(&(4u32 * 1024 * 1024 + 1).to_le_bytes());
    assert!(decode_exp_v2(&rehash(bad_replay)).is_err());
    let mut created_after = bytes.clone();
    created_after[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode_exp_v2(&rehash(created_after)).is_err());

    // Trailing bytes and truncated model section (with valid checksum).
    let mut trailing = bytes[..bytes.len() - 32].to_vec();
    trailing.extend_from_slice(&[0u8; 4]);
    let digest = Sha256::digest(&trailing);
    trailing.extend_from_slice(&digest);
    assert!(matches!(
        decode_exp_v2(&trailing),
        Err(ExpError::TrailingBytes)
    ));
    let short_content = &bytes[..bytes.len() - 36];
    let digest = Sha256::digest(short_content);
    let mut short = short_content.to_vec();
    short.extend_from_slice(&digest);
    assert!(decode_exp_v2(&short).is_err());

    // Non-finite and out-of-bound parameter/moment values fail closed.
    for field in 0..3 {
        for (value, want_non_finite) in [
            (f32::NAN, true),
            (f32::INFINITY, true),
            (2_000_000.0, false),
        ] {
            let mut bad = state.clone();
            let target = match field {
                0 => &mut bad.params[5],
                1 => &mut bad.adam_m[5],
                _ => &mut bad.adam_v[5],
            };
            *target = value;
            let result = encode_exp_v2(&store, &bad);
            if want_non_finite {
                assert!(matches!(result, Err(ExpError::NonFinite)));
            } else {
                assert!(matches!(result, Err(ExpError::ModelInvalid(_))));
            }
        }
    }
    // Header NaN theta on disk is rejected on decode.
    let mut nan_bytes = bytes.clone();
    let theta_offset = bytes.len() - 32 - 3 * state.param_count() * 4;
    nan_bytes[theta_offset..theta_offset + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    let nan_bytes = rehash(nan_bytes);
    assert!(matches!(
        decode_exp_v2(&nan_bytes),
        Err(ExpError::NonFinite)
    ));
    // No text, URLs, identifiers or observations counters in canonical bytes.
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(String::from_utf8_lossy(&bytes).matches("secret").count(), 0);
    assert!(!text.contains("Alice") && !text.contains("http"));
    // Observations are runtime-only and not encoded: changing them keeps bytes identical.
    let mut same = state.clone();
    same.observations = 999_999;
    assert_eq!(encode_exp_v2(&store, &same).expect("same"), bytes);
}

#[test]
fn checkpoint_rotation_disk_failure_and_reset_are_safe() {
    let dir = std::env::temp_dir().join(format!(
        "gorca-exp-v2-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let scope = HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788);
    let (store, state) = trained_state();
    let bytes = encode_exp_v2(&store, &state).expect("encode");
    write_checkpoint_file(&dir, scope, &bytes).expect("first save");
    let path = dir.join(format!("{}.exp", scope.file_component()));
    assert_eq!(
        std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&dir).expect("dir").permissions().mode() & 0o777,
        0o700
    );
    let mut second = state.clone();
    second.params[0] = 0.25;
    let bytes2 = encode_exp_v2(&store, &second).expect("encode2");
    write_checkpoint_file(&dir, scope, &bytes2).expect("second save");
    let prev = dir.join(format!("{}.exp.1", scope.file_component()));
    assert_eq!(std::fs::read(&path).expect("latest"), bytes2);
    assert_eq!(std::fs::read(&prev).expect("prev"), bytes);
    // Simulated disk failure: read-only directory refuses the temp write; latest/prev untouched.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let mut third = state.clone();
    third.params[0] = 0.5;
    let bytes3 = encode_exp_v2(&store, &third).expect("encode3");
    let failed = write_checkpoint_file(&dir, scope, &bytes3);
    assert!(failed.is_err(), "write into read-only directory fails");
    assert!(std::fs::read_dir(&dir).expect("rd").all(|e| {
        !e.expect("entry")
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    assert_eq!(std::fs::read(&path).expect("latest"), bytes2);
    assert_eq!(std::fs::read(&prev).expect("prev"), bytes);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("restore");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_replay_entries_are_rejected_and_do_not_poison_validation() {
    // Mixed-context Browse scenario: 18 valid Focus/General training entries, one valid Browse
    // validation entry and one `object.next` executed in Browse (outside the Browse mask).
    let general: [u16; 16] = [
        89, 90, 87, 88, 91, 92, 57, 55, 60, 58, 63, 61, 64, 65, 69, 68,
    ];
    let browse: [u16; 16] = [
        105, 106, 109, 110, 116, 115, 117, 118, 137, 138, 169, 170, 102, 103, 101, 96,
    ];
    let browse_feats = feature_indices(1, 42, 3, None, None, 0, 0, 0, 0, 0);
    let mut replay = ReplayBuffer::new();
    for i in 0..18u32 {
        let entry = replay_entry_from_commands(browse_feats, 89, &general, 0, 1, i)
            .expect("training entry");
        assert!(entry.is_valid());
        assert!(replay.push(entry));
    }
    let valid_valal = replay_entry_from_commands(browse_feats, 105, &browse, 0, 1, 18)
        .expect("valid validation entry");
    assert!(replay.push(valid_valal));
    let invalid_val =
        replay_entry_from_commands(browse_feats, 89, &browse, 0, 1, 19).expect("entry shape");
    assert!(!invalid_val.is_valid());
    assert!(!replay.push(invalid_val), "invalid entry is not stored");
    assert_eq!(replay.len(), 19, "only valid entries enter replay");
    assert_eq!(replay.dropped(), 1);

    // Direct evaluation also ignores invalid entries that appear in a slice.
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(19);
    assert_eq!(
        trainer.cross_entropy_entries(&[invalid_val, valid_valal]),
        trainer.cross_entropy_entries(&[valid_valal]),
        "invalid entry does not alter validation CE"
    );
    let outcome = trainer.train_batch(&replay, &prior_baseline_ce);
    assert!(
        matches!(outcome, TrainOutcome::Applied { .. }),
        "{outcome:?}"
    );
    assert!(!trainer.is_disabled());
    assert_eq!(trainer.adam_step(), u64::from(gorca_exp::STEPS_PER_TRIGGER));
}

#[test]
fn validation_with_only_invalid_entries_is_skipped_not_diverged() {
    let general: [u16; 16] = [
        89, 90, 87, 88, 91, 92, 57, 55, 60, 58, 63, 61, 64, 65, 69, 68,
    ];
    let browse: [u16; 16] = [
        105, 106, 109, 110, 116, 115, 117, 118, 137, 138, 169, 170, 102, 103, 101, 96,
    ];
    let feats = feature_indices(1, 42, 3, None, None, 0, 0, 0, 0, 0);
    let mut replay = ReplayBuffer::new();
    // Nine valid entries leave the last ~10 % temporal validation split empty (floor).
    for i in 0..9u32 {
        replay.push(
            replay_entry_from_commands(feats, 89, &general, 0, 1, i).expect("training entry"),
        );
    }
    // Invalid validation candidates are rejected from replay, so no invalid entry can sit in
    // the validation split and poison the baseline.
    for i in 9..11u32 {
        let invalid = replay_entry_from_commands(feats, 89, &browse, 0, 1, i).expect("entry shape");
        assert!(!replay.push(invalid));
    }
    assert_eq!(replay.validation_len(), 0);
    let mut trainer = ModelTrainer::new(GruConfig::default(), gorca_exp::DEFAULT_SEED).expect("t");
    trainer.note_observations(9);
    let outcome = trainer.train_batch(&replay, &|_e: &ReplayEntry| f32::NAN);
    assert!(
        matches!(outcome, TrainOutcome::Applied { model_ce: None, .. }),
        "{outcome:?}"
    );
    assert!(!trainer.is_disabled());
}
