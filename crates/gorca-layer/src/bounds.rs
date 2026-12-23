// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit bounds and budgets for the layer contracts (ADR-0039 §3.4, §4.4, §5.2).
//!
//! Every limit is a declared resource budget or a hard fail-closed cap, never a hidden
//! correctness limit. Callers validate untrusted input against these constants before any
//! allocation or key derivation.

/// Envelope schema version (`gorca.layer.v1` contracts).
pub const ENVELOPE_SCHEMA_VERSION: u16 = 1;
/// Experience event schema version (`gorca.exp.v1`).
pub const EXP_EVENT_SCHEMA_VERSION: u16 = 1;
/// Schema 12 adds the `[experimental]` experience/weights keys (ADR-0039 §7).
pub const CONFIG_SCHEMA_V12: u32 = 12;

/// Maximum length of a layer id such as `"experience.heuristics"`.
pub const MAX_LAYER_ID_LEN: usize = 64;
/// Maximum layer descriptors in one DAG / registry.
pub const MAX_LAYERS: usize = 64;
/// Maximum contract version entries in one descriptor.
pub const MAX_CONTRACTS_PER_LAYER: usize = 16;
/// Maximum table version entries in a checkpoint header.
pub const MAX_TABLE_VERSIONS: usize = 16;

/// Maximum UTF-8 bytes of a text fact payload (mirrors `MAX_PAGE_STRING`).
pub const MAX_FACT_TEXT_BYTES: usize = 1024;
/// Maximum UTF-8 bytes of an augmentation annotation text.
pub const MAX_ANNOTATION_BYTES: usize = 1024;
/// Default TTL of an Inferred or Annotation fact (5 minutes, ADR-0024 §2.4).
pub const DEFAULT_INFERRED_TTL_MS: u32 = 300_000;
/// Default TTL of an augmentation fact (5 minutes).
pub const DEFAULT_AUGMENTATION_TTL_MS: u32 = 300_000;
/// Hard ceiling accepted for an envelope TTL.
pub const MAX_FACT_TTL_MS: u32 = 3_600_000;

/// Maximum deadline of a cross-layer request (10 s).
pub const MAX_DEADLINE_MS: u32 = 10_000;
/// Maximum budgeted model predict call (10 ms; target p99 is 100 µs).
pub const MAX_PREDICT_US: u32 = 10_000;
/// Maximum depth of a bounded layer queue.
pub const MAX_QUEUE_DEPTH: u16 = 64;
/// Maximum accounted byte budget of one layer worker (256 MiB).
pub const MAX_LAYER_BYTES: u64 = 256 * 1024 * 1024;
/// Minimum stride between cooperative cancellation checks.
pub const MIN_CANCEL_STRIDE: u16 = 64;
/// Maximum stride between cooperative cancellation checks.
pub const MAX_CANCEL_STRIDE: u16 = 256;
/// Minimum restart backoff accepted in a fault policy (10 ms).
pub const MIN_RESTART_BACKOFF_MS: u32 = 10;
/// Maximum restart backoff accepted in a fault policy (60 s).
pub const MAX_RESTART_BACKOFF_MS: u32 = 60_000;
/// Maximum supervisor restarts before a layer stays failed.
pub const MAX_RESTARTS: u8 = 10;

/// Experience heuristic context table bound (ADR-0039 §4.2).
pub const MAX_HEURISTIC_CONTEXTS: u16 = 4096;
/// Estimated size bound of one scope's heuristic aggregates (256 KiB).
pub const MAX_HEURISTIC_BYTES: u32 = 256 * 1024;
/// Command code space bound in experience aggregates.
pub const MAX_EXP_COMMANDS: u16 = 256;
/// Chooser rank bucket `8+` (ranks 0..=7 individual, 8 = 8 or more).
pub const MAX_CHOOSER_RANK: u8 = 8;
/// Maximum depth class in an experience node feature.
pub const MAX_DEPTH_CLASS: u8 = 31;
/// Maximum coarse item-class code in an experience event.
pub const MAX_ITEM_CLASS: u8 = 15;
/// Allowed view-mask bits in an experience node feature (5 views).
pub const MAX_EXP_VIEW_MASK: u8 = 0x1f;

/// Checkpoint magic `GEXP` (ADR-0039 §4.4).
pub const CHECKPOINT_MAGIC: [u8; 4] = *b"GEXP";
/// Hard cap of one experience checkpoint file (4 MiB).
pub const MAX_CHECKPOINT_BYTES: u64 = 4 * 1024 * 1024;
/// Hard cap of all per-user experience checkpoint files (16 MiB).
pub const MAX_TOTAL_CHECKPOINT_BYTES: u64 = 16 * 1024 * 1024;
/// RAM-only replay buffer bound for model training (4 MiB, never persisted).
pub const MAX_REPLAY_BYTES: u64 = 4 * 1024 * 1024;
/// Allowed GRU hidden sizes (ADR-0039 §4.3).
pub const ALLOWED_GRU_HIDDEN: [u16; 2] = [32, 64];
/// Maximum default context feature dimension for the GRU input projection.
pub const MAX_MODEL_INPUT_DIM: u16 = 128;
/// Maximum parameter count accepted in a model checkpoint.
pub const MAX_MODEL_PARAMS: u32 = 1_000_000;

/// Maximum braille cells in one output intent.
pub const MAX_BRAILLE_CELLS: u16 = 256;
/// Maximum utterances in one PresIr output intent.
pub const MAX_OUTPUT_UTTERANCES: u16 = 64;
/// Maximum output queue depth before backpressure (output lane).
pub const MAX_OUTPUT_QUEUE_DEPTH: u16 = 64;

/// Maximum fact group code is a `u16`; evidence groups have bit 15 set.
pub const EVIDENCE_BIT: u16 = 0x8000;
