// SPDX-License-Identifier: GPL-3.0-or-later
//! Peer credentials of Control1 callers (ADR-0011 section 2.2).
//!
//! Same-UID is the trust boundary. Credentials come from the bus daemon's
//! `GetConnectionCredentials`, cached per unique name until `NameOwnerChanged`, fail-closed.
//! A pidfd, when the bus supplies one, is kept for the lifetime of the cached decision so a
//! recycled pid cannot inherit it; pid, exe and start time are for logs only.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

use gorca_rt::{BoxFuture, Deadline};
use zbus::zvariant::{DeserializeDict, OwnedFd, Type};

use super::ControlError;

const BUS_DAEMON: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// What the bus daemon reports for one connection.
#[derive(Debug, Default, DeserializeDict, Type)]
#[zvariant(signature = "a{sv}")]
struct CredDict {
    #[zvariant(rename = "UnixUserID")]
    unix_user_id: Option<u32>,
    #[zvariant(rename = "ProcessFD")]
    process_fd: Option<OwnedFd>,
    #[zvariant(rename = "ProcessID")]
    process_id: Option<u32>,
}

/// The raw credentials of one caller (before the UID check).
#[derive(Debug)]
pub struct RawCredentials {
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    pub pidfd: Option<OwnedFd>,
}

/// Where peer credentials come from (the real bus daemon, or a test double).
pub trait CredentialSource: Send + Sync + 'static {
    fn lookup(
        &self,
        name: &str,
        deadline: Deadline,
    ) -> BoxFuture<'_, Result<RawCredentials, ControlError>>;
}

/// Production source: `org.freedesktop.DBus.GetConnectionCredentials` on the control connection.
pub struct SystemCredentials {
    conn: zbus::Connection,
}

impl SystemCredentials {
    pub fn new(conn: zbus::Connection) -> Self {
        Self { conn }
    }
}

impl std::fmt::Debug for SystemCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemCredentials").finish_non_exhaustive()
    }
}

impl CredentialSource for SystemCredentials {
    fn lookup(
        &self,
        name: &str,
        deadline: Deadline,
    ) -> BoxFuture<'_, Result<RawCredentials, ControlError>> {
        let conn = self.conn.clone();
        let name = name.to_owned();
        Box::pin(async move {
            let msg = gorca_dbus::call_method(
                &conn,
                deadline,
                BUS_DAEMON,
                BUS_PATH,
                BUS_DAEMON,
                "GetConnectionCredentials",
                &(name,),
            )
            .await
            .map_err(|e| ControlError::AccessDenied(format!("credentials unavailable: {e}")))?;
            let creds: CredDict = msg
                .body()
                .deserialize()
                .map_err(|e| ControlError::AccessDenied(format!("credentials malformed: {e}")))?;
            Ok(RawCredentials {
                uid: creds.unix_user_id,
                pid: creds.process_id,
                pidfd: creds.process_fd,
            })
        })
    }
}

/// Process facts read once per new caller: for logs and diagnostics, never an allowlist.
#[derive(Clone, Debug, Default)]
pub struct PeerFacts {
    pub pid: Option<u32>,
    pub exe: Option<String>,
    pub start_time: Option<u64>,
}

/// A verified caller. The pidfd stays alive as long as the cached entry does.
#[derive(Debug)]
pub struct PeerInfo {
    pub uid: u32,
    pub facts: PeerFacts,
    _pidfd: Option<OwnedFd>,
}

impl PeerInfo {
    pub fn new(uid: u32, facts: PeerFacts, pidfd: Option<OwnedFd>) -> Self {
        Self {
            uid,
            facts,
            _pidfd: pidfd,
        }
    }

    pub fn log_fields(&self) -> (u32, Option<u32>, Option<&str>, Option<u64>) {
        (
            self.uid,
            self.facts.pid,
            self.facts.exe.as_deref(),
            self.facts.start_time,
        )
    }
}

/// A cached decision: positive (verified) or negative (denied), both bounded.
#[derive(Clone, Debug)]
pub enum CachedAuth {
    Granted(Arc<PeerInfo>),
    Denied(Arc<str>),
}

#[derive(Clone, Debug)]
struct Entry {
    value: CachedAuth,
    tick: u64,
}

/// Bounded credential cache keyed by unique bus name.
#[derive(Debug)]
pub struct AuthCache {
    map: HashMap<String, Entry>,
    tick: u64,
    cap: usize,
}

impl AuthCache {
    pub fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            cap: cap.max(1),
        }
    }

    pub fn get(&self, name: &str) -> Option<CachedAuth> {
        self.map.get(name).map(|e| e.value.clone())
    }

    pub fn insert(&mut self, name: String, value: CachedAuth) {
        if !self.map.contains_key(&name)
            && self.map.len() >= self.cap
            && let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        self.map.insert(name, Entry { value, tick });
    }

    /// Forget one unique name (called for every `NameOwnerChanged` about it).
    pub fn invalidate(&mut self, name: &str) -> bool {
        self.map.remove(name).is_some()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

fn pid_from_fdinfo(fd: std::os::fd::RawFd) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pid:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

/// Best-effort enrichment with a 50 ms deadline; the pidfd is returned to stay in the cache.
pub async fn enrich_peer(
    pidfd: Option<OwnedFd>,
    fallback_pid: Option<u32>,
) -> (PeerFacts, Option<OwnedFd>) {
    let raw = pidfd.as_ref().map(AsRawFd::as_raw_fd);
    let job = tokio::task::spawn_blocking(move || {
        // Keep this closure independent of the OwnedFd: the fd stays open in this task's stack.
        let pid = match raw {
            Some(fd) => pid_from_fdinfo(fd).or(fallback_pid),
            None => fallback_pid,
        };
        let Some(pid) = pid else {
            return PeerFacts::default();
        };
        let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let start_time = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                let rest = s.rsplit_once(')')?.1;
                rest.split_whitespace().nth(19)?.parse::<u64>().ok()
            });
        PeerFacts {
            pid: Some(pid),
            exe,
            start_time,
        }
    });
    match tokio::time::timeout(Duration::from_millis(50), job).await {
        Ok(Ok(f)) => (f, pidfd),
        Ok(Err(_)) | Err(_) => (
            PeerFacts {
                pid: fallback_pid,
                ..PeerFacts::default()
            },
            pidfd,
        ),
    }
}

/// The bus daemon's own `NameOwnerChanged` signal body, if `msg` is one.
pub fn name_owner_changed(msg: &zbus::Message) -> Option<(String, String, String)> {
    let h = msg.header();
    let sender = h.sender().map(zbus::names::UniqueName::as_str);
    let ok = msg.message_type() == zbus::message::Type::Signal
        && sender == Some(BUS_DAEMON)
        && h.interface().is_some_and(|i| i.as_str() == BUS_DAEMON)
        && h.member().is_some_and(|m| m.as_str() == "NameOwnerChanged")
        && h.path().is_some_and(|p| p.as_str() == BUS_PATH);
    if !ok {
        return None;
    }
    msg.body().deserialize::<(String, String, String)>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_bounded_and_invalidates_by_name() {
        let mut c = AuthCache::new(2);
        let deny = |s: &str| CachedAuth::Denied(Arc::from(s));
        c.insert(":1.1".into(), deny("a"));
        c.insert(":1.2".into(), deny("b"));
        c.insert(":1.3".into(), deny("c"));
        assert_eq!(c.len(), 2);
        assert!(c.get(":1.1").is_none());
        assert!(c.get(":1.3").is_some());
        assert!(c.invalidate(":1.3"));
        assert!(!c.invalidate(":1.3"));
        assert_eq!(c.len(), 1);
        assert!(c.invalidate(":1.2"));
        assert!(c.is_empty());
    }

    #[test]
    fn fdinfo_pid_of_a_pidfd_is_this_process() {
        let pid = rustix::process::Pid::from_raw(std::process::id().cast_signed()).unwrap();
        let fd = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).unwrap();
        let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
        assert_eq!(pid_from_fdinfo(raw), Some(std::process::id()));
    }
}
