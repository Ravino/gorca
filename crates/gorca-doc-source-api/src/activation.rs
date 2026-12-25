// SPDX-License-Identifier: GPL-3.0-or-later
//! Source-neutral activation bridge seam (ADR-0040 sections 2.1-2.2).
//!
//! The doc source owns the activation ladder. This module is the small port between the source
//! and an optional first-party Web Bridge actor owned by the daemon: closed data only, no DOM,
//! text, selectors, browser names or coordinates. `gorca-core` never sees this trait.

use std::sync::Arc;

use bitflags::bitflags;
use gorca_model::ActivateIntent;
use gorca_rt::BoxFuture;
use smallvec::SmallVec;

// Which rungs a source can offer for `activate` (ADR-0040 §2.2).
bitflags! {
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct ActivationCaps: u8 {
        /// L0: engine-native actions matching the intent.
        const ENGINE_ACTIONS = 1 << 0;
        /// L1: fixed in-page Web Bridge event recipes.
        const EVENT_DISPATCH = 1 << 1;
        /// L2: exact-point trusted pointer (W-3, reserved off in W-2).
        const EXACT_POINT = 1 << 2;
        /// W-4 learnedrecipes.
        const LEARNED = 1 << 3;
    }
}

/// Bridge health published to doc sources (ADR-0040 §2.2).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum BridgeState {
    /// No bridge actor or socket.
    #[default]
    Absent,
    /// Socket open, no extension connected yet.
    Connecting,
    /// A permitted extension completed the handshake on protocol `proto`.
    Ready { proto: u16 },
    /// A connection was refused (forbidden extension/browser, private context, protocol mismatch).
    Denied,
    /// The extension disconnected; pending requests fail and a reconnect may arrive.
    Stale,
}

/// Closed bridge error codes (ADR-0040 §2.7, proto 1). Names are protocol values.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BridgeErrorCode {
    NotFound,
    Ambiguous,
    Denied,
    NotPermitted,
    OriginMismatch,
    Private,
    Secret,
    Disabled,
    Inert,
    AriaHidden,
    NotVisible,
    Covered,
    Stale,
    Changed,
    BadDescriptor,
    BadHandle,
    BadRecipe,
    BadIntent,
    Malformed,
    FrameTooLarge,
    Busy,
    Unsupported,
    Timeout,
    Disconnected,
    NotReady,
    NotEnabled,
    VersionMismatch,
    Forbidden,
    RateLimited,
    NotInjected,
    Internal,
}

impl BridgeErrorCode {
    pub const ALL: &'static [BridgeErrorCode] = &[
        Self::NotFound,
        Self::Ambiguous,
        Self::Denied,
        Self::NotPermitted,
        Self::OriginMismatch,
        Self::Private,
        Self::Secret,
        Self::Disabled,
        Self::Inert,
        Self::AriaHidden,
        Self::NotVisible,
        Self::Covered,
        Self::Stale,
        Self::Changed,
        Self::BadDescriptor,
        Self::BadHandle,
        Self::BadRecipe,
        Self::BadIntent,
        Self::Malformed,
        Self::FrameTooLarge,
        Self::Busy,
        Self::Unsupported,
        Self::Timeout,
        Self::Disconnected,
        Self::NotReady,
        Self::NotEnabled,
        Self::VersionMismatch,
        Self::Forbidden,
        Self::RateLimited,
        Self::NotInjected,
        Self::Internal,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotFound => "NotFound",
            Self::Ambiguous => "Ambiguous",
            Self::Denied => "Denied",
            Self::NotPermitted => "NotPermitted",
            Self::OriginMismatch => "OriginMismatch",
            Self::Private => "Private",
            Self::Secret => "Secret",
            Self::Disabled => "Disabled",
            Self::Inert => "Inert",
            Self::AriaHidden => "AriaHidden",
            Self::NotVisible => "NotVisible",
            Self::Covered => "Covered",
            Self::Stale => "Stale",
            Self::Changed => "Changed",
            Self::BadDescriptor => "BadDescriptor",
            Self::BadHandle => "BadHandle",
            Self::BadRecipe => "BadRecipe",
            Self::BadIntent => "BadIntent",
            Self::Malformed => "Malformed",
            Self::FrameTooLarge => "FrameTooLarge",
            Self::Busy => "Busy",
            Self::Unsupported => "Unsupported",
            Self::Timeout => "Timeout",
            Self::Disconnected => "Disconnected",
            Self::NotReady => "NotReady",
            Self::NotEnabled => "NotEnabled",
            Self::VersionMismatch => "VersionMismatch",
            Self::Forbidden => "Forbidden",
            Self::RateLimited => "RateLimited",
            Self::NotInjected => "NotInjected",
            Self::Internal => "Internal",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.name() == s)
    }
}

impl std::fmt::Display for BridgeErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether a bridge failure happened before any event could be dispatched.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BridgePhase {
    /// Resolve (or prechecks) failed: no page event was dispatched; the ladder may continue.
    PreDispatch,
    /// The dispatch request was sent: the effect may or may not have happened; never retry.
    Dispatched,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct BridgeError {
    pub code: BridgeErrorCode,
    pub phase: BridgePhase,
}

impl BridgeError {
    #[must_use]
    pub const fn new(code: BridgeErrorCode, phase: BridgePhase) -> Self {
        Self { code, phase }
    }

    /// Whether the ladder may advance to the geometry pointer after this failure (ADR-0040
    /// §2.7: pre-dispatch refusals only, never a post-dispatch failure or a secret target).
    #[must_use]
    pub const fn allows_pointer_fallback(self) -> bool {
        if !matches!(self.phase, BridgePhase::PreDispatch) {
            return false;
        }
        matches!(
            self.code,
            BridgeErrorCode::NotFound
                | BridgeErrorCode::Ambiguous
                | BridgeErrorCode::Denied
                | BridgeErrorCode::NotPermitted
                | BridgeErrorCode::BadDescriptor
                | BridgeErrorCode::Unsupported
                | BridgeErrorCode::Disconnected
                | BridgeErrorCode::NotReady
                | BridgeErrorCode::NotEnabled
                | BridgeErrorCode::NotInjected
                | BridgeErrorCode::Busy
                | BridgeErrorCode::RateLimited
                | BridgeErrorCode::Timeout
                | BridgeErrorCode::Forbidden
        )
    }
}

/// One ancestor token in a structural descriptor (bounded to 4; no text or selectors).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeAncestor {
    pub tag: Arc<str>,
    pub id: Arc<str>,
    pub classes: SmallVec<[Arc<str>; 4]>,
}

/// The structural descriptor the source builds from allowed web attributes (ADR-0040 §2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeDescriptor {
    pub tag: Arc<str>,
    pub id: Arc<str>,
    pub classes: SmallVec<[Arc<str>; 4]>,
    pub role: Arc<str>,
    pub ancestors: SmallVec<[BridgeAncestor; 4]>,
    pub sibling_index: u32,
    /// `sha256(salt + NUL + normalized aria-label||title)`, or empty when unavailable.
    pub name_hash: Arc<str>,
}

/// One activation request to the bridge actor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeActivate {
    pub origin: Arc<str>,
    pub descriptor: BridgeDescriptor,
    pub intent: ActivateIntent,
    /// Browser family hint from the source (`firefox` or `chromium`); `None` lets the bridge
    /// route to any ready connection whose origin patterns match.
    pub browser: Option<Arc<str>>,
    /// The whole resolve+dispatch budget in ms (1..=1500, default 150).
    pub deadline_ms: u16,
}

/// The bridge actor's answer to a successful activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeReply {
    pub delivered: bool,
    pub cancelled: bool,
    pub focused: bool,
}

/// Port implemented by the Web Bridge actor; `None` in the source means no bridge.
pub trait ActivationBridge: Send + Sync {
    /// Current bridge state (for `SourceCaps` and fail-closed decisions).
    fn state(&self) -> BridgeState;

    /// The name hash for a node's accessible name, using the per-connection salt. `None` when
    /// the bridge is not ready (no salt) or the name is empty.
    fn name_hash(&self, name: &str) -> Option<Arc<str>>;

    /// Resolve the descriptor, dispatch the intent's fixed recipe and release the handle.
    /// Implementations enforce consent, versions, deadlines and the single-in-flight rule; the
    /// future must be cancellation-safe.
    fn activate(&self, req: BridgeActivate)
    -> BoxFuture<'static, Result<BridgeReply, BridgeError>>;
}

/// Why an `Activate` step failed at the source (closed; nothing content-specific).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ActivationFailure {
    /// No mechanism could run (no engine action and no usable bridge): the ladder may fall to
    /// the exact-point/geometry pointer rung.
    NoMechanism,
    /// The target changed or was no longer resolvable after a rung was attempted.
    Changed,
    /// The target was covered or otherwise failed a bridge target check.
    Covered,
    /// Secret/private target: refused before any bridge call, never falls back.
    Secret,
    /// Transport delivered but the page took no effect, or verification timed out.
    Unverified,
    /// Too many activation requests in flight.
    Busy,
    /// A timeout after a mechanism was attempted; never retried or fallen back.
    Timeout,
    /// The mechanism was unavailable for a non-fallback reason.
    Unavailable,
}
