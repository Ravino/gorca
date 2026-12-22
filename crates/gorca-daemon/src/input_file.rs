// SPDX-License-Identifier: GPL-3.0-or-later
//! The shared writer and lock for `[[input.profile]]` edits (ADR-0032 UP-6, UP-7): used by the
//! daemon config task (the toggle) and by `gorca input reset` (outside the sandbox).
//!
//! A blocking edit holds an exclusive `flock` on `<settings>.lock`, reads the file, checks the
//! content hash when the caller expects one (ADR-0016 PE-5), applies the pure targeted edit
//! (`gorca_config::edit_input_profiles`, only `[[input.profile]]` touched) and replaces the
//! file with an atomic rename. Everything runs in `spawn_blocking` with a deadline when called
//! from an async task.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use gorca_config::{InputProfileEdit, ProfileKey};
use rustix::fs::FlockOperation;

/// How far one locked edit got.
#[derive(Debug)]
pub struct EditOutcome {
    pub text: String,
    /// FNV-1a of `text` (what the config task records as the last loaded hash).
    pub hash: u64,
    /// The schema the original declared when it was older than the current one (the caller
    /// wrote `<file>.bak-v<N>` before replacing it).
    pub upgraded_from: Option<u32>,
}

/// Gate between a blocking write job and its deadline: once the job starts changing files it
/// cannot be cancelled; before that a timeout cancels it so no write lands after a `Failed`.
#[derive(Debug, Default)]
pub(crate) struct CommitGate(AtomicU8);

impl CommitGate {
    const RUNNING: u8 = 0;
    const COMMITTING: u8 = 1;
    const CANCELLED: u8 = 2;

    pub(crate) fn new() -> Self {
        Self(AtomicU8::new(Self::RUNNING))
    }

    /// Called by the blocking job before its first filesystem mutation. `false` means the
    /// deadline already cancelled the job: it must not write.
    pub(crate) fn enter_commit(&self) -> bool {
        self.0
            .compare_exchange(
                Self::RUNNING,
                Self::COMMITTING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    /// Called when the deadline fires. `true` means the job was cancelled before it committed
    /// and is guaranteed not to write; `false` means it had already started committing.
    pub(crate) fn cancel(&self) -> bool {
        self.0
            .compare_exchange(
                Self::RUNNING,
                Self::CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EditError {
    /// The file changed on disk since the caller's snapshot (HR-5).
    #[error("the settings file changed on disk")]
    Changed,
    /// The file is from a newer gorca (SV-3).
    #[error("the settings file is from a newer version")]
    NewerSchema,
    /// `input.profile` has a shape the targeted writer refuses.
    #[error("input.profile is not an array of tables")]
    Shape,
    /// The settings file is not valid UTF-8: rewriting it would lose bytes.
    #[error("the settings file is not valid UTF-8")]
    NotUtf8,
    #[error("the settings file is not valid TOML")]
    Syntax,
    #[error("settings file I/O: {0}")]
    Io(#[from] io::Error),
    /// The write task failed, timed out or the path is unknown.
    #[error("input profile write failed")]
    Failed,
    /// The committing write did not finish in time: it may have landed.
    #[error("the settings file write outcome is unknown; it may have landed")]
    OutcomeUnknown,
}

impl From<gorca_config::SaveError> for EditError {
    fn from(e: gorca_config::SaveError) -> Self {
        match e {
            gorca_config::SaveError::NewerSchema(_) => EditError::NewerSchema,
            gorca_config::SaveError::InputProfileShape => EditError::Shape,
            gorca_config::SaveError::Syntax(_) => EditError::Syntax,
        }
    }
}

/// Open and exclusively lock `<path>.lock` (created 0600). The lock is held until the returned
/// file drops. Every writer of the settings file and its profile files uses this same lock.
pub(crate) fn lock_settings(path: &Path) -> io::Result<std::fs::File> {
    let lock_path = lock_path(path);
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                .bits()
                .cast_signed(),
        )
        .open(&lock_path)?;
    if !lock.metadata()?.is_file() {
        return Err(io::Error::other("the settings lock is not a regular file"));
    }
    rustix::fs::flock(&lock, FlockOperation::LockExclusive)
        .map_err(|e| io::Error::from_raw_os_error(e.raw_os_error()))?;
    Ok(lock)
}

/// Replace `path` atomically: a unique temporary file next to the target (created exclusively,
/// 0600, never following a symlink; the existing target's mode is preserved), fsync, rename and
/// fsync the directory. The caller holds the shared lock when it needs one.
pub(crate) fn replace_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let existing = std::fs::metadata(&p).ok();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut last: Option<io::Error> = None;
    for attempt in 0..8u32 {
        let mut tmp = p.clone().into_os_string();
        tmp.push(format!(".gorca-tmp-{}-{seq}-{attempt}", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let written = (|| -> io::Result<()> {
            f.write_all(bytes)?;
            if let Some(m) = &existing {
                // Keep the file's mode (a private settings file stays private).
                f.set_permissions(m.permissions())?;
            }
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
        if let Some(dir) = p.parent()
            && let Ok(d) = std::fs::File::open(dir)
        {
            let _ = d.sync_all();
        }
        return Ok(());
    }
    Err(last.unwrap_or_else(|| io::Error::other("too many temporary files")))
}

/// Write `<file>.bak-v<old>` with the original bytes and fsync it (ADR-0013 section 2.8).
/// Created only if absent, so the oldest original is kept.
pub(crate) fn backup_existing(path: &Path, old: u32, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let mut bak = path.as_os_str().to_os_string();
    bak.push(format!(".bak-v{old}"));
    let bak = PathBuf::from(bak);
    if let Some(dir) = bak.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&bak) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::other(
                "the backup path exists and is not a regular file",
            ));
        }
        // The oldest original is kept; an existing regular backup is left untouched.
        return Ok(());
    }
    let mut f = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(&bak)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e),
    };
    f.write_all(bytes)?;
    f.sync_all()?;
    if let Some(dir) = bak.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

fn lock_path(path: &Path) -> PathBuf {
    let p = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let mut s: OsString = p.into_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// Apply `edit` to the settings file at `path` under the shared lock. When `expect_hash` is
/// given, the file's content hash must still be that value (the daemon's loaded snapshot);
/// `gorca input reset` passes `None` (the user's terminal owns the change). A schema upgrade
/// writes `<file>.bak-v<N>` with the original bytes before replacing the file (H4).
pub fn edit_input_profiles_locked(
    path: &Path,
    edit: &InputProfileEdit,
    expect_hash: Option<u64>,
) -> Result<EditOutcome, EditError> {
    edit_input_profiles_gated(path, edit, expect_hash, None)
}

/// [`edit_input_profiles_locked`] with a deadline gate for callers that run it under a timeout.
pub(crate) fn edit_input_profiles_gated(
    path: &Path,
    edit: &InputProfileEdit,
    expect_hash: Option<u64>,
    gate: Option<&CommitGate>,
) -> Result<EditOutcome, EditError> {
    let _lock = lock_settings(path)?;
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(EditError::Io(e)),
    };
    let current = std::str::from_utf8(&bytes)
        .map_err(|_| EditError::NotUtf8)?
        .to_owned();
    let hash = gorca_config::fnv1a(current.as_bytes());
    if let Some(expect) = expect_hash
        && expect != hash
    {
        return Err(EditError::Changed);
    }
    let saved = gorca_config::edit_input_profiles(&current, edit)?;
    if saved.text == current {
        return Ok(EditOutcome {
            text: current,
            hash,
            upgraded_from: saved.upgraded_from,
        });
    }
    if gate.is_some_and(|g| !g.enter_commit()) {
        return Err(EditError::Failed);
    }
    let upgraded_from = saved.upgraded_from;
    if let Some(old) = upgraded_from {
        backup_existing(path, old, &bytes)?;
    }
    replace_atomic(path, saved.text.as_bytes())?;
    let hash = gorca_config::fnv1a(saved.text.as_bytes());
    Ok(EditOutcome {
        text: saved.text,
        hash,
        upgraded_from,
    })
}

/// `gorca input list` / `gorca input reset <key> | --all` (ADR-0032 UP-7). Returns the text to
/// print and whether the command succeeded.
pub fn run_input_cmd(cmd: &crate::InputCmd, default_path: Option<&Path>) -> (String, bool) {
    use gorca_i18n::{MsgId as M, msg, t};
    use std::fmt::Write as _;
    let line = |text: &str| {
        let mut s = text.to_owned();
        s.push('\n');
        s
    };
    let not_saved = |e: &EditError| {
        let why = e.to_string();
        line(&msg!(InputCliNotSaved, why = why.as_str()))
    };
    let Some(path) = cmd.config_path.as_deref().or(default_path) else {
        return (line(t(M::InputCliNoPath)), false);
    };
    match &cmd.action {
        crate::InputAction::List => {
            let text = match std::fs::read(path) {
                Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return (format!("{}: {e}\n", path.display()), false),
            };
            let loaded = gorca_config::load(text.as_deref(), &gorca_config::Presets::builtin());
            let entries = loaded.input_profiles.entries();
            if entries.is_empty() {
                return (line(t(M::InputCliNone)), true);
            }
            let mut out = String::new();
            for (key, mode) in entries {
                let kind = if key.is_site() { "site" } else { "app" };
                let state = if key.verified() {
                    "verified"
                } else {
                    "unverified"
                };
                let row = msg!(
                    InputCliEntry,
                    kind = kind,
                    key = key.as_text(),
                    mode = mode.name(),
                    state = state
                );
                let _ = writeln!(out, "{row}");
            }
            (out, true)
        }
        crate::InputAction::ResetAll => {
            match edit_input_profiles_locked(path, &InputProfileEdit::Clear, None) {
                Ok(_) => (line(t(M::InputCliResetAll)), true),
                Err(e) => (not_saved(&e), false),
            }
        }
        crate::InputAction::ResetKey(key) => {
            let Some(parsed) = ProfileKey::parse(key) else {
                return (line(t(M::InputCliBadKey)), false);
            };
            match edit_input_profiles_locked(path, &InputProfileEdit::Remove(parsed), None) {
                Ok(_) => (line(t(M::InputCliResetOne)), true),
                Err(e) => (not_saved(&e), false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_config::InputMode;
    use std::os::unix::fs::PermissionsExt as _;

    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gorca-input-file-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn locked_edit_checks_the_hash_and_touches_only_input_profiles() {
        let dir = tmpdir("edit");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "# mine\nschema = 3\n[speech]\nrate = 65\n").unwrap();
        let h = gorca_config::fnv1a(&std::fs::read(&path).unwrap());
        assert!(matches!(
            edit_input_profiles_locked(&path, &InputProfileEdit::Clear, Some(h ^ 1)),
            Err(EditError::Changed)
        ));
        let key = ProfileKey::site("https://term.example.org").unwrap();
        let out = edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(key, InputMode::PinFocus),
            Some(h),
        )
        .unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, out.text);
        assert!(after.contains("# mine\nschema = 10\n[speech]\nrate = 65"));
        assert!(after.contains(
            "[[input.profile]]\nsite = \"https://term.example.org\"\nmode = \"pin-focus\""
        ));
        assert_eq!(out.hash, gorca_config::fnv1a(after.as_bytes()));
        // The lock file is 0600 next to the settings file.
        let mode = std::fs::metadata(dir.join("gorca.toml.lock"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_schema_one_edit_writes_bak_v1_and_migrates_to_the_current_schema() {
        let dir = tmpdir("schema1");
        let path = dir.join("gorca.toml");
        let original = "# mine\nschema = 1\n[speech]\nrate = 40\n[[input.profile]]\napp = \"x\"\nmode = \"pin-focus\"\n";
        std::fs::write(&path, original).unwrap();
        let cmd = crate::InputCmd {
            action: crate::InputAction::ResetKey("x".into()),
            config_path: Some(path.clone()),
        };
        let (out, ok) = run_input_cmd(&cmd, None);
        assert!(ok, "{out}");
        let bak = dir.join("gorca.toml.bak-v1");
        assert_eq!(std::fs::read(&bak).unwrap(), original.as_bytes());
        assert_eq!(
            std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with("# mine\nschema = 10\n"), "{after}");
        assert!(!after.contains("[[input.profile]]"), "{after}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_schema_two_edit_writes_bak_v2() {
        let dir = tmpdir("schema2");
        let path = dir.join("gorca.toml");
        let original = "schema = 2\n[speech]\nrate = 40\n";
        std::fs::write(&path, original).unwrap();
        let key = ProfileKey::site("https://two.example").unwrap();
        edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(key, InputMode::PinFocus),
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(dir.join("gorca.toml.bak-v2")).unwrap(),
            original.as_bytes()
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("schema = 10\n"),
            "migrated to the current schema"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_ascii_comments_survive_and_invalid_utf8_is_refused() {
        let dir = tmpdir("utf8");
        let path = dir.join("gorca.toml");
        let original = "# заметка о настройках\nschema = 3\n[speech]\nrate = 40\n";
        std::fs::write(&path, original).unwrap();
        let key = ProfileKey::site("https://ru.example").unwrap();
        edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(key.clone(), InputMode::AddonKeysOff),
            None,
        )
        .unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(
            after.starts_with("# заметка о настройках\nschema = 10\n"),
            "{after}"
        );
        assert_eq!(
            std::fs::read(dir.join("gorca.toml.bak-v3")).unwrap(),
            original.as_bytes(),
            "the schema-3 file is backed up before the migration"
        );
        std::fs::remove_file(dir.join("gorca.toml.bak-v3")).unwrap();

        let bad = b"schema = 3\n# \xff\xfe\n";
        std::fs::write(&path, bad).unwrap();
        let err = edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(key, InputMode::PinFocus),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, EditError::NotUtf8), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), bad);
        assert!(!dir.join("gorca.toml.bak-v3").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cli_list_and_reset_round_trip() {
        let dir = tmpdir("cli");
        let path = dir.join("gorca.toml");
        let key = ProfileKey::site("https://game.example:8080").unwrap();
        let app = ProfileKey::app("name:Game").unwrap();
        edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(key.clone(), InputMode::PinFocus),
            None,
        )
        .unwrap();
        edit_input_profiles_locked(
            &path,
            &InputProfileEdit::Set(app.clone(), InputMode::AddonKeysOff),
            None,
        )
        .unwrap();
        let cfg = |action| crate::InputCmd {
            action,
            config_path: Some(path.clone()),
        };
        let (out, ok) = run_input_cmd(&cfg(crate::InputAction::List), None);
        assert!(ok);
        assert!(
            out.contains("site https://game.example:8080 pin-focus verified"),
            "{out}"
        );
        assert!(
            out.contains("app name:Game addon-keys-off unverified"),
            "{out}"
        );
        let (out, ok) = run_input_cmd(
            &cfg(crate::InputAction::ResetKey(
                "https://GAME.example:8080".into(),
            )),
            None,
        );
        assert!(ok, "{out}");
        let (out, ok) = run_input_cmd(&cfg(crate::InputAction::List), None);
        assert!(ok);
        assert!(!out.contains("game.example"), "{out}");
        assert!(out.contains("name:Game"), "{out}");
        let (out, ok) = run_input_cmd(&cfg(crate::InputAction::ResetAll), None);
        assert!(ok, "{out}");
        let (out, ok) = run_input_cmd(&cfg(crate::InputAction::List), None);
        assert!(ok);
        assert_eq!(out, "no input profiles\n");
        let (out, ok) = run_input_cmd(
            &cfg(crate::InputAction::ResetKey("https://bad.example/x".into())),
            None,
        );
        assert!(!ok, "{out}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn lock_and_backup_refuse_symlinks_and_fifos() {
        let dir = tmpdir("hostile");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "schema = 3\n").unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        // A symlink at the lock path is never followed or replaced.
        std::os::unix::fs::symlink(&victim, dir.join("gorca.toml.lock")).unwrap();
        assert!(lock_settings(&path).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        std::fs::remove_file(dir.join("gorca.toml.lock")).unwrap();
        // A FIFO at the lock path is not a regular lock file and does not block.
        let status = std::process::Command::new("mkfifo")
            .arg(dir.join("gorca.toml.lock"))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(lock_settings(&path).is_err());
        std::fs::remove_file(dir.join("gorca.toml.lock")).unwrap();

        // An existing non-regular backup is refused, not silently skipped.
        std::os::unix::fs::symlink(&victim, dir.join("gorca.toml.bak-v1")).unwrap();
        assert!(backup_existing(&path, 1, b"old").is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        std::fs::remove_file(dir.join("gorca.toml.bak-v1")).unwrap();
        backup_existing(&path, 1, b"old").unwrap();
        assert_eq!(
            std::fs::read(dir.join("gorca.toml.bak-v1")).unwrap(),
            b"old"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
