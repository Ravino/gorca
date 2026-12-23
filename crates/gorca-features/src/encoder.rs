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
use std::fmt;
use std::sync::Arc;

use gorca_model::fact::ContentKey;
use unicode_normalization::UnicodeNormalization;

use crate::hash::{KeyedHash, NGRAM_DOMAIN, SessionKey, content_key};
use crate::privacy::{Eligibility, Exclusion, Modality, PrivacyPolicy};
use crate::views::{
    LayoutFeatures, VIEW_MASK_CODE, VIEW_MASK_LAYOUT, VIEW_MASK_STRUCT, VIEW_MASK_TEXT,
    code_tokens, layout_tokens,
};

/// Encoder family (ADR-0002 §7.1: the encoder is not in the key).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum EncoderKind {
    HashNgram,
    HashLayout,
    HashCode,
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

/// Layout-view encoder: `HashLayout`, version 1, D=64.
pub const HASH_LAYOUT: EncoderId = EncoderId {
    kind: EncoderKind::HashLayout,
    version: 1,
    dim: 64,
};

/// Code-view encoder: `HashCode`, version 1, D=64.
pub const HASH_CODE: EncoderId = EncoderId {
    kind: EncoderKind::HashCode,
    version: 1,
    dim: 64,
};

impl EncoderId {
    /// Whether this id is one of the 0.6.0 `HashNgramV1` encoders this crate implements.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        if self.version != 1 {
            return false;
        }
        match self.kind {
            EncoderKind::HashNgram => {
                self.dim == HASH_NGRAM_TEXT.dim || self.dim == HASH_NGRAM_STRUCT.dim
            }
            EncoderKind::HashLayout | EncoderKind::HashCode => self.dim == 64,
        }
    }

    /// Modality of one supported encoder id.
    #[must_use]
    pub const fn modality(self) -> Option<Modality> {
        if self.version != 1 {
            return None;
        }
        match self.kind {
            EncoderKind::HashNgram => {
                if self.dim == HASH_NGRAM_TEXT.dim {
                    Some(Modality::Text)
                } else if self.dim == HASH_NGRAM_STRUCT.dim {
                    Some(Modality::Struct)
                } else {
                    None
                }
            }
            EncoderKind::HashLayout => {
                if self.dim == 64 {
                    Some(Modality::Layout)
                } else {
                    None
                }
            }
            EncoderKind::HashCode => {
                if self.dim == 64 {
                    Some(Modality::Code)
                } else {
                    None
                }
            }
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
pub fn encode_hash_ngram(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    encoder: EncoderId,
    input: &str,
) -> Result<Arc<[f32]>, EncodeError> {
    if !encoder.is_supported() || encoder.kind != EncoderKind::HashNgram {
        return Err(EncodeError::UnsupportedEncoder);
    }
    encode_counts(hasher, session, encoder, &token_counts(input))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn encode_counts(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    encoder: EncoderId,
    counts: &BTreeMap<String, u32>,
) -> Result<Arc<[f32]>, EncodeError> {
    if counts.is_empty() {
        return Err(EncodeError::EmptyInput);
    }
    let dim = usize::from(encoder.dim);
    if dim == 0 {
        return Err(EncodeError::UnsupportedEncoder);
    }
    let mut buckets = vec![0i64; dim];
    // `BTreeMap` iteration is lexicographic token order, independent of hash-map iteration.
    for (token, tf) in counts {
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

/// Encode a Layout token string with `HashLayout` (`HASH_LAYOUT`, D=64).
///
/// # Errors
/// [`EncodeError`] when the token string is empty or cancels to a zero vector.
pub fn encode_layout_tokens(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    tokens: &str,
) -> Result<Arc<[f32]>, EncodeError> {
    encode_counts(hasher, session, HASH_LAYOUT, &token_counts(tokens))
}

/// Encode text-free layout features with `HashLayout` v1 (D=64).
///
/// # Errors
/// [`EncodeError`] when the token string is empty or cancels to a zero vector.
pub fn encode_layout(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    features: &LayoutFeatures,
) -> Result<Arc<[f32]>, EncodeError> {
    encode_layout_tokens(hasher, session, &layout_tokens(features))
}

fn token_list_counts(tokens: &[String]) -> BTreeMap<String, u32> {
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for token in tokens {
        *counts.entry(token.clone()).or_insert(0) += 1;
    }
    counts
}

/// Encode Code text with the symbol-preserving tokenizer and `HashCode` v1 (D=64).
///
/// # Errors
/// [`EncodeError`] when no token exists or cancels to a zero vector.
pub fn encode_code(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    input: &str,
) -> Result<Arc<[f32]>, EncodeError> {
    encode_counts(
        hasher,
        session,
        HASH_CODE,
        &token_list_counts(&code_tokens(input)),
    )
}

/// Both views of one eligible candidate (0.6 path, unchanged).
#[derive(Clone, Debug)]
pub struct EncodedViews {
    pub text: EncodedVector,
    pub structure: EncodedVector,
}

/// Multi-view encoding result (0.7): one optional encoded view per active content view.
#[derive(Clone)]
pub struct EncodedMultiViews {
    pub text: Option<EncodedVector>,
    pub structure: Option<EncodedVector>,
    pub layout: Option<EncodedVector>,
    pub code: Option<EncodedVector>,
}

impl fmt::Debug for EncodedMultiViews {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedMultiViews")
            .field("text", &self.text.is_some())
            .field("structure", &self.structure.is_some())
            .field("layout", &self.layout.is_some())
            .field("code", &self.code.is_some())
            .finish()
    }
}

impl EncodedMultiViews {
    /// 5-bit view mask of the present encoded views (Ocr is never set in 0.7).
    #[must_use]
    pub fn mask(&self) -> u8 {
        let mut mask = 0u8;
        if self.text.is_some() {
            mask |= VIEW_MASK_TEXT;
        }
        if self.structure.is_some() {
            mask |= VIEW_MASK_STRUCT;
        }
        if self.layout.is_some() {
            mask |= VIEW_MASK_LAYOUT;
        }
        if self.code.is_some() {
            mask |= VIEW_MASK_CODE;
        }
        mask
    }

    /// Whether no view is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mask() == 0
    }
}

/// Outcome of the privacy-first multi-view pipeline.
#[derive(Clone, Debug)]
pub enum ViewsOutcome {
    Views(EncodedMultiViews),
    Excluded(Exclusion),
    Failed(EncodeError),
}

fn is_policy_level_exclusion(e: Exclusion) -> bool {
    matches!(
        e,
        Exclusion::PasswordRole
            | Exclusion::InsidePassword
            | Exclusion::SensitiveApp
            | Exclusion::SystemPrompt
            | Exclusion::TerminalContent
            | Exclusion::SecretPattern
            | Exclusion::Redacted
            | Exclusion::Unknown
    )
}

/// Multi-view privacy-first pipeline: evaluate the policy for Text, Struct, Layout and Code
/// before any key/hash. Policy-level exclusions exclude the node from all views; an empty or
/// editable-only text field drops only the Text bit (Struct/Layout remain available). Ocr is
/// reserved and never produced. Existing text/struct keys and vectors are byte-identical to
/// [`encode_candidate`] when both are present.
pub fn encode_views(
    hasher: &dyn KeyedHash,
    session: &SessionKey,
    policy: &dyn PrivacyPolicy,
    candidate: &crate::privacy::Candidate<'_>,
) -> ViewsOutcome {
    let modalities = [
        Modality::Text,
        Modality::Struct,
        Modality::Layout,
        Modality::Code,
    ];
    let mut allowed: [Option<crate::privacy::NormalisedInput>; 4] = Default::default();
    for (slot, modality) in modalities.into_iter().enumerate() {
        match policy.eligibility(candidate, modality) {
            Eligibility::Allowed(input) => allowed[slot] = Some(input),
            Eligibility::Excluded(exclusion) => {
                if is_policy_level_exclusion(exclusion) {
                    return ViewsOutcome::Excluded(exclusion);
                }
            }
        }
    }
    let mut out = EncodedMultiViews {
        text: None,
        structure: None,
        layout: None,
        code: None,
    };
    for (slot, modality) in modalities.into_iter().enumerate() {
        let Some(input) = allowed[slot].take() else {
            continue;
        };
        let vector = match modality {
            Modality::Text => encode_hash_ngram(hasher, session, HASH_NGRAM_TEXT, &input.text),
            Modality::Struct => encode_hash_ngram(hasher, session, HASH_NGRAM_STRUCT, &input.text),
            Modality::Layout => encode_layout_tokens(hasher, session, &input.text),
            Modality::Code => encode_counts(
                hasher,
                session,
                HASH_CODE,
                &token_list_counts(&code_tokens(&input.text)),
            ),
            Modality::Ocr => continue,
        };
        let vector = match vector {
            Ok(v) => v,
            Err(err) => return ViewsOutcome::Failed(err),
        };
        let key = content_key(hasher, session, modality, &input.text);
        let encoded = EncodedVector {
            key,
            encoder: match modality {
                Modality::Text => HASH_NGRAM_TEXT,
                Modality::Struct => HASH_NGRAM_STRUCT,
                Modality::Layout => HASH_LAYOUT,
                Modality::Code => HASH_CODE,
                Modality::Ocr => continue,
            },
            vector,
        };
        match modality {
            Modality::Text => out.text = Some(encoded),
            Modality::Struct => out.structure = Some(encoded),
            Modality::Layout => out.layout = Some(encoded),
            Modality::Code => out.code = Some(encoded),
            Modality::Ocr => {}
        }
    }
    ViewsOutcome::Views(out)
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
