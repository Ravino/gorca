// SPDX-License-Identifier: GPL-3.0-or-later
//! gorca settings and keymaps as data (ADR-0005 section 7).
//!
//! Pure: no tokio, no I/O, no XKB, no dependency on `gorca-core`. The daemon reads the file,
//! watches it, and publishes the result; this crate turns text into validated values and back.
//!
//! - [`load`] never fails and never panics: every problem becomes a [`Diag`] and the affected
//!   key keeps its default (CV-1, 7.4).
//! - [`save`] merges runtime changes ([`Overlay`]) into the original text, keeping comments.
//! - [`ResolvedKeymap`] holds chords and command **names** per context, layered as built-in
//!   preset, then the user file (KC-1 to KC-6). Mapping names to commands is `gorca-core`'s job.
//! - [`SecuritySettings`] holds the X-5 sensitive-app denylist under the documented
//!   `security.sensitive_apps` key (also `sensitive-app` glob patterns matched by
//!   [`SensitiveMatcher`] against name, toolkit and executable; empty list disables it).

pub mod control;
mod diag;
pub mod glob;
pub mod input_profile;
mod keymap;
mod load;
mod patch;
mod presets;
pub mod profiles;
mod save;
pub mod sensitive;
mod settings;

pub use diag::{Diag, DiagMsg, Severity, diags_hash, did_you_mean, fnv1a};
pub use input_profile::{
    InputMode, InputProfiles, MAX_APP_KEY_BYTES, ParsedUrl, ProfileKey, app_key, app_key_owned,
    parse_origin, parse_url,
};
pub use keymap::{Binding, ChordMods, ChordSpec, ContextName, ResolvedKeymap};
pub use load::{Loaded, MAX_FILE_BYTES, load};
pub use patch::{KeyId, SettingsPatch, Value, get_value, is_default, set_value};
pub use presets::Presets;
pub use save::{InputProfileEdit, SaveError, SaveResult, edit_input_profiles, save};
pub use sensitive::{DEFAULT_SENSITIVE_APPS, SensitiveMatcher};
pub use settings::{
    ActionsHint, AddonKeysReport, Apply, Backend, BoundaryMode, BrailleSettings, Caps,
    Confirmations, DestructiveWarning, EchoSettings, EditingSettings, ExperimentalSettings,
    IfCoveredPolicy, IndentationReport, InputProfileReport, InterruptPolicy, ItemClick, KeyScope,
    KeyboardSettings, Layout, ModeDefault, MouseSettings, Overlay, PluginIdleLease,
    PluginPlacement, PluginScheduler, PluginsSettings, PositionReport, Preset, ProfilesSettings,
    ProgressReport, Punct, ReportSettings, RestartReport, ReviewSettings, SCHEMA, SETTINGS,
    SecuritySettings, SelectionModel, SettingDef, SettingType, Settings, SoundMode, SoundSettings,
    SourcePreference, SourcesSettings, SpeechSettings, TextSettings, Verbosity, VerbositySettings,
    WebBridgeSettings, WordLevel, defaults_toml, defaults_toml_commented, resolve_language,
    sections, socket_path_problem,
};
