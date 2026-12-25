// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings schema (v6): typed values, defaults, ranges, and the runtime overlay.
//!
//! One row of [`SETTINGS`] per key drives unknown-key detection, "did you mean" and the
//! `gorca config defaults` output; the typed [`Settings`] struct is what the rest of gorca reads.

use std::fmt::Write as _;

/// Current schema version (ADR-0005 7.3, ADR-0009 section 9).
pub const SCHEMA: u32 = 14;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Preset {
    #[default]
    Nvda,
    Orca,
}

impl Preset {
    pub const NAMES: &'static str = "\"nvda\" or \"orca\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "nvda" => Some(Preset::Nvda),
            "orca" => Some(Preset::Orca),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Nvda => "nvda",
            Preset::Orca => "orca",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Layout {
    #[default]
    Desktop,
    Laptop,
}

impl Layout {
    pub const NAMES: &'static str = "\"desktop\" or \"laptop\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "desktop" => Some(Layout::Desktop),
            "laptop" => Some(Layout::Laptop),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Layout::Desktop => "desktop",
            Layout::Laptop => "laptop",
        }
    }
}

/// K-3 policy: which key presses cancel speech.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum InterruptPolicy {
    #[default]
    NonModifier,
    Never,
}

impl InterruptPolicy {
    pub const NAMES: &'static str = "\"non-modifier\" or \"never\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "non-modifier" => Some(InterruptPolicy::NonModifier),
            "never" => Some(InterruptPolicy::Never),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            InterruptPolicy::NonModifier => "non-modifier",
            InterruptPolicy::Never => "never",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Verbosity {
    Brief,
    #[default]
    Normal,
    Verbose,
}

impl Verbosity {
    pub const NAMES: &'static str = "\"brief\", \"normal\" or \"verbose\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "brief" => Some(Verbosity::Brief),
            "normal" => Some(Verbosity::Normal),
            "verbose" => Some(Verbosity::Verbose),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Verbosity::Brief => "brief",
            Verbosity::Normal => "normal",
            Verbosity::Verbose => "verbose",
        }
    }

    /// The next level in the cycle brief, normal, verbose.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Verbosity::Brief => Verbosity::Normal,
            Verbosity::Normal => Verbosity::Verbose,
            Verbosity::Verbose => Verbosity::Brief,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Confirmations {
    #[default]
    Full,
    Brief,
}

impl Confirmations {
    pub const NAMES: &'static str = "\"full\" or \"brief\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Confirmations::Full),
            "brief" => Some(Confirmations::Brief),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Confirmations::Full => "full",
            Confirmations::Brief => "brief",
        }
    }
}

/// What a movement key that cannot move the caret does (the start or end of a line or field).
/// Independent options like `speech.caps`: `["cue", "say"]`, or the strings `off`, `cue`, `say`,
/// `cue+say` and the older `repeat`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
// Three independent switches that are separate entries of one list in the file.
#[allow(clippy::struct_excessive_bools)]
pub struct BoundaryMode {
    /// A boundary cue (a short sound once the cue sink exists; silent until then).
    pub cue: bool,
    /// A short word for the edge: "start", "end", "top", "bottom".
    pub say: bool,
    /// Read the unit under the caret again (the behaviour before the cue existed).
    pub repeat: bool,
}

impl Default for BoundaryMode {
    fn default() -> Self {
        BoundaryMode::CUE
    }
}

impl BoundaryMode {
    pub const NAMES: &'static str = "\"off\", \"cue\", \"say\", \"cue+say\" or \"repeat\"";
    pub const OFF: BoundaryMode = BoundaryMode {
        cue: false,
        say: false,
        repeat: false,
    };
    pub const CUE: BoundaryMode = BoundaryMode {
        cue: true,
        ..BoundaryMode::OFF
    };
    pub const SAY: BoundaryMode = BoundaryMode {
        say: true,
        ..BoundaryMode::OFF
    };
    pub const REPEAT: BoundaryMode = BoundaryMode {
        repeat: true,
        ..BoundaryMode::OFF
    };

    /// Add the option named `s` (`cue+say` adds both; `off`, `none` and `silent` add nothing).
    /// `false` for an unknown name.
    pub fn add(&mut self, s: &str) -> bool {
        for part in s.split('+') {
            match part.trim() {
                "cue" => self.cue = true,
                "say" => self.say = true,
                "repeat" => self.repeat = true,
                "off" | "none" | "silent" => {}
                _ => return false,
            }
        }
        true
    }

    /// The option names, in the order of the file.
    pub fn names(self) -> Vec<&'static str> {
        let mut v = Vec::with_capacity(3);
        if self.cue {
            v.push("cue");
        }
        if self.say {
            v.push("say");
        }
        if self.repeat {
            v.push("repeat");
        }
        v
    }

    /// The setting as one string (`off`, `cue`, `cue+say`, ...).
    pub fn name(self) -> String {
        let n = self.names();
        if n.is_empty() {
            "off".to_owned()
        } else {
            n.join("+")
        }
    }
}

/// How coarse a word is for word movement and word reading (`[editing] word`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum WordLevel {
    /// The application decides (a terminal reads medium words, everything else fine ones).
    #[default]
    Auto,
    /// Letters and digits are a word, every punctuation mark is a word of its own.
    Fine,
    /// Option tokens (`--color=auto`), identifiers and file names stay whole; blanks, slashes and
    /// other punctuation separate.
    Medium,
    /// Everything between blanks is a word.
    Coarse,
}

impl WordLevel {
    pub const NAMES: &'static str = "\"auto\", \"fine\", \"medium\" or \"coarse\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(WordLevel::Auto),
            "fine" => Some(WordLevel::Fine),
            "medium" => Some(WordLevel::Medium),
            "coarse" => Some(WordLevel::Coarse),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            WordLevel::Auto => "auto",
            WordLevel::Fine => "fine",
            WordLevel::Medium => "medium",
            WordLevel::Coarse => "coarse",
        }
    }
}

/// Which accessibility source owns an identified application when both connectors report it
/// (`[sources] prefer`, ADR-0014 section 8.1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum SourcePreference {
    #[default]
    Atspi,
    AccessKit,
}

impl SourcePreference {
    pub const NAMES: &'static str = "\"atspi\" or \"accesskit\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "atspi" => Some(SourcePreference::Atspi),
            "accesskit" => Some(SourcePreference::AccessKit),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SourcePreference::Atspi => "atspi",
            SourcePreference::AccessKit => "accesskit",
        }
    }
}

/// The longest AF_UNIX socket path accepted by the kernel (including a trailing NUL).
pub const MAX_SOCKET_PATH_BYTES: usize = 107;

/// Validate a `sources.accesskit_socket` value: empty (the default path) or an absolute path of
/// at most 107 bytes with no NUL and a parent (the parent must be creatable). Returns a reason
/// suitable for a diagnostic.
pub fn socket_path_problem(s: &str) -> Option<&'static str> {
    if s.is_empty() {
        return None;
    }
    if s.len() > MAX_SOCKET_PATH_BYTES {
        return Some("path is longer than 107 bytes");
    }
    if s.contains('\0') {
        return Some("path contains a NUL byte");
    }
    let path = std::path::Path::new(s);
    if !path.is_absolute() {
        return Some("path must be absolute");
    }
    if path.file_name().is_none() {
        return Some("path has no file name");
    }
    match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Some("path has no parent directory"),
        None => Some("path has no parent directory"),
        Some(_) => None,
    }
}

/// The mode a document starts in (`[browse] mode_default`, ADR-0016 section 2.6).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ModeDefault {
    #[default]
    Browse,
    Focus,
}

impl ModeDefault {
    pub const NAMES: &'static str = "\"browse\" or \"focus\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "browse" => Some(ModeDefault::Browse),
            "focus" => Some(ModeDefault::Focus),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ModeDefault::Browse => "browse",
            ModeDefault::Focus => "focus",
        }
    }
}

/// How web selection works (`browse.selection_model`, ADR-0021 / ADR-0034 §2.6).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum SelectionModel {
    /// Selection inside gorca; the page's native selection is never written.
    #[default]
    Virtual,
    /// The page's own selection, mirrored where possible.
    Native,
}

impl SelectionModel {
    pub const NAMES: &'static str = "\"virtual\" or \"native\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "virtual" => Some(SelectionModel::Virtual),
            "native" => Some(SelectionModel::Native),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SelectionModel::Virtual => "virtual",
            SelectionModel::Native => "native",
        }
    }
}

/// How a change of the active add-on pass-key set is announced (`[report] addon_keys`,
/// ADR-0032 section 3). Silencing never changes which keys pass.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum AddonKeysReport {
    /// The `addon-keys-on` / `addon-keys-off` earcons.
    #[default]
    Cue,
    /// "page keys" / "reader keys".
    Word,
    /// Silent.
    Off,
}

impl AddonKeysReport {
    pub const NAMES: &'static str = "\"cue\", \"word\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cue" => Some(Self::Cue),
            "word" => Some(Self::Word),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Cue => "cue",
            Self::Word => "word",
            Self::Off => "off",
        }
    }
}

/// How entering a pinned site or application is announced (`[report] input_profile`,
/// ADR-0032 UP-8). Silencing never changes the pin itself.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum InputProfileReport {
    /// The `input-pinned` earcon.
    #[default]
    Cue,
    /// "pinned".
    Word,
    /// Silent.
    Off,
}

impl InputProfileReport {
    pub const NAMES: &'static str = "\"cue\", \"word\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cue" => Some(Self::Cue),
            "word" => Some(Self::Word),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Cue => "cue",
            Self::Word => "word",
            Self::Off => "off",
        }
    }
}

/// How much punctuation is spoken (ADR-0007 VB-1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Punct {
    None,
    #[default]
    Some,
    Most,
    All,
}

impl Punct {
    pub const NAMES: &'static str = "\"none\", \"some\", \"most\" or \"all\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Punct::None),
            "some" => Some(Punct::Some),
            "most" => Some(Punct::Most),
            "all" => Some(Punct::All),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Punct::None => "none",
            Punct::Some => "some",
            Punct::Most => "most",
            Punct::All => "all",
        }
    }

    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Punct::None => Punct::Some,
            Punct::Some => Punct::Most,
            Punct::Most => Punct::All,
            Punct::All => Punct::None,
        }
    }
}

/// How a cue-and-word event is announced (`[sounds] mode`, `error`, `lock_keys`, ADR-0017).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum SoundMode {
    /// Only the words are spoken (the behaviour before the cue sink existed).
    #[default]
    Speech,
    /// The cue plays and the words are spoken.
    Both,
    /// Only the cue plays.
    Cue,
    /// Neither the cue nor the words.
    Off,
}

impl SoundMode {
    pub const NAMES: &'static str = "\"speech\", \"both\", \"cue\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "speech" => Some(SoundMode::Speech),
            "both" => Some(SoundMode::Both),
            "cue" => Some(SoundMode::Cue),
            "off" => Some(SoundMode::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SoundMode::Speech => "speech",
            SoundMode::Both => "both",
            SoundMode::Cue => "cue",
            SoundMode::Off => "off",
        }
    }
}

/// How indentation on line navigation is reported (`[report] indentation`, ADR-0017).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum IndentationReport {
    #[default]
    Off,
    Speech,
    Tones,
    Both,
}

impl IndentationReport {
    pub const NAMES: &'static str = "\"off\", \"speech\", \"tones\" or \"both\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(IndentationReport::Off),
            "speech" => Some(IndentationReport::Speech),
            "tones" => Some(IndentationReport::Tones),
            "both" => Some(IndentationReport::Both),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IndentationReport::Off => "off",
            IndentationReport::Speech => "speech",
            IndentationReport::Tones => "tones",
            IndentationReport::Both => "both",
        }
    }

    /// The next value of `report.indentation_cycle`: off, speech, tones, both, off.
    #[must_use]
    pub fn cycled(self) -> Self {
        match self {
            IndentationReport::Off => IndentationReport::Speech,
            IndentationReport::Speech => IndentationReport::Tones,
            IndentationReport::Tones => IndentationReport::Both,
            IndentationReport::Both => IndentationReport::Off,
        }
    }
}

/// How progress of a progress bar is reported (`[report] progress`, ADR-0017).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ProgressReport {
    #[default]
    Off,
    Speech,
    Tone,
    Both,
}

impl ProgressReport {
    pub const NAMES: &'static str = "\"off\", \"speech\", \"tone\" or \"both\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(ProgressReport::Off),
            "speech" => Some(ProgressReport::Speech),
            "tone" => Some(ProgressReport::Tone),
            "both" => Some(ProgressReport::Both),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ProgressReport::Off => "off",
            ProgressReport::Speech => "speech",
            ProgressReport::Tone => "tone",
            ProgressReport::Both => "both",
        }
    }

    /// The next value of `report.progress_cycle`: off, speech, tone, both, off.
    #[must_use]
    pub fn cycled(self) -> Self {
        match self {
            ProgressReport::Off => ProgressReport::Speech,
            ProgressReport::Speech => ProgressReport::Tone,
            ProgressReport::Tone => ProgressReport::Both,
            ProgressReport::Both => ProgressReport::Off,
        }
    }
}

/// Which speech server gorca talks to (`[speech] backend`; the `--speech` flag overrides it).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Backend {
    /// voicego first, speech-dispatcher when voicego is unreachable.
    #[default]
    Auto,
    Voicego,
    Ssip,
}

impl Backend {
    pub const NAMES: &'static str = "\"auto\", \"voicego\" or \"ssip\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Backend::Auto),
            "voicego" => Some(Backend::Voicego),
            "ssip" => Some(Backend::Ssip),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Backend::Auto => "auto",
            Backend::Voicego => "voicego",
            Backend::Ssip => "ssip",
        }
    }
}

/// The speech language: the configured one, else the language of the first set of `LC_ALL`,
/// `LC_MESSAGES`, `LANG` (`ru_RU.UTF-8` gives `ru`), else `en`. `C` and `POSIX` name no
/// language and are skipped. `get` looks up an environment variable.
pub fn resolve_language(configured: &str, get: impl Fn(&str) -> Option<String>) -> String {
    let configured = configured.trim();
    if !configured.is_empty() {
        return configured.to_owned();
    }
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Some(v) = get(var) else { continue };
        let base = v.trim().split(['.', '@']).next().unwrap_or("");
        let lang = base.split('_').next().unwrap_or("").to_ascii_lowercase();
        if !lang.is_empty() && lang != "c" && lang != "posix" {
            return lang;
        }
    }
    "en".to_owned()
}

/// How a capital letter spoken alone is announced (ADR-0007 VB-1): any combination of a pitch
/// change, a short sound and the word "cap" before the letter. Like NVDA's three capital
/// options, the three are independent.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
// Three independent switches that are separate entries of one list in the file.
#[allow(clippy::struct_excessive_bools)]
pub struct Caps {
    /// The letter is spoken with a changed pitch (`speech.caps_pitch_change`).
    pub pitch: bool,
    /// A sound icon plays before the letter (needs a speech server that can play it).
    pub sound: bool,
    /// The word "cap" ("заглавная") is spoken before the letter.
    pub word: bool,
}

impl Default for Caps {
    fn default() -> Self {
        Caps::PITCH
    }
}

impl Caps {
    pub const NAMES: &'static str = "\"pitch\", \"sound\" or \"word\"";
    pub const PITCH: Caps = Caps {
        pitch: true,
        sound: false,
        word: false,
    };
    pub const OFF: Caps = Caps {
        pitch: false,
        sound: false,
        word: false,
    };

    /// Add the option named `s`; the old single values `say` (= word) and `off` (nothing) still
    /// read. `false` for an unknown name.
    pub fn add(&mut self, s: &str) -> bool {
        match s {
            "pitch" => self.pitch = true,
            "sound" => self.sound = true,
            "word" | "say" => self.word = true,
            "off" => {}
            _ => return false,
        }
        true
    }

    /// Any option on.
    pub fn any(self) -> bool {
        self.pitch || self.sound || self.word
    }

    /// The option names, in the order of the file.
    pub fn names(self) -> Vec<&'static str> {
        let mut v = Vec::with_capacity(3);
        if self.pitch {
            v.push("pitch");
        }
        if self.sound {
            v.push("sound");
        }
        if self.word {
            v.push("word");
        }
        v
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
// Two independent boolean switches that are separate settings in the file; a state enum
// would not be clearer.
#[allow(clippy::struct_excessive_bools)]
pub struct KeyboardSettings {
    pub preset: Preset,
    pub layout: Layout,
    /// Key names of the gorca modifier: `Insert`, `KP_Insert`, `Caps_Lock`.
    pub modifiers: Vec<String>,
    pub caps_lock_layout_guard: bool,
    pub multi_press_ms: u32,
    pub double_tap_guard_ms: u32,
    pub interrupt: InterruptPolicy,
    pub stop_speech_on_control: bool,
    pub pause_speech_on_shift: bool,
    /// KC-4: start from an empty keymap instead of the preset.
    pub replace_preset: bool,
}

impl Default for KeyboardSettings {
    fn default() -> Self {
        Self {
            preset: Preset::Nvda,
            layout: Layout::Desktop,
            modifiers: ["Insert", "KP_Insert", "Caps_Lock"]
                .map(str::to_owned)
                .to_vec(),
            caps_lock_layout_guard: true,
            multi_press_ms: 500,
            double_tap_guard_ms: 15,
            interrupt: InterruptPolicy::NonModifier,
            stop_speech_on_control: true,
            pause_speech_on_shift: true,
            replace_preset: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeechSettings {
    pub rate: u8,
    pub pitch: u8,
    pub volume: u8,
    pub rate_step: u8,
    pub voice: String,
    /// BCP-47 or ISO 639 code. Empty: derived from the user's locale at run time.
    pub language: String,
    /// Speech-dispatcher output module. Empty: the server default.
    pub output_module: String,
    pub backend: Backend,
    pub punctuation: Punct,
    pub caps: Caps,
    /// How far a capital's pitch moves from the voice's, in steps of the 0 to 100 pitch
    /// setting (NVDA `capPitchChange`); used with "pitch" in `caps`.
    pub caps_pitch_change: u8,
    /// Switch speech language and voice with the content language and script of each segment
    /// (M12), only for languages that have an entry in `speech.voices`. Off: one configured
    /// language and voice for everything.
    pub auto_switch: bool,
    /// Per-language synthesis voices for automatic switching, as `(language, voice)` pairs from
    /// `speech.voices` entries `"lang=voice"`; requires `auto_switch`; languages without one
    /// keep the configured language and voice.
    pub voices: Vec<(String, String)>,
    /// Layered pronunciation dictionaries on (ADR-0017 DL-1); false bypasses D1-D5.
    pub dictionaries: bool,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self {
            rate: 50,
            pitch: 50,
            volume: 100,
            rate_step: 5,
            voice: String::new(),
            language: String::new(),
            output_module: String::new(),
            backend: Backend::Auto,
            punctuation: Punct::Some,
            caps: Caps::PITCH,
            caps_pitch_change: 30,
            auto_switch: false,
            voices: Vec::new(),
            dictionaries: true,
        }
    }
}

/// Audio cues (`[sounds]`, ADR-0017 section 2.9).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SoundSettings {
    /// Master switch for audio cues (Base; `--no-cues` still forces them off).
    pub enabled: bool,
    /// Mode and browse/focus switch announcements.
    pub mode: SoundMode,
    /// Error notices.
    pub error: SoundMode,
    /// Caps Lock, Num Lock and Scroll Lock changes.
    pub lock_keys: SoundMode,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: SoundMode::Speech,
            error: SoundMode::Speech,
            lock_keys: SoundMode::Speech,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
// Four independent switches that are separate settings in the file.
#[allow(clippy::struct_excessive_bools)]
pub struct EchoSettings {
    pub typed_characters: bool,
    pub typed_words: bool,
    pub command_keys: bool,
    /// Text inserted without a key press (paste, input method, script) is spoken (ADR-0007 TE-3).
    pub inserted_text: bool,
}

impl Default for EchoSettings {
    fn default() -> Self {
        Self {
            typed_characters: true,
            typed_words: false,
            command_keys: false,
            inserted_text: true,
        }
    }
}

/// Editing feedback beyond the typed character (ADR-0007, the editing polish batch).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditingSettings {
    /// "copied", "cut", "pasted", "undo" and "redo" after Ctrl+C, X, V, Z and Y in an editable
    /// field, each only when the resulting event shows that it happened.
    pub announce_clipboard: bool,
    /// What a movement key does at the start or end of a line or field.
    pub boundary: BoundaryMode,
    /// How coarse a word is.
    pub word: WordLevel,
}

impl Default for EditingSettings {
    fn default() -> Self {
        Self {
            announce_clipboard: true,
            boundary: BoundaryMode::CUE,
            word: WordLevel::Auto,
        }
    }
}

/// What an item click (`mouse.left_click_item`, `mouse.right_click_item`) tries first (`[mouse] item_click`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ItemClick {
    /// The application's own click or context-menu action, then the pointer if it has none (Orca's order).
    #[default]
    ActionFirst,
    /// Always the pointer (apps whose actions misbehave).
    Pointer,
}

impl ItemClick {
    pub const NAMES: &'static str = "\"action_first\" or \"pointer\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "action_first" => Some(ItemClick::ActionFirst),
            "pointer" => Some(ItemClick::Pointer),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ItemClick::ActionFirst => "action_first",
            ItemClick::Pointer => "pointer",
        }
    }
}

/// What an item click does when something covers the target (`[mouse] if_covered`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum IfCoveredPolicy {
    /// Say what covers it and click nothing.
    #[default]
    Refuse,
    /// Click whatever is at that point.
    Click,
}

impl IfCoveredPolicy {
    pub const NAMES: &'static str = "\"refuse\" or \"click\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "refuse" => Some(IfCoveredPolicy::Refuse),
            "click" => Some(IfCoveredPolicy::Click),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IfCoveredPolicy::Refuse => "refuse",
            IfCoveredPolicy::Click => "click",
        }
    }
}

/// Mouse emulation (ADR-0025 2.8).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MouseSettings {
    /// Master switch: false closes the pointer gate, so the keypad keys type.
    pub enabled: bool,
    pub item_click: ItemClick,
    pub if_covered: IfCoveredPolicy,
    /// Say "Mouse moved" after routing the pointer to the review position.
    pub announce_move: bool,
}

impl Default for MouseSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            item_click: ItemClick::ActionFirst,
            if_covered: IfCoveredPolicy::Refuse,
            announce_move: true,
        }
    }
}

/// Caret and text presentation (ADR-0007 section 12).
#[derive(Clone, Debug, Eq, PartialEq)]
// One switch and two durations; a state enum would not be clearer.
#[allow(clippy::struct_excessive_bools)]
pub struct TextSettings {
    /// Say-all leaves the caret where it stopped (a `SetCaret` when it ends).
    pub say_all_moves_caret: bool,
    /// A movement key with no caret event after this long did not move the caret (CR-3).
    pub caret_edge_ms: u32,
    /// A caret event up to this long after its key still belongs to it (CR-3b).
    pub caret_late_ms: u32,
    /// Columns one tab occupies in indentation measurement (1 to 32).
    pub tab_width: u8,
}

impl Default for TextSettings {
    fn default() -> Self {
        Self {
            say_all_moves_caret: true,
            caret_edge_ms: 100,
            caret_late_ms: 400,
            tab_width: 8,
        }
    }
}

/// Browse mode (docs/design/browse-mode.md, Q-W2).
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // one switch per documented setting
pub struct BrowseSettings {
    /// Read a page from its top as soon as it has loaded (NVDA `autoSayAllOnPageLoad`, on by
    /// default).
    pub say_all_on_load: bool,
    /// Say the description of a control (`aria-describedby`, a tooltip title) after a short
    /// pause, as its own sentence, instead of straight after the other words (M8b).
    pub description_pause: bool,
    /// Say a control name that was inferred from the page layout (no author label) with a
    /// hedge, "probably First name" (ADR-0024 FS-12); off says it plainly, as Orca does.
    pub hedge_inferred: bool,
    /// `false`: no virtual buffer for the application; the reader follows its focus (ADR-0016
    /// section 2.6, the product row for editors built from text widgets).
    pub enabled: bool,
    /// The mode a document starts in.
    pub mode_default: ModeDefault,
    /// Honour the input policy add-ons declare (item focus and pass-through keys, ADR-0032
    /// IF-5). Off ignores every add-on input policy; gorca's own keys never change.
    pub addon_input: bool,
    /// Virtual selection inside gorca or the page's native selection (ADR-0021, ADR-0034 §2.6).
    pub selection_model: SelectionModel,
}

impl Default for BrowseSettings {
    fn default() -> Self {
        Self {
            say_all_on_load: true,
            description_pause: true,
            hedge_inferred: false,
            enabled: true,
            mode_default: ModeDefault::Browse,
            addon_input: true,
            selection_model: SelectionModel::Virtual,
        }
    }
}

/// When the position in a set ("3 of 30") is said with an item (`[report] position`, ADR-0030
/// section 2.5).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum PositionReport {
    /// Never with an item (where-am-I still answers it).
    Off,
    /// With the item on focus (focus mode, native widgets, object navigation).
    #[default]
    Focus,
    /// Also on every browse line and quick navigation stop.
    Always,
}

impl PositionReport {
    pub const NAMES: &'static str = "\"off\", \"focus\" or \"always\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(PositionReport::Off),
            "focus" => Some(PositionReport::Focus),
            "always" => Some(PositionReport::Always),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PositionReport::Off => "off",
            PositionReport::Focus => "focus",
            PositionReport::Always => "always",
        }
    }

    /// The next value of the quick toggle: off, focus, always, off.
    #[must_use]
    pub fn cycled(self) -> Self {
        match self {
            PositionReport::Off => PositionReport::Focus,
            PositionReport::Focus => PositionReport::Always,
            PositionReport::Always => PositionReport::Off,
        }
    }
}

/// How restarts are announced (`report.restart`, ADR-0013 section 2.7).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum RestartReport {
    /// Never announce a restart.
    Off,
    /// Announce only after an unclean exit (the default).
    #[default]
    Once,
    /// Announce every start, clean or not.
    Always,
}

impl RestartReport {
    pub const NAMES: &'static str = "\"off\", \"once\" or \"always\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(RestartReport::Off),
            "once" => Some(RestartReport::Once),
            "always" => Some(RestartReport::Always),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RestartReport::Off => "off",
            RestartReport::Once => "once",
            RestartReport::Always => "always",
        }
    }

    /// The next value of `report.restart_toggle`: off, once, always, off.
    #[must_use]
    pub fn cycled(self) -> Self {
        match self {
            RestartReport::Off => RestartReport::Once,
            RestartReport::Once => RestartReport::Always,
            RestartReport::Always => RestartReport::Off,
        }
    }
}

/// How the "has actions" hint of a node with virtual actions is presented (`report.actions_hint`,
/// ADR-0028 §2.2.1). Off by default; the verbosity preset enables the word at `verbose`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ActionsHint {
    Word,
    Cue,
    #[default]
    Off,
}

impl ActionsHint {
    pub const NAMES: &'static str = "\"word\", \"cue\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "word" => Some(ActionsHint::Word),
            "cue" => Some(ActionsHint::Cue),
            "off" => Some(ActionsHint::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ActionsHint::Word => "word",
            ActionsHint::Cue => "cue",
            ActionsHint::Off => "off",
        }
    }

    /// The next value of `report.actions_hint_cycle`: word, cue, off, word.
    #[must_use]
    pub fn cycled(self) -> Self {
        match self {
            ActionsHint::Word => ActionsHint::Cue,
            ActionsHint::Cue => ActionsHint::Off,
            ActionsHint::Off => ActionsHint::Word,
        }
    }
}

/// How a destructive virtual action warns before its second press (`report.destructive_warning`,
/// ADR-0028 §2.2.1). There is no `off`: a silently pending confirmation is never allowed.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum DestructiveWarning {
    #[default]
    Full,
    Brief,
    Cue,
}

impl DestructiveWarning {
    pub const NAMES: &'static str = "\"full\", \"brief\" or \"cue\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(DestructiveWarning::Full),
            "brief" => Some(DestructiveWarning::Brief),
            "cue" => Some(DestructiveWarning::Cue),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            DestructiveWarning::Full => "full",
            DestructiveWarning::Brief => "brief",
            DestructiveWarning::Cue => "cue",
        }
    }
}

/// What speech reports about a node (ADR-0016 `report.*`, ADR-0028 2.2.1, ADR-0030 section 2.5).
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ReportSettings {
    /// Say "clickable" on entering an element that owns a click handler and has no role of its
    /// own to announce (NVDA "Report if clickable", on by default).
    pub clickable: bool,
    /// When an item says its position in its list ("3 of 30", "item 3"). Focus by default
    /// (ADR-0030 Q-1); browse mode says it only on `always` (Q-3).
    pub position: PositionReport,
    /// Say the item count on entering a list ("list with 5 items") in browse mode, quick
    /// navigation to a list and say all. A list of unknown size is just "list" (Q-2).
    pub list_item_count: bool,
    /// How a change of the active add-on pass-key set is announced (ADR-0032 section 3).
    pub addon_keys: AddonKeysReport,
    /// How entering a pinned site or application is announced (ADR-0032 UP-8).
    pub input_profile: InputProfileReport,
    /// How a restart of the daemon is announced (ADR-0013 section 2.7).
    pub restart: RestartReport,
    /// Announce entering and leaving safe mode.
    pub safe_mode: bool,
    /// Announce where a diagnostics bundle was saved.
    pub diagnostics: bool,
    /// How indentation is reported on line navigation (ADR-0017).
    pub indentation: IndentationReport,
    /// How progress bars are reported (ADR-0017).
    pub progress: ProgressReport,
    /// How the "has actions" hint is presented (ADR-0028 §2.2.1).
    pub actions_hint: ActionsHint,
    /// Virtual buttons as a browse / object-nav / quick-nav stop (ADR-0028 §2.2.1).
    pub virtual_buttons: bool,
    /// The warning before a destructive action's second press (ADR-0028 §2.2.1).
    pub destructive_warning: DestructiveWarning,
    /// Show plugin-declared synthetic containers in the published structure (ADR-0029 QS-2;
    /// on by default, off is the kill-switch).
    pub synthetic_structure: bool,
    /// Announce chooser status and match counts (ADR-0034 §2.3, §2.8).
    pub chooser_status: bool,
    /// Announce that a chooser or prompt closed after inactivity (ADR-0034 §2.2).
    pub chooser_timeout: bool,
    /// Say "wrapped" when find wraps to the start (ADR-0034 §2.5).
    pub find_wrap: bool,
    /// Say "match N of M" when find moves to a match (ADR-0034 §2.5).
    pub find_count: bool,
    /// Announce review follow toggles (ADR-0035 §2.7).
    pub review_follows: bool,
    /// Announce copy start mark set and moves (ADR-0035 §2.7).
    pub review_marks: bool,
    /// Announce a new local add-on found and not trusted (ADR-0031 §2.3.2).
    pub addon_found: bool,
    /// Announce that a trusted add-on changed since it was trusted and was stopped.
    pub addon_changed: bool,
    /// Announce that an add-on needs a rebuild for this gorca version.
    pub addon_incompatible: bool,
    /// Speak braille notices once: display lost/restored, unavailable, table fallback.
    pub braille: bool,
    /// Announce that suggestions are ordered by local experience (ADR-0039 §7).
    pub suggestions_adaptive: bool,
    /// Announce that the content map fell back to the elements list.
    pub map_fallback: bool,
    /// Announce that a map result is partial because of a deadline or scope.
    pub map_partial: bool,
    /// Confirm an explicit experience reset.
    pub experience_reset: bool,
    /// Announce that experience data is unavailable.
    pub experience_unavailable: bool,
    /// Announce an extra map cell member summary.
    pub map_cell: bool,
}

impl Default for ReportSettings {
    fn default() -> Self {
        Self {
            clickable: true,
            position: PositionReport::Focus,
            list_item_count: true,
            addon_keys: AddonKeysReport::Cue,
            input_profile: InputProfileReport::Cue,
            restart: RestartReport::Once,
            safe_mode: true,
            diagnostics: true,
            indentation: IndentationReport::Off,
            progress: ProgressReport::Off,
            actions_hint: ActionsHint::Off,
            virtual_buttons: true,
            destructive_warning: DestructiveWarning::Full,
            synthetic_structure: true,
            chooser_status: true,
            chooser_timeout: true,
            find_wrap: true,
            find_count: true,
            review_follows: true,
            review_marks: true,
            addon_found: true,
            addon_changed: true,
            addon_incompatible: true,
            braille: true,
            suggestions_adaptive: true,
            map_fallback: true,
            map_partial: true,
            experience_reset: true,
            experience_unavailable: true,
            map_cell: true,
        }
    }
}

/// Review follow behaviour (`[review]`, ADR-0035 §2.5, RV-4): per-profile keys with quick
/// toggles; `review.simple = false` walks the raw accessible tree.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ReviewSettings {
    /// Moving into focus mode moves the review cursor to the focused object.
    pub focus_follows: bool,
    /// Moving the caret keeps the review cursor at the caret.
    pub caret_follows: bool,
    /// Use the simplified object tree (skip layout-only nodes).
    pub simple: bool,
    /// Move the pointer with the review cursor (seam only, Phase 4).
    pub mouse_follows: bool,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            focus_follows: true,
            caret_follows: true,
            simple: true,
            mouse_follows: false,
        }
    }
}

/// Terminal presentation (milestone M6, `ext-vte`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSettings {
    /// Quiet time after the last change before the screen is read (ADR-0001 T-1).
    pub settle_ms: u32,
    /// More new lines than this in one reading are a burst: only the last few are spoken.
    pub burst_lines: u32,
    /// Prompt ends: the first of these found in a line ends the prompt.
    pub prompt_markers: Vec<String>,
    /// Regular expression whose match ends the prompt; empty = use the markers only.
    pub prompt_regex: String,
    /// Regular expression for password prompts; empty = the built-in list.
    pub secret_regex: String,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            settle_ms: 30,
            burst_lines: 40,
            prompt_markers: ["$ ", "# ", "% ", "> ", "\u{276f} ", "\u{bb} ", "\u{279c} "]
                .map(str::to_owned)
                .to_vec(),
            prompt_regex: String::new(),
            secret_regex: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VerbositySettings {
    pub level: Verbosity,
    pub confirmations: Confirmations,
}

/// Validated settings: the file layered over the defaults, and (when it is the effective
/// snapshot) the runtime overlay on top.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Settings {
    pub keyboard: KeyboardSettings,
    pub speech: SpeechSettings,
    pub echo: EchoSettings,
    pub editing: EditingSettings,
    pub text: TextSettings,
    pub browse: BrowseSettings,
    pub report: ReportSettings,
    pub review: ReviewSettings,
    pub terminal: TerminalSettings,
    pub mouse: MouseSettings,
    pub verbosity: VerbositySettings,
    pub profiles: ProfilesSettings,
    pub plugins: PluginsSettings,
    pub vactions: VactionsSettings,
    pub sounds: SoundSettings,
    pub extensions: ExtensionsSettings,
    pub security: SecuritySettings,
    pub braille: BrailleSettings,
    pub sources: SourcesSettings,
    pub webbridge: WebBridgeSettings,
    pub experimental: ExperimentalSettings,
}

/// `[braille]` (ADR-0009 section 9, schema 8): display, tables, cursor and reporting settings.
/// Every key is Live; the Reader-only fields (`focus`, `change`, `verbosity`, `flash`) are
/// consumed in core, the rest are sent to the braille service.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BrailleSettings {
    /// Master switch; false stops the helper and clears the display.
    pub enabled: bool,
    /// Logical columns; 0 = hardware columns.
    pub display_size: u16,
    /// `"auto"` or a `lang=table` list.
    pub table: String,
    /// When to use a computer braille table.
    pub computer_braille: gorca_braille::ComputerBraille,
    /// Effective cell dots policy.
    pub dots: gorca_braille::DotsPolicy,
    /// Cursor indicator style.
    pub cursor: gorca_braille::CursorStyle,
    /// Gorca-rendered status cells reserved from the content width.
    pub status_cells: gorca_braille::StatusCells,
    /// Accept routing keys.
    pub routing_keys: bool,
    /// Show focus presentations.
    pub focus: bool,
    /// Show change presentations of the focused node.
    pub change: bool,
    /// Accept function and extended display keys.
    pub extended_keys: bool,
    /// Role/state word verbosity.
    pub verbosity: gorca_braille::BrailleVerbosity,
    /// Show notices and confirmations as flash messages.
    pub flash: bool,
}

impl Default for BrailleSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            display_size: 0,
            table: "auto".to_owned(),
            computer_braille: gorca_braille::ComputerBraille::Auto,
            dots: gorca_braille::DotsPolicy::Auto,
            cursor: gorca_braille::CursorStyle::Dots78,
            status_cells: gorca_braille::StatusCells::Off,
            routing_keys: true,
            focus: true,
            change: true,
            extended_keys: false,
            verbosity: gorca_braille::BrailleVerbosity::Brief,
            flash: true,
        }
    }
}

impl BrailleSettings {
    /// Build the service configuration plus the table-override syntax diagnostics for `ui_lang`.
    #[must_use]
    pub fn to_config(
        &self,
        ui_lang: &str,
    ) -> (
        gorca_braille::BrailleConfig,
        Vec<gorca_braille::tables::OverrideIssue>,
    ) {
        let lang = gorca_braille::LangTag::from_tag(ui_lang);
        let (table, issues) = gorca_braille::tables::TableOverride::parse(&self.table, &lang);
        let mut cfg = gorca_braille::BrailleConfig {
            enabled: self.enabled,
            display_size: self.display_size,
            table,
            computer_braille: self.computer_braille,
            dots: self.dots,
            cursor: self.cursor,
            status_cells: self.status_cells,
            routing_keys: self.routing_keys,
            extended_keys: self.extended_keys,
            ui_lang: lang,
        };
        cfg.sanitize();
        (cfg, issues.into_vec())
    }
}

/// `[sources]` (ADR-0014 section 10, schema 9): the optional AccessKit connector and the
/// cross-source owner preference. Every key is a Base privacy restart key read once at startup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourcesSettings {
    /// Enable the AccessKit-tree connector (off: no socket, no task, no cost).
    pub accesskit: bool,
    /// Absolute producer socket path; empty means `$XDG_RUNTIME_DIR/gorca/accesskit.sock`.
    pub accesskit_socket: String,
    /// Cross-connector owner preference for verified same-process apps.
    pub prefer: SourcePreference,
}

impl Default for SourcesSettings {
    fn default() -> Self {
        Self {
            accesskit: false,
            accesskit_socket: String::new(),
            prefer: SourcePreference::Atspi,
        }
    }
}

/// `[webbridge]` (ADR-0040 §2.9, W-2, schema 14): the first-party Web Bridge dispatch switch.
/// Off by default; the second key of the two-key consent (the browser's optional per-origin
/// permission is the first). A Base privacy restart key; safe mode forces it off.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WebBridgeSettings {
    /// Allow the Web Bridge actor to dispatch fixed in-page recipes.
    pub enabled: bool,
}

/// `[experimental]` (ADR-0036 §4.3, ADR-0037 §4.3, ADR-0039 §7, schema 13): preview features,
/// on by default with a kill-switch per key. Every key is a Base privacy restart key read once at
/// startup; safe mode forces the effective values false while the global file stays editable.
/// `learned_weights` stays off by default because no qualified weights pack is bundled.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ExperimentalSettings {
    /// Master switch for the R1/R2 presentation field, coverage and alternative.
    pub representation: bool,
    /// R3/R4a related index and chooser; effective only when `representation` is on.
    pub related: bool,
    /// Extractive summaries (`browse.gist`, `gist.v1`); effective only when `related` is on.
    pub summaries: bool,
    /// Content map surface (ADR-0002 Phase 4); effective only with representation and
    /// semantic_graph.
    pub map_surface: bool,
    /// Content backend multi-view pipeline and Related v2 (ADR-0037 §4.3).
    pub semantic_graph: bool,
    /// Separately scored `Uncovered` semantic alternative.
    pub semantic_alternative: bool,
    /// Master switch for the local experience layer (ADR-0039 §7). Off means no collector, no
    /// worker, no files and no allocation.
    pub experience: bool,
    /// Deterministic local heuristics `exp.heur.v1`; effective only with `experience`.
    pub experience_heuristics: bool,
    /// Online recurrent experience model (0.9); effective only with `experience`.
    pub experience_model: bool,
    /// Experience-map SOM (0.9); effective only with `experience`.
    pub experience_map: bool,
    /// Learned weight packs (0.8f); effective only with semantic_graph and a verified pack.
    /// Off by default: no qualified pack is bundled.
    pub learned_weights: bool,
}

impl Default for ExperimentalSettings {
    fn default() -> Self {
        Self {
            representation: true,
            related: true,
            summaries: true,
            map_surface: true,
            semantic_graph: true,
            semantic_alternative: true,
            experience: true,
            experience_heuristics: true,
            experience_model: true,
            experience_map: true,
            learned_weights: false,
        }
    }
}

impl ExperimentalSettings {
    /// Effective related feature: `representation && related`.
    #[must_use]
    pub const fn related_effective(&self) -> bool {
        self.representation && self.related
    }

    /// Effective summaries: `representation && related && summaries`.
    #[must_use]
    pub const fn summaries_effective(&self) -> bool {
        self.representation && self.related && self.summaries
    }

    /// Effective content backend: `representation && semantic_graph`.
    #[must_use]
    pub const fn semantic_graph_effective(&self) -> bool {
        self.representation && self.semantic_graph
    }

    /// Effective Related v2: `representation && related && semantic_graph`.
    #[must_use]
    pub const fn related_v2_effective(&self) -> bool {
        self.representation && self.related && self.semantic_graph
    }

    /// Effective semantic alternative:
    /// `representation && semantic_graph && semantic_alternative`.
    #[must_use]
    pub const fn semantic_alternative_effective(&self) -> bool {
        self.representation && self.semantic_graph && self.semantic_alternative
    }

    /// Effective content map surface: `representation && semantic_graph && map_surface`.
    #[must_use]
    pub const fn map_surface_effective(&self) -> bool {
        self.representation && self.semantic_graph && self.map_surface
    }

    /// Effective experience master switch: off implies no collector/worker/files.
    #[must_use]
    pub const fn experience_effective(&self) -> bool {
        self.experience
    }

    /// Effective deterministic heuristics: `experience && experience_heuristics`.
    #[must_use]
    pub const fn experience_heuristics_effective(&self) -> bool {
        self.experience && self.experience_heuristics
    }

    /// Effective recurrent model: `experience && experience_model`.
    #[must_use]
    pub const fn experience_model_effective(&self) -> bool {
        self.experience && self.experience_model
    }

    /// Effective experience map: `experience && experience_map`.
    #[must_use]
    pub const fn experience_map_effective(&self) -> bool {
        self.experience && self.experience_map
    }

    /// Effective learned weights: `representation && semantic_graph && learned_weights` and a
    /// verified pack loaded.
    #[must_use]
    pub const fn learned_weights_effective(&self, verified_pack: bool) -> bool {
        self.representation && self.semantic_graph && self.learned_weights && verified_pack
    }

    /// Safe mode: every `[experimental]` effective value forced false; the file is unchanged.
    #[must_use]
    pub const fn safe_off(&self) -> Self {
        Self {
            representation: false,
            related: false,
            summaries: false,
            map_surface: false,
            semantic_graph: false,
            semantic_alternative: false,
            experience: false,
            experience_heuristics: false,
            experience_model: false,
            experience_map: false,
            learned_weights: false,
        }
    }
}

/// `[security]` (ADR-0002 X-5, schema 6): the sensitive-app denylist. A `Base`, privacy key:
/// user base only, never settable by profiles or vendor rows; the global file stays editable in
/// safe mode, so the denylist applies in safe mode too.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SecuritySettings {
    /// Globs matched against `AppInfo.app_name`, `AppInfo.toolkit` and the verified executable.
    /// Matching applications expose no value or find index and every node is marked secret.
    pub sensitive_apps: Vec<String>,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            sensitive_apps: crate::sensitive::DEFAULT_SENSITIVE_APPS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

/// `[extensions]` (schema 4, ADR-0011): extensions disabled by the user. A Base key read once at
/// startup; a change takes effect on the next start.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExtensionsSettings {
    /// Extension ids that are not loaded.
    pub disabled: Vec<String>,
}

/// `[vactions]` (ADR-0028 VA-1): virtual actions offered by add-ons. A `Base` gate, on by
/// default; `pointer` additionally gates pointer and hover steps (the helper pointer capability
/// is still required).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VactionsSettings {
    /// Present virtual actions, the actions menu and the Enter rule. On by default.
    pub enabled: bool,
    /// Allow pointer and hover steps (first-party plans only); needs the helper pointer capability.
    pub pointer: bool,
}

impl Default for VactionsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            pointer: true,
        }
    }
}

/// `[plugins]` (ADR-0026): the WASM plugin runtime. A `Base` section read once at startup; the
/// runtime is built when the daemon starts, so a change takes effect on the next start. On by
/// default for the pinned first-party add-ons; user packages still need an explicit trust record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginsSettings {
    /// Load plugin packages and let them add facts to the fused model. On by default.
    pub enabled: bool,
    /// How the interactive handoff to plugins is scheduled (ADR-0026 section 2.4.7).
    pub scheduler: PluginScheduler,
    /// Where the interactive plugin path runs on a hybrid CPU (P, E and LP-E cores).
    pub placement: PluginPlacement,
    /// Whether gorca holds a `/dev/cpu_dma_latency` lease while plugins are active.
    pub idle_lease: PluginIdleLease,
    /// Build plugin-declared virtual containers (`[[vgroup]]`, ADR-0029 §2.7). On by default.
    pub synthetic: bool,
}

impl Default for PluginsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            scheduler: PluginScheduler::Labels,
            placement: PluginPlacement::Auto,
            idle_lease: PluginIdleLease::Auto,
            synthetic: true,
        }
    }
}

/// `[plugins] idle_lease`: keep the CPUs out of deep idle states while plugins are active.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum PluginIdleLease {
    /// Hold the lease while an interactive plugin scope is active and release it 2 s after the
    /// last key; a no-op (one info line) when the device is not writable.
    #[default]
    Auto,
    /// Never touch the device.
    Off,
}

impl PluginIdleLease {
    pub const NAMES: &'static str = "\"auto\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(PluginIdleLease::Auto),
            "off" => Some(PluginIdleLease::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PluginIdleLease::Auto => "auto",
            PluginIdleLease::Off => "off",
        }
    }
}

/// `[plugins] placement`: CPU placement of the threads on the interactive plugin path.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum PluginPlacement {
    /// With `scheduler = "sps"` on a hybrid CPU: the writer's wait and the plugins it waits for
    /// run on the performance cores, refinement and third-party plugins on the efficiency cores;
    /// elsewhere (and with `scheduler = "labels"`) a no-op.
    #[default]
    Auto,
    /// Leave every thread to the kernel's scheduler.
    Off,
}

impl PluginPlacement {
    pub const NAMES: &'static str = "\"auto\" or \"off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(PluginPlacement::Auto),
            "off" => Some(PluginPlacement::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PluginPlacement::Auto => "auto",
            PluginPlacement::Off => "off",
        }
    }
}

/// `[plugins] scheduler`: the policy of the interactive plugin handoff.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum PluginScheduler {
    /// The fixed interim policy: pre-wake every plugin worker on a key, wait for every plugin that
    /// is not labelled `refinement` up to the 0.3 ms window.
    #[default]
    Labels,
    /// The statistical scheduler (SPS): per-key pre-wake of a few workers under a CPU budget, a
    /// wait of its own length per plugin, learned from the plugins' replies.
    Sps,
}

impl PluginScheduler {
    pub const NAMES: &'static str = "\"labels\" or \"sps\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "labels" => Some(PluginScheduler::Labels),
            "sps" => Some(PluginScheduler::Sps),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PluginScheduler::Labels => "labels",
            PluginScheduler::Sps => "sps",
        }
    }
}

/// `[profiles]` (ADR-0016 PF-2): a `Base` section, never inside a profile.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProfilesSettings {
    /// Rows switched on or off by the user, by row id (`gorca/vscode`, `ext-foo/bar`). Absent =
    /// the row's default state (first-party on, third-party off).
    pub rows: std::collections::BTreeMap<String, bool>,
}

/// Runtime changes made by commands. Never written to disk except by `settings.save` (Q-1).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Overlay {
    pub rate: Option<u8>,
    pub pitch: Option<u8>,
    pub volume: Option<u8>,
    pub typed_characters: Option<bool>,
    pub typed_words: Option<bool>,
    pub command_keys: Option<bool>,
    pub verbosity: Option<Verbosity>,
    pub punctuation: Option<Punct>,
    pub position: Option<PositionReport>,
    pub list_item_count: Option<bool>,
    pub restart: Option<RestartReport>,
    pub safe_mode: Option<bool>,
    pub diagnostics: Option<bool>,
    pub dictionaries: Option<bool>,
    pub indentation: Option<IndentationReport>,
    pub progress: Option<ProgressReport>,
    pub actions_hint: Option<ActionsHint>,
    pub virtual_buttons: Option<bool>,
    pub destructive_warning: Option<DestructiveWarning>,
    pub synthetic_structure: Option<bool>,
    pub chooser_status: Option<bool>,
    pub chooser_timeout: Option<bool>,
    pub find_wrap: Option<bool>,
    pub find_count: Option<bool>,
    pub review_follows: Option<bool>,
    pub review_marks: Option<bool>,
    pub addon_found: Option<bool>,
    pub addon_changed: Option<bool>,
    pub addon_incompatible: Option<bool>,
    pub review_focus_follows: Option<bool>,
    pub review_caret_follows: Option<bool>,
    pub suggestions_adaptive: Option<bool>,
    pub map_fallback: Option<bool>,
    pub map_partial: Option<bool>,
    pub experience_reset: Option<bool>,
    pub experience_unavailable: Option<bool>,
    pub map_cell: Option<bool>,
}

impl Overlay {
    pub fn is_empty(&self) -> bool {
        *self == Overlay::default()
    }

    /// `base` with the overlay's entries applied.
    #[must_use]
    pub fn apply(&self, base: &Settings) -> Settings {
        let mut s = base.clone();
        if let Some(v) = self.rate {
            s.speech.rate = v;
        }
        if let Some(v) = self.pitch {
            s.speech.pitch = v;
        }
        if let Some(v) = self.volume {
            s.speech.volume = v;
        }
        if let Some(v) = self.typed_characters {
            s.echo.typed_characters = v;
        }
        if let Some(v) = self.typed_words {
            s.echo.typed_words = v;
        }
        if let Some(v) = self.command_keys {
            s.echo.command_keys = v;
        }
        if let Some(v) = self.verbosity {
            s.verbosity.level = v;
        }
        if let Some(v) = self.punctuation {
            s.speech.punctuation = v;
        }
        if let Some(v) = self.position {
            s.report.position = v;
        }
        if let Some(v) = self.list_item_count {
            s.report.list_item_count = v;
        }
        if let Some(v) = self.restart {
            s.report.restart = v;
        }
        if let Some(v) = self.safe_mode {
            s.report.safe_mode = v;
        }
        if let Some(v) = self.diagnostics {
            s.report.diagnostics = v;
        }
        if let Some(v) = self.dictionaries {
            s.speech.dictionaries = v;
        }
        if let Some(v) = self.indentation {
            s.report.indentation = v;
        }
        if let Some(v) = self.progress {
            s.report.progress = v;
        }
        if let Some(v) = self.actions_hint {
            s.report.actions_hint = v;
        }
        if let Some(v) = self.virtual_buttons {
            s.report.virtual_buttons = v;
        }
        if let Some(v) = self.destructive_warning {
            s.report.destructive_warning = v;
        }
        if let Some(v) = self.synthetic_structure {
            s.report.synthetic_structure = v;
        }
        if let Some(v) = self.chooser_status {
            s.report.chooser_status = v;
        }
        if let Some(v) = self.chooser_timeout {
            s.report.chooser_timeout = v;
        }
        if let Some(v) = self.find_wrap {
            s.report.find_wrap = v;
        }
        if let Some(v) = self.find_count {
            s.report.find_count = v;
        }
        if let Some(v) = self.review_follows {
            s.report.review_follows = v;
        }
        if let Some(v) = self.review_marks {
            s.report.review_marks = v;
        }
        if let Some(v) = self.addon_found {
            s.report.addon_found = v;
        }
        if let Some(v) = self.addon_changed {
            s.report.addon_changed = v;
        }
        if let Some(v) = self.addon_incompatible {
            s.report.addon_incompatible = v;
        }
        if let Some(v) = self.review_focus_follows {
            s.review.focus_follows = v;
        }
        if let Some(v) = self.review_caret_follows {
            s.review.caret_follows = v;
        }
        if let Some(v) = self.suggestions_adaptive {
            s.report.suggestions_adaptive = v;
        }
        if let Some(v) = self.map_fallback {
            s.report.map_fallback = v;
        }
        if let Some(v) = self.map_partial {
            s.report.map_partial = v;
        }
        if let Some(v) = self.experience_reset {
            s.report.experience_reset = v;
        }
        if let Some(v) = self.experience_unavailable {
            s.report.experience_unavailable = v;
        }
        if let Some(v) = self.map_cell {
            s.report.map_cell = v;
        }
        s
    }

    /// HR-4: after a file reload, drop the overlay entries for keys whose file value changed
    /// (the user's edit wins); the others survive.
    pub fn drop_changed(&mut self, old: &Settings, new: &Settings) {
        fn keep<T: PartialEq>(slot: &mut Option<T>, old: &T, new: &T) {
            if old != new {
                *slot = None;
            }
        }
        keep(&mut self.rate, &old.speech.rate, &new.speech.rate);
        keep(&mut self.pitch, &old.speech.pitch, &new.speech.pitch);
        keep(&mut self.volume, &old.speech.volume, &new.speech.volume);
        keep(
            &mut self.typed_characters,
            &old.echo.typed_characters,
            &new.echo.typed_characters,
        );
        keep(
            &mut self.typed_words,
            &old.echo.typed_words,
            &new.echo.typed_words,
        );
        keep(
            &mut self.command_keys,
            &old.echo.command_keys,
            &new.echo.command_keys,
        );
        keep(
            &mut self.verbosity,
            &old.verbosity.level,
            &new.verbosity.level,
        );
        keep(
            &mut self.punctuation,
            &old.speech.punctuation,
            &new.speech.punctuation,
        );
        keep(
            &mut self.position,
            &old.report.position,
            &new.report.position,
        );
        keep(
            &mut self.list_item_count,
            &old.report.list_item_count,
            &new.report.list_item_count,
        );
        keep(&mut self.restart, &old.report.restart, &new.report.restart);
        keep(
            &mut self.safe_mode,
            &old.report.safe_mode,
            &new.report.safe_mode,
        );
        keep(
            &mut self.diagnostics,
            &old.report.diagnostics,
            &new.report.diagnostics,
        );
        keep(
            &mut self.dictionaries,
            &old.speech.dictionaries,
            &new.speech.dictionaries,
        );
        keep(
            &mut self.indentation,
            &old.report.indentation,
            &new.report.indentation,
        );
        keep(
            &mut self.progress,
            &old.report.progress,
            &new.report.progress,
        );
        keep(
            &mut self.actions_hint,
            &old.report.actions_hint,
            &new.report.actions_hint,
        );
        keep(
            &mut self.virtual_buttons,
            &old.report.virtual_buttons,
            &new.report.virtual_buttons,
        );
        keep(
            &mut self.destructive_warning,
            &old.report.destructive_warning,
            &new.report.destructive_warning,
        );
        keep(
            &mut self.synthetic_structure,
            &old.report.synthetic_structure,
            &new.report.synthetic_structure,
        );
        keep(
            &mut self.chooser_status,
            &old.report.chooser_status,
            &new.report.chooser_status,
        );
        keep(
            &mut self.chooser_timeout,
            &old.report.chooser_timeout,
            &new.report.chooser_timeout,
        );
        keep(
            &mut self.find_wrap,
            &old.report.find_wrap,
            &new.report.find_wrap,
        );
        keep(
            &mut self.find_count,
            &old.report.find_count,
            &new.report.find_count,
        );
        keep(
            &mut self.review_follows,
            &old.report.review_follows,
            &new.report.review_follows,
        );
        keep(
            &mut self.review_marks,
            &old.report.review_marks,
            &new.report.review_marks,
        );
        keep(
            &mut self.addon_found,
            &old.report.addon_found,
            &new.report.addon_found,
        );
        keep(
            &mut self.addon_changed,
            &old.report.addon_changed,
            &new.report.addon_changed,
        );
        keep(
            &mut self.addon_incompatible,
            &old.report.addon_incompatible,
            &new.report.addon_incompatible,
        );
        keep(
            &mut self.suggestions_adaptive,
            &old.report.suggestions_adaptive,
            &new.report.suggestions_adaptive,
        );
        keep(
            &mut self.map_fallback,
            &old.report.map_fallback,
            &new.report.map_fallback,
        );
        keep(
            &mut self.map_partial,
            &old.report.map_partial,
            &new.report.map_partial,
        );
        keep(
            &mut self.experience_reset,
            &old.report.experience_reset,
            &new.report.experience_reset,
        );
        keep(
            &mut self.experience_unavailable,
            &old.report.experience_unavailable,
            &new.report.experience_unavailable,
        );
        keep(
            &mut self.map_cell,
            &old.report.map_cell,
            &new.report.map_cell,
        );
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SettingType {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    Enum(&'static str),
    Str,
    StrList,
    /// A table of `name = true|false` (ADR-0016 L-8: `profiles.rows`). The payload says the
    /// value type is a boolean; no other map type exists.
    Map(bool),
}

/// Where a key is resolved (ADR-0016 section 2.3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum KeyScope {
    /// L0 to L2 and L5 only: never in any profile or row.
    Base,
    /// Resolved per application: `App` triggers.
    App,
    /// Resolved per (application, document): `App` and `Site` triggers.
    Doc,
    /// Resolved per profile key: every trigger kind.
    Focus,
}

/// Whether a change takes effect while gorca runs (HR-6).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Apply {
    Live,
    Restart,
}

#[derive(Copy, Clone, Debug)]
pub struct SettingDef {
    pub section: &'static str,
    pub key: &'static str,
    pub ty: SettingType,
    /// The default as TOML text.
    pub default: &'static str,
    pub since: u32,
    pub apply: Apply,
    /// Where the key is resolved (ADR-0016 section 2.3).
    pub scope: KeyScope,
    /// Rows of installed extensions and products may set it (presentation, mode defaults).
    pub vendor: bool,
    /// Never settable by rows; an L5 value always beats rows (UB-1).
    pub privacy: bool,
}

/// `const` string equality (`==` on `str` is not `const`).
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The ADR-0016 section 2.3 table as code: `(scope, vendor, privacy)` of a key.
const fn classify(section: &str, key: &str) -> (KeyScope, bool, bool) {
    if same(section, "keyboard") || same(section, "keymap") || same(section, "profiles") {
        (KeyScope::Base, false, false)
    } else if same(section, "speech") {
        if same(key, "backend") || same(key, "dictionaries") {
            (KeyScope::Base, false, false)
        } else if same(key, "punctuation") || same(key, "caps") || same(key, "caps_pitch_change") {
            (KeyScope::Focus, true, false)
        } else {
            // rate, pitch, volume, rate_step, voice, language, output_module (SW-3, PC-1, PC-4).
            (KeyScope::Focus, false, false)
        }
    } else if same(section, "echo") {
        (KeyScope::Focus, false, true)
    } else if same(section, "editing") {
        if same(key, "announce_clipboard") {
            (KeyScope::Focus, false, true)
        } else {
            (KeyScope::Focus, true, false)
        }
    } else if same(section, "browse") {
        if same(key, "say_all_on_load") || same(key, "mode_default") || same(key, "selection_model")
        {
            (KeyScope::Doc, true, false)
        } else if same(key, "enabled") {
            (KeyScope::App, true, false)
        } else {
            (KeyScope::Focus, true, false)
        }
    } else if same(section, "terminal") {
        if same(key, "secret_regex") {
            (KeyScope::App, false, true)
        } else {
            (KeyScope::App, true, false)
        }
    } else if same(section, "plugins") || same(section, "vactions") {
        // ADR-0026 / ADR-0028 VA-1: whether add-on code or virtual actions run is the user's
        // decision for the whole process: a Base key, never inside a profile, no vendor row.
        (KeyScope::Base, false, false)
    } else if same(section, "mouse") {
        // ADR-0025 2.8: the master switch is a Base key (never inside a profile, no row sets it); the item-click
        // policy is per application (a vendor row may set it for an app whose actions misbehave); the covered
        // policy is the user's; the move announcement is presentation.
        if same(key, "enabled") {
            (KeyScope::Base, false, false)
        } else if same(key, "item_click") {
            (KeyScope::App, true, false)
        } else if same(key, "if_covered") {
            (KeyScope::App, false, false)
        } else {
            (KeyScope::Focus, true, false)
        }
    } else if same(section, "sounds") {
        if same(key, "enabled") {
            (KeyScope::Base, false, false)
        } else {
            (KeyScope::Focus, true, false)
        }
    } else if same(section, "extensions") {
        (KeyScope::Base, false, false)
    } else if same(section, "security") {
        // ADR-0002 X-5: the denylist is the user's privacy decision for the whole process.
        (KeyScope::Base, false, true)
    } else if same(section, "sources") {
        // ADR-0014 section 10: process-wide connector lifecycle and ownership preference.
        (KeyScope::Base, false, true)
    } else if same(section, "webbridge") {
        // ADR-0040 §2.5: process-wide dispatch switch (the browser permission is the other key);
        // no vendor row may enable dispatch on its own.
        (KeyScope::Base, false, false)
    } else if same(section, "experimental") {
        // ADR-0036 §4.3: process-wide preview switches, user base file only.
        (KeyScope::Base, false, true)
    } else if same(section, "braille") {
        if same(key, "enabled")
            || same(key, "display_size")
            || same(key, "dots")
            || same(key, "status_cells")
            || same(key, "routing_keys")
            || same(key, "extended_keys")
        {
            (KeyScope::Base, false, false)
        } else {
            // table, computer_braille, cursor, focus, change, verbosity, flash.
            (KeyScope::Focus, true, false)
        }
    } else if same(section, "text")
        || same(section, "verbosity")
        || same(section, "report")
        || same(section, "review")
    {
        // Presentation (`report.*` keys are Focus-scope, ADR-0028 2.2.1; review follow keys are
        // per-profile, ADR-0035 §2.5).
        (KeyScope::Focus, true, false)
    } else {
        // Default deny (F-3): a section nobody classified is a Base key that rows cannot set
        // and that is treated as private, until the ADR table gets a row for it.
        (KeyScope::Base, false, true)
    }
}

impl SettingDef {
    pub fn path(&self) -> String {
        format!("{}.{}", self.section, self.key)
    }
}

const fn row(
    section: &'static str,
    key: &'static str,
    ty: SettingType,
    default: &'static str,
) -> SettingDef {
    row_since(section, key, ty, default, 1)
}

const fn row_since(
    section: &'static str,
    key: &'static str,
    ty: SettingType,
    default: &'static str,
    since: u32,
) -> SettingDef {
    let (scope, vendor, privacy) = classify(section, key);
    SettingDef {
        section,
        key,
        ty,
        default,
        since,
        apply: Apply::Live,
        scope,
        vendor,
        privacy,
    }
}

/// A row that takes effect only on the next start (HR-6).
const fn row_restart(
    section: &'static str,
    key: &'static str,
    ty: SettingType,
    default: &'static str,
    since: u32,
) -> SettingDef {
    let mut d = row_since(section, key, ty, default, since);
    d.apply = Apply::Restart;
    d
}

/// One row per key (ADR-0005 7.1).
pub static SETTINGS: &[SettingDef] = &[
    row(
        "keyboard",
        "preset",
        SettingType::Enum("\"nvda\" or \"orca\""),
        "\"nvda\"",
    ),
    row(
        "keyboard",
        "layout",
        SettingType::Enum("\"desktop\" or \"laptop\""),
        "\"desktop\"",
    ),
    row(
        "keyboard",
        "modifiers",
        SettingType::StrList,
        "[\"Insert\", \"KP_Insert\", \"Caps_Lock\"]",
    ),
    row(
        "keyboard",
        "caps_lock_layout_guard",
        SettingType::Bool,
        "true",
    ),
    row(
        "keyboard",
        "multi_press_ms",
        SettingType::Int {
            min: 100,
            max: 2000,
        },
        "500",
    ),
    row(
        "keyboard",
        "double_tap_guard_ms",
        SettingType::Int { min: 0, max: 100 },
        "15",
    ),
    row(
        "keyboard",
        "interrupt",
        SettingType::Enum("\"non-modifier\" or \"never\""),
        "\"non-modifier\"",
    ),
    row(
        "keyboard",
        "stop_speech_on_control",
        SettingType::Bool,
        "true",
    ),
    row(
        "keyboard",
        "pause_speech_on_shift",
        SettingType::Bool,
        "true",
    ),
    row("keymap", "replace_preset", SettingType::Bool, "false"),
    row(
        "speech",
        "rate",
        SettingType::Int { min: 0, max: 100 },
        "50",
    ),
    row(
        "speech",
        "pitch",
        SettingType::Int { min: 0, max: 100 },
        "50",
    ),
    row(
        "speech",
        "volume",
        SettingType::Int { min: 0, max: 100 },
        "100",
    ),
    row(
        "speech",
        "rate_step",
        SettingType::Int { min: 1, max: 25 },
        "5",
    ),
    row("speech", "voice", SettingType::Str, "\"\""),
    row("speech", "language", SettingType::Str, "\"\""),
    row("speech", "output_module", SettingType::Str, "\"\""),
    row(
        "speech",
        "backend",
        SettingType::Enum(Backend::NAMES),
        "\"auto\"",
    ),
    row(
        "speech",
        "punctuation",
        SettingType::Enum("\"none\", \"some\", \"most\" or \"all\""),
        "\"some\"",
    ),
    row("speech", "caps", SettingType::StrList, "[\"pitch\"]"),
    row(
        "speech",
        "caps_pitch_change",
        SettingType::Int { min: 0, max: 100 },
        "30",
    ),
    row("speech", "auto_switch", SettingType::Bool, "false"),
    row("speech", "voices", SettingType::StrList, "[]"),
    row_since("speech", "dictionaries", SettingType::Bool, "true", 3),
    row("echo", "typed_characters", SettingType::Bool, "true"),
    row("echo", "typed_words", SettingType::Bool, "false"),
    row("echo", "command_keys", SettingType::Bool, "false"),
    row("echo", "inserted_text", SettingType::Bool, "true"),
    row("editing", "announce_clipboard", SettingType::Bool, "true"),
    row("editing", "boundary", SettingType::StrList, "\"cue\""),
    row(
        "editing",
        "word",
        SettingType::Enum(WordLevel::NAMES),
        "\"auto\"",
    ),
    row("text", "say_all_moves_caret", SettingType::Bool, "true"),
    row(
        "text",
        "caret_edge_ms",
        SettingType::Int { min: 20, max: 1000 },
        "100",
    ),
    row(
        "text",
        "caret_late_ms",
        SettingType::Int {
            min: 100,
            max: 2000,
        },
        "400",
    ),
    row_since(
        "text",
        "tab_width",
        SettingType::Int { min: 1, max: 32 },
        "8",
        3,
    ),
    row("browse", "say_all_on_load", SettingType::Bool, "true"),
    row("browse", "description_pause", SettingType::Bool, "true"),
    row("browse", "hedge_inferred", SettingType::Bool, "false"),
    row("browse", "enabled", SettingType::Bool, "true"),
    row(
        "browse",
        "mode_default",
        SettingType::Enum(ModeDefault::NAMES),
        "\"browse\"",
    ),
    row("browse", "addon_input", SettingType::Bool, "true"),
    row_since(
        "browse",
        "selection_model",
        SettingType::Enum(SelectionModel::NAMES),
        "\"virtual\"",
        5,
    ),
    row("report", "clickable", SettingType::Bool, "true"),
    row(
        "report",
        "position",
        SettingType::Enum(PositionReport::NAMES),
        "\"focus\"",
    ),
    row("report", "list_item_count", SettingType::Bool, "true"),
    row(
        "report",
        "addon_keys",
        SettingType::Enum(AddonKeysReport::NAMES),
        "\"cue\"",
    ),
    row(
        "report",
        "input_profile",
        SettingType::Enum(InputProfileReport::NAMES),
        "\"cue\"",
    ),
    row_since(
        "report",
        "restart",
        SettingType::Enum(RestartReport::NAMES),
        "\"once\"",
        2,
    ),
    row_since("report", "safe_mode", SettingType::Bool, "true", 2),
    row_since("report", "diagnostics", SettingType::Bool, "true", 2),
    row_since(
        "report",
        "indentation",
        SettingType::Enum(IndentationReport::NAMES),
        "\"off\"",
        3,
    ),
    row_since(
        "report",
        "progress",
        SettingType::Enum(ProgressReport::NAMES),
        "\"off\"",
        3,
    ),
    row(
        "report",
        "actions_hint",
        SettingType::Enum(ActionsHint::NAMES),
        "\"off\"",
    ),
    row("report", "virtual_buttons", SettingType::Bool, "true"),
    row(
        "report",
        "destructive_warning",
        SettingType::Enum(DestructiveWarning::NAMES),
        "\"full\"",
    ),
    row("report", "synthetic_structure", SettingType::Bool, "true"),
    row_since("report", "chooser_status", SettingType::Bool, "true", 5),
    row_since("report", "chooser_timeout", SettingType::Bool, "true", 5),
    row_since("report", "find_wrap", SettingType::Bool, "true", 5),
    row_since("report", "find_count", SettingType::Bool, "true", 5),
    row_since("report", "review_follows", SettingType::Bool, "true", 5),
    row_since("report", "review_marks", SettingType::Bool, "true", 5),
    row_since("report", "addon_found", SettingType::Bool, "true", 7),
    row_since("report", "addon_changed", SettingType::Bool, "true", 7),
    row_since("report", "addon_incompatible", SettingType::Bool, "true", 7),
    row_since("report", "braille", SettingType::Bool, "true", 8),
    row_since(
        "report",
        "suggestions_adaptive",
        SettingType::Bool,
        "true",
        12,
    ),
    row_since("report", "map_fallback", SettingType::Bool, "true", 12),
    row_since("report", "map_partial", SettingType::Bool, "true", 12),
    row_since("report", "experience_reset", SettingType::Bool, "true", 12),
    row_since(
        "report",
        "experience_unavailable",
        SettingType::Bool,
        "true",
        12,
    ),
    row_since("report", "map_cell", SettingType::Bool, "true", 12),
    row_since("review", "focus_follows", SettingType::Bool, "true", 5),
    row_since("review", "caret_follows", SettingType::Bool, "true", 5),
    row_since("review", "simple", SettingType::Bool, "true", 5),
    row_since("review", "mouse_follows", SettingType::Bool, "false", 5),
    row(
        "terminal",
        "settle_ms",
        SettingType::Int { min: 10, max: 200 },
        "30",
    ),
    row(
        "terminal",
        "burst_lines",
        SettingType::Int { min: 4, max: 400 },
        "40",
    ),
    row(
        "terminal",
        "prompt_markers",
        SettingType::StrList,
        "[\"$ \", \"# \", \"% \", \"> \", \"\u{276f} \", \"\u{bb} \", \"\u{279c} \"]",
    ),
    row("terminal", "prompt_regex", SettingType::Str, "\"\""),
    row("terminal", "secret_regex", SettingType::Str, "\"\""),
    row("plugins", "enabled", SettingType::Bool, "true"),
    row(
        "plugins",
        "scheduler",
        SettingType::Enum(PluginScheduler::NAMES),
        "\"labels\"",
    ),
    row(
        "plugins",
        "placement",
        SettingType::Enum(PluginPlacement::NAMES),
        "\"auto\"",
    ),
    row(
        "plugins",
        "idle_lease",
        SettingType::Enum(PluginIdleLease::NAMES),
        "\"auto\"",
    ),
    row("plugins", "synthetic", SettingType::Bool, "true"),
    row("vactions", "enabled", SettingType::Bool, "true"),
    row("vactions", "pointer", SettingType::Bool, "true"),
    row("mouse", "enabled", SettingType::Bool, "true"),
    row(
        "mouse",
        "item_click",
        SettingType::Enum(ItemClick::NAMES),
        "\"action_first\"",
    ),
    row(
        "mouse",
        "if_covered",
        SettingType::Enum(IfCoveredPolicy::NAMES),
        "\"refuse\"",
    ),
    row("mouse", "announce_move", SettingType::Bool, "true"),
    row(
        "verbosity",
        "level",
        SettingType::Enum("\"brief\", \"normal\" or \"verbose\""),
        "\"normal\"",
    ),
    row(
        "verbosity",
        "confirmations",
        SettingType::Enum("\"full\" or \"brief\""),
        "\"full\"",
    ),
    row("profiles", "rows", SettingType::Map(true), "{}"),
    row_since("sounds", "enabled", SettingType::Bool, "true", 3),
    row_since(
        "sounds",
        "mode",
        SettingType::Enum(SoundMode::NAMES),
        "\"speech\"",
        3,
    ),
    row_since(
        "sounds",
        "error",
        SettingType::Enum(SoundMode::NAMES),
        "\"speech\"",
        3,
    ),
    row_since(
        "sounds",
        "lock_keys",
        SettingType::Enum(SoundMode::NAMES),
        "\"speech\"",
        3,
    ),
    row_restart("extensions", "disabled", SettingType::StrList, "[]", 4),
    row_since(
        "security",
        "sensitive_apps",
        SettingType::StrList,
        "[\"*keepassxc*\", \"*bitwarden*\", \"*seahorse*\", \"*gcr-prompter*\", \"pinentry*\", \"*ssh-askpass*\", \"polkit-*authentication-agent*\"]",
        6,
    ),
    row_since("braille", "enabled", SettingType::Bool, "true", 8),
    row_since(
        "braille",
        "display_size",
        SettingType::Int { min: 0, max: 120 },
        "0",
        8,
    ),
    row_since("braille", "table", SettingType::Str, "\"auto\"", 8),
    row_since(
        "braille",
        "computer_braille",
        SettingType::Enum("\"auto\", \"always\" or \"never\""),
        "\"auto\"",
        8,
    ),
    row_since(
        "braille",
        "dots",
        SettingType::Enum("\"auto\", \"6\" or \"8\""),
        "\"auto\"",
        8,
    ),
    row_since(
        "braille",
        "cursor",
        SettingType::Enum("\"dots78\", \"dot7\", \"dot8\", \"blink\" or \"off\""),
        "\"dots78\"",
        8,
    ),
    row_since(
        "braille",
        "status_cells",
        SettingType::Enum("\"off\", \"left\", \"right\" or \"both\""),
        "\"off\"",
        8,
    ),
    row_since("braille", "routing_keys", SettingType::Bool, "true", 8),
    row_since("braille", "focus", SettingType::Bool, "true", 8),
    row_since("braille", "change", SettingType::Bool, "true", 8),
    row_since("braille", "extended_keys", SettingType::Bool, "false", 8),
    row_since(
        "braille",
        "verbosity",
        SettingType::Enum("\"brief\" or \"full\""),
        "\"brief\"",
        8,
    ),
    row_since("braille", "flash", SettingType::Bool, "true", 8),
    row_restart("sources", "accesskit", SettingType::Bool, "false", 9),
    row_restart("sources", "accesskit_socket", SettingType::Str, "\"\"", 9),
    row_restart(
        "sources",
        "prefer",
        SettingType::Enum(SourcePreference::NAMES),
        "\"atspi\"",
        9,
    ),
    row_restart("webbridge", "enabled", SettingType::Bool, "false", 14),
    row_restart(
        "experimental",
        "representation",
        SettingType::Bool,
        "true",
        10,
    ),
    row_restart("experimental", "related", SettingType::Bool, "true", 10),
    row_restart("experimental", "summaries", SettingType::Bool, "true", 10),
    row_restart("experimental", "map_surface", SettingType::Bool, "true", 10),
    row_restart(
        "experimental",
        "semantic_graph",
        SettingType::Bool,
        "true",
        11,
    ),
    row_restart(
        "experimental",
        "semantic_alternative",
        SettingType::Bool,
        "true",
        11,
    ),
    row_restart("experimental", "experience", SettingType::Bool, "true", 12),
    row_restart(
        "experimental",
        "experience_heuristics",
        SettingType::Bool,
        "true",
        12,
    ),
    row_restart(
        "experimental",
        "experience_model",
        SettingType::Bool,
        "true",
        12,
    ),
    row_restart(
        "experimental",
        "experience_map",
        SettingType::Bool,
        "true",
        12,
    ),
    row_restart(
        "experimental",
        "learned_weights",
        SettingType::Bool,
        "false",
        12,
    ),
];

/// Section names of the schema, for unknown-section detection.
pub fn sections() -> impl Iterator<Item = &'static str> {
    let mut last = "";
    SETTINGS.iter().filter_map(move |d| {
        if d.section == last {
            None
        } else {
            last = d.section;
            Some(d.section)
        }
    })
}

/// The full default configuration as TOML text (`gorca config defaults`).
pub fn defaults_toml() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "schema = {SCHEMA}");
    let mut section = "";
    for d in SETTINGS {
        if d.section != section {
            section = d.section;
            let _ = write!(out, "\n[{section}]\n");
        }
        let _ = writeln!(out, "{} = {}", d.key, d.default);
    }
    out
}

/// A catalog key component: lower-case ASCII letters/digits separated by `-`.
pub(crate) fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// The description of a key in English (from the catalog), if it has one.
pub fn describe(section: &str, key: &str) -> Option<&'static str> {
    let key = format!("settings-key-{}-{}-help", slug(section), slug(key));
    let id = gorca_i18n::MsgId::from_key(&key)?;
    Some(gorca_i18n::t_in(gorca_i18n::Lang::En, id))
}

fn type_text(t: SettingType) -> String {
    match t {
        SettingType::Bool => "true or false".to_owned(),
        SettingType::Int { min, max } => format!("integer {min} to {max}"),
        SettingType::Enum(names) => format!("one of {names}"),
        SettingType::Str => "string".to_owned(),
        SettingType::StrList => "list of strings".to_owned(),
        SettingType::Map(_) => "table of names to true or false".to_owned(),
    }
}

/// The complete configuration with every section and key at its default, one comment line per
/// key giving the description, type and allowed values (`gorca config print-default`). Built
/// from [`SETTINGS`], so it cannot drift from the schema.
pub fn defaults_toml_commented() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# gorca settings: every key at its default. Delete what you do not change.\n\
         # Keymap overrides go in [keymap.<context>] tables (see docs/config-reference.md).\n\
         schema = {SCHEMA}"
    );
    let mut section = "";
    for d in SETTINGS {
        if d.section != section {
            section = d.section;
            let _ = write!(out, "\n[{section}]\n");
        }
        let what = describe(d.section, d.key).unwrap_or("");
        let _ = writeln!(out, "# {what} ({})", type_text(d.ty));
        let _ = writeln!(out, "{} = {}", d.key, d.default);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_has_a_description_and_appears_in_the_commented_defaults() {
        let text = defaults_toml_commented();
        for d in SETTINGS {
            assert!(
                describe(d.section, d.key).is_some_and(|x| !x.is_empty()),
                "{} has no description",
                d.path()
            );
            assert!(
                text.contains(&format!("\n{} = {}\n", d.key, d.default)),
                "{} is missing",
                d.path()
            );
        }
        for s in sections() {
            assert!(text.contains(&format!("\n[{s}]\n")), "[{s}] is missing");
        }
        // The output is valid settings text with no problems.
        let l = crate::load(Some(&text), &crate::Presets::builtin());
        assert!(l.diags.is_empty(), "{:?}", l.diags);
        assert_eq!(l.settings, Settings::default());
    }

    #[test]
    fn language_comes_from_the_setting_then_the_locale_then_english() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            resolve_language("de", env(&[("LANG", "ru_RU.UTF-8")])),
            "de"
        );
        assert_eq!(resolve_language("", env(&[("LANG", "ru_RU.UTF-8")])), "ru");
        assert_eq!(
            resolve_language("", env(&[("LC_ALL", "C"), ("LANG", "uk_UA@x")])),
            "uk"
        );
        assert_eq!(
            resolve_language("", env(&[("LC_MESSAGES", "pt_BR"), ("LANG", "ru_RU")])),
            "pt"
        );
        assert_eq!(resolve_language("", env(&[("LANG", "C.UTF-8")])), "en");
        assert_eq!(resolve_language(" ", env(&[])), "en");
    }

    #[test]
    fn defaults_match_the_adr() {
        let s = Settings::default();
        assert_eq!(s.speech.rate, 50);
        assert_eq!(s.speech.volume, 100);
        assert!(s.echo.typed_characters);
        assert!(!s.echo.typed_words);
        assert_eq!(s.keyboard.modifiers, ["Insert", "KP_Insert", "Caps_Lock"]);
        assert_eq!(s.keyboard.multi_press_ms, 500);
        let b = &s.braille;
        assert!(b.enabled);
        assert_eq!(b.display_size, 0);
        assert_eq!(b.table, "auto");
        assert_eq!(b.computer_braille, gorca_braille::ComputerBraille::Auto);
        assert_eq!(b.dots, gorca_braille::DotsPolicy::Auto);
        assert_eq!(b.cursor, gorca_braille::CursorStyle::Dots78);
        assert_eq!(b.status_cells, gorca_braille::StatusCells::Off);
        assert!(b.routing_keys);
        assert!(b.focus);
        assert!(b.change);
        assert!(!b.extended_keys);
        assert_eq!(b.verbosity, gorca_braille::BrailleVerbosity::Brief);
        assert!(b.flash);
        assert!(s.report.braille);
        assert!(!s.sources.accesskit);
        assert_eq!(s.sources.accesskit_socket, "");
        assert_eq!(s.sources.prefer, SourcePreference::Atspi);
        assert!(s.report.synthetic_structure);
        assert!(!s.webbridge.enabled);
        assert!(s.plugins.enabled && s.plugins.synthetic);
        assert_eq!(s.plugins.scheduler, PluginScheduler::Labels);
        assert!(s.vactions.enabled && s.vactions.pointer);
        let e = &s.experimental;
        assert!(
            e.representation
                && e.related
                && e.summaries
                && e.map_surface
                && e.semantic_graph
                && e.semantic_alternative
                && e.experience
                && e.experience_heuristics
                && e.experience_model
                && e.experience_map
        );
        assert!(!e.learned_weights);
        assert!(e.map_surface_effective());
        assert!(e.related_v2_effective());
        assert!(e.summaries_effective());
        assert!(e.experience_map_effective());
        assert!(!e.learned_weights_effective(true));
    }

    #[test]
    fn braille_settings_build_the_service_config() {
        let b = BrailleSettings {
            table: "en=en-us-g2.ctb, ru-litbrl.ctb".to_owned(),
            display_size: 999,
            ..Default::default()
        };
        let (cfg, issues) = b.to_config("ru");
        assert!(issues.is_empty());
        assert_eq!(cfg.ui_lang.as_str(), "ru");
        assert_eq!(
            cfg.table.entries().get("en").map(String::as_str),
            Some("en-us-g2.ctb")
        );
        assert_eq!(
            cfg.table.entries().get("ru").map(String::as_str),
            Some("ru-litbrl.ctb")
        );
        assert_eq!(cfg.display_size, gorca_braille::config::MAX_DISPLAY_SIZE);
        let (_, issues) = BrailleSettings {
            table: "en=../etc/passwd".to_owned(),
            ..BrailleSettings::default()
        }
        .to_config("en");
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn overlay_applies_and_drops_changed_keys() {
        let base = Settings::default();
        let o = Overlay {
            rate: Some(60),
            typed_words: Some(true),
            ..Overlay::default()
        };
        let eff = o.apply(&base);
        assert_eq!(eff.speech.rate, 60);
        assert!(eff.echo.typed_words);

        // The file edit changes the rate only: the rate entry goes, the toggle stays (HR-4).
        let mut new = base.clone();
        new.speech.rate = 40;
        let mut o2 = o.clone();
        o2.drop_changed(&base, &new);
        assert_eq!(o2.rate, None);
        assert_eq!(o2.typed_words, Some(true));
        assert!(Overlay::default().is_empty());
        assert!(!o2.is_empty());
    }

    #[test]
    fn every_section_is_classified_explicitly_and_unknown_ones_are_denied() {
        // The ADR section 2.3 table, one entry per section of SETTINGS. A new section fails
        // here until it is classified on purpose.
        let known = [
            "keyboard",
            "keymap",
            "speech",
            "echo",
            "editing",
            "text",
            "browse",
            "report",
            "review",
            "terminal",
            "plugins",
            "vactions",
            "mouse",
            "verbosity",
            "profiles",
            "sounds",
            "extensions",
            "security",
            "braille",
            "sources",
            "webbridge",
            "experimental",
        ];
        assert_eq!(sections().collect::<Vec<_>>(), known);
        for d in SETTINGS {
            assert!(known.contains(&d.section), "{} is unclassified", d.path());
        }
        let (scope, vendor, privacy) = classify("sources", "anything");
        assert_eq!(scope, KeyScope::Base);
        assert!(!vendor && privacy, "unknown sections are not row-settable");
        let (scope, vendor, _) = classify("general", "sleep");
        assert!(scope == KeyScope::Base && !vendor);
        assert_eq!(
            classify("text", "caret_edge_ms"),
            (KeyScope::Focus, true, false)
        );
        assert_eq!(
            classify("verbosity", "level"),
            (KeyScope::Focus, true, false)
        );
        assert_eq!(
            classify("speech", "dictionaries"),
            (KeyScope::Base, false, false)
        );
        assert_eq!(
            classify("sounds", "enabled"),
            (KeyScope::Base, false, false)
        );
        for key in ["mode", "error", "lock_keys"] {
            assert_eq!(
                classify("sounds", key),
                (KeyScope::Focus, true, false),
                "sounds.{key}"
            );
        }
        assert_eq!(
            classify("vactions", "enabled"),
            (KeyScope::Base, false, false)
        );
        assert_eq!(
            classify("vactions", "pointer"),
            (KeyScope::Base, false, false)
        );
        assert_eq!(
            classify("text", "tab_width"),
            (KeyScope::Focus, true, false)
        );
        for key in ["indentation", "progress", "braille"] {
            assert_eq!(
                classify("report", key),
                (KeyScope::Focus, true, false),
                "report.{key}"
            );
        }
        for key in [
            "enabled",
            "display_size",
            "dots",
            "status_cells",
            "routing_keys",
            "extended_keys",
        ] {
            assert_eq!(
                classify("braille", key),
                (KeyScope::Base, false, false),
                "braille.{key}"
            );
        }
        for key in [
            "table",
            "computer_braille",
            "cursor",
            "focus",
            "change",
            "verbosity",
            "flash",
        ] {
            assert_eq!(
                classify("braille", key),
                (KeyScope::Focus, true, false),
                "braille.{key}"
            );
        }
    }

    #[test]
    fn defaults_table_lists_every_section_once() {
        let s: Vec<_> = sections().collect();
        assert_eq!(
            s,
            [
                "keyboard",
                "keymap",
                "speech",
                "echo",
                "editing",
                "text",
                "browse",
                "report",
                "review",
                "terminal",
                "plugins",
                "vactions",
                "mouse",
                "verbosity",
                "profiles",
                "sounds",
                "extensions",
                "security",
                "braille",
                "sources",
                "webbridge",
                "experimental"
            ]
        );
        let text = defaults_toml();
        assert!(text.starts_with("schema = 14\n"));
        assert!(text.contains("[speech]\nrate = 50\n"));
    }

    #[test]
    fn restart_report_cycles_and_parses() {
        assert_eq!(RestartReport::default(), RestartReport::Once);
        assert_eq!(RestartReport::Off.cycled(), RestartReport::Once);
        assert_eq!(RestartReport::Once.cycled(), RestartReport::Always);
        assert_eq!(RestartReport::Always.cycled(), RestartReport::Off);
        for v in [
            RestartReport::Off,
            RestartReport::Once,
            RestartReport::Always,
        ] {
            assert_eq!(RestartReport::parse(v.name()), Some(v));
        }
        assert_eq!(RestartReport::parse("sometimes"), None);
    }

    #[test]
    fn verbosity_cycles() {
        assert_eq!(Verbosity::Brief.next(), Verbosity::Normal);
        assert_eq!(Verbosity::Verbose.next(), Verbosity::Brief);
    }
}
