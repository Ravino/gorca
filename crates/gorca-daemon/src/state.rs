// SPDX-License-Identifier: GPL-3.0-or-later
//! State directories and the supervisor session record (ADR-0013 sections 2.2 and 2.5).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Failures within this window trigger safe mode (ADR-0013 section 2.2).
pub const FAILURE_WINDOW_MS: u64 = 60_000;
/// Schema of `session.toml`.
pub const SESSION_SCHEMA: u32 = 1;

/// Resolved XDG/state directories. `None` when no base variable is known (isolated tests).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StateLayout {
    pub state_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
}

fn non_empty(get: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    get(key).filter(|s| !s.is_empty())
}

/// First colon-separated component of a systemd directory variable.
fn first_component(value: &str) -> Option<PathBuf> {
    let first = value.split(':').next().unwrap_or("").trim();
    (!first.is_empty()).then(|| PathBuf::from(first))
}

impl StateLayout {
    /// Precedence (ADR-0013 section 2): explicit flag > `STATE_DIRECTORY` > `XDG_STATE_HOME/gorca`
    /// > `HOME/.local/state/gorca`; the same for configuration and cache.
    pub fn resolve(state_flag: Option<&Path>, get: &impl Fn(&str) -> Option<String>) -> Self {
        let home = non_empty(get, "HOME").map(PathBuf::from);
        let from_env = |dir_var: &str, xdg_var: &str, home_rel: &str| {
            if let Some(dir) = non_empty(get, dir_var).and_then(|v| first_component(&v)) {
                return Some(dir);
            }
            if let Some(xdg) = non_empty(get, xdg_var) {
                return Some(PathBuf::from(xdg).join("gorca"));
            }
            home.as_ref().map(|h| h.join(home_rel))
        };
        let state_dir = state_flag
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .or_else(|| from_env("STATE_DIRECTORY", "XDG_STATE_HOME", ".local/state/gorca"));
        let config_dir = from_env(
            "CONFIGURATION_DIRECTORY",
            "XDG_CONFIG_HOME",
            ".config/gorca",
        );
        let cache_dir = from_env("CACHE_DIRECTORY", "XDG_CACHE_HOME", ".cache/gorca");
        Self {
            state_dir,
            config_dir,
            cache_dir,
        }
    }

    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }
}

/// Phase written to `session.toml`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    Running,
    Stopping,
    Stopped,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Running => "running",
            Phase::Stopping => "stopping",
            Phase::Stopped => "stopped",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "running" => Some(Phase::Running),
            "stopping" => Some(Phase::Stopping),
            "stopped" => Some(Phase::Stopped),
            _ => None,
        }
    }
}

/// Why this run is in safe mode.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SafeModeReason {
    /// Two or more failures within [`FAILURE_WINDOW_MS`].
    CrashesInWindow,
    /// The persisted flag (`gorca safe-mode on`, or sticky from an earlier crash loop).
    PersistedFlag,
    /// `--safe-mode` / `GORCA_SAFE_MODE=1` for this run only.
    ForcedByFlag,
}

impl SafeModeReason {
    pub fn name(self) -> &'static str {
        match self {
            SafeModeReason::CrashesInWindow => "crashes_in_window",
            SafeModeReason::PersistedFlag => "persisted_flag",
            SafeModeReason::ForcedByFlag => "forced_by_flag",
        }
    }
}

/// The supervisor record in `$STATE_DIRECTORY/session.toml`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionRecord {
    pub schema: u32,
    pub boot_id: String,
    pub phase: Phase,
    pub start_unix_ms: u64,
    pub safe_mode: bool,
    pub failures: Vec<u64>,
}

impl Default for SessionRecord {
    fn default() -> Self {
        Self {
            schema: SESSION_SCHEMA,
            boot_id: String::new(),
            phase: Phase::Stopped,
            start_unix_ms: 0,
            safe_mode: false,
            failures: Vec::new(),
        }
    }
}

/// Milliseconds since the Unix epoch (0 before 1970).
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `/proc/sys/kernel/random/boot_id`, trimmed; empty when unreadable.
pub fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl SessionRecord {
    /// Parse `session.toml`; a corrupt or foreign-schema file yields `None` (never fatal).
    pub fn parse(text: &str) -> Option<Self> {
        let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
        let schema = doc.get("schema")?.as_integer()?;
        if schema != i64::from(SESSION_SCHEMA) {
            return None;
        }
        let boot_id = doc
            .get("boot_id")
            .and_then(|i| i.as_str())
            .unwrap_or("")
            .to_owned();
        let phase = Phase::parse(doc.get("phase").and_then(|i| i.as_str())?)?;
        let start_unix_ms = u64::try_from(doc.get("start_unix_ms")?.as_integer()?).ok()?;
        let safe_mode = doc
            .get("safe_mode")
            .and_then(toml_edit::Item::as_bool)
            .unwrap_or(false);
        let failures = doc
            .get("failures")
            .and_then(|i| i.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(toml_edit::Value::as_integer)
                    .filter_map(|v| u64::try_from(v).ok())
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            schema: SESSION_SCHEMA,
            boot_id,
            phase,
            start_unix_ms,
            safe_mode,
            failures,
        })
    }

    /// Render the record as TOML.
    pub fn render(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "schema = {}", self.schema);
        let _ = writeln!(out, "boot_id = {}", toml_string(&self.boot_id));
        let _ = writeln!(out, "phase = {}", toml_string(self.phase.name()));
        let _ = writeln!(out, "start_unix_ms = {}", self.start_unix_ms);
        let _ = writeln!(out, "safe_mode = {}", self.safe_mode);
        out.push_str("failures = [");
        for (i, f) in self.failures.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{f}");
        }
        out.push_str("]\n");
        out
    }

    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        Self::parse(&text)
    }
}

/// Atomic private file write: temp next to the target, fsync, rename, fsync directory.
pub fn write_private_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent()
            && let Ok(d) = std::fs::File::open(dir)
        {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Plain UTF-8 write used by the safe-mode CLI (no temp when the daemon is stopped); still
/// private (0600) and atomic.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    write_private_atomic(path, text)
}

/// Whether any crash report in `state_dir/crash` is newer than `since_ms` (any report when the
/// timestamp is unusable). Used to pick "after an error; report saved" over "restarted".
pub fn crash_report_since(state_dir: &Path, since_ms: u64) -> bool {
    let dir = state_dir.join("crash");
    let since_secs = since_ms / 1000;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("report-")
            || !std::path::Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
        {
            continue;
        }
        let Ok(meta) = ent.metadata() else { continue };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(d) = modified.duration_since(UNIX_EPOCH) else {
            continue;
        };
        if d.as_secs().saturating_add(2) >= since_secs {
            return true;
        }
    }
    false
}

/// The result of the startup state machine (ADR-0013 section 2.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartupState {
    /// Effective safe mode of this run.
    pub safe_mode: bool,
    pub reason: Option<SafeModeReason>,
    /// The previous run ended without writing `stopping`/`stopped` on the same boot.
    pub unclean: bool,
    /// A crash report exists for the previous run.
    pub report_written: bool,
    pub record: SessionRecord,
}

/// A live session record owned by the daemon.
#[derive(Clone, Debug)]
pub struct Session {
    /// `None`: state directory disabled (isolated tests); nothing is written.
    pub path: Option<PathBuf>,
    pub record: SessionRecord,
}

impl Session {
    /// Resolve the previous session, update the failure window and write `phase = running`.
    pub fn start(
        layout: &StateLayout,
        forced_safe_mode: bool,
        now_ms: u64,
        current_boot: &str,
    ) -> (Self, StartupState) {
        let path = layout.state_dir.as_ref().map(|d| d.join("session.toml"));
        let previous = path.as_deref().and_then(SessionRecord::load);
        if path.is_some() && previous.is_none() {
            // Missing or corrupt: a fresh record, never fatal.
            if let Some(p) = &path
                && p.exists()
            {
                tracing::warn!(path = %p.display(), "session.toml is unreadable or corrupt; starting fresh");
            }
        }
        let prev = previous.unwrap_or_default();
        let same_boot = !prev.boot_id.is_empty() && prev.boot_id == current_boot;
        let unclean = same_boot && prev.phase == Phase::Running;
        let mut failures = if same_boot {
            prev.failures.clone()
        } else {
            Vec::new()
        };
        if unclean {
            failures.push(prev.start_unix_ms);
        }
        let cutoff = now_ms.saturating_sub(FAILURE_WINDOW_MS);
        failures.retain(|t| *t > cutoff);
        let crashes = failures.len() >= 2;
        let persisted = prev.safe_mode || crashes;
        let safe_mode = forced_safe_mode || persisted;
        let reason = if crashes {
            Some(SafeModeReason::CrashesInWindow)
        } else if persisted {
            Some(SafeModeReason::PersistedFlag)
        } else if forced_safe_mode {
            Some(SafeModeReason::ForcedByFlag)
        } else {
            None
        };
        let report_written = unclean
            && layout
                .state_dir
                .as_deref()
                .is_some_and(|d| crash_report_since(d, prev.start_unix_ms));
        let record = SessionRecord {
            schema: SESSION_SCHEMA,
            boot_id: current_boot.to_owned(),
            phase: Phase::Running,
            start_unix_ms: now_ms,
            safe_mode: persisted,
            failures,
        };
        let session = Self {
            path,
            record: record.clone(),
        };
        session.persist();
        (
            session,
            StartupState {
                safe_mode,
                reason,
                unclean,
                report_written,
                record,
            },
        )
    }

    /// Write the current record; IO errors are logged, never fatal.
    pub fn persist(&self) {
        let Some(path) = &self.path else { return };
        if let Err(e) = write_private_atomic(path, &self.record.render()) {
            tracing::warn!(error = %e, path = %path.display(), "cannot write session.toml");
        }
    }

    pub fn set_phase(&mut self, phase: Phase) {
        // Leaving `running`: pick up a safe-mode flag changed by `gorca safe-mode on|off`
        // while this daemon was alive, so a clean stop never writes back a stale flag
        // (ADR-0013 §2.5: the marker is sticky until cleared explicitly).
        if phase != Phase::Running {
            self.reload_external();
        }
        self.record.phase = phase;
        self.persist();
    }

    /// Merge the external `safe_mode`/`failures` fields of `session.toml` into this live
    /// record (the CLI writes them while the daemon runs).
    fn reload_external(&mut self) {
        let Some(path) = &self.path else { return };
        let Some(ext) = SessionRecord::load(path) else {
            return;
        };
        self.record.safe_mode = ext.safe_mode;
        self.record.failures = ext.failures;
    }

    /// Clear the safe-mode flag and the failure window (explicit leave), keeping the phase.
    pub fn clear_safe_mode(&mut self) {
        self.record.safe_mode = false;
        self.record.failures.clear();
        self.persist();
    }

    /// Clean stop: pick up a flag changed by `gorca safe-mode on|off` while we ran, then write
    /// `stopped`.
    pub fn finish_clean(&mut self) {
        self.reload_external();
        self.set_phase(Phase::Stopped);
    }
}

/// `gorca safe-mode status|on|off` on the session file.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SafeModeCmd {
    Status,
    On,
    Off,
}

/// Result of a safe-mode CLI action: the text to print and whether the daemon should be
/// (re)started by the caller (only `Off` when a persisted flag was cleared).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafeModeOutcome {
    pub text: String,
    pub ok: bool,
    pub restart: bool,
}

pub fn run_safe_mode_cmd(
    cmd: SafeModeCmd,
    layout: &StateLayout,
    current_boot: &str,
    now_ms: u64,
) -> SafeModeOutcome {
    let Some(dir) = layout.state_dir.as_ref() else {
        return SafeModeOutcome {
            text: "gorca: no state directory is known\n".to_owned(),
            ok: false,
            restart: false,
        };
    };
    let path = dir.join("session.toml");
    let mut rec = SessionRecord::load(&path).unwrap_or_else(|| SessionRecord {
        schema: SESSION_SCHEMA,
        boot_id: current_boot.to_owned(),
        phase: Phase::Stopped,
        start_unix_ms: now_ms,
        safe_mode: false,
        failures: Vec::new(),
    });
    match cmd {
        SafeModeCmd::Status => {
            let cutoff = now_ms.saturating_sub(FAILURE_WINDOW_MS);
            let recent = rec.failures.iter().filter(|t| **t > cutoff).count();
            let state = if rec.safe_mode { "on" } else { "off" };
            let reason = if recent >= 2 {
                " (crashes in the last 60 s)"
            } else if rec.safe_mode {
                " (persisted flag)"
            } else {
                ""
            };
            SafeModeOutcome {
                text: format!("safe mode: {state}{reason}\n"),
                ok: true,
                restart: false,
            }
        }
        SafeModeCmd::On => {
            rec.safe_mode = true;
            if rec.boot_id.is_empty() {
                current_boot.clone_into(&mut rec.boot_id);
            }
            match write_private(&path, &rec.render()) {
                Ok(()) => SafeModeOutcome {
                    text: "safe mode: on (takes effect on the next start)\n".to_owned(),
                    ok: true,
                    restart: false,
                },
                Err(e) => SafeModeOutcome {
                    text: format!("gorca: cannot write {}: {e}\n", path.display()),
                    ok: false,
                    restart: false,
                },
            }
        }
        SafeModeCmd::Off => {
            rec.safe_mode = false;
            rec.failures.clear();
            match write_private(&path, &rec.render()) {
                Ok(()) => SafeModeOutcome {
                    text: "safe mode: off\n".to_owned(),
                    ok: true,
                    restart: true,
                },
                Err(e) => SafeModeOutcome {
                    text: format!("gorca: cannot write {}: {e}\n", path.display()),
                    ok: false,
                    restart: false,
                },
            }
        }
    }
}

/// Safe-mode CLI using the live boot id and clock.
pub fn safe_mode_cmd(cmd: SafeModeCmd, layout: &StateLayout) -> SafeModeOutcome {
    let boot = boot_id();
    run_safe_mode_cmd(cmd, layout, &boot, now_unix_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn state_layout_priority_matrix() {
        let all = env(&[
            ("STATE_DIRECTORY", "/sd:/other"),
            ("XDG_STATE_HOME", "/xdg-state"),
            ("HOME", "/home/u"),
            ("CONFIGURATION_DIRECTORY", "/cfg"),
            ("XDG_CONFIG_HOME", "/xdg-config"),
            ("CACHE_DIRECTORY", "/cache"),
            ("XDG_CACHE_HOME", "/xdg-cache"),
        ]);
        let l = StateLayout::resolve(Some(Path::new("/flag")), &all);
        assert_eq!(l.state_dir(), Some(Path::new("/flag")));
        assert_eq!(l.config_dir.as_deref(), Some(Path::new("/cfg")));
        assert_eq!(l.cache_dir.as_deref(), Some(Path::new("/cache")));

        let none_flag = StateLayout::resolve(None, &all);
        assert_eq!(none_flag.state_dir(), Some(Path::new("/sd")));

        let xdg = env(&[
            ("XDG_STATE_HOME", "/xdg-state"),
            ("XDG_CONFIG_HOME", "/xdg-config"),
            ("XDG_CACHE_HOME", "/xdg-cache"),
            ("HOME", "/home/u"),
        ]);
        let l = StateLayout::resolve(None, &xdg);
        assert_eq!(l.state_dir(), Some(Path::new("/xdg-state/gorca")));
        assert_eq!(
            l.config_dir.as_deref(),
            Some(Path::new("/xdg-config/gorca"))
        );
        assert_eq!(l.cache_dir.as_deref(), Some(Path::new("/xdg-cache/gorca")));

        let home = env(&[("HOME", "/home/u")]);
        let l = StateLayout::resolve(None, &home);
        assert_eq!(l.state_dir(), Some(Path::new("/home/u/.local/state/gorca")));
        assert_eq!(
            l.config_dir.as_deref(),
            Some(Path::new("/home/u/.config/gorca"))
        );
        assert_eq!(
            l.cache_dir.as_deref(),
            Some(Path::new("/home/u/.cache/gorca"))
        );

        let empty = env(&[]);
        let l = StateLayout::resolve(None, &empty);
        assert_eq!(l, StateLayout::default());
    }

    #[test]
    fn session_round_trips_and_corrupt_files_are_fresh() {
        let r = SessionRecord {
            schema: 1,
            boot_id: "boot-1".to_owned(),
            phase: Phase::Running,
            start_unix_ms: 1234,
            safe_mode: true,
            failures: vec![10, 20],
        };
        assert_eq!(SessionRecord::parse(&r.render()), Some(r));
        assert_eq!(SessionRecord::parse("not toml"), None);
        assert_eq!(SessionRecord::parse("schema = 2\n"), None);
    }

    #[test]
    fn two_failures_in_the_window_enter_safe_mode_and_prune_old_ones() {
        let dir = std::env::temp_dir().join(format!("gorca-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = StateLayout {
            state_dir: Some(dir.clone()),
            ..StateLayout::default()
        };
        // First run starts clean, phase running.
        let (s, st) = Session::start(&layout, false, 100_000, "boot-a");
        assert!(!st.safe_mode && !st.unclean);
        assert_eq!(s.record.phase, Phase::Running);
        // Killed without stopping: next start sees one failure, not yet safe mode.
        let (s, st) = Session::start(&layout, false, 101_000, "boot-a");
        assert!(st.unclean && !st.safe_mode);
        assert_eq!(st.record.failures, vec![100_000]);
        // Second unclean exit inside the window: safe mode, sticky.
        let (mut s2, st) = Session::start(&layout, false, 102_000, "boot-a");
        assert!(st.unclean && st.safe_mode);
        assert_eq!(st.reason, Some(SafeModeReason::CrashesInWindow));
        assert!(s2.record.safe_mode);
        // A clean stop clears "unclean" but the sticky flag holds.
        s2.set_phase(Phase::Stopped);
        let (mut s3, st) = Session::start(&layout, false, 200_000, "boot-a");
        assert!(!st.unclean);
        assert!(st.safe_mode);
        assert_eq!(st.reason, Some(SafeModeReason::PersistedFlag));
        // `safe-mode off` clears the flag and the failure list (a clean stop first).
        s3.set_phase(Phase::Stopped);
        let out = run_safe_mode_cmd(SafeModeCmd::Off, &layout, "boot-a", 200_001);
        assert!(out.ok && out.restart);
        let (_, st) = Session::start(&layout, false, 200_002, "boot-a");
        assert!(!st.safe_mode);
        assert!(st.record.failures.is_empty());
        let _ = s;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_failures_are_pruned_and_forced_flag_is_one_shot() {
        let dir = std::env::temp_dir().join(format!("gorca-state-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = StateLayout {
            state_dir: Some(dir.clone()),
            ..StateLayout::default()
        };
        let (mut s, _) = Session::start(&layout, false, 100_000, "boot-a");
        s.record.failures = vec![100_000, 120_000];
        s.set_phase(Phase::Running);
        // The previous start (100 s ago) and the recorded failures are outside the 60 s window
        // and must not enter safe mode; all are pruned.
        let (_, st) = Session::start(&layout, false, 200_000, "boot-a");
        assert!(st.unclean);
        assert!(st.record.failures.is_empty());
        assert!(!st.safe_mode);
        // Forced flag: safe this run, not persisted.
        let (s2, st) = Session::start(&layout, true, 200_001, "boot-a");
        assert!(st.safe_mode);
        assert_eq!(st.reason, Some(SafeModeReason::ForcedByFlag));
        assert!(!s2.record.safe_mode);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_mode_marker_survives_a_clean_stop_and_restart() {
        let dir =
            std::env::temp_dir().join(format!("gorca-state-safe-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let layout = StateLayout {
            state_dir: Some(dir.clone()),
            ..StateLayout::default()
        };
        let (mut s, st) = Session::start(&layout, false, 100_000, "boot-a");
        assert!(!st.safe_mode);
        // `gorca safe-mode on` (or Control1 SetSafeMode) writes the marker while running.
        let out = run_safe_mode_cmd(SafeModeCmd::On, &layout, "boot-a", 100_001);
        assert!(out.ok);
        // Clean stop: the daemon writes stopping, then stopped.
        s.set_phase(Phase::Stopping);
        s.finish_clean();
        let (mut s2, st) = Session::start(&layout, false, 200_000, "boot-a");
        assert!(st.safe_mode, "marker lost on clean stop");
        assert_eq!(st.reason, Some(SafeModeReason::PersistedFlag));
        assert!(s2.record.safe_mode);
        // `gorca safe-mode off` while running clears it and stays cleared across clean stop.
        let out = run_safe_mode_cmd(SafeModeCmd::Off, &layout, "boot-a", 200_002);
        assert!(out.ok);
        s2.set_phase(Phase::Stopping);
        s2.finish_clean();
        let (_, st) = Session::start(&layout, false, 200_003, "boot-a");
        assert!(!st.safe_mode);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
