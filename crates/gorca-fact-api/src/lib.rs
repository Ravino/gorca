// SPDX-License-Identifier: GPL-3.0-or-later
//! The fact-source contract and runtime (ADR-0024 sections 2.6, M22a and M23-0).
//!
//! * Contract (pure): `SourceDescriptor`, `SourceGrant`, `StableIdentity`, pure `admit()`, the
//!   per-(source, scope) state machine, `SourceEpoch` and the session book.
//! * Runtime (M23-0): `FactPort`, the scope router, the source registry, the bounded admission
//!   slices, the TTL/timer wheel, parking, quarantine/revocation and the `FactSource` actor
//!   contract.
//!
//! Transport-neutral: no connector or transport type (I-2). Ordered model types (`BindQuality`,
//! `ConfClass`, `TrustTier`) have no `Ord`; this crate uses their explicit helpers everywhere.

mod admit;
mod descriptor;
mod epoch;
mod fixture;
mod grant;
mod hash;
mod metrics;
mod policy;
mod port;
mod router;
mod runtime;
mod source;
mod state;
mod ttl;

pub use admit::{
    Admission, Admitted, BindInfo, MAX_PAGE_STRING, PrivacyClass, RejectReason, Rejection, Scope,
    ScopeLookup, ScopeView, Severity, Standing, WideKey, admit, truncate_page_strings,
};
pub use descriptor::{AnchorKinds, InputNeeds, PeerProof, SourceDescriptor, StableIdentity};
pub use epoch::{EpochBook, MaskKind, MaskMessage, SourceEpoch};
pub use fixture::{ScriptedSource, first_party_descriptor, first_party_identity};
pub use grant::{
    EvidenceMask, GROUP_CLASSES, GroupBindClass, PrivacyGrant, SourceGrant, TokenBucket,
    class_allows,
};
pub use metrics::{Diagnostics, SourceHealth, SourceMetrics};
pub use policy::{
    GrantPolicy, GrantRequest, MAX_PARKED, MIN_CONF_FLOOR, all_semantic_groups, derive_port_cap,
    extension_tier, grant_is_within_policy, test_source_grant,
};
pub use port::{FactPort, OfferOutcome, PortSignals, PortStats};
pub use router::{DefaultRouter, ScopeRouter, WriterKey};
pub use runtime::{
    DETACH_MS, MAX_ROUND_MICROS, MAX_SLICE_MICROS, MaintenanceBudget, MaintenanceReport,
    PARKED_TTL_MS, QUIET_MS, RetryReport, RuntimeConfig, RuntimeError, RuntimeEvent, SliceBudget,
    SliceReport, SourceRuntime, TickReport,
};
pub use source::{FactSource, SourceCtl, SourceExit};
pub use state::{
    Notice, Remembered, ScopedEffect, SourceBook, SourceEffect, SourceEvent, SourceState, Strikes,
    step,
};
pub use ttl::{
    DEFAULT_ANNOTATION_TTL_MS, DEFAULT_INFERRED_TTL_MS, Freshness, TimerWheel, TtlPolicy,
};
