// SPDX-License-Identifier: GPL-3.0-or-later
//! Messages and state of the command layer: settings snapshots from the config task, notices
//! from the input source, and the requests the Reader sends back out (ADR-0005 6, 7.6).

use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use gorca_config::control::TriggerSpec;
use gorca_config::profiles::{BuiltLayers, Effective, ProfileKey, ProfileSnapshot, SavePlan};
use gorca_config::{Overlay, Settings, Value};
use gorca_input_api::LaneLinks;
use gorca_model::{NodeKey, Utterance};
use gorca_output_api::CueId;

use crate::mode::{ModeKeys, ModeMsg};

/// Why a configuration snapshot was published.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LoadCause {
    /// First load at startup.
    Startup,
    /// The file changed on disk (inotify).
    FileChanged,
    /// `settings.reload`: revert to the saved file, dropping runtime changes.
    Explicit,
    /// Our own `settings.save` was written; the overlay is now part of the file.
    Saved,
    /// The desktop's keyboard layouts changed (K-8b): the same settings, new grab keysyms. Silent
    /// and the runtime overlay is kept.
    Layouts,
    /// Our own Control1 content edit (keymap, dictionary, symbol) was written and published:
    /// silent (CTL-4), the runtime overlay and a pending Control1 save are kept.
    ContentEdit,
}

/// A validated configuration, ready for the Reader. Built by the daemon's config task.
#[derive(Clone, Debug)]
pub struct LoadedSettings {
    pub cause: LoadCause,
    pub settings: Settings,
    pub hash: u64,
    /// Rendered diagnostics, one sentence each (`settings.report_problems`).
    pub problems: Vec<Arc<str>>,
    /// Hash of the diagnostic set: spoken once per distinct set (CV-2).
    pub problems_hash: u64,
    pub newer_schema: bool,
    /// Keys the grab sets are built from, with Caps Lock already dropped if it switches layouts.
    pub mode_keys: ModeKeys,
    /// Caps Lock was dropped as a gorca key: announce it once.
    pub caps_lock_dropped: bool,
    pub clock_24h: bool,
    /// The compiled profiles and the layers under them (ADR-0016). `None`: this load has no
    /// profile data (tests, a Reader without a profile directory): edits use the overlay.
    pub profiles: Option<Arc<BuiltLayers>>,
    /// User input profiles (`[[input.profile]]`, ADR-0032 UP-6): the lookup map of the snapshot.
    pub input_profiles: gorca_config::InputProfiles,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveResult {
    Saved,
    /// HR-5: the file changed on disk since it was loaded.
    FileChanged,
    /// SV-3: the file is from a newer gorca.
    NewerSchema,
    Failed,
    /// The committing write did not finish in time: it may have landed. A caller must not
    /// report it as nothing saved or blindly retry without checking the file.
    OutcomeUnknown,
}

/// What the focus looks like to the profile triggers, owned so it can cross to the config task.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProfileFocus {
    pub app: Option<Arc<str>>,
    pub contexts: gorca_config::profiles::ContextSet,
    /// Host of the focused document (never the whole address, PC-5).
    pub host: Option<Arc<str>>,
    /// Path of the focused document's address, when known.
    pub path: Option<Arc<str>>,
}

impl ProfileFocus {
    /// The trigger facts of this focus.
    pub fn facts(&self) -> gorca_config::profiles::FocusFacts<'_> {
        gorca_config::profiles::FocusFacts {
            app: self
                .app
                .as_deref()
                .map(|name| gorca_config::profiles::AppFacts {
                    name,
                    exe: None,
                    desktop_id: None,
                }),
            window: None,
            contexts: self.contexts,
            site: self
                .host
                .as_deref()
                .map(|host| gorca_config::profiles::SiteFacts {
                    host,
                    path: self.path.as_deref(),
                }),
        }
    }
}

/// Which write a profile save asks for.
#[derive(Clone, Debug)]
pub enum SaveKind {
    /// `settings.save`: every dirty delta to its own file (PE-5).
    All,
    /// `profiles.save_global` (PE-4): the touched keys of `profile_id` move to the global file.
    Global {
        profile_id: String,
        focus: ProfileFocus,
    },
    /// Second press of `profiles.save_global`: these keys also leave every other profile.
    Everywhere {
        keys: Vec<gorca_config::profiles::KeyRef>,
        except: String,
    },
}

/// A request to write profile files, planned and performed by the config task.
#[derive(Clone, Debug)]
pub struct SaveProfiles {
    /// Echoed in the answer: the Reader drops answers it no longer waits for (R-1).
    pub id: u64,
    /// The Reader's snapshot at the moment of the request.
    pub snapshot: Arc<ProfileSnapshot>,
    pub kind: SaveKind,
}

/// A request to write one `[[input.profile]]` edit (ADR-0032 UP-3, UP-6): the config task writes
/// it at once with the shared writer and lock and answers with [`SettingsMsg::InputProfileSaved`].
#[derive(Clone, Debug)]
pub struct SaveInputProfile {
    /// Echoed in the answer: the Reader drops an answer it no longer waits for.
    pub id: u64,
    pub edit: gorca_config::InputProfileEdit,
}

/// How far an input profile write got (ADR-0032 UP-6).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InputProfileOutcome {
    Written,
    /// HR-5: the settings file changed on disk since it was loaded.
    FileChanged,
    /// SV-3: the file is from a newer gorca.
    NewerSchema,
    Failed,
    /// The committing write did not finish in time: it may have landed.
    OutcomeUnknown,
}

/// The config task's answer to a [`SaveInputProfile`] request.
#[derive(Clone, Debug)]
pub struct InputProfileSaved {
    pub id: u64,
    pub outcome: InputProfileOutcome,
    /// The new lookup map after a successful write.
    pub profiles: Option<gorca_config::InputProfiles>,
}

/// Fold the keys one step away from the focus, off the Reader (ADR-0016 SW-2).
#[derive(Clone, Debug)]
pub struct PrewarmRequest {
    pub snapshot: Arc<ProfileSnapshot>,
    pub focus: ProfileFocus,
}

/// Folded settings for keys the Reader may need next, tagged with the generation they were
/// folded from; the Reader drops entries of an older generation.
#[derive(Clone, Debug)]
pub struct PrewarmEntries {
    pub generation: u64,
    pub entries: Vec<(ProfileKey, Arc<Effective>)>,
}

/// How far a profile save got.
#[derive(Clone, Debug)]
pub enum ProfileSaveOutcome {
    /// The first `done` of `total` writes landed.
    Written { done: usize, total: usize },
    /// The plan was refused; nothing was written.
    Refused(gorca_config::profiles::SaveRefusal),
    /// The settings file is from a newer gorca (SV-3).
    NewerSchema,
    /// A write failed after `done` writes.
    Failed { done: usize },
    /// A committing write did not finish in time after `done` writes: it may have landed.
    OutcomeUnknown { done: usize },
}

/// The config task's answer to a [`SaveProfiles`] request.
#[derive(Clone, Debug)]
pub struct ProfilesSaved {
    /// The id of the request this answers.
    pub id: u64,
    pub plan: Option<Arc<SavePlan>>,
    pub outcome: ProfileSaveOutcome,
    pub kind: SaveKind,
}

#[derive(Clone, Debug)]
pub enum SettingsMsg {
    Loaded(Arc<LoadedSettings>),
    /// The result of a profile save; the Reader completes its snapshot with what was written.
    ProfilesSaved(Arc<ProfilesSaved>),
    /// Folded settings for the keys one step from the focus (SW-2).
    Prewarm(Arc<PrewarmEntries>),
    /// The outcome of `settings.save`. On success the new file contents follow as `Loaded`
    /// with [`LoadCause::Saved`].
    SaveResult(SaveResult),
    /// The answer to `input.profile_toggle` writing `[[input.profile]]` (ADR-0032 UP-3).
    InputProfileSaved(Arc<InputProfileSaved>),
    /// The compiled dictionary and symbol snapshot (ADR-0017 PI-3): swapped in one step.
    Text(Arc<gorca_speech::TextSnapshot>),
}

/// Events from the keyboard source, for the user (ADR-0005 8.2, ADR-0001 7.3).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InputNotice {
    /// Orca (or another reader) owns the keyboard monitor: commands are unavailable.
    HeldByOtherScreenReader,
    /// The keyboard monitor was lost (shell restart, name loss). Retrying.
    Lost,
    /// The monitor is authorised again and the grabs are restored.
    Restored,
    /// `WatchKeyboard` was refused or timed out.
    Unavailable,
    /// The Mutter replica predicts that this grabbed modifier (keysym) is stuck in Mutter 48.7's
    /// `grabbed_keypresses` after a long hold, so every key is swallowed. Nothing heals it
    /// without input injection except one tap of the modifier. Sent once per episode.
    ModifierStuck(u32),
}

/// Everything the Reader receives that is neither a key, a focus event nor a query reply.
#[derive(Clone, Debug)]
pub enum ControlMsg {
    Mode(ModeMsg),
    Settings(SettingsMsg),
    Input(InputNotice),
    /// Pointer availability and `mouse.enabled` (ADR-0025): moves the keypad-chord gate.
    Pointer(super::pointer_gate::PointerMsg),
    /// The answer to a pointer request (ADR-0025 EX-1).
    PointerReply(super::pointer_req::PointerReply),
    /// What the backend says the user must do to get pointer permission.
    PointerHint(Arc<str>),
    /// The outcome of a diagnostics bundle requested by `session.save_diagnostics`.
    Diagnostics(DiagNotice),
    /// The reader lane restarted after a panic (ADR-0001 section 6.5): say "gorca restarted".
    ReaderRestart,
    /// A control request from `org.gorca.Control1` (ADR-0011 §2.1): settings/profile edits,
    /// save/revert/reload, voice preview. Answered through a bounded reply channel.
    Control(Box<ControlRequest>),
    /// A notice from the plugin runtime (ADR-0031 §2.3.2): add-on found, changed, incompatible,
    /// or the trust file unusable.
    Plugin(PluginNotice),
    /// An answer to an onboarding persistence or Orca import request (ADR-0012 §2.9).
    Onboarding(crate::onboarding::OnboardingNotice),
}

/// A request from the Control1 boundary to the Reader. S-2 defines and sends it; S-3 implements
/// the receiving side (for now the Reader answers `Unavailable`).
#[derive(Clone, Debug)]
pub struct ControlRequest {
    pub op: ControlOp,
    pub reply: gorca_rt::mpsc::Sender<ControlReply>,
}

/// The operations Control1 forwards to the Reader (ADR-0011 §2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlOp {
    Save,
    Revert,
    Reload,
    Set {
        target: String,
        key: String,
        value: Value,
    },
    Reset {
        target: String,
        key: String,
    },
    CreateProfile {
        name: String,
        triggers: Vec<TriggerSpec>,
    },
    RenameProfile {
        id: String,
        name: String,
    },
    DeleteProfile {
        id: String,
    },
    SetEnabled {
        id: String,
        on: bool,
    },
    SetPin {
        app: String,
        pin: String,
    },
    PreviewVoice {
        voice: String,
        text: String,
    },
    PlayCue {
        cue: CueId,
    },
    /// Replace the session's temporary dictionary layer (Control1 `Dictionaries.*` on
    /// `temporary`); empty clears it. Never written to a file.
    TempRules(Vec<gorca_speech::dict::Rule>),
}

/// The Reader's answer to a [`ControlRequest`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlReply {
    Unavailable,
    /// A save, revert or reload is already in flight, or the reader is not in a state to serve
    /// the request: the daemon maps this to `Error.Busy` (ADR-0011 §2.9).
    Busy,
    Diags(Vec<ControlWireDiag>),
    ProfileCreated {
        id: String,
        diags: Vec<ControlWireDiag>,
    },
}

/// A diagnostic rendered for the Control1 wire (`code, severity, path, message`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlWireDiag {
    pub code: String,
    pub severity: String,
    pub path: String,
    pub message: String,
}

/// The answer to `session.save_diagnostics`, spoken by the Reader under `report.diagnostics`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiagNotice {
    Saved(Arc<str>),
    Failed,
}

/// Notices of the local third-party add-ons (ADR-0031 §2.3.2). The `report.addon_*` fields
/// silence them; silencing a notice never changes behaviour, and the unusable trust file notice
/// is security text that is always spoken.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginNotice {
    /// The trust file failed its safety check: every third-party add-on is off (TR-2).
    TrustFileUnusable,
    /// A valid package was found with no trust record.
    AddonFound {
        /// The manifest display name (ASCII identity, MV-6).
        name: Arc<str>,
    },
    /// A trusted package's bytes changed since it was trusted and it was stopped.
    AddonChanged {
        /// The manifest display name (ASCII identity, MV-6).
        name: Arc<str>,
    },
    /// A trusted package's component does not link against this gorca.
    AddonIncompatible {
        /// The manifest display name (ASCII identity, MV-6).
        name: Arc<str>,
    },
}

/// Notices from supervisor state, spoken once after the startup settings load when their
/// `report.*` field allows it (ADR-0013 section 2.7).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StartupNotice {
    /// The previous run ended uncleanly (`unclean`); `report_written` says whether a crash
    /// report exists for it (ADR-0013 section 2.2).
    Restart { unclean: bool, report_written: bool },
    /// Started in safe mode: extensions, add-ons and user settings are off.
    SafeMode,
}

/// Requests from the Reader to the daemon that are not configuration queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DaemonRequest {
    /// Write a diagnostics bundle and answer with [`ControlMsg::Diagnostics`].
    SaveDiagnostics,
    /// Clear the safe-mode marker and ask the daemon to exit 75 (clean restart).
    LeaveSafeMode,
    /// Quit gorca cleanly (`gorca.quit`): stop the reader and let the daemon exit 0.
    Quit,
    /// Open (or raise) the settings window (`settings.open`, ADR-0011 §2.7).
    OpenSettings,
    /// Persist onboarding state or run the read-only Orca import (ADR-0012 §2.9).
    Onboarding(crate::onboarding::OnboardingRequest),
}

/// Voice parameters, 0 to 100 (ADR-0005 6.2). Backends map them to their own ranges.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VoiceLevels {
    pub rate: u8,
    pub pitch: u8,
    pub volume: u8,
}

/// What a capital letter spoken alone gets besides its text (`speech.caps`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CapitalLevels {
    /// Pitch change in percent of the pitch range, 0 when the pitch is not asked for.
    pub pitch_percent: u8,
    /// A sound icon before the letter.
    pub cue: bool,
}

/// Speech control, ordered with utterances (ADR-0005 6.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpeechCtl {
    SetParams(VoiceLevels),
    SetCapitals(CapitalLevels),
    Pause,
    Resume,
    /// `speech.mode_cycle`: drop new utterances while muted.
    Mute(bool),
}

/// Requests to the daemon's config task.
#[derive(Clone, Debug)]
pub enum ConfigRequest {
    /// Reload the file now; runtime changes are discarded.
    Reload,
    /// Merge these runtime changes into the file.
    Save(Overlay),
    /// Write profile files (ADR-0016 PE-5, PE-4); the answer is [`SettingsMsg::ProfilesSaved`].
    SaveProfiles(Box<SaveProfiles>),
    /// Write one `[[input.profile]]` edit (ADR-0032 UP-6); answered by
    /// [`SettingsMsg::InputProfileSaved`].
    SaveInputProfile(Box<SaveInputProfile>),
    /// Fold the keys one step from the focus (SW-2); the answer is [`SettingsMsg::Prewarm`].
    Prewarm(Box<PrewarmRequest>),
}

/// The voice parameter the ring currently selects.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Ring {
    Rate,
    Pitch,
    Volume,
}

impl Ring {
    pub(crate) fn next(self) -> Self {
        match self {
            Ring::Rate => Ring::Pitch,
            Ring::Pitch => Ring::Volume,
            Ring::Volume => Ring::Rate,
        }
    }

    pub(crate) fn prev(self) -> Self {
        match self {
            Ring::Rate => Ring::Volume,
            Ring::Pitch => Ring::Rate,
            Ring::Volume => Ring::Pitch,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Ring::Rate => gorca_i18n::t(gorca_i18n::MsgId::RingRate),
            Ring::Pitch => gorca_i18n::t(gorca_i18n::MsgId::RingPitch),
            Ring::Volume => gorca_i18n::t(gorca_i18n::MsgId::RingVolume),
        }
    }
}

/// An answer that needs one Interactive fetch of the focused node (CR-3).
#[derive(Copy, Clone, Debug)]
pub(crate) struct PendingInfo {
    pub kind: PendingKind,
    pub node: NodeKey,
    pub repeat: u8,
    pub epoch: gorca_model::Epoch,
    /// `node` is the window itself, fetched fresh for `info.window_title`: the mirror's copy of
    /// a window name can be as old as the last event that named it (a page changes its title
    /// without the frame announcing it).
    pub window: bool,
    /// Parent links followed by fetch so far to reach the window of `info.window_title` when
    /// the mirror's ancestry stops short of it (see `Reader::answer_or_refetch`).
    pub hops: u8,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum PendingKind {
    WhereAmI,
    WindowTitle,
    NodeInfo,
    /// `info.caret_where` needed the focused node's bounds it lacked in the mirror.
    CaretWhere,
    FocusShortcut,
    LinkDestination,
    Details,
}

/// Wall-clock access for `info.time_date`; a trait so tests are deterministic.
pub trait WallClock: Send + Sync + std::fmt::Debug + 'static {
    fn now(&self) -> LocalTime;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LocalTime {
    pub year: i32,
    /// 1 to 12.
    pub month: u8,
    pub day: u8,
    /// 0 = Monday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
}

/// The system clock in the local time zone.
#[derive(Debug, Default)]
pub struct SystemWallClock;

impl WallClock for SystemWallClock {
    fn now(&self) -> LocalTime {
        use chrono::{Datelike, Timelike};
        let n = chrono::Local::now();
        LocalTime {
            year: n.year(),
            month: u8::try_from(n.month()).unwrap_or(1),
            day: u8::try_from(n.day()).unwrap_or(1),
            weekday: u8::try_from(n.weekday().num_days_from_monday()).unwrap_or(0),
            hour: u8::try_from(n.hour()).unwrap_or(0),
            minute: u8::try_from(n.minute()).unwrap_or(0),
        }
    }
}

/// Reader-owned command state: settings (file plus overlay), speech toggles, notices already
/// told, the last spoken text.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct CmdState {
    pub file: Settings,
    pub file_hash: u64,
    pub overlay: Overlay,
    pub effective: Arc<Settings>,
    pub published: Option<Arc<ArcSwap<Settings>>>,
    /// The profile stack (ADR-0016), once the config task delivered one.
    pub profiles: Option<super::profiles::ProfileRuntime>,
    /// Where the runtime publishes its snapshot (tests leave it unset).
    pub profile_cell: Option<Arc<gorca_config::profiles::ProfileCell>>,
    pub problems: Vec<Arc<str>>,
    pub problems_hash: u64,
    pub newer_schema: bool,
    pub clock_24h: bool,
    pub ring: Ring,
    pub speech_on: bool,
    pub paused: bool,
    pub last_spoken: Option<Utterance>,
    /// The node in focus when `last_spoken` was remembered: what `debug.explain_last` reads the
    /// fused entry of.
    pub last_spoken_node: Option<gorca_model::NodeKey>,
    pub pending: Option<PendingInfo>,
    /// The last window title that was read, with the application it belongs to: the answer
    /// when a later read finds no window at all (a chain with a gap, a fetch that failed).
    pub last_title: Option<(gorca_model::AppId, String)>,
    pub pass_deadline: Option<Instant>,
    /// When the first `gorca.quit` press stops waiting for its confirmation, independent of
    /// the input lane's multi-press window (which is shorter than the spoken prompt).
    pub quit_deadline: Option<Instant>,
    pub links: Option<Arc<LaneLinks>>,
    pub clock: Arc<dyn WallClock>,
    /// Voice levels last sent to the speech lane.
    pub sent_levels: Option<VoiceLevels>,
    /// Capital-letter effects last sent to the speech lane.
    pub sent_capitals: Option<CapitalLevels>,
    pub told_held: bool,
    pub told_lost: bool,
    pub told_caps: bool,
    pub told_unavailable: bool,
    /// Ambiguous command chords answered with "again" (never executed).
    pub ambiguous_cues: u64,
    /// F0 quick wins: lock keys, speech history, sleep mode.
    pub quick: crate::quick::QuickState,
    /// When the keypad mouse chords are grabbed (ADR-0025 RG-5).
    pub pointer: super::pointer_gate::PointerGate,
    /// Drag locks (ADR-0025 2.6).
    pub holds: super::mouse::Holds,
    /// The backend's permission hint (spoken with the "not granted" message).
    pub pointer_hint: Option<Arc<str>>,
    pub ptr_next: u64,
    pub ptr_pending: std::collections::HashMap<super::pointer_req::PtrReqId, super::mouse::Pending>,
    /// Pending doc item click awaiting a pre-dispatch pointer fallback (ADR-0040 §2.8).
    pub doc_click_pending: Option<super::mouse::DocClickPending>,
    /// User input profiles of the published settings snapshot (ADR-0032 UP-6): one hash lookup
    /// per focus change.
    pub input_profiles: gorca_config::InputProfiles,
    /// Session overrides: pin-focus profile keys whose pin was suspended with `gorca+Space`
    /// (ADR-0032 UP-4). Reader state, never written.
    pub input_suspended: std::collections::HashSet<gorca_config::ProfileKey>,
    /// The effective pin state of the last message: what the grab set and the web mode follow.
    pub input_pin_active: bool,
    pub input_addon_off: bool,
    pub input_pin_key: Option<gorca_config::ProfileKey>,
    /// The pinned scope last announced with `report.input_profile` (UP-8): one cue per entry.
    pub input_announced_pin: Option<gorca_config::ProfileKey>,
    /// The pending toggle write and its confirmation feedback.
    pub input_profile_pending: Option<super::input_profile::PendingInputProfile>,
    /// Request id of the toggle writes.
    pub input_profile_seq: u64,
    /// Safe mode: input profiles are off.
    pub input_profiles_off: bool,
    /// The dictionary and symbol snapshot from the config task (ADR-0017 PI-2); `None` keeps
    /// the shipped-only path (`TextRuntime::default()` / no dictionaries).
    pub text_snapshot: Option<Arc<gorca_speech::TextSnapshot>>,
    /// The session's D1 temporary dictionary layer (engine and tests; no file).
    pub text_temp: Option<Arc<gorca_speech::dict::CompiledLayer>>,
    /// The cached runtime handed to `VerbalizeOpts`: rebuilt on settings, focus, profile and
    /// snapshot changes (one `Arc` clone per utterance).
    pub text_runtime: Option<Arc<gorca_speech::TextRuntime>>,
    pub text_runtime_dirty: bool,
    /// Utterance ids that must never reach a speech viewer (ADR-0011 §2.6).
    pub viewer_gate: Arc<crate::viewer::ViewerGate>,
}

impl CmdState {
    pub(crate) fn new() -> Self {
        let file = Settings::default();
        Self {
            pointer: super::pointer_gate::PointerGate::new(),
            holds: super::mouse::Holds::default(),
            pointer_hint: None,
            ptr_next: 0,
            ptr_pending: std::collections::HashMap::new(),
            doc_click_pending: None,
            effective: Arc::new(file.clone()),
            file,
            file_hash: 0,
            overlay: Overlay::default(),
            published: None,
            profiles: None,
            profile_cell: None,
            problems: Vec::new(),
            problems_hash: 0,
            newer_schema: false,
            clock_24h: true,
            ring: Ring::Rate,
            speech_on: true,
            paused: false,
            last_spoken: None,
            last_spoken_node: None,
            pending: None,
            last_title: None,
            pass_deadline: None,
            quit_deadline: None,
            links: None,
            clock: Arc::new(SystemWallClock),
            // The speech service starts at its own defaults, which are the schema defaults: only
            // a different value needs to be sent.
            sent_levels: Some(VoiceLevels {
                rate: 50,
                pitch: 50,
                volume: 100,
            }),
            // The lane starts with +30 on the pitch and no sound (the `speech.caps` default).
            sent_capitals: Some(CapitalLevels {
                pitch_percent: 30,
                cue: false,
            }),
            told_held: false,
            told_lost: false,
            told_caps: false,
            told_unavailable: false,
            ambiguous_cues: 0,
            quick: crate::quick::QuickState::default(),
            input_profiles: gorca_config::InputProfiles::new(),
            input_suspended: std::collections::HashSet::new(),
            input_pin_active: false,
            input_addon_off: false,
            input_pin_key: None,
            input_announced_pin: None,
            input_profile_pending: None,
            input_profile_seq: 0,
            input_profiles_off: false,
            text_snapshot: None,
            text_temp: None,
            text_runtime: None,
            text_runtime_dirty: false,
            viewer_gate: Arc::new(crate::viewer::ViewerGate::new()),
        }
    }

    pub(crate) fn levels(&self) -> VoiceLevels {
        let s = &self.effective.speech;
        VoiceLevels {
            rate: s.rate,
            pitch: s.pitch,
            volume: s.volume,
        }
    }

    pub(crate) fn capital_levels(&self) -> CapitalLevels {
        let s = &self.effective.speech;
        CapitalLevels {
            pitch_percent: if s.caps.pitch { s.caps_pitch_change } else { 0 },
            cue: s.caps.sound,
        }
    }

    /// Recompute the effective snapshot and publish it (one `Arc` allocation per change).
    pub(crate) fn republish(&mut self) {
        self.effective = match &mut self.profiles {
            Some(rt) => rt.settings(),
            None => Arc::new(self.overlay.apply(&self.file)),
        };
        if let Some(p) = &self.published {
            p.store(Arc::clone(&self.effective));
        }
    }
}
