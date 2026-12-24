// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca weights verify` and bounded pack loading (ADR-0039 §6.2).
//!
//! Verification reads a pack into memory under the hard 64 MiB cap, validates the magic,
//! version, header, tensor layout/finiteness, trailing checksum and licence/provenance contract,
//! and prints metadata only (`gorca weights verify`). Tensor values are never printed, logged
//! or copied into user-facing text.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use gorca_content::{MAX_PACK_BYTES, PackHeader, PackKind, PackSummary, WeightPack, WeightsError};
use serde_json::{Value, json};

use crate::cli::WeightsCmd;

/// Default user-installed pack filename under `$XDG_DATA_HOME/gorca/weights/`.
pub const DEFAULT_WEIGHTS_FILE: &str = "gorca-weights-v1.gwgt";

/// Typed failures of the bounded pack-file read (never conflated with codec errors).
#[derive(Debug, thiserror::Error)]
pub enum WeightsFileError {
    /// No pack path was configured and no default user directory exists.
    #[error("no weights pack path configured")]
    NoPath,
    /// The file could not be opened or read.
    #[error("cannot read weights pack `{path}`: {source}")]
    Io {
        /// Path as given (never file content).
        path: String,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The file exceeds the hard 64 MiB cap; reading stopped before allocating beyond it.
    #[error("weights pack exceeds {0} bytes")]
    TooLarge(usize),
}

/// Read one pack file with the hard 64 MiB bound, rejecting oversize files before allocating
/// their full size.
///
/// # Errors
/// [`WeightsFileError`] for missing/unreadable/oversized files.
pub fn read_pack_file(path: &Path) -> Result<Vec<u8>, WeightsFileError> {
    let file = std::fs::File::open(path).map_err(|source| WeightsFileError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let limit = u64::try_from(MAX_PACK_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|source| WeightsFileError::Io {
            path: path.display().to_string(),
            source,
        })?;
    if bytes.len() > MAX_PACK_BYTES {
        return Err(WeightsFileError::TooLarge(MAX_PACK_BYTES));
    }
    Ok(bytes)
}

fn format_text(summary: &PackSummary) -> String {
    let h: &PackHeader = &summary.header;
    let mut out = String::new();
    let _ = writeln!(out, "weights_verified = 1");
    let _ = writeln!(out, "format = {}", h.format_name());
    let _ = writeln!(out, "kind = {}", h.kind.name());
    let _ = writeln!(out, "pack_id = {}", h.pack_id);
    let _ = writeln!(out, "pack_version = {}", h.pack_version);
    let _ = writeln!(out, "operator_version = {}", h.operator_version);
    let _ = writeln!(out, "feature_schema = {}", h.feature_schema);
    for (view, encoder) in &h.encoders {
        let _ = writeln!(out, "encoder.{view} = {encoder}");
    }
    for (contract, version) in &h.contracts {
        let _ = writeln!(out, "contract.{contract} = {version}");
    }
    let _ = writeln!(out, "corpus_id = {}", h.corpus_id);
    let _ = writeln!(out, "corpus_sha256 = {}", h.corpus_sha256);
    let _ = writeln!(out, "seed = {}", h.seed);
    let _ = writeln!(out, "script = {}", h.script);
    let _ = writeln!(out, "git_id = {}", h.git_id);
    let _ = writeln!(out, "licence = {}", h.licence);
    let _ = writeln!(out, "provenance_note = {}", h.provenance_note);
    let _ = writeln!(out, "bytes = {}", summary.bytes);
    let _ = writeln!(out, "sha256 = {}", summary.sha256);
    let _ = writeln!(out, "tensors = {}", summary.tensor_count);
    let _ = writeln!(out, "similarity_version = {}", h.similarity_version);
    for row in &h.similarity {
        let _ = writeln!(
            out,
            "similarity.{}.tau_q16 = {}",
            row.space.name(),
            row.tau_q16
        );
        let _ = writeln!(out, "similarity.{}.kmax = {}", row.space.name(), row.kmax);
    }
    for tensor in &h.tensors {
        let dims = tensor
            .dims
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("x");
        let _ = writeln!(out, "tensor.{}.dims = {dims}", tensor.id);
        let _ = writeln!(out, "tensor.{}.offset = {}", tensor.id, tensor.offset);
    }
    out
}

fn format_json(summary: &PackSummary) -> String {
    let h = &summary.header;
    let tensors: Vec<Value> = h
        .tensors
        .iter()
        .map(|tensor| {
            json!({
                "id": tensor.id,
                "dims": tensor.dims,
                "offset": tensor.offset,
            })
        })
        .collect();
    let similarity: Vec<Value> = h
        .similarity
        .iter()
        .map(|row| {
            json!({
                "space": row.space.name(),
                "tau_q16": row.tau_q16,
                "kmax": row.kmax,
            })
        })
        .collect();
    let value = json!({
        "format": h.format_name(),
        "kind": h.kind.name(),
        "pack_id": h.pack_id,
        "pack_version": h.pack_version,
        "operator_version": h.operator_version,
        "feature_schema": h.feature_schema,
        "encoders": h.encoders,
        "contracts": h.contracts,
        "corpus_id": h.corpus_id,
        "corpus_sha256": h.corpus_sha256,
        "seed": h.seed,
        "script": h.script,
        "git_id": h.git_id,
        "licence": h.licence,
        "provenance_note": h.provenance_note,
        "bytes": summary.bytes,
        "sha256": summary.sha256,
        "tensors": tensors,
        "similarity_version": h.similarity_version,
        "similarity": similarity,
    });
    let mut out = value.to_string();
    out.push('\n');
    out
}

/// Execute `gorca weights verify [PATH] [--json]`. Metadata only; returns the printed text and
/// whether verification succeeded.
#[must_use]
pub fn run_weights_cmd(cmd: &WeightsCmd, default_path: Option<&Path>) -> (String, bool) {
    let WeightsCmd::Verify { path, json } = cmd;
    let resolved = path.as_deref().or(default_path);
    let Some(resolved) = resolved else {
        return ("error: no weights pack path configured\n".to_owned(), false);
    };
    let bytes = match read_pack_file(resolved) {
        Ok(bytes) => bytes,
        Err(err) => return (format!("error: {err}\n"), false),
    };
    match WeightPack::parse(&bytes) {
        Ok(pack) => {
            let summary = pack.summary();
            let text = if *json {
                format_json(&summary)
            } else {
                format_text(&summary)
            };
            (text, true)
        }
        Err(err) => (format!("error: {err}\n"), false),
    }
}

/// Verify one already-read pack for tests/other callers, returning a metadata-only summary.
///
/// # Errors
/// [`WeightsError`] from the codec/verifier.
pub fn verify_pack_bytes(bytes: &[u8]) -> Result<PackSummary, WeightsError> {
    WeightPack::parse(bytes).map(|pack| pack.summary())
}

/// Pack kind label for logs (no payload).
#[must_use]
pub const fn kind_name(kind: PackKind) -> &'static str {
    kind.name()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACK: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gorca-testkit/fixtures/gorca_weights_v1.gwgt"
    );
    const PACK_V2: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gorca-testkit/fixtures/gorca_weights_v2.gwgt"
    );

    #[test]
    fn verify_prints_metadata_only() {
        let cmd = WeightsCmd::Verify {
            path: Some(PACK.into()),
            json: false,
        };
        let (text, ok) = run_weights_cmd(&cmd, None);
        assert!(ok, "{text}");
        assert!(text.contains("weights_verified = 1"));
        assert!(text.contains("format = gorca.weights.v1"));
        assert!(text.contains("pack_id = gorca-own-weights-v1"));
        assert!(text.contains("pack_version = 1.0.0"));
        assert!(text.contains("operator_version = learned.v1"));
        assert!(text.contains("kind = own"));
        assert!(text.contains("bytes = 944864"));
        assert!(
            text.contains(
                "sha256 = d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a"
            )
        );
        assert!(text.contains("tensor.projection.W.text.dims = 512x256"));
        assert!(text.contains("similarity.fusion.tau_q16 = 45875"));
        assert!(!text.contains("values"));
        assert!(!text.contains("tensor values"));
    }

    #[test]
    fn verify_json_and_default_path_are_metadata_only() {
        let cmd = WeightsCmd::Verify {
            path: None,
            json: true,
        };
        let (text, ok) = run_weights_cmd(&cmd, Some(Path::new(PACK)));
        assert!(ok, "{text}");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["format"], "gorca.weights.v1");
        assert_eq!(value["pack_id"], "gorca-own-weights-v1");
        assert_eq!(value["similarity_version"], "similarity.v3");
        assert_eq!(value["licence"], "GPL-3.0-or-later");
        let tensors = value["tensors"].as_array().expect("tensors");
        assert_eq!(tensors.len(), 19);
        assert!(tensors.iter().all(|t| t.get("values").is_none()));
        assert_eq!(
            verify_pack_bytes(&std::fs::read(PACK).expect("fixture"))
                .expect("verified")
                .header
                .pack_id,
            "gorca-own-weights-v1"
        );
        assert_eq!(kind_name(PackKind::Own), "own");
    }

    #[test]
    fn verify_v2_prints_the_actual_pack_format_in_text_and_json() {
        let cmd = WeightsCmd::Verify {
            path: Some(PACK_V2.into()),
            json: false,
        };
        let (text, ok) = run_weights_cmd(&cmd, None);
        assert!(ok, "{text}");
        assert!(text.contains("format = gorca.weights.v2"));
        assert!(!text.contains("format = gorca.weights.v1"));
        assert!(text.contains("operator_version = learned.v2"));
        assert!(text.contains("similarity_version = similarity.v4"));
        assert!(text.contains("tensors = 27"));
        assert!(!text.contains("values"));

        let cmd = WeightsCmd::Verify {
            path: Some(PACK_V2.into()),
            json: true,
        };
        let (text, ok) = run_weights_cmd(&cmd, None);
        assert!(ok, "{text}");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["format"], "gorca.weights.v2");
        assert_eq!(value["operator_version"], "learned.v2");
        assert_eq!(value["similarity_version"], "similarity.v4");
        let tensors = value["tensors"].as_array().expect("tensors");
        assert_eq!(tensors.len(), 27);
        assert!(tensors.iter().all(|t| t.get("values").is_none()));
    }

    #[test]
    fn verify_fails_closed_on_missing_invalid_and_no_path() {
        let missing = WeightsCmd::Verify {
            path: Some("/definitely/missing/gorca-weights.gwgt".into()),
            json: false,
        };
        let (text, ok) = run_weights_cmd(&missing, None);
        assert!(!ok);
        assert!(text.contains("error:"));
        assert!(!text.contains("weights_verified"));
        let no_path = WeightsCmd::Verify {
            path: None,
            json: false,
        };
        let (text, ok) = run_weights_cmd(&no_path, None);
        assert!(!ok);
        assert!(text.contains("no weights pack path configured"));
        let bytes = std::fs::read(PACK).expect("fixture");
        assert!(verify_pack_bytes(&bytes[..bytes.len() / 2]).is_err());
    }
}
