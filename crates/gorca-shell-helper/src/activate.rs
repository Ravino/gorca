// SPDX-License-Identifier: GPL-3.0-or-later
//! Application activation through `org.gorca.ShellHelper` v3 (`ActivateApp`, M14 P-13).
//!
//! The helper launches an application through `Shell.AppSystem` (the only path that gets a
//! Wayland activation token) or raises an existing window with `Main.activateWindow`, and
//! forwards an optional settings page to the running GApplication. This module is the Rust
//! client: it verifies MI-7 (the helper owner must be the owner of `org.gnome.Shell`) on every
//! call, maps helper errors and bounds every step with the caller's [`Deadline`].
//!
//! Deliberately independent of the pointer actor: activation is used by `gorca settings` and the
//! `settings.open` command, not by the pointer input lane.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_dbus::{DbusError, call_method};
use gorca_rt::Deadline;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::zvariant::OwnedValue;

use crate::client::RATE_RETRY;
use crate::wire::{HELPER_INTERFACE, HELPER_NAME, HELPER_PATH, SHELL_NAME};

/// Desktop file id of the gorca settings application (S-6).
pub const SETTINGS_DESKTOP_ID: &str = "org.gorca.Settings.desktop";
/// D-Bus method of the helper (helper v3).
pub const ACTIVATE_METHOD: &str = "ActivateApp";
/// Bound of the owner lookup steps (`GetNameOwner`) when the caller's deadline is longer.
const OWNER_STEP: Duration = Duration::from_millis(500);

/// A verified unique bus name.
type Owner = Arc<str>;

/// What the helper did when asked to activate an application.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ActivationAction {
    /// An existing window was raised and focused.
    Raised,
    /// The application was asked to launch through `Shell.AppSystem`; the window appears shortly.
    Launched,
}

/// What happened to the optional page argument.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PageDelivery {
    /// No page was requested.
    None,
    /// A second invocation was spawned immediately (the application already had a window).
    Sent,
    /// The helper is waiting for the launched window, then spawns the second invocation.
    Scheduled,
    /// Spawning the forwarding invocation failed; the application itself was still activated.
    Failed,
}

/// Result of one `ActivateApp` call.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ActivationOutcome {
    pub action: ActivationAction,
    /// The raised window id (Meta window id), `None` for a fresh launch.
    pub window: Option<u64>,
    pub page: PageDelivery,
}

/// Why an activation call failed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ActivationError {
    #[error("caller is not allowed to activate applications")]
    Denied,
    #[error("session is locked")]
    Locked,
    #[error("helper rate limit exceeded")]
    RateLimited,
    #[error("application is not available: {0}")]
    NoApp(String),
    #[error("bad activation request: {0}")]
    BadArgs(String),
    #[error("helper is unavailable: {0}")]
    Unavailable(String),
    #[error("helper does not support application activation")]
    Unsupported,
    #[error("activation call exceeded its deadline")]
    Timeout,
    #[error("activation failed: {0}")]
    Failed(String),
}

/// Client of the activation method. Cheap to create around a session-bus connection; it keeps
/// no state, so the MI-7 owner check runs on every call.
#[derive(Clone, Debug)]
pub struct ActivationClient {
    conn: zbus::Connection,
}

impl ActivationClient {
    pub fn new(conn: zbus::Connection) -> Self {
        Self { conn }
    }

    /// Launch or raise `desktop_id` (a Shell.AppSystem desktop file id such as
    /// [`SETTINGS_DESKTOP_ID`]); with `page`, deliver `--page=<page>` to the running instance.
    ///
    /// Retries once after [`RATE_RETRY`] on a helper rate-limit reply (the first call of a new bus
    /// connection can hit the helper's pre-auth lookup bucket). Every step uses `deadline`.
    pub async fn activate_app(
        &self,
        desktop_id: &str,
        page: Option<&str>,
        deadline: Deadline,
    ) -> Result<ActivationOutcome, ActivationError> {
        let page = page.unwrap_or("");
        let first = self.activate_once(desktop_id, page, deadline).await;
        if !matches!(first, Err(ActivationError::RateLimited)) {
            return first;
        }
        let now = Instant::now();
        if deadline.expired(now) {
            return Err(ActivationError::Timeout);
        }
        if gorca_rt::with_deadline(deadline, tokio::time::sleep(RATE_RETRY))
            .await
            .is_err()
        {
            return Err(ActivationError::Timeout);
        }
        self.activate_once(desktop_id, page, deadline).await
    }

    async fn activate_once(
        &self,
        desktop_id: &str,
        page: &str,
        deadline: Deadline,
    ) -> Result<ActivationOutcome, ActivationError> {
        let dest = verified_owner(&self.conn, deadline).await?;
        let msg = call_method(
            &self.conn,
            deadline,
            &dest,
            HELPER_PATH,
            HELPER_INTERFACE,
            ACTIVATE_METHOD,
            &(desktop_id, page),
        )
        .await
        .map_err(|e| map_dbus_error(&e))?;
        if !from(&msg, &dest) {
            return Err(ActivationError::Unavailable(
                "reply from an unexpected sender".to_owned(),
            ));
        }
        let body: HashMap<String, OwnedValue> = msg
            .body()
            .deserialize()
            .map_err(|e| ActivationError::Failed(format!("bad reply: {e}")))?;
        decode_outcome(&body)
    }
}

/// MI-7: the helper's owner must equal the owner of `org.gnome.Shell`. Returns the verified
/// unique name to address, never the well-known name.
async fn verified_owner(
    conn: &zbus::Connection,
    deadline: Deadline,
) -> Result<Owner, ActivationError> {
    let dbus = gorca_dbus::with_deadline(deadline, DBusProxy::new(conn))
        .await
        .map_err(|e| map_dbus_error(&e))?;
    let helper = owner_of(&dbus, HELPER_NAME, deadline).await?;
    let shell = owner_of(&dbus, SHELL_NAME, deadline).await?;
    match (helper, shell) {
        (Some(h), Some(s)) if h == s => Ok(h),
        (None, _) => Err(ActivationError::Unavailable(
            "org.gorca.ShellHelper is not owned".to_owned(),
        )),
        (Some(_), None) => Err(ActivationError::Unavailable(
            "org.gnome.Shell is not owned".to_owned(),
        )),
        (Some(_), Some(_)) => Err(ActivationError::Unavailable(
            "org.gorca.ShellHelper owner is not the Shell".to_owned(),
        )),
    }
}

async fn owner_of(
    dbus: &DBusProxy<'static>,
    name: &'static str,
    deadline: Deadline,
) -> Result<Option<Owner>, ActivationError> {
    let bus: BusName<'_> = BusName::try_from(name)
        .map_err(|e| ActivationError::Failed(format!("bad bus name {name}: {e}")))?;
    let step = Deadline(deadline.0.min(Instant::now() + OWNER_STEP));
    match gorca_rt::with_deadline(step, dbus.get_name_owner(bus)).await {
        Ok(Ok(o)) => Ok(Some(Arc::from(o.as_str()))),
        // NameHasNoOwner and similar: treat as "not owned" so the caller gets Unavailable.
        Ok(Err(_)) => Ok(None),
        Err(_) => Err(ActivationError::Timeout),
    }
}

/// The reply came from the verified unique name.
fn from(m: &zbus::Message, dest: &str) -> bool {
    m.header().sender().is_some_and(|s| s.as_str() == dest)
}

fn map_dbus_error(e: &DbusError) -> ActivationError {
    match e {
        DbusError::Timeout => ActivationError::Timeout,
        DbusError::Zbus(zbus::Error::MethodError(name, desc, _)) => {
            map_remote_error(name.as_str(), desc.as_deref().unwrap_or(""))
        }
        DbusError::Zbus(other) => ActivationError::Failed(other.to_string()),
    }
}

/// Map a helper error name and message to [`ActivationError`]. `Error.Failed` carries a machine
/// prefix (`locked:` `rate:` `no-app:` `bad-args:` `disabled:`).
fn map_remote_error(name: &str, msg: &str) -> ActivationError {
    if name == "org.gorca.ShellHelper.Error.AccessDenied" {
        return ActivationError::Denied;
    }
    if name == "org.gorca.ShellHelper.Error.Failed" {
        return match msg.split_once(':') {
            Some(("locked", _)) => ActivationError::Locked,
            Some(("rate", _)) => ActivationError::RateLimited,
            Some(("no-app", rest)) => ActivationError::NoApp(rest.trim_start().to_owned()),
            Some(("bad-args", rest)) => ActivationError::BadArgs(rest.trim_start().to_owned()),
            Some(("disabled", rest)) => ActivationError::Unavailable(rest.trim_start().to_owned()),
            Some(_) | None => ActivationError::Failed(msg.to_owned()),
        };
    }
    match name {
        "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownInterface"
        | "org.freedesktop.DBus.Error.UnknownObject" => ActivationError::Unsupported,
        "org.freedesktop.DBus.Error.NameHasNoOwner"
        | "org.freedesktop.DBus.Error.ServiceUnknown" => {
            ActivationError::Unavailable("helper is not on the bus".to_owned())
        }
        other => ActivationError::Failed(format!("{other}: {msg}")),
    }
}

/// Decode the `a{sv}` reply: `action` (`raised`|`launched`), `window` (`t`, 0 = none), `page`
/// (`none`|`sent`|`scheduled`|`failed`).
#[allow(clippy::implicit_hasher)] // the reply type is zbus's default-hasher map
fn decode_outcome(
    body: &HashMap<String, OwnedValue>,
) -> Result<ActivationOutcome, ActivationError> {
    let action = match str_of(body, "action")?.as_str() {
        "raised" => ActivationAction::Raised,
        "launched" => ActivationAction::Launched,
        other => {
            return Err(ActivationError::Failed(format!(
                "unknown activation action {other:?}"
            )));
        }
    };
    let page = match str_of(body, "page")?.as_str() {
        "none" => PageDelivery::None,
        "sent" => PageDelivery::Sent,
        "scheduled" => PageDelivery::Scheduled,
        "failed" => PageDelivery::Failed,
        other => {
            return Err(ActivationError::Failed(format!(
                "unknown page state {other:?}"
            )));
        }
    };
    let window = u64_of(body, "window")?;
    Ok(ActivationOutcome {
        action,
        window: (window != 0).then_some(window),
        page,
    })
}

fn missing(key: &str) -> ActivationError {
    ActivationError::Failed(format!("reply lacks or mistypes {key:?}"))
}

fn str_of(body: &HashMap<String, OwnedValue>, key: &str) -> Result<String, ActivationError> {
    body.get(key)
        .ok_or_else(|| missing(key))?
        .downcast_ref::<&str>()
        .map(str::to_owned)
        .map_err(|_| missing(key))
}

fn u64_of(body: &HashMap<String, OwnedValue>, key: &str) -> Result<u64, ActivationError> {
    body.get(key)
        .ok_or_else(|| missing(key))?
        .downcast_ref::<u64>()
        .map_err(|_| missing(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{OwnedValue, Value};

    fn ov<'a, T: Into<Value<'a>>>(v: T) -> OwnedValue {
        OwnedValue::try_from(v.into()).unwrap()
    }

    fn reply(action: &str, window: u64, page: &str) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        m.insert("action".to_owned(), ov(action));
        m.insert("window".to_owned(), ov(window));
        m.insert("page".to_owned(), ov(page));
        m
    }

    #[test]
    fn outcome_decodes_raised_and_launched() {
        let raised = decode_outcome(&reply("raised", 42, "sent")).unwrap();
        assert_eq!(
            raised,
            ActivationOutcome {
                action: ActivationAction::Raised,
                window: Some(42),
                page: PageDelivery::Sent,
            }
        );
        let launched = decode_outcome(&reply("launched", 0, "scheduled")).unwrap();
        assert_eq!(
            launched,
            ActivationOutcome {
                action: ActivationAction::Launched,
                window: None,
                page: PageDelivery::Scheduled,
            }
        );
    }

    #[test]
    fn outcome_rejects_unknown_strings_and_missing_fields() {
        assert!(matches!(
            decode_outcome(&reply("bogus", 0, "none")),
            Err(ActivationError::Failed(_))
        ));
        assert!(matches!(
            decode_outcome(&reply("launched", 0, "bogus")),
            Err(ActivationError::Failed(_))
        ));
        let mut m = reply("launched", 0, "none");
        m.remove("window");
        assert!(matches!(
            decode_outcome(&m),
            Err(ActivationError::Failed(_))
        ));
    }

    #[test]
    fn remote_errors_map_every_prefix() {
        let failed = "org.gorca.ShellHelper.Error.Failed";
        assert_eq!(
            map_remote_error("org.gorca.ShellHelper.Error.AccessDenied", "no"),
            ActivationError::Denied
        );
        assert_eq!(
            map_remote_error(failed, "locked: session is locked"),
            ActivationError::Locked
        );
        assert_eq!(
            map_remote_error(failed, "rate: slow down"),
            ActivationError::RateLimited
        );
        assert_eq!(
            map_remote_error(failed, "no-app: missing"),
            ActivationError::NoApp("missing".to_owned())
        );
        assert_eq!(
            map_remote_error(failed, "bad-args: page"),
            ActivationError::BadArgs("page".to_owned())
        );
        assert!(matches!(
            map_remote_error(failed, "disabled: stopping"),
            ActivationError::Unavailable(_)
        ));
        assert!(matches!(
            map_remote_error(failed, "other: x"),
            ActivationError::Failed(_)
        ));
        assert_eq!(
            map_remote_error("org.freedesktop.DBus.Error.UnknownMethod", "no method"),
            ActivationError::Unsupported
        );
        assert!(matches!(
            map_remote_error("org.freedesktop.DBus.Error.NameHasNoOwner", "gone"),
            ActivationError::Unavailable(_)
        ));
    }

    #[test]
    fn dbus_errors_map_timeout_and_transport() {
        assert_eq!(
            map_dbus_error(&DbusError::Timeout),
            ActivationError::Timeout
        );
        let msg = zbus::Message::method_call("/", "ActivateApp")
            .unwrap()
            .build(&())
            .unwrap();
        let e = DbusError::Zbus(zbus::Error::MethodError(
            zbus::names::ErrorName::try_from("org.freedesktop.DBus.Error.UnknownMethod")
                .unwrap()
                .into(),
            Some("no such method".to_owned()),
            msg,
        ));
        assert_eq!(map_dbus_error(&e), ActivationError::Unsupported);
    }
}
