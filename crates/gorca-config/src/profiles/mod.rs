// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration profiles (ADR-0016): triggers, files, the compiled set, the published snapshot,
//! the resolvers and edit planning. Pure: no tokio, no I/O. The daemon's config task reads and
//! writes files and publishes the snapshot; the Reader is the only writer of the snapshot.

pub mod build;
pub mod compile;
pub mod edit;
pub mod ext_manifest;
pub mod file;
pub mod naming;
pub mod resolve;
pub mod snapshot;
pub mod trigger;

pub use build::{
    BuiltLayers, ExtLayers, build_layers, build_layers_with, initial_snapshot, product_row_diags,
    product_rows,
};
pub use compile::{AppCandidates, ProfileId, ProfileLoader, ProfileSet};
pub use edit::{
    DiskView, Edit, EditApplied, EditPlan, EditRefusal, FileId, SaveGlobalReport, SavePlan,
    SaveRefusal, Target, TargetWhy, WriteStep,
};
pub use ext_manifest::{
    ExtContribution, ExtDictFile, ExtManifestKind, ExtState, ExtSymbolFile, ExtTier,
    MAX_EXT_DICTIONARIES, MAX_EXT_SYMBOLS, ParsedGlobalExt, merge_contributions,
    parse_extension_manifest, parse_global_ext,
};
pub use file::{
    ExtKeyMeta, ExtSchema, ExtType, KeyRef, Origin, ParsedProfile, ParsedRows, Profile,
    ProfileSource, RowOrigin, VOLUME_FLOOR, admit_core, admit_ext, matrix_allows, parse_rows,
    parse_user_profile, sanitize_meta_text,
};
pub use resolve::{
    AppScoped, DocFacts, DocScoped, Effective, EffectiveCache, ExtEntry, LayerRef, ReportFlags,
};
pub use snapshot::{
    AppKey, BaseLayers, Deltas, EditTargetKind, EditTargets, Interner, LayerDelta, LruMap,
    MatchSetId, Pin, PinId, PinSel, Pins, ProfileCell, ProfileKey, ProfileMode, ProfileSnapshot,
    UserBase,
};
pub use trigger::{
    AppFacts, AppMatcher, ContextSet, FocusContext, FocusFacts, N_CONTEXT, SiteAddress, SiteFacts,
    Specificity, Trigger, TriggerKind, WindowFacts, WindowKind,
};

#[cfg(test)]
mod tests;
