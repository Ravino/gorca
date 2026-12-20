// SPDX-License-Identifier: GPL-3.0-or-later
//! The non-primary source actor contract (ADR-0024 section 2.6): `FactSource`, `SourceCtl` and
//! `SourceExit`.
//!
//! Primary sources keep their transports (ADR-0004 ingress, doc-source deltas). A non-primary
//! source runs as its own actor, receives a [`FactPort`] and a [`SourceCtl`], and offers facts
//! through the port; it never names a scope (the control handle exposes the transport-pinned
//! one read-only) and never writes effective semantics (FS-2).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gorca_rt::{BoxFuture, CancellationToken};

use crate::admit::Scope;
use crate::descriptor::SourceDescriptor;
use crate::port::FactPort;

/// Why a source actor ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceExit {
    /// Clean shutdown (detach or revoke).
    Closed,
    /// Cancelled by the host (pause, quarantine, revocation, privacy pause).
    Cancelled,
    /// A fault; the transport reports it and the runtime decides the strike.
    Faulted(Arc<str>),
}

/// Host-provided control handle of one running source connection.
#[derive(Clone, Debug)]
pub struct SourceCtl {
    scope: Scope,
    cancel: CancellationToken,
    clock_ms: Arc<AtomicU64>,
}

impl SourceCtl {
    /// A standalone control handle (fixtures and tests); the runtime shares its own clock.
    #[must_use]
    pub fn new(scope: Scope) -> SourceCtl {
        SourceCtl {
            scope,
            cancel: CancellationToken::new(),
            clock_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn shared(
        scope: Scope,
        cancel: CancellationToken,
        clock_ms: Arc<AtomicU64>,
    ) -> SourceCtl {
        SourceCtl {
            scope,
            cancel,
            clock_ms,
        }
    }

    /// The transport-pinned scope; read-only (FS-11).
    #[must_use]
    pub const fn scope(&self) -> Scope {
        self.scope
    }

    /// The runtime's logical clock in milliseconds (updated by every runtime call).
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        self.clock_ms.load(Ordering::Acquire)
    }

    /// Update the shared logical clock (used by the runtime and by virtual-time tests).
    pub fn set_now_ms(&self, now_ms: u64) {
        self.clock_ms.store(now_ms, Ordering::Release);
    }

    /// True once the host asked this actor to stop.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Resolve when the host asks this actor to stop.
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    /// Ask the actor to stop (the host does this on pause, quarantine, revocation or detach).
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// A non-primary fact source actor.
pub trait FactSource: Send + 'static {
    /// What the source declares about itself (no scopes, FS-11).
    fn descriptor(&self) -> SourceDescriptor;

    /// Run until the connection ends or `ctl` cancels it.
    fn run(self: Box<Self>, port: FactPort, ctl: SourceCtl) -> BoxFuture<'static, SourceExit>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::ids::{AppId, ConnectorId};

    #[test]
    fn control_handle_is_pinned_and_cancellable() {
        let scope = Scope {
            app: AppId {
                connector: ConnectorId(1),
                serial: 2,
            },
            doc: Some(3),
            site: Some(4),
            tab: Some(5),
        };
        let ctl = SourceCtl::new(scope);
        assert_eq!(ctl.scope(), scope);
        assert_eq!(ctl.now_ms(), 0);
        ctl.set_now_ms(42);
        assert_eq!(ctl.now_ms(), 42);
        assert!(!ctl.is_cancelled());
        ctl.cancel();
        assert!(ctl.is_cancelled());
    }
}
