// SPDX-License-Identifier: GPL-3.0-or-later
//! The config task (ADR-0005 7.6): the only place that reads or writes `gorca.toml`.
//!
//! ```text
//! inotify(dir) -> debounce 100 ms -> read (spawn_blocking, 1 s deadline) -> hash
//!   -> equal to the last load or to our own last save? stop
//!   -> gorca_config::load -> compile (names to commands, keys to physical keys)
//!   -> store the keymap and lane settings (ArcSwap) -> ControlMsg::Settings(Loaded) to the Reader
//! ```
//!
//! A failed read, a syntax error or a panic while loading keeps the **last good** settings
//! (HR-2). Nothing here runs on a hot lane: the lanes only `ArcSwap::load`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Read as _;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use futures_lite::StreamExt;
use gorca_config::control::user_keymap_commands;
use gorca_config::profiles::naming::is_valid_file_id;
use gorca_config::profiles::{
    ExtContribution, ExtManifestKind, ExtState, ExtTier, FileId, ProfileLoader, SavePlan,
    SaveRefusal, WriteStep, build_layers_with, merge_contributions, parse_extension_manifest,
    parse_global_ext,
};
use gorca_config::{Diag, DiagMsg, Presets, SettingsPatch, diags_hash, fnv1a};
use gorca_core::{
    Compiled, ConfigRequest, ControlMsg, InputProfileOutcome, InputProfileSaved, LoadCause,
    LoadedSettings, ModeKeys, PlatformFacts, ProfileSaveOutcome, ProfilesSaved, SaveInputProfile,
    SaveKind, SaveProfiles, SaveResult, SettingsMsg, compile,
};
use gorca_input_api::{LaneLinks, StaticResolver};
use gorca_output_api::{LangVoice, VoiceSetup};
use gorca_rt::{CancellationToken, mpsc};
use gorca_speech::{SpeechControl, SpeechHandle, TextSnapshot};
use inotify::{Inotify, WatchDescriptor, WatchMask};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use crate::content::{ContentDone, ContentEdit, ContentError};
use crate::control::{
    ChangedNotifier, ControlReadView, notify_settings_reload, notify_text_reload,
};
use crate::dict_load::{self, TextLoad, TextLoader, TextRaw};
use crate::input_file::{CommitGate, backup_existing, lock_settings, replace_atomic};
use crate::platform::{PlatformOverrides, probe};

/// Reads of the settings file give up after this (home may be on NFS or FUSE).
pub const READ_DEADLINE: Duration = Duration::from_secs(1);
/// The file must stay quiet this long before it is reloaded.
pub const DEBOUNCE: Duration = Duration::from_millis(100);
/// Dictionary and symbol files debounce shorter (ADR-0017 CS-2: 50 ms).
pub const TEXT_DEBOUNCE: Duration = Duration::from_millis(50);
/// How long the config task waits for a dictionary/symbol compile (ADR-0017 PI-3).
const TEXT_COMPILE_BUDGET: Duration = Duration::from_millis(500);
/// Cap of the exponential backoff for a persistent dictionary/symbol read error.
const MAX_TEXT_RETRY: Duration = Duration::from_secs(300);
/// Once a write job has started committing it cannot be cancelled; this bounds how long the
/// task waits for its result before reporting the outcome as unknown.
const COMMIT_WAIT: Duration = Duration::from_secs(2);
const WATCH_RETRY: Duration = Duration::from_secs(3);
/// How often the input sources are read again (K-8b).
const LAYOUT_POLL: Duration = Duration::from_secs(10);

/// The real enablement/load state of the extension manifests in `ext_dir`, as the production
/// loaders see it: the extension host's load reports for `ext.toml` files and the plugin trust
/// record for package `manifest.toml` files. A manifest with no known state stays `Unloaded`
/// (fail closed: it contributes no dictionary or symbol layers).
#[derive(Clone, Debug, Default)]
pub struct ExtStateSource {
    /// State by manifest source relative to `ext_dir` (`"ext-vte/ext.toml"`), from
    /// [`ExtStateSource::from_host`].
    pub ext_toml: BTreeMap<String, ExtState>,
    /// The extension host could not be built: every `ext.toml` in the directory is faulted.
    pub host_faulted: bool,
    /// The plugin trust record (`plugin-trust.toml`); package manifests derive their state from
    /// it and their own package digest.
    pub trust_file: Option<PathBuf>,
}

impl ExtStateSource {
    /// Classify the files the extension host actually saw. A failed load is `Faulted`; a manifest
    /// the host skipped by policy (the native build is selected instead) is `Disabled`; a loaded
    /// extension is `Active`. Everything else stays absent and is `Unloaded`.
    #[must_use]
    pub fn from_host(dir: &Path, host: &gorca_ext_host::ExtHost) -> Self {
        let loaded: std::collections::BTreeSet<&str> = host.extension_names().collect();
        Self::from_reports(dir, host.reports(), &loaded)
    }

    /// The production mapping from loader reports to states (separated for tests).
    fn from_reports(
        dir: &Path,
        reports: &[gorca_ext_host::LoadReport],
        loaded: &std::collections::BTreeSet<&str>,
    ) -> Self {
        let mut ext_toml = BTreeMap::new();
        for r in reports {
            let Ok(rel) = r.path.strip_prefix(dir) else {
                continue;
            };
            let source = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let state = if r.result.is_err() {
                ExtState::Faulted
            } else {
                match r.name.as_deref() {
                    Some(n) if loaded.contains(n) => ExtState::Active,
                    Some(_) => ExtState::Disabled,
                    None => ExtState::Faulted,
                }
            };
            ext_toml.insert(source, state);
        }
        Self {
            ext_toml,
            host_faulted: false,
            trust_file: None,
        }
    }
}

/// Where the settings come from.
#[derive(Clone, Debug, Default)]
pub struct ConfigSource {
    /// `None`: built-in defaults, nothing is read, watched or saved.
    pub path: Option<PathBuf>,
    /// The extension directory (the shipped extensions' `ext.toml` or plugin package
    /// `manifest.toml` files); their schemas and vendor rows join the profile stack.
    pub ext_dir: Option<PathBuf>,
    /// Real enablement/load state of the extensions in `ext_dir`.
    pub ext_states: ExtStateSource,
    pub overrides: PlatformOverrides,
    /// Do not run `gsettings` (tests and isolated runs).
    pub no_probe: bool,
    /// ADR-0011 section 2.9: read, edit and save the global file, but ignore the profile files,
    /// user dictionaries and symbols (extensions are off through `ext_dir`).
    pub safe_mode: bool,
}

/// The result of one load, ready to publish.
#[derive(Debug)]
pub struct Built {
    pub loaded: Arc<LoadedSettings>,
    /// The keys the global file sets, the user base layer of the profile stack.
    pub patch: SettingsPatch,
    pub compiled: Compiled,
    /// The file could be parsed (or was missing).
    pub file_ok: bool,
    /// The resolved keymap of this load (Control1 `Commands.List`).
    pub keymap: gorca_config::ResolvedKeymap,
    /// Command names the user's `[keymap.*]` tables bind (`overridden`).
    pub user_commands: BTreeSet<String>,
}

fn render(d: &Diag, text: Option<&str>) -> Arc<str> {
    match text.and_then(|t| d.line_col(t)) {
        Some((line, _)) => Arc::from(format!("line {line}, {d}")),
        None => Arc::from(d.to_string()),
    }
}

/// Load, validate and compile `text`. Never fails and never panics: a panic inside is caught and
/// reported as a problem with the defaults in force.
pub fn build(text: Option<&str>, facts: &PlatformFacts, cause: LoadCause) -> Built {
    let attempt = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let l = gorca_config::load(text, &Presets::builtin());
        let c = compile(&l, facts, &StaticResolver);
        (l, c)
    }));
    let (l, c, panicked) = if let Ok((l, c)) = attempt {
        (l, c, false)
    } else {
        let l = gorca_config::load(None, &Presets::builtin());
        let c = compile(&l, facts, &StaticResolver);
        (l, c, true)
    };
    let mut diags: Vec<Diag> = l.diags.clone();
    diags.extend(c.diags.iter().cloned());
    if panicked {
        diags.push(Diag::error(
            "",
            None,
            DiagMsg::Other("the settings loader failed, using defaults".to_owned()),
        ));
    }
    let (mods, _) = gorca_core::gorca_modifiers(&l.settings, facts);
    // Chords without the gorca modifier (the desktop layout's keypad review keys) are grabbed
    // explicitly, and only once their command is implemented (K-1, K-8a).
    // Every key is grabbed under the keysyms of all configured layouts (K-8b).
    let keysyms = &facts.keysyms;
    let (commands, exact) =
        gorca_core::chord_grabs(&c.keymap, gorca_input_api::ModeKind::Focus, keysyms);
    // Browse mode (M7): the browse keymap's chords, and Escape for auto focus mode (modes.md 2).
    let (quick_nav, _) = gorca_core::browse_grabs(&c.keymap, keysyms);
    let web_escape = gorca_core::escape_grabs(&c.keymap, keysyms);
    let letters = gorca_core::letter_grabs(&c.keymap, keysyms);
    let (tab_next, tab_prev) = gorca_core::tab_grabs(&c.keymap, keysyms);
    // Map mode (0.9b): provisional map.* chords, no default bindings.
    let (map_commands, map_exact) =
        gorca_core::chord_grabs(&c.keymap, gorca_input_api::ModeKind::Map, keysyms);
    // Runtime-gated chords (ADR-0025 RG-1, ADR-0034 section 2.6): compiled here for every mode
    // that can hold a gated command, then added to the grab set by the Reader only while the
    // gate is open. `GatedGrabs` has no mode field, so the chords of Focus (pointer emulation)
    // and Browse (virtual-copy Ctrl+C) are merged per gate and deduplicated.
    let gated: Vec<gorca_core::GatedGrabs> = gorca_core::RuntimeGate::ALL
        .iter()
        .filter_map(|gate| {
            let mut chords = Vec::new();
            let mut exact = Vec::new();
            for mode in [
                gorca_input_api::ModeKind::Focus,
                gorca_input_api::ModeKind::Browse,
                gorca_input_api::ModeKind::Review,
            ] {
                let (found, found_exact) =
                    gorca_core::gated_chord_grabs(&c.keymap, mode, keysyms, *gate);
                chords.extend(found);
                exact.extend(found_exact);
            }
            chords.sort_unstable();
            chords.dedup();
            exact.sort_unstable();
            exact.dedup();
            (!chords.is_empty() || !exact.is_empty()).then_some(gorca_core::GatedGrabs {
                gate: *gate,
                chords,
                exact,
            })
        })
        .collect();
    let hatch = gorca_core::hatch_grabs(&c.keymap, keysyms);
    let dropped =
        gorca_core::grab_collisions(&c.keymap, gorca_input_api::ModeKind::Browse, keysyms);
    if !dropped.is_empty() {
        tracing::info!(
            count = dropped.len(),
            "layout keysyms left out of the grabs (also typed by an unbound key of another layout)"
        );
    }
    let keymap = l.keymap;
    let user_commands = user_keymap_commands(text.unwrap_or(""));
    let loaded = LoadedSettings {
        cause,
        settings: l.settings.clone(),
        hash: l.hash,
        problems: diags.iter().map(|d| render(d, text)).collect(),
        problems_hash: diags_hash(&diags),
        newer_schema: l.newer_schema,
        mode_keys: ModeKeys {
            modifiers: mods,
            commands,
            exact,
            quick_nav,
            web_escape,
            letters,
            tab_next,
            tab_prev,
            map_commands,
            map_exact,
            gated,
            hatch,
            pass: Arc::new(gorca_core::PassIndex::build(
                &c.keymap,
                keysyms,
                Arc::new(StaticResolver),
            )),
            ..ModeKeys::default()
        },
        caps_lock_dropped: c.caps_lock_dropped,
        clock_24h: facts.clock_24h,
        profiles: None,
        input_profiles: l.input_profiles.clone(),
    };
    Built {
        loaded: Arc::new(loaded),
        patch: l.patch.clone(),
        compiled: c,
        file_ok: l.file_ok && !panicked,
        keymap,
        user_commands,
    }
}

/// An empty `speech.language` becomes the language of the environment, so the Reader picks
/// the symbol table (names of punctuation) of the language the voice speaks.
fn fill_language(b: &mut Built, env_language: &str) {
    if b.loaded.settings.speech.language.trim().is_empty() && !env_language.is_empty() {
        env_language.clone_into(&mut Arc::make_mut(&mut b.loaded).settings.speech.language);
    }
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("the settings file could not be read: {0}")]
    Io(std::io::Error),
    #[error("reading the settings file took longer than {READ_DEADLINE:?}")]
    Deadline,
    #[error("the read task failed")]
    Task,
}

/// `Ok(None)` for a missing file. At most `MAX_FILE_BYTES + 1` bytes are read.
async fn read_file(path: &Path) -> Result<Option<String>, ReadError> {
    let p = path.to_owned();
    let job = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        match std::fs::File::open(&p) {
            Ok(f) => {
                let mut buf = Vec::new();
                f.take(gorca_config::MAX_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut buf)?;
                Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    });
    match tokio::time::timeout(READ_DEADLINE, job).await {
        Ok(Ok(r)) => r.map_err(ReadError::Io),
        Ok(Err(_)) => Err(ReadError::Task),
        Err(_) => Err(ReadError::Deadline),
    }
}

/// At most this many directory entries are looked at (the loader keeps 256 profiles, PC-3).
const MAX_PROFILE_ENTRIES: usize = 512;
/// Writes of profile files give up after this.
const WRITE_DEADLINE: Duration = Duration::from_secs(2);

/// Regular file, looked at without following links.
fn regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// The state of a plugin package manifest: only a record in a usable trust file that matches the
/// manifest hash and the full package digest makes it `Active`; a disabled record is `Disabled`,
/// an unusable/mismatched package with a record is `Faulted`, and an untrusted package is
/// `Unloaded`.
fn package_manifest_state(
    dir: &Path,
    id: &str,
    trust: Option<&gorca_plugin_host::trust_store::TrustFile>,
) -> ExtState {
    let Some(trust) = trust else {
        return ExtState::Unloaded;
    };
    let Some(rec) = trust.record(id) else {
        return ExtState::Unloaded;
    };
    if !rec.enabled {
        return ExtState::Disabled;
    }
    let Ok(insp) = gorca_plugin_host::package::inspect_dir(dir) else {
        return ExtState::Faulted;
    };
    if insp.manifest.id != id || insp.manifest_sha256 != rec.manifest {
        return ExtState::Faulted;
    }
    match gorca_plugin_host::package::digest_dir(dir) {
        Ok(digest) if digest == rec.digest => ExtState::Active,
        Ok(_) | Err(_) => ExtState::Faulted,
    }
}

/// Read the extension manifests of one directory off the event loop: `<name>/ext.toml`,
/// `<name>/manifest.toml` (a plugin package), or a top-level `*.toml` manifest. Returns the
/// contributions and a hash of the files read; a missing directory is empty. Symlinks and
/// devices are skipped, and every manifest is read up to one byte over its size limit.
#[allow(clippy::case_sensitive_file_extension_comparisons)] // manifests are `*.toml` exactly
fn read_ext_dir(
    dir: &Path,
    states: &ExtStateSource,
) -> std::io::Result<(Vec<ExtContribution>, u64)> {
    use std::io::Read;
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), 0));
        }
        Err(e) => return Err(e),
    };
    let mut entries: Vec<(String, PathBuf, ExtManifestKind)> = Vec::new();
    for ent in rd.flatten().take(MAX_PROFILE_ENTRIES) {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let path = ent.path();
        if ft.is_dir() {
            let ext = path.join("ext.toml");
            if regular_file(&ext) {
                entries.push((format!("{name}/ext.toml"), ext, ExtManifestKind::ExtToml));
                continue;
            }
            let manifest = path.join("manifest.toml");
            if regular_file(&manifest) {
                entries.push((
                    format!("{name}/manifest.toml"),
                    manifest,
                    ExtManifestKind::Package,
                ));
            }
        } else if ft.is_file() {
            if name == "manifest.toml" {
                entries.push((name.to_owned(), path, ExtManifestKind::Package));
            } else if name.ends_with(".toml") {
                entries.push((name.to_owned(), path, ExtManifestKind::ExtToml));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::with_capacity(entries.len());
    let mut hash_buf: Vec<u8> = Vec::new();
    let trust = states
        .trust_file
        .as_deref()
        .map(gorca_plugin_host::trust_store::read);
    for (source, path, kind) in entries {
        use std::os::unix::fs::OpenOptionsExt as _;
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                    .bits()
                    .cast_signed(),
            )
            .open(&path);
        let f = match opened {
            Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => f,
            Ok(_) => continue,
            Err(e) => {
                let mut c = ExtContribution {
                    source: source.clone(),
                    state: ExtState::Faulted,
                    ..ExtContribution::default()
                };
                c.diags.push(Diag::error(
                    &source,
                    None,
                    DiagMsg::Other(format!("extension manifest could not be read: {e}")),
                ));
                out.push(c);
                continue;
            }
        };
        let mut buf = Vec::new();
        if f.take(gorca_config::profiles::ext_manifest::MAX_EXT_MANIFEST_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .is_err()
        {
            let mut c = ExtContribution {
                source: source.clone(),
                state: ExtState::Faulted,
                ..ExtContribution::default()
            };
            c.diags.push(Diag::error(
                &source,
                None,
                DiagMsg::Other("extension manifest could not be read".to_owned()),
            ));
            out.push(c);
            continue;
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        hash_buf.extend_from_slice(source.as_bytes());
        hash_buf.push(0);
        hash_buf.push(match kind {
            ExtManifestKind::ExtToml => 1,
            ExtManifestKind::Package => 2,
        });
        hash_buf.extend_from_slice(&fnv1a(text.as_bytes()).to_le_bytes());
        let mut c = parse_extension_manifest(&source, &text, kind, ExtTier::FirstParty);
        let state = match kind {
            ExtManifestKind::ExtToml => states.ext_toml.get(&source).copied().unwrap_or({
                if states.host_faulted {
                    ExtState::Faulted
                } else {
                    ExtState::Unloaded
                }
            }),
            ExtManifestKind::Package if c.id.is_empty() => ExtState::Faulted,
            ExtManifestKind::Package => {
                let pkg_dir = path.parent().unwrap_or_else(|| Path::new("."));
                package_manifest_state(pkg_dir, &c.id, trust.as_ref())
            }
        };
        c.state = state;
        // The state is part of the content hash: becoming active/inactive republishes the
        // dictionary and symbol scope even when the manifest bytes did not change.
        hash_buf.push(0xfe);
        hash_buf.push(match state {
            ExtState::Active => 1,
            ExtState::Disabled => 2,
            ExtState::Faulted => 3,
            ExtState::Unloaded => 4,
        });
        out.push(c);
    }
    Ok((out, fnv1a(&hash_buf)))
}

/// The `(stem, text)` of every `*.toml` file of a profiles directory; a missing directory is
/// empty. Entries that are not regular files, or are too large, are skipped by the parser's
/// own size check (read at most one byte over the limit).
fn read_profile_dir(dir: &Path) -> std::io::Result<Vec<(String, String)>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt as _;
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for ent in rd.flatten().take(MAX_PROFILE_ENTRIES) {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".toml") else {
            continue;
        };
        // Regular files only, looked at without following links: a FIFO or a device would
        // block the open, a link may point anywhere (R-4).
        if !ent.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if stem.is_empty() || stem.starts_with('.') {
            continue;
        }
        let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
                    .bits()
                    .cast_signed(),
            )
            .open(ent.path())
        else {
            continue;
        };
        if !f.metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let mut buf = Vec::new();
        if f.take(gorca_config::MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        out.push((stem.to_owned(), String::from_utf8_lossy(&buf).into_owned()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Content hash of a profiles directory: what changed on disk, not who changed it.
fn profiles_hash(files: &[(String, String)]) -> u64 {
    let mut buf: Vec<u8> = Vec::new();
    for (stem, text) in files {
        buf.extend_from_slice(stem.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&fnv1a(text.as_bytes()).to_le_bytes());
    }
    fnv1a(&buf)
}

/// Create `path` and write `text`, failing if anything exists there (`O_CREAT | O_EXCL`; a
/// symlink in the way is never followed, PE-6).
fn create_exclusive(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Why a profile write did not happen.
#[derive(Debug, thiserror::Error)]
enum StepError {
    #[error("the file changed on disk")]
    Changed,
    #[error("{0}")]
    Io(std::io::Error),
    #[error("the write took longer than {WRITE_DEADLINE:?}")]
    Deadline,
    #[error("the write did not finish in time and may have landed")]
    CommitUnknown,
    #[error(transparent)]
    Edit(#[from] crate::input_file::EditError),
}

/// Why a global settings write did not happen.
#[derive(Debug, thiserror::Error)]
enum SaveTxError {
    #[error(transparent)]
    Config(#[from] gorca_config::SaveError),
    #[error(transparent)]
    Edit(#[from] crate::input_file::EditError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The outcome of a blocking file transaction bounded by `WRITE_DEADLINE` and, once it has
/// started committing, by `COMMIT_WAIT`.
#[derive(Debug)]
enum AwaitWrite<T, E> {
    /// The job finished with a result.
    Done(Result<T, E>),
    /// The job task itself failed or panicked.
    TaskFailed(tokio::task::JoinError),
    /// The deadline fired before the job started committing: it is guaranteed not to write.
    Cancelled,
    /// The job had started committing and did not finish within `COMMIT_WAIT`; its write may
    /// have landed. The job is detached; the next reload shows the actual disk state.
    Unknown,
}

/// Await a blocking file transaction up to `WRITE_DEADLINE`. On a timeout the gate decides:
/// before the job committed it is cancelled and guaranteed not to write (`Cancelled`); once it
/// started committing, its outcome is awaited for at most `commit_wait` and then reported as
/// `Unknown` rather than blocking the config task forever.
async fn await_write<T, E>(
    gate: &CommitGate,
    job: tokio::task::JoinHandle<Result<T, E>>,
) -> AwaitWrite<T, E> {
    await_write_with(gate, job, WRITE_DEADLINE, COMMIT_WAIT).await
}

async fn await_write_with<T, E>(
    gate: &CommitGate,
    mut job: tokio::task::JoinHandle<Result<T, E>>,
    deadline: Duration,
    commit_wait: Duration,
) -> AwaitWrite<T, E> {
    match tokio::time::timeout(deadline, &mut job).await {
        Ok(Ok(r)) => AwaitWrite::Done(r),
        Ok(Err(e)) => AwaitWrite::TaskFailed(e),
        Err(_) => {
            if gate.cancel() {
                AwaitWrite::Cancelled
            } else {
                match tokio::time::timeout(commit_wait, &mut job).await {
                    Ok(Ok(r)) => AwaitWrite::Done(r),
                    Ok(Err(e)) => AwaitWrite::TaskFailed(e),
                    Err(_) => AwaitWrite::Unknown,
                }
            }
        }
    }
}

/// The outcome of the `settings.save` transaction as the Reader sees it. `AwaitWrite::Unknown`
/// keeps its own typed result ("may have landed") instead of collapsing into `Failed`.
fn save_tx_outcome(aw: AwaitWrite<String, SaveTxError>) -> Result<String, SaveResult> {
    match aw {
        AwaitWrite::Done(Ok(text)) => Ok(text),
        AwaitWrite::Done(Err(SaveTxError::Edit(crate::input_file::EditError::Changed))) => {
            Err(SaveResult::FileChanged)
        }
        AwaitWrite::Done(Err(SaveTxError::Config(gorca_config::SaveError::NewerSchema(_)))) => {
            Err(SaveResult::NewerSchema)
        }
        AwaitWrite::Done(Err(e)) => {
            tracing::warn!(error = %e, "settings.save failed");
            Err(SaveResult::Failed)
        }
        AwaitWrite::Cancelled => {
            tracing::warn!("settings.save: the write timed out before it started");
            Err(SaveResult::Failed)
        }
        AwaitWrite::Unknown => {
            tracing::warn!(
                "settings.save: the committing write did not finish in time; it may have landed"
            );
            Err(SaveResult::OutcomeUnknown)
        }
        AwaitWrite::TaskFailed(e) => {
            tracing::warn!(error = %e, "settings.save: write task failed");
            Err(SaveResult::Failed)
        }
    }
}

/// The outcome of an input-profile transaction; a committing write that timed out stays typed
/// as `EditError::OutcomeUnknown`.
fn input_profile_tx_outcome(
    aw: AwaitWrite<crate::input_file::EditOutcome, crate::input_file::EditError>,
) -> Result<crate::input_file::EditOutcome, crate::input_file::EditError> {
    match aw {
        AwaitWrite::Done(r) => r,
        AwaitWrite::Cancelled => {
            tracing::warn!("input profile write timed out before it started");
            Err(crate::input_file::EditError::Failed)
        }
        AwaitWrite::Unknown => {
            tracing::warn!("input profile write did not finish in time; it may have landed");
            Err(crate::input_file::EditError::OutcomeUnknown)
        }
        AwaitWrite::TaskFailed(e) => {
            tracing::warn!(error = %e, "input profile write task failed");
            Err(crate::input_file::EditError::Failed)
        }
    }
}

#[derive(Debug)]
pub struct ConfigTask {
    pub source: ConfigSource,
    pub links: Arc<LaneLinks>,
    pub control: mpsc::Sender<ControlMsg>,
    pub requests: mpsc::Receiver<ConfigRequest>,
    /// The speech lane, which gets the language, output module and voice on every load.
    pub speech: Option<SpeechHandle>,
    /// The language the locale gives, used while `[speech] language` is empty.
    pub env_language: String,
    /// The Control1 read view this task publishes (keymap, user commands, content index).
    pub read_view: Arc<ArcSwap<ControlReadView>>,
    /// Control1 change notification (coalesced by the control server).
    pub changed: ChangedNotifier,
    /// Content edits from Control1 (keymap, dictionaries, symbols), serialized here.
    pub content: Option<mpsc::Receiver<ContentEdit>>,
}

/// What the speech server is told: the configured language, else the locale's, else `en`.
pub fn voice_setup(s: &gorca_config::SpeechSettings, env_language: &str) -> VoiceSetup {
    let language = if !s.language.trim().is_empty() {
        s.language.trim()
    } else if !env_language.is_empty() {
        env_language
    } else {
        "en"
    };
    VoiceSetup {
        language: Arc::from(language),
        output_module: Arc::from(s.output_module.trim()),
        voice: Arc::from(s.voice.trim()),
        voices: s
            .voices
            .iter()
            .map(|(lang, voice)| LangVoice {
                language: Arc::from(lang.as_str()),
                voice: Arc::from(voice.as_str()),
            })
            .collect(),
        auto_switch: s.auto_switch,
    }
}

/// `[speech] backend` of the settings file, read once before the speech lane is wired (a change
/// needs a restart). `None` when there is no readable file.
pub async fn startup_backend(path: &Path) -> Option<gorca_config::Backend> {
    let text = read_file(path).await.ok()??;
    Some(
        gorca_config::load(Some(&text), &Presets::builtin())
            .settings
            .speech
            .backend,
    )
}

/// `[experimental]` from the settings file, read once at startup (all four keys are
/// `Apply::Restart`, ADR-0036 §4.3). A missing or unreadable file is the default: all off.
pub async fn startup_experimental(path: &Path) -> gorca_config::ExperimentalSettings {
    let Ok(Some(text)) = read_file(path).await else {
        return gorca_config::ExperimentalSettings::default();
    };
    gorca_config::load(Some(&text), &Presets::builtin())
        .settings
        .experimental
}

/// `[webbridge]` from the settings file, read once at startup (ADR-0040 W-2; `Apply::Restart`).
/// A missing or unreadable file is the default: disabled.
pub async fn startup_webbridge(path: &Path) -> gorca_config::WebBridgeSettings {
    let Ok(Some(text)) = read_file(path).await else {
        return gorca_config::WebBridgeSettings::default();
    };
    gorca_config::load(Some(&text), &Presets::builtin())
        .settings
        .webbridge
}

/// `[sources]` from the settings file, read once at startup (connector lifecycle and ownership
/// preference are fixed for the process lifetime, ADR-0014 section 10). A missing or unreadable
/// file is the default: AccessKit off, default socket, AT-SPI preferred.
pub async fn startup_sources(path: &Path) -> gorca_config::SourcesSettings {
    let Ok(Some(text)) = read_file(path).await else {
        return gorca_config::SourcesSettings::default();
    };
    gorca_config::load(Some(&text), &Presets::builtin())
        .settings
        .sources
}

/// `[plugins]` and `report.synthetic_structure` from the settings file, read once at startup
/// (the plugin runtime is built then). A missing or unreadable file is the default: on.
pub async fn startup_plugins(path: &Path) -> (gorca_config::PluginsSettings, bool) {
    let Ok(Some(text)) = read_file(path).await else {
        return (
            gorca_config::PluginsSettings::default(),
            gorca_config::ReportSettings::default().synthetic_structure,
        );
    };
    let s = gorca_config::load(Some(&text), &Presets::builtin()).settings;
    (s.plugins, s.report.synthetic_structure)
}

struct State {
    facts: PlatformFacts,
    /// Hash of the text of the last load (of the empty string for a missing file).
    last_hash: u64,
    last_good: Option<Arc<LoadedSettings>>,
    /// The layouts the active keysym table was built for (the layout poll compares against it).
    layout_ids: Vec<String>,
    /// Set while a keymap build of the layout poll runs on its blocking thread.
    layout_busy: Arc<std::sync::atomic::AtomicBool>,
    /// Parse state of the profiles directory (last good parse per file, PC-0).
    loader: ProfileLoader,
    /// Hash of the profiles directory as last loaded or written by us.
    profiles_hash: u64,
    /// The files of the last good read of the directory.
    last_pfiles: Vec<(String, String)>,
    /// The last read of the directory failed: try again on the retry tick.
    profiles_failed: bool,
    /// The last good extension contributions and the hash of the manifests they came from.
    last_ext: Vec<ExtContribution>,
    ext_hash: u64,
    /// Per-file last-good dictionary/symbol layers and the compiled snapshot (ADR-0017 PI-3).
    /// Shared with an in-flight compile so a timed-out job keeps updating the same cache.
    text_loader: Arc<Mutex<TextLoader>>,
    /// A compile that exceeded its budget and is still running; its result is applied when it
    /// finishes on a later refresh instead of being discarded or started twice.
    text_inflight: Option<TextInflight>,
    text_hash: u64,
    text_snapshot: Option<Arc<TextSnapshot>>,
    text_problems: Vec<String>,
    /// The last raw read or compile failed or exceeded its budget: retry on the next tick.
    text_dirty: bool,
    /// The last raw read reported at least one file read error: retry on the next tick so a
    /// transient error (a replaced or missing file) recovers without waiting for another event.
    text_read_failed: bool,
    /// Consecutive failed raw reads (a persistent unreadable file backs off).
    text_read_failures: u32,
    /// Earliest instant the retry tick may re-read the dictionary/symbol files.
    text_retry_at: Option<Instant>,
}

impl State {
    /// Record a raw read outcome: a failure schedules the next retry with exponential backoff
    /// (a retry attempt advances it); a success clears the failure state.
    fn note_text_read(&mut self, failed: bool, retry: bool, now: Instant) {
        if failed {
            self.text_read_failed = true;
            self.text_read_failures = if retry {
                self.text_read_failures.saturating_add(1)
            } else {
                1
            };
            self.text_retry_at = Some(now + text_retry_backoff(self.text_read_failures));
        } else {
            self.text_read_failed = false;
            self.text_read_failures = 0;
            self.text_retry_at = None;
        }
    }

    /// True when the retry tick should read the text files: a compile dirty flag retries at
    /// once, while a read failure waits for its backoff even if the compile flag was also set
    /// by the failed read.
    fn text_retry_wanted(&self, now: Instant) -> bool {
        if self.text_read_failed {
            self.text_retry_at.is_none_or(|at| now >= at)
        } else {
            self.text_dirty
        }
    }
}

/// Exponential backoff for repeated raw read failures: 3 s, 6 s, 12 s, ... capped at 5 min.
fn text_retry_backoff(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(8);
    WATCH_RETRY.saturating_mul(1u32 << exp).min(MAX_TEXT_RETRY)
}

struct TextInflight {
    hash: u64,
    job: tokio::task::JoinHandle<TextLoad>,
}

fn lock_loader(loader: &Mutex<TextLoader>) -> std::sync::MutexGuard<'_, TextLoader> {
    loader.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ConfigTask {
    fn publish(&self, b: &Built) {
        self.links.keymap.store(Arc::new(b.compiled.keymap.clone()));
        self.links.settings.store(Arc::new(b.compiled.lane.clone()));
        {
            let mut view = (**self.read_view.load()).clone();
            view.keymap = b.keymap.clone();
            view.user_commands.clone_from(&b.user_commands);
            self.read_view.store(Arc::new(view));
        }
        if let Some(speech) = &self.speech {
            let setup = voice_setup(&b.loaded.settings.speech, &self.env_language);
            speech.control(SpeechControl::SetVoice(setup));
        }
        notify_settings_reload(&self.changed);
    }

    async fn send(&self, m: SettingsMsg) {
        let send = self.control.send(ControlMsg::Settings(m));
        if tokio::time::timeout(Duration::from_millis(250), send)
            .await
            .is_err()
        {
            tracing::warn!("the reader did not take a settings message in time");
        }
    }

    async fn facts(&self) -> PlatformFacts {
        if self.source.no_probe {
            // No gsettings, but an explicit layout list (tests, the e2e rig) still counts.
            let mut f = self.source.overrides.apply(PlatformFacts::default());
            if let Some(l) = &self.source.overrides.layouts {
                f.keysyms = crate::platform::keysyms(
                    crate::platform::parse_layout_list(l),
                    f.xkb_options.clone(),
                )
                .await;
            }
            f
        } else {
            probe(&self.source.overrides).await
        }
    }

    /// The layouts in effect: the override when given, else the input sources `gsettings`
    /// reports (`None`: unreadable).
    async fn layout_ids(&self) -> Option<Vec<String>> {
        match &self.source.overrides.layouts {
            Some(l) => Some(crate::platform::parse_layout_list(l)),
            None => crate::platform::poll_sources().await,
        }
    }

    /// One tick of the layout poll: read only the `sources` key, and rebuild the table only
    /// when the layouts differ. A failed read or build keeps the table in force and says so.
    async fn poll_layouts(&self, st: &mut State) {
        let Some(ids) = self.layout_ids().await else {
            tracing::debug!("input sources unreadable: keeping the keysym table");
            return;
        };
        if ids == st.layout_ids {
            return;
        }
        match crate::platform::try_keysyms(
            ids.clone(),
            st.facts.xkb_options.clone(),
            &st.layout_busy,
        )
        .await
        {
            Ok(table) => {
                st.layout_ids = ids;
                if table != st.facts.keysyms {
                    tracing::info!("the keyboard layouts changed: grabs rebuilt");
                    st.facts.keysyms = table;
                    self.reload(st, LoadCause::Layouts).await;
                }
            }
            Err(e) => {
                tracing::warn!(error = ?e, "the keysym table for the new layouts was not built in time: keeping the previous table, will retry");
            }
        }
    }

    /// `<settings dir>/profiles`.
    fn profiles_dir(&self) -> Option<PathBuf> {
        Some(self.config_dir()?.join("profiles"))
    }

    /// The directory holding `gorca.toml`, `profiles/`, `dictionaries/` and `symbols-*.dic`.
    fn config_dir(&self) -> Option<PathBuf> {
        let dir = self
            .source
            .path
            .as_ref()?
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Some(dir.to_path_buf())
    }

    /// `<settings dir>/dictionaries`.
    fn dictionaries_dir(&self) -> Option<PathBuf> {
        Some(self.config_dir()?.join("dictionaries"))
    }

    /// Read the dictionary/symbol/extension data files off the loop with a deadline.
    async fn read_text_raw(&self, exts: &[ExtContribution]) -> (Option<TextRaw>, Option<String>) {
        if self.source.safe_mode {
            // ADR-0011 section 2.9: no user dictionaries or symbols in safe mode.
            return (Some(TextRaw::default()), None);
        }
        let Some(config_dir) = self.config_dir() else {
            // No settings file (defaults-only): shipped data only.
            return (Some(TextRaw::default()), None);
        };
        let ext_dir = self
            .source
            .ext_dir
            .clone()
            .filter(|d| !d.as_os_str().is_empty());
        let exts = exts.to_vec();
        let job = tokio::task::spawn_blocking(move || {
            dict_load::read_raw(Some(&config_dir), ext_dir.as_deref(), &exts)
        });
        match tokio::time::timeout(READ_DEADLINE, job).await {
            Ok(Ok(raw)) => (Some(raw), None),
            Ok(Err(_)) | Err(_) => (
                None,
                Some("reading the dictionary files failed or took too long".to_owned()),
            ),
        }
    }

    /// Compile (or reuse) the dictionary and symbol snapshot, send it to the Reader when it
    /// changed and return its diagnostics for `report_problems`. A failed or slow read or
    /// compile keeps the last good snapshot and sets the dirty flag for the retry tick.
    async fn refresh_text(
        &self,
        st: &mut State,
        raw: Option<TextRaw>,
        read_err: Option<String>,
        pfiles: &[(String, String)],
    ) -> (Vec<String>, Option<Arc<TextSnapshot>>) {
        self.refresh_text_with_budget(st, raw, read_err, pfiles, TEXT_COMPILE_BUDGET)
            .await
    }

    /// `refresh_text` with an explicit compile budget (tests force the timeout path).
    async fn refresh_text_with_budget(
        &self,
        st: &mut State,
        raw: Option<TextRaw>,
        read_err: Option<String>,
        pfiles: &[(String, String)],
        budget: Duration,
    ) -> (Vec<String>, Option<Arc<TextSnapshot>>) {
        // Apply a compile from an earlier call that has finished in the meantime. The compile
        // updates the shared loader, so a timed-out job is never lost or compiled twice.
        let mut completed: Option<TextLoad> = None;
        if let Some(inflight) = st.text_inflight.take() {
            if inflight.job.is_finished() {
                match inflight.job.await {
                    Ok(load) => {
                        st.text_hash = inflight.hash;
                        completed = Some(load);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "the dictionary compiler task failed; keeping the last good snapshot");
                        st.text_dirty = true;
                    }
                }
            } else {
                st.text_inflight = Some(inflight);
            }
        }
        let mut applied: Option<(Vec<String>, Arc<TextSnapshot>)> = None;
        if let Some(load) = completed {
            let TextLoad { snapshot, problems } = load;
            st.text_problems.clone_from(&problems);
            st.text_snapshot = Some(Arc::clone(&snapshot));
            st.text_dirty = false;
            for p in &problems {
                tracing::warn!(problem = %p, "dictionary");
            }
            // A newer raw read may have arrived while the old compile ran.
            if let Some(raw) = &raw
                && dict_load::raw_hash(raw, pfiles) != st.text_hash
            {
                st.text_dirty = true;
            }
            if !st.text_dirty || raw.is_none() {
                return (problems, Some(snapshot));
            }
            applied = Some((problems, snapshot));
        }
        if st.text_inflight.is_some() {
            // Still compiling: do not start a second compile or discard the cache.
            st.text_dirty = true;
            return (st.text_problems.clone(), applied.map(|(_, s)| s));
        }
        let Some(raw) = raw else {
            st.text_dirty = true;
            let mut problems = st.text_problems.clone();
            if let Some(e) = read_err {
                problems.push(e);
            }
            return (problems, applied.map(|(_, s)| s));
        };
        let hash = dict_load::raw_hash(&raw, pfiles);
        let changed = hash != st.text_hash || st.text_snapshot.is_none() || st.text_dirty;
        if !changed {
            return (st.text_problems.clone(), applied.map(|(_, s)| s));
        }
        let loader = Arc::clone(&st.text_loader);
        let pfiles = pfiles.to_vec();
        let mut job = tokio::task::spawn_blocking(move || {
            let mut loader = lock_loader(&loader);
            loader.load(&raw, &pfiles)
        });
        match tokio::time::timeout(budget, &mut job).await {
            Ok(Ok(load)) => Self::apply_text_load(st, hash, load),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the dictionary compiler failed; keeping the last good snapshot");
                st.text_dirty = true;
                let fallback = applied.map(|(_, s)| s);
                (st.text_problems.clone(), fallback)
            }
            Err(_) => {
                tracing::warn!(
                    "the dictionary compile took longer than {budget:?}; keeping the last good snapshot"
                );
                st.text_inflight = Some(TextInflight { hash, job });
                st.text_dirty = true;
                let fallback = applied.map(|(_, s)| s);
                (st.text_problems.clone(), fallback)
            }
        }
    }

    fn apply_text_load(
        st: &mut State,
        hash: u64,
        load: TextLoad,
    ) -> (Vec<String>, Option<Arc<TextSnapshot>>) {
        st.text_hash = hash;
        st.text_dirty = false;
        st.text_problems.clone_from(&load.problems);
        st.text_snapshot = Some(Arc::clone(&load.snapshot));
        for p in &load.problems {
            tracing::warn!(problem = %p, "dictionary");
        }
        (load.problems, Some(load.snapshot))
    }

    /// The profile files, read off the loop with a deadline (home may be on NFS or FUSE).
    async fn read_profiles(&self) -> (Option<Vec<(String, String)>>, Option<Diag>) {
        if self.source.safe_mode {
            return (Some(Vec::new()), None);
        }
        let Some(dir) = self.profiles_dir() else {
            return (Some(Vec::new()), None);
        };
        let job = tokio::task::spawn_blocking(move || read_profile_dir(&dir));
        match tokio::time::timeout(READ_DEADLINE, job).await {
            Ok(Ok(Ok(files))) => (Some(files), None),
            Ok(Ok(Err(e))) => (
                None,
                Some(Diag::error(
                    "profiles",
                    None,
                    DiagMsg::Other(format!("the profiles directory could not be read: {e}")),
                )),
            ),
            Ok(Err(_)) | Err(_) => (
                None,
                Some(Diag::error(
                    "profiles",
                    None,
                    DiagMsg::Other(
                        "reading the profiles directory failed or took too long".to_owned(),
                    ),
                )),
            ),
        }
    }

    /// The extension manifests, read off the loop with a deadline. `None` on a failed or slow
    /// read: the last good contributions stay (PC-0 like the profile files).
    async fn read_extensions(&self) -> (Option<(Vec<ExtContribution>, u64)>, Option<Diag>) {
        let Some(dir) = self
            .source
            .ext_dir
            .clone()
            .filter(|d| !d.as_os_str().is_empty())
        else {
            return (Some((Vec::new(), 0)), None);
        };
        let states = self.source.ext_states.clone();
        let job = tokio::task::spawn_blocking(move || read_ext_dir(&dir, &states));
        match tokio::time::timeout(READ_DEADLINE, job).await {
            Ok(Ok(Ok(read))) => (Some(read), None),
            Ok(Ok(Err(e))) => (
                None,
                Some(Diag::error(
                    "extensions",
                    None,
                    DiagMsg::Other(format!("the extension directory could not be read: {e}")),
                )),
            ),
            Ok(Err(_)) | Err(_) => (
                None,
                Some(Diag::error(
                    "extensions",
                    None,
                    DiagMsg::Other(
                        "reading the extension directory failed or took too long".to_owned(),
                    ),
                )),
            ),
        }
    }

    /// Compile the profile layers of this load and put them, with their problems, into `b`.
    #[allow(clippy::too_many_arguments)]
    fn attach_profiles(
        &self,
        b: &mut Built,
        st: &mut State,
        files: &[(String, String)],
        read_err: Option<Diag>,
        global_text: Option<&str>,
        exts: &[ExtContribution],
        ext_err: Option<Diag>,
    ) {
        let mut ext_layers = merge_contributions(exts.iter().cloned());
        let global_ext = parse_global_ext(global_text, &ext_layers.schema);
        ext_layers.user_ext = global_ext.values;
        for d in global_ext.diags {
            ext_layers.diags.push(("ext".to_owned(), d));
        }
        let mut layers =
            build_layers_with(&b.patch, b.loaded.hash, files, &ext_layers, &mut st.loader);
        {
            // The speech language of the environment is the lowest layer under an empty
            // setting (the same rule `fill_language` applies to the plain settings).
            let base = Arc::make_mut(&mut layers.base);
            if base.defaults.speech.language.trim().is_empty() && !self.env_language.is_empty() {
                self.env_language
                    .clone_into(&mut base.defaults.speech.language);
            }
            if let Some(k) = gorca_config::KeyId::of("speech", "language")
                && matches!(base.user.file.get(k), Some(gorca_config::Value::Str(v)) if v.trim().is_empty())
            {
                base.user.file.remove(k);
            }
        }
        let mut extra: Vec<Arc<str>> = Vec::new();
        for (stem, d) in &layers.diags {
            extra.push(Arc::from(if stem.is_empty() {
                format!("profiles: {d}")
            } else {
                format!("profile {stem}: {d}")
            }));
        }
        if let Some(e) = read_err {
            extra.push(Arc::from(e.to_string()));
        }
        if let Some(e) = ext_err {
            extra.push(Arc::from(e.to_string()));
        }
        let l = Arc::make_mut(&mut b.loaded);
        for p in &extra {
            l.problems.push(Arc::clone(p));
            l.problems_hash ^= fnv1a(p.as_bytes());
        }
        l.profiles = Some(Arc::new(layers));
    }

    async fn read(&self) -> (Option<String>, Option<Diag>) {
        let Some(path) = &self.source.path else {
            return (None, None);
        };
        match read_file(path).await {
            Ok(t) => (t, None),
            Err(e) => (
                None,
                Some(Diag::error("", None, DiagMsg::Other(e.to_string()))),
            ),
        }
    }

    /// Load from disk and publish. `startup` publishes even a bad file (as defaults); later
    /// loads keep the last good settings when the file is bad or unreadable (HR-2).
    async fn reload(&self, st: &mut State, cause: LoadCause) {
        self.reload_with(st, cause, false).await;
    }

    /// `retry` marks a retry-tick attempt after a text read failure, which advances the
    /// persistent-error backoff.
    async fn reload_with(&self, st: &mut State, cause: LoadCause, retry: bool) {
        let (text, read_err) = self.read().await;
        let (read, perr) = self.read_profiles().await;
        // A failed or slow read of the directory keeps what was loaded (R-3): the profiles and
        // the unsaved edits of this session survive, and the read is retried.
        let (pfiles, phash) = match read {
            Some(f) => {
                let h = profiles_hash(&f);
                st.last_pfiles.clone_from(&f);
                (f, h)
            }
            None => (st.last_pfiles.clone(), st.profiles_hash),
        };
        st.profiles_failed = perr.is_some();
        let (ext_read, eerr) = self.read_extensions().await;
        let (exts, ehash) = match ext_read {
            Some((c, h)) => (c, h),
            None => (st.last_ext.clone(), st.ext_hash),
        };
        let (raw, terr) = self.read_text_raw(&exts).await;
        let raw_hash = raw.as_ref().map(|r| dict_load::raw_hash(r, &pfiles));
        // A read error keeps the last-good layer for that file; remember to retry even if the
        // error hash itself does not change, so the layer recovers after a transient failure.
        // Persistent errors back off instead of reloading everything every tick (SF-11).
        let text_failed = raw.as_ref().is_none_or(|r| !r.read_errors.is_empty());
        st.note_text_read(text_failed, retry, Instant::now());
        let hash = fnv1a(text.as_deref().unwrap_or("").as_bytes());
        // Content, not provenance: the file is reloaded whenever its text differs from what is
        // active. Our own save sets `last_hash`, so its inotify event changes nothing, and a
        // later revert to that same text is a real change (F5). The same holds for the profile
        // files, the extension manifests and the dictionary/symbol files.
        if cause == LoadCause::FileChanged
            && hash == st.last_hash
            && phash == st.profiles_hash
            && ehash == st.ext_hash
            && raw_hash == Some(st.text_hash)
            && !st.text_dirty
            && !st.profiles_failed
            && !st.text_read_failed
        {
            return;
        }
        let mut b = build(text.as_deref(), &st.facts, cause);
        fill_language(&mut b, &self.env_language);
        self.attach_profiles(&mut b, st, &pfiles, perr, text.as_deref(), &exts, eerr);
        let raw_view = raw.clone();
        let (text_problems, text_snapshot) = self.refresh_text(st, raw, terr, &pfiles).await;
        if let Some(rawv) = &raw_view {
            let (dicts, syms) = crate::dict_files::build_index(
                self.config_dir().as_deref(),
                self.source.ext_dir.as_deref(),
                rawv,
                &pfiles,
                &exts,
            );
            let text_view = text_snapshot.clone().or_else(|| st.text_snapshot.clone());
            let mut view = (**self.read_view.load()).clone();
            view.dictionaries = dicts;
            view.symbols = syms;
            view.text = text_view;
            self.read_view.store(Arc::new(view));
        }
        if !text_problems.is_empty() {
            let l = Arc::make_mut(&mut b.loaded);
            for p in &text_problems {
                let p: Arc<str> = Arc::from(p.as_str());
                l.problems.push(Arc::clone(&p));
                l.problems_hash ^= fnv1a(p.as_bytes());
            }
        }
        let startup = cause == LoadCause::Startup;
        if (read_err.is_some() || !b.file_ok)
            && !startup
            && let Some(good) = &st.last_good
        {
            let mut keep = (**good).clone();
            keep.cause = cause;
            keep.problems.clone_from(&b.loaded.problems);
            if let Some(e) = read_err {
                keep.problems.push(Arc::from(e.to_string()));
            }
            keep.problems_hash = fnv1a(
                keep.problems
                    .iter()
                    .flat_map(|p| p.bytes())
                    .collect::<Vec<_>>()
                    .as_slice(),
            );
            tracing::warn!(
                problems = keep.problems.len(),
                "settings file is bad; keeping the last good settings"
            );
            st.last_hash = hash;
            if let Some(snapshot) = text_snapshot {
                notify_text_reload(&self.changed);
                self.send(SettingsMsg::Text(snapshot)).await;
            }
            self.send(SettingsMsg::Loaded(Arc::new(keep))).await;
            return;
        }
        if let Some(e) = read_err {
            let mut l = (*b.loaded).clone();
            l.problems.push(Arc::from(e.to_string()));
            l.problems_hash ^= fnv1a(e.to_string().as_bytes());
            b.loaded = Arc::new(l);
        }
        for p in &b.loaded.problems {
            tracing::warn!(problem = %p, "settings");
        }
        st.last_hash = hash;
        st.profiles_hash = phash;
        st.ext_hash = ehash;
        st.last_ext = exts;
        if b.file_ok {
            st.last_good = Some(Arc::clone(&b.loaded));
        }
        self.publish(&b);
        if let Some(snapshot) = text_snapshot {
            notify_text_reload(&self.changed);
            self.send(SettingsMsg::Text(snapshot)).await;
        }
        self.send(SettingsMsg::Loaded(Arc::clone(&b.loaded))).await;
    }

    /// Write one planned step under the shared settings lock. A profile file that must not
    /// exist yet is created with `O_CREAT | O_EXCL` (PE-6); any other write first checks that
    /// the file is still what the plan was made from (PE-5) and then replaces it atomically.
    async fn write_step(&self, step: &WriteStep) -> Result<(), StepError> {
        let text = step.text.clone();
        let lock_owner = self.source.path.clone();
        let Some(lock_path) = lock_owner else {
            return Err(StepError::Io(std::io::Error::other(
                "no settings file path",
            )));
        };
        match &step.file {
            FileId::Global => {
                let path = lock_path;
                let expect = step.expect_hash;
                let upgraded_from = step.upgraded_from;
                let gate = Arc::new(CommitGate::new());
                let gate_job = Arc::clone(&gate);
                let job = tokio::task::spawn_blocking(move || -> Result<(), StepError> {
                    let _lock = lock_settings(&path).map_err(StepError::Io)?;
                    let original = match std::fs::read(&path) {
                        Ok(b) => b,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                        Err(e) => return Err(StepError::Io(e)),
                    };
                    let current = std::str::from_utf8(&original)
                        .map_err(|_| StepError::Edit(crate::input_file::EditError::NotUtf8))?;
                    if fnv1a(current.as_bytes()) != expect {
                        return Err(StepError::Changed);
                    }
                    if !gate_job.enter_commit() {
                        return Err(StepError::Deadline);
                    }
                    if let Some(old) = upgraded_from {
                        backup_existing(&path, old, &original).map_err(StepError::Io)?;
                    }
                    replace_atomic(&path, text.as_bytes()).map_err(StepError::Io)?;
                    Ok(())
                });
                match await_write(&gate, job).await {
                    AwaitWrite::Done(Ok(())) => Ok(()),
                    AwaitWrite::Done(Err(e)) => Err(e),
                    AwaitWrite::TaskFailed(e) => {
                        Err(StepError::Io(std::io::Error::other(e.to_string())))
                    }
                    AwaitWrite::Cancelled => Err(StepError::Deadline),
                    AwaitWrite::Unknown => Err(StepError::CommitUnknown),
                }
            }
            FileId::Profile(id) => {
                let Some(dir) = self.profiles_dir() else {
                    return Err(StepError::Io(std::io::Error::other(
                        "no settings file path",
                    )));
                };
                if !is_valid_file_id(id) {
                    return Err(StepError::Io(std::io::Error::other("invalid profile id")));
                }
                let path = dir.join(format!("{id}.toml"));
                if step.delete {
                    let dir_owned = dir.clone();
                    let name = format!("{id}.toml");
                    let expect = step.expect_hash;
                    let gate = Arc::new(CommitGate::new());
                    let gate_job = Arc::clone(&gate);
                    let job = tokio::task::spawn_blocking(move || -> Result<(), StepError> {
                        let _lock = lock_settings(&lock_path).map_err(StepError::Io)?;
                        let dir_fd = rustix::fs::open(
                            &dir_owned,
                            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                            Mode::empty(),
                        )
                        .map_err(|e| StepError::Io(e.into()))?;
                        let fd = match rustix::fs::openat(
                            &dir_fd,
                            name.as_str(),
                            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                            Mode::empty(),
                        ) {
                            Ok(f) => f,
                            Err(e) if e == rustix::io::Errno::NOENT => {
                                return Err(StepError::Changed);
                            }
                            Err(e) => return Err(StepError::Io(e.into())),
                        };
                        let st = rustix::fs::fstat(&fd).map_err(|e| StepError::Io(e.into()))?;
                        if !matches!(FileType::from_raw_mode(st.st_mode), FileType::RegularFile) {
                            return Err(StepError::Changed);
                        }
                        let mut file = std::fs::File::from(fd);
                        let mut buf = Vec::new();
                        file.by_ref()
                            .take(gorca_config::MAX_FILE_BYTES as u64 + 1)
                            .read_to_end(&mut buf)
                            .map_err(StepError::Io)?;
                        drop(file);
                        if fnv1a(&buf) != expect {
                            return Err(StepError::Changed);
                        }
                        if !gate_job.enter_commit() {
                            return Err(StepError::Deadline);
                        }
                        rustix::fs::unlinkat(&dir_fd, name.as_str(), AtFlags::empty())
                            .map_err(|e| StepError::Io(e.into()))?;
                        Ok(())
                    });
                    return match await_write(&gate, job).await {
                        AwaitWrite::Done(Ok(())) => Ok(()),
                        AwaitWrite::Done(Err(e)) => Err(e),
                        AwaitWrite::TaskFailed(e) => {
                            Err(StepError::Io(std::io::Error::other(e.to_string())))
                        }
                        AwaitWrite::Cancelled => Err(StepError::Deadline),
                        AwaitWrite::Unknown => Err(StepError::CommitUnknown),
                    };
                }
                let expect = step.expect_hash;
                let create = step.create;
                let upgraded_from = step.upgraded_from;
                let gate = Arc::new(CommitGate::new());
                let gate_job = Arc::clone(&gate);
                let job = tokio::task::spawn_blocking(move || -> Result<(), StepError> {
                    let _lock = lock_settings(&lock_path).map_err(StepError::Io)?;
                    if create {
                        if !gate_job.enter_commit() {
                            return Err(StepError::Deadline);
                        }
                        return match create_exclusive(&path, &text) {
                            Ok(()) => Ok(()),
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                Err(StepError::Changed)
                            }
                            Err(e) => Err(StepError::Io(e)),
                        };
                    }
                    let now = std::fs::read(&path).map_err(StepError::Io)?;
                    if fnv1a(&now) != expect {
                        return Err(StepError::Changed);
                    }
                    if !gate_job.enter_commit() {
                        return Err(StepError::Deadline);
                    }
                    if let Some(old) = upgraded_from {
                        backup_existing(&path, old, &now).map_err(StepError::Io)?;
                    }
                    replace_atomic(&path, text.as_bytes()).map_err(StepError::Io)?;
                    Ok(())
                });
                match await_write(&gate, job).await {
                    AwaitWrite::Done(Ok(())) => Ok(()),
                    AwaitWrite::Done(Err(e)) => Err(e),
                    AwaitWrite::TaskFailed(e) => {
                        Err(StepError::Io(std::io::Error::other(e.to_string())))
                    }
                    AwaitWrite::Cancelled => Err(StepError::Deadline),
                    AwaitWrite::Unknown => Err(StepError::CommitUnknown),
                }
            }
        }
    }

    /// The text of the files a plan is made against.
    async fn disk_view(
        &self,
        snapshot: &gorca_config::profiles::ProfileSnapshot,
    ) -> Option<gorca_config::profiles::DiskView> {
        let global = match &self.source.path {
            Some(p) => read_file(p).await.ok().flatten(),
            None => None,
        };
        // A directory that cannot be read cannot be planned against.
        let (files, _) = self.read_profiles().await;
        let _ = snapshot;
        Some(gorca_config::profiles::DiskView {
            global,
            profiles: files?.into_iter().collect(),
        })
    }

    /// `settings.save`, `profiles.save_global` and its second press: plan against the files on
    /// disk, write in plan order, and tell the Reader how far it got (SG-5).
    async fn save_profiles(&self, st: &mut State, req: SaveProfiles) {
        let SaveProfiles { id, snapshot, kind } = req;
        let reply = |plan: Option<Arc<SavePlan>>, outcome: ProfileSaveOutcome, kind: SaveKind| {
            SettingsMsg::ProfilesSaved(Arc::new(ProfilesSaved {
                id,
                plan,
                outcome,
                kind,
            }))
        };
        if self.source.path.is_none() {
            self.send(reply(None, ProfileSaveOutcome::Failed { done: 0 }, kind))
                .await;
            return;
        }
        let Some(disk) = self.disk_view(&snapshot).await else {
            self.send(reply(None, ProfileSaveOutcome::Failed { done: 0 }, kind))
                .await;
            return;
        };
        let planned = match &kind {
            SaveKind::All => snapshot.plan_save(&disk),
            SaveKind::Global { profile_id, focus } => {
                snapshot.plan_save_global(&focus.facts(), profile_id, false, &disk)
            }
            SaveKind::Everywhere { keys, except } => {
                snapshot.plan_apply_everywhere(keys, except, &disk)
            }
        };
        let plan = match planned {
            Ok(p) => p,
            Err(r) => {
                let outcome = match r {
                    SaveRefusal::Text(gorca_config::SaveError::NewerSchema(_)) => {
                        ProfileSaveOutcome::NewerSchema
                    }
                    other => ProfileSaveOutcome::Refused(other),
                };
                self.send(reply(None, outcome, kind)).await;
                return;
            }
        };
        let total = plan.steps.len();
        let mut done = 0usize;
        let mut failed = false;
        let mut unknown = false;
        for step in &plan.steps {
            match self.write_step(step).await {
                Ok(()) => {
                    done += 1;
                    if step.file == FileId::Global {
                        st.last_hash = fnv1a(step.text.as_bytes());
                    }
                }
                Err(StepError::CommitUnknown) => {
                    tracing::warn!(
                        "profile save: a committing write did not finish in time; it may have landed"
                    );
                    unknown = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "profile save: a write failed");
                    failed = true;
                    break;
                }
            }
        }
        if done > 0 {
            // What is on disk now is what we wrote: the watcher's event is not a change.
            if let (Some(files), _) = self.read_profiles().await {
                st.profiles_hash = profiles_hash(&files);
                st.last_pfiles = files;
            }
            if plan
                .steps
                .iter()
                .take(done)
                .any(|s| s.file == FileId::Global)
                && let Some(path) = &self.source.path
                && let Ok(Some(text)) = read_file(path).await
            {
                // The lane settings follow the saved global file.
                let mut b = build(Some(&text), &st.facts, LoadCause::Saved);
                fill_language(&mut b, &self.env_language);
                if b.file_ok {
                    self.publish(&b);
                }
            }
        }
        let outcome = if unknown {
            ProfileSaveOutcome::OutcomeUnknown { done }
        } else if failed {
            ProfileSaveOutcome::Failed { done }
        } else {
            ProfileSaveOutcome::Written { done, total }
        };
        self.send(reply(Some(Arc::new(plan)), outcome, kind)).await;
    }

    async fn save(&self, st: &mut State, overlay: gorca_config::Overlay) {
        let Some(path) = self.source.path.clone() else {
            self.send(SettingsMsg::SaveResult(SaveResult::Failed)).await;
            return;
        };
        let expect = st.last_hash;
        let gate = Arc::new(CommitGate::new());
        let gate_job = Arc::clone(&gate);
        let job = tokio::task::spawn_blocking(move || -> Result<String, SaveTxError> {
            let _lock = lock_settings(&path)?;
            let original = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(SaveTxError::Io(e)),
            };
            let current = std::str::from_utf8(&original)
                .map_err(|_| SaveTxError::Edit(crate::input_file::EditError::NotUtf8))?;
            // HR-5: only if the file is still what we loaded.
            if fnv1a(current.as_bytes()) != expect {
                return Err(SaveTxError::Edit(crate::input_file::EditError::Changed));
            }
            let saved = gorca_config::save(current, &overlay)?;
            if !gate_job.enter_commit() {
                return Err(SaveTxError::Edit(crate::input_file::EditError::Failed));
            }
            if let Some(old) = saved.upgraded_from {
                backup_existing(&path, old, &original)?;
            }
            replace_atomic(&path, saved.text.as_bytes())?;
            Ok(saved.text)
        });
        let new_text = match save_tx_outcome(await_write(&gate, job).await) {
            Ok(text) => text,
            Err(r) => {
                self.send(SettingsMsg::SaveResult(r)).await;
                return;
            }
        };
        st.last_hash = fnv1a(new_text.as_bytes());
        let mut b = build(Some(&new_text), &st.facts, LoadCause::Saved);
        fill_language(&mut b, &self.env_language);
        if b.file_ok {
            st.last_good = Some(Arc::clone(&b.loaded));
        }
        self.publish(&b);
        self.send(SettingsMsg::Loaded(b.loaded)).await;
    }

    /// `input.profile_toggle` (ADR-0032 UP-3/UP-6): one targeted `[[input.profile]]` edit with
    /// the shared lock, content-hash check, comments kept and atomic rename. The answer carries
    /// the new lookup map; no `Loaded` message is sent and no other setting is touched.
    async fn save_input_profile(&self, st: &mut State, req: SaveInputProfile) {
        let SaveInputProfile { id, edit } = req;
        let reply = |outcome: InputProfileOutcome,
                     profiles: Option<gorca_config::InputProfiles>| {
            SettingsMsg::InputProfileSaved(Arc::new(InputProfileSaved {
                id,
                outcome,
                profiles,
            }))
        };
        let Some(path) = self.source.path.clone() else {
            self.send(reply(InputProfileOutcome::Failed, None)).await;
            return;
        };
        let expect = st.last_hash;
        let gate = Arc::new(CommitGate::new());
        let gate_job = Arc::clone(&gate);
        let job = tokio::task::spawn_blocking(move || {
            crate::input_file::edit_input_profiles_gated(
                &path,
                &edit,
                Some(expect),
                Some(&gate_job),
            )
        });
        let result = input_profile_tx_outcome(await_write(&gate, job).await);
        match result {
            Ok(out) => {
                st.last_hash = out.hash;
                if let Some(old) = out.upgraded_from {
                    tracing::info!(
                        target: "gorca_daemon::config",
                        what = "input_profile_migrated",
                        from_schema = old,
                    );
                }
                let mut b = build(Some(&out.text), &st.facts, LoadCause::Saved);
                fill_language(&mut b, &self.env_language);
                let profiles = b.loaded.input_profiles.clone();
                if b.file_ok {
                    st.last_good = Some(Arc::clone(&b.loaded));
                }
                // No host, application name or key text in a log (UP-9): the outcome only.
                tracing::info!(
                    target: "gorca_daemon::config",
                    what = "input_profile_written",
                );
                self.send(reply(InputProfileOutcome::Written, Some(profiles)))
                    .await;
            }
            Err(crate::input_file::EditError::Changed) => {
                self.send(reply(InputProfileOutcome::FileChanged, None))
                    .await;
            }
            Err(crate::input_file::EditError::NewerSchema) => {
                self.send(reply(InputProfileOutcome::NewerSchema, None))
                    .await;
            }
            Err(crate::input_file::EditError::OutcomeUnknown) => {
                self.send(reply(InputProfileOutcome::OutcomeUnknown, None))
                    .await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "input profile write failed");
                self.send(reply(InputProfileOutcome::Failed, None)).await;
            }
        }
    }

    fn watcher(&self) -> Option<EventWatch> {
        let path = self.source.path.as_ref()?;
        let dir = self.config_dir()?;
        let name = path.file_name()?.to_owned();
        let ino = Inotify::init().ok()?;
        let mask = WatchMask::CLOSE_WRITE
            | WatchMask::MOVED_TO
            | WatchMask::MOVED_FROM
            | WatchMask::CREATE
            | WatchMask::DELETE;
        let settings_wd = ino.watches().add(&dir, mask).ok()?;
        // The profiles and dictionaries directories may not exist yet: the retry tick adds
        // their watches later, and any directory creation event asks for a reload.
        let profiles_wd = self
            .profiles_dir()
            .and_then(|pd| ino.watches().add(pd, mask).ok());
        let dicts_wd = self
            .dictionaries_dir()
            .and_then(|dd| ino.watches().add(dd, mask).ok());
        let stream = ino.into_event_stream([0u8; 1024]).ok()?;
        Some(EventWatch {
            stream,
            name,
            settings_wd,
            profiles_wd,
            dicts_wd,
        })
    }

    /// Open the event stream of the watcher over the config directory and the directories that
    /// exist now.
    fn open_events(&self) -> Option<EventWatch> {
        self.watcher()
    }

    /// Is there a profiles directory that the watcher does not cover?
    fn profiles_unwatched(&self, events: Option<&EventWatch>) -> bool {
        events.is_none_or(|e| e.profiles_wd.is_none())
            && self.profiles_dir().is_some_and(|d| d.is_dir())
    }

    /// Is there a dictionaries directory that the watcher does not cover?
    fn dicts_unwatched(&self, events: Option<&EventWatch>) -> bool {
        events.is_none_or(|e| e.dicts_wd.is_none())
            && self.dictionaries_dir().is_some_and(|d| d.is_dir())
    }

    /// One Control1 content edit, serialized with every other config-task write.
    async fn content_edit(&self, st: &mut State, edit: ContentEdit) {
        match edit {
            ContentEdit::Keymap {
                ctx,
                chord,
                cmd,
                reply,
            } => {
                let out = self.keymap_edit(st, ctx, chord, cmd).await;
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::DictPutRule { id, rule, reply } => {
                let out = match self.dict_cfg() {
                    Ok((dir, settings)) => {
                        self.dict_edit(move || {
                            let target =
                                crate::dict_files::resolve_dict_target(&id, &dir, None, &[])?;
                            if !target.writable {
                                return Err(ContentError::new("read-only", id));
                            }
                            crate::dict_files::put_dict_rule(&target, &rule, settings.as_deref())
                                .map(|(_, done)| done)
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::DictDeleteRule { id, rule_id, reply } => {
                let out = match self.dict_cfg() {
                    Ok((dir, settings)) => {
                        self.dict_edit(move || {
                            let target =
                                crate::dict_files::resolve_dict_target(&id, &dir, None, &[])?;
                            if !target.writable {
                                return Err(ContentError::new("read-only", id));
                            }
                            crate::dict_files::delete_dict_rule(
                                &target,
                                rule_id,
                                settings.as_deref(),
                            )
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::DictImport {
                id,
                format,
                bytes,
                lang,
                reply,
            } => {
                let out = match self.dict_cfg() {
                    Ok((dir, settings)) => {
                        self.dict_edit(move || {
                            let target =
                                crate::dict_files::resolve_dict_target(&id, &dir, None, &[])?;
                            if !target.writable {
                                return Err(ContentError::new("read-only", id));
                            }
                            crate::dict_files::import_dict(
                                &target,
                                &format,
                                &bytes,
                                lang.as_deref(),
                                settings.as_deref(),
                            )
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::SymPutRule { tag, rule, reply } => {
                let out = match self.dict_cfg() {
                    Ok((dir, _)) => {
                        self.dict_edit(move || {
                            crate::dict_files::put_sym_rule(&tag, &rule, &dir).map(|(_, done)| done)
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::SymDeleteRule {
                tag,
                rule_id,
                reply,
            } => {
                let out = match self.dict_cfg() {
                    Ok((dir, _)) => {
                        self.dict_edit(move || {
                            crate::dict_files::delete_sym_rule(&tag, rule_id, &dir)
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
            ContentEdit::SymImport { tag, bytes, reply } => {
                let out = match self.dict_cfg() {
                    Ok((dir, _)) => {
                        self.dict_edit(move || {
                            crate::dict_files::import_symbols(&tag, &bytes, &dir)
                        })
                        .await
                    }
                    Err(e) => Err(e),
                };
                self.finish_content(st, reply, out).await;
            }
        }
    }

    /// Publish the file a content edit just wrote before answering Control1. The watcher's
    /// debounced reload would otherwise race with an immediate `Save`: the Reader's snapshot
    /// (base hash, dictionary/symbol index) must match the self-written file first.
    async fn finish_content(
        &self,
        st: &mut State,
        reply: crate::content::Reply,
        out: Result<ContentDone, ContentError>,
    ) {
        if out.is_ok() {
            // Our own publish: silent (CTL-4) and it keeps the runtime overlay and a pending
            // Control1 save. A real external edit still reloads as FileChanged and announces.
            self.reload(st, LoadCause::ContentEdit).await;
        }
        let _ = reply.send(out);
    }
    /// `(config_dir, settings_path)` for a content edit.
    async fn keymap_edit(
        &self,
        _st: &mut State,
        ctx: String,
        chord: String,
        cmd: Option<String>,
    ) -> Result<ContentDone, ContentError> {
        let Some(path) = self.source.path.clone() else {
            return Err(ContentError::new("io", "global"));
        };
        let job = tokio::task::spawn_blocking(move || -> Result<(), ContentError> {
            let _lock = lock_settings(&path).map_err(|_| ContentError::new("io", "global"))?;
            let original = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(_) => return Err(ContentError::new("io", "global")),
            };
            let current =
                std::str::from_utf8(&original).map_err(|_| ContentError::new("parse", "global"))?;
            let planned = match &cmd {
                Some(c) => gorca_config::control::plan_keymap_bind(current, &ctx, &chord, c),
                None => gorca_config::control::plan_keymap_unbind(current, &ctx, &chord),
            }
            .map_err(|r| ContentError::new(r.code(), chord.clone()))?;
            if let Some(old) = planned.upgraded_from {
                backup_existing(&path, old, &original)
                    .map_err(|_| ContentError::new("io", "global"))?;
            }
            replace_atomic(&path, planned.text.as_bytes())
                .map_err(|_| ContentError::new("io", "global"))?;
            Ok(())
        });
        match tokio::time::timeout(Duration::from_secs(2), job).await {
            Ok(Ok(Ok(()))) => Ok(ContentDone::default()),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) | Err(_) => Err(ContentError::new("io", "global")),
        }
    }

    fn dict_cfg(&self) -> Result<(PathBuf, Option<PathBuf>), ContentError> {
        let Some(path) = self.source.path.as_deref() else {
            return Err(ContentError::new("io", "global"));
        };
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        Ok((dir, Some(path.to_path_buf())))
    }

    async fn dict_edit<F>(&self, job: F) -> Result<ContentDone, ContentError>
    where
        F: FnOnce() -> Result<ContentDone, ContentError> + Send + 'static,
    {
        let job = tokio::task::spawn_blocking(job);
        match tokio::time::timeout(Duration::from_secs(2), job).await {
            Ok(Ok(out)) => out,
            Ok(Err(_)) | Err(_) => Err(ContentError::new("io", "content")),
        }
    }

    /// Run until `shutdown`.
    pub async fn run(mut self, shutdown: CancellationToken) {
        let mut st = State {
            facts: self.facts().await,
            last_hash: 0,
            last_good: None,
            layout_ids: self.layout_ids().await.unwrap_or_default(),
            layout_busy: Arc::default(),
            loader: ProfileLoader::new(),
            profiles_hash: 0,
            last_pfiles: Vec::new(),
            profiles_failed: false,
            last_ext: Vec::new(),
            ext_hash: 0,
            text_loader: Arc::new(Mutex::new(TextLoader::default())),
            text_inflight: None,
            text_hash: 0,
            text_snapshot: None,
            text_problems: Vec::new(),
            text_dirty: false,
            text_read_failed: false,
            text_read_failures: 0,
            text_retry_at: None,
        };
        self.reload(&mut st, LoadCause::Startup).await;

        let mut events = self.open_events();
        let mut content = self.content.take();
        let mut retry = tokio::time::interval(WATCH_RETRY);
        retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The input sources can change while we run (K-8b): look again, slowly, off the lanes.
        let mut layouts = tokio::time::interval(LAYOUT_POLL);
        layouts.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        layouts.tick().await;
        loop {
            let need_rewatch = events.is_none()
                || self.profiles_unwatched(events.as_ref())
                || self.dicts_unwatched(events.as_ref());
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                edit = next_content(&mut content), if content.is_some() => {
                    if let Some(edit) = edit {
                        self.content_edit(&mut st, edit).await;
                    }
                }
                req = self.requests.recv() => {
                    let Some(req) = req else { return };
                    match req {
                        ConfigRequest::Reload => {
                            st.facts = self.facts().await;
                            self.reload(&mut st, LoadCause::Explicit).await;
                        }
                        ConfigRequest::Save(o) => self.save(&mut st, o).await,
                        ConfigRequest::SaveProfiles(r) => self.save_profiles(&mut st, *r).await,
                        ConfigRequest::SaveInputProfile(r) => {
                            self.save_input_profile(&mut st, *r).await;
                        }
                        ConfigRequest::Prewarm(p) => {
                            let entries = gorca_core::prewarm(&p);
                            self.send(SettingsMsg::Prewarm(Arc::new(entries))).await;
                        }
                    }
                }
                ev = next_event(&mut events), if events.is_some() => {
                    match ev {
                        Some(EventKind::Settings | EventKind::Profile | EventKind::Text) => {
                            // Debounce: the latest write wins, one load in flight. Dictionary
                            // and symbol files settle in 50 ms; settings and profiles keep the
                            // existing window.
                            let quiet = if ev == Some(EventKind::Text) {
                                TEXT_DEBOUNCE
                            } else {
                                DEBOUNCE
                            };
                            if let Some(w) = events.as_mut() {
                                drain_quiet(w, quiet).await;
                            }
                            self.reload(&mut st, LoadCause::FileChanged).await;
                            if need_rewatch {
                                events = self.open_events();
                            }
                        }
                        Some(EventKind::None) => {}
                        None => events = None,
                    }
                }
                _ = layouts.tick(), if !self.source.no_probe => {
                    self.poll_layouts(&mut st).await;
                }
                _ = retry.tick(), if (need_rewatch || st.profiles_failed || st.text_retry_wanted(Instant::now())) && self.source.path.is_some() => {
                    // A directory appeared after the watcher was made, a watch broke, a
                    // directory read failed, a dictionary compile is dirty or a dictionary read
                    // failed and its backoff expired: look again.
                    let rewatch = need_rewatch;
                    if rewatch {
                        events = self.open_events();
                    }
                    let now = Instant::now();
                    let retry_text = st.text_read_failed && st.text_retry_wanted(now);
                    if (rewatch && events.is_some()) || st.profiles_failed || st.text_retry_wanted(now) {
                        self.reload_with(&mut st, LoadCause::FileChanged, retry_text).await;
                    }
                }
            }
        }
    }
}

/// Wait for a content edit; the branch disables itself when the channel closes.
async fn next_content(rx: &mut Option<mpsc::Receiver<ContentEdit>>) -> Option<ContentEdit> {
    if let Some(r) = rx {
        if let Some(e) = r.recv().await {
            return Some(e);
        }
        *rx = None;
    }
    std::future::pending().await
}

type EventStream = inotify::EventStream<[u8; 1024]>;

/// What an inotify event means for the config task.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum EventKind {
    None,
    Settings,
    /// A dictionary (`dictionaries/` or `symbols-*.dic`) file.
    Text,
    /// A profile file in `profiles/`.
    Profile,
}

struct EventWatch {
    stream: EventStream,
    name: OsString,
    settings_wd: WatchDescriptor,
    profiles_wd: Option<WatchDescriptor>,
    dicts_wd: Option<WatchDescriptor>,
}

fn is_toml_file(name: Option<&std::ffi::OsStr>) -> bool {
    name.and_then(std::ffi::OsStr::to_str).is_some_and(|n| {
        !n.starts_with('.')
            && std::path::Path::new(n)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    })
}

fn is_symbols_file(name: Option<&std::ffi::OsStr>) -> bool {
    name.and_then(std::ffi::OsStr::to_str).is_some_and(|n| {
        n.starts_with("symbols-")
            && std::path::Path::new(n)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dic"))
    })
}

/// `Some(kind)`: an event (possibly for another file); `None`: the stream ended.
async fn next_event(s: &mut Option<EventWatch>) -> Option<EventKind> {
    let w = s.as_mut()?;
    match w.stream.next().await {
        Some(Ok(ev)) => {
            let name = ev.name.as_deref();
            let kind = if ev.wd == w.settings_wd {
                if name == Some(w.name.as_os_str()) || is_toml_file(name) {
                    // The trust record lives next to the settings file and changes extension
                    // state; a reload re-reads the extension directory.
                    EventKind::Settings
                } else if is_symbols_file(name)
                    || name.and_then(std::ffi::OsStr::to_str) == Some("dictionaries")
                {
                    EventKind::Text
                } else {
                    EventKind::None
                }
            } else if w.profiles_wd.as_ref().is_some_and(|d| *d == ev.wd) {
                if is_toml_file(name) {
                    EventKind::Profile
                } else {
                    EventKind::None
                }
            } else if w.dicts_wd.as_ref().is_some_and(|d| *d == ev.wd) {
                if is_toml_file(name) {
                    EventKind::Text
                } else {
                    EventKind::None
                }
            } else {
                EventKind::None
            };
            Some(kind)
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "settings watcher failed");
            None
        }
        None => None,
    }
}

/// Swallow events until the watched directories have been quiet for `quiet`.
async fn drain_quiet(w: &mut EventWatch, quiet: Duration) {
    loop {
        match tokio::time::timeout(quiet, w.stream.next()).await {
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) | Err(_) => return,
        }
    }
}

/// `gorca config check|defaults` (CV-3): the text to print and whether the file is clean. This
/// is the only place where a bad settings file is an error.
pub fn run_config_cmd(cmd: &crate::ConfigCmd, default_path: Option<&Path>) -> (String, bool) {
    match cmd {
        crate::ConfigCmd::Defaults => (gorca_config::defaults_toml(), true),
        crate::ConfigCmd::PrintDefault => (gorca_config::defaults_toml_commented(), true),
        crate::ConfigCmd::Check(path) => {
            let Some(path) = path.as_deref().or(default_path) else {
                return ("no settings file path is known\n".to_owned(), false);
            };
            let text = match std::fs::read(path) {
                Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return (format!("{}: {e}\n", path.display()), false),
            };
            let b = build(
                text.as_deref(),
                &PlatformFacts::default(),
                LoadCause::Startup,
            );
            // Dictionary and symbol files next to the settings file are validated too (CS-1).
            let config_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let (dict_problems, dict_ok) = crate::dict_cli::check_config_dir(config_dir);
            if b.loaded.problems.is_empty() && dict_problems.is_empty() {
                let what = if text.is_some() {
                    "no problems"
                } else {
                    "no file, using the defaults"
                };
                return (format!("{}: {what}\n", path.display()), true);
            }
            let mut out = String::new();
            for p in &b.loaded.problems {
                let _ = writeln!(out, "{}: {p}", path.display());
            }
            for p in &dict_problems {
                let _ = writeln!(out, "{p}");
            }
            (out, b.loaded.problems.is_empty() && dict_ok)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_core::PlatformFacts;

    fn facts() -> PlatformFacts {
        PlatformFacts::default()
    }

    #[test]
    fn an_empty_language_is_filled_from_the_environment() {
        let mut b = build(None, &facts(), LoadCause::Startup);
        fill_language(&mut b, "ru");
        assert_eq!(b.loaded.settings.speech.language, "ru");
        let mut b = build(
            Some("[speech]\nlanguage=\"de\"\n"),
            &facts(),
            LoadCause::Startup,
        );
        fill_language(&mut b, "ru");
        assert_eq!(b.loaded.settings.speech.language, "de");
    }

    /// S-9b: the daemon compiles the runtime-gated chords of every mode into one entry per gate.
    /// Browse `VirtualCopy` (Ctrl+C for `browse.copy`) must reach `ModeKeys.gated` or the real
    /// daemon can never grab it while the Reader's gate bit is open.
    #[test]
    fn browse_virtual_copy_chords_reach_the_gated_grab_set() {
        use gorca_core::{Mode, RuntimeGate};
        use gorca_input_api::{Chord, Modifiers};
        use gorca_model::DocId;

        let ctrl_c = Chord {
            keysym: 0x63,
            modifiers: Modifiers::CONTROL,
        };
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                let b = build(Some(&text), &facts(), LoadCause::Startup);
                let gated = &b.loaded.mode_keys.gated;
                let mut gates: Vec<RuntimeGate> = gated.iter().map(|g| g.gate).collect();
                let n = gates.len();
                gates.sort_by_key(|g| g.bit());
                gates.dedup();
                assert_eq!(gates.len(), n, "{preset}/{layout}: one entry per gate");

                let vc = gated
                    .iter()
                    .find(|g| g.gate == RuntimeGate::VirtualCopy)
                    .unwrap_or_else(|| panic!("{preset}/{layout}: no VirtualCopy gated entry"));
                assert!(
                    vc.chords.contains(&ctrl_c),
                    "{preset}/{layout}: Ctrl+C missing from {:?}",
                    vc.chords
                );
                for list in [&vc.chords, &vc.exact] {
                    let mut sorted = list.clone();
                    sorted.sort_unstable();
                    sorted.dedup();
                    assert_eq!(sorted.len(), list.len(), "{preset}/{layout}: duplicates");
                }

                // The Browse grab set carries Ctrl+C only while the VirtualCopy bit is open.
                let mode = Mode::Browse {
                    doc: DocId(1),
                    sticky: false,
                };
                let mut keys = b.loaded.mode_keys.clone();
                keys.open_gates = 0;
                assert!(
                    !mode
                        .grab_set(&keys)
                        .contains(ctrl_c.keysym, ctrl_c.modifiers)
                );
                keys.open_gates = RuntimeGate::VirtualCopy.bit();
                assert!(
                    mode.grab_set(&keys)
                        .contains(ctrl_c.keysym, ctrl_c.modifiers)
                );

                // The pointer gate stays compiled for the desktop keypad chords only.
                let pointer = gated.iter().any(|g| g.gate == RuntimeGate::Pointer);
                assert_eq!(pointer, layout == "desktop", "{preset}/{layout}");
            }
        }
    }

    #[test]
    fn config_check_reports_problems_and_defaults_round_trip() {
        let dir = tmpdir("check");
        let good = dir.join("good.toml");
        let bad = dir.join("bad.toml");
        std::fs::write(&good, "[speech]\nrate = 60\n").unwrap();
        std::fs::write(&bad, "[speech]\nrate = 500\nvolum = 1\n").unwrap();
        let (out, ok) = run_config_cmd(&crate::ConfigCmd::Check(Some(good.clone())), None);
        assert!(ok && out.contains("no problems"), "{out}");
        let (out, ok) = run_config_cmd(&crate::ConfigCmd::Check(Some(bad)), None);
        assert!(
            !ok && out.lines().count() == 2 && out.contains("line 2"),
            "{out}"
        );
        let (out, ok) = run_config_cmd(&crate::ConfigCmd::Check(Some(dir.join("none.toml"))), None);
        assert!(ok && out.contains("using the defaults"));
        let (out, ok) = run_config_cmd(&crate::ConfigCmd::Defaults, None);
        assert!(ok);
        assert!(
            build(Some(&out), &facts(), LoadCause::Startup)
                .loaded
                .problems
                .is_empty()
        );
        assert!(!run_config_cmd(&crate::ConfigCmd::Check(None), None).1);
    }

    #[test]
    fn build_never_fails_and_reports_problems_with_line_numbers() {
        let b = build(
            Some("[speech]\nrate = \"x\"\n"),
            &facts(),
            LoadCause::Startup,
        );
        assert!(b.file_ok);
        assert_eq!(b.loaded.problems.len(), 1);
        assert!(
            b.loaded.problems[0].starts_with("line 2, "),
            "{:?}",
            b.loaded.problems
        );
        let b = build(Some("[speech\n"), &facts(), LoadCause::Startup);
        assert!(!b.file_ok);
        assert_eq!(b.loaded.settings, gorca_config::Settings::default());
        let b = build(None, &facts(), LoadCause::Startup);
        assert!(b.file_ok && b.loaded.problems.is_empty());
        assert!(b.compiled.keymap.len() > 100);
    }

    #[test]
    fn the_voice_setup_prefers_the_setting_then_the_locale_then_english() {
        let mut s = gorca_config::SpeechSettings::default();
        assert_eq!(&*voice_setup(&s, "ru").language, "ru");
        assert_eq!(&*voice_setup(&s, "").language, "en");
        s.language = " de ".to_owned();
        s.output_module = "rhvoice".to_owned();
        s.voices = vec![("en".to_owned(), "en-us".to_owned())];
        s.auto_switch = false;
        let v = voice_setup(&s, "ru");
        assert_eq!(
            (&*v.language, &*v.output_module, &*v.voice),
            ("de", "rhvoice", "")
        );
        assert_eq!(
            (
                v.voices
                    .iter()
                    .map(|x| (&*x.language, &*x.voice))
                    .collect::<Vec<_>>(),
                v.auto_switch
            ),
            (vec![("en", "en-us")], false)
        );
    }

    #[tokio::test]
    async fn the_backend_comes_from_the_file() {
        let d = tmpdir("backend");
        let p = d.join("gorca.toml");
        assert_eq!(startup_backend(&p).await, None);
        std::fs::write(&p, "[speech]\nbackend = \"ssip\"\n").unwrap();
        assert_eq!(startup_backend(&p).await, Some(gorca_config::Backend::Ssip));
    }

    #[tokio::test]
    async fn webbridge_is_off_by_default_and_on_from_the_file() {
        let d = tmpdir("webbridge");
        let p = d.join("gorca.toml");
        assert!(!startup_webbridge(&p).await.enabled);
        std::fs::write(&p, "schema = 14\n[webbridge]\nenabled = true\n").unwrap();
        assert!(startup_webbridge(&p).await.enabled);
        std::fs::write(&p, "schema = 13\n[webbridge]\nenabled = false\n").unwrap();
        assert!(!startup_webbridge(&p).await.enabled);
    }

    #[test]
    fn caps_lock_is_dropped_from_the_published_keys() {
        let f = PlatformFacts {
            xkb_options: "grp:caps_toggle".into(),
            ..facts()
        };
        let b = build(None, &f, LoadCause::Startup);
        assert!(b.loaded.caps_lock_dropped);
        assert_eq!(b.loaded.mode_keys.modifiers.len(), 2);
    }

    fn task(
        dir: &Path,
    ) -> (
        ConfigTask,
        mpsc::Receiver<ControlMsg>,
        mpsc::Sender<ConfigRequest>,
    ) {
        let (ctl_tx, ctl_rx) = mpsc::channel(32);
        let (req_tx, req_rx) = mpsc::channel(8);
        (
            ConfigTask {
                source: ConfigSource {
                    path: Some(dir.join("gorca.toml")),
                    ext_dir: None,
                    ext_states: ExtStateSource::default(),
                    overrides: PlatformOverrides::default(),
                    no_probe: true,
                    safe_mode: false,
                },
                links: LaneLinks::new(),
                control: ctl_tx,
                requests: req_rx,
                speech: None,
                env_language: String::new(),
                read_view: Arc::new(ArcSwap::from_pointee(ControlReadView::default())),
                changed: ChangedNotifier::new(),
                content: None,
            },
            ctl_rx,
            req_tx,
        )
    }

    async fn loaded(rx: &mut mpsc::Receiver<ControlMsg>) -> Arc<LoadedSettings> {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("a settings message")
                .expect("channel open");
            match m {
                ControlMsg::Settings(SettingsMsg::Text(_)) => {}
                ControlMsg::Settings(SettingsMsg::Loaded(l)) => return l,
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// A private temporary directory, removed on every exit path, panics included.
    struct TmpDir(PathBuf);

    impl std::ops::Deref for TmpDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl AsRef<Path> for TmpDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmpdir(tag: &str) -> TmpDir {
        let d = std::env::temp_dir().join(format!("gorca-cfg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        TmpDir(d)
    }

    async fn next_text(rx: &mut mpsc::Receiver<ControlMsg>) -> Arc<TextSnapshot> {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("a text snapshot")
                .expect("channel open");
            if let ControlMsg::Settings(SettingsMsg::Text(s)) = m {
                return s;
            }
        }
    }

    fn default_text_for(snapshot: &TextSnapshot, text: &str) -> String {
        let Some(layer) = snapshot.dicts.default_layer() else {
            return text.to_owned();
        };
        gorca_speech::dict::apply_layer(layer, "en", text).into_owned()
    }

    #[tokio::test]
    async fn a_dictionary_edit_reaches_the_snapshot_within_the_100ms_budget() {
        let dir = tmpdir("dict-watch");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let path = dict_dir.join("default.toml");
        std::fs::write(
            &path,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"gorka\"\n",
        )
        .unwrap();
        let (t, mut rx, _req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let snap = next_text(&mut rx).await;
        assert_eq!(default_text_for(&snap, "gorca"), "gorka");
        let l = loaded(&mut rx).await;
        assert!(l.problems.is_empty(), "{:?}", l.problems);

        // A direct edit (atomic write, as editors and the CLI do) wakes the watcher: 50 ms
        // debounce plus the compile must stay inside 100 ms.
        let t0 = std::time::Instant::now();
        let tmp = dict_dir.join("new.tmp");
        std::fs::write(
            &tmp,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"gorka\"\n[[rule]]\nmatch = \"word\"\npattern = \"hello\"\nreplace = \"hi\"\n",
        )
        .unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        let snap = next_text(&mut rx).await;
        let elapsed = t0.elapsed();
        assert_eq!(default_text_for(&snap, "hello"), "hi");
        // The debug build spends tens of milliseconds compiling the shipped regex layers in
        // the blocking job; the release budget (ADR-0017 D2) is 100 ms.
        let budget = if cfg!(debug_assertions) { 250 } else { 100 };
        assert!(
            elapsed <= Duration::from_millis(budget),
            "the direct edit reached the snapshot in {elapsed:?}"
        );
        let _ = loaded(&mut rx).await;
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_late_dictionaries_directory_is_watched_and_a_broken_file_keeps_the_last_good_layer()
    {
        let dir = tmpdir("dict-late");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, _req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let snap = next_text(&mut rx).await;
        assert!(snap.dicts.default_layer().is_none());
        let _ = loaded(&mut rx).await;

        // The directory is created after the watcher: the retry tick adds the watch and loads.
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let path = dict_dir.join("default.toml");
        std::fs::write(
            &path,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"gorka\"\n",
        )
        .unwrap();
        let snap = tokio::time::timeout(Duration::from_secs(5), next_text(&mut rx))
            .await
            .expect("a snapshot after the directories appeared");
        assert_eq!(default_text_for(&snap, "gorca"), "gorka");
        let _ = loaded(&mut rx).await;

        // A half-written file reports a diagnostic, keeps the last good layer and does not
        // stall later reloads.
        std::fs::write(
            &path,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"",
        )
        .unwrap();
        let snap = next_text(&mut rx).await;
        assert_eq!(
            default_text_for(&snap, "gorca"),
            "gorka",
            "the last good layer survives a broken file"
        );
        let l = loaded(&mut rx).await;
        assert!(
            l.problems.iter().any(|p| p.contains("default.toml")),
            "{:?}",
            l.problems
        );
        // Fixing the file applies the new layer.
        std::fs::write(
            &path,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"горка\"\n",
        )
        .unwrap();
        let snap = next_text(&mut rx).await;
        assert_eq!(default_text_for(&snap, "gorca"), "горка");
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_user_symbol_file_edit_reaches_the_snapshot() {
        let dir = tmpdir("sym-watch");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, _req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let snap = next_text(&mut rx).await;
        assert_ne!(
            snap.symbols.table_for("en").char_name('!'),
            Some("bang-user")
        );
        let _ = loaded(&mut rx).await;
        std::fs::write(dir.join("symbols-en.dic"), "!\tbang-user\tall\tnever\n").unwrap();
        let snap = tokio::time::timeout(Duration::from_secs(5), next_text(&mut rx))
            .await
            .expect("a snapshot after the symbol file appeared");
        assert_eq!(
            snap.symbols.table_for("en").char_name('!'),
            Some("bang-user")
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn startup_hot_reload_explicit_reload_and_save() {
        let dir = tmpdir("flow");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let links = Arc::clone(&t.links);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));

        let l = loaded(&mut rx).await;
        assert_eq!((l.cause, l.settings.speech.rate), (LoadCause::Startup, 40));
        assert!(
            links.keymap.load().len() > 100,
            "the keymap is published first"
        );

        // Hot reload through inotify (an atomic replace, like editors do).
        std::fs::write(dir.join("new.tmp"), "[speech]\nrate = 70\n").unwrap();
        std::fs::rename(dir.join("new.tmp"), &path).unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!(
            (l.cause, l.settings.speech.rate),
            (LoadCause::FileChanged, 70)
        );

        // A bad edit keeps the last good settings and reports the problem.
        std::fs::write(&path, "[speech\n").unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!(l.settings.speech.rate, 70);
        assert!(!l.problems.is_empty());
        std::fs::write(&path, "[speech]\nrate = 70\n").unwrap();
        let _ = loaded(&mut rx).await;

        // Save merges the overlay, keeps the file's text, and is not reloaded a second time.
        let o = gorca_config::Overlay {
            pitch: Some(33),
            ..gorca_config::Overlay::default()
        };
        req.send(ConfigRequest::Save(o)).await.unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!((l.cause, l.settings.speech.pitch), (LoadCause::Saved, 33));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("pitch = 33") && text.contains("rate = 70"),
            "{text}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), rx.recv())
                .await
                .is_err(),
            "our own write is not a reload"
        );

        // HR-5: a file edited behind our back is not overwritten.
        std::fs::write(&path, "[speech]\nrate = 11\n").unwrap();
        let _ = loaded(&mut rx).await;
        std::fs::write(&path, "[speech]\nrate = 12\n").unwrap();
        // Race the save against the watcher: whichever order, the result is never a silent
        // overwrite of rate = 12.
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            volume: Some(1),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ControlMsg::Settings(SettingsMsg::SaveResult(
                    SaveResult::FileChanged,
                )))) => break,
                Ok(Some(ControlMsg::Settings(SettingsMsg::Loaded(l))))
                    if l.cause == LoadCause::Saved =>
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        text.contains("rate = 12"),
                        "an edit must never be lost: {text}"
                    );
                    break;
                }
                Ok(Some(_)) => {}
                other => panic!("{other:?}"),
            }
        }

        // Explicit reload re-reads even if nothing changed.
        req.send(ConfigRequest::Reload).await.unwrap();
        loop {
            let l = loaded(&mut rx).await;
            if l.cause == LoadCause::Explicit {
                break;
            }
        }
        stop.cancel();
        let _ = h.await;
    }

    async fn next_msg(rx: &mut mpsc::Receiver<ControlMsg>) -> SettingsMsg {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("a settings message")
                .expect("channel open");
            if let ControlMsg::Settings(s) = m {
                return s;
            }
        }
    }

    async fn saved(rx: &mut mpsc::Receiver<ControlMsg>) -> Arc<ProfilesSaved> {
        loop {
            if let SettingsMsg::ProfilesSaved(r) = next_msg(rx).await {
                return r;
            }
        }
    }

    const FF: &str = "schema = 1\n[profile]\nname = \"Firefox\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[speech]\nrate = 70\n";

    #[tokio::test]
    async fn profiles_load_reload_on_change_and_report_their_problems() {
        let dir = tmpdir("profiles-load");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(dir.join("profiles/ff.toml"), FF).unwrap();
        std::fs::write(dir.join("profiles/bad.toml"), "not toml = = =").unwrap();
        std::fs::write(dir.join("profiles/notes.txt"), "ignored").unwrap();
        let (t, mut rx, _req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        let p = l.profiles.as_ref().expect("profile layers");
        assert!(p.set.id_of("ff").is_some());
        assert!(p.set.id_of("gorca/vscode").is_some(), "the product row");
        assert!(p.set.id_of("bad").is_none() && p.set.id_of("notes").is_none());
        assert!(
            l.problems.iter().any(|x| x.starts_with("profile bad:")),
            "{:?}",
            l.problems
        );
        // The global layer is the file's keys only.
        assert_eq!(l.settings.speech.rate, 40);

        // A profile file edited on disk is picked up (inotify on the directory).
        std::fs::write(dir.join("profiles/new.tmp"), FF.replace("70", "33")).unwrap();
        std::fs::rename(dir.join("profiles/new.tmp"), dir.join("profiles/ff.toml")).unwrap();
        let l = loop {
            let l = loaded(&mut rx).await;
            let rate = l
                .profiles
                .as_ref()
                .and_then(|p| p.set.get(p.set.id_of("ff")?))
                .map(|q| q.values.len());
            if rate.is_some() && l.cause == LoadCause::FileChanged {
                break l;
            }
        };
        assert!(l.profiles.is_some());
        // Editing a file that is not a profile does not reload.
        std::fs::write(dir.join("profiles/readme.txt"), "x").unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(400), rx.recv())
                .await
                .is_err()
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn saving_profiles_creates_a_new_file_exclusively_and_never_overwrites_a_changed_one() {
        use gorca_config::profiles::{AppFacts, Edit, FocusFacts, KeyRef, ProfileSnapshot};
        let dir = tmpdir("profiles-save");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        let p = l.profiles.clone().expect("profile layers");
        let facts = FocusFacts {
            app: Some(AppFacts {
                name: "Firefox",
                exe: None,
                desktop_id: None,
            }),
            ..FocusFacts::default()
        };
        let rate = gorca_config::KeyId::of("speech", "rate").unwrap();
        let snap = ProfileSnapshot::new(Arc::clone(&p.set), Arc::clone(&p.base));
        let plan = snap
            .plan_edit(
                &facts,
                Edit {
                    key: KeyRef::Core(rate),
                    value: gorca_config::Value::Int(77),
                },
            )
            .unwrap();
        let snap = snap.apply_edit(&facts, &plan).snapshot;
        let snap = Arc::new(snap);
        req.send(ConfigRequest::SaveProfiles(Box::new(SaveProfiles {
            id: 1,
            snapshot: Arc::clone(&snap),
            kind: SaveKind::All,
        })))
        .await
        .unwrap();
        let r = saved(&mut rx).await;
        assert!(
            matches!(r.outcome, ProfileSaveOutcome::Written { done: 1, total: 1 }),
            "{:?}",
            r.outcome
        );
        let files: Vec<_> = std::fs::read_dir(dir.join("profiles"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(
            files[0].starts_with("firefox-")
                && Path::new(&files[0])
                    .extension()
                    .is_some_and(|e| e == "toml")
        );
        let written = std::fs::read_to_string(dir.join("profiles").join(&files[0])).unwrap();
        assert!(
            written.contains("rate = 77") && written.contains("Firefox"),
            "{written}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("gorca.toml")).unwrap(),
            "[speech]\nrate = 40\n",
            "the global file is untouched"
        );
        // The write is not a change to reload.
        assert!(
            tokio::time::timeout(Duration::from_millis(500), rx.recv())
                .await
                .is_err(),
            "our own write is not a reload"
        );
        // The same snapshot again (it still believes the profile has no file): the plan sees
        // the file and refuses; nothing is overwritten.
        req.send(ConfigRequest::SaveProfiles(Box::new(SaveProfiles {
            id: 1,
            snapshot: Arc::clone(&snap),
            kind: SaveKind::All,
        })))
        .await
        .unwrap();
        let r = saved(&mut rx).await;
        assert!(
            matches!(
                r.outcome,
                ProfileSaveOutcome::Refused(SaveRefusal::ChangedOnDisk(FileId::Profile(_)))
            ),
            "{:?}",
            r.outcome
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("profiles").join(&files[0])).unwrap(),
            written
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn fifos_and_links_in_the_profiles_directory_are_skipped_without_blocking() {
        let dir = tmpdir("profiles-hostile");
        std::fs::write(dir.join("gorca.toml"), "").unwrap();
        let pd = dir.join("profiles");
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::write(pd.join("ff.toml"), FF).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(pd.join("pipe.toml"))
            .status()
            .is_ok_and(|s| s.success());
        assert!(made, "mkfifo");
        std::os::unix::fs::symlink(pd.join("ff.toml"), pd.join("link.toml")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let p2 = pd.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_profile_dir(&p2));
        });
        let files = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the read must not block on a FIFO")
            .unwrap();
        let stems: Vec<_> = files.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(stems, ["ff"]);
    }

    #[tokio::test]
    async fn an_unreadable_profiles_directory_keeps_the_loaded_profiles_and_is_retried() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir("profiles-keep");
        std::fs::write(dir.join("gorca.toml"), "").unwrap();
        let pd = dir.join("profiles");
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::write(pd.join("ff.toml"), FF).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert!(l.profiles.as_ref().unwrap().set.id_of("ff").is_some());
        std::fs::set_permissions(&pd, std::fs::Permissions::from_mode(0o000)).unwrap();
        req.send(ConfigRequest::Reload).await.unwrap();
        let l = loop {
            let l = loaded(&mut rx).await;
            if l.cause == LoadCause::Explicit {
                break l;
            }
        };
        let kept = l.profiles.as_ref().unwrap().set.id_of("ff").is_some();
        let said = l.problems.iter().any(|p| p.contains("profiles directory"));
        std::fs::set_permissions(&pd, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(kept, "the last good profiles stay");
        assert!(said, "{:?}", l.problems);
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_content_edit_publishes_content_edit_and_a_later_external_edit_is_file_changed() {
        let dir = tmpdir("content-cause");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let (content_tx, content_rx) = mpsc::channel(8);
        let (mut t, mut rx, _req) = task(&dir);
        t.content = Some(content_rx);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!(l.cause, LoadCause::Startup);
        // A Control1 keymap bind (ContentEdit::Keymap): the forced publish is ContentEdit.
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        content_tx
            .send(ContentEdit::Keymap {
                ctx: "global".to_owned(),
                chord: "gorca+alt+9".to_owned(),
                cmd: Some("speech.stop".to_owned()),
                reply: reply_tx,
            })
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(5), reply_rx)
            .await
            .expect("a content reply")
            .expect("reply channel");
        assert!(reply.is_ok(), "{reply:?}");
        let text = std::fs::read_to_string(dir.join("gorca.toml")).unwrap();
        assert!(text.contains("gorca+alt+9"), "{text}");
        let l = loop {
            let l = loaded(&mut rx).await;
            if l.cause == LoadCause::ContentEdit {
                break l;
            }
        };
        assert_eq!(l.cause, LoadCause::ContentEdit);
        // A dictionary rule edit goes through the same silent cause.
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        content_tx
            .send(ContentEdit::DictPutRule {
                id: "default".to_owned(),
                rule: gorca_speech::dict::Rule {
                    id: 0,
                    kind: gorca_speech::dict::RuleKind::Word,
                    pattern: "gorca".to_owned(),
                    replace: "gorka".to_owned(),
                    case: false,
                    lang: None,
                },
                reply: reply_tx,
            })
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(5), reply_rx)
            .await
            .expect("a content reply")
            .expect("reply channel");
        assert!(reply.is_ok(), "{reply:?}");
        let _l = loop {
            let l = loaded(&mut rx).await;
            if l.cause == LoadCause::ContentEdit {
                break l;
            }
        };
        // A real external edit is announced as FileChanged (the Reader speaks the reload).
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 41\n").unwrap();
        let l = loop {
            let l = loaded(&mut rx).await;
            if l.cause == LoadCause::FileChanged {
                break l;
            }
        };
        assert_eq!(l.settings.speech.rate, 41);
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn safe_mode_loads_the_global_file_ignores_profiles_and_saves_global_settings() {
        use gorca_config::control::{ControlTarget, plan_control_set};
        use gorca_config::profiles::{KeyRef, ProfileSnapshot};
        let dir = tmpdir("safe-save");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let pd = dir.join("profiles");
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::write(pd.join("ff.toml"), FF).unwrap();
        std::fs::write(pd.join("bad.toml"), "not toml = = =").unwrap();
        let (mut t, mut rx, req) = task(&dir);
        t.source.safe_mode = true;
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        let p = l.profiles.clone().expect("profile layers");
        assert!(
            p.set.id_of("ff").is_none(),
            "safe mode ignores user profiles"
        );
        assert!(
            !l.problems.iter().any(|x| x.starts_with("profile ")),
            "{:?}",
            l.problems
        );
        let rate = gorca_config::KeyId::of("speech", "rate").unwrap();
        let snap = ProfileSnapshot::new(Arc::clone(&p.set), Arc::clone(&p.base));
        let snap = plan_control_set(
            &snap,
            &ControlTarget::Global,
            &KeyRef::Core(rate),
            gorca_config::Value::Int(77),
        )
        .expect("a global L5 edit is allowed in safe mode");
        req.send(ConfigRequest::SaveProfiles(Box::new(SaveProfiles {
            id: 1,
            snapshot: Arc::new(snap),
            kind: SaveKind::All,
        })))
        .await
        .unwrap();
        let r = saved(&mut rx).await;
        assert!(
            matches!(r.outcome, ProfileSaveOutcome::Written { done: 1, total: 1 }),
            "{:?}",
            r.outcome
        );
        let global = std::fs::read_to_string(dir.join("gorca.toml")).unwrap();
        assert!(global.contains("rate = 77"), "{global}");
        assert_eq!(std::fs::read_to_string(pd.join("ff.toml")).unwrap(), FF);
        assert_eq!(
            std::fs::read_to_string(pd.join("bad.toml")).unwrap(),
            "not toml = = ="
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn an_existing_empty_profile_file_can_be_saved() {
        use gorca_config::profiles::{AppFacts, Edit, FocusFacts, KeyRef, ProfileSnapshot};
        let dir = tmpdir("profiles-empty");
        std::fs::write(dir.join("gorca.toml"), "").unwrap();
        let pd = dir.join("profiles");
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::write(pd.join("ff.toml"), "").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        // An empty file is an existing file: a save never treats it as a create (R-6).
        let p = l.profiles.clone().unwrap();
        let facts = FocusFacts {
            app: Some(AppFacts {
                name: "ff",
                exe: None,
                desktop_id: None,
            }),
            ..FocusFacts::default()
        };
        let snap = ProfileSnapshot::new(Arc::clone(&p.set), Arc::clone(&p.base));
        let rate = gorca_config::KeyId::of("speech", "rate").unwrap();
        let plan = snap
            .plan_edit(
                &facts,
                Edit {
                    key: KeyRef::Core(rate),
                    value: gorca_config::Value::Int(61),
                },
            )
            .unwrap();
        let snap = Arc::new(snap.apply_edit(&facts, &plan).snapshot);
        req.send(ConfigRequest::SaveProfiles(Box::new(SaveProfiles {
            id: 9,
            snapshot: snap,
            kind: SaveKind::All,
        })))
        .await
        .unwrap();
        let r = saved(&mut rx).await;
        assert_eq!(r.id, 9);
        assert!(
            matches!(r.outcome, ProfileSaveOutcome::Written { done: 1, total: 1 }),
            "{:?}",
            r.outcome
        );
        assert!(
            std::fs::read_to_string(pd.join("ff.toml"))
                .unwrap()
                .is_empty()
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_symlink_in_the_way_of_a_new_profile_is_never_followed() {
        let dir = tmpdir("profiles-link");
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("profiles/x.toml")).unwrap();
        let e = create_exclusive(&dir.join("profiles/x.toml"), "overwritten").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }

    #[tokio::test]
    async fn save_global_moves_the_touched_key_and_prewarm_answers() {
        use gorca_config::profiles::{AppFacts, Edit, FocusFacts, KeyRef, ProfileSnapshot};
        let dir = tmpdir("profiles-global");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(dir.join("profiles/firefox.toml"), FF).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        let p = l.profiles.clone().expect("profile layers");
        let facts = FocusFacts {
            app: Some(AppFacts {
                name: "firefox",
                exe: None,
                desktop_id: None,
            }),
            ..FocusFacts::default()
        };
        let rate = gorca_config::KeyId::of("speech", "rate").unwrap();
        let snap = ProfileSnapshot::new(Arc::clone(&p.set), Arc::clone(&p.base));
        let plan = snap
            .plan_edit(
                &facts,
                Edit {
                    key: KeyRef::Core(rate),
                    value: gorca_config::Value::Int(88),
                },
            )
            .unwrap();
        let snap = Arc::new(snap.apply_edit(&facts, &plan).snapshot);
        let focus = gorca_core::ProfileFocus {
            app: Some(Arc::from("firefox")),
            ..gorca_core::ProfileFocus::default()
        };
        req.send(ConfigRequest::Prewarm(Box::new(
            gorca_core::PrewarmRequest {
                snapshot: Arc::clone(&snap),
                focus: focus.clone(),
            },
        )))
        .await
        .unwrap();
        let SettingsMsg::Prewarm(entries) = next_msg(&mut rx).await else {
            panic!("a prewarm answer")
        };
        assert_eq!(entries.generation, snap.generation);
        assert!(!entries.entries.is_empty());
        req.send(ConfigRequest::SaveProfiles(Box::new(SaveProfiles {
            id: 1,
            snapshot: Arc::clone(&snap),
            kind: SaveKind::Global {
                profile_id: "firefox".to_owned(),
                focus,
            },
        })))
        .await
        .unwrap();
        let r = saved(&mut rx).await;
        assert!(
            matches!(r.outcome, ProfileSaveOutcome::Written { done: 2, total: 2 }),
            "{:?}",
            r.outcome
        );
        let global = std::fs::read_to_string(dir.join("gorca.toml")).unwrap();
        assert!(global.contains("rate = 88"), "{global}");
        let prof = std::fs::read_to_string(dir.join("profiles/firefox.toml")).unwrap();
        assert!(!prof.contains("rate"), "the key left the profile: {prof}");
        assert!(
            prof.contains("name = \"Firefox\""),
            "the rest is kept: {prof}"
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn reverting_to_our_own_saved_text_is_reloaded() {
        let dir = tmpdir("revert");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let _ = loaded(&mut rx).await;
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            pitch: Some(33),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        let _ = loaded(&mut rx).await;
        let saved = std::fs::read_to_string(&path).unwrap();
        // The user edits the file, then puts our saved text back.
        std::fs::write(&path, "[speech]\nrate = 99\n").unwrap();
        assert_eq!(loaded(&mut rx).await.settings.speech.rate, 99);
        std::fs::write(&path, &saved).unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!((l.settings.speech.rate, l.settings.speech.pitch), (40, 33));
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn first_save_keeps_bak_v1_and_writes_the_current_schema() {
        let dir = tmpdir("firstsave");
        let path = dir.join("gorca.toml");
        let original = "# keep this comment\nschema = 1\n[speech]\nrate = 40\n";
        std::fs::write(&path, original).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!((l.cause, l.settings.speech.rate), (LoadCause::Startup, 40));
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            pitch: Some(33),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!((l.cause, l.settings.speech.pitch), (LoadCause::Saved, 33));
        let bak = dir.join("gorca.toml.bak-v1");
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            original,
            "the original schema-1 text is kept as .bak-v1"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("schema = 14"), "{text}");
        assert!(
            text.contains("rate = 40") && text.contains("pitch = 33"),
            "{text}"
        );
        assert!(text.contains("# keep this comment"), "{text}");
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn save_writes_through_a_symlinked_settings_file_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir("link");
        let real = dir.join("dotfiles");
        std::fs::create_dir_all(&real).unwrap();
        let target = real.join("gorca.toml");
        std::fs::write(&target, "[speech]\nrate = 40\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("gorca.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let _ = loaded(&mut rx).await;
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            volume: Some(70),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        let _ = loaded(&mut rx).await;
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is still a link"
        );
        assert!(
            std::fs::read_to_string(&target)
                .unwrap()
                .contains("volume = 70")
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        stop.cancel();
        let _ = h.await;
    }

    #[test]
    fn extension_directory_reads_manifests_and_packages_and_skips_links() {
        let dir = tmpdir("ext-dir");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(ext_dir.join("ext-a")).unwrap();
        std::fs::create_dir_all(ext_dir.join("pkg")).unwrap();
        std::fs::create_dir_all(ext_dir.join("bad")).unwrap();
        std::fs::write(
            ext_dir.join("ext-a/ext.toml"),
            "name = \"ext-a\"\n[matcher]\napp_name = [\"app-a\"]\n[settings]\nk = { type = \"bool\", default = true }\n",
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("pkg/manifest.toml"),
            "manifest-version = 2\n[plugin]\nid = \"gorca.pkg\"\nname = \"Pkg\"\n[match]\napps = [\"app-p\"]\n[settings]\nk = { type = \"str\", default = \"x\" }\n",
        )
        .unwrap();
        std::fs::write(ext_dir.join("bad/ext.toml"), "name = [").unwrap();
        let outside = dir.join("outside.toml");
        std::fs::write(&outside, "name = \"linked\"\n").unwrap();
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&outside, ext_dir.join("linked.toml"));
        let (contribs, hash) = read_ext_dir(&ext_dir, &ExtStateSource::default()).unwrap();
        let mut ids: Vec<&str> = contribs.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            ["", "ext-a", "gorca.pkg"],
            "the bad manifest keeps its source only"
        );
        assert!(
            contribs
                .iter()
                .any(|c| c.source == "bad/ext.toml" && !c.diags.is_empty())
        );
        assert!(contribs.iter().all(|c| c.id != "linked"));
        let merged = merge_contributions(contribs);
        assert!(merged.schema.holds("ext.ext-a.k"));
        assert!(merged.schema.holds("ext.gorca.pkg.k"));
        assert!(!merged.schema.holds("ext.linked.k"));
        assert!(merged.diags.iter().any(|(s, _)| s == "bad/ext.toml"));
        // A changed manifest changes the content hash.
        std::fs::write(
            ext_dir.join("ext-a/ext.toml"),
            "name = \"ext-a\"\n[matcher]\napp_name = [\"app-a\"]\n",
        )
        .unwrap();
        let (_, hash2) = read_ext_dir(&ext_dir, &ExtStateSource::default()).unwrap();
        assert_ne!(hash, hash2);
    }

    #[tokio::test]
    async fn extension_manifests_contribute_schema_defaults_and_rows() {
        use gorca_config::profiles::{AppFacts, FocusFacts, ProfileSnapshot};
        fn ff(name: &str) -> FocusFacts<'_> {
            FocusFacts {
                app: Some(AppFacts {
                    name,
                    exe: None,
                    desktop_id: None,
                }),
                ..FocusFacts::default()
            }
        }
        let dir = tmpdir("ext-schema");
        let settings_path = dir.join("gorca.toml");
        std::fs::write(&settings_path, "").unwrap();
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(ext_dir.join("ext-test")).unwrap();
        std::fs::write(
            ext_dir.join("ext-test/ext.toml"),
            r#"
name = "ext-test"
[matcher]
app_name = ["testapp"]
[settings]
level = { type = "int", min = 0, max = 10, default = 2 }
[[profile]]
id = "row"
triggers = [{ app = { name = ["testapp"] } }]
[profile.values]
ext.ext-test.level = 7
"#,
        )
        .unwrap();
        let (mut t, mut rx, req) = task(&dir);
        t.source.ext_dir = Some(ext_dir.clone());
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert!(l.problems.is_empty(), "{:?}", l.problems);
        let layers = l.profiles.clone().unwrap();
        assert!(layers.base.ext_schema.holds("ext.ext-test.level"));
        let snap = ProfileSnapshot::new(Arc::clone(&layers.set), Arc::clone(&layers.base));
        let row = snap.resolve_focus(snap.focus_key_for(&ff("testapp")));
        assert_eq!(
            row.ext.get("ext.ext-test.level").map(|e| &e.value),
            Some(&gorca_config::Value::Int(7)),
            "the first-party row applies to its application"
        );
        let other = snap.resolve_focus(snap.focus_key_for(&ff("other")));
        assert_eq!(
            other.ext.get("ext.ext-test.level").map(|e| &e.value),
            Some(&gorca_config::Value::Int(2)),
            "L2 extension default for other applications"
        );
        // L5 (the global file) is above the rows and holds the extension key; it is validated
        // against the installed schema.
        std::fs::write(&settings_path, "[ext.ext-test]\nlevel = 5\n").unwrap();
        req.send(ConfigRequest::Reload).await.unwrap();
        let l = loaded(&mut rx).await;
        assert!(l.problems.is_empty(), "{:?}", l.problems);
        let layers = l.profiles.clone().unwrap();
        let snap = ProfileSnapshot::new(Arc::clone(&layers.set), Arc::clone(&layers.base));
        let row = snap.resolve_focus(snap.focus_key_for(&ff("testapp")));
        assert_eq!(
            row.ext.get("ext.ext-test.level").map(|e| &e.value),
            Some(&gorca_config::Value::Int(5))
        );
        // Removing the extension keeps its global keys inactive and says so (SG-6).
        let manifest = ext_dir.join("ext-test/ext.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::remove_file(&manifest).unwrap();
        req.send(ConfigRequest::Reload).await.unwrap();
        let l = loaded(&mut rx).await;
        let layers = l.profiles.clone().unwrap();
        assert!(!layers.base.ext_schema.holds("ext.ext-test.level"));
        assert!(
            l.problems.iter().any(|p| p.contains("ext-test")),
            "{:?}",
            l.problems
        );
        // Reinstalling it makes the keys active again.
        std::fs::write(&manifest, text).unwrap();
        req.send(ConfigRequest::Reload).await.unwrap();
        let l = loaded(&mut rx).await;
        assert!(
            l.profiles
                .as_ref()
                .unwrap()
                .base
                .ext_schema
                .holds("ext.ext-test.level")
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_missing_file_means_defaults_and_a_late_file_is_picked_up() {
        let dir = tmpdir("late");
        let sub = dir.join("later");
        let (mut t, mut rx, _req) = task(&dir);
        t.source.path = Some(sub.join("gorca.toml"));
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!(l.settings, gorca_config::Settings::default());
        assert!(l.problems.is_empty());
        // The directory appears later (first run, then the user creates the file).
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("gorca.toml"), "[speech]\nrate = 20\n").unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!(l.settings.speech.rate, 20);
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn no_path_means_defaults_without_io() {
        let (ctl_tx, mut rx) = mpsc::channel(8);
        let (_req_tx, req_rx) = mpsc::channel(8);
        let t = ConfigTask {
            source: ConfigSource {
                path: None,
                ext_dir: None,
                ext_states: ExtStateSource::default(),
                overrides: PlatformOverrides::default(),
                no_probe: true,
                safe_mode: false,
            },
            links: LaneLinks::new(),
            control: ctl_tx,
            requests: req_rx,
            speech: None,
            env_language: String::new(),
            read_view: Arc::new(ArcSwap::from_pointee(ControlReadView::default())),
            changed: ChangedNotifier::new(),
            content: None,
        };
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!(l.cause, LoadCause::Startup);
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn input_profile_save_writes_the_row_returns_the_map_and_a_hand_edit_reloads() {
        use gorca_config::InputProfileEdit;
        use gorca_config::input_profile::{InputMode, ProfileKey};
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("input-save");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "# mine\nschema = 2\n[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!(l.settings.speech.rate, 40);
        assert!(l.input_profiles.is_empty());

        // The toggle's write: one row, answered with the new map, no second Loaded.
        let key = ProfileKey::site("https://term.example.org").unwrap();
        req.send(ConfigRequest::SaveInputProfile(Box::new(
            SaveInputProfile {
                id: 7,
                edit: InputProfileEdit::Set(key.clone(), InputMode::PinFocus),
            },
        )))
        .await
        .unwrap();
        let saved = match next_msg(&mut rx).await {
            SettingsMsg::InputProfileSaved(r) => r,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!((saved.id, saved.outcome), (7, InputProfileOutcome::Written));
        assert_eq!(
            saved.profiles.as_ref().and_then(|p| p.get(&key)),
            Some(InputMode::PinFocus)
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("# mine\nschema = 14\n[speech]\nrate = 40\n"),
            "only the input array is added: {text}"
        );
        assert!(
            text.contains(
                "[[input.profile]]\nsite = \"https://term.example.org\"\nmode = \"pin-focus\""
            ),
            "{text}"
        );
        assert!(!dir.join("gorca.toml.gorca-tmp").exists());
        assert_eq!(
            std::fs::metadata(dir.join("gorca.toml.lock"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), rx.recv())
                .await
                .is_err(),
            "our own write is not a reload"
        );

        // A hand edit at once replaces the map in the published snapshot.
        std::fs::write(
            &path,
            "# mine\nschema = 2\n[speech]\nrate = 40\n[[input.profile]]\napp = \"name:Game\"\nmode = \"addon-keys-off\"\n",
        )
        .unwrap();
        let l = loaded(&mut rx).await;
        assert_eq!(l.cause, LoadCause::FileChanged);
        assert_eq!(
            l.input_profiles.get(&ProfileKey::app("name:Game").unwrap()),
            Some(InputMode::AddonKeysOff)
        );
        assert_eq!(l.input_profiles.get(&key), None);

        // Removing a row that is not there still succeeds with the current map.
        req.send(ConfigRequest::SaveInputProfile(Box::new(
            SaveInputProfile {
                id: 8,
                edit: InputProfileEdit::Remove(key),
            },
        )))
        .await
        .unwrap();
        let saved = match next_msg(&mut rx).await {
            SettingsMsg::InputProfileSaved(r) => r,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!((saved.id, saved.outcome), (8, InputProfileOutcome::Written));
        assert_eq!(
            saved
                .profiles
                .as_ref()
                .and_then(|p| p.get(&ProfileKey::app("name:Game").unwrap())),
            Some(InputMode::AddonKeysOff)
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn input_profile_save_keeps_bak_v1_and_migrates_to_the_current_schema() {
        use gorca_config::InputProfileEdit;
        use gorca_config::input_profile::{InputMode, ProfileKey};
        let dir = tmpdir("input-h4");
        let path = dir.join("gorca.toml");
        let original = "# keep\nschema = 1\n[speech]\nrate = 40\n[[input.profile]]\napp = \"x\"\nmode = \"pin-focus\"\n";
        std::fs::write(&path, original).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let l = loaded(&mut rx).await;
        assert_eq!(
            l.input_profiles.get(&ProfileKey::app("x").unwrap()),
            Some(InputMode::PinFocus)
        );
        let key = ProfileKey::site("https://term.example.org").unwrap();
        req.send(ConfigRequest::SaveInputProfile(Box::new(
            SaveInputProfile {
                id: 17,
                edit: InputProfileEdit::Set(key.clone(), InputMode::AddonKeysOff),
            },
        )))
        .await
        .unwrap();
        let saved = match next_msg(&mut rx).await {
            SettingsMsg::InputProfileSaved(r) => r,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            (saved.id, saved.outcome),
            (17, InputProfileOutcome::Written)
        );
        assert_eq!(
            std::fs::read(dir.join("gorca.toml.bak-v1")).unwrap(),
            original.as_bytes()
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# keep\nschema = 14\n"), "{text}");
        assert!(
            text.contains("site = \"https://term.example.org\""),
            "{text}"
        );
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // the dedicated thread holds the lock through the deadline
    async fn a_timed_out_input_write_does_not_land_after_failed() {
        use gorca_config::InputProfileEdit;
        use gorca_config::input_profile::{InputMode, ProfileKey};
        let dir = tmpdir("input-timeout");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "schema = 3\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let _ = loaded(&mut rx).await;
        // Another writer (the CLI) holds the shared lock past the write deadline.
        let lock_target = path.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let held = std::thread::spawn(move || {
            let _lock = lock_settings(&lock_target).unwrap();
            let _ = locked_tx.send(());
            std::thread::sleep(Duration::from_millis(2400));
        });
        tokio::task::spawn_blocking(move || locked_rx.recv().unwrap())
            .await
            .unwrap();
        let key = ProfileKey::site("https://late.example").unwrap();
        req.send(ConfigRequest::SaveInputProfile(Box::new(
            SaveInputProfile {
                id: 11,
                edit: InputProfileEdit::Set(key, InputMode::PinFocus),
            },
        )))
        .await
        .unwrap();
        let saved = match next_msg(&mut rx).await {
            SettingsMsg::InputProfileSaved(r) => r,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!((saved.id, saved.outcome), (11, InputProfileOutcome::Failed));
        held.join().unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema = 3\n",
            "the cancelled write must not land after Failed"
        );
        assert!(!dir.join("gorca.toml.bak-v1").exists());
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // the dedicated thread holds the lock for a fixed time
    async fn settings_save_waits_for_the_shared_lock() {
        let dir = tmpdir("save-lock");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "[speech]\nrate = 40\n").unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let _ = loaded(&mut rx).await;
        let lock_target = path.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let held = std::thread::spawn(move || {
            let _lock = lock_settings(&lock_target).unwrap();
            let _ = locked_tx.send(());
            std::thread::sleep(Duration::from_millis(400));
        });
        tokio::task::spawn_blocking(move || locked_rx.recv().unwrap())
            .await
            .unwrap();
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            pitch: Some(33),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "the save must wait for the shared settings lock"
        );
        let l = loaded(&mut rx).await;
        assert_eq!((l.cause, l.settings.speech.pitch), (LoadCause::Saved, 33));
        held.join().unwrap();
        stop.cancel();
        let _ = h.await;
    }

    #[tokio::test]
    async fn a_symlink_at_the_old_temp_name_is_not_followed() {
        let dir = tmpdir("tmp-link");
        let path = dir.join("gorca.toml");
        std::fs::write(&path, "[speech]\nrate = 40\n").unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("gorca.toml.gorca-tmp")).unwrap();
        let (t, mut rx, req) = task(&dir);
        let stop = CancellationToken::new();
        let h = tokio::spawn(t.run(stop.clone()));
        let _ = loaded(&mut rx).await;
        req.send(ConfigRequest::Save(gorca_config::Overlay {
            pitch: Some(33),
            ..gorca_config::Overlay::default()
        }))
        .await
        .unwrap();
        let _ = loaded(&mut rx).await;
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("pitch = 33")
        );
        stop.cancel();
        let _ = h.await;
    }

    fn text_state() -> State {
        State {
            facts: PlatformFacts::default(),
            last_hash: 0,
            last_good: None,
            layout_ids: Vec::new(),
            layout_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            loader: ProfileLoader::new(),
            profiles_hash: 0,
            last_pfiles: Vec::new(),
            profiles_failed: false,
            last_ext: Vec::new(),
            ext_hash: 0,
            text_loader: Arc::new(Mutex::new(TextLoader::default())),
            text_inflight: None,
            text_hash: 0,
            text_snapshot: None,
            text_problems: Vec::new(),
            text_dirty: false,
            text_read_failed: false,
            text_read_failures: 0,
            text_retry_at: None,
        }
    }

    fn raw_text(text: &str) -> TextRaw {
        TextRaw {
            default: Some(dict_load::RawFile {
                name: "dictionaries/default.toml".to_owned(),
                text: text.to_owned(),
            }),
            ..TextRaw::default()
        }
    }

    fn text_ptr(st: &State) -> usize {
        st.text_snapshot
            .as_ref()
            .and_then(|s| s.dicts.default_layer().map(|l| Arc::as_ptr(l) as usize))
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn a_timed_out_dictionary_compile_keeps_the_loader_and_is_not_restarted() {
        let dir = tmpdir("compile-timeout");
        let (t, _rx, _req) = task(&dir);
        let mut st = text_state();
        let good =
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"one\"\n";
        let (_, snap) = t
            .refresh_text(&mut st, Some(raw_text(good)), None, &[])
            .await;
        assert!(snap.is_some());
        let first = text_ptr(&st);
        assert_ne!(first, 0);

        let newer =
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"two\"\n";
        // Hold the shared loader in another thread so the compile job blocks and the budget
        // always expires (never hold a std MutexGuard across an await in this task).
        let loader = Arc::clone(&st.text_loader);
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            let _guard = lock_loader(&loader);
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.await.expect("the holder took the loader lock");
        let (_, snap) = t
            .refresh_text_with_budget(
                &mut st,
                Some(raw_text(newer)),
                None,
                &[],
                Duration::from_millis(20),
            )
            .await;
        assert!(snap.is_none());
        assert!(st.text_inflight.is_some(), "the timed-out job is tracked");
        assert!(st.text_dirty);
        let hash = st.text_inflight.as_ref().map(|i| i.hash);

        // A second refresh while it is still running neither spawns another job nor loses it.
        let (_, snap) = t
            .refresh_text_with_budget(
                &mut st,
                Some(raw_text(newer)),
                None,
                &[],
                Duration::from_secs(1),
            )
            .await;
        assert!(snap.is_none());
        assert_eq!(st.text_inflight.as_ref().map(|i| i.hash), hash);
        let _ = release_tx.send(());
        holder.await.expect("the holder joined");

        for _ in 0..200 {
            if st
                .text_inflight
                .as_ref()
                .is_some_and(|i| i.job.is_finished())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            st.text_inflight
                .as_ref()
                .is_some_and(|i| i.job.is_finished()),
            "the blocking job finished after the lock was released"
        );
        // The finished job's result is applied and the shared loader kept the cache.
        let (_, snap) = t
            .refresh_text(&mut st, Some(raw_text(newer)), None, &[])
            .await;
        assert!(snap.is_some());
        assert!(st.text_inflight.is_none());
        assert!(!st.text_dirty);
        let second = text_ptr(&st);
        assert_ne!(second, first, "the newer compile replaced the snapshot");
        assert_ne!(second, 0);

        // A syntax error afterwards still keeps the last good compiled layer (loader preserved
        // through the timeout).
        let (problems, snap) = t
            .refresh_text(&mut st, Some(raw_text("[not toml")), None, &[])
            .await;
        assert!(!problems.is_empty());
        assert!(
            snap.is_some(),
            "the snapshot keeps the cached layer on a compile error"
        );
        assert_eq!(text_ptr(&st), second, "the last good layer survived");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn await_write_bounds_a_committing_job_and_reports_unknown() {
        let gate = Arc::new(CommitGate::new());
        assert!(gate.enter_commit());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let job = tokio::task::spawn_blocking(move || -> Result<(), ()> {
            let _ = release_rx.recv();
            Ok(())
        });
        let start = std::time::Instant::now();
        let outcome = await_write_with(
            &gate,
            job,
            Duration::from_millis(10),
            Duration::from_millis(20),
        )
        .await;
        assert!(matches!(outcome, AwaitWrite::Unknown), "{outcome:?}");
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "the config task was not blocked on the committing job"
        );
        let _ = release_tx.send(());

        // Before commit the gate cancels the job and reports Cancelled.
        let gate = Arc::new(CommitGate::new());
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let job = tokio::task::spawn_blocking(move || -> Result<(), ()> {
            let _ = rx.recv();
            Ok(())
        });
        let outcome = await_write_with(
            &gate,
            job,
            Duration::from_millis(10),
            Duration::from_millis(20),
        )
        .await;
        assert!(matches!(outcome, AwaitWrite::Cancelled), "{outcome:?}");
        drop(tx);
    }

    #[tokio::test]
    async fn save_outcome_unknown_stays_typed_on_the_save_and_input_profile_paths() {
        let gate = Arc::new(CommitGate::new());
        assert!(gate.enter_commit());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let job = tokio::task::spawn_blocking(move || -> Result<String, SaveTxError> {
            let _ = release_rx.recv();
            Ok(String::new())
        });
        let aw = await_write_with(
            &gate,
            job,
            Duration::from_millis(10),
            Duration::from_millis(20),
        )
        .await;
        assert_eq!(save_tx_outcome(aw), Err(SaveResult::OutcomeUnknown));
        let _ = release_tx.send(());

        let gate = Arc::new(CommitGate::new());
        assert!(gate.enter_commit());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let job = tokio::task::spawn_blocking(
            move || -> Result<crate::input_file::EditOutcome, crate::input_file::EditError> {
                let _ = release_rx.recv();
                Ok(crate::input_file::EditOutcome {
                    text: String::new(),
                    hash: 0,
                    upgraded_from: None,
                })
            },
        );
        let aw = await_write_with(
            &gate,
            job,
            Duration::from_millis(10),
            Duration::from_millis(20),
        )
        .await;
        assert!(matches!(
            input_profile_tx_outcome(aw),
            Err(crate::input_file::EditError::OutcomeUnknown)
        ));
        let _ = release_tx.send(());
    }

    #[tokio::test]
    async fn dictionary_read_errors_are_retried_and_recover_in_reload() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("read-retry");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let default = dict_dir.join("default.toml");
        let write = |text: &str| {
            let _ = std::fs::set_permissions(&default, std::fs::Permissions::from_mode(0o600));
            std::fs::write(&default, text).unwrap();
            std::fs::set_permissions(&default, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write("schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"one\"\n");
        let (t, _rx, _req) = task(&dir);
        let mut st = text_state();
        t.reload(&mut st, LoadCause::Startup).await;
        assert!(!st.text_read_failed);
        let first = text_ptr(&st);
        assert_ne!(first, 0);

        std::fs::set_permissions(&default, std::fs::Permissions::from_mode(0o000)).unwrap();
        t.reload(&mut st, LoadCause::FileChanged).await;
        assert!(st.text_read_failed, "a read error schedules the retry tick");
        assert_eq!(text_ptr(&st), first, "the last good layer stays");

        write("schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"two\"\n");
        t.reload(&mut st, LoadCause::FileChanged).await;
        assert!(
            !st.text_read_failed,
            "the restored file clears the retry flag"
        );
        assert_ne!(text_ptr(&st), first, "the restored layer was recompiled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_persistent_dictionary_read_error_backs_off_instead_of_reloading_every_tick() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("read-backoff");
        std::fs::write(dir.join("gorca.toml"), "[speech]\nrate = 40\n").unwrap();
        let dict_dir = dir.join("dictionaries");
        std::fs::create_dir_all(&dict_dir).unwrap();
        let default = dict_dir.join("default.toml");
        std::fs::write(
            &default,
            "schema = 1\n[[rule]]\nmatch = \"word\"\npattern = \"gorca\"\nreplace = \"one\"\n",
        )
        .unwrap();
        let (t, _rx, _req) = task(&dir);
        let mut st = text_state();
        t.reload(&mut st, LoadCause::Startup).await;
        assert!(!st.text_read_failed);

        std::fs::set_permissions(&default, std::fs::Permissions::from_mode(0o000)).unwrap();
        t.reload(&mut st, LoadCause::FileChanged).await;
        assert!(st.text_read_failed);
        let now = Instant::now();
        assert_eq!(st.text_read_failures, 1);
        let first_due = st.text_retry_at.expect("retry scheduled");
        assert!(
            first_due >= now + Duration::from_secs(2),
            "first retry waits ~3 s"
        );
        assert!(
            !st.text_retry_wanted(now),
            "no immediate retry on the next tick"
        );

        // Each retry-tick attempt after a persistent failure pushes the next attempt further.
        t.reload_with(&mut st, LoadCause::FileChanged, true).await;
        assert_eq!(st.text_read_failures, 2);
        let second_due = st.text_retry_at.expect("retry rescheduled");
        assert!(
            second_due > first_due + Duration::from_secs(2),
            "the backoff grows on a persistent error"
        );
        t.reload_with(&mut st, LoadCause::FileChanged, true).await;
        assert_eq!(st.text_read_failures, 3);
        assert!(!st.text_retry_wanted(Instant::now()));
        assert!(st.text_retry_wanted(second_due + Duration::from_secs(20)));
        assert_eq!(text_retry_backoff(1), Duration::from_secs(3));
        assert_eq!(text_retry_backoff(2), Duration::from_secs(6));
        assert_eq!(text_retry_backoff(32), MAX_TEXT_RETRY);

        // A restored file clears the failure and the backoff immediately.
        let _ = std::fs::set_permissions(&default, std::fs::Permissions::from_mode(0o600));
        t.reload(&mut st, LoadCause::Explicit).await;
        assert!(!st.text_read_failed);
        assert_eq!(st.text_read_failures, 0);
        assert!(st.text_retry_at.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extension_states_come_from_the_extension_host_reports() {
        let dir = tmpdir("ext-states-host");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(ext_dir.join("ext-ok")).unwrap();
        std::fs::create_dir_all(ext_dir.join("ext-off")).unwrap();
        std::fs::create_dir_all(ext_dir.join("ext-bad")).unwrap();
        std::fs::write(
            ext_dir.join("ext-ok/ext.toml"),
            "name = \"ext-ok\"\n[matcher]\napp_name = [\"*\"]\n",
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("ext-off/ext.toml"),
            "name = \"ext-off\"\nbackend = \"wasm\"\nmodule = \"missing.wasm\"\n[matcher]\napp_name = [\"*\"]\n",
        )
        .unwrap();
        std::fs::write(ext_dir.join("ext-bad/ext.toml"), "name = [").unwrap();

        // A real host load: the skipped extension is Disabled, the broken one Faulted.
        let host = {
            let mut b =
                gorca_ext_host::ExtHost::builder(Arc::new(gorca_core::MirrorDirectory::new()));
            b = b.skip("ext-off");
            b.load_dir(&ext_dir);
            b.build()
        };
        let states = ExtStateSource::from_host(&ext_dir, &host);
        assert_eq!(
            states.ext_toml.get("ext-off/ext.toml"),
            Some(&ExtState::Disabled)
        );
        assert_eq!(
            states.ext_toml.get("ext-bad/ext.toml"),
            Some(&ExtState::Faulted)
        );
        // ext-ok has no module in this fixture, so the host could not load it: Faulted.
        assert_eq!(
            states.ext_toml.get("ext-ok/ext.toml"),
            Some(&ExtState::Faulted)
        );

        // The active branch comes from the same report mapping.
        let reports = vec![
            gorca_ext_host::LoadReport {
                path: ext_dir.join("ext-ok/ext.toml"),
                name: Some("ext-ok".to_owned()),
                result: Ok(()),
            },
            gorca_ext_host::LoadReport {
                path: ext_dir.join("ext-off/ext.toml"),
                name: Some("ext-off".to_owned()),
                result: Ok(()),
            },
        ];
        let loaded: std::collections::BTreeSet<&str> = ["ext-ok"].into_iter().collect();
        let states = ExtStateSource::from_reports(&ext_dir, &reports, &loaded);
        assert_eq!(
            states.ext_toml.get("ext-ok/ext.toml"),
            Some(&ExtState::Active)
        );
        assert_eq!(
            states.ext_toml.get("ext-off/ext.toml"),
            Some(&ExtState::Disabled)
        );
    }

    #[test]
    fn extension_state_from_the_production_source_gates_dictionary_and_symbol_layers() {
        let dir = tmpdir("ext-state-gate");
        let ext_dir = dir.join("extensions");
        let ext_root = ext_dir.join("ext-a");
        std::fs::create_dir_all(ext_root.join("dictionaries")).unwrap();
        std::fs::create_dir_all(ext_root.join("symbols")).unwrap();
        std::fs::write(
            ext_root.join("dictionaries/ru.toml"),
            "schema = 1\n[[rule]]\nmatch = \"anywhere\"\npattern = \"zzz\"\nreplace = \"z\"\n",
        )
        .unwrap();
        std::fs::write(
            ext_root.join("symbols/ru.dic"),
            "!\tвосклицательный знак\tall\tnever\n",
        )
        .unwrap();
        std::fs::write(
            ext_root.join("ext.toml"),
            "name = \"ext-a\"\n[matcher]\napp_name = [\"app-a\"]\n[[dictionary]]\nfile = \"dictionaries/ru.toml\"\nlang = \"ru\"\n[[symbols]]\nfile = \"symbols/ru.dic\"\n",
        )
        .unwrap();
        for (state, active) in [
            (ExtState::Active, true),
            (ExtState::Disabled, false),
            (ExtState::Faulted, false),
            (ExtState::Unloaded, false),
        ] {
            let source = ExtStateSource {
                ext_toml: [("ext-a/ext.toml".to_owned(), state)].into_iter().collect(),
                ..ExtStateSource::default()
            };
            let (exts, _) = read_ext_dir(&ext_dir, &source).unwrap();
            assert_eq!(exts.len(), 1);
            assert_eq!(exts[0].state, state, "{state:?}");
            let raw = dict_load::read_raw(Some(&dir), Some(&ext_dir), &exts);
            assert_eq!(
                raw.ext_dicts.len(),
                usize::from(active),
                "dictionary layer state {state:?}"
            );
            assert_eq!(
                raw.ext_symbols.len(),
                usize::from(active),
                "symbol layer state {state:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_manifest_states_follow_the_trust_record_and_digest() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("pkg-state");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(ext_dir.join("pkg")).unwrap();
        std::fs::write(
            ext_dir.join("pkg/manifest.toml"),
            "manifest-version = 2\n[plugin]\nid = \"gorca.pkg\"\nname = \"Pkg\"\n[match]\napps = [\"app-p\"]\n",
        )
        .unwrap();
        let trust_path = dir.join("plugin-trust.toml");
        let write_trust = |enabled: bool| {
            std::fs::write(
                &trust_path,
                format!(
                    "version = 1\n[[plugin]]\nid = \"gorca.pkg\"\ndigest = \"sha256:{}\"\nmanifest = \"sha256:{}\"\nlevel = \"trusted\"\nenabled = {enabled}\nconsent = []\ntrusted-on = \"2026-12-19\"\n",
                    "0".repeat(64),
                    "0".repeat(64)
                ),
            )
            .unwrap();
            std::fs::set_permissions(&trust_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        // No trust record: untrusted, so Unloaded.
        let source = ExtStateSource::default();
        let (exts, _) = read_ext_dir(&ext_dir, &source).unwrap();
        assert_eq!(exts[0].state, ExtState::Unloaded);
        assert_eq!(exts[0].id, "gorca.pkg");

        // Disabled record: Disabled even when the package bytes do not match.
        write_trust(false);
        let source = ExtStateSource {
            trust_file: Some(trust_path.clone()),
            ..ExtStateSource::default()
        };
        let (exts, _) = read_ext_dir(&ext_dir, &source).unwrap();
        assert_eq!(exts[0].state, ExtState::Disabled);

        // Enabled record with a mismatching package: Faulted, never Active.
        write_trust(true);
        let (exts, _) = read_ext_dir(&ext_dir, &source).unwrap();
        assert_eq!(exts[0].state, ExtState::Faulted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_experimental_reads_defaults_and_safe_mode_forces_off() {
        let dir = tmpdir("experimental");
        let path = dir.join("gorca.toml");
        let missing = startup_experimental(&path).await;
        assert_eq!(missing, gorca_config::ExperimentalSettings::default());
        assert!(
            missing.representation
                && missing.related
                && missing.summaries
                && missing.map_surface
                && missing.semantic_graph
                && missing.semantic_alternative
                && missing.experience
                && missing.experience_heuristics
                && missing.experience_model
                && missing.experience_map
                && !missing.learned_weights,
            "previews are on by default; learned weights stay off without a qualified pack"
        );
        std::fs::write(
            &path,
            "schema = 12\n[experimental]\nrepresentation = true\nrelated = true\nsummaries = true\nmap_surface = true\nsemantic_graph = true\nsemantic_alternative = true\nexperience = true\nexperience_heuristics = true\nexperience_model = true\nexperience_map = true\nlearned_weights = true\n",
        )
        .unwrap();
        let loaded = startup_experimental(&path).await;
        assert!(
            loaded.representation
                && loaded.related
                && loaded.summaries
                && loaded.map_surface
                && loaded.semantic_graph
                && loaded.semantic_alternative
                && loaded.experience
                && loaded.experience_heuristics
                && loaded.experience_model
                && loaded.experience_map
                && loaded.learned_weights
        );
        assert!(loaded.related_v2_effective());
        assert!(loaded.semantic_alternative_effective());
        assert!(loaded.map_surface_effective());
        assert!(loaded.experience_effective());
        assert!(loaded.experience_heuristics_effective());
        assert!(loaded.experience_model_effective());
        assert!(loaded.experience_map_effective());
        let safe = loaded.safe_off();
        assert!(
            !safe.representation
                && !safe.related
                && !safe.summaries
                && !safe.map_surface
                && !safe.semantic_graph
                && !safe.semantic_alternative
                && !safe.experience
                && !safe.experience_heuristics
                && !safe.experience_model
                && !safe.experience_map
                && !safe.learned_weights
        );
        assert!(!safe.related_v2_effective());
        assert!(!safe.semantic_alternative_effective());
        assert!(!safe.map_surface_effective());
        assert!(!safe.experience_effective());
        assert!(!safe.experience_heuristics_effective());
        assert!(!safe.experience_model_effective());
        assert!(!safe.experience_map_effective());
        // Safe mode leaves the file untouched.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("representation = true"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_keeps_the_oldest_original_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("bak");
        let path = dir.join("gorca.toml");
        backup_existing(&path, 1, b"first").unwrap();
        backup_existing(&path, 1, b"second").unwrap();
        let bak = dir.join("gorca.toml.bak-v1");
        assert_eq!(std::fs::read(&bak).unwrap(), b"first");
        let mode = std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        backup_existing(&path, 2, b"older").unwrap();
        assert!(dir.join("gorca.toml.bak-v2").exists());
    }
}
