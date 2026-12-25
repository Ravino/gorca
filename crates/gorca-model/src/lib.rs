// SPDX-License-Identifier: GPL-3.0-or-later
//! Connector-neutral object model.
//!
//! Responsibility (ADR-0001 section 4, section 11): `NodeKey`, `AppId`, `Role`, `StateSet`,
//! `NodeSnapshot`, `NodeEvent`, `TextDelta`, `Utterance`, `Segment`, `Epoch`, `TextUnit`.
//!
//! > "no tokio, no I/O."  (section 11)
//! > "The core never names AT-SPI, D-Bus, zbus, AccessKit, CDP or Wayland types."  (section 1)
//!
//! Allowed dependencies: `bitflags`, `smallvec` and the standard library only. This crate must
//! never depend, even transitively, on `tokio`, `atspi*`, `zbus*`, `accesskit*`, `wayland-*`,
//! `wasmtime*` or libei bindings (section 11, rules 1 and 4). `cargo xtask deps` enforces this.

pub mod activation;
pub mod doc;
pub mod event;
pub mod fact;
pub mod geometry;
pub mod ids;
pub mod input_policy;
pub mod list_extent;
pub mod node;
pub mod redact;
pub mod role;
pub mod sem;
pub mod speech;
pub mod synth;
#[cfg(feature = "testing")]
pub mod testing;
pub mod text;
pub mod vact;

pub use activation::{Activation, ActivationMechanism, ActivationOutcome, RecipeId};
pub use doc::{
    DocAction, DocDelta, DocHint, DocId, DocNodeId, DocRange, SelSpan, SelectionSpec, SrcNode,
    SrcNodeId, TextAnchor, TextEdit,
};
pub use event::{
    AppInfo, AppLifecycle, CaretOrigin, ConnectorKind, DocKind, IdentityEvidence, LazyText,
    NodeEvent, Politeness, RawEvent, RawMsg, SemTables, TextDelta, WebEngine, WindowKind,
};
pub use fact::{Fact, Subject};
pub use geometry::{Point, Rect};
pub use ids::{AppId, ConnectorId, Epoch, LocalId, NodeKey, ReqId, UttId};
pub use input_policy::{ItemFocus, NodePolicy, PassSet};
pub use list_extent::{ExtentOwner, NodeExtent};
pub use node::{
    AttrKey, AttrMap, ChildList, Freshness, FreshnessEvent, Ifaces, Lookup, NodeCaps, NodeSem,
    NodeSnapshot, NodeView, PropMask, RelationKind, Relations, SnapshotBatch, StateSet,
    StructFlags, StructState, Value,
};
pub use redact::{RedactKey, is_secret_node, with_secret_entry, with_secret_record};
pub use role::Role;
pub use sem::{SemEntry, SemRole, Semantics};
#[cfg(feature = "seg-origin")]
pub use speech::{MsgId, OriginId};
pub use speech::{Prio, Segment, SegmentKind, Utterance};
pub use synth::{
    CHECKABLE_VERIFY_MS, Dissolve, MAX_CHECKABLE_HOST_NAME, MAX_SYNTH_DEPTH, MAX_SYNTH_NODES,
    MAX_VGROUP_MEMBERS, MAX_VGROUPS_PER_OWNER, MemberSpec, SpanSpec, SynthInfo, SynthKey,
    SynthKind, SynthNode, SynthPlan, SynthRole, SynthState, VGroup, VGroupSpec, checkable_expected,
    checkable_name, checkable_state, is_native_checkable_role,
};
pub use text::{
    EditQuirks, MAX_SELECTION_TEXT, ScriptPosition, TextFormat, TextGranularity, TextLine,
    TextLines, TextQuery, TextSelections, TextUnit, TextUnitAt, TextWindowFill, WordLanding,
    WordLevel,
};
pub use vact::{
    ActionClass, ActivateIntent, ShowAs, VActActivate, VActAim, VActAwait, VActButton, VActChord,
    VActHover, VActKind, VActOwner, VActPointer, VActStep, VActTarget, VAction, VActs, VSelector,
    VerifyKind, VerifySpec,
};
