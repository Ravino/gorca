// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca.exp.v1` checkpoint codec and private-file writer helpers (ADR-0039 §4.4).
//!
//! Binary layout: `GEXP` magic, LE format/schema, header aggregates, bounded context and
//! transition tables, trailing SHA-256. No text, event trace, node ids or raw scope string.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gorca_layer::bounds::{
    CHECKPOINT_MAGIC, MAX_CHECKPOINT_BYTES, MAX_HEURISTIC_BYTES, MAX_HEURISTIC_CONTEXTS,
};
use gorca_layer::experience::{EXP_FLAG_HEURISTICS, EXP_FORMAT_V1};
use gorca_layer::{
    CheckpointTable, ChecksumKind, EXP_V1, Endianness, ExpCheckpointMeta, HashedScopeKey, TrainerId,
};
use sha2::{Digest as _, Sha256};

use crate::error::ExpError;
use crate::heuristics::{
    CmdStats, ContextStats, HeuristicStore, MAX_COMMANDS_PER_CONTEXT, MAX_TRANSITIONS,
};

/// Fixed header byte length before context sections.
pub const CHECKPOINT_HEADER_BYTES: usize = 4 + 2 + 2 + 4 + 4 + 4 + 8 + 8 + 8 + 4 + 4 + 4;
/// Trailing SHA-256 bytes.
const CHECKSUM_BYTES: usize = 32;
/// Header format version v1.
const FORMAT_V1: u16 = 1;
/// Feature schema of this codec (subset of the layer contract constant).
const FEATURE_SCHEMA: u16 = 1;
/// Domain separator for the per-install HMAC scope tag.
const SCOPE_DOMAIN: &[u8] = b"gorca.exp.scope.v1";

/// 256-bit per-install key; `Debug` never reveals bytes and the bytes are zeroed on drop.
#[derive(Clone)]
pub struct InstallKey([u8; 32]);

impl std::fmt::Debug for InstallKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstallKey(..)")
    }
}

impl Drop for InstallKey {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

impl InstallKey {
    /// Fixed key for deterministic tests and golden vectors.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Generate a fresh key from the OS RNG, with a bounded fallback if `/dev/urandom` fails.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        let mut ok = false;
        if let Ok(mut f) = File::open("/dev/urandom") {
            ok = f.read_exact(&mut bytes).is_ok();
        }
        if !ok || bytes.iter().all(|&b| b == 0) {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let x = t ^ u128::from(std::process::id());
            let lo = x.to_le_bytes();
            let hi = x.rotate_left(77).to_le_bytes();
            bytes[..16].copy_from_slice(&lo);
            bytes[16..].copy_from_slice(&hi);
            bytes[0] |= 1;
        }
        Self(bytes)
    }

    /// Per-install HMAC-SHA256 scope tag (first 8 bytes big-endian); never returns the scope
    /// input or raw key.
    #[must_use]
    pub fn scope_tag(&self, scope: &[u8]) -> HashedScopeKey {
        let tag = hmac_sha256(&self.0, &[SCOPE_DOMAIN, scope]);
        let mut first = [0u8; 8];
        first.copy_from_slice(&tag[..8]);
        HashedScopeKey::from_hmac_tag(u64::from_be_bytes(first))
    }

    /// Load a 32-byte key file (mode 0600, regular file) or create it atomically with 0600.
    ///
    /// # Errors
    /// Returns [`ExpError::Io`] on unsafe files, lengths or write errors.
    pub fn load_or_create(path: &Path) -> Result<Self, ExpError> {
        if let Some(bytes) = read_key_bytes(path)? {
            Ok(Self(bytes))
        } else {
            let key = Self::generate();
            write_private_atomic(path, &key.0)?;
            Ok(key)
        }
    }
}

/// Linux `O_NOFOLLOW` (octal 0400000): refuse to open a symlink as the key file.
const O_NOFOLLOW: i32 = 0o400_000;

fn current_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn read_key_bytes(path: &Path) -> Result<Option<[u8; 32]>, ExpError> {
    let mut f = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ExpError::Io(e)),
    };
    // fstat the opened descriptor, never the path, so a swap after open cannot bypass checks.
    let meta = f.metadata()?;
    if !meta.file_type().is_file() {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "key path is not a regular file",
        )));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "key file permissions are too broad",
        )));
    }
    if let Some(uid) = current_uid()
        && meta.uid() != uid
    {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "key file is owned by another user",
        )));
    }
    if meta.len() != 32 {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "key length mismatch",
        )));
    }
    let mut bytes = [0u8; 32];
    f.read_exact(&mut bytes)?;
    if bytes.iter().all(|&b| b == 0) {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "key file is all zero",
        )));
    }
    Ok(Some(bytes))
}

/// HMAC-SHA256 (RFC 2104) over domain-separated parts, pure deterministic implementation.
#[must_use]
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        block[..digest.len()].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0u8; BLOCK];
    let mut outer_pad = [0u8; BLOCK];
    for i in 0..BLOCK {
        inner_pad[i] = block[i] ^ 0x36;
        outer_pad[i] = block[i] ^ 0x5c;
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    for part in parts {
        inner.update(part);
    }
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }
    pub(crate) fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], ExpError> {
        if self.remaining() < n {
            return Err(ExpError::Truncated);
        }
        let out = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }
    pub(crate) fn u16(&mut self) -> Result<u16, ExpError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    pub(crate) fn u32(&mut self) -> Result<u32, ExpError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub(crate) fn u64(&mut self) -> Result<u64, ExpError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    pub(crate) fn f32(&mut self) -> Result<f32, ExpError> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// Encode a store as a deterministic `gorca.exp.v1` checkpoint (magic, header, tables, sha256).
///
/// # Errors
/// Returns [`ExpError::StoreTooLarge`] if the encoded file would exceed the 4 MiB hard cap.
pub(crate) fn encode_tables_body(store: &HeuristicStore) -> Result<Vec<u8>, ExpError> {
    let mut body = Writer::new();
    for (key, ctx) in &store.contexts {
        body.u64(*key);
        body.u32(ctx.total);
        body.u32(ctx.last_day);
        let cmd_len = u16::try_from(ctx.commands.len()).map_err(|_| ExpError::StoreTooLarge)?;
        body.u16(cmd_len);
        for (cmd, stats) in &ctx.commands {
            body.u16(*cmd);
            body.u32(stats.count);
            body.u32(stats.last_day.unwrap_or(u32::MAX));
            body.u32(stats.positive);
            body.u32(stats.negative);
        }
    }
    for ((prev, cmd), count) in &store.transitions {
        body.u16(*prev);
        body.u16(*cmd);
        body.u32(*count);
    }
    Ok(body.0)
}

pub fn encode_exp_v1(store: &HeuristicStore) -> Result<Vec<u8>, ExpError> {
    let aggregate = store.aggregate_meta();
    let contexts_len = u32::try_from(store.contexts.len()).map_err(|_| ExpError::StoreTooLarge)?;
    let transitions_len =
        u32::try_from(store.transitions.len()).map_err(|_| ExpError::StoreTooLarge)?;
    let body = encode_tables_body(store)?;
    let total_len = CHECKPOINT_HEADER_BYTES
        .saturating_add(body.len())
        .saturating_add(CHECKSUM_BYTES);
    if total_len > usize::try_from(MAX_CHECKPOINT_BYTES).unwrap_or(usize::MAX) {
        return Err(ExpError::StoreTooLarge);
    }
    let mut out = Writer::new();
    out.0.extend_from_slice(&CHECKPOINT_MAGIC);
    out.u16(FORMAT_V1);
    out.u16(FEATURE_SCHEMA);
    out.u32(EXP_FLAG_HEURISTICS);
    out.u32(store.created_day);
    out.u32(store.updated_day);
    out.u64(store.scope.0);
    out.u64(store.total_events);
    out.u64(store.dropped_events);
    out.u32(aggregate.last_day);
    out.u32(contexts_len);
    out.u32(transitions_len);
    out.0.extend_from_slice(&body);
    let digest = Sha256::digest(&out.0);
    out.0.extend_from_slice(&digest);
    debug_assert_eq!(out.0.len(), total_len);
    Ok(out.0)
}

/// Decode the heuristic tables section shared by `gorca.exp.v1` and `gorca.exp.v2`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_tables_body(
    r: &mut Reader<'_>,
    scope: HashedScopeKey,
    created_day: u32,
    updated_day: u32,
    total_events: u64,
    dropped_events: u64,
    contexts_len: u32,
    transitions_len: u32,
) -> Result<HeuristicStore, ExpError> {
    if u64::from(contexts_len) > u64::from(MAX_HEURISTIC_CONTEXTS) {
        return Err(ExpError::SectionOverflow {
            section: "contexts",
            count: u64::from(contexts_len),
            max: u64::from(MAX_HEURISTIC_CONTEXTS),
        });
    }
    if transitions_len as usize > MAX_TRANSITIONS {
        return Err(ExpError::SectionOverflow {
            section: "transitions",
            count: u64::from(transitions_len),
            max: MAX_TRANSITIONS as u64,
        });
    }
    let mut store = HeuristicStore::new(scope, created_day);
    store.created_day = created_day;
    store.updated_day = updated_day;
    store.total_events = total_events;
    store.dropped_events = dropped_events;
    for _ in 0..contexts_len {
        let key = r.u64()?;
        let total = r.u32()?;
        let last_day = r.u32()?;
        let cmd_len = r.u16()?;
        if usize::from(cmd_len) > MAX_COMMANDS_PER_CONTEXT {
            return Err(ExpError::SectionOverflow {
                section: "commands",
                count: u64::from(cmd_len),
                max: MAX_COMMANDS_PER_CONTEXT as u64,
            });
        }
        let mut commands = BTreeMap::new();
        let mut prev_cmd: Option<u16> = None;
        for _ in 0..cmd_len {
            let cmd = r.u16()?;
            if prev_cmd.is_some_and(|p| cmd <= p) {
                return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
                    "commands must be sorted and unique",
                )));
            }
            prev_cmd = Some(cmd);
            let count = r.u32()?;
            let last = r.u32()?;
            let positive = r.u32()?;
            let negative = r.u32()?;
            commands.insert(
                cmd,
                CmdStats {
                    count,
                    last_day: if last == u32::MAX { None } else { Some(last) },
                    positive,
                    negative,
                },
            );
        }
        if store
            .contexts
            .insert(
                key,
                ContextStats {
                    last_day,
                    total,
                    commands,
                },
            )
            .is_some()
        {
            return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
                "duplicate context key",
            )));
        }
    }
    let mut prev_pair: Option<(u16, u16)> = None;
    for _ in 0..transitions_len {
        let prev = r.u16()?;
        let cmd = r.u16()?;
        if prev_pair.is_some_and(|p| (prev, cmd) <= p) {
            return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
                "transitions must be sorted and unique",
            )));
        }
        prev_pair = Some((prev, cmd));
        let count = r.u32()?;
        store.transitions.insert((prev, cmd), count);
        let total = store.trans_totals.entry(prev).or_insert(0);
        *total = total.saturating_add(count);
    }
    Ok(store)
}

/// Decode and validate a `gorca.exp.v1` checkpoint fail-closed.
///
/// # Errors
/// Returns a typed error for bad magic, newer format/schema, truncation, checksum mismatch,
/// malformed section counts or exceeded bounds.
pub fn decode_exp_v1(bytes: &[u8]) -> Result<(ExpCheckpointMeta, HeuristicStore), ExpError> {
    if bytes.len() < CHECKPOINT_HEADER_BYTES + CHECKSUM_BYTES {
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
    if magic != CHECKPOINT_MAGIC {
        return Err(ExpError::BadMagic);
    }
    let format = r.u16()?;
    if format != EXP_FORMAT_V1 {
        return Err(ExpError::UnsupportedVersion(format));
    }
    let feature_schema = r.u16()?;
    if feature_schema != FEATURE_SCHEMA {
        return Err(ExpError::UnsupportedVersion(feature_schema));
    }
    let flags = r.u32()?;
    if flags != EXP_FLAG_HEURISTICS {
        return Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
            "v1 heuristic flags must be exactly the heuristics bit",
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
    if r.remaining() != 0 {
        return Err(ExpError::TrailingBytes);
    }
    let aggregate = store.aggregate_meta();
    if aggregate.bytes_estimate > MAX_HEURISTIC_BYTES
        || store.estimated_bytes() > usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX)
    {
        return Err(ExpError::StoreTooLarge);
    }
    let total_bytes = u32::try_from(bytes.len()).map_err(|_| ExpError::TooLarge(bytes.len()))?;
    let meta = ExpCheckpointMeta {
        magic: CHECKPOINT_MAGIC,
        format_version: FORMAT_V1,
        contract: EXP_V1,
        endianness: Endianness::Little,
        scope,
        feature_schema: FEATURE_SCHEMA,
        table_versions: vec![CheckpointTable::ExpHeurV1],
        created_day,
        updated_day,
        aggregate,
        model: None,
        trainer: TrainerId::HeuristicsV1,
        flags,
        total_bytes,
        checksum: ChecksumKind::Sha256,
    };
    meta.validate()?;
    Ok((meta, store))
}

/// One save attempt's publication token (reset epoch + monotonic save sequence).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SaveToken {
    epoch: u64,
    seq: u64,
}

#[derive(Default)]
struct GateState {
    epoch: u64,
    next_seq: u64,
    published_seq: u64,
    cancelled_up_to: u64,
}

/// Publication gate shared by the asynchronous worker and its blocking checkpoint writer.
///
/// The staging write (temp + fsync) runs without the lock so a slow disk never blocks reset;
/// the final rotate/rename commit is serialized and checks that the token's reset epoch is
/// still current, the save was not cancelled by a timeout and no newer save already published.
/// A timeout or reset therefore prevents a late writer from resurrecting stale bytes.
#[derive(Default)]
pub struct CheckpointGate {
    state: Mutex<GateState>,
}

impl std::fmt::Debug for CheckpointGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckpointGate").finish_non_exhaustive()
    }
}

impl CheckpointGate {
    /// Fresh gate with epoch 0 and no saves.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ensure_live(state: &GateState, token: SaveToken) -> Result<(), ExpError> {
        if token.epoch != state.epoch
            || token.seq <= state.cancelled_up_to
            || token.seq <= state.published_seq
        {
            return Err(ExpError::PublishCancelled);
        }
        Ok(())
    }

    /// Register a new save attempt and return its token.
    #[must_use]
    pub fn begin_save(&self) -> SaveToken {
        let mut state = self.lock();
        state.next_seq = state.next_seq.saturating_add(1);
        SaveToken {
            epoch: state.epoch,
            seq: state.next_seq,
        }
    }

    /// Mark one save token cancelled (deadline elapsed) so it can never publish.
    pub fn cancel(&self, token: SaveToken) {
        let mut state = self.lock();
        state.cancelled_up_to = state.cancelled_up_to.max(token.seq);
    }

    /// Invalidate every in-flight save (reset). Acquires the gate lock, so a commit already in
    /// progress completes before the epoch bump; the caller then purges its published files.
    pub fn invalidate(&self) {
        let mut state = self.lock();
        state.epoch = state.epoch.saturating_add(1);
        state.cancelled_up_to = state.cancelled_up_to.max(state.next_seq);
    }

    /// Whether a token can still publish (test/diagnostic seam).
    #[must_use]
    pub fn is_live(&self, token: SaveToken) -> bool {
        let state = self.lock();
        Self::ensure_live(&state, token).is_ok()
    }

    fn commit<T>(
        &self,
        token: SaveToken,
        f: impl FnOnce(&GateState, SaveToken) -> Result<T, ExpError>,
    ) -> Result<T, ExpError> {
        let mut state = self.lock();
        Self::ensure_live(&state, token)?;
        let out = f(&state, token)?;
        state.published_seq = state.published_seq.max(token.seq);
        Ok(out)
    }
}

/// Write `bytes` to a single private file atomically: temp mode 0600 in the same directory,
/// fsync, then rotate the previous generation to `.exp.1` immediately before the final rename.
/// If the final rename fails the previous `.exp` is restored. The parent directory is created
/// 0700; an existing directory keeps its permissions.
///
/// # Errors
/// Returns [`ExpError::Io`] on filesystem failures or oversized payloads.
pub fn write_checkpoint_file(
    dir: &Path,
    scope: HashedScopeKey,
    bytes: &[u8],
) -> Result<PathBuf, ExpError> {
    write_checkpoint_file_inner(dir, scope, bytes, None)
}

/// Guarded variant of [`write_checkpoint_file`]: stages the bytes and fsyncs them, then commits
/// the rotation and final rename under `gate` only if `token` is still live. A cancelled token
/// never rotates or renames; the staged temp file is removed. Returns
/// [`ExpError::PublishCancelled`] when the token was cancelled, superseded or reset.
///
/// # Errors
/// Returns [`ExpError::Io`] on filesystem failures, [`ExpError::TooLarge`] for oversized
/// payloads and [`ExpError::PublishCancelled`] when the token cannot publish.
pub fn write_checkpoint_file_guarded(
    dir: &Path,
    scope: HashedScopeKey,
    bytes: &[u8],
    gate: &CheckpointGate,
    token: SaveToken,
) -> Result<PathBuf, ExpError> {
    write_checkpoint_file_inner(dir, scope, bytes, Some((gate, token)))
}

fn write_checkpoint_file_inner(
    dir: &Path,
    scope: HashedScopeKey,
    bytes: &[u8],
    guard: Option<(&CheckpointGate, SaveToken)>,
) -> Result<PathBuf, ExpError> {
    if bytes.len() > usize::try_from(MAX_CHECKPOINT_BYTES).unwrap_or(usize::MAX) {
        return Err(ExpError::TooLarge(bytes.len()));
    }
    let created = !dir.exists();
    std::fs::create_dir_all(dir)?;
    if created {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let name = format!("{}.exp", scope.file_component());
    let path = dir.join(name);
    let old = path.with_extension("exp.1");
    // Stage the complete, fsynced new generation before touching either published file.
    let temp = write_private_temp(&path, bytes)?;
    let mut rotated = false;
    let mut commit =
        |state: Option<&GateState>, token: Option<SaveToken>| -> Result<(), ExpError> {
            if let (Some(state), Some(token)) = (state, token) {
                CheckpointGate::ensure_live(state, token)?;
            }
            if path.exists() {
                // Rotation must succeed; never ignore it. The old `.exp` stays readable until here.
                std::fs::rename(&path, &old)?;
                rotated = true;
                sync_dir(dir)?;
            }
            #[cfg(test)]
            if FAIL_FINAL_RENAME.with(|flag| flag.replace(false)) {
                return Err(ExpError::Io(std::io::Error::other(
                    "injected final rename failure",
                )));
            }
            if let (Some(state), Some(token)) = (state, token) {
                CheckpointGate::ensure_live(state, token)?;
            }
            std::fs::rename(&temp, &path)?;
            sync_dir(dir)?;
            Ok(())
        };
    let result = match guard {
        Some((gate, token)) => gate.commit(token, |state, token| commit(Some(state), Some(token))),
        None => commit(None, None),
    };
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        if rotated {
            // Best effort restore of the last good generation; the loader also falls back to
            // `.exp.1`, so a failed restore is still recoverable on next start.
            let _ = std::fs::rename(&old, &path);
            let _ = sync_dir(dir);
        }
        return Err(e);
    }
    Ok(path)
}

#[cfg(test)]
thread_local! {
    static FAIL_FINAL_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn sync_dir(dir: &Path) -> Result<(), ExpError> {
    let dirf = File::open(dir)?;
    dirf.sync_all()?;
    Ok(())
}

static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn create_private_temp(path: &Path, bytes: &[u8]) -> Result<(PathBuf, File), ExpError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("exp");
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut last_error = None;
    for attempt in 0..8u8 {
        let temp = parent.join(format!(
            ".{file_name}.tmp-{}-{seq}-{attempt}",
            std::process::id()
        ));
        let mut f = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(e);
                continue;
            }
            Err(e) => return Err(ExpError::Io(e)),
        };
        let result = (|| -> Result<(), ExpError> {
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        return Ok((temp, f));
    }
    Err(ExpError::Io(last_error.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "temp file exhausted")
    })))
}

fn write_private_temp(path: &Path, bytes: &[u8]) -> Result<PathBuf, ExpError> {
    let (temp, f) = create_private_temp(path, bytes)?;
    drop(f);
    Ok(temp)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), ExpError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let (temp, f) = create_private_temp(path, bytes)?;
    drop(f);
    if let Err(e) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(ExpError::Io(e));
    }
    sync_dir(parent)?;
    Ok(())
}

/// Read one bounded checkpoint file without following symlinks (regular files only).
///
/// # Errors
/// Returns [`ExpError::Io`] on unsafe paths or read errors, [`ExpError::TooLarge`] past 4 MiB.
pub fn read_checkpoint_file(path: &Path) -> Result<Vec<u8>, ExpError> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(ExpError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "checkpoint is not a regular file",
        )));
    }
    let max = usize::try_from(MAX_CHECKPOINT_BYTES).unwrap_or(usize::MAX);
    if meta.len() > max as u64 {
        return Err(ExpError::TooLarge(
            usize::try_from(meta.len()).unwrap_or(max + 1),
        ));
    }
    let mut f = OpenOptions::new().read(true).open(path)?;
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).min(max));
    std::io::Read::by_ref(&mut f)
        .take(max as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > max {
        return Err(ExpError::TooLarge(buf.len()));
    }
    Ok(buf)
}

/// Outcome of purging checkpoint files: how many were deleted and how many failed.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PurgeReport {
    /// Checkpoint files successfully deleted.
    pub removed: u32,
    /// Checkpoint files that existed and could not be deleted.
    pub failed: u32,
}

impl PurgeReport {
    /// True when every targeted checkpoint file was deleted or was already absent.
    #[must_use]
    pub fn complete(self) -> bool {
        self.failed == 0
    }
}

fn purge_checkpoint_scope(
    dir: &Path,
    scope: HashedScopeKey,
) -> (PurgeReport, Option<std::io::Error>) {
    let name = format!("{}.exp", scope.file_component());
    let path = dir.join(name);
    let old = path.with_extension("exp.1");
    let mut report = PurgeReport::default();
    let mut first_error = None;
    for p in [path, old] {
        match std::fs::remove_file(&p) {
            Ok(()) => report.removed = report.removed.saturating_add(1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                report.failed = report.failed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }
    (report, first_error)
}

fn purge_all(dir: &Path) -> (PurgeReport, Option<std::io::Error>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (PurgeReport::default(), None);
        }
        Err(e) => {
            return (
                PurgeReport {
                    removed: 0,
                    failed: 1,
                },
                Some(e),
            );
        }
    };
    let mut report = PurgeReport::default();
    let mut first_error = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                report.failed = report.failed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(e);
                }
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.')
            || (name.strip_suffix(".exp").is_none() && name.strip_suffix(".exp.1").is_none())
        {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => report.removed = report.removed.saturating_add(1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                report.failed = report.failed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }
    (report, first_error)
}

/// Purge one scope's checkpoint files (`.exp` and rollback `.exp.1`) without stopping at the
/// first error.
#[must_use]
pub fn purge_checkpoint_file(dir: &Path, scope: HashedScopeKey) -> PurgeReport {
    purge_checkpoint_scope(dir, scope).0
}

/// Purge all experience checkpoint files in `dir`, continuing past per-file errors.
#[must_use]
pub fn purge_all_checkpoints(dir: &Path) -> PurgeReport {
    purge_all(dir).0
}

/// Remove one scope's checkpoint (`.exp` and rollback `.exp.1`), ignoring absence and still
/// attempting both files on failure.
///
/// # Errors
/// Returns [`ExpError::Io`] if a file exists and cannot be removed.
pub fn remove_checkpoint_file(dir: &Path, scope: HashedScopeKey) -> Result<(), ExpError> {
    let (report, error) = purge_checkpoint_scope(dir, scope);
    if report.failed == 0 {
        Ok(())
    } else {
        Err(ExpError::Io(error.unwrap_or_else(|| {
            std::io::Error::other("failed to remove checkpoint")
        })))
    }
}

/// Remove all experience checkpoint files in `dir` (reset all scopes), ignoring absence and
/// continuing past per-file failures.
///
/// # Errors
/// Returns [`ExpError::Io`] if the directory exists and cannot be read or any file cannot be
/// removed.
pub fn remove_all_checkpoints(dir: &Path) -> Result<(), ExpError> {
    let (report, error) = purge_all(dir);
    if report.failed == 0 {
        Ok(())
    } else {
        Err(ExpError::Io(error.unwrap_or_else(|| {
            std::io::Error::other("failed to remove checkpoint")
        })))
    }
}

/// Build a checkpoint metadata header for a store without serializing (diagnostics/tests).
#[must_use]
pub fn checkpoint_meta(store: &HeuristicStore) -> ExpCheckpointMeta {
    let aggregate = store.aggregate_meta();
    let total_bytes = encode_exp_v1(store)
        .ok()
        .and_then(|b| u32::try_from(b.len()).ok())
        .unwrap_or(0);
    ExpCheckpointMeta {
        magic: CHECKPOINT_MAGIC,
        format_version: EXP_FORMAT_V1,
        contract: EXP_V1,
        endianness: Endianness::Little,
        scope: store.scope(),
        feature_schema: FEATURE_SCHEMA,
        table_versions: vec![CheckpointTable::ExpHeurV1],
        created_day: store.created_day(),
        updated_day: store.updated_day(),
        aggregate,
        model: None,
        trainer: TrainerId::HeuristicsV1,
        flags: EXP_FLAG_HEURISTICS,
        total_bytes,
        checksum: ChecksumKind::Sha256,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::{
        ExpCheckpoint, decode_exp_any, decode_exp_v2_with_map, encode_exp_v2,
        encode_exp_v2_with_map,
    };
    use crate::map::{EXP_MAP_MAX_BYTES, ExperienceMapState};
    use crate::model::ModelState;
    use gorca_layer::bounds::MAX_EXP_COMMANDS;
    use gorca_layer::experience::EXP_FLAG_EXPERIENCE_MAP;
    use gorca_layer::{
        ChannelCode, DwellBucket, ExpEvent, ModeCode, NodeClass, OutcomeCode, TrainerId,
    };

    fn event(scope: HashedScopeKey, day: u32, command: u16, prev: Option<u16>) -> ExpEvent {
        ExpEvent {
            seq: 1,
            day,
            scope,
            mode: ModeCode::Browse.code(),
            channel: ChannelCode::Key.code(),
            command,
            prev_command: prev,
            node: NodeClass {
                role: 28,
                parent_role: 20,
                depth: 2,
                flags: 1,
                children: 0,
                has_text: false,
                view_mask: 3,
                status: 0,
                landmark: 0,
            },
            outcome: OutcomeCode::Advanced.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: None,
            item_class: 0,
        }
    }

    fn sample() -> (ExpCheckpointMeta, HeuristicStore, Vec<u8>) {
        let scope = HashedScopeKey::from_hmac_tag(0xdead_beef);
        let mut store = HeuristicStore::new(scope, 100);
        for i in 0..20u16 {
            store
                .apply_event(&event(scope, 100 + u32::from(i % 5), i % 7 + 1, Some(2)))
                .expect("event");
        }
        store.add_dropped(3);
        let bytes = encode_exp_v1(&store).expect("encode");
        let (meta, decoded) = decode_exp_v1(&bytes).expect("decode");
        assert_eq!(decoded, store);
        (meta, store, bytes)
    }

    #[test]
    fn v1_round_trip_is_deterministic_and_text_free() {
        let (meta, store, bytes) = sample();
        assert_eq!(&bytes[..4], b"GEXP");
        assert_eq!(meta.magic, CHECKPOINT_MAGIC);
        assert_eq!(meta.format_version, 1);
        assert_eq!(meta.contract, EXP_V1);
        assert_eq!(meta.scope, store.scope());
        assert_eq!(meta.trainer, TrainerId::HeuristicsV1);
        assert!(meta.model.is_none());
        assert_eq!(meta.checksum, ChecksumKind::Sha256);
        assert_eq!(meta.total_bytes as usize, bytes.len());
        assert!(u64::from(meta.total_bytes) <= MAX_CHECKPOINT_BYTES);
        let bytes2 = encode_exp_v1(&store).expect("encode 2");
        assert_eq!(bytes, bytes2, "deterministic encoding");
        let (_, decoded) = decode_exp_v1(&bytes).expect("decode");
        assert_eq!(decoded, store);
        let text = String::from_utf8_lossy(&bytes);
        for canary in ["secret", "Password", "https://", "Alice"] {
            assert!(!text.contains(canary), "unexpected text {canary}");
        }
        // No event trace: repeated identical event encoding never grows with drop count alone.
        assert!(bytes.len() < 2048);
    }

    #[test]
    fn corrupt_and_malicious_checkpoints_fail_closed() {
        let (_, _, bytes) = sample();
        // Truncated.
        assert!(matches!(
            decode_exp_v1(&bytes[..bytes.len() - 1]),
            Err(ExpError::Truncated | ExpError::ChecksumMismatch)
        ));
        let mut bad = bytes.clone();
        bad[4] ^= 0xff;
        assert!(matches!(
            decode_exp_v1(&bad),
            Err(ExpError::ChecksumMismatch)
        ));
        // Bad magic with recomputed checksum.
        let mut magic = bytes.clone();
        magic[..4].copy_from_slice(b"XXXX");
        let len = magic.len();
        let digest = Sha256::digest(&magic[..len - 32]);
        magic[len - 32..].copy_from_slice(&digest);
        assert!(matches!(decode_exp_v1(&magic), Err(ExpError::BadMagic)));
        // Newer format with recomputed checksum.
        let mut newer = bytes.clone();
        newer[4..6].copy_from_slice(&99u16.to_le_bytes());
        let digest = Sha256::digest(&newer[..len - 32]);
        newer[len - 32..].copy_from_slice(&digest);
        assert!(matches!(
            decode_exp_v1(&newer),
            Err(ExpError::UnsupportedVersion(99))
        ));
        // Malicious huge context count in an otherwise valid checksum frame.
        let mut huge = bytes.clone();
        let off = CHECKPOINT_HEADER_BYTES - 8;
        huge[off..off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let digest = Sha256::digest(&huge[..len - 32]);
        huge[len - 32..].copy_from_slice(&digest);
        assert!(matches!(
            decode_exp_v1(&huge),
            Err(ExpError::SectionOverflow { .. })
        ));
        // Over the 4 MiB cap is rejected before parsing.
        let too_big = usize::try_from(MAX_CHECKPOINT_BYTES)
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        assert!(matches!(
            decode_exp_v1(&vec![0u8; too_big]),
            Err(ExpError::TooLarge(_))
        ));
    }

    #[test]
    fn trailing_bytes_and_schema_mismatch_are_rejected() {
        let (_, _, bytes) = sample();
        let mut extra = bytes.clone();
        let last = extra.len() - 32;
        extra.insert(last, 0);
        let digest = Sha256::digest(&extra[..extra.len() - 32]);
        let l = extra.len();
        extra[l - 32..].copy_from_slice(&digest);
        assert!(matches!(
            decode_exp_v1(&extra),
            Err(ExpError::TrailingBytes)
        ));
        let mut schema = bytes.clone();
        schema[6..8].copy_from_slice(&2u16.to_le_bytes());
        let len = schema.len();
        let digest = Sha256::digest(&schema[..len - 32]);
        schema[len - 32..].copy_from_slice(&digest);
        assert!(matches!(
            decode_exp_v1(&schema),
            Err(ExpError::UnsupportedVersion(2))
        ));
        // `last_day` must equal `updated_day` (both at fixed header offsets 16 and 44).
        let mut last_day = bytes.clone();
        let updated = u32::from_le_bytes([last_day[16], last_day[17], last_day[18], last_day[19]]);
        last_day[44..48].copy_from_slice(&updated.wrapping_add(1).to_le_bytes());
        resign(&mut last_day);
        assert!(matches!(
            decode_exp_v1(&last_day),
            Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
                _
            )))
        ));
    }

    #[test]
    fn scope_hmac_is_keyed_deterministic_and_never_contains_raw_scope() {
        let key = InstallKey::from_bytes([0x11; 32]);
        let a = key.scope_tag(b"profile:default");
        let b = key.scope_tag(b"profile:default");
        assert_eq!(a, b);
        let c = key.scope_tag(b"site:example");
        assert_ne!(a, c);
        let other = InstallKey::from_bytes([0x22; 32]);
        assert_ne!(a, other.scope_tag(b"profile:default"));
        assert_eq!(a.file_component().len(), 16);
        assert!(!a.file_component().contains("profile"));
        assert_eq!(format!("{key:?}"), "InstallKey(..)");
    }

    #[test]
    fn private_file_writer_uses_0600_and_keeps_previous_generation() {
        let dir = std::env::temp_dir().join(format!("gorca-exp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let scope = HashedScopeKey::from_hmac_tag(0xabc);
        let (_, _, bytes) = sample();
        let path = write_checkpoint_file(&dir, scope, &bytes).expect("write");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(&dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(read_checkpoint_file(&path).expect("read"), bytes);
        // Second save rotates the previous generation to .exp.1.
        let path2 = write_checkpoint_file(&dir, scope, &bytes).expect("write 2");
        assert_eq!(path, path2);
        assert!(path.with_extension("exp.1").exists());
        let old_mode = std::fs::metadata(path.with_extension("exp.1"))
            .expect("old meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(old_mode, 0o600);
        remove_checkpoint_file(&dir, scope).expect("remove one");
        assert!(!path.exists());
        assert!(!path.with_extension("exp.1").exists());
        // Other scope remains; remove all clears it.
        let _ = write_checkpoint_file(&dir, HashedScopeKey::from_hmac_tag(0xdef), &bytes)
            .expect("write other");
        remove_all_checkpoints(&dir).expect("remove all");
        assert!(matches!(read_checkpoint_file(&path), Err(ExpError::Io(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_file_rejects_broad_permissions_zero_and_symlink() {
        let dir = std::env::temp_dir().join(format!("gorca-exp-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("install.key");
        let key = InstallKey::load_or_create(&path).expect("create key");
        let meta = std::fs::metadata(&path).expect("key meta");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let loaded = InstallKey::load_or_create(&path).expect("load key");
        assert_eq!(key.scope_tag(b"x"), loaded.scope_tag(b"x"));
        // Broad permissions are refused, not silently trusted.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(InstallKey::load_or_create(&path).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        // All-zero key is refused.
        std::fs::write(&path, [0u8; 32]).expect("zero key");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(InstallKey::load_or_create(&path).is_err());
        // A symlink is refused with O_NOFOLLOW.
        let real = dir.join("real.key");
        std::fs::write(&real, [0x22u8; 32]).expect("real");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let link = dir.join("link.key");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(InstallKey::load_or_create(&link).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkpoint_rotation_is_crash_safe_and_keeps_previous_generation() {
        let dir = std::env::temp_dir().join(format!("gorca-exp-durable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let scope = HashedScopeKey::from_hmac_tag(0x1234);
        let (_, store1, bytes1) = sample();
        let mut store2 = store1.clone();
        store2.total_events = 999;
        let bytes2 = encode_exp_v1(&store2).expect("encode 2");
        let path = write_checkpoint_file(&dir, scope, &bytes1).expect("gen1");
        assert_eq!(read_checkpoint_file(&path).expect("read gen1"), bytes1);

        // Final rename failure after rotation restores the old generation.
        FAIL_FINAL_RENAME.with(|flag| flag.set(true));
        assert!(write_checkpoint_file(&dir, scope, &bytes2).is_err());
        assert_eq!(
            read_checkpoint_file(&path).expect("read old after rename fail"),
            bytes1
        );
        assert!(!path.with_extension("exp.1").exists());

        // Temp creation failure (read-only directory) leaves the old generation untouched.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        assert!(write_checkpoint_file(&dir, scope, &bytes2).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert_eq!(
            read_checkpoint_file(&path).expect("read old after temp fail"),
            bytes1
        );

        // Rotation failure (backup path is a non-empty directory) leaves the old file intact.
        let old = path.with_extension("exp.1");
        std::fs::create_dir_all(old.join("blocker")).expect("blocker dir");
        assert!(write_checkpoint_file(&dir, scope, &bytes2).is_err());
        assert_eq!(
            read_checkpoint_file(&path).expect("read old after rotate fail"),
            bytes1
        );
        let _ = std::fs::remove_dir_all(&old);

        // Successful save rotates the previous generation to .exp.1 with private modes.
        let path2 = write_checkpoint_file(&dir, scope, &bytes2).expect("gen2");
        assert_eq!(path2, path);
        assert_eq!(read_checkpoint_file(&path).expect("read gen2"), bytes2);
        assert_eq!(read_checkpoint_file(&old).expect("read backup"), bytes1);
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&old).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        assert!(
            !std::fs::read_dir(&dir).expect("rd").any(|e| e
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "no temp file left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_continues_past_errors_and_reports_partial_failure() {
        let dir = std::env::temp_dir().join(format!("gorca-exp-purge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let scope = HashedScopeKey::from_hmac_tag(0x77);
        let (_, _, bytes) = sample();
        let path = write_checkpoint_file(&dir, scope, &bytes).expect("write");
        let old = path.with_extension("exp.1");
        // Make `.exp` a non-empty directory: removing it fails, `.exp.1` must still be removed.
        std::fs::remove_file(&path).expect("rm exp");
        std::fs::create_dir_all(path.join("blocker")).expect("blocker");
        std::fs::write(&old, &bytes).expect("backup");
        let report = purge_checkpoint_file(&dir, scope);
        assert_eq!(report.removed, 1);
        assert_eq!(report.failed, 1);
        assert!(!report.complete());
        assert!(!old.exists(), "backup removed despite first failure");
        assert!(path.is_dir());
        assert!(remove_checkpoint_file(&dir, scope).is_err());

        // remove_all continues to other scopes and reports failure.
        std::fs::remove_dir_all(&path).expect("rm blocker");
        write_checkpoint_file(&dir, HashedScopeKey::from_hmac_tag(1), &bytes).expect("scope1");
        write_checkpoint_file(&dir, HashedScopeKey::from_hmac_tag(2), &bytes).expect("scope2");
        let blocked = dir.join("blocked.exp");
        std::fs::create_dir_all(blocked.join("blocker")).expect("blocked dir");
        let report = purge_all_checkpoints(&dir);
        assert!(report.failed >= 1);
        assert!(report.removed >= 2);
        assert!(!report.complete());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn v2_model() -> ModelState {
        ModelState::fresh(
            crate::model::GruConfig::default(),
            crate::model::DEFAULT_SEED,
        )
        .expect("model")
    }

    fn map_state() -> ExperienceMapState {
        let mut samples = Vec::new();
        for i in 0..48usize {
            let feats = [
                u8::try_from(i % 3).unwrap_or(0),
                u8::try_from(10 + (i % 5) * 8).unwrap_or(0),
                u8::try_from(i % 4).unwrap_or(0),
                u8::try_from(i % 16).unwrap_or(0),
                u8::try_from(i % 3).unwrap_or(0),
                0,
                0,
                0,
                0,
                0,
            ];
            let command = crate::features::command_of_slot(u8::try_from(i % 16 + 1).unwrap_or(1));
            samples.push(crate::map::ExperienceMapSample { feats, command });
        }
        match crate::map::build_experience_map(
            &samples,
            gorca_map::ArithmeticProfile::Canonical,
            None,
        )
        .expect("map build")
        {
            crate::map::ExperienceMapBuild::Ready(state) => *state,
            crate::map::ExperienceMapBuild::Fallback(reason) => {
                panic!("fixture map fell back: {reason:?}")
            }
        }
    }

    #[test]
    fn v2_map_section_round_trips_and_old_v2_bytes_stay_identical() {
        let (_, store, _) = sample();
        let model = v2_model();
        let map = map_state();
        let plain = encode_exp_v2(&store, &model).expect("plain v2");
        let none = encode_exp_v2_with_map(&store, &model, None).expect("none map");
        assert_eq!(plain, none, "no-map v2 bytes are unchanged");
        assert_eq!(
            u32::from_le_bytes(plain[8..12].try_into().expect("flags")) & EXP_FLAG_EXPERIENCE_MAP,
            0
        );
        let with = encode_exp_v2_with_map(&store, &model, Some(&map)).expect("with map");
        assert!(with.len() > plain.len());
        assert_eq!(
            u32::from_le_bytes(with[8..12].try_into().expect("flags")) & EXP_FLAG_EXPERIENCE_MAP,
            EXP_FLAG_EXPERIENCE_MAP
        );
        let (meta, decoded, decoded_model, decoded_map) =
            decode_exp_v2_with_map(&with).expect("decode map v2");
        assert_eq!(decoded, store);
        assert_eq!(decoded_model.params, model.params);
        assert_eq!(decoded_map.as_ref(), Some(&map));
        assert_eq!(
            meta.flags & EXP_FLAG_EXPERIENCE_MAP,
            EXP_FLAG_EXPERIENCE_MAP
        );
        assert!(meta.table_versions.contains(&CheckpointTable::ExpMapV1));
        let (_, _, _, again) =
            decode_exp_v2_with_map(&encode_exp_v2_with_map(&store, &model, Some(&map)).expect("2"))
                .expect("decode 2");
        assert_eq!(again.as_ref(), Some(&map));
        let (_, _, _, back) = decode_exp_v2_with_map(&plain).expect("plain decode");
        assert!(back.is_none());
        let any = decode_exp_any(&with).expect("any");
        assert!(matches!(any, ExpCheckpoint::V2 { map: Some(_), .. }));
        meta.validate().expect("meta validates");
    }

    #[test]
    fn corrupt_map_sections_fail_closed() {
        let (_, store, _) = sample();
        let model = v2_model();
        let map = map_state();
        let good = encode_exp_v2_with_map(&store, &model, Some(&map)).expect("encode");
        let payload = map.encode_section().expect("section");
        let map_start = good.len() - CHECKSUM_BYTES - payload.len() - 4;
        let mut bad_magic = good.clone();
        bad_magic[map_start + 4] ^= 0xff;
        resign(&mut bad_magic);
        assert!(matches!(
            decode_exp_v2_with_map(&bad_magic),
            Err(ExpError::BadMagic)
        ));
        // Huge map length prefix with a recomputed checksum is rejected before allocation.
        let mut huge = good.clone();
        huge[map_start..map_start + 4].copy_from_slice(
            &u32::try_from(EXP_MAP_MAX_BYTES + 1)
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        resign(&mut huge);
        assert!(matches!(
            decode_exp_v2_with_map(&huge),
            Err(ExpError::TooLarge(_))
        ));
        // Truncating a byte inside the declared section is rejected.
        let mut short = good[..good.len() - 1].to_vec();
        resign(&mut short);
        assert!(matches!(
            decode_exp_v2_with_map(&short),
            Err(ExpError::Truncated | ExpError::ChecksumMismatch)
        ));
        // Corrupted map counts while the checksum is valid (bad section totals).
        let mut bad_counts = good.clone();
        let counts_off = map_start + 4 + 4 + 2 + 2 + 2 + 2 + 4 + map.cell_count() * 24 * 4;
        if counts_off + 4 <= good.len() - CHECKSUM_BYTES {
            bad_counts[counts_off..counts_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            resign(&mut bad_counts);
            assert!(decode_exp_v2_with_map(&bad_counts).is_err());
        }
        // Source model/map types are Debug without leaking any text.
        let debug = format!("{map:?}");
        assert!(debug.starts_with("ExperienceMapState"));
    }

    fn resign(bytes: &mut [u8]) {
        let len = bytes.len();
        let digest = Sha256::digest(&bytes[..len - 32]);
        bytes[len - 32..].copy_from_slice(&digest);
    }

    #[test]
    fn v2_rejects_noncanonical_last_day() {
        let (_, store, _) = sample();
        let model = v2_model();
        let mut bytes = encode_exp_v2(&store, &model).expect("encode");
        let updated = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        assert_eq!(updated, store.updated_day);
        bytes[44..48].copy_from_slice(&updated.wrapping_add(7).to_le_bytes());
        resign(&mut bytes);
        assert!(matches!(
            decode_exp_v2_with_map(&bytes),
            Err(ExpError::Layer(gorca_layer::LayerError::CheckpointInvalid(
                _
            )))
        ));
    }

    #[test]
    fn checkpoint_metadata_matches_layer_validation_and_keeps_bounds() {
        let (meta, _, bytes) = sample();
        meta.validate().expect("meta valid");
        assert_eq!(meta.aggregate.contexts_cap, MAX_HEURISTIC_CONTEXTS);
        assert!(meta.aggregate.bytes_estimate <= MAX_HEURISTIC_BYTES);
        assert!(meta.aggregate.transitions <= u32::try_from(MAX_TRANSITIONS).unwrap_or(u32::MAX));
        assert!(meta.aggregate.commands <= MAX_EXP_COMMANDS);
        assert_eq!(meta.aggregate.scope, meta.scope);
        assert_eq!(meta.total_bytes as usize, bytes.len());
        assert!(meta.total_bytes <= 4 * 1024 * 1024);
    }

    #[test]
    fn guarded_write_never_publishes_cancelled_superseded_or_reset_tokens() {
        let dir = std::env::temp_dir().join(format!(
            "gorca-exp-gate-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let scope = HashedScopeKey::from_hmac_tag(0x99);
        let (_, _, bytes1) = sample();
        let mut bytes2 = bytes1.clone();
        let n = bytes2.len();
        // Change one byte and fix the checksum so bytes2 is a distinct valid checkpoint.
        bytes2[n - 40] ^= 0x01;
        let digest = Sha256::digest(&bytes2[..n - 32]);
        bytes2[n - 32..].copy_from_slice(&digest);
        let gate = CheckpointGate::new();

        // Cancelled token (save timeout): staging may run, but never rotate/rename or leave temp.
        let cancelled = gate.begin_save();
        gate.cancel(cancelled);
        assert!(matches!(
            write_checkpoint_file_guarded(&dir, scope, &bytes1, &gate, cancelled),
            Err(ExpError::PublishCancelled)
        ));
        let path = dir.join(format!("{}.exp", scope.file_component()));
        assert!(!path.exists(), "cancelled write did not publish");
        assert!(!path.with_extension("exp.1").exists());
        assert!(
            !std::fs::read_dir(&dir).expect("rd").any(|e| e
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "cancelled write cleaned its temp file"
        );

        // A later save wins; an older still-in-flight token cannot overwrite it.
        let older = gate.begin_save();
        let newer = gate.begin_save();
        let path = write_checkpoint_file_guarded(&dir, scope, &bytes2, &gate, newer)
            .expect("newer publishes");
        assert_eq!(read_checkpoint_file(&path).expect("read newer"), bytes2);
        assert!(matches!(
            write_checkpoint_file_guarded(&dir, scope, &bytes1, &gate, older),
            Err(ExpError::PublishCancelled)
        ));
        assert_eq!(read_checkpoint_file(&path).expect("older rejected"), bytes2);

        // Reset invalidation blocks every token from before the reset (epoch mismatch).
        let before_reset = gate.begin_save();
        gate.invalidate();
        assert!(!gate.is_live(before_reset));
        assert!(matches!(
            write_checkpoint_file_guarded(&dir, scope, &bytes1, &gate, before_reset),
            Err(ExpError::PublishCancelled)
        ));
        assert_eq!(
            read_checkpoint_file(&path).expect("reset token rejected"),
            bytes2
        );
        // A token from the new epoch publishes normally.
        let after_reset = gate.begin_save();
        assert!(gate.is_live(after_reset));
        write_checkpoint_file_guarded(&dir, scope, &bytes1, &gate, after_reset)
            .expect("post-reset publishes");
        assert_eq!(read_checkpoint_file(&path).expect("read reset gen"), bytes1);
        assert!(
            !std::fs::read_dir(&dir).expect("rd").any(|e| e
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "no temp files left"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
