// SPDX-License-Identifier: GPL-3.0-or-later
//! Keyed hash primitive, session key and `ContentKey` derivation (ADR-0002 §7.1, ADR-0036 §3.8).
//!
//! `ContentKey = keyed_hash(K_session, "gorca.ck.v1" ‖ modality_tag ‖ view_version ‖
//! normalised_input)[0..16]`. The domain and modality strings are passed as separate parts and
//! concatenated in fixed order, without separators, exactly as the ADR string requires:
//! `modality_tag` is `b"text/v1"` or `b"struct/v1"` and `view_version` is the single byte `1`.
//! The 32-byte digest is truncated to its first 16 bytes, read big-endian into `u128`.

use std::io::Read;

use gorca_model::fact::ContentKey;
use sha2::{Digest, Sha256};

use crate::privacy::Modality;

/// Domain string of every content key (ADR-0002 §7.1).
pub const CONTENT_KEY_DOMAIN: &[u8] = b"gorca.ck.v1";
/// Domain string of every hashed-ngram token.
pub const NGRAM_DOMAIN: &[u8] = b"gorca.ngram.v1";
/// View version mixed into content keys.
pub const VIEW_VERSION: u8 = 1;

/// Keyed hash behind content keys and encoder tokens (Q-3). The implementation computes a
/// keyed MAC over `domain` followed by every part in order; callers fix the exact byte order.
pub trait KeyedHash: Send + Sync {
    /// One keyed hash of `domain ‖ parts[0] ‖ parts[1] ‖ …` under `key`.
    fn keyed_hash(&self, key: &SessionKey, domain: &[u8], parts: &[&[u8]]) -> [u8; 32];
}

/// Keyed HMAC-SHA-256 (RFC 2104), the Q-3 fallback primitive.
#[derive(Copy, Clone, Debug, Default)]
pub struct HmacSha256;

impl KeyedHash for HmacSha256 {
    fn keyed_hash(&self, key: &SessionKey, domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut message =
            Vec::with_capacity(domain.len() + parts.iter().map(|p| p.len()).sum::<usize>());
        message.extend_from_slice(domain);
        for part in parts {
            message.extend_from_slice(part);
        }
        hmac_sha256(key.as_bytes(), &message)
    }
}

/// RFC 2104 HMAC over SHA-256. The block size is 64 bytes; a longer key is hashed first.
#[must_use]
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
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
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// 256-bit session key, random at process start and RAM-only (ADR-0036 §3.8).
///
/// Never logged or persisted: `Debug` prints only `SessionKey(..)`. The bytes are overwritten
/// with zeros on drop (best effort; no `unsafe` in this workspace).
pub struct SessionKey([u8; 32]);

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKey(..)")
    }
}

impl SessionKey {
    /// 32 random bytes from the OS RNG (`/dev/urandom`), with a time/pid fallback if the device
    /// cannot be read. No keyring, no persistence.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        let mut ok = false;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            ok = f.read_exact(&mut bytes).is_ok();
        }
        if !ok || bytes.iter().all(|&b| b == 0) {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let local = 0u8;
            let a = std::ptr::addr_of!(local) as usize as u128;
            let x = t ^ a.rotate_left(37) ^ u128::from(std::process::id());
            let lo = x.to_le_bytes();
            let hi = (x.rotate_left(83) ^ x.wrapping_mul(0x9e37_79b9_7f4a_7c15)).to_le_bytes();
            bytes[..16].copy_from_slice(&lo);
            bytes[16..].copy_from_slice(&hi);
            if bytes.iter().all(|&b| b == 0) {
                bytes[0] = 0x5a;
            }
        }
        Self(bytes)
    }

    /// Fixed key for deterministic tests and golden vectors.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the key bytes (key derivation and keyed hashing only).
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for SessionKey {
    fn drop(&mut self) {
        self.0.fill(0);
        // Keep the store observable to the optimiser as zeroing happens before release.
        std::hint::black_box(&self.0);
    }
}

/// Derive the 128-bit content key of one normalised view under `session` (ADR-0036 §3.8).
///
/// The hash input is `b"gorca.ck.v1" ‖ modality.tag() ‖ [1] ‖ normalised.as_bytes()`. Only the
/// first 16 digest bytes are kept, read as a big-endian `u128`. Callers must have run
/// eligibility first (PR-1); this function is never called on an excluded candidate.
#[must_use]
pub fn content_key(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    modality: Modality,
    normalised: &str,
) -> ContentKey {
    let version = [VIEW_VERSION];
    let digest = hasher.keyed_hash(
        session,
        CONTENT_KEY_DOMAIN,
        &[modality.tag(), &version, normalised.as_bytes()],
    );
    let mut first = [0u8; 16];
    first.copy_from_slice(&digest[..16]);
    ContentKey(u128::from_be_bytes(first))
}
