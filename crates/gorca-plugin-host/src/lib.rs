// SPDX-License-Identifier: GPL-3.0-or-later
//! The production WASM plugin runtime (ADR-0026, milestone M18a-1).
//!
//! Plugin failure never affects the core: every guest call runs on a plugin actor thread under a
//! fuel grant, a memory cap and size caps; a fault drops the instance and becomes a strike in the
//! writer-owned [`slot::Slot`] state machine.
//!
//! Layout:
//! * [`call`] - the call-model boundary: messages, [`call::WLaneRunner`], the wasmtime executor;
//! * [`actor`] - the B' implementation (owner decision 2026-10-25): actors and a bounded futex wait;
//! * [`slot`] - strike / backoff / disable state machine;
//! * [`instance`], [`host`], [`view`], [`limits`] - engine, imports, snapshot reads, budgets;
//! * [`cache`], [`mac`] - the MAC-verified `.cwasm` cache and keyed primitives;
//! * [`layout`], [`package`], [`trust`], [`handles`] - the closed package layout and digest, manifest v2, tiers, permissions, system scopes, handles;
//! * [`fact_grant`] - the bridge from a plugin package's tier and `contribute-facts` permission to an ADR-0024 fact-source grant.
//!
//! Not wired into the daemon yet. Nothing here names a connector type.

pub mod actor;
pub mod admin;
pub mod cache;
pub mod call;
pub mod fact_grant;
pub mod fsx;
pub mod handles;
pub mod host;
pub mod instance;
pub mod layout;
pub mod limits;
pub mod local;
pub mod mac;
pub mod package;
pub mod residency;
pub mod sdk;
pub mod slot;
pub mod sysscope;
pub mod text;
pub mod trust;
pub mod trust_store;
pub mod urlmatch;
pub mod view;
pub mod wasi;
pub mod watch;
