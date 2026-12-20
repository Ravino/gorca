// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal `sd_notify(3)` client: `std::os::unix::net::UnixDatagram`, no libsystemd
//! (ADR-0013 section 2.1). Without `NOTIFY_SOCKET` every call is a no-op, so tests and dev runs
//! exercise the same code path as a systemd unit.

use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The systemd watchdog settings resolved at daemon startup.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchdogConfig {
    /// `WATCHDOG_USEC` was present, valid and addressed to this process.
    pub enabled: bool,
    /// The ping interval systemd expects at most (`WATCHDOG_USEC / 4`).
    pub interval_us: Option<u64>,
}

/// Parsed notification destination and watchdog settings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NotifyConfig {
    pub socket: Option<NotifySocket>,
    pub watchdog: WatchdogConfig,
    pub status: Arc<str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotifySocket {
    Path(PathBuf),
    Abstract(String),
}

impl NotifySocket {
    /// Parse the value of `NOTIFY_SOCKET`: `@name` is the Linux abstract namespace, anything else
    /// is a filesystem path (systemd only sets absolute paths or `@`).
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim();
        if v.is_empty() {
            return None;
        }
        if let Some(name) = v.strip_prefix('@') {
            if name.is_empty() {
                return None;
            }
            return Some(Self::Abstract(name.to_owned()));
        }
        if v.starts_with('/') {
            return Some(Self::Path(PathBuf::from(v)));
        }
        None
    }

    fn addr(&self) -> Result<SocketAddr, String> {
        match self {
            Self::Path(p) => SocketAddr::from_pathname(p).map_err(|e| e.to_string()),
            Self::Abstract(name) => {
                SocketAddr::from_abstract_name(name.as_bytes()).map_err(|e| e.to_string())
            }
        }
    }
}

impl NotifyConfig {
    pub fn from_env(get: &impl Fn(&str) -> Option<String>, pid: u32) -> Self {
        let socket = get("NOTIFY_SOCKET").and_then(|v| NotifySocket::parse(&v));
        let mut watchdog = WatchdogConfig::default();
        if let Some(usec) = get("WATCHDOG_USEC").and_then(|v| v.trim().parse::<u64>().ok())
            && usec > 0
        {
            let pid_ok = match get("WATCHDOG_PID").and_then(|v| v.trim().parse::<u32>().ok()) {
                None => true,
                Some(p) => p == pid,
            };
            if pid_ok {
                watchdog = WatchdogConfig {
                    enabled: true,
                    interval_us: Some((usec / 4).max(1)),
                };
            }
        }
        Self {
            socket,
            watchdog,
            status: Arc::from(""),
        }
    }

    #[must_use]
    pub fn noop() -> Self {
        Self {
            socket: None,
            watchdog: WatchdogConfig::default(),
            status: Arc::from(""),
        }
    }

    pub fn notifier(&self) -> Notifier {
        Notifier {
            socket: self.socket.clone(),
            watchdog: self.watchdog,
            send_failed: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Sends one datagram per notification. Cloneable and safe to call from any thread.
#[derive(Clone, Debug)]
pub struct Notifier {
    socket: Option<NotifySocket>,
    watchdog: WatchdogConfig,
    send_failed: Arc<AtomicBool>,
}

impl Notifier {
    pub fn noop() -> Self {
        Self {
            socket: None,
            watchdog: WatchdogConfig::default(),
            send_failed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn watchdog(&self) -> WatchdogConfig {
        self.watchdog
    }

    pub fn ready(&self) {
        self.send("READY=1");
    }

    pub fn watchdog_ping(&self) {
        if self.watchdog.enabled {
            self.send("WATCHDOG=1");
        }
    }

    pub fn stopping(&self) {
        self.send("STOPPING=1");
    }

    pub fn status(&self, text: &str) {
        // Never send a newline inside a key=value line.
        let clean: String = text
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        self.send(&format!("STATUS={clean}"));
    }

    fn send(&self, line: &str) {
        let Some(socket) = &self.socket else { return };
        let addr = match socket.addr() {
            Ok(a) => a,
            Err(e) => {
                tracing::debug!(error = %e, "notify socket address is invalid");
                return;
            }
        };
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        let sent = UnixDatagram::unbound().and_then(|s| s.send_to_addr(buf.as_bytes(), &addr));
        if let Err(e) = sent
            && !self.send_failed.swap(true, Ordering::Relaxed)
        {
            tracing::debug!(error = %e, "sd_notify datagram failed; notifications disabled");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parse_accepts_paths_and_abstract_names_only() {
        assert_eq!(
            NotifySocket::parse("/run/systemd/notify"),
            Some(NotifySocket::Path(PathBuf::from("/run/systemd/notify")))
        );
        assert_eq!(
            NotifySocket::parse("@gorca-notify"),
            Some(NotifySocket::Abstract("gorca-notify".to_owned()))
        );
        assert_eq!(NotifySocket::parse(""), None);
        assert_eq!(NotifySocket::parse("@"), None);
        assert_eq!(NotifySocket::parse("relative.sock"), None);
    }

    #[test]
    fn watchdog_honors_usec_pid_and_factor_four() {
        let get = |map: &[(&str, &str)]| {
            let map: std::collections::HashMap<String, String> = map
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |k: &str| map.get(k).cloned()
        };
        let c = NotifyConfig::from_env(&get(&[("WATCHDOG_USEC", "2000000")]), 100);
        assert_eq!(
            c.watchdog,
            WatchdogConfig {
                enabled: true,
                interval_us: Some(500_000)
            }
        );
        let c = NotifyConfig::from_env(
            &get(&[("WATCHDOG_USEC", "2000000"), ("WATCHDOG_PID", "42")]),
            100,
        );
        assert!(!c.watchdog.enabled);
        let c = NotifyConfig::from_env(
            &get(&[("WATCHDOG_USEC", "2000000"), ("WATCHDOG_PID", "100")]),
            100,
        );
        assert!(c.watchdog.enabled);
        let c = NotifyConfig::from_env(&get(&[("WATCHDOG_USEC", "0")]), 100);
        assert!(!c.watchdog.enabled);
    }

    #[test]
    fn sends_the_expected_lines_to_a_filesystem_socket() {
        let dir = std::env::temp_dir().join(format!("gorca-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notify.sock");
        let recv = UnixDatagram::bind(&path).unwrap();
        recv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let cfg = NotifyConfig {
            socket: Some(NotifySocket::Path(path.clone())),
            watchdog: WatchdogConfig {
                enabled: true,
                interval_us: Some(500_000),
            },
            status: Arc::from(""),
        };
        let n = cfg.notifier();
        n.ready();
        n.watchdog_ping();
        n.status("safe mode");
        n.stopping();
        n.status("line\nbreak");
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        for _ in 0..5 {
            let len = recv.recv(&mut buf).unwrap();
            got.push(String::from_utf8_lossy(&buf[..len]).trim_end().to_owned());
        }
        assert_eq!(
            got,
            [
                "READY=1",
                "WATCHDOG=1",
                "STATUS=safe mode",
                "STOPPING=1",
                "STATUS=line break"
            ]
        );
        // No watchdog configured: WATCHDOG=1 is not sent.
        let quiet = Notifier {
            socket: Some(NotifySocket::Path(path.clone())),
            watchdog: WatchdogConfig::default(),
            send_failed: Arc::new(AtomicBool::new(false)),
        };
        quiet.watchdog_ping();
        assert!(recv.recv(&mut buf).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_socket_nothing_is_sent_and_nothing_fails() {
        let n = NotifyConfig::noop().notifier();
        n.ready();
        n.watchdog_ping();
        n.stopping();
        n.status("ignored");
    }
}
