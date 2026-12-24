// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca takeover enable|disable|status` (ADR-0012 §2.7).
//!
//! The GNOME screen-reader switch is taken over per user by
//! `~/.config/gorca/takeover-enabled`. On Debian installs the package ships the diverted
//! `/etc/xdg/autostart/orca-autostart.desktop` dispatcher and the marker alone suffices; on
//! portable installs enable also writes a per-user mask of Orca's entry and a user autostart
//! entry for the dispatcher. Nothing here writes GSettings, touches Orca files or signals a
//! process; all mutations are atomic writes of our own files (marker 0644, desktop entries
//! 0644). Tests construct `TakeoverEnv` with private paths only.

use std::fmt::Write as _;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gorca_i18n::{Arg, Lang, MsgId, t_in, tf_in};

/// `gorca takeover ...` subcommand.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TakeoverCmd {
    Enable,
    Disable,
    Status,
}

/// The system Orca autostart entry replaced by the package's dpkg-divert (ADR-0012 §2.7).
pub const SYSTEM_AUTOSTART: &str = "/etc/xdg/autostart/orca-autostart.desktop";
/// The package dispatcher path.
pub const SYSTEM_DISPATCHER: &str = "/usr/libexec/gorca/screen-reader-autostart";
/// The diversion suffix used by `preinst`/`postrm`.
pub const DIVERT_SUFFIX: &str = ".gorca-diverted";
/// Marker file name under the gorca config directory.
pub const MARKER_FILE: &str = "takeover-enabled";
/// Portable per-user mask/entry names.
pub const PORTABLE_MASK_FILE: &str = "orca-autostart.desktop";
pub const PORTABLE_ENTRY_FILE: &str = "gorca-autostart.desktop";
const OUR_MARKER: &str = "X-GORCA-Takeover=true";

/// Paths and environment overrides for takeover commands.
#[derive(Clone, Debug)]
pub struct TakeoverEnv {
    pub marker: PathBuf,
    pub autostart_dir: PathBuf,
    pub system_dispatcher: PathBuf,
    pub portable_dispatchers: Vec<PathBuf>,
    pub dispatcher_override: Option<PathBuf>,
    pub diversions_file: PathBuf,
    pub force_system: bool,
    pub lang: Lang,
}

impl TakeoverEnv {
    /// Resolve paths from the environment closure (main passes the process environment;
    /// private-session tests construct `TakeoverEnv` directly).
    #[must_use]
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        let var = |k: &str| get(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let lang = locale_lang(&get);
        let config_base = var("XDG_CONFIG_HOME")
            .or_else(|| var("HOME").map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        let config_dir = config_base.join("gorca");
        let autostart_dir = config_base.join("autostart");
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gorca"));
        let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut portable = Vec::new();
        if let Some(p) = var("GORCA_TAKEOVER_DISPATCHER") {
            portable.insert(0, p);
        }
        portable.push(PathBuf::from(
            "/usr/local/libexec/gorca/screen-reader-autostart",
        ));
        portable.push(exe_dir.join("../libexec/gorca/screen-reader-autostart"));
        portable.push(exe_dir.join("gorca-autostart"));
        let system_dispatcher = var("GORCA_TAKEOVER_SYSTEM_DISPATCHER")
            .unwrap_or_else(|| PathBuf::from(SYSTEM_DISPATCHER));
        let dispatcher_override = var("GORCA_TAKEOVER_DISPATCHER");
        let diversions_file = var("GORCA_TAKEOVER_DIVERSIONS_FILE")
            .unwrap_or_else(|| PathBuf::from("/var/lib/dpkg/diversions"));
        let force_system = get("GORCA_TAKEOVER_SYSTEM").is_some_and(|v| v == "1");
        Self {
            marker: config_dir.join(MARKER_FILE),
            autostart_dir,
            system_dispatcher,
            portable_dispatchers: portable,
            dispatcher_override,
            diversions_file,
            force_system,
            lang,
        }
    }

    fn marker_present(&self) -> bool {
        std::fs::symlink_metadata(&self.marker).is_ok()
    }

    fn portable_mask(&self) -> PathBuf {
        self.autostart_dir.join(PORTABLE_MASK_FILE)
    }

    fn portable_entry(&self) -> PathBuf {
        self.autostart_dir.join(PORTABLE_ENTRY_FILE)
    }

    fn diversion_present(&self) -> bool {
        let Ok(text) = std::fs::read_to_string(&self.diversions_file) else {
            return false;
        };
        let lines: Vec<&str> = text.lines().collect();
        for &[real, diverted, package] in lines.as_chunks::<3>().0 {
            if real == SYSTEM_AUTOSTART
                && diverted == format!("{SYSTEM_AUTOSTART}{DIVERT_SUFFIX}")
                && package == "gorca"
            {
                return true;
            }
        }
        false
    }

    fn system_entry_has_our_dispatcher() -> bool {
        std::fs::read_to_string(SYSTEM_AUTOSTART).is_ok_and(|text| {
            text.lines()
                .any(|l| l.trim() == format!("Exec={SYSTEM_DISPATCHER}"))
        })
    }

    fn system_mode(&self) -> bool {
        self.force_system
            || (self.system_dispatcher.is_file()
                && (self.diversion_present() || Self::system_entry_has_our_dispatcher()))
    }

    fn system_dispatcher_path(&self) -> PathBuf {
        self.dispatcher_override
            .clone()
            .unwrap_or_else(|| self.system_dispatcher.clone())
    }

    fn portable_dispatcher_path(&self) -> Option<PathBuf> {
        if let Some(p) = &self.dispatcher_override {
            return Some(p.clone());
        }
        self.portable_dispatchers
            .iter()
            .find(|p| p.is_file())
            .cloned()
    }

    fn file_state(path: &Path) -> FileState {
        match std::fs::read_to_string(path) {
            Ok(text) if text.lines().any(|l| l.trim() == OUR_MARKER) => FileState::Ours,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileState::Absent,
            Ok(_) | Err(_) => FileState::Foreign,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum FileState {
    Absent,
    Ours,
    Foreign,
}

impl FileState {
    const fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Ours => "ours",
            Self::Foreign => "foreign",
        }
    }
}

fn locale_lang(get: &impl Fn(&str) -> Option<String>) -> Lang {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(v) = get(var)
            && !v.trim().is_empty()
        {
            return Lang::from_code(&v);
        }
    }
    Lang::En
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically write `bytes` to `path` with `mode`, fsyncing the file and directory.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let p = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let dir = p.parent().unwrap_or_else(|| Path::new("."));
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..8u32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(
            ".{}.gorca-tmp-{}-{seq}-{attempt}",
            p.file_name().and_then(|n| n.to_str()).unwrap_or("takeover"),
            std::process::id()
        ));
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let written = (|| -> std::io::Result<()> {
            f.write_all(bytes)?;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            f.sync_all()
        })();
        drop(f);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &p) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        return Ok(());
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("too many temporary files")))
}

fn remove_if_present(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn desktop_exec_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.chars()
        .all(|c| !c.is_whitespace() && !matches!(c, '"' | '\\' | '\'' | '`' | '$'))
    {
        return s.into_owned();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' | '`' | '$' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn portable_mask_text() -> &'static str {
    "# Written by `gorca takeover enable` (portable install, ADR-0012 §2.7).\n\
[Desktop Entry]\n\
Type=Application\n\
Name=Orca Screen Reader\n\
Hidden=true\n\
X-GORCA-Takeover=true\n"
}

fn portable_entry_text(dispatcher: &Path) -> String {
    format!(
        "# Written by `gorca takeover enable` (portable install, ADR-0012 §2.7).\n\
[Desktop Entry]\n\
Type=Application\n\
Name=gorca Screen Reader\n\
Name[ru]=Экранный диктор gorca\n\
Exec={}\n\
NoDisplay=true\n\
AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled\n\
X-GNOME-AutoRestart=true\n\
OnlyShowIn=GNOME;MATE;Unity;Cinnamon;\n\
X-GORCA-Takeover=true\n",
        desktop_exec_quote(dispatcher)
    )
}

fn marker_text() -> &'static str {
    "# gorca GNOME screen-reader switch takeover marker (ADR-0012 §2.7).\n\
# Removing this file restores Orca on the next screen-reader switch start.\n"
}

/// Run one takeover command, returning stdout text, stderr text and success.
#[must_use]
pub fn run_takeover_cmd(cmd: TakeoverCmd, env: &TakeoverEnv) -> (String, String, bool) {
    let lang = env.lang;
    match cmd {
        TakeoverCmd::Status => (status(env, lang), String::new(), true),
        TakeoverCmd::Enable => match enable(env, lang) {
            Ok(out) => (out, String::new(), true),
            Err(e) => (String::new(), format!("gorca: {e}\n"), false),
        },
        TakeoverCmd::Disable => match disable(env, lang) {
            Ok(out) => (out, String::new(), true),
            Err(e) => (String::new(), format!("gorca: {e}\n"), false),
        },
    }
}

fn status(env: &TakeoverEnv, lang: Lang) -> String {
    let system = env.system_mode();
    let (mode, dispatcher) = if system {
        ("system", env.system_dispatcher_path())
    } else {
        (
            "portable",
            env.portable_dispatcher_path()
                .unwrap_or_else(|| PathBuf::from("<missing>")),
        )
    };
    let dispatcher_present = dispatcher.is_file();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "takeover = {}",
        if env.marker_present() { "on" } else { "off" }
    );
    let _ = writeln!(
        out,
        "marker = {}",
        if env.marker_present() {
            "present"
        } else {
            "absent"
        }
    );
    let _ = writeln!(out, "marker_path = {}", env.marker.display());
    let _ = writeln!(out, "mode = {mode}");
    let _ = writeln!(out, "dispatcher = {}", dispatcher.display());
    let _ = writeln!(
        out,
        "dispatcher_present = {}",
        if dispatcher_present { "yes" } else { "no" }
    );
    let _ = writeln!(
        out,
        "diversion = {}",
        if env.diversion_present() {
            "present"
        } else {
            "absent"
        }
    );
    let _ = writeln!(
        out,
        "autostart_mask = {}",
        TakeoverEnv::file_state(&env.portable_mask()).name()
    );
    let _ = writeln!(
        out,
        "autostart_entry = {}",
        TakeoverEnv::file_state(&env.portable_entry()).name()
    );
    if env.marker_present() && !dispatcher_present {
        let _ = writeln!(
            out,
            "summary = {}",
            t_in(lang, MsgId::TakeoverMissingDispatcher)
        );
    } else {
        let key = if env.marker_present() {
            MsgId::TakeoverEnabled
        } else {
            MsgId::TakeoverDisabled
        };
        let _ = writeln!(out, "summary = {}", t_in(lang, key));
    }
    out
}

fn enable(env: &TakeoverEnv, lang: Lang) -> Result<String, String> {
    let system = env.system_mode();
    let dispatcher = if system {
        env.system_dispatcher_path()
    } else {
        match env.portable_dispatcher_path() {
            Some(p) => p,
            None => {
                return Err(tf_in(
                    lang,
                    MsgId::TakeoverNoDispatcher,
                    &[(
                        "path",
                        Arg::Str(&env.system_dispatcher.display().to_string()),
                    )],
                ));
            }
        }
    };
    if !dispatcher.is_file() {
        return Err(tf_in(
            lang,
            MsgId::TakeoverNoDispatcher,
            &[("path", Arg::Str(&dispatcher.display().to_string()))],
        ));
    }
    write_atomic(&env.marker, marker_text().as_bytes(), 0o644)
        .map_err(|e| format!("cannot write {}: {e}", env.marker.display()))?;
    let mut out = format!(
        "takeover = enabled\nmode = {}\n",
        if system { "system" } else { "portable" }
    );
    let _ = writeln!(out, "marker = {}", env.marker.display());
    let _ = writeln!(out, "dispatcher = {}", dispatcher.display());
    let mask_path = env.portable_mask();
    let entry_path = env.portable_entry();
    if system {
        // A stale portable mask must not shadow the packaged system autostart entry.
        for path in [&mask_path, &entry_path] {
            if TakeoverEnv::file_state(path) == FileState::Ours {
                remove_if_present(path)
                    .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
            }
        }
    } else {
        write_atomic(&mask_path, portable_mask_text().as_bytes(), 0o644)
            .map_err(|e| format!("cannot write {}: {e}", mask_path.display()))?;
        let text = portable_entry_text(&dispatcher);
        write_atomic(&entry_path, text.as_bytes(), 0o644)
            .map_err(|e| format!("cannot write {}: {e}", entry_path.display()))?;
        let _ = writeln!(out, "autostart_mask = {}", mask_path.display());
        let _ = writeln!(out, "autostart_entry = {}", entry_path.display());
    }
    let _ = writeln!(out, "summary = {}", t_in(lang, MsgId::TakeoverEnabled));
    Ok(out)
}

fn disable(env: &TakeoverEnv, lang: Lang) -> Result<String, String> {
    let mut out = String::from("takeover = disabled\n");
    if remove_if_present(&env.marker)
        .map_err(|e| format!("cannot remove {}: {e}", env.marker.display()))?
    {
        let _ = writeln!(
            out,
            "marker = removed\nmarker_path = {}",
            env.marker.display()
        );
    } else {
        let _ = writeln!(
            out,
            "marker = absent\nmarker_path = {}",
            env.marker.display()
        );
    }
    for path in [env.portable_mask(), env.portable_entry()] {
        match TakeoverEnv::file_state(&path) {
            FileState::Ours => {
                remove_if_present(&path)
                    .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                let _ = writeln!(out, "removed = {}", path.display());
            }
            FileState::Foreign => {
                let _ = writeln!(
                    out,
                    "left_unchanged = {}\nwarning = {}",
                    path.display(),
                    tf_in(
                        lang,
                        MsgId::TakeoverForeignFile,
                        &[("path", Arg::Str(&path.display().to_string()))],
                    )
                );
            }
            FileState::Absent => {}
        }
    }
    let _ = writeln!(out, "summary = {}", t_in(lang, MsgId::TakeoverDisabled));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_in(dir: &Path, force_system: bool) -> (TakeoverEnv, PathBuf) {
        let bin = dir.join("fake-dispatcher");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").expect("fake dispatcher");
        let env = TakeoverEnv {
            marker: dir.join("config/gorca/takeover-enabled"),
            autostart_dir: dir.join("config/autostart"),
            system_dispatcher: dir.join("usr/libexec/gorca/screen-reader-autostart"),
            portable_dispatchers: vec![bin.clone()],
            dispatcher_override: Some(bin.clone()),
            diversions_file: dir.join("var/lib/dpkg/diversions"),
            force_system,
            lang: Lang::En,
        };
        (env, bin)
    }

    #[test]
    fn portable_enable_writes_marker_mask_and_entry_atomically() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (env, bin) = env_in(tmp.path(), false);
        let (out, err, ok) = run_takeover_cmd(TakeoverCmd::Enable, &env);
        assert!(ok, "{out}{err}");
        assert!(out.contains("takeover = enabled"));
        assert!(out.contains("mode = portable"));
        let marker = std::fs::read(&env.marker).expect("marker");
        assert!(
            std::str::from_utf8(&marker)
                .expect("utf8")
                .contains("takeover marker")
        );
        assert_eq!(
            std::fs::metadata(&env.marker)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        let mask = std::fs::read_to_string(env.portable_mask()).expect("mask");
        assert!(mask.contains("Hidden=true"));
        assert!(mask.contains(OUR_MARKER));
        let entry = std::fs::read_to_string(env.portable_entry()).expect("entry");
        assert!(entry.contains(
            "AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled"
        ));
        assert!(entry.contains(&format!("Exec={}", bin.display())));
        let (status, _, ok) = run_takeover_cmd(TakeoverCmd::Status, &env);
        assert!(ok);
        assert!(status.contains("takeover = on"));
        assert!(status.contains("mode = portable"));
        assert!(status.contains("autostart_mask = ours"));
        let (out, err, ok) = run_takeover_cmd(TakeoverCmd::Disable, &env);
        assert!(ok, "{out}{err}");
        assert!(!env.marker.exists());
        assert!(!env.portable_mask().exists());
        assert!(!env.portable_entry().exists());
    }

    #[test]
    fn system_mode_touches_only_marker_and_cleans_own_portable_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (mut env, _) = env_in(tmp.path(), true);
        env.system_dispatcher = env.dispatcher_override.clone().expect("dispatcher");
        // Seed our own stale portable files.
        std::fs::create_dir_all(&env.autostart_dir).expect("dir");
        std::fs::write(env.portable_mask(), portable_mask_text()).expect("mask");
        std::fs::write(
            env.portable_entry(),
            portable_entry_text(&env.system_dispatcher),
        )
        .expect("entry");
        let (out, err, ok) = run_takeover_cmd(TakeoverCmd::Enable, &env);
        assert!(ok, "{out}{err}");
        assert!(out.contains("mode = system"));
        assert!(env.marker.exists());
        assert!(!env.portable_mask().exists());
        assert!(!env.portable_entry().exists());
        let (status, _, _) = run_takeover_cmd(TakeoverCmd::Status, &env);
        assert!(status.contains("mode = system"));
    }

    #[test]
    fn disable_leaves_foreign_autostart_files_alone() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (env, _) = env_in(tmp.path(), false);
        std::fs::create_dir_all(&env.autostart_dir).expect("dir");
        std::fs::write(env.portable_mask(), "user's own file\n").expect("mask");
        let (out, err, ok) = run_takeover_cmd(TakeoverCmd::Disable, &env);
        assert!(ok, "{out}{err}");
        assert!(out.contains("left_unchanged"));
        assert!(env.portable_mask().exists());
    }

    #[test]
    fn enable_without_dispatcher_fails_closed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (mut env, _) = env_in(tmp.path(), false);
        env.portable_dispatchers.clear();
        env.dispatcher_override = None;
        let (out, err, ok) = run_takeover_cmd(TakeoverCmd::Enable, &env);
        assert!(!ok);
        assert!(out.is_empty());
        assert!(err.contains("dispatcher") || err.contains("Dispatcher"));
        assert!(!env.marker.exists());
        assert!(!env.portable_mask().exists());
    }

    #[test]
    fn diversion_parser_reads_dpkg_triples() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (env, _) = env_in(tmp.path(), false);
        let text = format!("{SYSTEM_AUTOSTART}\n{SYSTEM_AUTOSTART}{DIVERT_SUFFIX}\ngorca\n");
        std::fs::create_dir_all(env.diversions_file.parent().expect("parent")).expect("dirs");
        std::fs::write(&env.diversions_file, text).expect("diversions");
        assert!(env.diversion_present());
    }
}
