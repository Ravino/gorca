// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-graph`: the pure read-only graph seams GV-1..GV-5 (ADR-0035 §2.10).
//!
//! No tokio, no transport, no semantic model and no vectors. The crate exposes stable paths
//! keyed with a persistent resolution key (GV-1), fixed `NodeFeatures` records (GV-2),
//! immutable CSR `GraphSnapshot`s built from a neutral [`NodeProvider`] (GV-3), and a
//! deterministic JSONL export (GV-5). Privacy redaction is applied before hashing.

#![allow(
    clippy::cast_possible_truncation,
    reason = "graph indices and lengths are bounded by GraphLimits and saturate explicitly"
)]

pub mod build;
pub mod export;
pub mod hash;
pub mod keys;
pub mod privacy;
pub mod stable;
pub mod types;

pub use build::{
    build_snapshot, build_snapshot_at, build_snapshot_at_with_ids, build_snapshot_with_ids,
};
pub use export::{to_jsonl, write_jsonl};
pub use hash::{Key, Keyed};
pub use keys::{GraphKeys, key_from_hex, key_to_hex, process_keys, random_key, set_process_keys};
pub use privacy::{SecretLines, is_x11_secret, node_redacted};
pub use types::{
    AppStableId, DEFAULT_MAX_NODES, EdgeKind, GEOMETRY_NODE_LIMIT, GraphLimits, GraphMeta,
    GraphScope, GraphSnapshot, NodeFeatures, NodeInfo, NodeProvider, Privacy,
    STABLE_PATH_MAX_DEPTH, StablePath, StableStep, SurfaceSig, TOOLKIT_BLINK, TOOLKIT_GECKO,
    TOOLKIT_GTK, TOOLKIT_OTHER, TOOLKIT_QT, TOOLKIT_SHELL, TOOLKIT_UNKNOWN, TOOLKIT_VTE,
    pack_flags, toolkit_code,
};

#[cfg(test)]
mod tests;
