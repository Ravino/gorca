// SPDX-License-Identifier: GPL-3.0-or-later
//! Peer identity verification and `AppInfo` assembly (ADR-0014 section 5.1).
//!
//! A Unix-socket peer is verified with `SO_PEERCRED` + `/proc` through `gorca-identity`: only a
//! same-uid peer whose `(pid, start)` still matches gets a `ProcessIdentity`. `ChannelSource`
//! tests supply the identity explicitly. Claims (`app_name`, `toolkit`) stay untrusted hints:
//! they are used for display/profile/privacy matching and the web-engine guard, never to grant a
//! capability or bypass a policy. No connector log carries a string from the tree.

use std::sync::Arc;
use std::time::Duration;

use gorca_identity::ProcessIdentity;
use gorca_identity::unix::{PeerCred, effective_uid};
use gorca_model::{
    AppInfo, ConnectorKind, IdentityEvidence, IdentityEvidence as ModelEvidence, NodeKey, TextUnit,
};
use gorca_sem_accesskit::{APP_ROOT_LOCAL, AccessKitCaps, profile_tables, web_engine_of_toolkit};

/// The connector's transport peer identity as it reaches `AppInfo` construction.
#[derive(Clone, Debug, Default)]
pub struct PeerIdentity {
    /// The peer's pid, when the transport gives one (same-uid Unix peer or a test harness).
    pub pid: Option<u32>,
    /// The same-uid verified `(pid, start)` identity; `None` when unverified (fail closed).
    pub process: Option<ProcessIdentity>,
    /// The peer belongs to the daemon's uid (`SS-0`).
    pub same_uid: bool,
    /// Verified executable identity string (`Exe`, `snap:`, `flatpak:`), when verified.
    pub exe: Option<Arc<str>>,
    /// Verified evidence class.
    pub evidence: IdentityEvidence,
}

impl PeerIdentity {
    /// A same-uid process with a verified `(pid, start)` identity and no executable evidence.
    pub fn verified_process(pid: u32, start: u64) -> PeerIdentity {
        PeerIdentity {
            pid: Some(pid),
            process: Some(ProcessIdentity { pid, start }),
            same_uid: true,
            exe: None,
            evidence: IdentityEvidence::Unknown,
        }
    }

    /// A same-uid process with verified executable evidence.
    pub fn verified_exe(pid: u32, start: u64, name: &str, path: &str) -> PeerIdentity {
        PeerIdentity {
            pid: Some(pid),
            process: Some(ProcessIdentity { pid, start }),
            same_uid: true,
            exe: Some(Arc::from(name)),
            evidence: IdentityEvidence::Exe {
                name: Arc::from(name),
                path: Arc::from(path),
            },
        }
    }

    /// Build the model evidence box (the old model enum stays the core's one source).
    fn model_evidence(&self) -> ModelEvidence {
        match &self.evidence {
            IdentityEvidence::Unknown => ModelEvidence::Unknown,
            IdentityEvidence::Exe { name, path } => ModelEvidence::Exe {
                name: Arc::clone(name),
                path: Arc::clone(path),
            },
            IdentityEvidence::Snap(id) => ModelEvidence::Snap(Arc::clone(id)),
            IdentityEvidence::Flatpak(id) => ModelEvidence::Flatpak(Arc::clone(id)),
            IdentityEvidence::Desktop(id) => ModelEvidence::Desktop(Arc::clone(id)),
        }
    }
}

/// Resolve the peer identity of an accepted Unix connection. The uid check happened in the
/// accept loop (`SO_PEERCRED.uid == geteuid()`); `/proc` reads and the identity helper run on a
/// blocking thread under a deadline. Any failure is unverified, never a guess.
pub(crate) async fn resolve_unix_peer(cred: PeerCred) -> PeerIdentity {
    let pid = cred.pid;
    let job = tokio::task::spawn_blocking(move || {
        let info = gorca_identity::proc::read_proc_info(pid);
        let start = info.start;
        let process = start.and_then(|s| gorca_identity::proc::process_identity(pid, s));
        let evidence = start
            .and_then(|s| {
                gorca_identity::client::resolve_evidence(pid, s, Duration::from_millis(200))
            })
            .unwrap_or_default();
        let exe = gorca_identity::proc::identity_of_evidence(&evidence).map(Arc::from);
        PeerIdentity {
            pid: Some(pid),
            process,
            same_uid: true,
            exe,
            evidence,
        }
    });
    match tokio::time::timeout(Duration::from_millis(300), job).await {
        Ok(Ok(peer)) => peer,
        Ok(Err(_)) | Err(_) => PeerIdentity {
            pid: Some(pid),
            process: None,
            same_uid: true,
            exe: None,
            evidence: IdentityEvidence::Unknown,
        },
    }
}

/// Check that a Unix peer belongs to the daemon's uid. A foreign-uid peer is closed before any
/// frame is read and counted by the caller.
pub(crate) fn peer_uid_allows(cred: PeerCred) -> bool {
    cred.uid == effective_uid()
}

/// Clip a claim to `max` bytes at a char boundary (untrusted display strings).
fn clip_bytes(s: &str, max: usize) -> Arc<str> {
    if s.len() <= max {
        return Arc::from(s);
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    Arc::from(s.get(..end).unwrap_or(""))
}

/// Assemble the `AppInfo` of an AccessKit app from untrusted Hello claims and the verified peer
/// identity. `root` is filled after the registrar assigns the `AppId` (the first announce uses
/// `None`, the `Appeared` lifecycle carries the synthetic app-root key).
pub(crate) fn build_app_info(
    hello_toolkit: Option<&str>,
    hello_app_name: Option<&str>,
    peer: &PeerIdentity,
) -> AppInfo {
    let toolkit_claim = hello_toolkit.unwrap_or("");
    let app_name_claim = hello_app_name.unwrap_or("");
    let toolkit = if toolkit_claim.is_empty() {
        "unknown"
    } else {
        toolkit_claim
    };
    let pid = peer.pid.or(peer.process.map(|p| p.pid));
    let exe = peer
        .exe
        .clone()
        .or_else(|| gorca_identity::proc::identity_of_evidence(&peer.evidence).map(Arc::from));
    AppInfo {
        toolkit: clip_bytes(toolkit, 64),
        app_name: clip_bytes(app_name_claim, 1024),
        pid,
        connector_kind: ConnectorKind::AccessKit,
        verified_shell: false,
        dump_complete: false,
        exe,
        evidence: Box::new(peer.model_evidence()),
        same_uid: peer.same_uid,
        text_unit: TextUnit::Scalar,
        text_insert_slack: 0,
        edit_quirks: gorca_model::EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: web_engine_of_toolkit(hello_toolkit.filter(|t| !t.is_empty())),
        root: None,
        sem_tables: Some(profile_tables()),
    }
}

/// Attach the synthetic app root to an `AppInfo` announced for `app`.
pub(crate) fn with_app_root(mut info: AppInfo, app: gorca_model::AppId) -> AppInfo {
    info.root = Some(NodeKey {
        app,
        local: APP_ROOT_LOCAL,
    });
    info
}

/// The declared capabilities of this source. `PRIVATE_WINDOW_DETECTION` is false in 0.5; the
/// core fails closed for browser-engine apps.
pub fn accesskit_caps() -> AccessKitCaps {
    AccessKitCaps::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(uid: u32) -> PeerCred {
        PeerCred {
            pid: 1,
            uid,
            gid: 0,
        }
    }

    #[test]
    fn only_a_same_uid_peer_is_allowed() {
        let me = effective_uid();
        assert!(peer_uid_allows(cred(me)));
        let other = if me == u32::MAX { 0 } else { me + 1 };
        assert!(!peer_uid_allows(cred(other)));
    }

    #[test]
    fn unverified_peer_keeps_no_process_identity_or_exe() {
        let peer = PeerIdentity {
            pid: Some(9),
            process: None,
            same_uid: false,
            exe: None,
            evidence: gorca_model::IdentityEvidence::Unknown,
        };
        let info = build_app_info(Some("gtk4"), Some("Demo"), &peer);
        assert_eq!(info.pid, Some(9));
        assert!(!info.same_uid);
        assert!(info.exe.is_none());
        assert!(matches!(
            info.evidence.as_ref(),
            gorca_model::IdentityEvidence::Unknown
        ));
        assert_eq!(info.web_engine, gorca_model::WebEngine::None);
    }

    #[test]
    fn hello_claims_are_clipped() {
        let long = "x".repeat(2000);
        let peer = PeerIdentity::verified_exe(1, 2, "demo", "/usr/bin/demo");
        let info = build_app_info(Some(&long), Some(&long), &peer);
        assert_eq!(info.toolkit.len(), 64);
        assert_eq!(info.app_name.len(), 1024);
    }
}
