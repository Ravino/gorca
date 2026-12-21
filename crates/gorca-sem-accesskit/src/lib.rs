// SPDX-License-Identifier: GPL-3.0-or-later
//! The AccessKit-tree second source: contract v1, validation/diff, identity interning and the
//! semantic normaliser (ADR-0014, M19 slice 0.5a).
//!
//! Pure and tokio-free: no I/O, no transport, no `serde`, no `accesskit*` dependency. Only
//! `gorca-connector-accesskit` (0.5b) may depend on this crate (`xtask deps` rule 14); the core
//! never imports it (`FS-1`, `I-2`). The crate produces [`SrcRecord`](gorca_model::sem::SrcRecord)
//! and model snapshots; effective semantics are still written only by `FUSE` in the app actor.
//!
//! Modules:
//! * [`contract`]: versioned v1 types (`TreeId`, `NodeId`, `TreeUpdate`, `NodeUpdate`, limits).
//! * [`state`]: `TreeState`, validation V-1..V-12, diff/event derivation, `LocalId` interning.
//! * [`identity`]: the `(TreeId, NodeId)` interner (`LocalId(0)` reserved for the app root).
//! * [`text`]: run flattening, scalar diff and cursor anchoring (N-3).
//! * [`roles`], [`map`]: role/state/property/`SrcRecord` mapping and snapshot building.
//! * [`profile`]: the `accesskit` source-profile tables.
//! * [`session`]: the V-10 invalid streak / resync state machine.
//!
//! All `Debug` implementations redact text-bearing fields to counts so connector logs never
//! carry labels, values, descriptions, text or accessible ids (PR-3, X-1).

pub mod contract;
pub mod identity;
pub mod map;
pub mod profile;
pub mod roles;
pub mod session;
pub mod state;
pub mod text;

pub use contract::{
    AccessKitCaps, CONTRACT_VERSION, Current, Expanded, InvalidKind, KNOWN_ACTIONS,
    KNOWN_STATE_MASK, Limits, LivePoliteness, LiveProps, LiveRelevant, NameFromKind, NodeId,
    NodeProps, NodeUpdate, Orientation, PRIVATE_WINDOW_DETECTION, PopupKind, RESERVED_TREE_ID,
    RectF, STATE_ACTIVE, STATE_BUSY, STATE_COLLAPSED, STATE_DISABLED, STATE_EXPANDED,
    STATE_FOCUSABLE, STATE_FOCUSED, STATE_HAS_POPUP, STATE_HIDDEN, STATE_INVALID,
    STATE_MANAGES_DESCENDANTS, STATE_MIXED, STATE_MODAL, STATE_MULTILINE, STATE_OFFSCREEN,
    STATE_READ_ONLY, STATE_REQUIRED, STATE_SELECTABLE, STATE_SELECTED, STATE_TOGGLED,
    STATE_TRANSIENT, STATE_VISITED, Sort, TextData, TextLine, Toggled, TreeId, TreeInfo,
    TreeUpdate, ValueData, WindowInfo,
};
pub use identity::{APP_ROOT_LOCAL, Interner};
pub use map::{
    ifaces_of, is_secret_view, mapped_check, mapped_expand, mapped_press, mapped_select,
    model_role, model_value, node_snapshot, normalise, state_set_of, web_engine_of_toolkit,
};
pub use profile::{INEXPRESSIBLE, PI, PROFILE_NAME, QUIRKS, profile_tables};
pub use roles::{MAPPED_ROLES, RoleInfo, RoleRow, UNMAPPED_ROLES, raw_role_hash, role_of};
pub use session::{MAX_CONSECUTIVE_INVALID, SessionDecision, SessionGuard};
pub use state::{
    Applied, ApplyStats, DerivedEvent, NodeChange, NodeChangeKind, NodeView, RemoveReason,
    RemovedNode, TreeRemoval, TreeState, UpdateError, check_frame_len, validate,
};
pub use text::{
    CursorAnchor, TextDiff, TextRun, clamp_offset, diff_text, flatten_text_runs, run_starts,
    scalar_count,
};
