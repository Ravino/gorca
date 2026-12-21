// SPDX-License-Identifier: GPL-3.0-or-later
//! User input profiles in the Reader (ADR-0032 section 3.1, UP-1..UP-9): the focus scope key,
//! the precedence table, pinned focus mode, session suspension, the persistent toggle write and
//! its confirmations, and the `explain` line.
//!
//! The metadata lives in `gorca_config::input_profile`; the writer in the daemon config task.
//! Here the map is read once per focus change (one hash lookup, G-P8) and never carries the host
//! or application name into a log (UP-9).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_config::input_profile::{InputMode, ProfileKey, app_key_owned};
use gorca_config::{InputProfileEdit, InputProfileReport};
use gorca_i18n::{MsgId as M, msg, t};
use gorca_model::{DocId, Lookup};

use super::state::{ConfigRequest, InputProfileOutcome, InputProfileSaved, SaveInputProfile};
use crate::browse::{FocusCause, WebEv, WebMode};
use crate::mode::{Mode, WebCursor};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// A toggle write waits this long for the config task before giving up.
pub const INPUT_PROFILE_SAVE_TIMEOUT: Duration = Duration::from_secs(10);

// ---- the precedence table (ADR-0032 UP-4, G-P1) -----------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DecisionLayer {
    /// gorca's own modal UI (actions menu, chooser, learn mode, pass-next-key) owns the grabs.
    ModalUi,
    /// The user's session override suspends the pin of this scope.
    Suspended,
    /// A Site input profile decided.
    Site,
    /// An App input profile decided.
    App,
    /// The add-on policy (item focus and pass sets), gated by `browse.addon_input`.
    AddonPolicy,
    /// ADR-0016 settings and the global defaults.
    Settings,
}

/// The facts the precedence table looks at. One row per layer of UP-4.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PrecedenceFacts {
    /// gorca's own modal UI is open (learn mode, pass-next-key, actions menu, chooser).
    pub modal_ui: bool,
    /// The focus has a scope (not gorca UI, not the gorca process, not no focus).
    pub has_scope: bool,
    /// The pin of this scope was suspended with `gorca+Space` in this session.
    pub suspended: bool,
    /// The user's Site input profile of this focus, if any.
    pub site_mode: Option<InputMode>,
    /// The user's App input profile of this focus, if any.
    pub app_mode: Option<InputMode>,
    /// `browse.addon_input`.
    pub addon_input: bool,
    /// An add-on declares an item-focus or pass-key policy in this scope.
    pub addon_applies: bool,
    /// What ADR-0016 settings and the defaults would do without a profile or add-on.
    pub settings_focus: bool,
}

/// The effective decision of the precedence table.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PrecedenceDecision {
    pub layer: DecisionLayer,
    /// Pinned focus mode (the grab set is reduced, documents enter focus).
    pub pin_focus: bool,
    /// Every add-on pass set in scope is inactive (item-focus policy still applies).
    pub addon_keys_off: bool,
    /// The add-on policy is honoured in this scope.
    pub addon_policy: bool,
    /// ADR-0016 settings/defaults decide the mode.
    pub defaults_focus: bool,
}

/// ADR-0032 UP-4: modal UI > session suspension > user profile (Site before App) > add-on
/// policy (gated by `browse.addon_input`) > ADR-0016 settings and defaults.
#[allow(clippy::struct_excessive_bools)]
pub fn precedence(f: PrecedenceFacts) -> PrecedenceDecision {
    let none = PrecedenceDecision {
        layer: DecisionLayer::Settings,
        pin_focus: false,
        addon_keys_off: false,
        addon_policy: false,
        defaults_focus: f.settings_focus,
    };
    if f.modal_ui {
        return PrecedenceDecision {
            layer: DecisionLayer::ModalUi,
            defaults_focus: false,
            ..none
        };
    }
    if !f.has_scope {
        return none;
    }
    let from_site = f.site_mode.is_some();
    let chosen = f.site_mode.or(f.app_mode);
    match chosen {
        Some(InputMode::PinFocus) => {
            if f.suspended {
                PrecedenceDecision {
                    layer: DecisionLayer::Suspended,
                    addon_policy: f.addon_input && f.addon_applies,
                    ..none
                }
            } else {
                PrecedenceDecision {
                    layer: if from_site {
                        DecisionLayer::Site
                    } else {
                        DecisionLayer::App
                    },
                    pin_focus: true,
                    addon_keys_off: false,
                    addon_policy: false,
                    defaults_focus: false,
                }
            }
        }
        Some(InputMode::AddonKeysOff) => PrecedenceDecision {
            layer: if from_site {
                DecisionLayer::Site
            } else {
                DecisionLayer::App
            },
            addon_keys_off: true,
            addon_policy: f.addon_input && f.addon_applies,
            defaults_focus: f.settings_focus,
            ..none
        },
        None => {
            if f.addon_input && f.addon_applies {
                PrecedenceDecision {
                    layer: DecisionLayer::AddonPolicy,
                    addon_policy: true,
                    ..none
                }
            } else {
                none
            }
        }
    }
}

// ---- focus scope and lookup -------------------------------------------------------------------

/// What the focused input profile is keyed by (UP-1) and what the toggle needs.
#[derive(Clone, Debug)]
#[allow(clippy::struct_excessive_bools)] // independent focus/identity facts of the scope
pub(crate) struct ScopeInfo {
    /// The focused web document, when the focus is in one.
    pub doc: Option<DocId>,
    /// The document's site profile key (origin), when its URL is known (UP-1 Site).
    pub site_key: Option<ProfileKey>,
    /// The host shown in the site confirmation and the explain line.
    pub site_name: Option<Arc<str>>,
    /// Host and path, for add-on URL matching.
    pub site_address: Option<gorca_config::profiles::SiteAddress>,
    /// The application profile key (UP-1 App): verified identity or `name:<app name>`.
    pub app_key: ProfileKey,
    /// The application's display name (self-reported name, else the identity).
    pub app_display: Arc<str>,
    /// The application identity as a plugin scope sees it, and whether it is verified.
    pub plugin_app: Arc<str>,
    pub plugin_verified: bool,
    /// Verified identity evidence, same-uid and terminal-node facts of the peer (ADR-0031
    /// §2.11.3): the same inputs the daemon's scope classifier uses for third-party app plugins.
    pub plugin_evidence: gorca_model::IdentityEvidence,
    pub plugin_same_uid: bool,
    pub plugin_has_terminal: bool,
    /// The focus is in a web document (the App profile then covers all its pages).
    pub in_document: bool,
}

impl ScopeInfo {
    /// The full URL (origin and path) a site add-on matches; no query or fragment (PC-5).
    fn site_url(&self) -> Option<Arc<str>> {
        let a = self.site_address.as_ref()?;
        let path = a.path.as_deref().unwrap_or("/");
        Some(Arc::from(format!("{}{path}", a.origin)))
    }
}

/// The effective user profile of the focused scope after session suspension.
#[derive(Clone, Debug)]
pub(crate) struct ProfileLookup {
    /// The key of the chosen entry (Site before App), even while suspended.
    pub key: Option<ProfileKey>,
    /// The mode written in the file.
    pub declared: Option<InputMode>,
    /// The mode in force; `None` while a pin is suspended.
    pub effective: Option<InputMode>,
    /// The pin of the chosen key is suspended in this session.
    pub suspended: bool,
}

impl ProfileLookup {
    fn none() -> Self {
        Self {
            key: None,
            declared: None,
            effective: None,
            suspended: false,
        }
    }
}

/// One pending `input.profile_toggle` write and the confirmation it will speak.
#[derive(Clone, Debug)]
pub(crate) struct PendingInputProfile {
    pub id: u64,
    pub confirmation: Confirmation,
    pub at: Instant,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConfirmKind {
    Removed,
    AddonOff,
    Pinned,
}

#[derive(Clone, Debug)]
pub(crate) struct Confirmation {
    pub key: ProfileKey,
    pub name: Arc<str>,
    pub kind: ConfirmKind,
}

impl Reader {
    /// The input profile switch: safe mode turns profiles off.
    pub(crate) fn input_profiles_disabled(&self) -> bool {
        self.cmd.input_profiles_off || self.safe_mode_active()
    }

    /// The application identity key of `app`, wait-free (one Arc clone when verified).
    fn input_app_identity(
        &self,
        app: gorca_model::AppId,
    ) -> (ProfileKey, Arc<str>, Arc<str>, bool) {
        let reported = self.dir.app_name(app);
        let exe = self.dir.app_exe(app);
        let key = app_key_owned(exe.as_ref(), reported.as_deref().unwrap_or(""));
        let display: Arc<str> = reported
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| Arc::from(key.as_text()));
        let name_for_scope: Arc<str> = reported
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| Arc::from(key.as_text()));
        let (plugin_app, verified) =
            crate::plugin_port::scope_identity(&name_for_scope, exe.as_ref());
        (key, display, plugin_app, verified)
    }

    /// The focused scope, if it has one (UP-1). `None` for no focus, gorca's own modes and the
    /// gorca process (SS-4); secret focus is still a scope for the pin but not for the toggle.
    pub(crate) fn input_scope_info(&self) -> Option<ScopeInfo> {
        let node = self.current_node()?;
        if matches!(self.mode, Mode::InputHelp { .. } | Mode::PassThrough { .. }) {
            return None;
        }
        let web_doc = (|| {
            let b = self.web.as_ref()?;
            let doc = b.mode.doc()?;
            let h = b.docs.get(doc)?;
            (h.app == node.app).then_some((doc, h.app))
        })();
        let app = web_doc.map_or(node.app, |(_, a)| a);
        if self.is_gorca_app(app) {
            return None;
        }
        let (app_key, app_display, plugin_app, plugin_verified) = self.input_app_identity(app);
        let site_address = self.web.as_ref().and_then(|b| {
            let doc = web_doc?.0;
            b.doc_sites.get(&doc).cloned()
        });
        let (site_key, site_name) = match &site_address {
            Some(a) => (
                Some(ProfileKey::Site(Arc::clone(&a.origin))),
                Some(Arc::clone(&a.host)),
            ),
            None => (None, None),
        };
        Some(ScopeInfo {
            doc: web_doc.map(|(d, _)| d),
            site_key,
            site_name,
            site_address,
            app_key,
            app_display,
            plugin_app,
            plugin_verified,
            plugin_evidence: self.dir.app_evidence(app),
            plugin_same_uid: self.dir.app_same_uid(app),
            plugin_has_terminal: self.dir.app_has_terminal(app),
            in_document: web_doc.is_some(),
        })
    }

    /// True when `app` is the gorca process itself (SS-4): its own UI is not a profile scope.
    fn is_gorca_app(&self, app: gorca_model::AppId) -> bool {
        if self.dir.owner(app) == crate::directory::Owner::Pid(std::process::id()) {
            return true;
        }
        if let Some(exe) = self.dir.app_exe(app)
            && (exe.eq_ignore_ascii_case("gorca") || exe.eq_ignore_ascii_case("gorca-daemon"))
        {
            return true;
        }
        self.dir
            .app_name(app)
            .is_some_and(|n| n.eq_ignore_ascii_case("gorca"))
    }

    /// The user profile lookup of a scope: Site before App, with the session suspension applied
    /// (one hash lookup, plus one for the App fallback of a web document).
    pub(crate) fn lookup_scope(&self, info: &ScopeInfo) -> ProfileLookup {
        if self.input_profiles_disabled() {
            return ProfileLookup::none();
        }
        let map = &self.cmd.input_profiles;
        let mut chosen = None;
        if let Some(site) = &info.site_key
            && let Some(mode) = map.get(site)
        {
            chosen = Some((site.clone(), mode, true));
        }
        if chosen.is_none()
            && let Some(mode) = map.get(&info.app_key)
        {
            chosen = Some((info.app_key.clone(), mode, false));
        }
        let Some((key, declared, _from_site)) = chosen else {
            return ProfileLookup::none();
        };
        let suspended = declared == InputMode::PinFocus && self.cmd.input_suspended.contains(&key);
        ProfileLookup {
            key: Some(key),
            declared: Some(declared),
            effective: (!suspended).then_some(declared),
            suspended,
        }
    }

    /// The lookup of the current focus, if it has a scope.
    pub(crate) fn lookup_focused(&self) -> (Option<ScopeInfo>, ProfileLookup) {
        match self.input_scope_info() {
            Some(info) => {
                let lookup = self.lookup_scope(&info);
                (Some(info), lookup)
            }
            None => (None, ProfileLookup::none()),
        }
    }

    /// True when the focused scope has an effective `pin-focus` profile (UP-2).
    pub(crate) fn input_pin_active(&self) -> bool {
        // The common case (no profiles configured): no scope lookup on a keypress path (G-P8).
        if self.cmd.input_profiles.is_empty() || self.input_profiles_disabled() {
            return false;
        }
        self.lookup_focused().1.effective == Some(InputMode::PinFocus)
    }

    /// True when the focused scope has an effective `addon-keys-off` profile (UP-2).
    pub(crate) fn input_addon_off(&self) -> bool {
        if self.cmd.input_profiles.is_empty() || self.input_profiles_disabled() {
            return false;
        }
        self.lookup_focused().1.effective == Some(InputMode::AddonKeysOff)
    }

    /// ADR-0032 UP-2: is web document `doc` of application `app` in a pinned focus scope?
    /// Called while a focus event or a document is being resolved, before the message's state
    /// sync: one lookup on the published map.
    pub(crate) fn input_pin_for_web(&self, doc: DocId, app: gorca_model::AppId) -> bool {
        if self.input_profiles_disabled() || self.cmd.input_profiles.is_empty() {
            return false;
        }
        let site = self
            .web
            .as_ref()
            .and_then(|b| b.doc_sites.get(&doc))
            .map(|a| ProfileKey::Site(Arc::clone(&a.origin)));
        let app_key = self.input_app_identity(app).0;
        let map = &self.cmd.input_profiles;
        let mut chosen = None;
        if let Some(site) = &site
            && let Some(mode) = map.get(site)
        {
            chosen = Some((site.clone(), mode));
        }
        if chosen.is_none()
            && let Some(mode) = map.get(&app_key)
        {
            chosen = Some((app_key, mode));
        }
        chosen.is_some_and(|(key, mode)| {
            mode == InputMode::PinFocus && !self.cmd.input_suspended.contains(&key)
        })
    }

    /// True when the current mode is a gorca modal that owns its grabs regardless of a pin.
    pub(crate) fn input_modal_mode(&self) -> bool {
        matches!(self.mode, Mode::InputHelp { .. } | Mode::PassThrough { .. })
    }

    /// After every message: bring the effective input profile, the web mode, the grab set and
    /// the announcement in line with the focus and the published map (ADR-0032 UP-2/UP-4/UP-8).
    pub(crate) fn input_profile_after(&mut self, fx: &mut ReaderEffects) {
        // Modal UI owns the grabs (UP-4 step 1); the pin is not touched while it is open.
        if self.input_modal_mode() {
            return;
        }
        // Nothing configured and nothing in effect: no scope lookup on a keypress path (G-P8).
        if self.cmd.input_profiles.is_empty()
            && !self.cmd.input_pin_active
            && !self.cmd.input_addon_off
            && self.cmd.input_announced_pin.is_none()
            && self.cmd.input_suspended.is_empty()
        {
            return;
        }
        // A suspension is session state of a pin that still exists (UP-4): a removed entry or a
        // mode changed by a reload ends it.
        {
            let cmd = &mut self.cmd;
            let map = &cmd.input_profiles;
            cmd.input_suspended
                .retain(|k| map.get(k).is_some_and(|m| m == InputMode::PinFocus));
        }
        let (_info, lookup) = self.lookup_focused();
        let new_pin = lookup.effective == Some(InputMode::PinFocus);
        let new_addon_off = lookup.effective == Some(InputMode::AddonKeysOff);
        let new_key = if new_pin { lookup.key.clone() } else { None };
        let old_pin = self.cmd.input_pin_active;
        let old_addon_off = self.cmd.input_addon_off;
        let old_key = self.cmd.input_pin_key.clone();
        let pin_changed = old_pin != new_pin || old_key != new_key;
        let addon_changed = old_addon_off != new_addon_off;
        if !pin_changed && !addon_changed {
            return;
        }
        // A pin being added/entered: make sure the document enters pinned focus mode at once
        // (a focus event already did it when it knew the profile).
        if new_pin && pin_changed {
            self.input_web_pin(fx);
        }
        // A pin going away: suspension (`sticky`) or removal leaves browse mode at the pinned
        // node; focus leaving the scope has already moved the web layer.
        if old_pin && !new_pin {
            let sticky = lookup.suspended && lookup.key.is_some();
            self.input_web_unpin(sticky, fx);
        }
        self.cmd.input_pin_active = new_pin;
        self.cmd.input_addon_off = new_addon_off;
        self.cmd.input_pin_key.clone_from(&new_key);
        // One announcement per entry into a pinned scope (UP-8); a toggle confirmation is
        // command feedback and sets `input_announced_pin` itself to stay silent here.
        if new_pin {
            if self.cmd.input_announced_pin.as_ref() != new_key.as_ref() {
                self.announce_input_pinned(fx);
            }
            self.cmd.input_announced_pin.clone_from(&new_key);
        } else {
            self.cmd.input_announced_pin = None;
        }
        // A profile add-on-off change is silent (UP-8): sync without announcing.
        if addon_changed {
            self.web_sync_pass(fx, false);
        }
        // The grab set follows the effective profile (pinned set, normal set, or the pass set
        // that comes back after a suspended pin).
        fx.push(ReaderEffect::SetGrabSet(self.current_grabs()));
        crate::browse::passkeys::grab_set_before_speech(fx);
        // The mode word of a pinned document is never "browse" (the pin ignores automatic
        // changes); a stale pending word is dropped.
        if new_pin && let Some(b) = self.web.as_mut() {
            b.pending_word = None;
        }
        // The pass set may have become active in browse mode again after a suspension or a
        // removal that changed the mode; the reader syncs it too so the keys follow at once.
        if pin_changed || addon_changed {
            self.web_sync_pass_grabs(fx);
            crate::browse::passkeys::grab_set_before_speech(fx);
        }
    }

    /// Enter pinned focus mode for the focused web document, if it is not there already.
    fn input_web_pin(&mut self, fx: &mut ReaderEffects) {
        let Some(info) = self.input_scope_info() else {
            return;
        };
        let Some(doc) = info.doc else {
            return;
        };
        let target = {
            let Some(b) = self.web.as_ref() else {
                return;
            };
            match b.mode {
                WebMode::Focus {
                    doc: d,
                    cause: FocusCause::Pinned,
                    ..
                } if d == doc => None,
                WebMode::Browse {
                    doc: d, cur, scope, ..
                } if d == doc => Some((doc, cur.node, cur, scope)),
                WebMode::Focus {
                    doc: d,
                    node,
                    resume,
                    scope,
                    ..
                } if d == doc => Some((doc, node, resume, scope)),
                WebMode::Loading { doc: Some(d), .. } if d == doc => {
                    let root = b
                        .docs
                        .get(doc)
                        .and_then(|h| h.read.with(gorca_doc::web::WebDoc::root));
                    let node = b
                        .focus_node
                        .filter(|(fd, _)| *fd == doc)
                        .map(|(_, id)| id)
                        .or(root);
                    node.map(|n| {
                        (
                            doc,
                            n,
                            WebCursor { node: n, local: 0 },
                            crate::browse::Scope::Document,
                        )
                    })
                }
                WebMode::Inactive
                | WebMode::Loading { .. }
                | WebMode::Browse { .. }
                | WebMode::Focus { .. } => None,
            }
        };
        if let Some((doc, node, resume, scope)) = target {
            self.web_apply(
                WebEv::Pin {
                    doc,
                    node,
                    resume,
                    scope,
                },
                fx,
                true,
            );
            if let Some(b) = self.web.as_mut() {
                b.pending_word = None;
            }
        }
    }

    /// Leave pinned focus mode for browse mode at the pinned node (suspension or removal).
    fn input_web_unpin(&mut self, sticky: bool, fx: &mut ReaderEffects) {
        let Some(info) = self.input_scope_info() else {
            return;
        };
        let Some(doc) = info.doc else {
            return;
        };
        let pinned_doc = self.web.as_ref().and_then(|b| match b.mode {
            WebMode::Focus {
                doc: d,
                cause: FocusCause::Pinned,
                ..
            } => Some(d),
            WebMode::Inactive
            | WebMode::Loading { .. }
            | WebMode::Browse { .. }
            | WebMode::Focus { .. } => None,
        });
        if pinned_doc != Some(doc) {
            return;
        }
        self.web_apply(WebEv::Unpin { sticky }, fx, true);
    }

    /// `report.input_profile` (UP-8): the `input-pinned` cue, the word "pinned", or nothing.
    fn announce_input_pinned(&mut self, fx: &mut ReaderEffects) {
        match self.cmd.effective.report.input_profile {
            InputProfileReport::Cue => {
                fx.push(ReaderEffect::Cue(gorca_output_api::CueId::InputPinned));
            }
            InputProfileReport::Word => {
                let w = t(M::InputPinnedWord);
                self.say_queued(w, fx);
            }
            InputProfileReport::Off => {}
        }
    }

    /// `gorca+Space` in a pinned scope (UP-4 step 2): suspend or resume the pin of this scope.
    /// Returns false when the focus is not in a pinned profile: the normal mode toggle runs.
    pub(crate) fn input_pin_suspend_toggle(&mut self, fx: &mut ReaderEffects) -> bool {
        if self.input_modal_mode() {
            return false;
        }
        let Some(info) = self.input_scope_info() else {
            return false;
        };
        let lookup = self.lookup_scope(&info);
        if lookup.declared != Some(InputMode::PinFocus) {
            return false;
        }
        let Some(key) = lookup.key else {
            return false;
        };
        let kind = if key.is_site() { "site" } else { "app" };
        let verified = key.verified();
        if lookup.suspended {
            self.cmd.input_suspended.remove(&key);
            tracing::info!(
                target: "gorca_core::input_profile",
                what = "pin_resume",
                kind,
                verified,
            );
        } else {
            self.cmd.input_suspended.insert(key);
            self.say(t(M::InputPinSuspended), fx);
            tracing::info!(
                target: "gorca_core::input_profile",
                what = "pin_suspend",
                kind,
                verified,
            );
        }
        true
    }

    /// `input.profile_toggle` (UP-3): remove the existing entry of the focused scope, or create
    /// `addon-keys-off` when an add-on declares a pass set in scope, else `pin-focus`.
    pub(crate) fn profile_toggle(&mut self, fx: &mut ReaderEffects) {
        if self
            .cmd
            .input_profile_pending
            .as_ref()
            .is_some_and(|p| self.now.saturating_duration_since(p.at) < INPUT_PROFILE_SAVE_TIMEOUT)
        {
            self.say(t(M::ProfileSaveBusy), fx);
            return;
        }
        if self.input_profiles_disabled() {
            self.say(t(M::InputProfileUnavailable), fx);
            return;
        }
        let Some(info) = self.input_scope_info() else {
            self.say(t(M::InputProfileUnavailable), fx);
            return;
        };
        if self.input_focus_secret(&info) {
            self.say(t(M::InputProfileUnavailable), fx);
            return;
        }
        let lookup = self.lookup_scope(&info);
        let all_pages = |name: &Arc<str>| -> Arc<str> {
            if info.in_document {
                Arc::from(format!("{name}, {}", t(M::InputProfileAllPages)))
            } else {
                Arc::clone(name)
            }
        };
        let (edit, confirmation) = if let (Some(key), Some(mode)) = (lookup.key, lookup.declared) {
            let _ = mode;
            let name = if key.is_site() {
                info.site_name
                    .clone()
                    .unwrap_or_else(|| Arc::from(key.as_text()))
            } else {
                all_pages(&info.app_display)
            };
            (
                InputProfileEdit::Remove(key.clone()),
                Confirmation {
                    key,
                    name,
                    kind: ConfirmKind::Removed,
                },
            )
        } else {
            let primary = info
                .site_key
                .clone()
                .unwrap_or_else(|| info.app_key.clone());
            let name = if primary.is_site() {
                info.site_name
                    .clone()
                    .unwrap_or_else(|| Arc::from(primary.as_text()))
            } else {
                all_pages(&info.app_display)
            };
            let (mode, kind) = if self.input_addon_declares(&info) {
                (InputMode::AddonKeysOff, ConfirmKind::AddonOff)
            } else {
                (InputMode::PinFocus, ConfirmKind::Pinned)
            };
            (
                InputProfileEdit::Set(primary.clone(), mode),
                Confirmation {
                    key: primary,
                    name,
                    kind,
                },
            )
        };
        // Key text/name is never logged (UP-9): only the kind and mode.
        let kind = match &confirmation.kind {
            ConfirmKind::Removed => "remove",
            ConfirmKind::AddonOff => "set-addon-off",
            ConfirmKind::Pinned => "set-pin",
        };
        self.cmd.input_profile_seq = self.cmd.input_profile_seq.wrapping_add(1);
        let id = self.cmd.input_profile_seq;
        self.cmd.input_profile_pending = Some(PendingInputProfile {
            id,
            confirmation,
            at: self.now,
        });
        tracing::info!(
            target: "gorca_core::input_profile",
            what = "toggle_write",
            action = kind,
        );
        fx.push(ReaderEffect::Config(ConfigRequest::SaveInputProfile(
            Box::new(SaveInputProfile { id, edit }),
        )));
        fx.push(ReaderEffect::ArmTimer(
            self.now + INPUT_PROFILE_SAVE_TIMEOUT,
        ));
    }

    /// The answer to `SaveInputProfile`. Speaks the confirmation on success, or the refusal.
    pub(crate) fn input_profile_saved(&mut self, r: &InputProfileSaved, fx: &mut ReaderEffects) {
        let Some(pending) = self.cmd.input_profile_pending.take() else {
            return;
        };
        if pending.id != r.id {
            self.cmd.input_profile_pending = Some(pending);
            return;
        }
        match r.outcome {
            InputProfileOutcome::Written => {
                if let Some(profiles) = &r.profiles {
                    self.cmd.input_profiles = profiles.clone();
                }
                let c = &pending.confirmation;
                match c.kind {
                    ConfirmKind::Pinned => {
                        // The toggle confirmation is command feedback, not `report.input_profile`.
                        self.cmd.input_announced_pin = Some(c.key.clone());
                        let text = msg!(InputProfilePinned, name = c.name.as_ref());
                        self.say(&text, fx);
                    }
                    ConfirmKind::AddonOff => {
                        let text = msg!(InputProfileAddonOff, name = c.name.as_ref());
                        self.say(&text, fx);
                    }
                    ConfirmKind::Removed => {
                        self.cmd.input_suspended.remove(&c.key);
                        let text = msg!(InputProfileRemoved, name = c.name.as_ref());
                        self.say(&text, fx);
                    }
                }
                tracing::info!(
                    target: "gorca_core::input_profile",
                    what = "toggle_written",
                    action = match pending.confirmation.kind {
                        ConfirmKind::Pinned => "set-pin",
                        ConfirmKind::AddonOff => "set-addon-off",
                        ConfirmKind::Removed => "remove",
                    },
                );
            }
            InputProfileOutcome::FileChanged => {
                self.say(t(M::SettingsNotSavedChanged), fx);
            }
            InputProfileOutcome::NewerSchema => {
                self.say(t(M::SettingsNotSavedNewer), fx);
            }
            InputProfileOutcome::Failed => {
                self.say(t(M::SettingsSaveFailed), fx);
            }
            InputProfileOutcome::OutcomeUnknown => {
                self.say(t(M::SettingsSaveUnknown), fx);
            }
        }
    }

    /// A pending toggle write that got no answer in time stops blocking toggles and fails.
    pub(crate) fn input_profile_timer(&mut self, fx: &mut ReaderEffects) {
        let expired = self.cmd.input_profile_pending.as_ref().is_some_and(|p| {
            self.now.saturating_duration_since(p.at) >= INPUT_PROFILE_SAVE_TIMEOUT
        });
        if expired {
            self.cmd.input_profile_pending = None;
            self.say(t(M::SettingsSaveFailed), fx);
        }
    }

    /// True when the focus is a secret field (UP-3: the toggle is not available there).
    fn input_focus_secret(&self, info: &ScopeInfo) -> bool {
        if let (Some(doc), Some(b)) = (info.doc, self.web.as_ref())
            && let Some((fd, fid)) = b.focus_node
            && fd == doc
            && let Some(h) = b.docs.get(doc)
            && h.read.with(|d| crate::speakable::secret(d, fid))
        {
            return true;
        }
        let Some(node) = self.current_node() else {
            return false;
        };
        if let Lookup::Hit(snap) = self.dir.lookup(node) {
            if gorca_present::is_secret_role(crate::nodekind::role_of(&snap)) || snap.is_sensitive()
            {
                return true;
            }
            let entry = self.fused_entry(&snap);
            return crate::present::node::is_secret(&entry, &snap);
        }
        false
    }

    /// Does any add-on declare a pass-key set in this scope (active or not)? Informs whether
    /// the toggle writes `addon-keys-off` (UP-3).
    fn input_addon_declares(&self, info: &ScopeInfo) -> bool {
        let Some(service) = &self.plugins else {
            return false;
        };
        let site = info.site_key.is_some();
        let scope = crate::plugin_port::ScopeSpec {
            app: Arc::clone(&info.plugin_app),
            url: if site { info.site_url() } else { None },
            engine: 0,
            verified: info.plugin_verified,
            doc: site,
            generation: 0,
            evidence: info.plugin_evidence.clone(),
            same_uid: info.plugin_same_uid,
            has_terminal: info.plugin_has_terminal,
        };
        service.declares_pass(&scope)
    }

    /// ADR-0032 UP-7: the active input profile and its origin, for `profiles.announce` (the
    /// full stack explain). `None` when no profile covers the focus.
    pub(crate) fn input_profile_explain(&self) -> Option<String> {
        let info = self.input_scope_info()?;
        let lookup = self.lookup_scope(&info);
        let (Some(key), Some(mode)) = (lookup.key, lookup.declared) else {
            return None;
        };
        let mode_word = match mode {
            InputMode::PinFocus => t(M::InputProfileModePin),
            InputMode::AddonKeysOff => t(M::InputProfileModeAddonOff),
        };
        if key.is_site() {
            Some(msg!(
                InputProfileExplainSite,
                mode = mode_word,
                origin = key.as_text()
            ))
        } else {
            Some(msg!(
                InputProfileExplainApp,
                mode = mode_word,
                name = info.app_display.as_ref(),
                identity = key.as_text()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn facts() -> PrecedenceFacts {
        PrecedenceFacts {
            has_scope: true,
            addon_input: true,
            ..PrecedenceFacts::default()
        }
    }

    #[allow(clippy::fn_params_excessive_bools)]
    fn expect(
        f: PrecedenceFacts,
        layer: DecisionLayer,
        pin_focus: bool,
        addon_keys_off: bool,
        addon_policy: bool,
        defaults_focus: bool,
    ) {
        let d = precedence(f);
        assert_eq!(
            (
                d.layer,
                d.pin_focus,
                d.addon_keys_off,
                d.addon_policy,
                d.defaults_focus
            ),
            (
                layer,
                pin_focus,
                addon_keys_off,
                addon_policy,
                defaults_focus
            ),
            "{f:?}"
        );
    }

    /// G-P1: the precedence table of UP-4, every row and pair, highest layer first.
    #[test]
    fn g_p1_every_row_and_pair_of_the_precedence_table() {
        use DecisionLayer::{AddonPolicy, App, ModalUi, Settings, Site, Suspended};
        use InputMode::{AddonKeysOff, PinFocus};

        // 1. Modal UI beats every other layer, including suspension and profiles.
        for settings_focus in [false, true] {
            expect(
                PrecedenceFacts {
                    modal_ui: true,
                    suspended: true,
                    site_mode: Some(PinFocus),
                    app_mode: Some(AddonKeysOff),
                    addon_applies: true,
                    settings_focus,
                    ..facts()
                },
                ModalUi,
                false,
                false,
                false,
                false,
            );
        }
        // No scope: gorca UI, no focus, the gorca process: settings/defaults only.
        for settings_focus in [false, true] {
            expect(
                PrecedenceFacts {
                    has_scope: false,
                    site_mode: Some(PinFocus),
                    app_mode: Some(PinFocus),
                    addon_applies: true,
                    settings_focus,
                    ..facts()
                },
                Settings,
                false,
                false,
                false,
                settings_focus,
            );
        }
        // 2. Session suspension beats the user profile; the add-on policy and defaults come back.
        for settings_focus in [false, true] {
            for addon_input in [false, true] {
                for addon_applies in [false, true] {
                    for (site_mode, app_mode, layer) in [
                        (Some(PinFocus), None, Suspended),
                        (None, Some(PinFocus), Suspended),
                        (Some(PinFocus), Some(PinFocus), Suspended),
                    ] {
                        expect(
                            PrecedenceFacts {
                                suspended: true,
                                site_mode,
                                app_mode,
                                addon_input,
                                addon_applies,
                                settings_focus,
                                ..facts()
                            },
                            layer,
                            false,
                            false,
                            addon_input && addon_applies,
                            settings_focus,
                        );
                    }
                }
            }
        }
        // 3. Site before App, for every pair of declared modes.
        for site_mode in [PinFocus, AddonKeysOff] {
            for app_mode in [None, Some(PinFocus), Some(AddonKeysOff)] {
                expect(
                    PrecedenceFacts {
                        site_mode: Some(site_mode),
                        app_mode,
                        addon_applies: true,
                        settings_focus: true,
                        ..facts()
                    },
                    Site,
                    site_mode == PinFocus,
                    site_mode == AddonKeysOff,
                    site_mode == AddonKeysOff,
                    site_mode == AddonKeysOff,
                );
            }
        }
        for app_mode in [PinFocus, AddonKeysOff] {
            expect(
                PrecedenceFacts {
                    app_mode: Some(app_mode),
                    addon_applies: true,
                    settings_focus: true,
                    ..facts()
                },
                App,
                app_mode == PinFocus,
                app_mode == AddonKeysOff,
                app_mode == AddonKeysOff,
                app_mode == AddonKeysOff,
            );
        }
        // A suspended pin only affects a pin; addon-keys-off is not a pin to suspend.
        expect(
            PrecedenceFacts {
                suspended: true,
                site_mode: Some(AddonKeysOff),
                app_mode: Some(PinFocus),
                addon_applies: true,
                ..facts()
            },
            Site,
            false,
            true,
            true,
            false,
        );
        // 4. The add-on policy needs both an add-on rule and `browse.addon_input`.
        for addon_input in [false, true] {
            for addon_applies in [false, true] {
                for settings_focus in [false, true] {
                    let applies = addon_input && addon_applies;
                    expect(
                        PrecedenceFacts {
                            addon_input,
                            addon_applies,
                            settings_focus,
                            ..facts()
                        },
                        if applies { AddonPolicy } else { Settings },
                        false,
                        false,
                        applies,
                        settings_focus,
                    );
                }
            }
        }
        // 5. ADR-0016 settings and defaults decide when nothing above does.
        expect(
            PrecedenceFacts {
                addon_input: false,
                addon_applies: true,
                settings_focus: false,
                ..facts()
            },
            Settings,
            false,
            false,
            false,
            false,
        );
        expect(
            PrecedenceFacts {
                addon_input: false,
                addon_applies: true,
                settings_focus: true,
                ..facts()
            },
            Settings,
            false,
            false,
            false,
            true,
        );
        // A pin never lets add-on policy or defaults change the mode; addon-keys-off keeps item
        // focus and defaults, and turns the pass sets off.
        for site_mode in [PinFocus, AddonKeysOff] {
            expect(
                PrecedenceFacts {
                    site_mode: Some(site_mode),
                    addon_input: true,
                    addon_applies: true,
                    settings_focus: true,
                    ..facts()
                },
                Site,
                site_mode == PinFocus,
                site_mode == AddonKeysOff,
                site_mode == AddonKeysOff,
                site_mode == AddonKeysOff,
            );
        }
    }

    /// The table is total: every combination of facts yields one consistent decision.
    #[test]
    fn g_p1_the_table_is_total_and_a_pin_is_never_both_modes() {
        let modes = [
            None,
            Some(InputMode::PinFocus),
            Some(InputMode::AddonKeysOff),
        ];
        for modal_ui in [false, true] {
            for has_scope in [false, true] {
                for suspended in [false, true] {
                    for site_mode in modes {
                        for app_mode in modes {
                            for addon_input in [false, true] {
                                for addon_applies in [false, true] {
                                    for settings_focus in [false, true] {
                                        let f = PrecedenceFacts {
                                            modal_ui,
                                            has_scope,
                                            suspended,
                                            site_mode,
                                            app_mode,
                                            addon_input,
                                            addon_applies,
                                            settings_focus,
                                        };
                                        let d = precedence(f);
                                        assert!(!(d.pin_focus && d.addon_keys_off), "{f:?}");
                                        if d.pin_focus {
                                            assert!(
                                                matches!(
                                                    d.layer,
                                                    DecisionLayer::Site | DecisionLayer::App
                                                ),
                                                "{f:?}"
                                            );
                                        }
                                        if modal_ui || !has_scope {
                                            assert!(!d.pin_focus && !d.addon_keys_off, "{f:?}");
                                        }
                                        if d.layer == DecisionLayer::AddonPolicy {
                                            assert!(d.addon_policy && addon_input && addon_applies);
                                        }
                                        if d.addon_policy {
                                            assert!(f.addon_input && f.addon_applies, "{f:?}");
                                        }
                                        if suspended
                                            && has_scope
                                            && !modal_ui
                                            && site_mode
                                                .or(app_mode)
                                                .is_some_and(|m| m == InputMode::PinFocus)
                                        {
                                            assert_eq!(d.layer, DecisionLayer::Suspended, "{f:?}");
                                            assert!(!d.pin_focus, "{f:?}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
