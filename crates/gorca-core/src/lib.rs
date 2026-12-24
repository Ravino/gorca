// SPDX-License-Identifier: GPL-3.0-or-later
//! gorca core: Reader, app actors, doc actors, Focus/Mode/Health state machines, presenter.
//!
//! Responsibility (ADR-0001 sections 3, 6, 7 and 11): "Reader, app actors, doc actors,
//! Focus/Mode SMs, presenter, `PresentJob`". The core is **connector-neutral and
//! backend-neutral**: it knows only the `-api` crates.
//!
//! > "The core never depends on connector crates. ... `gorca-core` must not depend on any
//! > `gorca-connector-*`, `gorca-speech-*`, `gorca-input-*` (except `-api`) or `gorca-ext-host`.
//! > Only `gorca-daemon` wires concrete implementations."  (section 11, rule 3)
//! > "Reader: ... never awaits. It reads mirrors lock-free and sends queries as messages. Its
//! > per-message work is bounded and O(1) or O(log n)."  (section 2, item 5)
//!
//! State machines are `enum`s with an exhaustive `match` and no wildcard arm, each a pure
//! `step(self, msg, ..) -> (Self, effects)` (section 7). They are unit-tested table by table.
//!
//! Phase 0 contents: [`FocusState`], [`Mode`], [`AppHealth`] with their tables; the hot-path
//! presenter; the [`Reader`] message handler with a biased [`ReaderInbox`]; [`AppActor`] and
//! [`DocActor`] pump functions; the lock-free [`MirrorDirectory`]. TBD (later phases): the lane
//! threads and their wake-up mechanism (bake-off B-5, MB-2), extension hook dispatch, the full
//! mode table (`docs/design/modes.md`, open item), `PresentJob` execution on `cpu`, the watchdog
//! wiring, and the supervisor restart loop.
//!
//! Allowed dependencies: `gorca-model`, `gorca-rt`, `gorca-ingress`, `gorca-mirror`,
//! `gorca-connector-api`, `gorca-doc-source-api`, `gorca-doc`, `gorca-output-api`,
//! `gorca-input-api`, `gorca-speech`. Forbidden, even transitively: `atspi*`, `zbus*`,
//! `accesskit*`, `wayland-*`, `wasmtime*`, libei bindings.
#![deny(clippy::wildcard_enum_match_arm)]

mod app_actor;
mod browse;
mod builtin_ext;
pub mod chooser;
mod clipboard;
mod commands;
mod directory;
mod doc_actor;
mod doc_registry;
pub mod experience;
mod ext;
mod fact_runtime;
mod feedback;
pub mod find;
mod focus;
mod health;
pub mod hints;
pub mod map;
mod mode;
mod nodekind;
pub mod onboarding;
pub mod plugin_port;
mod present;
mod progress;
pub mod prompt;
mod quick;
mod reader;
pub mod representation;
mod review;
mod runtime;
mod speakable;
#[cfg(test)]
mod statemodel;
mod terminal;
mod text;
mod vact;
pub mod viewer;

pub use app_actor::fuse::{FuseStats, FuseStatsView, fuse_snapshots, writes_of};
pub use app_actor::{
    AppActor, AppRoute, FILL_QUEUE, FillMsg, ReaderLinks, TextLink, WebLink, health_view,
};
pub use browse::commands::WebEffect;
pub use browse::{
    BrowseCounters, BrowseSettings, FocusCause, ModeWord, Scope, SelectionModel, WebEv, WebFx,
    WebMode,
};
pub use builtin_ext::AppProfile;
pub use builtin_ext::{AppPolicy, PolicyMoment, PolicyVerdict, PolicyView};
pub use clipboard::{
    ClipError, ClipText, ClipboardEffect, ClipboardMsg, ClipboardOutcome, ClipboardSink,
    MAX_CLIP_BYTES, NATIVE_COPY_WINDOW, READ_DEADLINE, READ_FULL_SCALARS, WRITE_DEADLINE,
};
pub use commands::{
    ACCESSKIT_SOURCE, ATSPI_SOURCE, AtAct, Availability, BindTargetError, CapitalLevels, CmdSpec,
    CommandTable, Compiled, ConfigRequest, ContextMask, ControlMsg, ControlOp, ControlReply,
    ControlRequest, ControlWireDiag, CoreCmd, DaemonRequest, DecisionLayer, DiagNotice,
    ExplainReport, GateOut, InputNotice, InputProfileOutcome, InputProfileSaved, ItemAction,
    LoadCause, LoadedSettings, LocalTime, Milestone, OPEN_AFTER, PASS_TIMEOUT, PassCompiled,
    PassDrop, PassGrabs, PassIndex, PlatformFacts, PluginNotice, PointerAtReq, PointerDone,
    PointerGate, PointerHit, PointerMsg, PointerOp, PointerReply, PointerReq, PrecedenceDecision,
    PrecedenceFacts, PrewarmEntries, PrewarmRequest, ProfileFocus, ProfileSaveOutcome,
    ProfilesSaved, PtrReqId, RuntimeGate, SaveInputProfile, SaveKind, SaveProfiles, SaveResult,
    SegLine, SettingsMsg, SourceDirectory, SourceEntry, SpeechCtl, StartupNotice, SystemWallClock,
    VoiceLevels, WallClock, browse_grabs, chord_grabs, command_id, compile, compile_with,
    escape_grabs, explain_utterance, explain_utterance_for, gated_chord_grabs, gorca_modifiers,
    grab_collisions, hatch_grabs, lane_settings, letter_grabs, precedence, prewarm,
    set_explain_text, tab_grabs, validate_bind_target,
};
pub use directory::{MirrorDirectory, Owner};
pub use doc_actor::{
    DocActorSpec, DocCounters, DocCtl, DocDirectory, DocHandle, DocNotice, SelOutcome, WebJoin,
    prepare as prepare_doc_actor,
};
pub use doc_registry::{BUILD_HOLD, HubCfg, HubMsg, HubTx, WarmState, hub_channel, run_hub};
pub use ext::{
    AppExt, ChooserSourceReg, EXT_CMD_BASE, ExtCmdError, ExtCmdSpec, ExtCommands, ExtGroup,
    ExtNode, ExtSink, ExtSource, ExtVerdict, NoticeFacts, TermProvider, TermSession, TermStep,
    segments_text,
};
pub use fact_runtime::{
    DOC_KEY_BIT, FactEngine, FactEngineError, FactNodeIndex, FactRuntime, FactSourceSpec,
    NoticeRecord, WakeGuard, WriterLookup, anchor_id, app_scope, doc_idx_of, doc_node_key,
    doc_scope, extension_identity, fact_payload, simple_descriptor, subject_anchor,
    write_to_fact_value,
};
pub use focus::{FOCUS_FLAP_DELAY, FocusEffect, FocusMsg, FocusState, settle_delay};
pub use gorca_fact_api::{
    AnchorKinds, EvidenceMask, GrantPolicy, GrantRequest, InputNeeds, SourceDescriptor,
    SourceGrant, StableIdentity, all_semantic_groups,
};
pub use health::{
    AppHealth, HUNG_PROBE_MAX, HUNG_PROBE_MIN, HealthEffect, HealthMsg, HealthStepCtx,
    SLOW_RECOVERY, SLOW_WINDOW,
};
pub use mode::{
    AbortReason, BaseMode, ChooserId, GatedGrabs, HatchGrabs, Mode, ModeEffect, ModeId, ModeKeys,
    ModeMsg, PassScope, PromptId, PromptKind, WebCursor,
};
pub use present::log_states as snapshot_state_names;
pub use present::value_text;
pub use present::{
    Content, DesktopEffect, WindowEffect, WindowInfo, WindowMsg, WindowState,
    announcement_utterance, clean_announcement, dialog_content, fetch_level, fetch_window,
    is_notice_role, reads_content,
};
pub use present::{
    FOCUS_FIELDS, FOCUS_FIELDS_LAZY, NoLabels, NodeLabel, PresentContext, PresentJob, PresentKind,
    PresentLog, PresentRecord, PresentSource, PresentationSink, Presented, PresenterRegistry,
    RAPID_FOCUS, REFINE_WINDOW, STORM_HOLD, SpeechIntent, focus_fields_for, focus_need,
    key_echo_text,
};
pub use quick::{
    BATTERY_DEADLINE, BatteryState, HISTORY_CAP, PowerInfo, PowerSource, install_power_source,
};
pub use reader::{
    BRAILLE_QUEUE, BackgroundMsg, BrailleEffect, BrailleMsg, DUPLICATE_FOCUS_WINDOW, FetchKind,
    FocusLaneMsg, QueryReply, Reader, ReaderCounters, ReaderEffect, ReaderInbox, ReaderMsg,
    ReaderSenders, reader_channels,
};
#[doc(hidden)]
pub use review::replay as review_replay;
pub use review::{
    BuildError, BuildRequest, Completeness, CycleDir, DocModel, FlatPos, JumpReason, JumpTarget,
    KindAvail, LineModel, LineRef, LineSource, LineView, ModelId, NavFetchError, NavOp, ProbeItem,
    ReviewCounters, ReviewCursor, ReviewFrom, ReviewIo, ReviewKind, ReviewLimits, ReviewLines,
    ReviewModel, ReviewMsg, ReviewNode, ReviewOrigin, ReviewPos, ReviewState, RrVerdict, SearchRef,
    TextModel, ZoneAnchor, ZoneKind, ZoneRef, ZoneTarget, cycle_kind,
};
pub use runtime::{
    Core, CoreConfig, CoreError, CoreStats, CoreStatsSnapshot, NullSpeech, SpeechOut,
};
pub use terminal::{TermReads, raw_key};
pub use text::{TextCounters, TextMsg, TextOp, TextReqId};

/// "Where am I" over a chain of snapshots (leaf first, every node with its fused entry) in `lang`,
/// as the parts the answer is made of: the entry point of the golden tests in
/// `gorca-connector-atspi`, which replay the recorded corpora through it (M22b4).
#[doc(hidden)]
#[must_use]
pub fn describe_where_am_i(
    chain: &[std::sync::Arc<gorca_model::NodeSnapshot>],
    repeat: u8,
    brief: bool,
    lang: gorca_i18n::Lang,
    web: &[bool],
) -> Vec<String> {
    use gorca_config::Verbosity;
    let mut words: Vec<_> = chain
        .iter()
        .zip(web)
        .map(|(n, web)| {
            let entry = n.sem().entry.clone().unwrap_or_default();
            let ctx = gorca_present::ComposeCtx {
                flags: gorca_present::ReportFlags::default(),
                may_refine: false,
                web: *web,
                skip_selected: false,
                hedge_inferred: false,
                lang,

                has_actions: false,
            };
            present::node::words_of(
                &entry,
                n,
                ctx,
                gorca_present::RenderOpts {
                    lang,
                    ..gorca_present::RenderOpts::default()
                },
            )
        })
        .collect();
    // No mirror to count in: native items take the parent's child list (a web item says none).
    commands::info::fill_shortcut_positions(chain, &mut words, web);
    let level = if brief {
        Verbosity::Brief
    } else {
        Verbosity::Normal
    };
    commands::info::where_am_i_parts(chain, &words, repeat, level)
}
