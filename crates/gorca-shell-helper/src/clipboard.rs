// SPDX-License-Identifier: GPL-3.0-or-later
//! Clipboard access through `org.gorca.ShellHelper` v4 (`SetClipboardText`, `GetClipboardText`,
//! `ClipboardOwnerChanged`; ADR-0034 section 2.6).
//!
//! Additive to the v3 pointer and activation clients: the helper's `clipboard` capability is
//! opt-in, UTF-8 text is bounded to [`MAX_CLIPBOARD_BYTES`], the locked session refuses, and no
//! clipboard content is logged. Every method verifies MI-7 (the helper owner must be the owner of
//! `org.gnome.Shell`) and addresses only the verified unique name; replies and signals from any
//! other sender are rejected. Every step is bounded by the caller's [`Deadline`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use gorca_dbus::{DbusError, call_method};
use gorca_rt::Deadline;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;

use crate::client::RATE_RETRY;
use crate::wire::{HELPER_INTERFACE, HELPER_NAME, HELPER_PATH, SHELL_NAME};

/// D-Bus method of the helper (helper v4).
pub const SET_CLIPBOARD_METHOD: &str = "SetClipboardText";
/// D-Bus method of the helper (helper v4).
pub const GET_CLIPBOARD_METHOD: &str = "GetClipboardText";
/// Content-free signal emitted when the CLIPBOARD selection owner changes (helper v4).
pub const CLIPBOARD_OWNER_CHANGED: &str = "ClipboardOwnerChanged";
/// UTF-8 call-size limit of both clipboard methods (4 MiB, ADR-0034 section 2.6).
pub const MAX_CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;
/// Bound of the owner lookup steps (`GetNameOwner`) when the caller's deadline is longer.
const OWNER_STEP: Duration = Duration::from_millis(500);
/// Maximum signals queued for an owner-change watcher.
const WATCH_QUEUE: usize = 16;

/// A verified unique bus name.
type Owner = Arc<str>;

/// Why a clipboard call or watcher failed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ClipboardError {
    #[error("caller is not allowed to use the clipboard")]
    Denied,
    #[error("session is locked")]
    Locked,
    #[error("helper rate limit exceeded")]
    RateLimited,
    #[error("clipboard is busy: {0}")]
    Busy(String),
    #[error("bad clipboard request: {0}")]
    BadArgs(String),
    #[error("clipboard text is too large: {0}")]
    TooLarge(String),
    #[error("helper is unavailable: {0}")]
    Unavailable(String),
    #[error("helper does not support clipboard access")]
    Unsupported,
    #[error("clipboard call exceeded its deadline")]
    Timeout,
    #[error("clipboard call failed: {0}")]
    Failed(String),
}

/// Client of the helper v4 clipboard methods. Cheap to create around a session-bus connection; it
/// keeps no state, so the MI-7 owner check runs on every call.
#[derive(Clone, Debug)]
pub struct ClipboardClient {
    conn: zbus::Connection,
}

impl ClipboardClient {
    pub fn new(conn: zbus::Connection) -> Self {
        Self { conn }
    }

    /// Put `text` on the CLIPBOARD selection (`SetClipboardText`). Strings above
    /// [`MAX_CLIPBOARD_BYTES`] fail locally with [`ClipboardError::TooLarge`] and are never sent
    /// (no partial write). Retries once after [`RATE_RETRY`] on a helper rate-limit reply.
    pub async fn set_text(&self, text: &str, deadline: Deadline) -> Result<(), ClipboardError> {
        check_size(text.len())?;
        let first = self.set_once(text, deadline).await;
        if !matches!(first, Err(ClipboardError::RateLimited)) {
            return first;
        }
        retry_pause(deadline).await?;
        self.set_once(text, deadline).await
    }

    /// Read UTF-8 text from the CLIPBOARD selection (`GetClipboardText`); an empty clipboard is
    /// `Ok("")`. A helper reply over [`MAX_CLIPBOARD_BYTES`] fails with
    /// [`ClipboardError::TooLarge`]. Retries once after [`RATE_RETRY`] on a rate-limit reply.
    pub async fn get_text(&self, deadline: Deadline) -> Result<String, ClipboardError> {
        let first = self.get_once(deadline).await;
        if !matches!(first, Err(ClipboardError::RateLimited)) {
            return first;
        }
        retry_pause(deadline).await?;
        self.get_once(deadline).await
    }

    /// Subscribe to the content-free `ClipboardOwnerChanged` signal from the verified helper.
    ///
    /// The match rule is installed before the MI-7 owner lookup, so an owner change between the
    /// two is queued rather than missed. Signals from any sender other than the verified helper
    /// are ignored by [`ClipboardOwnerWatch::next`]. On a helper v3 (no clipboard signal) the
    /// watcher simply never resolves.
    pub async fn subscribe_owner_changed(
        &self,
        deadline: Deadline,
    ) -> Result<ClipboardOwnerWatch, ClipboardError> {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(HELPER_INTERFACE)
            .and_then(|b| b.member(CLIPBOARD_OWNER_CHANGED))
            .and_then(|b| b.path(HELPER_PATH))
            .map(zbus::match_rule::Builder::build)
            .map_err(|e| ClipboardError::Failed(format!("bad signal match rule: {e}")))?;
        let stream = gorca_dbus::with_deadline(
            deadline,
            zbus::MessageStream::for_match_rule(rule, &self.conn, Some(WATCH_QUEUE)),
        )
        .await
        .map_err(|e| map_dbus_error(&e))?;
        let dest = verified_owner(&self.conn, deadline).await?;
        Ok(ClipboardOwnerWatch { stream, dest })
    }

    async fn set_once(&self, text: &str, deadline: Deadline) -> Result<(), ClipboardError> {
        let dest = verified_owner(&self.conn, deadline).await?;
        let msg = call_method(
            &self.conn,
            deadline,
            &dest,
            HELPER_PATH,
            HELPER_INTERFACE,
            SET_CLIPBOARD_METHOD,
            &(text,),
        )
        .await
        .map_err(|e| map_dbus_error(&e))?;
        if !from(&msg, &dest) {
            return Err(ClipboardError::Failed(
                "reply from an unexpected sender".to_owned(),
            ));
        }
        msg.body()
            .deserialize::<()>()
            .map_err(|e| ClipboardError::Failed(format!("bad reply: {e}")))
    }

    async fn get_once(&self, deadline: Deadline) -> Result<String, ClipboardError> {
        let dest = verified_owner(&self.conn, deadline).await?;
        let msg = call_method(
            &self.conn,
            deadline,
            &dest,
            HELPER_PATH,
            HELPER_INTERFACE,
            GET_CLIPBOARD_METHOD,
            &(),
        )
        .await
        .map_err(|e| map_dbus_error(&e))?;
        if !from(&msg, &dest) {
            return Err(ClipboardError::Failed(
                "reply from an unexpected sender".to_owned(),
            ));
        }
        let text: String = msg
            .body()
            .deserialize()
            .map_err(|e| ClipboardError::Failed(format!("bad reply: {e}")))?;
        check_size(text.len())?;
        Ok(text)
    }
}

fn check_size(bytes: usize) -> Result<(), ClipboardError> {
    if bytes > MAX_CLIPBOARD_BYTES {
        Err(ClipboardError::TooLarge(format!(
            "{bytes} bytes exceeds the {MAX_CLIPBOARD_BYTES} byte limit"
        )))
    } else {
        Ok(())
    }
}

async fn retry_pause(deadline: Deadline) -> Result<(), ClipboardError> {
    let now = Instant::now();
    if deadline.expired(now) {
        return Err(ClipboardError::Timeout);
    }
    gorca_rt::with_deadline(deadline, tokio::time::sleep(RATE_RETRY))
        .await
        .map_err(|_| ClipboardError::Timeout)
}

/// A live subscription to the helper's content-free `ClipboardOwnerChanged` signal.
pub struct ClipboardOwnerWatch {
    stream: zbus::MessageStream,
    dest: Owner,
}

impl std::fmt::Debug for ClipboardOwnerWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardOwnerWatch")
            .field("dest", &self.dest)
            .finish_non_exhaustive()
    }
}

impl ClipboardOwnerWatch {
    /// Wait for the next owner-change signal from the verified helper. Returns `None` when the
    /// signal stream closes (the session bus went away). Signals from any other sender are
    /// ignored.
    pub async fn next(&mut self) -> Option<ClipboardOwnerChanged> {
        loop {
            match self.stream.next().await? {
                Ok(msg) => {
                    if from(&msg, &self.dest) {
                        return Some(ClipboardOwnerChanged);
                    }
                }
                Err(_) => return None,
            }
        }
    }
}

/// Marker returned by [`ClipboardOwnerWatch::next`] (the signal carries no payload).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ClipboardOwnerChanged;

/// MI-7: the helper's owner must equal the owner of `org.gnome.Shell`. Returns the verified
/// unique name to address, never the well-known name.
async fn verified_owner(
    conn: &zbus::Connection,
    deadline: Deadline,
) -> Result<Owner, ClipboardError> {
    let dbus = gorca_dbus::with_deadline(deadline, DBusProxy::new(conn))
        .await
        .map_err(|e| map_dbus_error(&e))?;
    let helper = owner_of(&dbus, HELPER_NAME, deadline).await?;
    let shell = owner_of(&dbus, SHELL_NAME, deadline).await?;
    match (helper, shell) {
        (Some(h), Some(s)) if h == s => Ok(h),
        (None, _) => Err(ClipboardError::Unavailable(
            "org.gorca.ShellHelper is not owned".to_owned(),
        )),
        (Some(_), None) => Err(ClipboardError::Unavailable(
            "org.gnome.Shell is not owned".to_owned(),
        )),
        (Some(_), Some(_)) => Err(ClipboardError::Unavailable(
            "org.gorca.ShellHelper owner is not the Shell".to_owned(),
        )),
    }
}

async fn owner_of(
    dbus: &DBusProxy<'static>,
    name: &'static str,
    deadline: Deadline,
) -> Result<Option<Owner>, ClipboardError> {
    let bus: BusName<'_> = BusName::try_from(name)
        .map_err(|e| ClipboardError::Failed(format!("bad bus name {name}: {e}")))?;
    let step = Deadline(deadline.0.min(Instant::now() + OWNER_STEP));
    match gorca_rt::with_deadline(step, dbus.get_name_owner(bus)).await {
        Ok(Ok(o)) => Ok(Some(Arc::from(o.as_str()))),
        // NameHasNoOwner and similar: treat as "not owned" so the caller gets Unavailable.
        Ok(Err(_)) => Ok(None),
        Err(_) => Err(ClipboardError::Timeout),
    }
}

/// The reply or signal came from the verified unique name.
fn from(m: &zbus::Message, dest: &str) -> bool {
    m.header().sender().is_some_and(|s| s.as_str() == dest)
}

fn map_dbus_error(e: &DbusError) -> ClipboardError {
    match e {
        DbusError::Timeout => ClipboardError::Timeout,
        DbusError::Zbus(zbus::Error::MethodError(name, desc, _)) => {
            map_remote_error(name.as_str(), desc.as_deref().unwrap_or(""))
        }
        DbusError::Zbus(other) => ClipboardError::Failed(other.to_string()),
    }
}

/// Map a helper error name and message to [`ClipboardError`]. `Error.Failed` carries a machine
/// prefix (`locked:` `rate:` `bad-args:` `busy:` `disabled:` `too-large:`).
fn map_remote_error(name: &str, msg: &str) -> ClipboardError {
    if name == "org.gorca.ShellHelper.Error.AccessDenied" {
        return ClipboardError::Denied;
    }
    if name == "org.gorca.ShellHelper.Error.Failed" {
        return match msg.split_once(':') {
            Some(("locked", _)) => ClipboardError::Locked,
            Some(("rate", _)) => ClipboardError::RateLimited,
            Some(("bad-args", rest)) => ClipboardError::BadArgs(rest.trim_start().to_owned()),
            Some(("busy", rest)) => ClipboardError::Busy(rest.trim_start().to_owned()),
            Some(("too-large", rest)) => ClipboardError::TooLarge(rest.trim_start().to_owned()),
            Some(("disabled", rest)) => ClipboardError::Unavailable(rest.trim_start().to_owned()),
            Some(_) | None => ClipboardError::Failed(msg.to_owned()),
        };
    }
    match name {
        "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownObject" => ClipboardError::Unsupported,
        "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.ServiceUnknown" => {
            ClipboardError::Unavailable("helper is not on the bus".to_owned())
        }
        other => ClipboardError::Failed(format!("{other}: {msg}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_errors_map_by_prefix_and_name() {
        let f = "org.gorca.ShellHelper.Error.Failed";
        assert_eq!(
            map_remote_error("org.gorca.ShellHelper.Error.AccessDenied", "no"),
            ClipboardError::Denied
        );
        assert_eq!(
            map_remote_error(f, "locked: session is locked"),
            ClipboardError::Locked
        );
        assert_eq!(
            map_remote_error(f, "rate: slow down"),
            ClipboardError::RateLimited
        );
        assert_eq!(
            map_remote_error(f, "busy: clipboard read timed out"),
            ClipboardError::Busy("clipboard read timed out".to_owned())
        );
        assert_eq!(
            map_remote_error(f, "too-large: text is 4194305 bytes; limit is 4194304"),
            ClipboardError::TooLarge("text is 4194305 bytes; limit is 4194304".to_owned())
        );
        assert_eq!(
            map_remote_error(f, "bad-args: text must be a string"),
            ClipboardError::BadArgs("text must be a string".to_owned())
        );
        assert_eq!(
            map_remote_error(f, "disabled: helper is shutting down"),
            ClipboardError::Unavailable("helper is shutting down".to_owned())
        );
        assert!(matches!(
            map_remote_error(f, "something else"),
            ClipboardError::Failed(_)
        ));
        assert_eq!(
            map_remote_error("org.freedesktop.DBus.Error.UnknownMethod", "x"),
            ClipboardError::Unsupported
        );
        assert!(matches!(
            map_remote_error("org.freedesktop.DBus.Error.ServiceUnknown", "x"),
            ClipboardError::Unavailable(_)
        ));
    }

    #[test]
    fn size_limit_is_inclusive_and_utf8_bytes_are_counted_by_the_caller() {
        assert!(check_size(0).is_ok());
        assert!(check_size(MAX_CLIPBOARD_BYTES).is_ok());
        assert!(matches!(
            check_size(MAX_CLIPBOARD_BYTES + 1),
            Err(ClipboardError::TooLarge(_))
        ));
        // Rust `str::len` is the UTF-8 byte length, matching the helper's TextEncoder check.
        assert_eq!("я".len(), 2);
    }
}
