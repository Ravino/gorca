// SPDX-License-Identifier: GPL-3.0-or-later
//! First-run onboarding state and transitions (ADR-0012 §2.9, slices 0.9d2–0.9d3).
//!
//! `onboarding.toml` is a separate versioned file in the config directory; it never bumps the
//! settings schema (12). This module is pure: it parses and renders the persisted state, the
//! per-step choices and the read-only Orca import marker, and models the state machine. File
//! I/O (atomic replace, locking, settings patching) stays in the daemon; the chooser flow lives
//! in the core Reader and talks to the daemon through [`OnboardingRequest`].

use std::fmt::Write as _;

/// File name inside the gorca config directory.
pub const ONBOARDING_FILE: &str = "onboarding.toml";

/// Format version of `onboarding.toml`.
pub const ONBOARDING_VERSION: u32 = 1;

/// Number of practice steps in the tutorial (ADR-0012 §2.9: five essential actions).
pub const PRACTICE_STEPS: u8 = 5;

/// The version whose "what's new" the running build knows. A new package compares the persisted
/// `last_version` against this value.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Persisted onboarding step (ADR-0012 §2.9).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum OnboardingState {
    #[default]
    NotStarted,
    Language,
    Keyboard,
    Speech,
    /// Practice step number (0-based).
    Practice(u8),
    Done,
    Skipped,
}

impl OnboardingState {
    /// Stable `state` string used in the file.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Language => "language",
            Self::Keyboard => "keyboard",
            Self::Speech => "speech",
            Self::Practice(_) => "practice",
            Self::Done => "done",
            Self::Skipped => "skipped",
        }
    }

    /// Parse `(state, practice_step)`; `None` for an unknown state name.
    #[must_use]
    pub fn parse(name: &str, practice_step: Option<u8>) -> Option<Self> {
        match name {
            "not_started" => Some(Self::NotStarted),
            "language" => Some(Self::Language),
            "keyboard" => Some(Self::Keyboard),
            "speech" => Some(Self::Speech),
            "practice" => {
                let step = practice_step.unwrap_or(0);
                (step < PRACTICE_STEPS).then_some(Self::Practice(step))
            }
            "done" => Some(Self::Done),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }

    /// True for the steps the first-run tutorial runs through (including its start state).
    #[must_use]
    pub const fn is_tutorial(self) -> bool {
        matches!(
            self,
            Self::NotStarted | Self::Language | Self::Keyboard | Self::Speech | Self::Practice(_)
        )
    }

    /// True when the tutorial or a later "what's new" finished and persists.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Skipped)
    }

    /// The practice step number, when this state is a practice step.
    #[must_use]
    pub const fn practice_step(self) -> Option<u8> {
        match self {
            Self::Practice(step) => Some(if step < PRACTICE_STEPS {
                step
            } else {
                PRACTICE_STEPS - 1
            }),
            Self::NotStarted
            | Self::Language
            | Self::Keyboard
            | Self::Speech
            | Self::Done
            | Self::Skipped => None,
        }
    }
}

/// One keyboard modifier choice from the Keyboard step.
pub const MODIFIER_NAMES: [&str; 3] = ["Insert", "KP_Insert", "Caps_Lock"];

/// Per-step choices persisted in `onboarding.toml` (ADR-0012 §2.9: "per-step choices live in the
/// same file"). `None` means the step was never completed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OnboardingChoices {
    pub language: Option<String>,
    pub keyboard_preset: Option<gorca_config::Preset>,
    pub keyboard_layout: Option<gorca_config::Layout>,
    pub keyboard_modifiers: Option<Vec<String>>,
    pub speech_backend: Option<gorca_config::Backend>,
    pub speech_rate: Option<u8>,
    pub speech_pitch: Option<u8>,
    pub speech_volume: Option<u8>,
    pub speech_voice: Option<String>,
}

impl OnboardingChoices {
    /// Drop every choice (used by `onboarding reset` and a fresh start).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// True when no choice has been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.language.is_none()
            && self.keyboard_preset.is_none()
            && self.keyboard_layout.is_none()
            && self.keyboard_modifiers.is_none()
            && self.speech_backend.is_none()
            && self.speech_rate.is_none()
            && self.speech_pitch.is_none()
            && self.speech_volume.is_none()
            && self.speech_voice.is_none()
    }
}

/// The stored onboarding state. Optional fields absent in the file stay `None`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Onboarding {
    pub version: u32,
    pub state: OnboardingState,
    /// Last gorca version whose "what's new" was shown or skipped.
    pub last_version: Option<String>,
    /// Per-step choices (language, keyboard, speech).
    pub choices: OnboardingChoices,
    /// Source of an imported settings profile (`"orca"` after an Orca import).
    pub imported_from: Option<String>,
    /// Date of that import (`YYYY-MM-DD`).
    pub imported_at: Option<String>,
}

impl Default for Onboarding {
    fn default() -> Self {
        Self {
            version: ONBOARDING_VERSION,
            state: OnboardingState::NotStarted,
            last_version: None,
            choices: OnboardingChoices::default(),
            imported_from: None,
            imported_at: None,
        }
    }
}

impl Onboarding {
    /// Parse the file text. Missing text (`None`) is the fresh state. Corrupt or unknown values
    /// restart at [`OnboardingState::NotStarted`] and return diagnostics, never an error.
    #[must_use]
    pub fn parse(text: Option<&str>) -> (Self, Vec<String>) {
        let Some(text) = text else {
            return (Self::default(), Vec::new());
        };
        let mut out = Self::default();
        let mut diags = Vec::new();
        let mut practice_step: Option<u8> = None;
        let mut state_name: Option<String> = None;
        for (idx, raw) in text.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                diags.push(format!("line {line_no}: unexpected table header"));
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                diags.push(format!("line {line_no}: expected `key = value`"));
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "version" => match value.parse::<u32>() {
                    Ok(v) if v == ONBOARDING_VERSION => out.version = v,
                    Ok(v) => diags.push(format!(
                        "line {line_no}: unsupported onboarding version {v}"
                    )),
                    Err(_) => diags.push(format!("line {line_no}: invalid version")),
                },
                "state" => match parse_string(value) {
                    Some(s) if OnboardingState::parse(&s, None).is_some() => state_name = Some(s),
                    Some(s) => diags.push(format!("line {line_no}: unknown state `{s}`")),
                    None => diags.push(format!("line {line_no}: state must be a string")),
                },
                "practice_step" => match value.parse::<u8>() {
                    Ok(v) if v < PRACTICE_STEPS => practice_step = Some(v),
                    Ok(v) => {
                        diags.push(format!("line {line_no}: practice_step {v} is out of range"));
                    }
                    Err(_) => diags.push(format!("line {line_no}: invalid practice_step")),
                },
                "last_version" => match parse_string(value) {
                    Some(s) => out.last_version = Some(s),
                    None => diags.push(format!("line {line_no}: last_version must be a string")),
                },
                "imported_from" => match parse_string(value) {
                    Some(s) => out.imported_from = Some(s),
                    None => diags.push(format!("line {line_no}: imported_from must be a string")),
                },
                "imported_at" => match parse_string(value) {
                    Some(s) => out.imported_at = Some(s),
                    None => diags.push(format!("line {line_no}: imported_at must be a string")),
                },
                key if key.starts_with("choice_") => {
                    if let Err(msg) = parse_choice(&mut out.choices, key, value) {
                        diags.push(format!("line {line_no}: {msg}"));
                    }
                }
                // Unknown keys are ignored for forward compatibility.
                _ => {}
            }
        }
        // Resolve the state after reading practice_step regardless of key order.
        let mut saw_state = false;
        if let Some(name) = state_name
            && let Some(state) = OnboardingState::parse(&name, practice_step)
        {
            out.state = state;
            saw_state = true;
        }
        if !diags.is_empty() || !saw_state {
            // Corrupt or unknown file: never block startup and never keep a half state.
            let fresh = Self {
                version: ONBOARDING_VERSION,
                state: OnboardingState::NotStarted,
                last_version: out.last_version.take(),
                choices: OnboardingChoices::default(),
                imported_from: out.imported_from.take(),
                imported_at: out.imported_at.take(),
            };
            return (fresh, diags);
        }
        (out, diags)
    }

    /// Render the canonical file text.
    #[must_use]
    pub fn render(&self) -> String {
        let mut s = String::from("# gorca onboarding state (ADR-0012 §2.9). Managed by gorca.\n");
        let _ = writeln!(s, "version = {}", self.version);
        let _ = writeln!(s, "state = \"{}\"", self.state.name());
        if let OnboardingState::Practice(step) = self.state {
            let _ = writeln!(s, "practice_step = {step}");
        }
        let c = &self.choices;
        if let Some(v) = &c.language {
            let _ = writeln!(s, "choice_language = \"{}\"", escape_string(v));
        }
        if let Some(v) = c.keyboard_preset {
            let _ = writeln!(s, "choice_keyboard_preset = \"{}\"", v.name());
        }
        if let Some(v) = c.keyboard_layout {
            let _ = writeln!(s, "choice_keyboard_layout = \"{}\"", v.name());
        }
        if let Some(v) = &c.keyboard_modifiers {
            let joined = v.join(",");
            let _ = writeln!(
                s,
                "choice_keyboard_modifiers = \"{}\"",
                escape_string(&joined)
            );
        }
        if let Some(v) = c.speech_backend {
            let _ = writeln!(s, "choice_speech_backend = \"{}\"", v.name());
        }
        if let Some(v) = c.speech_rate {
            let _ = writeln!(s, "choice_speech_rate = {v}");
        }
        if let Some(v) = c.speech_pitch {
            let _ = writeln!(s, "choice_speech_pitch = {v}");
        }
        if let Some(v) = c.speech_volume {
            let _ = writeln!(s, "choice_speech_volume = {v}");
        }
        if let Some(v) = &c.speech_voice {
            let _ = writeln!(s, "choice_speech_voice = \"{}\"", escape_string(v));
        }
        if let Some(v) = &self.last_version {
            let _ = writeln!(s, "last_version = \"{}\"", escape_string(v));
        }
        if let Some(v) = &self.imported_from {
            let _ = writeln!(s, "imported_from = \"{}\"", escape_string(v));
        }
        if let Some(v) = &self.imported_at {
            let _ = writeln!(s, "imported_at = \"{}\"", escape_string(v));
        }
        s
    }

    /// Update the import marker in an existing onboarding file, preserving the rest of a valid
    /// file (including keys written by later slices). A corrupt file restarts at NotStarted.
    #[must_use]
    pub fn with_import(existing: Option<&str>, date: &str) -> String {
        let (mut parsed, diags) = Self::parse(existing);
        if !diags.is_empty() || existing.is_none() {
            parsed.imported_from = Some("orca".to_owned());
            parsed.imported_at = Some(date.to_owned());
            return parsed.render();
        }
        let Some(existing) = existing else {
            return parsed.render();
        };
        let mut lines: Vec<String> = Vec::new();
        for raw in existing.lines() {
            let trimmed = raw.trim_start();
            if trimmed.starts_with("version")
                && trimmed
                    .split_once('=')
                    .is_some_and(|(k, _)| k.trim() == "version")
            {
                continue;
            }
            if trimmed.starts_with("imported_from")
                && trimmed
                    .split_once('=')
                    .is_some_and(|(k, _)| k.trim() == "imported_from")
            {
                continue;
            }
            if trimmed.starts_with("imported_at")
                && trimmed
                    .split_once('=')
                    .is_some_and(|(k, _)| k.trim() == "imported_at")
            {
                continue;
            }
            lines.push(raw.to_owned());
        }
        let mut out = String::new();
        let _ = writeln!(out, "version = {ONBOARDING_VERSION}");
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str("imported_from = \"orca\"\n");
        let _ = writeln!(out, "imported_at = \"{}\"", escape_string(date));
        out
    }

    /// True when the persisted `last_version` is older than `current` (or missing).
    #[must_use]
    pub fn needs_whats_new(&self, current: &str) -> bool {
        self.state.is_terminal() && version_older(self.last_version.as_deref(), current)
    }

    /// Start the tutorial from the beginning: `NotStarted → Language`, choices cleared.
    pub fn begin_tutorial(&mut self) {
        self.state = OnboardingState::Language;
        self.choices.clear();
    }

    /// Complete the tutorial; `last_version` records that this version's "what's new" is seen.
    pub fn finish(&mut self, current: &str) {
        self.state = OnboardingState::Done;
        self.last_version = Some(current.to_owned());
    }

    /// Skip the tutorial with one persisted `Skipped` state.
    pub fn skip(&mut self, current: &str) {
        self.state = OnboardingState::Skipped;
        self.last_version = Some(current.to_owned());
    }

    /// Mark the one-time "what's new" chooser as seen.
    pub fn mark_version(&mut self, current: &str) {
        self.last_version = Some(current.to_owned());
    }

    /// Reset to `NotStarted`, clearing choices but keeping the import marker and last version.
    pub fn reset(&mut self) {
        self.state = OnboardingState::NotStarted;
        self.choices.clear();
    }
}

/// True when `last` is absent or an older semantic version than `current`.
#[must_use]
pub fn version_older(last: Option<&str>, current: &str) -> bool {
    let Some(last) = last else {
        return true;
    };
    match (version_tuple(last), version_tuple(current)) {
        (Some(l), Some(c)) => l < c,
        // A malformed persisted version must not suppress the what's-new prompt.
        _ => true,
    }
}

fn version_tuple(text: &str) -> Option<[u64; 3]> {
    let core = text.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse::<u64>().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.parse::<u64>().ok())?;
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

fn parse_choice(choices: &mut OnboardingChoices, key: &str, value: &str) -> Result<(), String> {
    match key {
        "choice_language" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            if s != "en" && s != "ru" {
                return Err(format!("unknown {key} `{s}`"));
            }
            choices.language = Some(s);
        }
        "choice_keyboard_preset" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            choices.keyboard_preset = Some(
                gorca_config::Preset::parse(&s).ok_or_else(|| format!("unknown {key} `{s}`"))?,
            );
        }
        "choice_keyboard_layout" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            choices.keyboard_layout = Some(
                gorca_config::Layout::parse(&s).ok_or_else(|| format!("unknown {key} `{s}`"))?,
            );
        }
        "choice_keyboard_modifiers" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            let mut list = Vec::new();
            for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                if !MODIFIER_NAMES.contains(&part) {
                    return Err(format!("unknown modifier `{part}` in {key}"));
                }
                if !list.iter().any(|m: &String| m == part) {
                    list.push(part.to_owned());
                }
            }
            if list.is_empty() {
                return Err(format!("{key} must name at least one modifier"));
            }
            choices.keyboard_modifiers = Some(list);
        }
        "choice_speech_backend" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            choices.speech_backend = Some(
                gorca_config::Backend::parse(&s).ok_or_else(|| format!("unknown {key} `{s}`"))?,
            );
        }
        "choice_speech_rate" | "choice_speech_pitch" | "choice_speech_volume" => {
            let n = value
                .parse::<u8>()
                .map_err(|_| format!("{key} must be a number"))?;
            if n > 100 {
                return Err(format!("{key} {n} is out of range"));
            }
            match key {
                "choice_speech_rate" => choices.speech_rate = Some(n),
                "choice_speech_pitch" => choices.speech_pitch = Some(n),
                _ => choices.speech_volume = Some(n),
            }
        }
        "choice_speech_voice" => {
            let s = parse_string(value).ok_or_else(|| format!("{key} must be a string"))?;
            choices.speech_voice = Some(s);
        }
        _ => {}
    }
    Ok(())
}

fn parse_string(value: &str) -> Option<String> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            _ => return None,
        }
    }
    Some(out)
}

fn escape_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// A side effect of the onboarding flow. The Reader turns these into speech, choosers and
/// requests to the daemon (which owns file I/O and the settings writer).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OnboardingRequest {
    /// Persist the state and choices atomically; patch the selected settings keys into
    /// `gorca.toml` when any have been chosen.
    Save(Box<OnboardingUpdate>),
    /// Run the Read-only Orca import apply path and answer with [`OnboardingNotice::ImportDone`].
    ImportOrca,
}

/// What a [`OnboardingRequest::Save`] carries: the whole persisted state minus the import
/// markers, which the daemon preserves from the existing file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OnboardingUpdate {
    pub state: OnboardingState,
    pub choices: OnboardingChoices,
    pub last_version: Option<String>,
}

impl From<&Onboarding> for OnboardingUpdate {
    fn from(o: &Onboarding) -> Self {
        Self {
            state: o.state,
            choices: o.choices.clone(),
            last_version: o.last_version.clone(),
        }
    }
}

/// What the daemon tells the Reader about an onboarding request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OnboardingNotice {
    /// Persisting the state or patching the settings failed (the user gets one short notice).
    SaveFailed,
    /// The read-only Orca import finished: `summary` on success is the localized import summary,
    /// `error` on failure is the localized one-line reason (empty: generic failure).
    ImportDone {
        summary: Option<std::sync::Arc<str>>,
        error: Option<std::sync::Arc<str>>,
    },
}

/// How the daemon starts onboarding for a Reader (decided at daemon startup from the trigger
/// matrix and the persisted file).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum OnboardingBoot {
    /// Nothing to start (disabled, safe mode, terminal state with the current last version).
    #[default]
    None,
    /// Start or resume the tutorial at `state` (Notification order: NotStarted is advanced to
    /// Language by the Reader and persisted).
    Tutorial {
        onboarding: Onboarding,
        resumed: bool,
        /// The persisted file was corrupt and was reset to NotStarted with a diagnostic.
        corrupt: bool,
    },
    /// Existing profile at an older version: show the one-time "what's new" chooser.
    WhatsNew {
        onboarding: Onboarding,
        version: String,
    },
}

/// The five essential practice actions (ADR-0012 §2.9). Kept here so the practice step logic
/// and tests are pure.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PracticeAction {
    ReadFocus,
    ReviewCursor,
    ElementsList,
    WhereAmI,
    HelpCommands,
}

impl PracticeAction {
    /// The action for practice step `step` (0..4).
    #[must_use]
    pub const fn for_step(step: u8) -> Self {
        match step {
            0 => Self::ReadFocus,
            1 => Self::ReviewCursor,
            2 => Self::ElementsList,
            3 => Self::WhereAmI,
            _ => Self::HelpCommands,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_state_and_roundtrip() {
        let (o, diags) = Onboarding::parse(None);
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::NotStarted);
        assert_eq!(o.version, ONBOARDING_VERSION);
        let text = o.render();
        let (again, diags) = Onboarding::parse(Some(&text));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(again, o);
    }

    #[test]
    fn all_states_roundtrip() {
        for state in [
            OnboardingState::NotStarted,
            OnboardingState::Language,
            OnboardingState::Keyboard,
            OnboardingState::Speech,
            OnboardingState::Practice(0),
            OnboardingState::Practice(4),
            OnboardingState::Done,
            OnboardingState::Skipped,
        ] {
            let o = Onboarding {
                state,
                last_version: Some("0.9.0".to_owned()),
                ..Onboarding::default()
            };
            let (back, diags) = Onboarding::parse(Some(&o.render()));
            assert!(diags.is_empty(), "{state:?}: {diags:?}");
            assert_eq!(back, o);
        }
    }

    #[test]
    fn choices_roundtrip_and_validate() {
        let o = Onboarding {
            state: OnboardingState::Speech,
            choices: OnboardingChoices {
                language: Some("ru".to_owned()),
                keyboard_preset: Some(gorca_config::Preset::Orca),
                keyboard_layout: Some(gorca_config::Layout::Laptop),
                keyboard_modifiers: Some(vec!["Insert".to_owned(), "KP_Insert".to_owned()]),
                speech_backend: Some(gorca_config::Backend::Voicego),
                speech_rate: Some(40),
                speech_pitch: Some(60),
                speech_volume: Some(90),
                speech_voice: Some("ru+english".to_owned()),
            },
            ..Onboarding::default()
        };
        let text = o.render();
        let (back, diags) = Onboarding::parse(Some(&text));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(back, o);
        for bad in [
            "version = 1\nstate = \"speech\"\nchoice_language = \"de\"\n",
            "version = 1\nstate = \"speech\"\nchoice_speech_rate = 101\n",
            "version = 1\nstate = \"speech\"\nchoice_keyboard_modifiers = \"Insert,Alt\"\n",
        ] {
            let (o, diags) = Onboarding::parse(Some(bad));
            assert!(!diags.is_empty(), "{bad}");
            assert_eq!(o.state, OnboardingState::NotStarted);
        }
    }

    #[test]
    fn corrupt_or_unknown_restarts_with_diagnostic() {
        for text in [
            "not toml",
            "version = 1\nstate = \"nonsense\"\n",
            "version = 1\nstate = 3\n",
            "version = 99\nstate = \"done\"\n",
            "[table]\nx = 1\n",
            "version = 1\nstate = \"practice\"\npractice_step = 5\n",
        ] {
            let (o, diags) = Onboarding::parse(Some(text));
            assert!(!diags.is_empty(), "{text:?}");
            assert_eq!(o.state, OnboardingState::NotStarted);
        }
    }

    #[test]
    fn import_marker_is_recorded_and_preserves_other_lines() {
        let before = "# my comment\nversion = 1\nstate = \"speech\"\nchoice_language = \"ru\"\n";
        let after = Onboarding::with_import(Some(before), "2026-12-24");
        assert!(after.contains("choice_language = \"ru\""));
        assert!(after.contains("imported_from = \"orca\""));
        assert!(after.contains("imported_at = \"2026-12-24\""));
        assert_eq!(after.matches("imported_from").count(), 1);
        let (o, diags) = Onboarding::parse(Some(&after));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(o.state, OnboardingState::Speech);
        assert_eq!(o.choices.language.as_deref(), Some("ru"));
        assert_eq!(o.imported_from.as_deref(), Some("orca"));
        assert_eq!(o.imported_at.as_deref(), Some("2026-12-24"));
    }

    #[test]
    fn import_into_missing_or_corrupt_file_starts_clean() {
        let after = Onboarding::with_import(None, "2026-12-24");
        let (o, diags) = Onboarding::parse(Some(&after));
        assert!(diags.is_empty());
        assert_eq!(o.state, OnboardingState::NotStarted);
        assert_eq!(o.imported_from.as_deref(), Some("orca"));
    }

    #[test]
    fn transitions_persist_progress_and_version() {
        let mut o = Onboarding {
            last_version: Some("0.8.0".to_owned()),
            ..Onboarding::default()
        };
        o.begin_tutorial();
        assert_eq!(o.state, OnboardingState::Language);
        assert!(o.choices.is_empty());
        o.state = OnboardingState::Keyboard;
        o.state = OnboardingState::Speech;
        o.state = OnboardingState::Practice(0);
        assert_eq!(o.state.practice_step(), Some(0));
        assert_eq!(PracticeAction::for_step(0), PracticeAction::ReadFocus);
        assert_eq!(PracticeAction::for_step(4), PracticeAction::HelpCommands);
        o.skip("0.9.0");
        assert_eq!(o.state, OnboardingState::Skipped);
        assert_eq!(o.last_version.as_deref(), Some("0.9.0"));
        assert!(!o.needs_whats_new("0.9.0"));
        let text = o.render();
        let (back, diags) = Onboarding::parse(Some(&text));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(back.state, OnboardingState::Skipped);
        assert_eq!(back.last_version.as_deref(), Some("0.9.0"));
    }

    #[test]
    fn whats_new_trigger_matrix() {
        let mut o = Onboarding {
            state: OnboardingState::Done,
            last_version: None,
            ..Onboarding::default()
        };
        assert!(o.needs_whats_new("0.9.0"));
        o.last_version = Some("0.8.1".to_owned());
        assert!(o.needs_whats_new("0.9.0"));
        assert!(o.needs_whats_new("0.8.2"));
        assert!(!o.needs_whats_new("0.8.1"));
        assert!(!o.needs_whats_new("0.8.0"));
        o.mark_version("0.9.0");
        assert!(!o.needs_whats_new("0.9.0"));
        let skipped = Onboarding {
            state: OnboardingState::Skipped,
            last_version: Some("0.8.1".to_owned()),
            ..Onboarding::default()
        };
        assert!(skipped.needs_whats_new("0.9.0"));
        let running = Onboarding {
            state: OnboardingState::Speech,
            ..Onboarding::default()
        };
        assert!(!running.needs_whats_new("0.9.0"));
        assert!(!version_older(Some("0.9.0"), "0.8.1"));
        assert!(version_older(Some("0.8.9"), "0.9.0"));
        assert!(version_older(Some("bogus"), "0.9.0"));
        assert!(!version_older(Some("0.9.0-rc1"), "0.9.0"));
    }

    #[test]
    fn finish_and_reset_keep_import_marker() {
        let mut o = Onboarding {
            imported_from: Some("orca".to_owned()),
            imported_at: Some("2026-12-24".to_owned()),
            ..Onboarding::default()
        };
        o.begin_tutorial();
        o.state = OnboardingState::Practice(4);
        o.finish("0.9.0");
        assert_eq!(o.state, OnboardingState::Done);
        assert_eq!(o.last_version.as_deref(), Some("0.9.0"));
        assert_eq!(o.imported_from.as_deref(), Some("orca"));
        o.reset();
        assert_eq!(o.state, OnboardingState::NotStarted);
        assert!(o.choices.is_empty());
        assert_eq!(o.last_version.as_deref(), Some("0.9.0"));
        assert_eq!(o.imported_at.as_deref(), Some("2026-12-24"));
    }

    #[test]
    fn practice_step_parsing_is_exhaustive() {
        for step in 0..PRACTICE_STEPS {
            let o = Onboarding {
                state: OnboardingState::Practice(step),
                ..Onboarding::default()
            };
            let (back, diags) = Onboarding::parse(Some(&o.render()));
            assert!(diags.is_empty());
            assert_eq!(back.state, OnboardingState::Practice(step));
            assert_eq!(back.state.practice_step(), Some(step));
        }
        assert!(OnboardingState::parse("practice", Some(5)).is_none());
        assert_eq!(OnboardingState::Practice(9).practice_step(), Some(4));
    }
}

pub mod flow;
