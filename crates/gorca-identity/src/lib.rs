// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared application identity: `/proc` verification, verified evidence, and the identity helper
//! protocol/client (ADR-0014 section 3.4, ADR-0026 section 2.7, ADR-0031 section 2.11.1).
//!
//! Security-critical identity logic has one implementation for both connectors (AT-SPI and
//! AccessKit). This crate is neutral and tokio-free: synchronous `/proc` reads and std-thread
//! helper I/O only. Async callers wrap the blocking functions under a deadline on a blocking
//! thread. Rule 8: no non-test `std::env` reads here; the daemon's `main` resolves configuration
//! and the notify socket and passes them in.
//!
//! Allowed dependencies: `gorca-model`, `libc`, `tracing`. The only `unsafe` is [`unix`]'s
//! `SO_PEERCRED`/non-blocking `connect` module (rule 6 exception).

pub mod client;
pub mod proc;
pub mod service;
pub mod unix;

pub use client::{
    Client, IdentityConfig, configure, configured_socket, forget, resolve, resolve_evidence,
};
pub use proc::{ProcInfo, ProcessIdentity, in_private_user_ns, process_identity, same_uid};
pub use service::{
    DAEMON_UNIT, ENV_CLIENT_UNIT, ENV_SERVER_UNIT, ENV_SOCKET, HELPER_UNIT, HelperError,
    ServerConfig, bind, parse_reply, parse_request, run_helper, serve, socket_path_from,
    uses_helper,
};
pub use unix::{PeerCred, connect_unix_timeout, effective_uid, peer_cred, peer_pid};
