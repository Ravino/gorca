// SPDX-License-Identifier: GPL-3.0-or-later
//! First-run onboarding runtime in the daemon (ADR-0012 §2.9, slice 0.9d3).
//!
//! The core Reader owns the chooser flow and speaks the prompts; this module owns the timeout-
//! bounded file side: deciding whether onboarding or "what's new" starts, persisting
//! `onboarding.toml` atomically under the shared lock, patching the chosen settings keys into
//! `gorca.toml`, running the read-only Orca import, and the `gorca onboarding` / `gorca help`
//! CLI commands.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gorca_core::onboarding::{
    ONBOARDING_FILE, Onboarding, OnboardingBoot, OnboardingChoices, OnboardingNotice,
    OnboardingRequest, OnboardingState, OnboardingUpdate,
};
use gorca_i18n::{Arg, Lang, MsgId, tf_in};
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};

use crate::cli::Options;
use crate::input_file::{lock_settings, replace_atomic};
use crate::orca_import::{ImportOrcaCmd, ImportPaths, run_import_cmd};

/// Where onboarding reads and writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OnboardingPaths {
    pub onboarding: PathBuf,
    pub config: PathBuf,
    /// The read-only Orca settings file (never written).
    pub orca: PathBuf,
}

impl OnboardingPaths {
    /// Resolve from the process environment (main and CLI commands). `GORCA_CONFIG` wins over
    /// `XDG_CONFIG_HOME/gorca/gorca.toml`; `onboarding.toml` lives next to the config file.
    #[must_use]
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |k: &str| get(k).filter(|v| !v.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let config_dir = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")))
            .map(|d| d.join("gorca"))?;
        let config =
            var("GORCA_CONFIG").map_or_else(|| config_dir.join("gorca.toml"), PathBuf::from);
        let onboarding = config.parent().map_or_else(
            || config_dir.join(ONBOARDING_FILE),
            |d| d.join(ONBOARDING_FILE),
        );
        let data_dir = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
            .unwrap_or_else(|| PathBuf::from(".local/share"));
        Some(Self {
            onboarding,
            config,
            orca: data_dir.join("orca/user-settings.conf"),
        })
    }

    /// Resolve from resolved [`Options`] (daemon startup). `None` when no config path is known
    /// (isolated tests and runs that never read a settings file).
    #[must_use]
    pub fn from_options(opts: &Options) -> Option<Self> {
        let config = opts.config_path.clone().or_else(|| {
            opts.layout
                .config_dir
                .as_ref()
                .map(|d| d.join("gorca.toml"))
        })?;
        let onboarding = config.parent().map_or_else(
            || {
                opts.layout.config_dir.as_ref().map_or_else(
                    || PathBuf::from(ONBOARDING_FILE),
                    |d| d.join(ONBOARDING_FILE),
                )
            },
            |d| d.join(ONBOARDING_FILE),
        );
        let data_dir = opts
            .data_home
            .clone()
            .or_else(|| opts.home.as_ref().map(|h| h.join(".local/share")));
        let orca = data_dir.map_or_else(
            || PathBuf::from("/nonexistent/orca/user-settings.conf"),
            |d| d.join("orca/user-settings.conf"),
        );
        Some(Self {
            onboarding,
            config,
            orca,
        })
    }
}

/// Errors of onboarding persistence/settings patching (driver: the daemon request task).
#[derive(Debug, thiserror::Error)]
pub enum OnboardingError {
    #[error("onboarding file I/O: {0}")]
    Io(#[from] io::Error),
    #[error("gorca settings are from a newer version; onboarding choices were not applied")]
    ConfigNewer,
    #[error("gorca settings could not be validated; onboarding choices were not applied")]
    ConfigInvalid,
}

/// Pure trigger decision for the startup matrix (ADR-0012 §2.9). Kept separate from file I/O so
/// every row is easy to test and impossible to regress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootPlan {
    None,
    Tutorial {
        onboarding: Onboarding,
        resumed: bool,
        corrupt: bool,
    },
    WhatsNew {
        onboarding: Onboarding,
        version: String,
    },
}

/// Decide whether the daemon starts the tutorial, shows "what's new", or does nothing.
#[allow(clippy::fn_params_excessive_bools)]
#[must_use]
pub fn decide_boot(
    config_exists: bool,
    onboarding_present: bool,
    parsed: Option<&Onboarding>,
    diagnostics: &[String],
    disabled: bool,
    safe_mode: bool,
    current: &str,
) -> BootPlan {
    if disabled || safe_mode {
        return BootPlan::None;
    }
    if !onboarding_present {
        if config_exists {
            let onboarding = Onboarding {
                state: OnboardingState::Done,
                ..Onboarding::default()
            };
            return BootPlan::WhatsNew {
                onboarding,
                version: current.to_owned(),
            };
        }
        let mut onboarding = Onboarding::default();
        onboarding.begin_tutorial();
        return BootPlan::Tutorial {
            onboarding,
            resumed: false,
            corrupt: false,
        };
    }
    let mut onboarding = parsed.cloned().unwrap_or_default();
    if !diagnostics.is_empty() {
        // Corrupt/unknown file: restart at NotStarted with a diagnostic, never block startup.
        onboarding.state = OnboardingState::NotStarted;
        onboarding.choices.clear();
        return BootPlan::Tutorial {
            onboarding,
            resumed: false,
            corrupt: true,
        };
    }
    match onboarding.state {
        OnboardingState::NotStarted => {
            onboarding.begin_tutorial();
            BootPlan::Tutorial {
                onboarding,
                resumed: false,
                corrupt: false,
            }
        }
        OnboardingState::Language
        | OnboardingState::Keyboard
        | OnboardingState::Speech
        | OnboardingState::Practice(_) => BootPlan::Tutorial {
            onboarding,
            resumed: true,
            corrupt: false,
        },
        OnboardingState::Done | OnboardingState::Skipped => {
            if onboarding.needs_whats_new(current) {
                BootPlan::WhatsNew {
                    onboarding,
                    version: current.to_owned(),
                }
            } else {
                BootPlan::None
            }
        }
    }
}

fn read_onboarding(path: &Path) -> (Option<String>, Vec<String>) {
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => (Some(text), Vec::new()),
            Err(_) => (
                Some(String::new()),
                vec!["onboarding file is not valid UTF-8".to_owned()],
            ),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, Vec::new()),
        Err(e) => (
            Some(String::new()),
            vec![format!("cannot read onboarding file: {e}")],
        ),
    }
}

/// Persist one onboarding state atomically under the shared lock (blocking; callers run it on a
/// blocking task with a deadline).
pub fn write_onboarding(path: &Path, onboarding: &Onboarding) -> io::Result<()> {
    let _lock = lock_settings(path)?;
    replace_atomic(path, onboarding.render().as_bytes())
}

/// Resolve the daemon's startup decision from disk, persisting the fresh/transition states.
/// Safe mode and the test/private-session opt-out write nothing and return [`OnboardingBoot::None`].
#[must_use]
pub fn resolve_boot(
    paths: &OnboardingPaths,
    disabled: bool,
    safe_mode: bool,
    current: &str,
) -> OnboardingBoot {
    if disabled || safe_mode {
        return OnboardingBoot::None;
    }
    let config_exists = paths.config.exists();
    let onboarding_present = paths.onboarding.exists();
    let (text, mut read_diags) = read_onboarding(&paths.onboarding);
    let (parsed, parse_diags) = Onboarding::parse(text.as_deref());
    if onboarding_present {
        read_diags.extend(parse_diags.iter().cloned());
    }
    let plan = decide_boot(
        config_exists,
        onboarding_present,
        onboarding_present.then_some(&parsed),
        &read_diags,
        disabled,
        safe_mode,
        current,
    );
    match plan {
        BootPlan::None => OnboardingBoot::None,
        BootPlan::Tutorial {
            mut onboarding,
            resumed,
            corrupt,
        } => {
            if !resumed {
                if corrupt {
                    // Keep the reset state on disk now; the Reader advances and persists Language.
                    onboarding.state = OnboardingState::NotStarted;
                }
                if let Err(e) = write_onboarding(&paths.onboarding, &onboarding) {
                    tracing::warn!(error = %e, path = %paths.onboarding.display(), "onboarding state could not be written");
                }
            }
            OnboardingBoot::Tutorial {
                onboarding,
                resumed,
                corrupt,
            }
        }
        BootPlan::WhatsNew {
            onboarding,
            version,
        } => {
            if !onboarding_present {
                // Mark the existing 0.8 profile Done; `last_version` stays unset so the one-time
                // what's-new chooser appears and records the version when dismissed.
                if let Err(e) = write_onboarding(&paths.onboarding, &onboarding) {
                    tracing::warn!(error = %e, path = %paths.onboarding.display(), "onboarding state could not be written");
                }
            }
            OnboardingBoot::WhatsNew {
                onboarding,
                version,
            }
        }
    }
}

fn set_doc_key(doc: &mut DocumentMut, target: &str, value: TomlValue) -> bool {
    let Some((section, key)) = target.split_once('.') else {
        return false;
    };
    if !doc.get(section).is_some_and(Item::is_table) {
        doc[section] = Item::Table(Table::new());
    }
    let Some(table) = doc.get_mut(section).and_then(Item::as_table_mut) else {
        return false;
    };
    let mut new = value;
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    table[key] = Item::Value(new);
    true
}

fn read_config(path: &Path) -> Result<Option<String>, OnboardingError> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| OnboardingError::ConfigInvalid),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(OnboardingError::Io(e)),
    }
}

fn render_choices(
    original: Option<&str>,
    choices: &OnboardingChoices,
) -> Result<String, OnboardingError> {
    let original_text = original.unwrap_or("");
    let saved = gorca_config::save(original_text, &gorca_config::Overlay::default()).map_err(
        |e| match e {
            gorca_config::SaveError::NewerSchema(_) => OnboardingError::ConfigNewer,
            gorca_config::SaveError::Syntax(_) | gorca_config::SaveError::InputProfileShape => {
                OnboardingError::ConfigInvalid
            }
        },
    )?;
    let mut doc: DocumentMut = saved
        .text
        .parse()
        .map_err(|_| OnboardingError::ConfigInvalid)?;
    let c = choices;
    let mut set = |target: &str, value: TomlValue| -> Result<(), OnboardingError> {
        if set_doc_key(&mut doc, target, value) {
            Ok(())
        } else {
            Err(OnboardingError::ConfigInvalid)
        }
    };
    if let Some(v) = &c.language {
        set("speech.language", TomlValue::from(v.as_str()))?;
    }
    if let Some(v) = &c.keyboard_preset {
        set("keyboard.preset", TomlValue::from(v.name()))?;
    }
    if let Some(v) = &c.keyboard_layout {
        set("keyboard.layout", TomlValue::from(v.name()))?;
    }
    if let Some(v) = &c.keyboard_modifiers {
        let mut arr = toml_edit::Array::new();
        for m in v {
            arr.push(m.as_str());
        }
        set("keyboard.modifiers", TomlValue::Array(arr))?;
    }
    if let Some(v) = &c.speech_backend {
        set("speech.backend", TomlValue::from(v.name()))?;
    }
    if let Some(v) = c.speech_rate {
        set("speech.rate", TomlValue::from(i64::from(v)))?;
    }
    if let Some(v) = c.speech_pitch {
        set("speech.pitch", TomlValue::from(i64::from(v)))?;
    }
    if let Some(v) = c.speech_volume {
        set("speech.volume", TomlValue::from(i64::from(v)))?;
    }
    if let Some(v) = &c.speech_voice {
        set("speech.voice", TomlValue::from(v.as_str()))?;
    }
    let text = doc.to_string();
    let check = gorca_config::load(Some(&text), &gorca_config::Presets::builtin());
    if check.newer_schema || !check.file_ok {
        return Err(OnboardingError::ConfigInvalid);
    }
    if check
        .diags
        .iter()
        .any(|d| d.severity == gorca_config::Severity::Error)
    {
        return Err(OnboardingError::ConfigInvalid);
    }
    Ok(text)
}

/// Patch the chosen onboarding settings into `gorca.toml` under the shared lock, preserving the
/// rest of the user's file and validating with `gorca-config`. Returns whether the file changed.
pub fn patch_config_for_choices(
    config: &Path,
    choices: &OnboardingChoices,
) -> Result<bool, OnboardingError> {
    if choices.is_empty() {
        return Ok(false);
    }
    let _lock = lock_settings(config)?;
    let original = read_config(config)?;
    let rendered = render_choices(original.as_deref(), choices)?;
    if original.as_deref() == Some(rendered.as_str()) {
        return Ok(false);
    }
    replace_atomic(config, rendered.as_bytes())?;
    Ok(true)
}

/// Merge one Reader update into the persisted onboarding file, keeping the import markers, and
/// apply the selected settings keys.
pub fn apply_update(
    paths: &OnboardingPaths,
    update: &OnboardingUpdate,
) -> Result<(), OnboardingError> {
    patch_config_for_choices(&paths.config, &update.choices)?;
    let _lock = lock_settings(&paths.onboarding)?;
    let bytes = match std::fs::read(&paths.onboarding) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(OnboardingError::Io(e)),
    };
    let existing = bytes.and_then(|b| String::from_utf8(b).ok());
    let (mut onboarding, _) = Onboarding::parse(existing.as_deref());
    onboarding.state = update.state;
    onboarding.choices = update.choices.clone();
    onboarding.last_version.clone_from(&update.last_version);
    replace_atomic(&paths.onboarding, onboarding.render().as_bytes())?;
    Ok(())
}

/// The daemon side of one Reader runtime: where the files live and the resolved fallback
/// language for the read-only Orca import summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OnboardingHost {
    pub paths: OnboardingPaths,
    pub lang: String,
}

/// Handle one [`OnboardingRequest`] on a blocking task's side. The caller applies the deadline
/// and forwards a returned [`OnboardingNotice`] to the Reader. A successful save needs no
/// answer (the Reader already advanced); a failed save and every import completion do.
#[must_use]
pub fn handle_request(
    paths: &OnboardingPaths,
    lang: &str,
    req: &OnboardingRequest,
) -> Option<OnboardingNotice> {
    match req {
        OnboardingRequest::Save(update) => match apply_update(paths, update) {
            Ok(()) => None,
            Err(e) => {
                tracing::warn!(error = %e, "onboarding update failed");
                Some(OnboardingNotice::SaveFailed)
            }
        },
        OnboardingRequest::ImportOrca => Some(run_import_request(paths, lang)),
    }
}

/// Run the read-only Orca import apply path (`--yes`) and return the localized summary or a
/// one-line reason. The import keeps its own backup, lock and atomic config replace; it never
/// writes Orca's files.
#[must_use]
pub fn run_import_request(paths: &OnboardingPaths, lang: &str) -> OnboardingNotice {
    let import = ImportPaths {
        orca: paths.orca.clone(),
        config: paths.config.clone(),
        onboarding: paths.onboarding.clone(),
    };
    let fallback = lang.to_owned();
    let get_env = |k: &str| (k == "LANG").then(|| fallback.clone());
    let (out, err, ok) = run_import_cmd(
        ImportOrcaCmd {
            dry_run: false,
            yes: true,
        },
        &import,
        &get_env,
    );
    if ok {
        let summary = out
            .lines()
            .find_map(|line| line.strip_prefix("summary = "))
            .map(|s| Arc::<str>::from(s.trim()));
        OnboardingNotice::ImportDone {
            summary,
            error: None,
        }
    } else {
        let reason = err
            .trim()
            .strip_prefix("gorca:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Arc::<str>::from);
        OnboardingNotice::ImportDone {
            summary: None,
            error: reason,
        }
    }
}

/// `gorca onboarding start|reset|status` (also `gorca tutorial`). Returns stdout, stderr and ok.
#[must_use]
pub fn run_onboarding_cli(
    action: OnboardingCliAction,
    paths: Option<&OnboardingPaths>,
    lang: Lang,
) -> (String, String, bool) {
    let Some(paths) = paths else {
        let msg = gorca_i18n::t_in(lang, MsgId::OnboardingCliPathUnknown);
        return (String::new(), format!("{msg}\n"), false);
    };
    let error = |reason: String| {
        (
            String::new(),
            format!(
                "{}\n",
                gorca_i18n::tf_in(
                    lang,
                    MsgId::OnboardingCliError,
                    &[("reason", Arg::from(reason.as_str()))]
                )
            ),
            false,
        )
    };
    match action {
        OnboardingCliAction::Status => {
            let (text, diags) = read_onboarding(&paths.onboarding);
            let (o, parse_diags) = Onboarding::parse(text.as_deref());
            let mut out = String::new();
            let _ = writeln!(out, "state = {}", o.state.name());
            let _ = writeln!(
                out,
                "last_version = {}",
                o.last_version.as_deref().unwrap_or("none")
            );
            let _ = writeln!(
                out,
                "imported_from = {}",
                o.imported_from.as_deref().unwrap_or("none")
            );
            let _ = writeln!(out, "path = {}", paths.onboarding.display());
            let mut err = String::new();
            for d in diags.iter().chain(parse_diags.iter()) {
                let _ = writeln!(err, "diagnostic = {d}");
            }
            (out, err, true)
        }
        OnboardingCliAction::Start => {
            let (text, _) = read_onboarding(&paths.onboarding);
            let (mut o, _) = Onboarding::parse(text.as_deref());
            o.begin_tutorial();
            match write_onboarding(&paths.onboarding, &o) {
                Ok(()) => (
                    format!("{}\n", gorca_i18n::t_in(lang, MsgId::OnboardingStarted)),
                    String::new(),
                    true,
                ),
                Err(e) => error(e.to_string()),
            }
        }
        OnboardingCliAction::Reset => {
            let (text, _) = read_onboarding(&paths.onboarding);
            let (mut o, _) = Onboarding::parse(text.as_deref());
            o.reset();
            match write_onboarding(&paths.onboarding, &o) {
                Ok(()) => (
                    format!("{}\n", gorca_i18n::t_in(lang, MsgId::OnboardingResetDone)),
                    String::new(),
                    true,
                ),
                Err(e) => error(e.to_string()),
            }
        }
    }
}

/// `gorca onboarding ...` action.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OnboardingCliAction {
    Start,
    Reset,
    Status,
}

fn help_roots(doc_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(d) = doc_dir {
        roots.push(d.to_owned());
    }
    roots.push(PathBuf::from("/usr/share/doc/gorca-doc/html"));
    roots.push(PathBuf::from("/usr/local/share/doc/gorca-doc/html"));
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        roots.push(dir.join("../share/doc/gorca-doc/html"));
        roots.push(dir.join("../../share/doc/gorca-doc/html"));
    }
    roots.push(PathBuf::from("docs/user-guide"));
    roots.push(PathBuf::from("debian/build/docs"));
    roots
}

fn help_topic_slug(topic: &str) -> Option<String> {
    let t = topic.trim().to_ascii_lowercase();
    if t.is_empty()
        || t.len() > 64
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let mapped = match t.as_str() {
        "tutorial" | "onboarding" | "switch" | "takeover" | "orca" | "import" => "getting-started",
        "quick" | "reference" => "quick-reference",
        other => other,
    };
    Some(mapped.to_owned())
}

fn help_lang_dir(root: &Path, lang: Lang) -> PathBuf {
    root.join(match lang {
        Lang::Ru => "ru",
        Lang::En => "en",
    })
}

fn find_help_file(root: &Path, lang: Lang, slug: Option<&str>) -> Option<PathBuf> {
    let lang_dir = help_lang_dir(root, lang);
    let en_dir = root.join("en");
    let mut candidates: Vec<PathBuf> = Vec::new();
    match slug {
        None => {
            for dir in [&lang_dir, &en_dir, root] {
                candidates.push(dir.join("index.html"));
            }
            candidates.push(root.join("getting-started.md"));
            if lang == Lang::Ru {
                candidates.push(root.join("ru/getting-started.md"));
            }
        }
        Some(slug) => {
            let html = format!("{slug}.html");
            for dir in [&lang_dir, &en_dir, root] {
                candidates.push(dir.join(&html));
            }
            let md = format!("{slug}.md");
            if lang == Lang::Ru {
                candidates.push(root.join("ru").join(&md));
                candidates.push(root.join(format!("ru-{md}")));
            }
            candidates.push(root.join(&md));
            candidates.push(root.join("docs/user-guide").join(&md));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn help_topics(roots: &[PathBuf], lang: Lang) -> Vec<String> {
    let mut topics = Vec::new();
    for root in roots {
        let dirs = [help_lang_dir(root, lang), root.join("en"), root.to_owned()];
        for dir in dirs {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let path = entry.path();
                let is_help = path.extension().is_some_and(|e| e == "html" || e == "md");
                if !is_help {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if stem == "index" || stem.starts_with("ru-") {
                    continue;
                }
                if !topics.iter().any(|t| t == stem) {
                    topics.push(stem.to_owned());
                }
            }
        }
    }
    topics.sort();
    topics
}

/// `gorca help [topic]`: print the local guide page (HTML or Markdown) in the requested language.
/// Returns stdout, stderr and ok. No external assets or network are needed.
#[must_use]
pub fn run_help_cmd(
    topic: Option<&str>,
    lang: Lang,
    doc_dir: Option<&Path>,
) -> (String, String, bool) {
    let roots = help_roots(doc_dir);
    let fail_msg = |id: MsgId, topic: Option<&str>| -> (String, String, bool) {
        let text = match topic {
            Some(t) => tf_in(lang, id, &[("topic", Arg::from(t))]),
            None => gorca_i18n::t_in(lang, id).to_owned(),
        };
        (String::new(), format!("{text}\n"), false)
    };
    let slug = match topic {
        None => None,
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "topics" => {
                let topics = help_topics(&roots, lang);
                if topics.is_empty() {
                    return fail_msg(MsgId::HelpGuideMissing, None);
                }
                let joined = topics.join(", ");
                let text = tf_in(
                    lang,
                    MsgId::HelpTopicsTitle,
                    &[("topics", Arg::from(joined.as_str()))],
                );
                return (format!("{text}\n"), String::new(), true);
            }
            _ => match help_topic_slug(raw) {
                Some(s) => Some(s),
                None => return fail_msg(MsgId::HelpTopicNotFound, Some(raw)),
            },
        },
    };
    let mut any_root = false;
    for root in &roots {
        if !root.is_dir() {
            continue;
        }
        any_root = true;
        if let Some(file) = find_help_file(root, lang, slug.as_deref())
            && let Ok(text) = std::fs::read_to_string(&file)
        {
            return (text, String::new(), true);
        }
    }
    if any_root {
        fail_msg(MsgId::HelpTopicNotFound, topic)
    } else {
        fail_msg(MsgId::HelpGuideMissing, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn tmpdir(tag: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d =
            std::env::temp_dir().join(format!("gorca-onboarding-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    fn paths_in(dir: &Path) -> OnboardingPaths {
        OnboardingPaths {
            onboarding: dir.join("gorca/onboarding.toml"),
            config: dir.join("gorca/gorca.toml"),
            orca: dir.join("data/orca/user-settings.conf"),
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn boot_matrix_covers_fresh_existing_disabled_safe_and_resume() {
        // Fresh install: no onboarding and no config -> tutorial at Language, file written.
        let d = tmpdir("fresh");
        let p = paths_in(&d);
        let boot = resolve_boot(&p, false, false, "0.9.0");
        assert!(matches!(
            &boot,
            OnboardingBoot::Tutorial {
                onboarding,
                resumed: false,
                corrupt: false
            } if onboarding.state == OnboardingState::Language
        ));
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("file")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::Language);

        // Existing 0.8 profile: config only -> Done plus why-new chooser; no language prompt.
        let d = tmpdir("existing");
        let p = paths_in(&d);
        write(&p.config, "schema = 12\n");
        let boot = resolve_boot(&p, false, false, "0.9.0");
        assert!(matches!(
            &boot,
            OnboardingBoot::WhatsNew { onboarding, version }
                if onboarding.state == OnboardingState::Done && version == "0.9.0"
        ));
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("file")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::Done);
        assert_eq!(o.last_version, None);

        // Disabled: no files, no prompts.
        let d = tmpdir("disabled");
        let p = paths_in(&d);
        assert_eq!(resolve_boot(&p, true, false, "0.9.0"), OnboardingBoot::None);
        assert!(!p.onboarding.exists());
        assert!(!p.config.exists());

        // Safe mode: never runs and never writes.
        let d = tmpdir("safe");
        let p = paths_in(&d);
        assert_eq!(resolve_boot(&p, false, true, "0.9.0"), OnboardingBoot::None);
        assert!(!p.onboarding.exists());

        // Resume in-progress at the exact persisted step.
        for state in [
            OnboardingState::Language,
            OnboardingState::Keyboard,
            OnboardingState::Speech,
            OnboardingState::Practice(2),
        ] {
            let d = tmpdir("resume");
            let p = paths_in(&d);
            write(
                &p.onboarding,
                &Onboarding {
                    state,
                    ..Onboarding::default()
                }
                .render(),
            );
            let boot = resolve_boot(&p, false, false, "0.9.0");
            assert!(matches!(
                boot,
                OnboardingBoot::Tutorial {
                    onboarding,
                    resumed: true,
                    corrupt: false
                } if onboarding.state == state
            ));
        }

        // Done with an older version -> what's new; same version -> nothing.
        let d = tmpdir("done-old");
        let p = paths_in(&d);
        write(
            &p.onboarding,
            &Onboarding {
                state: OnboardingState::Done,
                last_version: Some("0.8.1".to_owned()),
                ..Onboarding::default()
            }
            .render(),
        );
        assert!(matches!(
            resolve_boot(&p, false, false, "0.9.0"),
            OnboardingBoot::WhatsNew { .. }
        ));
        write(
            &p.onboarding,
            &Onboarding {
                state: OnboardingState::Done,
                last_version: Some("0.9.0".to_owned()),
                ..Onboarding::default()
            }
            .render(),
        );
        assert_eq!(
            resolve_boot(&p, false, false, "0.9.0"),
            OnboardingBoot::None
        );

        // Skipped with an older version gets what's new once; skipping records the version.
        write(
            &p.onboarding,
            &Onboarding {
                state: OnboardingState::Skipped,
                last_version: Some("0.8.1".to_owned()),
                ..Onboarding::default()
            }
            .render(),
        );
        assert!(matches!(
            resolve_boot(&p, false, false, "0.9.0"),
            OnboardingBoot::WhatsNew { .. }
        ));
    }

    #[test]
    fn corrupt_file_restarts_with_diagnostic_and_never_blocks() {
        let d = tmpdir("corrupt");
        let p = paths_in(&d);
        write(&p.onboarding, "garbage\nstate = \"nonsense\"\n");
        let boot = resolve_boot(&p, false, false, "0.9.0");
        assert!(matches!(
            boot,
            OnboardingBoot::Tutorial {
                onboarding,
                resumed: false,
                corrupt: true
            } if onboarding.state == OnboardingState::NotStarted
        ));
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("file")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::NotStarted);
    }

    #[test]
    fn atomic_write_uses_private_mode_and_roundtrips() {
        let d = tmpdir("mode");
        let p = paths_in(&d);
        let o = Onboarding {
            state: OnboardingState::Practice(3),
            choices: OnboardingChoices {
                language: Some("ru".to_owned()),
                keyboard_preset: Some(gorca_config::Preset::Orca),
                ..OnboardingChoices::default()
            },
            last_version: Some("0.9.0".to_owned()),
            ..Onboarding::default()
        };
        write_onboarding(&p.onboarding, &o).expect("write");
        let meta = std::fs::metadata(&p.onboarding).expect("meta");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let (back, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("read")));
        assert!(diags.is_empty());
        assert_eq!(back, o);
        // No temp files are left behind.
        let left: Vec<_> = std::fs::read_dir(p.onboarding.parent().expect("parent"))
            .expect("list")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".gorca-tmp-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn apply_update_patches_settings_preserves_import_marker_and_validates() {
        let d = tmpdir("patch");
        let p = paths_in(&d);
        write(&p.config, "# keep\nschema = 12\n[speech]\nrate = 10\n");
        write(
            &p.onboarding,
            "version = 1\nstate = \"language\"\nlast_version = \"0.8.1\"\nimported_from = \"orca\"\nimported_at = \"2026-12-24\"\n",
        );
        let update = OnboardingUpdate {
            state: OnboardingState::Practice(1),
            choices: OnboardingChoices {
                language: Some("ru".to_owned()),
                keyboard_preset: Some(gorca_config::Preset::Orca),
                keyboard_layout: Some(gorca_config::Layout::Laptop),
                keyboard_modifiers: Some(vec!["Insert".to_owned(), "KP_Insert".to_owned()]),
                speech_backend: Some(gorca_config::Backend::Voicego),
                speech_rate: Some(40),
                speech_pitch: Some(60),
                speech_volume: Some(85),
                speech_voice: Some("ru+english".to_owned()),
            },
            last_version: Some("0.9.0".to_owned()),
        };
        apply_update(&p, &update).expect("apply");
        let cfg = std::fs::read_to_string(&p.config).expect("cfg");
        assert!(cfg.contains("# keep"), "{cfg}");
        let loaded = gorca_config::load(Some(&cfg), &gorca_config::Presets::builtin());
        assert!(loaded.file_ok, "{:?}", loaded.diags);
        assert_eq!(loaded.settings.speech.language, "ru");
        assert_eq!(loaded.settings.speech.rate, 40);
        assert_eq!(loaded.settings.speech.pitch, 60);
        assert_eq!(loaded.settings.speech.volume, 85);
        assert_eq!(loaded.settings.speech.voice, "ru+english");
        assert_eq!(
            loaded.settings.speech.backend,
            gorca_config::Backend::Voicego
        );
        assert_eq!(loaded.settings.keyboard.preset, gorca_config::Preset::Orca);
        assert_eq!(
            loaded.settings.keyboard.layout,
            gorca_config::Layout::Laptop
        );
        assert_eq!(
            loaded.settings.keyboard.modifiers,
            ["Insert".to_owned(), "KP_Insert".to_owned()]
        );
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("onb")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::Practice(1));
        assert_eq!(o.last_version.as_deref(), Some("0.9.0"));
        assert_eq!(o.imported_from.as_deref(), Some("orca"));
        assert_eq!(o.imported_at.as_deref(), Some("2026-12-24"));
        assert_eq!(o.choices.speech_rate, Some(40));
    }

    #[test]
    fn invalid_or_newer_config_is_refused_with_no_write() {
        let d = tmpdir("badcfg");
        let p = paths_in(&d);
        write(&p.config, "schema = 99\n");
        let before = std::fs::read(&p.config).expect("read");
        let choices = OnboardingChoices {
            language: Some("ru".to_owned()),
            ..OnboardingChoices::default()
        };
        assert!(matches!(
            patch_config_for_choices(&p.config, &choices),
            Err(OnboardingError::ConfigNewer | OnboardingError::ConfigInvalid)
        ));
        assert_eq!(std::fs::read(&p.config).expect("read"), before);
        // Missing config is created with valid schema 12 defaults plus the chosen key.
        let d = tmpdir("newcfg");
        let p = paths_in(&d);
        patch_config_for_choices(&p.config, &choices).expect("create");
        let loaded = gorca_config::load(
            Some(&std::fs::read_to_string(&p.config).expect("cfg")),
            &gorca_config::Presets::builtin(),
        );
        assert!(loaded.file_ok);
        assert_eq!(loaded.settings.speech.language, "ru");
    }

    #[test]
    fn import_offer_returns_localized_summary_and_keeps_orca_read_only() {
        let d = tmpdir("import");
        let p = paths_in(&d);
        write(&p.config, "schema = 12\n");
        write(
            &p.onboarding,
            &Onboarding {
                state: OnboardingState::Speech,
                ..Onboarding::default()
            }
            .render(),
        );
        let orca = r#"{
  "general": {
    "keyboardLayout": 2,
    "voices": {
      "default": {
        "rate": 55.0,
        "average-pitch": 7.0,
        "gain": 8.0,
        "family": {"name": "ru+english"}
      }
    }
  },
  "profiles": {}
}"#;
        write(&p.orca, orca);
        let notice = run_import_request(&p, "en");
        let OnboardingNotice::ImportDone { summary, error } = notice else {
            panic!("unexpected notice: {notice:?}");
        };
        assert!(error.is_none());
        let summary = summary.expect("summary");
        assert!(summary.contains("Orca import: imported"), "{summary}");
        // Orca file untouched; config got the mapped values; onboarding state/import marker kept.
        assert_eq!(std::fs::read_to_string(&p.orca).expect("orca"), orca);
        let loaded = gorca_config::load(
            Some(&std::fs::read_to_string(&p.config).expect("cfg")),
            &gorca_config::Presets::builtin(),
        );
        assert_eq!(loaded.settings.speech.rate, 55);
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("onb")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::Speech);
        assert_eq!(o.imported_from.as_deref(), Some("orca"));

        // Missing Orca file fails closed with a localized one-line reason and no config change.
        let d2 = tmpdir("import-missing");
        let p2 = paths_in(&d2);
        write(&p2.config, "schema = 12\n");
        let before = std::fs::read_to_string(&p2.config).expect("cfg");
        let notice = run_import_request(&p2, "ru");
        let OnboardingNotice::ImportDone { summary, error } = notice else {
            panic!("unexpected notice");
        };
        assert!(summary.is_none());
        let error = error.expect("reason");
        assert!(
            error.contains("Orca") || error.contains("Orca") || error.contains("настрой"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&p2.config).expect("cfg"), before);
        assert!(!p2.onboarding.exists());
    }

    #[test]
    fn cli_status_start_reset_preserve_import_marker() {
        let d = tmpdir("cli");
        let p = paths_in(&d);
        let (out, err, ok) = run_onboarding_cli(OnboardingCliAction::Status, Some(&p), Lang::En);
        assert!(ok && err.is_empty());
        assert!(out.contains("state = not_started"), "{out}");
        let (_, _, ok) = run_onboarding_cli(OnboardingCliAction::Start, Some(&p), Lang::En);
        assert!(ok);
        let (out, _, _) = run_onboarding_cli(OnboardingCliAction::Status, Some(&p), Lang::En);
        assert!(out.contains("state = language"), "{out}");
        {
            let (mut o, _) =
                Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("read")));
            o.imported_from = Some("orca".to_owned());
            o.imported_at = Some("2026-12-24".to_owned());
            write_onboarding(&p.onboarding, &o).expect("write");
        }
        let (out, _, ok) = run_onboarding_cli(OnboardingCliAction::Reset, Some(&p), Lang::En);
        assert!(ok && out.contains("reset"), "{out}");
        let (o, diags) =
            Onboarding::parse(Some(&std::fs::read_to_string(&p.onboarding).expect("read")));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::NotStarted);
        assert_eq!(o.imported_from.as_deref(), Some("orca"));
        // Missing paths is a clean error, not a panic.
        let (_, err, ok) = run_onboarding_cli(OnboardingCliAction::Status, None, Lang::En);
        assert!(!ok && !err.is_empty());
    }

    #[test]
    fn daemon_startup_fresh_boots_language_and_flag_off_writes_nothing() {
        use crate::cli::Options;
        use crate::state::StateLayout;
        fn opts_in(d: &Path, disabled: bool) -> Options {
            let cfg_dir = d.join("config/gorca");
            let state = d.join("state");
            let cache = d.join("cache");
            std::fs::create_dir_all(&cfg_dir).expect("cfg dir");
            Options {
                config_path: Some(cfg_dir.join("gorca.toml")),
                state_dir: Some(state.clone()),
                home: Some(d.join("home")),
                layout: StateLayout {
                    state_dir: Some(state),
                    config_dir: Some(cfg_dir),
                    cache_dir: Some(cache),
                },
                no_enable: true,
                no_pointer: true,
                no_cues: true,
                onboarding_disabled: disabled,
                ..Options::isolated(
                    &format!("unix:path={}", d.join("no-a11y").display()),
                    &format!("unix:path={}", d.join("no-session").display()),
                    &d.join("no-voicego.sock"),
                    &d.join("no-ssip.sock"),
                )
            }
        }
        let rt = crate::build_runtime().expect("runtime");
        let disabled = tmpdir("daemon-off");
        let d_off = disabled.clone();
        rt.block_on(async move {
            let token = gorca_rt::CancellationToken::new();
            let join = tokio::spawn(crate::run_with(opts_in(&d_off, true), token.clone()));
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            assert!(
                !d_off.join("config/gorca/onboarding.toml").exists(),
                "GORCA_ONBOARDING=0 must not write onboarding.toml"
            );
            token.cancel();
            let out = tokio::time::timeout(std::time::Duration::from_secs(5), join).await;
            assert!(matches!(out, Ok(Ok(Ok(())))), "{out:?}");
        });

        let fresh = tmpdir("daemon-fresh");
        let d_fresh = fresh.clone();
        rt.block_on(async move {
            let token = gorca_rt::CancellationToken::new();
            let join = tokio::spawn(crate::run_with(opts_in(&d_fresh, false), token.clone()));
            let path = d_fresh.join("config/gorca/onboarding.toml");
            let mut seen = false;
            for _ in 0..100 {
                if path.is_file() {
                    seen = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(seen, "fresh daemon start must persist the Language step");
            let (o, diags) = Onboarding::parse(Some(
                &std::fs::read_to_string(&path).expect("onboarding file"),
            ));
            assert!(diags.is_empty(), "{diags:?}");
            assert_eq!(o.state, OnboardingState::Language);
            token.cancel();
            let out = tokio::time::timeout(std::time::Duration::from_secs(5), join).await;
            assert!(matches!(out, Ok(Ok(Ok(())))), "{out:?}");
        });
        assert_eq!(pending_onboarding(&disabled), None);
        let _ = std::fs::remove_dir_all(&disabled);
        let _ = std::fs::remove_dir_all(&fresh);
    }

    fn pending_onboarding(d: &Path) -> Option<String> {
        std::fs::read_to_string(d.join("config/gorca/onboarding.toml")).ok()
    }

    #[test]
    fn onboarding_paths_honor_xdg_data_home_for_the_orca_settings() {
        use crate::cli::Options;
        use crate::state::StateLayout;
        let from_env = OnboardingPaths::from_env(|k| match k {
            "HOME" => Some("/home/u".to_owned()),
            "XDG_CONFIG_HOME" => Some("/cfg".to_owned()),
            "XDG_DATA_HOME" => Some("/data".to_owned()),
            _ => None,
        })
        .expect("paths");
        assert_eq!(from_env.config, PathBuf::from("/cfg/gorca/gorca.toml"));
        assert_eq!(
            from_env.orca,
            PathBuf::from("/data/orca/user-settings.conf")
        );

        let opts = Options {
            layout: StateLayout {
                config_dir: Some(PathBuf::from("/cfg/gorca")),
                ..StateLayout::default()
            },
            home: Some(PathBuf::from("/home/u")),
            data_home: Some(PathBuf::from("/custom/data")),
            ..Options::default()
        };
        let from_options = OnboardingPaths::from_options(&opts).expect("paths");
        assert_eq!(from_options.config, PathBuf::from("/cfg/gorca/gorca.toml"));
        assert_eq!(
            from_options.orca,
            PathBuf::from("/custom/data/orca/user-settings.conf")
        );

        let mut home_only = opts.clone();
        home_only.data_home = None;
        let fallback = OnboardingPaths::from_options(&home_only).expect("paths");
        assert_eq!(
            fallback.orca,
            PathBuf::from("/home/u/.local/share/orca/user-settings.conf")
        );
    }

    #[test]
    fn help_finds_topics_built_trees_and_markdown_without_traversal() {
        let d = tmpdir("help");
        let html = d.join("html");
        write(&html.join("en/index.html"), "<h1>Index EN</h1>");
        write(
            &html.join("en/getting-started.html"),
            "<h1>Getting started EN</h1>",
        );
        write(&html.join("ru/index.html"), "<h1>Индекс</h1>");
        write(
            &html.join("ru/getting-started.html"),
            "<h1>Начало работы</h1>",
        );
        let (out, err, ok) = run_help_cmd(Some("getting-started"), Lang::En, Some(&html));
        assert!(ok && err.is_empty(), "{err}");
        assert!(out.contains("Getting started EN"));
        let (out, _, ok) = run_help_cmd(Some("tutorial"), Lang::Ru, Some(&html));
        assert!(ok);
        assert!(out.contains("Начало работы"));
        let (out, _, ok) = run_help_cmd(None, Lang::En, Some(&html));
        assert!(ok && out.contains("Index EN"));
        let (_, err, ok) = run_help_cmd(Some("../secret"), Lang::En, Some(&html));
        assert!(!ok && err.contains("../secret"), "{err}");
        let (_, err, ok) = run_help_cmd(Some("missing-topic"), Lang::En, Some(&html));
        assert!(!ok && err.contains("missing-topic"), "{err}");
        let (out, _, ok) = run_help_cmd(Some("topics"), Lang::En, Some(&html));
        assert!(ok && out.contains("getting-started"), "{out}");

        let md = d.join("md");
        write(&md.join("getting-started.md"), "# Getting started MD\n");
        let (out, _, ok) = run_help_cmd(Some("getting-started"), Lang::En, Some(&md));
        assert!(ok && out.contains("Getting started MD"));
        let (_, err, ok) =
            run_help_cmd(Some("getting-started"), Lang::En, Some(&d.join("nowhere")));
        assert!(!ok && err.contains("not installed"), "{err}");
    }
}
