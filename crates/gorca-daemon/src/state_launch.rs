// SPDX-License-Identifier: GPL-3.0-or-later
//! Launching and raising `gorca-settings` (ADR-0011 §2.7, P-13): the `gorca settings` command
//! and the Reader's `settings.open` command share this path. The ShellHelper (`ActivateApp`,
//! v3) is preferred because it gives the window an activation token and raises an existing
//! window; when the helper is absent, disabled or fails, the binary is spawned directly with
//! any `XDG_ACTIVATION_TOKEN` inherited from the environment. A requested page is forwarded as
//! `--page=<page>`.

use std::process::Stdio;
use std::time::Instant;

use gorca_rt::Deadline;

/// Desktop file id of the settings application.
pub const SETTINGS_DESKTOP_ID: &str = gorca_shell_helper::SETTINGS_DESKTOP_ID;
/// Binary the fallback spawn starts (tests pass `GORCA_SETTINGS_BIN` through `main`).
pub const SETTINGS_BIN: &str = "gorca-settings";

/// How the settings window was launched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchOutcome {
    /// The ShellHelper launched or raised the application.
    Activated(gorca_shell_helper::ActivationOutcome),
    /// The helper could not be used; the binary was spawned directly.
    Spawned,
}

/// Bound one launch attempt; the helper path uses the caller's remaining time.
pub fn launch_deadline() -> Deadline {
    Deadline(Instant::now() + std::time::Duration::from_secs(5))
}

/// Normalize a page argument: short ASCII identifiers only (`[a-z0-9_-]`). Returns `None` for
/// an empty or invalid page.
pub fn clean_page(page: Option<&str>) -> Option<String> {
    let p = page?.trim();
    if p.is_empty() || p.len() > 32 {
        return None;
    }
    if !p
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(p.to_owned())
}

/// Launch or raise the settings application. Prefers the ShellHelper over `session_address`;
/// falls back to a plain spawn of `gorca-settings`. Never blocks beyond `deadline` for the
/// helper; the spawn itself is non-blocking.
pub async fn launch_settings(
    session_address: Option<&str>,
    page: Option<&str>,
    settings_bin: Option<&std::path::Path>,
    deadline: Deadline,
) -> Result<LaunchOutcome, String> {
    let page = clean_page(page);
    if let Some(address) = session_address
        && let Ok(builder) = zbus::connection::Builder::address(address)
    {
        let conn =
            gorca_rt::with_deadline(deadline, builder.max_queued(gorca_dbus::MAX_QUEUED).build())
                .await;
        if let Ok(Ok(conn)) = conn {
            let client = gorca_shell_helper::ActivationClient::new(conn);
            match client
                .activate_app(SETTINGS_DESKTOP_ID, page.as_deref(), deadline)
                .await
            {
                Ok(outcome) => return Ok(LaunchOutcome::Activated(outcome)),
                Err(e) => {
                    tracing::info!(error = %e, "settings: helper activation unavailable; spawning directly");
                }
            }
        }
    }
    spawn_settings(settings_bin, page.as_deref())?;
    Ok(LaunchOutcome::Spawned)
}

/// Spawn `gorca-settings` (or the resolved override at `settings_bin`), forwarding `--page=<page>`.
pub fn spawn_settings(
    settings_bin: Option<&std::path::Path>,
    page: Option<&str>,
) -> Result<(), String> {
    let bin = settings_bin.unwrap_or_else(|| std::path::Path::new(SETTINGS_BIN));
    let mut cmd = std::process::Command::new(bin);
    if let Some(p) = page {
        cmd.arg(format!("--page={p}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A launcher from a terminal has no token; one from the Shell (or a systemd unit with the
    // session environment) may have one, which the child inherits and GTK uses.
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot launch gorca-settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_page_accepts_short_identifiers_only() {
        assert_eq!(clean_page(Some("diag")), Some("diag".to_owned()));
        assert_eq!(
            clean_page(Some("speech_viewer-2")),
            Some("speech_viewer-2".to_owned())
        );
        assert_eq!(clean_page(Some("")), None);
        assert_eq!(clean_page(None), None);
        assert_eq!(clean_page(Some("../etc")), None);
        assert_eq!(clean_page(Some(&"a".repeat(33))), None);
    }
}
