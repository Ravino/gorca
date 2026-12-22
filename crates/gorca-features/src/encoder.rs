// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic `HashNgramV1` encoders and the key derivation pipeline (ADR-0036 §3.8).
//!
//! Case-folded (Unicode lowercase) alphanumeric word unigrams and boundary-marked character
//! 3-grams over each word. Each token is keyed-hashed into one bucket `h % D` with a sign bit;
//! raw term frequency is weighted `1 + floor(log2(tf))`; signed integer bucket counts are
//! accumulated in lexicographically sorted token order, normalised in `f64` and stored as
//! fixed-order L2-normalised `f32` vectors (text D=256, structure D=64). No stopwords, no model,
//! no network, no quantisation.

use std::collections::BTreeMap;
use std::sync::Arc;

use gorca_model::fact::ContentKey;
use unicode_normalization::UnicodeNormalization;

use crate::hash::{KeyedHash, NGRAM_DOMAIN, SessionKey, content_key};
use crate::privacy::{Eligibility, Exclusion, Modality, PrivacyPolicy};

/// Encoder family (ADR-0002 §7.1: the encoder is not in the key).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum EncoderKind {
    HashNgram,
}

/// Encoder identity stored next to every vector. The version is bumped on any algorithm change.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct EncoderId {
    pub kind: EncoderKind,
    pub version: u16,
    pub dim: u16,
}

/// Text-view encoder: `HashNgram`, version 1, D=256.
pub const HASH_NGRAM_TEXT: EncoderId = EncoderId {
    kind: EncoderKind::HashNgram,
    version: 1,
    dim: 256,
};

/// Structure-view encoder: `HashNgram`, version 1, D=64.
pub const HASH_NGRAM_STRUCT: EncoderId = EncoderId {
    kind: EncoderKind::HashNgram,
    version: 1,
    dim: 64,
};

impl EncoderId {
    /// Whether this id is one of the 0.6.0 `HashNgramV1` encoders this crate implements.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self.kind, EncoderKind::HashNgram)
            && self.version == 1
            && (self.dim == HASH_NGRAM_TEXT.dim || self.dim == HASH_NGRAM_STRUCT.dim)
    }

    /// Modality of one supported encoder id.
    #[must_use]
    pub const fn modality(self) -> Option<Modality> {
        if self.version != 1 || !matches!(self.kind, EncoderKind::HashNgram) {
            return None;
        }
        if self.dim == HASH_NGRAM_TEXT.dim {
            Some(Modality::Text)
        } else if self.dim == HASH_NGRAM_STRUCT.dim {
            Some(Modality::Struct)
        } else {
            None
        }
    }
}

/// Errors of encoding one normalised view. Fail closed: no vector is stored.
#[derive(Copy, Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EncodeError {
    #[error("encoder id is not HashNgramV1 with a supported dimension")]
    UnsupportedEncoder,
    #[error("normalised input has no alphanumeric tokens")]
    EmptyInput,
    #[error("hashed bucket counts cancelled to a zero vector")]
    ZeroVector,
}

/// One keyed, encoded view: content key, encoder id and unit vector.
#[derive(Clone, Debug)]
pub struct EncodedVector {
    pub key: ContentKey,
    pub encoder: EncoderId,
    pub vector: Arc<[f32]>,
}

/// Both views of one eligible candidate.
#[derive(Clone, Debug)]
pub struct EncodedViews {
    pub text: EncodedVector,
    pub structure: EncodedVector,
}

/// Outcome of the privacy-first candidate pipeline.
#[derive(Clone, Debug)]
pub enum CandidateOutcome {
    Encoded(EncodedViews),
    Excluded(Exclusion),
    EncodeFailed(EncodeError),
}

/// Marker type of the deterministic hashed n-gram encoder.
#[derive(Copy, Clone, Debug, Default)]
pub struct HashNgramV1;

impl HashNgramV1 {
    /// Encode one normalised view under `session`.
    ///
    /// # Errors
    /// [`EncodeError`] for an unsupported encoder id, an input without alphanumeric tokens, or
    /// a zero vector after signed-bucket cancellation.
    pub fn encode(
        hasher: &dyn KeyedHash,
        session: &SessionKey,
        encoder: EncoderId,
        input: &str,
    ) -> Result<Arc<[f32]>, EncodeError> {
        encode_hash_ngram(hasher, session, encoder, input)
    }
}

/// Lowercase and split `input` into Unicode alphanumeric word runs.
fn words(input: &str) -> Vec<Vec<char>> {
    let mut out = Vec::new();
    let mut current: Vec<char> = Vec::new();
    for c in input.nfc().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Raw token frequencies: unigram `u:<word>` and each boundary-marked 3-gram `g:<chars>`.
fn token_counts(input: &str) -> BTreeMap<String, u32> {
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for word in words(input) {
        let unigram: String = word.iter().collect();
        *counts.entry(format!("u:{unigram}")).or_insert(0) += 1;
        let mut marked = Vec::with_capacity(word.len() + 2);
        marked.push('^');
        marked.extend_from_slice(&word);
        marked.push('$');
        if marked.len() >= 3 {
            for window in marked.windows(3) {
                let mut token = String::with_capacity(5);
                token.push_str("g:");
                token.extend(window);
                *counts.entry(token).or_insert(0) += 1;
            }
        }
    }
    counts
}

/// `1 + floor(log2(tf))` for `tf >= 1`.
fn sublinear(tf: u32) -> i64 {
    if tf == 0 {
        return 0;
    }
    let floor_log2 = u32::BITS - 1 - tf.leading_zeros();
    1 + i64::from(floor_log2)
}

/// Encode a normalised view with `HashNgramV1` (ADR-0036 §3.8).
///
/// # Errors
/// [`EncodeError`] when the encoder id is unsupported, no token exists or every bucket
/// cancelled to zero.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn encode_hash_ngram(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    encoder: EncoderId,
    input: &str,
) -> Result<Arc<[f32]>, EncodeError> {
    if !encoder.is_supported() || encoder.kind != EncoderKind::HashNgram {
        return Err(EncodeError::UnsupportedEncoder);
    }
    let counts = token_counts(input);
    if counts.is_empty() {
        return Err(EncodeError::EmptyInput);
    }
    let dim = usize::from(encoder.dim);
    let mut buckets = vec![0i64; dim];
    // `BTreeMap` iteration is lexicographic token order, independent of hash-map iteration.
    for (token, tf) in &counts {
        let digest = hasher.keyed_hash(session, NGRAM_DOMAIN, &[token.as_bytes()]);
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        let h = u64::from_le_bytes(first);
        let bucket = usize::try_from(h % u64::from(encoder.dim))
            .unwrap_or(0)
            .min(dim - 1);
        let weight = sublinear(*tf);
        if (h >> 63) & 1 == 0 {
            buckets[bucket] += weight;
        } else {
            buckets[bucket] -= weight;
        }
    }
    let mut sum_sq = 0.0f64;
    for &b in &buckets {
        let bf = b as f64;
        sum_sq += bf * bf;
    }
    if sum_sq == 0.0 {
        return Err(EncodeError::ZeroVector);
    }
    let norm = sum_sq.sqrt();
    let out: Vec<f32> = buckets.iter().map(|&b| (b as f64 / norm) as f32).collect();
    Ok(out.into())
}

/// Privacy-first candidate pipeline: evaluate eligibility for both views (before any key or
/// hash), then derive content keys and encode the unit vectors. Excluded candidates never reach
/// the hasher (PR-1).
pub fn encode_candidate(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    policy: &dyn PrivacyPolicy,
    candidate: &crate::privacy::Candidate<'_>,
) -> CandidateOutcome {
    let text = match policy.eligibility(candidate, Modality::Text) {
        Eligibility::Allowed(input) => input,
        Eligibility::Excluded(exclusion) => return CandidateOutcome::Excluded(exclusion),
    };
    let structure = match policy.eligibility(candidate, Modality::Struct) {
        Eligibility::Allowed(input) => input,
        Eligibility::Excluded(exclusion) => return CandidateOutcome::Excluded(exclusion),
    };
    let text_vector = match encode_hash_ngram(hasher, session, HASH_NGRAM_TEXT, &text.text) {
        Ok(vector) => vector,
        Err(err) => return CandidateOutcome::EncodeFailed(err),
    };
    let struct_vector = match encode_hash_ngram(hasher, session, HASH_NGRAM_STRUCT, &structure.text)
    {
        Ok(vector) => vector,
        Err(err) => return CandidateOutcome::EncodeFailed(err),
    };
    let text_key = content_key(hasher, session, Modality::Text, &text.text);
    let struct_key = content_key(hasher, session, Modality::Struct, &structure.text);
    CandidateOutcome::Encoded(EncodedViews {
        text: EncodedVector {
            key: text_key,
            encoder: HASH_NGRAM_TEXT,
            vector: text_vector,
        },
        structure: EncodedVector {
            key: struct_key,
            encoder: HASH_NGRAM_STRUCT,
            vector: struct_vector,
        },
    })
}
