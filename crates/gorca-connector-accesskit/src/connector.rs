// SPDX-License-Identifier: GPL-3.0-or-later
//! The AccessKit-tree connector: accept loop, per-session tasks and supervision (ADR-0014
//! section 3.3). Only `gorca-daemon` wires this crate; the core never depends on it.

use std::path::PathBuf;
use std::time::Duration;

use gorca_connector_api::{Connector, ConnectorCtx, ConnectorError};
use gorca_model::ConnectorKind;
use gorca_rt::{BoxFuture, TaskExit, TaskSet};
use gorca_sem_accesskit::Limits;

use crate::session::{SessionCtx, run_session};
use crate::state::AccessKitState;
use crate::transport::{Accepted, ChannelSource, UnixSource};

/// Maximum concurrent producer sessions. Over-limit connections are closed (counted).
const MAX_SESSIONS: usize = 16;

/// The transport and limits of one connector run. The daemon's `main` resolves the socket path
/// from the environment and passes it in (rule 8); the connector never reads the environment.
#[derive(Debug, Default)]
pub struct AccessKitOptions {
    /// AF_UNIX listener path (`None` when a test supplies a channel source).
    pub socket: Option<PathBuf>,
    /// In-process test transport (`None` in production).
    pub channel: Option<ChannelSource>,
    /// Contract validation limits.
    pub limits: Limits,
}

impl AccessKitOptions {
    /// Production options: bind `socket`.
    pub fn unix(socket: PathBuf) -> Self {
        AccessKitOptions {
            socket: Some(socket),
            channel: None,
            limits: Limits::default(),
        }
    }

    /// Test options: accept sessions from the in-process source.
    pub fn channel(source: ChannelSource) -> Self {
        AccessKitOptions {
            socket: None,
            channel: Some(source),
            limits: Limits::default(),
        }
    }

    /// Override the contract validation limits (tests).
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

/// The AccessKit-tree connector.
#[derive(Debug, Default)]
pub struct AccessKitConnector {
    opts: AccessKitOptions,
    shared: AccessKitState,
}

impl AccessKitConnector {
    pub fn new(opts: AccessKitOptions) -> Self {
        AccessKitConnector {
            opts,
            shared: AccessKitState::default(),
        }
    }

    /// A connector whose counters and session serials live in `state` across restarts.
    pub fn with_state(opts: AccessKitOptions, state: AccessKitState) -> Self {
        AccessKitConnector {
            opts,
            shared: state,
        }
    }

    pub fn state(&self) -> AccessKitState {
        self.shared.clone()
    }
}

impl Connector for AccessKitConnector {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::AccessKit
    }

    fn run(self: Box<Self>, ctx: ConnectorCtx) -> BoxFuture<'static, Result<(), ConnectorError>> {
        Box::pin(async move { run(self.opts, self.shared, ctx).await })
    }
}

enum Source {
    Channel(ChannelSource),
    Unix(UnixSource),
}

impl Source {
    async fn accept(&mut self, shared: &AccessKitState) -> Option<Accepted> {
        match self {
            Source::Channel(c) => c.accept().await,
            Source::Unix(u) => u.accept(shared).await,
        }
    }
}

async fn run(
    opts: AccessKitOptions,
    shared: AccessKitState,
    ctx: ConnectorCtx,
) -> Result<(), ConnectorError> {
    let ConnectorCtx {
        registry,
        shutdown,
        clock,
        ..
    } = ctx;
    let limits = opts.limits;
    let mut source = if let Some(channel) = opts.channel {
        Source::Channel(channel)
    } else if let Some(path) = opts.socket {
        match UnixSource::bind(&path) {
            Ok(unix) => Source::Unix(unix),
            Err(e) => {
                shared.bump_socket_refused();
                return Err(ConnectorError::Startup(format!(
                    "accesskit socket refused: {e}"
                )));
            }
        }
    } else {
        return Err(ConnectorError::Startup(
            "accesskit connector has no transport configured".to_owned(),
        ));
    };
    let run_shutdown = shutdown.child_token();
    let mut tasks = TaskSet::new(run_shutdown.child_token());
    loop {
        tokio::select! {
            biased;
            () = run_shutdown.cancelled() => break,
            report = tasks.join_next(), if !tasks.is_empty() => {
                if let Some(r) = report
                    && r.exit == TaskExit::Panicked
                {
                    shared.bump_session_panic();
                }
            }
            accepted = source.accept(&shared) => {
                let Some(accepted) = accepted else {
                    break;
                };
                if tasks.len() >= MAX_SESSIONS {
                    shared.bump_sessions_refused();
                    drop(accepted);
                    continue;
                }
                let session_ctx = SessionCtx {
                    registry: registry.clone(),
                    clock: clock.clone(),
                    shutdown: run_shutdown.clone(),
                    state: shared.clone(),
                    limits: limits.clone(),
                };
                tasks.spawn_graceful("accesskit-session", run_session(accepted, session_ctx));
            }
        }
    }
    run_shutdown.cancel();
    // Sessions observe cancellation and run their Gone/retire cleanup; wait briefly.
    let _ = tasks.shutdown(Duration::from_millis(500)).await;
    drop(source);
    Ok(())
}
