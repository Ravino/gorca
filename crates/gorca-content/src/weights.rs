// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca.weights.v1` pack codec and verifier (ADR-0039 §6).
//!
//! A pack is one self-contained binary file: magic `GWGT`, format version, kind, header JSON
//! (deterministic sorted keys, no wall-clock or user data), 64-byte aligned little-endian f32
//! tensors and a trailing SHA-256 over every preceding byte. Loading validates magic, version,
//! header schema, tensor dimensions/bounds/finiteness, checksum and the hard size cap; any
//! failure is typed and callers fall back to the closed-form 0.7 math. No tensor is executable
//! code and no network or user data is involved.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::similarity::{MAX_KMAX, SpaceId};

/// Magic bytes at the start of every `gorca.weights.v1` file.
pub const WEIGHTS_MAGIC: &[u8; 4] = b"GWGT";
/// Version of the `gorca.weights.v1` format (header `format` string and binary version).
pub const WEIGHTS_VERSION: &str = "gorca.weights.v1";
/// Binary format version.
pub const WEIGHTS_FORMAT_VERSION: u16 = 1;
/// Version of the `gorca.weights.v2` format (ADR-0039 §6.1 learned attention/enrichment pack).
pub const WEIGHTS_VERSION_V2: &str = "gorca.weights.v2";
/// Binary format version for the learned v2 pack.
pub const WEIGHTS_FORMAT_VERSION_V2: u16 = 2;
/// Operator version implemented by this crate for own v1 packs.
pub const WEIGHTS_OPERATOR_VERSION: &str = "learned.v1";
/// Operator version for the v2 pack (learned attention + enrichment).
pub const WEIGHTS_OPERATOR_VERSION_V2: &str = "learned.v2";
/// Required calibrated similarity table for learned v1 packs.
pub const WEIGHTS_SIMILARITY_VERSION: &str = "similarity.v3";
/// Required calibrated similarity table for learned v2 packs.
pub const WEIGHTS_SIMILARITY_VERSION_V2: &str = "similarity.v4";
/// Hard cap for a pack file (ADR-0039 §6.2).
pub const MAX_PACK_BYTES: usize = 64 * 1024 * 1024;
/// Targeted cap for own packs (metadata/guard; the hard cap still applies).
pub const MAX_OWN_PACK_BYTES: usize = 16 * 1024 * 1024;
/// Header JSON bound before parsing.
pub const MAX_HEADER_BYTES: usize = 256 * 1024;
/// Alignment of the tensor region and each tensor offset in the file.
pub const ALIGN: usize = 64;
/// Maximum number of tensors accepted in one pack.
pub const MAX_TENSORS: usize = 64;
/// Maximum tensor dimensionality accepted (vector or matrix).
pub const MAX_TENSOR_DIMS: usize = 2;
/// Maximum components in one dimension.
pub const MAX_TENSOR_DIM: u32 = 1 << 20;

const FORMAT_FIELDS: &[&str] = &[
    "format",
    "pack_id",
    "pack_version",
    "kind",
    "operator_version",
    "feature_schema",
    "encoders",
    "contracts",
    "corpus_id",
    "corpus_sha256",
    "seed",
    "script",
    "git_id",
    "licence",
    "provenance_note",
    "similarity",
    "tensors",
];

/// Kind of a weights pack.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PackKind {
    /// Clean-room own projection/fusion/enrichment pack.
    Own,
    /// Optional externally supplied Degtyar-adapter pack mapped into the same loader.
    DegtyarAdapter,
}

impl PackKind {
    /// Stable header name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            PackKind::Own => "own",
            PackKind::DegtyarAdapter => "degtyar_adapter",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "own" => Some(PackKind::Own),
            "degtyar_adapter" => Some(PackKind::DegtyarAdapter),
            _ => None,
        }
    }

    const fn wire(self) -> u8 {
        match self {
            PackKind::Own => 0,
            PackKind::DegtyarAdapter => 1,
        }
    }

    const fn from_wire(v: u8) -> Option<Self> {
        match v {
            0 => Some(PackKind::Own),
            1 => Some(PackKind::DegtyarAdapter),
            _ => None,
        }
    }
}

/// Typed, fail-closed pack errors (never an error message without falling back to closed-form).
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum WeightsError {
    /// File too short for the prefix/trailer.
    #[error("weights pack is truncated")]
    Truncated,
    /// File exceeds the hard 64 MiB cap.
    #[error("weights pack exceeds the hard size cap")]
    TooLarge,
    /// Magic did not match `GWGT`.
    #[error("weights pack magic mismatch")]
    InvalidMagic,
    /// Binary format version is not supported.
    #[error("unsupported weights format version {0}")]
    UnsupportedVersion(u16),
    /// Kind byte or header kind is unknown/conflicting.
    #[error("invalid weights pack kind")]
    InvalidKind,
    /// Reserved flags are not zero.
    #[error("invalid weights flags")]
    InvalidFlags,
    /// Header length is invalid or exceeds the bound.
    #[error("invalid weights header length")]
    InvalidHeaderLength,
    /// Header is not valid UTF-8/JSON or fails schema validation.
    #[error("invalid weights header: {0}")]
    InvalidHeader(&'static str),
    /// A required tensor is absent.
    #[error("missing weights tensor {0}")]
    MissingTensor(String),
    /// A tensor has the wrong id/dimensions/offset/overlap.
    #[error("invalid weights tensor {0}")]
    InvalidTensor(String),
    /// A tensor contains NaN/Infinity.
    #[error("non-finite weights tensor {0}")]
    NonFiniteTensor(String),
    /// Tensor or payload length does not match the header/offset table.
    #[error("invalid weights tensor layout")]
    InvalidLayout,
    /// Similarity table is missing, malformed or has a non-v3 version.
    #[error("invalid weights similarity table")]
    InvalidSimilarity,
    /// Operator or contract version is not supported.
    #[error("unsupported weights operator {0}")]
    UnsupportedOperator(String),
    /// Trailing checksum did not match the file content.
    #[error("weights pack checksum mismatch")]
    ChecksumMismatch,
    /// Encoding input was invalid.
    #[error("invalid weights encode input")]
    InvalidEncode,
}

/// Header similarity-calibration row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SimilarityRow {
    /// Space the calibrated threshold applies to.
    pub space: SpaceId,
    /// Calibrated Q16 base threshold.
    pub tau_q16: u16,
    /// Calibrated degree cap (`1..=1024`).
    pub kmax: u16,
}

impl SimilarityRow {
    /// Parse a stable space name.
    fn parse_space(name: &str) -> Option<SpaceId> {
        match name {
            "text" => Some(SpaceId::View(crate::views::View::Text)),
            "struct" => Some(SpaceId::View(crate::views::View::Struct)),
            "layout" => Some(SpaceId::View(crate::views::View::Layout)),
            "code" => Some(SpaceId::View(crate::views::View::Code)),
            "fusion" => Some(SpaceId::Fusion),
            _ => None,
        }
    }
}

/// Spec of one tensor in the header (offset relative to the aligned tensor region).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TensorSpec {
    /// Tensor id (stable operator key).
    pub id: String,
    /// Tensor dimensions (one or two positive entries, row-major).
    pub dims: Vec<u32>,
    /// Byte offset in the tensor region, 64-byte aligned.
    pub offset: u64,
}

impl TensorSpec {
    /// Number of f32 components (`product(dims)`), checked against bounds.
    fn numel(&self) -> Option<usize> {
        if self.dims.is_empty() || self.dims.len() > MAX_TENSOR_DIMS {
            return None;
        }
        let mut n = 1usize;
        for &d in &self.dims {
            if d == 0 || d > MAX_TENSOR_DIM {
                return None;
            }
            n = n.checked_mul(usize::try_from(d).ok()?)?;
        }
        Some(n)
    }

    /// Payload bytes of the tensor.
    fn byte_len(&self) -> Option<usize> {
        self.numel()?.checked_mul(std::mem::size_of::<f32>())
    }
}

/// Validated metadata parsed from a pack header (no tensor payload in Debug).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackHeader {
    /// Binary format version (1 or 2).
    pub format_version: u16,
    /// Pack kind.
    pub kind: PackKind,
    /// Stable pack id.
    pub pack_id: String,
    /// Pack version string.
    pub pack_version: String,
    /// Operator version string.
    pub operator_version: String,
    /// Feature/encoder schema description.
    pub feature_schema: String,
    /// Encoder identities by view.
    pub encoders: BTreeMap<String, String>,
    /// Required contract/table versions.
    pub contracts: BTreeMap<String, String>,
    /// Corpus identifier (fixture/synthetic corpus, never user data).
    pub corpus_id: String,
    /// Corpus SHA-256 hex.
    pub corpus_sha256: String,
    /// Training seed.
    pub seed: u64,
    /// Training script path/id.
    pub script: String,
    /// Training tree/git identity.
    pub git_id: String,
    /// Licence identifier (GPL-3.0-or-later for own packs).
    pub licence: String,
    /// Provenance note (clean-room/fixtures; no wall-clock).
    pub provenance_note: String,
    /// Calibrated similarity table version (`similarity.v3` or `similarity.v4`).
    pub similarity_version: String,
    /// Calibrated similarity rows.
    pub similarity: Vec<SimilarityRow>,
    /// Tensor table in header order.
    pub tensors: Vec<TensorSpec>,
}

impl PackHeader {
    /// Format label of this header (`gorca.weights.v1` or `gorca.weights.v2`).
    #[must_use]
    pub const fn format_name(&self) -> &'static str {
        match self.format_version {
            WEIGHTS_FORMAT_VERSION => WEIGHTS_VERSION,
            WEIGHTS_FORMAT_VERSION_V2 => WEIGHTS_VERSION_V2,
            _ => "gorca.weights.unknown",
        }
    }

    /// Calibrated rows by space.
    #[must_use]
    pub fn similarity_row(&self, space: SpaceId) -> Option<SimilarityRow> {
        self.similarity
            .iter()
            .copied()
            .find(|row| row.space == space)
    }
}

/// 64-byte-aligned tensor payload. The safe loader records the validated 64-byte file offset and
/// stores finite little-endian f32 values; Rust's safe `Vec<f32>` API cannot over-align heap
/// storage without `unsafe`, so alignment is guaranteed at the file/format boundary and checked
/// on every offset.
#[derive(Clone, PartialEq)]
pub struct AlignedF32 {
    values: Vec<f32>,
    file_offset: u64,
}

impl fmt::Debug for AlignedF32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlignedF32")
            .field("len", &self.values.len())
            .field("file_offset", &self.file_offset)
            .finish_non_exhaustive()
    }
}

impl AlignedF32 {
    /// Construct a validated payload (offset must be 64-byte aligned).
    pub fn new(values: Vec<f32>, file_offset: u64) -> Result<Self, WeightsError> {
        if !file_offset.is_multiple_of(u64::try_from(ALIGN).unwrap_or(1)) {
            return Err(WeightsError::InvalidLayout);
        }
        if values.iter().any(|v| !v.is_finite()) {
            return Err(WeightsError::NonFiniteTensor("tensor".to_owned()));
        }
        Ok(Self {
            values,
            file_offset,
        })
    }

    /// Values as a slice (finite little-endian f32 values loaded at a 64-byte-aligned file offset).
    #[must_use]
    pub fn as_slice(&self) -> &[f32] {
        &self.values
    }

    /// Number of f32 components.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Validated 64-byte aligned byte offset in the pack tensor region.
    #[must_use]
    pub const fn file_offset(&self) -> u64 {
        self.file_offset
    }
}

/// Metadata-only summary returned by [`WeightPack::summary`] / [`verify_weights_bytes`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackSummary {
    /// Header.
    pub header: PackHeader,
    /// Total file bytes.
    pub bytes: usize,
    /// Number of tensors.
    pub tensor_count: usize,
    /// SHA-256 of the whole pack, lowercase hex.
    pub sha256: String,
}

impl PackSummary {
    /// Whether this is an own pack.
    #[must_use]
    pub const fn is_own(&self) -> bool {
        matches!(self.header.kind, PackKind::Own)
    }
}

/// Parsed, verified weights pack.
#[derive(Clone, PartialEq)]
pub struct WeightPack {
    header: PackHeader,
    tensors: BTreeMap<String, AlignedF32>,
    bytes: usize,
    sha256: [u8; 32],
}

impl fmt::Debug for WeightPack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeightPack")
            .field("pack_id", &self.header.pack_id)
            .field("pack_version", &self.header.pack_version)
            .field("kind", &self.header.kind)
            .field("tensors", &self.tensors.len())
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl WeightPack {
    /// Parse and verify a `gorca.weights.v1` file from bytes.
    ///
    /// # Errors
    /// Any magic/version/header/tensor/layout/checksum/size failure fails closed.
    pub fn parse(bytes: &[u8]) -> Result<Self, WeightsError> {
        if bytes.len() > MAX_PACK_BYTES {
            return Err(WeightsError::TooLarge);
        }
        if bytes.len() < 4 + 2 + 1 + 1 + 4 + 32 {
            return Err(WeightsError::Truncated);
        }
        if &bytes[..4] != WEIGHTS_MAGIC {
            return Err(WeightsError::InvalidMagic);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != WEIGHTS_FORMAT_VERSION && version != WEIGHTS_FORMAT_VERSION_V2 {
            return Err(WeightsError::UnsupportedVersion(version));
        }
        let kind = PackKind::from_wire(bytes[6]).ok_or(WeightsError::InvalidKind)?;
        if kind == PackKind::Own && bytes.len() > MAX_OWN_PACK_BYTES {
            return Err(WeightsError::TooLarge);
        }
        if bytes[7] != 0 {
            return Err(WeightsError::InvalidFlags);
        }
        let header_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if header_len == 0 || header_len > MAX_HEADER_BYTES {
            return Err(WeightsError::InvalidHeaderLength);
        }
        let header_start = 12usize;
        let header_end = header_start
            .checked_add(header_len)
            .ok_or(WeightsError::InvalidHeaderLength)?;
        if header_end > bytes.len().saturating_sub(32) {
            return Err(WeightsError::Truncated);
        }
        let header_str = std::str::from_utf8(&bytes[header_start..header_end])
            .map_err(|_| WeightsError::InvalidHeader("not UTF-8"))?;
        let value: Value = serde_json::from_str(header_str)
            .map_err(|_| WeightsError::InvalidHeader("not JSON"))?;
        let header = validate_header(&value, kind, version)?;

        // Verify trailing SHA-256 over magic..before trailer.
        let trailer_start = bytes.len() - 32;
        let mut hasher = Sha256::new();
        hasher.update(&bytes[..trailer_start]);
        let content_digest: [u8; 32] = hasher.finalize().into();
        if content_digest.as_slice() != &bytes[trailer_start..] {
            return Err(WeightsError::ChecksumMismatch);
        }
        // Metadata fingerprint covers the whole pack file (header, tensors and trailer).
        let whole_digest: [u8; 32] = Sha256::digest(bytes).into();
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&whole_digest);

        let data_start = align_up(header_end, ALIGN).ok_or(WeightsError::InvalidLayout)?;
        if data_start > trailer_start {
            return Err(WeightsError::Truncated);
        }
        let mut max_end = 0usize;
        let mut ranges: Vec<(usize, usize, &TensorSpec)> = Vec::with_capacity(header.tensors.len());
        for spec in &header.tensors {
            let len = spec
                .byte_len()
                .ok_or_else(|| WeightsError::InvalidTensor(spec.id.clone()))?;
            let offset = usize::try_from(spec.offset)
                .map_err(|_| WeightsError::InvalidTensor(spec.id.clone()))?;
            if offset % ALIGN != 0 {
                return Err(WeightsError::InvalidTensor(spec.id.clone()));
            }
            let end = offset
                .checked_add(len)
                .ok_or_else(|| WeightsError::InvalidTensor(spec.id.clone()))?;
            ranges.push((offset, end, spec));
            max_end = max_end.max(end);
        }
        ranges.sort_unstable_by_key(|(start, end, _)| (*start, *end));
        for pair in ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(WeightsError::InvalidLayout);
            }
        }
        let region_len = align_up(max_end, ALIGN).ok_or(WeightsError::InvalidLayout)?;
        let expected_total = data_start
            .checked_add(region_len)
            .and_then(|v| v.checked_add(32))
            .ok_or(WeightsError::TooLarge)?;
        if expected_total != bytes.len() {
            return Err(WeightsError::InvalidLayout);
        }
        // Deterministic zero padding before, between and after tensors, including the trailer
        // gap. Every byte not covered by a tensor range must be zero.
        let data = &bytes[data_start..trailer_start];
        let mut covered = 0usize;
        for &(start, end, _) in &ranges {
            let Some(gap) = data.get(covered..start) else {
                return Err(WeightsError::InvalidLayout);
            };
            if gap.iter().any(|&pad| pad != 0) {
                return Err(WeightsError::InvalidLayout);
            }
            covered = covered.max(end);
        }
        if data
            .get(covered..)
            .is_none_or(|tail| tail.iter().any(|&pad| pad != 0))
        {
            return Err(WeightsError::InvalidLayout);
        }
        let mut tensors = BTreeMap::new();
        for spec in &header.tensors {
            let offset = usize::try_from(spec.offset)
                .map_err(|_| WeightsError::InvalidTensor(spec.id.clone()))?;
            let len = spec.byte_len().ok_or(WeightsError::InvalidLayout)?;
            let slice = data
                .get(offset..offset + len)
                .ok_or(WeightsError::InvalidLayout)?;
            let mut values = Vec::with_capacity(len / 4);
            let (chunks, _) = slice.as_chunks::<4>();
            for chunk in chunks {
                let v = f32::from_le_bytes(*chunk);
                if !v.is_finite() {
                    return Err(WeightsError::NonFiniteTensor(spec.id.clone()));
                }
                values.push(v);
            }
            tensors.insert(
                spec.id.clone(),
                AlignedF32 {
                    values,
                    file_offset: spec.offset,
                },
            );
        }
        Ok(Self {
            header,
            tensors,
            bytes: bytes.len(),
            sha256,
        })
    }

    /// Header metadata.
    #[must_use]
    pub const fn header(&self) -> &PackHeader {
        &self.header
    }

    /// Pack kind.
    #[must_use]
    pub const fn kind(&self) -> PackKind {
        self.header.kind
    }

    /// Total file bytes.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Verified SHA-256 bytes.
    #[must_use]
    pub const fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    /// SHA-256 lowercase hex.
    #[must_use]
    pub fn sha256_hex(&self) -> String {
        hex_bytes(&self.sha256)
    }

    /// Tensor payload by id.
    #[must_use]
    pub fn tensor(&self, id: &str) -> Option<&AlignedF32> {
        self.tensors.get(id)
    }

    /// Required tensor payload or error.
    ///
    /// # Errors
    /// [`WeightsError::MissingTensor`] when absent.
    pub fn require_tensor(&self, id: &str) -> Result<&AlignedF32, WeightsError> {
        self.tensor(id)
            .ok_or_else(|| WeightsError::MissingTensor(id.to_owned()))
    }

    /// Tensor ids in sorted order.
    #[must_use]
    pub fn tensor_ids(&self) -> Vec<&str> {
        self.tensors.keys().map(String::as_str).collect()
    }

    /// Metadata-only summary (never includes tensor values).
    #[must_use]
    pub fn summary(&self) -> PackSummary {
        PackSummary {
            header: self.header.clone(),
            bytes: self.bytes,
            tensor_count: self.tensors.len(),
            sha256: self.sha256_hex(),
        }
    }
}

/// Encode a pack deterministically. `header` must be a JSON object containing all header fields
/// except `tensors`; this function adds the tensor table (sorted by id) and offsets, pads each
/// tensor to 64 bytes, and appends the trailing SHA-256. Tensor IDs must be unique and non-empty.
///
/// # Errors
/// Invalid header/tensor shapes or values, or an oversized output.
pub fn encode_pack(
    kind: PackKind,
    header: &Value,
    tensors: &[(String, Vec<u32>, Vec<f32>)],
) -> Result<Vec<u8>, WeightsError> {
    encode_pack_version(WEIGHTS_FORMAT_VERSION, kind, header, tensors)
}

/// Encode a `gorca.weights.v2` pack deterministically (learned attention/enrichment, and
/// `similarity.v4` calibration). The layout is identical to [`encode_pack`] with binary format
/// version 2; callers supply the v2 header fields and tensors.
///
/// # Errors
/// Invalid header/tensor shapes or values, or an oversized output.
pub fn encode_pack_v2(
    kind: PackKind,
    header: &Value,
    tensors: &[(String, Vec<u32>, Vec<f32>)],
) -> Result<Vec<u8>, WeightsError> {
    encode_pack_version(WEIGHTS_FORMAT_VERSION_V2, kind, header, tensors)
}

fn encode_pack_version(
    format_version: u16,
    kind: PackKind,
    header: &Value,
    tensors: &[(String, Vec<u32>, Vec<f32>)],
) -> Result<Vec<u8>, WeightsError> {
    let mut obj = header
        .as_object()
        .cloned()
        .ok_or(WeightsError::InvalidEncode)?;
    let mut sorted: Vec<&(String, Vec<u32>, Vec<f32>)> = tensors.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut offsets = Vec::with_capacity(sorted.len());
    let mut cursor = 0usize;
    for (id, dims, values) in &sorted {
        let numel = dims.iter().try_fold(1usize, |acc, &d| {
            if d == 0 {
                return None;
            }
            acc.checked_mul(usize::try_from(d).ok()?)
        });
        if id.is_empty() || numel != Some(values.len()) {
            return Err(WeightsError::InvalidTensor(id.clone()));
        }
        if values.iter().any(|v| !v.is_finite()) {
            return Err(WeightsError::NonFiniteTensor(id.clone()));
        }
        offsets.push((id.clone(), dims.clone(), cursor as u64));
        let bytes = values.len().checked_mul(4).ok_or(WeightsError::TooLarge)?;
        cursor = align_up(cursor + bytes, ALIGN).ok_or(WeightsError::TooLarge)?;
    }
    let tensor_specs: Vec<Value> = offsets
        .iter()
        .map(|(id, dims, offset)| {
            let mut t = Map::new();
            t.insert("id".to_owned(), Value::String(id.clone()));
            t.insert(
                "dims".to_owned(),
                Value::Array(dims.iter().map(|&d| Value::from(d)).collect()),
            );
            t.insert("offset".to_owned(), Value::from(*offset));
            Value::Object(t)
        })
        .collect();
    obj.insert("tensors".to_owned(), Value::Array(tensor_specs));
    // The binary kind and header kind must agree.
    obj.insert("kind".to_owned(), Value::String(kind.name().to_owned()));
    let header_bytes =
        serde_json::to_vec(&Value::Object(obj)).map_err(|_| WeightsError::InvalidEncode)?;
    if header_bytes.len() > MAX_HEADER_BYTES {
        return Err(WeightsError::TooLarge);
    }
    let prefix_len = 12usize;
    let data_start =
        align_up(prefix_len + header_bytes.len(), ALIGN).ok_or(WeightsError::TooLarge)?;
    let total = data_start
        .checked_add(cursor)
        .and_then(|v| v.checked_add(32))
        .ok_or(WeightsError::TooLarge)?;
    let cap = if kind == PackKind::Own {
        MAX_OWN_PACK_BYTES
    } else {
        MAX_PACK_BYTES
    };
    if total > cap {
        return Err(WeightsError::TooLarge);
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(WEIGHTS_MAGIC);
    out.extend_from_slice(&format_version.to_le_bytes());
    out.push(kind.wire());
    out.push(0);
    let header_len =
        u32::try_from(header_bytes.len()).map_err(|_| WeightsError::InvalidHeaderLength)?;
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&header_bytes);
    out.resize(data_start, 0);
    let mut data = vec![0u8; cursor];
    for ((_, _, values), (_, _dims, offset)) in sorted.iter().zip(offsets.iter()) {
        let start = usize::try_from(*offset).map_err(|_| WeightsError::InvalidEncode)?;
        let mut at = start;
        for &v in values {
            data[at..at + 4].copy_from_slice(&v.to_le_bytes());
            at += 4;
        }
    }
    out.extend_from_slice(&data);
    let mut hasher = Sha256::new();
    hasher.update(&out);
    let digest: [u8; 32] = hasher.finalize().into();
    out.extend_from_slice(&digest);
    Ok(out)
}

/// Verify pack bytes and return metadata only (the `gorca weights verify` path).
///
/// # Errors
/// Same as [`WeightPack::parse`].
pub fn verify_weights_bytes(bytes: &[u8]) -> Result<PackSummary, WeightsError> {
    WeightPack::parse(bytes).map(|pack| pack.summary())
}

fn align_up(value: usize, align: usize) -> Option<usize> {
    if align == 0 {
        return None;
    }
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn require_string(obj: &Map<String, Value>, key: &str) -> Result<String, WeightsError> {
    let v = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or(WeightsError::InvalidHeader("missing string field"))?;
    if v.is_empty() {
        return Err(WeightsError::InvalidHeader("empty string field"));
    }
    Ok(v.to_owned())
}

fn validate_header(
    value: &Value,
    wire_kind: PackKind,
    format_version: u16,
) -> Result<PackHeader, WeightsError> {
    let obj = value
        .as_object()
        .ok_or(WeightsError::InvalidHeader("header is not an object"))?;
    for field in FORMAT_FIELDS {
        if !obj.contains_key(*field) {
            return Err(WeightsError::InvalidHeader("missing header field"));
        }
    }
    for key in obj.keys() {
        if !FORMAT_FIELDS.contains(&key.as_str()) && key != "training" {
            return Err(WeightsError::InvalidHeader("unknown header field"));
        }
    }
    if let Some(training) = obj.get("training")
        && !training.is_object()
    {
        return Err(WeightsError::InvalidHeader(
            "training metadata is not an object",
        ));
    }
    let format = require_string(obj, "format")?;
    let (expected_format, expected_operator, expected_similarity) = match format_version {
        WEIGHTS_FORMAT_VERSION => (
            WEIGHTS_VERSION,
            WEIGHTS_OPERATOR_VERSION,
            WEIGHTS_SIMILARITY_VERSION,
        ),
        WEIGHTS_FORMAT_VERSION_V2 => (
            WEIGHTS_VERSION_V2,
            WEIGHTS_OPERATOR_VERSION_V2,
            WEIGHTS_SIMILARITY_VERSION_V2,
        ),
        _ => return Err(WeightsError::UnsupportedVersion(format_version)),
    };
    if format != expected_format {
        return Err(WeightsError::InvalidHeader("unsupported format string"));
    }
    let kind_name = require_string(obj, "kind")?;
    let kind = PackKind::from_name(&kind_name).ok_or(WeightsError::InvalidKind)?;
    if kind != wire_kind {
        return Err(WeightsError::InvalidKind);
    }
    let operator_version = require_string(obj, "operator_version")?;
    if operator_version != expected_operator {
        return Err(WeightsError::UnsupportedOperator(operator_version));
    }
    let pack_id = require_string(obj, "pack_id")?;
    let pack_version = require_string(obj, "pack_version")?;
    let feature_schema = require_string(obj, "feature_schema")?;
    let corpus_id = require_string(obj, "corpus_id")?;
    let corpus_sha256 = require_string(obj, "corpus_sha256")?;
    if corpus_sha256.len() != 64
        || !corpus_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(WeightsError::InvalidHeader("invalid corpus sha256"));
    }
    let seed = obj
        .get("seed")
        .and_then(Value::as_u64)
        .ok_or(WeightsError::InvalidHeader("invalid seed"))?;
    let script = require_string(obj, "script")?;
    let git_id = require_string(obj, "git_id")?;
    let licence = require_string(obj, "licence")?;
    let provenance_note = require_string(obj, "provenance_note")?;
    if !matches!(licence.as_str(), "GPL-3.0-or-later" | "GPL-3.0-only") {
        return Err(WeightsError::InvalidHeader(
            "pack licence is not GPL-3.0-or-later",
        ));
    }
    let encoders = parse_string_map(obj.get("encoders"))?;
    let contracts = parse_string_map(obj.get("contracts"))?;
    for (key, expected) in [
        ("fusion", "fusion.v1"),
        ("enrich", "enrich.v1"),
        ("related", "related.v2"),
        ("similarity", expected_similarity),
    ] {
        if contracts.get(key).map(String::as_str) != Some(expected) {
            return Err(WeightsError::InvalidHeader("incompatible contract version"));
        }
    }
    let (similarity_version, similarity) =
        parse_similarity(obj.get("similarity"), expected_similarity)?;
    let tensors = parse_tensors(obj.get("tensors"))?;
    Ok(PackHeader {
        format_version,
        kind,
        pack_id,
        pack_version,
        operator_version,
        feature_schema,
        encoders,
        contracts,
        corpus_id,
        corpus_sha256,
        seed,
        script,
        git_id,
        licence,
        provenance_note,
        similarity_version,
        similarity,
        tensors,
    })
}

fn parse_string_map(value: Option<&Value>) -> Result<BTreeMap<String, String>, WeightsError> {
    let obj = value
        .and_then(Value::as_object)
        .ok_or(WeightsError::InvalidHeader("missing string map"))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let s = v
            .as_str()
            .ok_or(WeightsError::InvalidHeader("non-string map value"))?;
        if k.is_empty() || s.is_empty() {
            return Err(WeightsError::InvalidHeader("empty map entry"));
        }
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn parse_similarity(
    value: Option<&Value>,
    expected_version: &str,
) -> Result<(String, Vec<SimilarityRow>), WeightsError> {
    let obj = value
        .and_then(Value::as_object)
        .ok_or(WeightsError::InvalidSimilarity)?;
    if obj.keys().any(|k| k != "version" && k != "entries") {
        return Err(WeightsError::InvalidSimilarity);
    }
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .ok_or(WeightsError::InvalidSimilarity)?;
    if version != expected_version {
        return Err(WeightsError::InvalidSimilarity);
    }
    let entries = obj
        .get("entries")
        .and_then(Value::as_array)
        .ok_or(WeightsError::InvalidSimilarity)?;
    if entries.is_empty() || entries.len() > 5 {
        return Err(WeightsError::InvalidSimilarity);
    }
    let mut rows = Vec::with_capacity(entries.len());
    let mut seen = BTreeSet::new();
    for entry in entries {
        let e = entry.as_object().ok_or(WeightsError::InvalidSimilarity)?;
        if e.keys()
            .any(|k| k != "space" && k != "tau_q16" && k != "kmax")
        {
            return Err(WeightsError::InvalidSimilarity);
        }
        let space_name = e
            .get("space")
            .and_then(Value::as_str)
            .ok_or(WeightsError::InvalidSimilarity)?;
        let space =
            SimilarityRow::parse_space(space_name).ok_or(WeightsError::InvalidSimilarity)?;
        if !seen.insert(space_name.to_owned()) {
            return Err(WeightsError::InvalidSimilarity);
        }
        let tau = e
            .get("tau_q16")
            .and_then(Value::as_u64)
            .ok_or(WeightsError::InvalidSimilarity)?;
        let kmax = e
            .get("kmax")
            .and_then(Value::as_u64)
            .ok_or(WeightsError::InvalidSimilarity)?;
        if tau > u16::MAX.into() || kmax == 0 || kmax > u64::from(MAX_KMAX) {
            return Err(WeightsError::InvalidSimilarity);
        }
        rows.push(SimilarityRow {
            space,
            tau_q16: u16::try_from(tau).map_err(|_| WeightsError::InvalidSimilarity)?,
            kmax: u16::try_from(kmax).map_err(|_| WeightsError::InvalidSimilarity)?,
        });
    }
    if !rows.iter().any(|r| r.space == SpaceId::Fusion) {
        return Err(WeightsError::InvalidSimilarity);
    }
    rows.sort_by_key(|r| match r.space {
        SpaceId::View(v) => (0u8, v.index()),
        SpaceId::Fusion => (1u8, 0usize),
    });
    Ok((version.to_owned(), rows))
}

fn parse_tensors(value: Option<&Value>) -> Result<Vec<TensorSpec>, WeightsError> {
    let array = value
        .and_then(Value::as_array)
        .ok_or(WeightsError::InvalidHeader("missing tensors"))?;
    if array.is_empty() || array.len() > MAX_TENSORS {
        return Err(WeightsError::InvalidHeader("invalid tensor count"));
    }
    let mut specs = Vec::with_capacity(array.len());
    let mut seen = BTreeSet::new();
    for entry in array {
        let e = entry
            .as_object()
            .ok_or(WeightsError::InvalidHeader("tensor is not an object"))?;
        if e.keys().any(|k| k != "id" && k != "dims" && k != "offset") {
            return Err(WeightsError::InvalidHeader("unknown tensor field"));
        }
        let id = e
            .get("id")
            .and_then(Value::as_str)
            .ok_or(WeightsError::InvalidHeader("tensor id"))?;
        if id.is_empty() || !seen.insert(id.to_owned()) {
            return Err(WeightsError::InvalidTensor(id.to_owned()));
        }
        let dims_value = e
            .get("dims")
            .and_then(Value::as_array)
            .ok_or_else(|| WeightsError::InvalidTensor(id.to_owned()))?;
        let mut dims = Vec::with_capacity(dims_value.len());
        for d in dims_value {
            let raw = d
                .as_u64()
                .ok_or_else(|| WeightsError::InvalidTensor(id.to_owned()))?;
            let dim = u32::try_from(raw).map_err(|_| WeightsError::InvalidTensor(id.to_owned()))?;
            if dim == 0 || dim > MAX_TENSOR_DIM {
                return Err(WeightsError::InvalidTensor(id.to_owned()));
            }
            dims.push(dim);
        }
        if dims.is_empty() || dims.len() > MAX_TENSOR_DIMS {
            return Err(WeightsError::InvalidTensor(id.to_owned()));
        }
        let offset = e
            .get("offset")
            .and_then(Value::as_u64)
            .ok_or_else(|| WeightsError::InvalidTensor(id.to_owned()))?;
        if offset % ALIGN as u64 != 0 {
            return Err(WeightsError::InvalidTensor(id.to_owned()));
        }
        let spec = TensorSpec {
            id: id.to_owned(),
            dims,
            offset,
        };
        if spec.byte_len().is_none() {
            return Err(WeightsError::InvalidTensor(spec.id));
        }
        specs.push(spec);
    }
    Ok(specs)
}
