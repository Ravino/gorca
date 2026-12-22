// SPDX-License-Identifier: GPL-3.0-or-later
//! Content-keyed mini vectors for the Related chooser (ADR-0002 subset, ADR-0036 §3.8).
//!
//! Pure, neutral and tokio-free: a keyed hash with the ADR-0002 `gorca.ck.v1` domain string and
//! 128-bit truncated [`gorca_model::fact::ContentKey`], pure privacy-policy eligibility evaluated
//! before any key is derived, the deterministic [`HashNgramV1`] text/structure encoders, and the
//! RAM-only [`FeatureStore`] (hard cap 96 MiB, LRU over unreferenced entries, posting lists).
//! No files, no sockets, no persistence, no logs of vectors or keys.
//!
//! **Q-3 hash primitive.** `blake3` is not in the workspace lock/cache. This crate uses keyed
//! HMAC-SHA-256 (`sha2`, already in the lock through `gorca-plugin-host`) as the ADR fallback
//! behind the [`KeyedHash`] trait. The domain string, parts concatenation and truncated 128-bit
//! output are the ADR-0002 contract; only the primitive differs, and keys are session-only and
//! RAM-only, so there is no persistence-compatibility surface.

mod encoder;
mod hash;
mod privacy;
mod store;

#[cfg(test)]
mod tests;

pub use encoder::{
    CandidateOutcome, EncodeError, EncodedVector, EncodedViews, EncoderId, EncoderKind,
    HASH_NGRAM_STRUCT, HASH_NGRAM_TEXT, HashNgramV1, encode_candidate, encode_hash_ngram,
};
pub use hash::{
    CONTENT_KEY_DOMAIN, HmacSha256, KeyedHash, NGRAM_DOMAIN, SessionKey, VIEW_VERSION, content_key,
};
pub use privacy::{
    Candidate, DefaultPrivacyPolicy, Eligibility, Exclusion, Modality, NormalisedInput,
    PrivacyPolicy, normalise_text, structure_tokens,
};
pub use store::{DEFAULT_STORE_BUDGET, ENTRY_OVERHEAD, FeatureStore, VectorEntry};
