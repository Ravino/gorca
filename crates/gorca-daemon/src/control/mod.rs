// SPDX-License-Identifier: GPL-3.0-or-later
//! `org.gorca.Control1`: the live control boundary of the daemon (ADR-0011, M14 S-2).
//!
//! One dedicated zbus connection on the session bus serves `/org/gorca/Control1` with the root,
//! `Settings`, `Profiles`, `Dictionaries`, `Symbols`, `Speech`, `Commands` and `Extensions`
//! interfaces. Reads are answered from the published `ProfileCell`, the effective settings cell
//! and the config task's `ControlReadView`, never from the Reader. Writes are sent to the Reader
//! as `ControlMsg::Control` and answered through a bounded reply channel; until S-3 lands the
//! Reader answers `Unavailable`. Every method is peer-checked (same UID, fail closed), rate
//! limited per unique name, bounded to 16 calls in flight and wrapped in a deadline.

pub mod auth;
pub mod limits;
pub mod viewer;
pub mod wire;

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::content::{ContentEdit, ContentResult};
use arc_swap::ArcSwap;
use futures_lite::StreamExt as _;
use gorca_config::control::{
    self as ctl, Bounds, ControlDiag, ControlRefusal, ResolvedKeyMeta, TriggerSpec, TriggerSpecKind,
};
use gorca_config::profiles::{
    ExtState, FocusContext, LayerRef, Pin, ProfileCell, ProfileSnapshot, ProfileSource, WindowKind,
};
use gorca_config::{ContextName, ResolvedKeymap, SCHEMA, SETTINGS, Settings, Value};
use gorca_core::{ControlMsg, ControlOp, ControlReply, ControlRequest, ControlWireDiag, CoreCmd};
use gorca_i18n::{Arg, Lang};
use gorca_rt::{BoxFuture, CancellationToken, Deadline, TaskSet, mpsc};
use gorca_speech::SpeechHandle;
use zbus::message::Header;
use zbus::zvariant::{OwnedValue, Value as ZValue};

use crate::counters;
use crate::state::{self, SafeModeCmd, StateLayout};
use crate::{DiagWiring, Options};

pub use auth::{AuthCache, CachedAuth, CredentialSource, PeerInfo, SystemCredentials};
pub use limits::{DeadlineClass, Limits, RateClass, RateLimiter};
pub use wire::{
    CmdInfoWire, CueInfoWire, DiagWire, DictInfoWire, ExtInfoWire, KeyDefWire, ProfileInfoWire,
    ResolvedWire, SymInfoWire, TriggerWire, VoiceInfoWire,
};

/// The well-known name and object path of the control boundary.
pub const CONTROL1_NAME: &str = "org.gorca.Control1";
pub const CONTROL1_PATH: &str = "/org/gorca/Control1";
/// Protocol version; there is only version 1 (ADR-0011 section 2.3).
pub const VERSION: u32 = 1;

/// Size caps of ADR-0011 section 2.2 (checked before allocation or work).
pub const MAX_KEY_PATH_BYTES: usize = 128;
pub const MAX_TARGET_BYTES: usize = 160;
pub const MAX_NAME_SCALARS: usize = 128;
pub const MAX_CHORD_CMD_BYTES: usize = 128;
pub const MAX_LANG_BYTES: usize = 35;
pub const MAX_PREVIEW_BYTES: usize = 4096;
pub const MAX_PREVIEW_VOICE_SCALARS: usize = 256;
pub const MAX_RULE_TEXT_BYTES: usize = 1024;
pub const MAX_KEYS: usize = 1024;
pub const MAX_PAGE_LIMIT: u32 = 500;
pub const MAX_PAGE_OFFSET: u32 = 1_000_000;
pub const MAX_TRIGGERS: usize = ctl::MAX_TRIGGERS;

/// D-Bus protocol error type of the control boundary (`org.gorca.Control1.Error.*`).
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.gorca.Control1.Error")]
pub enum ControlError {
    #[zbus(error)]
    ZBus(zbus::Error),
    AccessDenied(String),
    Invalid(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    Busy(String),
    Timeout(String),
    Failed(String),
    Unavailable(String),
}

impl ControlError {
    fn busy(what: &str) -> Self {
        Self::Busy(what.to_owned())
    }
}

/// Does a voice language tag belong to the requested language (`en` matches `en`, `en-US`)?
fn lang_matches(voice_lang: &str, requested: &str) -> bool {
    let v = voice_lang.trim().to_ascii_lowercase();
    let r = requested.trim().to_ascii_lowercase();
    if r.is_empty() || v.is_empty() {
        return true;
    }
    let related = |a: &str, b: &str| {
        a == b
            || a.strip_prefix(b)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
    };
    related(&v, &r) || related(&r, &v)
}

/// Content-free change kinds carried by the `Changed` signal.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChangedKinds(u8);

impl ChangedKinds {
    pub const SETTINGS: Self = Self(1 << 0);
    pub const PROFILES: Self = Self(1 << 1);
    pub const DICTIONARIES: Self = Self(1 << 2);
    pub const SYMBOLS: Self = Self(1 << 3);
    pub const COMMANDS: Self = Self(1 << 4);
    pub const EXTENSIONS: Self = Self(1 << 5);
    pub const ALL: Self = Self(0b11_1111);

    pub const fn bits(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The kinds in the canonical signal order.
    pub fn names(self) -> Vec<String> {
        const TABLE: [(u8, &str); 6] = [
            (1 << 0, "settings"),
            (1 << 1, "profiles"),
            (1 << 2, "dictionaries"),
            (1 << 3, "symbols"),
            (1 << 4, "commands"),
            (1 << 5, "extensions"),
        ];
        TABLE
            .iter()
            .filter(|(bit, _)| self.0 & bit != 0)
            .map(|(_, name)| (*name).to_owned())
            .collect()
    }
}

impl std::ops::BitOr for ChangedKinds {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for ChangedKinds {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// The pending change bits shared with the coalescer (lock-free, bounded by construction).
#[derive(Clone, Debug, Default)]
pub struct ChangedNotifier {
    pending: Arc<AtomicU8>,
}

impl ChangedNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notify(&self, kinds: ChangedKinds) {
        self.pending.fetch_or(kinds.bits(), Ordering::AcqRel);
    }

    pub fn take(&self) -> ChangedKinds {
        ChangedKinds(self.pending.swap(0, Ordering::AcqRel))
    }
}

/// The config task's read view for Control1: the resolved keymap, the commands the user's
/// keymap overrides, and the dictionary/symbol index (filled by S-4; empty placeholder in S-2).
#[derive(Clone, Debug, Default)]
pub struct ControlReadView {
    pub keymap: ResolvedKeymap,
    pub user_commands: BTreeSet<String>,
    pub dictionaries: Vec<DictInfoWire>,
    pub symbols: Vec<SymInfoWire>,
    /// The last compiled dictionary/symbol snapshot (pure `Dictionaries.Preview` input).
    pub text: Option<Arc<gorca_speech::TextSnapshot>>,
}

/// Writes one diagnostics bundle (production: `diag::save_bundle`; tests: a stub).
pub trait DiagnosticsSink: Send + Sync + 'static {
    fn save(&self) -> BoxFuture<'static, Result<String, String>>;
}

/// The production diagnostics sink (same bundle writer as `session.save_diagnostics`).
pub(crate) struct RealDiagnostics {
    pub counters: counters::SnapshotFn,
    pub diag: Option<DiagWiring>,
}

impl DiagnosticsSink for RealDiagnostics {
    fn save(&self) -> BoxFuture<'static, Result<String, String>> {
        let counters = Arc::clone(&self.counters);
        let diag = self.diag.clone();
        Box::pin(async move {
            let Some(diag) = diag else {
                return Err("no state or configuration directory is known".to_owned());
            };
            let counters_toml = counters();
            crate::diag::save_bundle(
                diag.state_dir,
                diag.config_dir,
                diag.home,
                diag.version_env,
                counters_toml,
                true,
            )
            .await
            .map(|p| p.to_string_lossy().into_owned())
        })
    }
}

/// Everything the control server needs from the daemon. Tests build it with [`Self::new`] and
/// replace the fields they need (credentials, limits, diagnostics, safe mode).
pub struct ControlConfig {
    pub profile_cell: Arc<ProfileCell>,
    pub settings: Arc<ArcSwap<Settings>>,
    pub read_view: Arc<ArcSwap<ControlReadView>>,
    /// The Reader's control inbox; `None`: writes answer `Unavailable`.
    pub control: Option<mpsc::Sender<ControlMsg>>,
    pub speech: Option<SpeechHandle>,
    pub no_cues: bool,
    /// Locale fallback for `UiLanguage` when `speech.language` is empty.
    pub env_language: String,
    pub safe_mode: bool,
    pub layout: StateLayout,
    pub shutdown: CancellationToken,
    pub restart_requested: Arc<AtomicBool>,
    /// `None`: `Diagnostics` fails with an `io` diag.
    pub diagnostics: Option<Arc<dyn DiagnosticsSink>>,
    /// `None`: credentials come from the bus daemon on the control connection.
    pub credentials: Option<Arc<dyn CredentialSource>>,
    /// The effective UID a caller must have.
    pub peer_uid: u32,
    pub limits: Limits,
    pub changed: Arc<ChangedNotifier>,
    /// Clear the user unit's start-limit counter before an intentional restart.
    pub reset_start_limit: bool,
    /// Content edits (keymap, dictionaries, symbols) to the config task; `None`: unavailable.
    pub content: Option<mpsc::Sender<ContentEdit>>,
    /// Plugin environment for the read-only `Extensions.List` plugin rows; `None`: no plugins.
    pub plugin_env: Option<gorca_plugin_host::admin::Env>,
    /// Ids the speech viewer must never see (shared with the Reader).
    pub viewer_gate: Option<Arc<gorca_core::viewer::ViewerGate>>,
}

impl ControlConfig {
    pub fn new(
        profile_cell: Arc<ProfileCell>,
        settings: Arc<ArcSwap<Settings>>,
        read_view: Arc<ArcSwap<ControlReadView>>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            profile_cell,
            settings,
            read_view,
            control: None,
            speech: None,
            no_cues: false,
            env_language: String::new(),
            safe_mode: false,
            layout: StateLayout {
                state_dir: None,
                config_dir: None,
                cache_dir: None,
            },
            shutdown,
            restart_requested: Arc::new(AtomicBool::new(false)),
            diagnostics: None,
            credentials: None,
            peer_uid: rustix::process::geteuid().as_raw(),
            limits: Limits::default(),
            changed: Arc::new(ChangedNotifier::new()),
            reset_start_limit: false,
            content: None,
            plugin_env: None,
            viewer_gate: None,
        }
    }
}

/// Shared state of the eight interfaces. Cheap to clone behind an `Arc`.
pub struct ControlState {
    pub(crate) profile_cell: Arc<ProfileCell>,
    pub(crate) settings: Arc<ArcSwap<Settings>>,
    pub(crate) read_view: Arc<ArcSwap<ControlReadView>>,
    pub(crate) control: Option<mpsc::Sender<ControlMsg>>,
    pub(crate) speech: Option<SpeechHandle>,
    pub(crate) no_cues: bool,
    pub(crate) env_language: String,
    pub(crate) safe_mode: bool,
    pub(crate) layout: StateLayout,
    pub(crate) shutdown: CancellationToken,
    pub(crate) restart_requested: Arc<AtomicBool>,
    pub(crate) restart: tokio::sync::Notify,
    pub(crate) diagnostics: Option<Arc<dyn DiagnosticsSink>>,
    pub(crate) reset_start_limit: bool,
    pub(crate) peer_uid: u32,
    pub(crate) credentials: Arc<dyn CredentialSource>,
    pub(crate) auth: Mutex<AuthCache>,
    pub(crate) rate: Mutex<RateLimiter>,
    pub(crate) in_flight: Arc<tokio::sync::Semaphore>,
    pub(crate) changed: Arc<ChangedNotifier>,
    pub(crate) content: Option<mpsc::Sender<ContentEdit>>,
    pub(crate) plugin_env: Option<gorca_plugin_host::admin::Env>,
    pub(crate) viewers: Arc<viewer::ViewerManager>,
    /// The session-only D1 temporary dictionary rules (Control1 `temporary`); never written.
    pub(crate) temp_rules: Mutex<Vec<gorca_speech::dict::Rule>>,
}

/// What one method needs from the dispatch wrapper.
#[derive(Copy, Clone, Debug)]
pub struct MethodSpec {
    pub rate: RateClass,
    pub deadline: DeadlineClass,
}

impl MethodSpec {
    pub const READ: Self = Self {
        rate: RateClass::Read,
        deadline: DeadlineClass::Quick,
    };
    pub const MUTATE: Self = Self {
        rate: RateClass::Mutate,
        deadline: DeadlineClass::Quick,
    };
    pub const MUTATE_FILE: Self = Self {
        rate: RateClass::Mutate,
        deadline: DeadlineClass::File,
    };
    pub const MUTATE_DIAG: Self = Self {
        rate: RateClass::Mutate,
        deadline: DeadlineClass::Diagnostics,
    };
    pub const SCHEMA: Self = Self {
        rate: RateClass::Schema,
        deadline: DeadlineClass::Quick,
    };
    pub const VIEWER: Self = Self {
        rate: RateClass::Viewer,
        deadline: DeadlineClass::Quick,
    };
}

impl ControlState {
    fn new(config: ControlConfig, credentials: Arc<dyn CredentialSource>) -> Self {
        let in_flight = Arc::new(tokio::sync::Semaphore::new(
            config.limits.max_in_flight.max(1),
        ));
        let cache_cap = config.limits.cache_cap.max(1);
        let rate = Mutex::new(RateLimiter::new(config.limits.clone()));
        let gate = config
            .viewer_gate
            .clone()
            .unwrap_or_else(|| Arc::new(gorca_core::viewer::ViewerGate::new()));
        let viewers = Arc::new(viewer::ViewerManager::new(config.speech.clone(), gate));
        Self {
            profile_cell: config.profile_cell,
            settings: config.settings,
            read_view: config.read_view,
            control: config.control,
            speech: config.speech,
            no_cues: config.no_cues,
            env_language: config.env_language,
            safe_mode: config.safe_mode,
            layout: config.layout,
            shutdown: config.shutdown,
            restart_requested: config.restart_requested,
            restart: tokio::sync::Notify::new(),
            diagnostics: config.diagnostics,
            reset_start_limit: config.reset_start_limit,
            peer_uid: config.peer_uid,
            credentials,
            auth: Mutex::new(AuthCache::new(cache_cap)),
            rate,
            in_flight,
            changed: config.changed,
            content: config.content,
            plugin_env: config.plugin_env,
            viewers,
            temp_rules: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn snapshot(&self) -> Arc<ProfileSnapshot> {
        self.profile_cell.load()
    }

    /// The current daemon catalog language as a BCP-47 tag (`en` or `ru`).
    pub(crate) fn ui_language(&self) -> String {
        let effective = self.settings.load();
        let configured = effective.speech.language.trim();
        let lang = if !configured.is_empty() {
            configured
        } else if !self.env_language.trim().is_empty() {
            self.env_language.trim()
        } else {
            "en"
        };
        Lang::from_code(lang).code().to_owned()
    }

    /// Resolve the language of a method parameter (`""`: the daemon's UI language).
    pub(crate) fn lang(&self, param: &str) -> Lang {
        if param.trim().is_empty() {
            Lang::from_code(&self.ui_language())
        } else {
            Lang::from_code(param)
        }
    }

    pub(crate) fn require_not_safe_mode(&self) -> Result<(), ControlError> {
        if self.safe_mode {
            Err(ControlError::Unavailable("safe mode".to_owned()))
        } else {
            Ok(())
        }
    }

    /// Verify the sender (rate limits first, as an unknown peer draws on its own bucket before
    /// the credential lookup) and run `fut` within the method's deadline and in-flight bound.
    pub(crate) async fn dispatch<T, F, Fut>(
        self: &Arc<Self>,
        header: &Header<'_>,
        spec: MethodSpec,
        f: F,
    ) -> Result<T, ControlError>
    where
        F: FnOnce(Arc<Self>) -> Fut,
        Fut: std::future::Future<Output = Result<T, ControlError>>,
    {
        let Some(sender) = header.sender().map(ToString::to_string) else {
            return Err(ControlError::AccessDenied("no sender".to_owned()));
        };
        {
            let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
            if !rate.check(&sender, spec.rate, Instant::now()) {
                return Err(ControlError::busy("rate limit exceeded"));
            }
        }
        let permit = self
            .in_flight
            .clone()
            .try_acquire_owned()
            .map_err(|_| ControlError::busy("too many calls in flight"))?;
        let timeout = spec.deadline.duration();
        let deadline = Deadline(Instant::now() + timeout);
        let state = Arc::clone(self);
        let sender_for_work = sender.clone();
        let work = async move {
            state.authenticate(&sender_for_work, deadline).await?;
            f(state).await
        };
        let out = match tokio::time::timeout(timeout, work).await {
            Ok(r) => r,
            Err(_) => Err(ControlError::Timeout(format!(
                "the call did not finish within {timeout:?}"
            ))),
        };
        drop(permit);
        out
    }

    /// Verify a caller's credentials from the cache or the bus daemon, fail-closed.
    async fn authenticate(
        &self,
        sender: &str,
        deadline: Deadline,
    ) -> Result<Arc<PeerInfo>, ControlError> {
        {
            let cache = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
            match cache.get(sender) {
                Some(CachedAuth::Granted(p)) => return Ok(p),
                Some(CachedAuth::Denied(why)) => {
                    return Err(ControlError::AccessDenied(why.to_string()));
                }
                None => {}
            }
        }
        {
            let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
            if !rate.check_lookup(Instant::now()) {
                return Err(ControlError::busy("credential lookup rate limit exceeded"));
            }
        }
        let raw = self.credentials.lookup(sender, deadline).await?;
        let Some(uid) = raw.uid else {
            let why: Arc<str> = Arc::from("the bus daemon reported no UnixUserID");
            let mut cache = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
            cache.insert(sender.to_owned(), CachedAuth::Denied(Arc::clone(&why)));
            return Err(ControlError::AccessDenied(why.to_string()));
        };
        if uid != self.peer_uid {
            let why: Arc<str> = Arc::from("a different Unix user");
            let mut cache = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
            cache.insert(sender.to_owned(), CachedAuth::Denied(Arc::clone(&why)));
            return Err(ControlError::AccessDenied(format!(
                "caller uid {uid} is not the daemon uid"
            )));
        }
        let (facts, pidfd) = auth::enrich_peer(raw.pidfd, raw.pid).await;
        let info = Arc::new(PeerInfo::new(uid, facts, pidfd));
        {
            let mut cache = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
            cache.insert(sender.to_owned(), CachedAuth::Granted(Arc::clone(&info)));
        }
        let (uid, pid, exe, start) = info.log_fields();
        tracing::debug!(sender, uid, ?pid, ?exe, ?start, "control1 caller verified");
        Ok(info)
    }

    /// Invalidate a cached credential decision (a `NameOwnerChanged` for that unique name).
    pub(crate) fn invalidate_peer(&self, name: &str) {
        let mut cache = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
        cache.invalidate(name);
    }

    /// Send one operation to the Reader and await its bounded reply. The outer method timeout
    /// drops this future if the Reader does not answer.
    pub(crate) async fn forward(&self, op: ControlOp) -> Result<ControlReply, ControlError> {
        let Some(tx) = self.control.as_ref() else {
            return Err(ControlError::Unavailable(
                "the reader control path is not available".to_owned(),
            ));
        };
        let (reply_tx, mut reply_rx) = mpsc::channel(1);
        let request = ControlRequest {
            op,
            reply: reply_tx,
        };
        match tx.try_send(ControlMsg::Control(Box::new(request))) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(ControlError::busy("the reader control queue is full"));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(ControlError::Unavailable(
                    "the reader is not running".to_owned(),
                ));
            }
        }
        match reply_rx.recv().await {
            Some(r) => Ok(r),
            None => Err(ControlError::Unavailable(
                "the reader dropped the control reply".to_owned(),
            )),
        }
    }

    pub(crate) async fn forward_diags(&self, op: ControlOp) -> Result<Vec<DiagWire>, ControlError> {
        match self.forward(op).await? {
            ControlReply::Unavailable => Err(ControlError::Unavailable(
                "the reader control path is not available".to_owned(),
            )),
            ControlReply::Busy => Err(ControlError::busy("a save is in flight")),
            ControlReply::Diags(diags) | ControlReply::ProfileCreated { diags, .. } => {
                Ok(wire_diags_from_reply(diags))
            }
        }
    }

    /// Send one content edit to the config task and await its bounded reply. The outer method
    /// deadline drops this future if the task does not answer.
    pub(crate) async fn content<F>(&self, make: F) -> Result<ContentResult, ControlError>
    where
        F: FnOnce(crate::content::Reply) -> ContentEdit,
    {
        let Some(tx) = self.content.as_ref() else {
            return Err(ControlError::Unavailable(
                "content edits are not available".to_owned(),
            ));
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let edit = make(reply_tx);
        match tx.try_send(edit) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(ControlError::busy("the content edit queue is full"));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(ControlError::Unavailable(
                    "the config task is not running".to_owned(),
                ));
            }
        }
        match reply_rx.await {
            Ok(Ok(done)) => Ok(ContentResult::Done(done)),
            Ok(Err(err)) => Ok(ContentResult::Refused(err)),
            Err(_) => Err(ControlError::Unavailable(
                "the config task dropped the content reply".to_owned(),
            )),
        }
    }

    pub(crate) async fn diagnostics(&self) -> Result<(String, Vec<DiagWire>), ControlError> {
        let Some(sink) = self.diagnostics.as_ref() else {
            let lang = self.lang("");
            return Ok((
                String::new(),
                vec![diag_wire(ctl::error_diag(lang, "io", ""))],
            ));
        };
        let result = sink.save().await;
        match result {
            Ok(path) => Ok((path, Vec::new())),
            Err(e) => {
                let lang = self.lang("");
                tracing::warn!(error = %e, "control diagnostics bundle failed");
                Ok((
                    String::new(),
                    vec![diag_wire(ctl::error_diag(lang, "io", ""))],
                ))
            }
        }
    }

    pub(crate) async fn set_safe_mode(&self, on: bool) -> Result<Vec<DiagWire>, ControlError> {
        let layout = self.layout.clone();
        let lang = self.lang("");
        let cmd = if on {
            SafeModeCmd::On
        } else {
            SafeModeCmd::Off
        };
        let job = tokio::task::spawn_blocking(move || state::safe_mode_cmd(cmd, &layout));
        match job.await {
            Ok(out) if out.ok => Ok(vec![diag_wire(ctl::warning_diag(
                lang,
                "restart-required",
                "",
            ))]),
            _ => Ok(vec![diag_wire(ctl::error_diag(lang, "io", ""))]),
        }
    }

    /// Request the clean restart: the run loop waits for the reply, clears the start limit and
    /// cancels the daemon's shutdown token.
    pub(crate) fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Release);
        self.restart.notify_one();
    }

    // ---- read helpers ---------------------------------------------------------------------

    pub(crate) fn get_schema(&self, lang: Lang) -> (Vec<KeyDefWire>, Vec<(String, String)>) {
        let snapshot = self.snapshot();
        let mut keys = Vec::new();
        for def in SETTINGS {
            let meta = ctl::core_key_meta(def);
            let resolved = ctl::resolve_core_meta(lang, def, &meta);
            if let Ok(w) = keydef_wire(def.path(), resolved) {
                keys.push(w);
            }
        }
        for ext in snapshot.base.ext_schema.ext_ids() {
            for key in snapshot.base.ext_schema.keys(ext) {
                let Some(ty) = snapshot.base.ext_schema.key(ext, key) else {
                    continue;
                };
                let meta = snapshot
                    .base
                    .ext_schema
                    .meta(ext, key)
                    .cloned()
                    .unwrap_or_default();
                let resolved = ctl::resolve_ext_meta(lang, ext, key, ty, &meta, SCHEMA);
                if let Ok(w) = keydef_wire(format!("ext.{ext}.{key}"), resolved) {
                    keys.push(w);
                }
            }
        }
        keys.sort_by(|a, b| a.path.cmp(&b.path));
        let mut sections = ctl::core_sections(lang);
        for ext in snapshot.base.ext_schema.ext_ids() {
            let title = ctl::section_title(lang, &format!("ext.{ext}"));
            sections.push((format!("ext.{ext}"), title));
        }
        (keys, sections)
    }

    pub(crate) fn get_effective(
        &self,
        ctx: &CtxInput,
        keys: Vec<String>,
    ) -> Result<HashMap<String, ResolvedWire>, ControlError> {
        if keys.len() > MAX_KEYS {
            return Err(ControlError::Invalid("too many keys".to_owned()));
        }
        for k in &keys {
            check_bytes(k, MAX_KEY_PATH_BYTES, "key path")?;
        }
        let snapshot = self.snapshot();
        let facts = ctx.facts();
        let effective = snapshot.resolve_for(&facts);
        let paths: Vec<String> = if keys.is_empty() {
            let mut all: Vec<String> = SETTINGS
                .iter()
                .map(gorca_config::SettingDef::path)
                .collect();
            for ext in snapshot.base.ext_schema.ext_ids() {
                for key in snapshot.base.ext_schema.keys(ext) {
                    all.push(format!("ext.{ext}.{key}"));
                }
            }
            all
        } else {
            keys
        };
        let mut out = HashMap::with_capacity(paths.len());
        for path in paths {
            let kref = ctl::key_ref(&snapshot, &path)
                .map_err(|_| ControlError::Invalid(format!("unknown key `{path}`")))?;
            let (value, origin) = if let Some(v) = effective.value(&kref) {
                (v, effective.origin_of(&kref).unwrap_or(LayerRef::Default))
            } else {
                // An extension key with neither a value nor a stored L2 default: fall back
                // to the type's default in the default layer.
                let default = match &kref {
                    gorca_config::profiles::KeyRef::Ext(p) => {
                        ctl::ext_parts(&snapshot.base.ext_schema, p).and_then(|(ext, key)| {
                            let ty = snapshot.base.ext_schema.key(ext, key)?;
                            let meta = snapshot
                                .base
                                .ext_schema
                                .meta(ext, key)
                                .cloned()
                                .unwrap_or_default();
                            Some(ctl::ext_default(ty, &meta))
                        })
                    }
                    gorca_config::profiles::KeyRef::Core(_) => None,
                };
                let Some(v) = default else {
                    continue;
                };
                (v, LayerRef::Default)
            };
            let (layer, source) = ctl::layer_name(&snapshot, &origin);
            let dirty = match &origin {
                LayerRef::UserBase => snapshot.deltas.base.holds(&kref),
                LayerRef::User(pid) => snapshot.set.get(*pid).is_some_and(|p| {
                    snapshot
                        .deltas
                        .profiles
                        .get(&p.id)
                        .is_some_and(|d| d.holds(&kref))
                }),
                LayerRef::Default
                | LayerRef::Preset
                | LayerRef::ExtDefault(_)
                | LayerRef::ThirdParty(_)
                | LayerRef::FirstParty(_) => false,
            };
            out.insert(
                path,
                ResolvedWire {
                    layer,
                    source,
                    value: value_to_wire(&value)?,
                    dirty,
                },
            );
        }
        Ok(out)
    }

    pub(crate) fn get_layer(
        &self,
        target: &str,
    ) -> Result<HashMap<String, OwnedValue>, ControlError> {
        check_bytes(target, MAX_TARGET_BYTES, "layer target")?;
        let snapshot = self.snapshot();
        let values = ctl::layer_values(&snapshot, target).map_err(|r| match r {
            ControlRefusal::NotFound => ControlError::NotFound("no such layer".to_owned()),
            _ => ControlError::Invalid("unknown layer target".to_owned()),
        })?;
        let mut out = HashMap::with_capacity(values.len());
        for (k, v) in values {
            out.insert(k, value_to_wire(&v)?);
        }
        Ok(out)
    }

    pub(crate) fn dirty_map(&self) -> HashMap<String, Vec<String>> {
        let snapshot = self.snapshot();
        ctl::dirty_map(&snapshot).into_iter().collect()
    }

    pub(crate) fn profiles_list(&self) -> Vec<ProfileInfoWire> {
        let snapshot = self.snapshot();
        let rows_key = gorca_config::KeyId::of("profiles", "rows");
        let rows_delta = rows_key.and_then(|k| match snapshot.deltas.base.core.get(k) {
            Some(Value::Map(m)) => Some(m),
            _ => None,
        });
        let mut out = Vec::new();
        for (_, p) in snapshot.set.iter() {
            let kind = match &p.source {
                ProfileSource::User => "user",
                ProfileSource::Product | ProfileSource::FirstParty { .. } => "first-party",
                ProfileSource::ThirdParty { .. } => "third-party",
            };
            let deleted = snapshot.deltas.deleted.contains(&p.id);
            let created = snapshot.deltas.created.contains_key(&p.id);
            let row_dirty = rows_delta.is_some_and(|m| m.contains_key(&p.id));
            let dirty = created
                || deleted
                || row_dirty
                || snapshot.deltas.renamed.contains_key(&p.id)
                || snapshot
                    .deltas
                    .profiles
                    .get(&p.id)
                    .is_some_and(|d| !d.is_empty());
            let triggers = p
                .triggers
                .iter()
                .map(|t| TriggerWire {
                    fields: encode_trigger(&TriggerSpec::from_trigger(t)),
                })
                .collect();
            out.push(ProfileInfoWire {
                id: p.id.clone(),
                name: p.name.clone(),
                kind: kind.to_owned(),
                enabled: snapshot.is_enabled(p),
                dirty,
                created,
                pending_delete: deleted,
                triggers,
            });
        }
        out
    }

    pub(crate) fn profiles_active(&self, ctx: &CtxInput) -> Vec<(String, String)> {
        let snapshot = self.snapshot();
        let facts = ctx.facts();
        let matched = snapshot.set.matching(&facts);
        let mut out = Vec::new();
        for m in matched {
            let Some(p) = snapshot.set.get(m.id) else {
                continue;
            };
            if !snapshot.is_enabled(p) {
                continue;
            }
            out.push((p.id.clone(), p.name.clone()));
        }
        out
    }

    pub(crate) fn profiles_pins(&self) -> HashMap<String, String> {
        let snapshot = self.snapshot();
        let mut out = HashMap::new();
        for (app, pin) in &snapshot.pins.0 {
            let v = match pin {
                Pin::GlobalOnly => "global".to_owned(),
                Pin::Profile(id) => id.clone(),
            };
            out.insert(app.as_str().to_owned(), v);
        }
        out
    }

    pub(crate) fn commands_list(
        &self,
        lang: Lang,
        app: &str,
    ) -> Result<Vec<CmdInfoWire>, ControlError> {
        check_scalars(app, MAX_NAME_SCALARS, "app name")?;
        let view = self.read_view.load();
        let mut out = Vec::new();
        for cmd in CoreCmd::ALL {
            let spec = cmd.spec();
            let mut chord = String::new();
            for ctx in ContextName::ALL {
                if let Some(c) = view.keymap.chords_of(ctx, spec.name).next() {
                    chord = c.to_string();
                    break;
                }
            }
            out.push(CmdInfoWire {
                name: spec.name.to_owned(),
                chord,
                help: gorca_i18n::t_in(lang, spec.help).to_owned(),
                available: cmd.is_implemented(),
                overridden: view.user_commands.contains(spec.name),
            });
        }
        Ok(out)
    }

    pub(crate) fn speech_voices(
        &self,
        lang: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<VoiceInfoWire>, u32, bool), ControlError> {
        check_page(offset, limit)?;
        let snapshot = self.snapshot();
        let effective = ctl::effective_without_focus(&snapshot);
        let speech = &effective.settings.speech;
        let requested = if !lang.trim().is_empty() {
            lang.trim().to_owned()
        } else if !speech.language.trim().is_empty() {
            speech.language.trim().to_owned()
        } else if !self.env_language.trim().is_empty() {
            self.env_language.trim().to_owned()
        } else {
            "en".to_owned()
        };
        let matches = |voice_lang: &str| lang_matches(voice_lang, &requested);
        let mut voices: Vec<VoiceInfoWire> = Vec::new();
        let current = speech.voice.trim();
        let current_lang = if speech.language.trim().is_empty() {
            if self.env_language.trim().is_empty() {
                "en"
            } else {
                self.env_language.trim()
            }
        } else {
            speech.language.trim()
        };
        if !current.is_empty() && matches(current_lang) {
            voices.push(VoiceInfoWire {
                name: current.to_owned(),
                language: current_lang.to_owned(),
                variant: String::new(),
                source: "current".to_owned(),
            });
        }
        for (vlang, voice) in &speech.voices {
            let v = voice.trim();
            if v.is_empty() || !matches(vlang) {
                continue;
            }
            if voices
                .iter()
                .any(|x| x.name == v && x.language.eq_ignore_ascii_case(vlang))
            {
                continue;
            }
            voices.push(VoiceInfoWire {
                name: v.to_owned(),
                language: vlang.clone(),
                variant: String::new(),
                source: "configured".to_owned(),
            });
        }
        let mut complete = false;
        if let Some(handle) = &self.speech
            && let Some(inv) = handle.voices(&requested)
        {
            complete = inv.complete;
            for entry in inv.entries {
                let name = entry.name.trim();
                if name.is_empty() {
                    continue;
                }
                let language = entry.language.trim().to_owned();
                if !language.is_empty() && !matches(&language) {
                    continue;
                }
                if voices
                    .iter()
                    .any(|x| x.name == name && x.language.eq_ignore_ascii_case(&language))
                {
                    continue;
                }
                voices.push(VoiceInfoWire {
                    name: name.to_owned(),
                    language,
                    variant: entry.variant.trim().to_owned(),
                    source: "backend".to_owned(),
                });
            }
        }
        let total = u32::try_from(voices.len()).unwrap_or(u32::MAX);
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(voices.len());
        let take = usize::try_from(limit).unwrap_or(0);
        let page: Vec<VoiceInfoWire> = voices.into_iter().skip(start).take(take).collect();
        Ok((page, total, complete))
    }

    pub(crate) fn speech_cues(&self) -> Vec<CueInfoWire> {
        let lang = self.lang("");
        let audible = !self.no_cues
            && self
                .speech
                .as_ref()
                .is_some_and(|s| s.cue_support().caps().audible);
        let mut out = Vec::new();
        for cue in gorca_output_api::CueId::kinds() {
            let name = cue.name();
            let label = cue_label(lang, cue).unwrap_or_else(|| name.to_owned());
            out.push(CueInfoWire {
                id: name.to_owned(),
                name: name.to_owned(),
                label,
                audible,
            });
        }
        out
    }

    pub(crate) async fn extensions_list(&self) -> Result<Vec<ExtInfoWire>, ControlError> {
        let snapshot = self.snapshot();
        let effective = ctl::effective_without_focus(&snapshot);
        let disabled = &effective.settings.extensions.disabled;
        let mut out = Vec::new();
        for id in snapshot.base.ext_schema.ext_ids() {
            let running = snapshot
                .base
                .ext_states
                .get(id)
                .is_some_and(|s| matches!(s, ExtState::Active));
            out.push(ExtInfoWire {
                id: id.to_owned(),
                name: id.to_owned(),
                version: String::new(),
                kind: "extension".to_owned(),
                enabled: !disabled.iter().any(|d| d == id),
                running,
                diags: Vec::new(),
            });
        }
        if let Some(env) = self.plugin_env.clone() {
            // The plugin scan reads package and trust files from disk: off the async worker
            // with its own deadline (SF-9), so a cold filesystem cannot block Control1.
            const PLUGIN_LIST_DEADLINE: Duration = Duration::from_millis(200);
            let job =
                tokio::task::spawn_blocking(move || gorca_plugin_host::admin::listed_plugins(&env));
            let plugins = match tokio::time::timeout(PLUGIN_LIST_DEADLINE, job).await {
                Ok(Ok(plugins)) => plugins,
                Ok(Err(e)) => {
                    return Err(ControlError::Failed(format!(
                        "the plugin listing task failed: {e}"
                    )));
                }
                Err(_) => {
                    return Err(ControlError::Timeout(
                        "the plugin listing did not finish in time".to_owned(),
                    ));
                }
            };
            for p in plugins {
                out.push(ExtInfoWire {
                    id: p.id,
                    name: p.name,
                    version: p.version,
                    kind: "plugin".to_owned(),
                    enabled: p.enabled,
                    running: p.running,
                    diags: Vec::new(),
                });
            }
        }
        Ok(out)
    }

    pub(crate) fn dictionaries_list(&self) -> Vec<DictInfoWire> {
        let mut list = self.read_view.load().dictionaries.clone();
        let count = u32::try_from(self.temp_rules_snapshot().len()).unwrap_or(u32::MAX);
        if let Some(row) = list.iter_mut().find(|d| d.id == "temporary") {
            row.rules = count;
        }
        list
    }

    pub(crate) fn temp_rules_snapshot(&self) -> Vec<gorca_speech::dict::Rule> {
        self.temp_rules
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_temp_rules(&self, rules: Vec<gorca_speech::dict::Rule>) {
        *self
            .temp_rules
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = rules;
    }

    pub(crate) fn symbols_list(&self) -> Vec<SymInfoWire> {
        self.read_view.load().symbols.clone()
    }
}

fn cue_label(lang: Lang, cue: gorca_output_api::CueId) -> Option<String> {
    use gorca_output_api::CueId;
    match cue {
        CueId::Indent(step) => {
            ctl::message_with(lang, "settings-cue-indent", &[("n", Arg::from(step))])
        }
        CueId::ProgressTick(bucket) => ctl::message_with(
            lang,
            "settings-cue-progress",
            &[("n", Arg::from(u32::from(bucket) * 10))],
        ),
        other => ctl::message(lang, &format!("settings-cue-{}", other.name())),
    }
}

/// One `Bounds` as the `a{sv}` map of `KeyDef`.
fn bounds_wire(
    bounds: &Bounds,
    options: &[(String, String)],
) -> Result<HashMap<String, OwnedValue>, ControlError> {
    let mut m = HashMap::new();
    if let Some(v) = bounds.min {
        m.insert("min".to_owned(), OwnedValue::from(v));
    }
    if let Some(v) = bounds.max {
        m.insert("max".to_owned(), OwnedValue::from(v));
    }
    if let Some(v) = bounds.step {
        m.insert("step".to_owned(), OwnedValue::from(v));
    }
    if let Some(v) = bounds.max_len {
        m.insert("max_len".to_owned(), OwnedValue::from(v));
    }
    if !options.is_empty() {
        let pairs: Vec<(String, String)> = options
            .iter()
            .map(|(v, l)| (v.clone(), l.clone()))
            .collect();
        let val = ZValue::from(pairs);
        m.insert(
            "options".to_owned(),
            OwnedValue::try_from(val).map_err(|e| ControlError::Failed(e.to_string()))?,
        );
    }
    Ok(m)
}

fn keydef_wire(path: String, r: ResolvedKeyMeta) -> Result<KeyDefWire, ControlError> {
    Ok(KeyDefWire {
        path,
        ty: r.ty.to_owned(),
        default: value_to_wire(&r.default)?,
        bounds: bounds_wire(&r.bounds, &r.options)?,
        label: r.label,
        help: r.help,
        section: r.section,
        flags: r.flags,
        since: r.since,
    })
}

/// A `gorca_config::Value` as the D-Bus variant of ADR-0011 (`b`, `x`, `s`, `as`, `a{sb}`).
pub fn value_to_wire(v: &Value) -> Result<OwnedValue, ControlError> {
    let z = match v {
        Value::Bool(b) => ZValue::from(*b),
        Value::Int(n) => ZValue::from(*n),
        Value::Str(s) => ZValue::from(s.as_str()),
        Value::StrList(list) => ZValue::from(list.clone()),
        Value::Map(map) => {
            let hm: HashMap<String, bool> = map.iter().map(|(k, v)| (k.clone(), *v)).collect();
            ZValue::from(hm)
        }
    };
    OwnedValue::try_from(z).map_err(|e| ControlError::Failed(e.to_string()))
}

/// Parse an incoming D-Bus variant as a settings value; wrong variant kinds are `wrong-type`.
pub fn value_from_wire(v: OwnedValue) -> Result<Value, ControlRefusal> {
    if let Ok(b) = bool::try_from(&v) {
        return Ok(Value::Bool(b));
    }
    if let Ok(n) = i64::try_from(&v) {
        return Ok(Value::Int(n));
    }
    if let Ok(s) = String::try_from(v.try_clone().map_err(|_| ControlRefusal::WrongType)?) {
        return Ok(Value::Str(s));
    }
    if let Ok(list) = Vec::<String>::try_from(v.try_clone().map_err(|_| ControlRefusal::WrongType)?)
    {
        return Ok(Value::StrList(list));
    }
    if let Ok(map) = HashMap::<String, bool>::try_from(v) {
        return Ok(Value::Map(map.into_iter().collect()));
    }
    Err(ControlRefusal::WrongType)
}

pub(crate) fn diag_wire(d: ControlDiag) -> DiagWire {
    let severity = d.severity_name().to_owned();
    DiagWire {
        code: d.code,
        severity,
        path: d.path,
        message: d.message,
    }
}

pub(crate) fn wire_diags_from_reply(diags: Vec<ControlWireDiag>) -> Vec<DiagWire> {
    diags
        .into_iter()
        .map(|d| DiagWire {
            code: d.code,
            severity: d.severity,
            path: d.path,
            message: d.message,
        })
        .collect()
}

pub(crate) fn check_bytes(s: &str, max: usize, what: &str) -> Result<(), ControlError> {
    if s.len() > max {
        Err(ControlError::Invalid(format!(
            "{what} is {} bytes, the limit is {max}",
            s.len()
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn check_scalars(s: &str, max: usize, what: &str) -> Result<(), ControlError> {
    let n = s.chars().count();
    if n > max {
        Err(ControlError::Invalid(format!(
            "{what} is {n} characters, the limit is {max}"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn check_page(offset: u32, limit: u32) -> Result<(), ControlError> {
    if offset > MAX_PAGE_OFFSET || limit > MAX_PAGE_LIMIT {
        Err(ControlError::Invalid(
            "page offset or limit out of range".to_owned(),
        ))
    } else {
        Ok(())
    }
}

/// The parsed `ctx` dictionary of `GetEffective` and `Profiles.Active`.
#[derive(Clone, Debug, Default)]
pub struct CtxInput {
    pub app: Option<String>,
    pub exe: Option<String>,
    pub desktop_id: Option<String>,
    pub window: Option<String>,
    pub window_kind: Option<WindowKind>,
    pub context: Option<FocusContext>,
    pub host: Option<String>,
    pub path: Option<String>,
}

impl CtxInput {
    pub fn parse(ctx: HashMap<String, OwnedValue>) -> Result<Self, ControlError> {
        let mut out = CtxInput::default();
        for (k, v) in ctx {
            let text = String::try_from(v)
                .map_err(|_| ControlError::Invalid(format!("ctx `{k}` must be a string")))?;
            match k.as_str() {
                "app" => {
                    check_scalars(&text, MAX_NAME_SCALARS, "ctx app")?;
                    out.app = Some(text);
                }
                "exe" => {
                    check_bytes(&text, 1024, "ctx exe")?;
                    out.exe = Some(text);
                }
                "desktop_id" => {
                    check_bytes(&text, 256, "ctx desktop_id")?;
                    out.desktop_id = Some(text);
                }
                "window" => {
                    check_bytes(&text, 1024, "ctx window")?;
                    out.window = Some(text);
                }
                "window_kind" => {
                    let kind = WindowKind::parse(&text).ok_or_else(|| {
                        ControlError::Invalid("unknown ctx window kind".to_owned())
                    })?;
                    out.window_kind = Some(kind);
                }
                "context" => {
                    let c = FocusContext::parse(&text)
                        .ok_or_else(|| ControlError::Invalid("unknown ctx context".to_owned()))?;
                    out.context = Some(c);
                }
                "host" => {
                    check_bytes(&text, 256, "ctx host")?;
                    out.host = Some(text);
                }
                "path" => {
                    check_bytes(&text, 1024, "ctx path")?;
                    out.path = Some(text);
                }
                _ => {
                    return Err(ControlError::Invalid(format!("unknown ctx key `{k}`")));
                }
            }
        }
        if out.window_kind.is_some() && out.window.is_none() {
            return Err(ControlError::Invalid(
                "ctx window_kind needs a window title".to_owned(),
            ));
        }
        if out.path.is_some() && out.host.is_none() {
            return Err(ControlError::Invalid("ctx path needs a host".to_owned()));
        }
        if (out.exe.is_some() || out.desktop_id.is_some()) && out.app.is_none() {
            return Err(ControlError::Invalid(
                "ctx exe and desktop_id need an app".to_owned(),
            ));
        }
        Ok(out)
    }

    pub fn facts(&self) -> gorca_config::profiles::FocusFacts<'_> {
        use gorca_config::profiles::{AppFacts, FocusFacts, SiteFacts, WindowFacts};
        let app = self.app.as_deref().map(|name| AppFacts {
            name,
            exe: self.exe.as_deref(),
            desktop_id: self.desktop_id.as_deref(),
        });
        let window = self.window.as_deref().map(|title| WindowFacts {
            title,
            kind: self.window_kind.unwrap_or(WindowKind::Normal),
        });
        let contexts = self
            .context
            .map_or(gorca_config::profiles::ContextSet::EMPTY, |c| {
                gorca_config::profiles::ContextSet::EMPTY.with(c)
            });
        let site = self.host.as_deref().map(|host| SiteFacts {
            host,
            path: self.path.as_deref(),
        });
        FocusFacts {
            app,
            window,
            contexts,
            site,
        }
    }
}

/// TriggerSpec (D-Bus-neutral) encoded in the ADR-0011 `a{sv}` shape.
pub fn encode_trigger(spec: &TriggerSpec) -> HashMap<String, OwnedValue> {
    let mut m: HashMap<String, OwnedValue> = HashMap::new();
    let kind = match &spec.kind {
        TriggerSpecKind::App => "app",
        TriggerSpecKind::Window { .. } => "window",
        TriggerSpecKind::Context(_) => "context",
        TriggerSpecKind::Site { .. } => "site",
    };
    m.insert("kind".to_owned(), ov_str(kind));
    if !spec.app_name.is_empty() || !spec.app_exe.is_empty() || !spec.app_desktop_id.is_empty() {
        let mut app: HashMap<String, OwnedValue> = HashMap::new();
        if !spec.app_name.is_empty() {
            app.insert("name".to_owned(), ov_strings(&spec.app_name));
        }
        if !spec.app_exe.is_empty() {
            app.insert("exe".to_owned(), ov_strings(&spec.app_exe));
        }
        if !spec.app_desktop_id.is_empty() {
            app.insert("desktop_id".to_owned(), ov_strings(&spec.app_desktop_id));
        }
        m.insert("app".to_owned(), OwnedValue::from(app));
    }
    match &spec.kind {
        TriggerSpecKind::App => {}
        TriggerSpecKind::Window { title, window_kind } => {
            m.insert("title".to_owned(), ov_str(title));
            if let Some(k) = window_kind {
                m.insert("window_kind".to_owned(), ov_str(k.name()));
            }
        }
        TriggerSpecKind::Context(ctx) => {
            m.insert("context".to_owned(), ov_str(ctx.name()));
        }
        TriggerSpecKind::Site { host, path } => {
            m.insert("host".to_owned(), ov_str(host));
            if let Some(p) = path {
                m.insert("path".to_owned(), ov_str(p));
            }
        }
    }
    m
}

fn ov_str(s: &str) -> OwnedValue {
    match ZValue::from(s).try_to_owned() {
        Ok(v) => v,
        Err(_) => OwnedValue::from(false),
    }
}

fn ov_strings(list: &[String]) -> OwnedValue {
    match ZValue::from(list.to_vec()).try_to_owned() {
        Ok(v) => v,
        Err(_) => OwnedValue::from(false),
    }
}

/// Decode one `a{sv}` trigger into the D-Bus-neutral [`TriggerSpec`]; shape errors are
/// `BadTrigger` (missing or mistyped fields, unknown keys).
pub fn decode_trigger<S: std::hash::BuildHasher>(
    mut fields: HashMap<String, OwnedValue, S>,
) -> Result<TriggerSpec, ControlRefusal> {
    let Some(kind_v) = fields.remove("kind") else {
        return Err(ControlRefusal::BadTrigger);
    };
    let kind_s = String::try_from(kind_v).map_err(|_| ControlRefusal::BadTrigger)?;
    let app_map = match fields.remove("app") {
        Some(v) => {
            let map = HashMap::<String, OwnedValue>::try_from(v)
                .map_err(|_| ControlRefusal::BadTrigger)?;
            Some(map)
        }
        None => None,
    };
    let mut app_name = Vec::new();
    let mut app_exe = Vec::new();
    let mut app_desktop_id = Vec::new();
    if let Some(mut app) = app_map {
        for (key, value) in app.drain() {
            match key.as_str() {
                "name" => {
                    app_name =
                        Vec::<String>::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?;
                }
                "exe" => {
                    app_exe =
                        Vec::<String>::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?;
                }
                "desktop_id" => {
                    app_desktop_id =
                        Vec::<String>::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?;
                }
                _ => return Err(ControlRefusal::BadTrigger),
            }
        }
    }
    let spec = match kind_s.as_str() {
        "app" => {
            if !fields.is_empty() {
                return Err(ControlRefusal::BadTrigger);
            }
            TriggerSpec {
                app_name,
                app_exe,
                app_desktop_id,
                kind: TriggerSpecKind::App,
            }
        }
        "window" => {
            let mut title: Option<String> = None;
            let mut window_kind: Option<WindowKind> = None;
            for (key, value) in fields.drain() {
                match key.as_str() {
                    "title" => {
                        title =
                            Some(String::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?);
                    }
                    "window_kind" => {
                        let s = String::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?;
                        window_kind =
                            Some(WindowKind::parse(&s).ok_or(ControlRefusal::BadTrigger)?);
                    }
                    _ => return Err(ControlRefusal::BadTrigger),
                }
            }
            let title = title.ok_or(ControlRefusal::BadTrigger)?;
            TriggerSpec {
                app_name,
                app_exe,
                app_desktop_id,
                kind: TriggerSpecKind::Window { title, window_kind },
            }
        }
        "context" => {
            if !app_name.is_empty() || !app_exe.is_empty() || !app_desktop_id.is_empty() {
                return Err(ControlRefusal::BadTrigger);
            }
            let mut ctx: Option<FocusContext> = None;
            for (key, value) in fields.drain() {
                match key.as_str() {
                    "context" => {
                        let s = String::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?;
                        ctx = Some(FocusContext::parse(&s).ok_or(ControlRefusal::BadTrigger)?);
                    }
                    _ => return Err(ControlRefusal::BadTrigger),
                }
            }
            let ctx = ctx.ok_or(ControlRefusal::BadTrigger)?;
            TriggerSpec {
                app_name,
                app_exe,
                app_desktop_id,
                kind: TriggerSpecKind::Context(ctx),
            }
        }
        "site" => {
            let mut host: Option<String> = None;
            let mut path: Option<String> = None;
            for (key, value) in fields.drain() {
                match key.as_str() {
                    "host" => {
                        host =
                            Some(String::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?);
                    }
                    "path" => {
                        path =
                            Some(String::try_from(value).map_err(|_| ControlRefusal::BadTrigger)?);
                    }
                    _ => return Err(ControlRefusal::BadTrigger),
                }
            }
            let host = host.ok_or(ControlRefusal::BadTrigger)?;
            TriggerSpec {
                app_name,
                app_exe,
                app_desktop_id,
                kind: TriggerSpecKind::Site { host, path },
            }
        }
        _ => return Err(ControlRefusal::BadTrigger),
    };
    spec.validate()?;
    Ok(spec)
}

/// Request the well-known name without queueing; true when we became (or already are) the owner.
async fn request_name(conn: &zbus::Connection, deadline: Deadline) -> Result<bool, String> {
    const DO_NOT_QUEUE: u32 = 0x4;
    let msg = gorca_dbus::call_method(
        conn,
        deadline,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        &(CONTROL1_NAME, DO_NOT_QUEUE),
    )
    .await
    .map_err(|e| e.to_string())?;
    let code: u32 = msg.body().deserialize().map_err(|e| e.to_string())?;
    // 1: PRIMARY_OWNER, 4: ALREADY_OWNER; 2/3: held by someone else (DoNotQueue never queues).
    Ok(matches!(code, 1 | 4))
}

fn names_rule() -> zbus::Result<zbus::MatchRule<'static>> {
    let b = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .map_err(|_| zbus::Error::Address("bad sender".to_owned()))?
        .interface("org.freedesktop.DBus")
        .map_err(|_| zbus::Error::Address("bad interface".to_owned()))?
        .member("NameOwnerChanged")
        .map_err(|_| zbus::Error::Address("bad member".to_owned()))?
        .path("/org/freedesktop/DBus")
        .map_err(|_| zbus::Error::Address("bad path".to_owned()))?;
    Ok(b.build())
}

/// Outcome of [`start`].
pub enum StartOutcome {
    Running(Box<ControlRuntime>),
    NameTaken,
    Failed(String),
}

/// The running control server: the connection, shared state, root interface handle and the
/// `NameOwnerChanged` stream. [`Self::run`] serves it until shutdown or a requested restart.
pub struct ControlRuntime {
    conn: zbus::Connection,
    state: Arc<ControlState>,
    root: zbus::object_server::InterfaceRef<wire::Root>,
    names: Option<zbus::MessageStream>,
}

impl ControlRuntime {
    #[cfg(test)]
    pub fn state(&self) -> &Arc<ControlState> {
        &self.state
    }

    #[cfg(test)]
    pub fn connection(&self) -> &zbus::Connection {
        &self.conn
    }

    /// Run the coalescer, credential invalidation and connection lifetime in one owned task.
    pub async fn run(mut self) {
        let shutdown = self.state.shutdown.clone();
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        let snap = self.state.snapshot();
        let mut last_generation = snap.generation;
        let mut last_dirty = !snap.deltas.is_empty();
        let mut last_lang = self.state.ui_language();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    self.state.viewers.close_all();
                    break;
                }
                () = self.state.restart.notified() => {
                    // Let the reply to `Restart` leave the socket before the daemon stops.
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if self.state.reset_start_limit {
                        crate::reset_start_limit().await;
                    }
                    shutdown.cancel();
                    break;
                }
                msg = next_name_message(&mut self.names) => {
                    if let Some(m) = msg {
                        if let Some((name, _old, _new)) = auth::name_owner_changed(&m) {
                            self.state.invalidate_peer(&name);
                            self.state.viewers.close_owner(&name);
                        }
                    } else {
                        tracing::warn!("control1: NameOwnerChanged stream ended; cached peers stay until they disconnect");
                        self.names = None;
                    }
                }
                _ = ticker.tick() => {
                    let kinds = self.coalesce(&mut last_generation, &mut last_dirty, &mut last_lang).await;
                    if !kinds.is_empty()
                        && let Err(e) = wire::RootSignals::changed(&self.root, kinds.names()).await
                    {
                        tracing::debug!(error = %e, "control1: Changed signal not sent");
                    }
                }
            }
        }
        let _ =
            tokio::time::timeout(Duration::from_millis(500), self.conn.graceful_shutdown()).await;
    }

    async fn coalesce(
        &self,
        last_generation: &mut u64,
        last_dirty: &mut bool,
        last_lang: &mut String,
    ) -> ChangedKinds {
        let mut kinds = self.state.changed.take();
        let snap = self.state.snapshot();
        if snap.generation != *last_generation {
            *last_generation = snap.generation;
            kinds |= ChangedKinds::SETTINGS | ChangedKinds::PROFILES | ChangedKinds::COMMANDS;
        }
        let dirty = !snap.deltas.is_empty();
        let lang = self.state.ui_language();
        let dirty_changed = dirty != *last_dirty;
        let lang_changed = lang != *last_lang;
        *last_dirty = dirty;
        *last_lang = lang;
        if dirty_changed {
            let iface = self.root.get().await;
            let _ = iface.dirty_changed(self.root.signal_emitter()).await;
        }
        if lang_changed {
            let iface = self.root.get().await;
            let _ = iface.ui_language_changed(self.root.signal_emitter()).await;
        }
        kinds
    }
}

async fn next_name_message(stream: &mut Option<zbus::MessageStream>) -> Option<zbus::Message> {
    match stream.as_mut() {
        Some(s) => match s.next().await {
            Some(Ok(m)) => Some(m),
            Some(Err(_)) | None => None,
        },
        None => std::future::pending().await,
    }
}

/// Connect, register the eight interfaces and claim `org.gorca.Control1` without stealing.
pub async fn start(address: &str, mut config: ControlConfig) -> StartOutcome {
    let builder = match zbus::connection::Builder::address(address) {
        Ok(b) => b
            .max_queued(gorca_dbus::MAX_QUEUED)
            .method_timeout(Duration::from_secs(10)),
        Err(e) => return StartOutcome::Failed(e.to_string()),
    };
    let conn = match builder.build().await {
        Ok(c) => c,
        Err(e) => return StartOutcome::Failed(e.to_string()),
    };
    let credentials: Arc<dyn CredentialSource> = config
        .credentials
        .take()
        .unwrap_or_else(|| Arc::new(SystemCredentials::new(conn.clone())));
    let state = Arc::new(ControlState::new(config, credentials));
    let at = async {
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::Root {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::SettingsIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::ProfilesIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::DictionariesIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::SymbolsIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::SpeechIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::CommandsIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        conn.object_server()
            .at(
                CONTROL1_PATH,
                wire::ExtensionsIface {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        Ok::<_, zbus::Error>(())
    };
    if let Err(e) = at.await {
        return StartOutcome::Failed(e.to_string());
    }
    // Subscribe before claiming the name so a later replacement is observed.
    let names = match names_rule() {
        Ok(rule) => match tokio::time::timeout(
            Duration::from_secs(5),
            zbus::MessageStream::for_match_rule(rule, &conn, Some(256)),
        )
        .await
        {
            Ok(Ok(s)) => Some(s),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "control1: cannot watch NameOwnerChanged");
                None
            }
            Err(_) => {
                tracing::warn!("control1: NameOwnerChanged subscription timed out");
                None
            }
        },
        Err(_) => None,
    };
    let deadline = Deadline(Instant::now() + Duration::from_secs(5));
    match request_name(&conn, deadline).await {
        Ok(true) => {}
        Ok(false) => return StartOutcome::NameTaken,
        Err(e) => return StartOutcome::Failed(e),
    }
    let root = match conn
        .object_server()
        .interface::<_, wire::Root>(CONTROL1_PATH)
        .await
    {
        Ok(r) => r,
        Err(e) => return StartOutcome::Failed(e.to_string()),
    };
    StartOutcome::Running(Box::new(ControlRuntime {
        conn,
        state,
        root,
        names,
    }))
}

/// Whether Control1 is enabled for these options: off in shadow mode and without a session bus.
pub(crate) fn control_enabled(opts: &Options) -> bool {
    !opts.shadow && opts.session_address.is_some()
}

/// Wire Control1 into the daemon: off in shadow mode and without a session bus. The name is
/// claimed with `DoNotQueue`; if another process owns it, log once and keep running without it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wire_control(tasks: &mut TaskSet, opts: &Options, surface: ControlSurface) {
    if !control_enabled(opts) {
        if opts.shadow {
            tracing::info!("control1: off in shadow mode");
        } else {
            tracing::info!("control1: no session bus address; the control interface stays off");
        }
        return;
    }
    let Some(address) = opts.session_address.clone() else {
        return;
    };
    gorca_rt::guard::check(&address);
    let ControlSurface {
        profile_cell,
        settings,
        read_view,
        changed,
        control,
        speech,
        counters: counters_snapshot,
        diag,
        layout,
        safe_mode,
        restart_requested,
        shutdown,
        content,
        plugin_env,
        viewer_gate,
    } = surface;
    let mut cfg = ControlConfig::new(profile_cell, settings, read_view, shutdown.clone());
    cfg.control = Some(control);
    cfg.speech = speech;
    cfg.no_cues = opts.no_cues;
    cfg.env_language = opts.env_language.clone();
    cfg.safe_mode = safe_mode;
    cfg.layout = layout;
    cfg.restart_requested = restart_requested;
    cfg.diagnostics = Some(Arc::new(RealDiagnostics {
        counters: counters_snapshot,
        diag,
    }));
    cfg.changed = changed;
    cfg.reset_start_limit = true;
    cfg.content = content;
    cfg.plugin_env = plugin_env;
    cfg.viewer_gate = Some(viewer_gate);
    // The default credentials source uses the control connection itself; `start` installs it.
    let started = tokio::time::timeout(Duration::from_secs(5), start(&address, cfg)).await;
    match started {
        Ok(StartOutcome::Running(rt)) => {
            tracing::info!(
                name = CONTROL1_NAME,
                path = CONTROL1_PATH,
                "control1: serving"
            );
            tasks.spawn_graceful("control1", rt.run());
        }
        Ok(StartOutcome::NameTaken) => {
            tracing::info!(
                name = CONTROL1_NAME,
                "control1: the name is owned by another process; running without it"
            );
        }
        Ok(StartOutcome::Failed(e)) => {
            tracing::warn!(error = %e, "control1: cannot start; running without it");
        }
        Err(_) => {
            tracing::warn!("control1: connecting to the session bus timed out; running without it");
        }
    }
}

/// The daemon parts [`wire_control`] needs (one struct to keep the signature readable).
pub(crate) struct ControlSurface {
    pub profile_cell: Arc<ProfileCell>,
    pub settings: Arc<ArcSwap<Settings>>,
    pub read_view: Arc<ArcSwap<ControlReadView>>,
    pub changed: Arc<ChangedNotifier>,
    pub control: mpsc::Sender<ControlMsg>,
    pub speech: Option<SpeechHandle>,
    pub counters: counters::SnapshotFn,
    pub diag: Option<DiagWiring>,
    pub layout: StateLayout,
    pub safe_mode: bool,
    pub restart_requested: Arc<AtomicBool>,
    pub shutdown: CancellationToken,
    pub content: Option<mpsc::Sender<ContentEdit>>,
    pub plugin_env: Option<gorca_plugin_host::admin::Env>,
    pub viewer_gate: Arc<gorca_core::viewer::ViewerGate>,
}

impl std::fmt::Debug for RealDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealDiagnostics")
            .field("has_bundle_writer", &self.diag.is_some())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ControlConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlConfig")
            .field("safe_mode", &self.safe_mode)
            .field("peer_uid", &self.peer_uid)
            .field("no_cues", &self.no_cues)
            .field("reset_start_limit", &self.reset_start_limit)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ControlState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlState")
            .field("safe_mode", &self.safe_mode)
            .field("peer_uid", &self.peer_uid)
            .field("has_control", &self.control.is_some())
            .field("has_speech", &self.speech.is_some())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ControlRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlRuntime")
            .field("watching_names", &self.names.is_some())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for StartOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartOutcome::Running(rt) => f.debug_tuple("Running").field(rt).finish(),
            StartOutcome::NameTaken => f.write_str("NameTaken"),
            StartOutcome::Failed(e) => f.debug_tuple("Failed").field(e).finish(),
        }
    }
}

impl std::fmt::Debug for ControlSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlSurface")
            .field("safe_mode", &self.safe_mode)
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

/// Helper used by the config task to notify change kinds without touching private fields.
pub(crate) fn notify_settings_reload(changed: &ChangedNotifier) {
    changed.notify(
        ChangedKinds::SETTINGS
            | ChangedKinds::PROFILES
            | ChangedKinds::COMMANDS
            | ChangedKinds::EXTENSIONS,
    );
}

pub(crate) fn notify_text_reload(changed: &ChangedNotifier) {
    changed.notify(ChangedKinds::DICTIONARIES | ChangedKinds::SYMBOLS);
}

#[cfg(test)]
mod tests;
