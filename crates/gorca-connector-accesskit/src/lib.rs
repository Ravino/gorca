// SPDX-License-Identifier: GPL-3.0-or-later
//! The AccessKit-tree connector (ADR-0014, M19 slice 0.5b).
//!
//! Transports: an in-process [`ChannelSource`] (tests/testkit) and a same-uid AF_UNIX
//! [`UnixSource`] carrying contract v1 JSON frames. One connection is one app scope; each
//! session runs in its own task with deadlines, bounded queues, coalesced snapshot/event
//! emission, local query answering and panic containment (C-1..C-6). The connector never logs
//! labels, values, text or accessible ids; secrets stay in the core's shared pipeline.
//!
//! The core never imports this crate or `gorca-sem-accesskit` (`xtask deps` rules 3/14); only
//! `gorca-daemon` wires the connector (0.5c).

mod connector;
mod identity;
pub mod protocol;
mod query;
mod session;
mod snapshot;
mod state;
mod transport;

pub use connector::{AccessKitConnector, AccessKitOptions};
pub use gorca_identity::ProcessIdentity;
pub use identity::{PeerIdentity, accesskit_caps};
pub use protocol::{ActionFrame, Close, Hello};
pub use state::{AccessKitCountersSnapshot, AccessKitState, CloseReason};
pub use transport::{
    ChannelFrame, ChannelIngress, ChannelProducer, ChannelSource, ConnectError, channel_source,
};
