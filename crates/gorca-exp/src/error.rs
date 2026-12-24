// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed fail-closed errors of the experience heuristics and checkpoint codec.

use gorca_layer::LayerError;

/// Errors of the pure experience layer. Corrupt/newer checkpoints always fail closed.
#[derive(Debug, thiserror::Error)]
pub enum ExpError {
    /// A layer contract validation failed.
    #[error(transparent)]
    Layer(#[from] LayerError),
    /// The checkpoint ended before a required section.
    #[error("checkpoint truncated")]
    Truncated,
    /// The file did not start with `GEXP`.
    #[error("checkpoint magic mismatch")]
    BadMagic,
    /// The checkpoint format version is unknown or newer.
    #[error("checkpoint format {0} unsupported")]
    UnsupportedVersion(u16),
    /// The trailing SHA-256 did not match the content.
    #[error("checkpoint checksum mismatch")]
    ChecksumMismatch,
    /// The file or a declared section exceeds a hard bound.
    #[error("checkpoint too large: {0} bytes")]
    TooLarge(usize),
    /// A declared table count exceeds its hard bound.
    #[error("checkpoint section {section} exceeds bound {max}")]
    SectionOverflow {
        /// Section name.
        section: &'static str,
        /// Declared count.
        count: u64,
        /// Hard bound.
        max: u64,
    },
    /// A section did not end where the length promised.
    #[error("checkpoint trailing bytes")]
    TrailingBytes,
    /// The heuristic store cannot be serialized within its bounds.
    #[error("heuristic store exceeds its byte bound")]
    StoreTooLarge,
    /// The recurrent model configuration/state is invalid (fail closed).
    #[error("model invalid: {0}")]
    ModelInvalid(&'static str),
    /// The experience-map codebook/counts or section are invalid (fail closed).
    #[error("experience map invalid: {0}")]
    MapInvalid(&'static str),
    /// A model weight, moment, gradient or validation value was not finite.
    #[error("model value is not finite")]
    NonFinite,
    /// A staged checkpoint was cancelled or superseded before publication (timeout/reset).
    #[error("checkpoint publication cancelled")]
    PublishCancelled,
    /// Filesystem I/O failed (bounded path only; never includes content).
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
