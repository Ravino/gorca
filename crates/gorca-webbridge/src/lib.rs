// SPDX-License-Identifier: GPL-3.0-or-later
//! First-party Web Bridge (ADR-0040 W-2): closed protocol v1, daemon bridge actor and
//! native-messaging host support.
//!
//! The core never names browsers, extensions or recipes; doc sources speak the source-neutral
//! `ActivationBridge` seam from `gorca-doc-source-api` and this crate implements it.

pub mod actor;
pub mod admin;
pub mod protocol;

pub use actor::{
    Bridge, BridgeConfig, BridgeCounters, BridgeHandle, BridgeSnapshot, DEFAULT_DEADLINE_MS,
    MAX_DEADLINE_MS, MIN_DEADLINE_MS, default_socket_path,
};
pub use protocol::{
    CHROMIUM_EXT_ID, EXTENSION_VERSION, FIREFOX_EXT_ID, HOST_NAME, MAX_FRAME, MAX_NATIVE_OUT_FRAME,
    PROTO,
};
