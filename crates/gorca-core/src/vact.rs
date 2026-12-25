// SPDX-License-Identifier: GPL-3.0-or-later
//! Virtual actions in the core (ADR-0028): the actions menu (L4), the Enter rule (VA-P1), the
//! declarative plan executor, destructive confirmation and the audit line.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_config::{Confirmations, DestructiveWarning};
use gorca_i18n::{MsgId as M, msg, t};
use gorca_input_api::{KeyClass, KeyIntent, PressKind};
use gorca_model::sem::SemRole;
use gorca_model::{
    DocAction, DocId, DocNodeId, NodeKey, SynthKind, VActAim, VActButton, VActKind, VActStep,
    VActTarget, VAction, VActs, VSelector,
};
use gorca_output_api::{Button, CueId, IfCovered, OutcomeKind, PointerError};

use crate::WebEffect;
use crate::commands::{AtAct, PointerAtReq, PointerDone};
use crate::commands::{CoreCmd, Pending, PointerAim};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

const KEY_UP: u32 = 0xff52;
const KEY_DOWN: u32 = 0xff54;
const KEY_HOME: u32 = 0xff50;
const KEY_END: u32 = 0xff57;
const KEY_RETURN: u32 = 0xff0d;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_SPACE: u32 = 0x20;
const KEY_ESCAPE: u32 = 0xff1b;
const KEY_TAB: u32 = 0xff09;
const KEY_ISO_LEFT_TAB: u32 = 0xff55;
const STEP_DEADLINE: Duration = Duration::from_millis(150);
const CONFIRM_WINDOW: Duration = Duration::from_secs(2);
const BOUNCE_WINDOW: Duration = Duration::from_millis(300);

/// Runtime capability gate of virtual actions (ADR-0028 VA-1 and §2.7): the feature switch,
/// the pointer service (helper pointer capability and `[vactions] pointer`) and key injection
/// (no backend yet, always false). One value threaded through hints, the menu and the executor.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent capability gates of ADR-0028
pub(crate) struct VactAvail {
    pub enabled: bool,
    pub pointer: bool,
    pub keys: bool,
    /// Virtual buttons are presented as a browse / quick-nav / elements / object-nav stop
    /// (`[vactions] enabled` and `report.virtual_buttons`, ADR-0028 §2.2.1).
    pub buttons: bool,
}

impl VactAvail {
    /// Default availability: feature on, pointer and key injection present (tests and test
    /// helpers without a Reader).
    #[cfg(test)]
    pub(crate) const fn all() -> Self {
        Self {
            enabled: true,
            pointer: true,
            keys: true,
            buttons: true,
        }
    }

    /// True when `vacts` has at least one action this runtime can perform.
    pub(crate) fn any(self, vacts: &VActs) -> bool {
        self.enabled && vacts.has_available(self.pointer, self.keys)
    }
}

/// Host signature captured at run start: a rename or role change cancels the plan (PA-3).
type HostSig = (SemRole, Option<Arc<str>>);

/// The synthetic virtual button of a document node: `(host mirror node, owner-local action
/// id)`. `None` for every observed node and synthetic container.
pub(crate) fn vbutton_of(doc: &gorca_doc::web::WebDoc, id: DocNodeId) -> Option<(DocNodeId, u16)> {
    match &doc.node(id)?.synth()?.kind {
        SynthKind::Button { host, action } => Some((*host, *action)),
        SynthKind::Container { .. } => None,
    }
}

/// A synthetic node (container or button) exists only in the published view: it is never sent
/// to a connector and never matched by a selector (ADR-0028 VA-6, ADR-0029 SN-I1).
pub(crate) fn is_synthetic(doc: &gorca_doc::web::WebDoc, id: DocNodeId) -> bool {
    doc.node(id).is_some_and(|v| v.synth().is_some())
}

/// True when `id` is a virtual button that is not a stop under `avail` (the feature gate off or
/// `report.virtual_buttons = false`, ADR-0028 §2.2.1).
pub(crate) fn hidden_vbutton(
    doc: &gorca_doc::web::WebDoc,
    id: DocNodeId,
    avail: VactAvail,
) -> bool {
    !avail.buttons && vbutton_of(doc, id).is_some()
}

/// One row of the L4 actions menu.
#[derive(Clone, Debug)]
pub(crate) struct VactItem {
    pub text: String,
    pub group: Option<String>,
    pub available: bool,
    pub reason: Option<&'static str>,
    pub choice: VactChoice,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum VactChoice {
    /// A native action of the connector (`L1`): the default action path.
    Native { doc: DocId, node: DocNodeId },
    /// An offered action (`L2`).
    Virtual {
        host: NodeKey,
        host_doc: Option<(DocId, DocNodeId)>,
        action: VAction,
        selectors: Vec<VSelector>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct VactMenu {
    pub target_name: String,
    pub items: Vec<VactItem>,
    pub index: usize,
    pub spoken_group: Option<String>,
    /// Set while the menu is the confirming surface of a destructive action: host, action id
    /// and the deadline of the second press (VS-8: within 2 s).
    pub confirming: Option<(NodeKey, u16, Instant)>,
}

/// The user gesture that opened a destructive confirmation (VS-8): only the same gesture
/// completes the second press.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConfirmGesture {
    /// Enter on a virtual button in browse mode (`browse.activate`).
    BrowseActivate,
    /// `review.activate` on a virtual button.
    ReviewActivate,
    /// Activation of a virtual button from the elements list (the list stays open for the
    /// confirmation, so the same chooser activation completes it).
    ElementsList,
    /// `vactions.primary`.
    Primary,
}

/// A virtual-action plan in flight (VM-7/VM-8, PA-1..PA-5).
#[derive(Clone, Debug, Default)]
pub(crate) enum VactRun {
    #[default]
    Idle,
    Confirming {
        run: u64,
        host: NodeKey,
        doc: Option<(DocId, DocNodeId)>,
        action: VAction,
        selectors: Vec<VSelector>,
        until: Instant,
        /// The gesture that started the confirmation: only the same gesture completes the
        /// second press.
        gesture: ConfirmGesture,
    },
    Stepping {
        run: u64,
        host: NodeKey,
        doc: Option<(DocId, DocNodeId)>,
        action: VAction,
        selectors: Vec<VSelector>,
        index: usize,
        started: Instant,
        deadline: Instant,
        pending: VactWait,
        moved: bool,
        await_node: Option<DocNodeId>,
        await_before: HashSet<DocNodeId>,
        /// Document revision of the last await scan (skip the walk while unchanged).
        await_rev: u64,
        /// Host role and name when the run started (PA-3 revalidation).
        host_sig: Option<HostSig>,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum VactWait {
    None,
    Pointer,
    Await,
}

impl Default for VactState {
    fn default() -> Self {
        Self {
            menu: None,
            run: VactRun::Idle,
            next_run: 0,
            last_gesture: None,
            last_idle: 0,
        }
    }
}

impl VactRun {
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self, VactRun::Idle)
    }
}

#[derive(Debug)]
pub(crate) struct VactState {
    pub menu: Option<VactMenu>,
    pub run: VactRun,
    pub next_run: u64,
    pub last_gesture: Option<(NodeKey, u16, Instant)>,
    pub last_idle: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum VactError {
    NotAvailable,
    Changed,
    MouseUnavailable,
    Covered,
    NoLocation,
    Busy,
    Cancelled,
}

#[derive(Clone, Debug)]
struct NodeInfo {
    key: Option<NodeKey>,
    doc: DocId,
    node: DocNodeId,
    name: Option<String>,
    role_word: Option<&'static str>,
    native: Vec<&'static str>,
    native_activatable: bool,
    vacts: Option<VActs>,
}

fn pointer_button(b: VActButton) -> Button {
    match b {
        VActButton::Left => Button::Left,
        VActButton::Middle => Button::Middle,
        VActButton::Right => Button::Right,
    }
}

fn kind_word(k: VActKind) -> &'static str {
    let id = match k {
        VActKind::Other | VActKind::Unknown(_) => M::VactionsKindOther,
        VActKind::Activate => M::VactionsKindActivate,
        VActKind::OpenMenu => M::VactionsKindOpenMenu,
        VActKind::Reply => M::VactionsKindReply,
        VActKind::Open => M::VactionsKindOpen,
        VActKind::Expand => M::VactionsKindExpand,
        VActKind::Toggle => M::VactionsKindToggle,
        VActKind::Copy => M::VactionsKindCopy,
        VActKind::React => M::VactionsKindReact,
        VActKind::Forward => M::VactionsKindForward,
        VActKind::Edit => M::VactionsKindEdit,
        VActKind::Select => M::VactionsKindSelect,
        VActKind::Delete => M::VactionsKindDelete,
        VActKind::Leave => M::VactionsKindLeave,
        VActKind::Block => M::VactionsKindBlock,
        VActKind::Send => M::VactionsKindSend,
        VActKind::Report => M::VactionsKindReport,
    };
    t(id)
}

fn is_interactive_role(r: gorca_model::sem::SemRole) -> bool {
    r.is_interactive()
}

fn view_role(v: &gorca_doc::web::NodeView<'_>) -> SemRole {
    v.data.map_or(v.role, |m| {
        if m.basis.known {
            m.basis.native
        } else {
            v.role
        }
    })
}

/// Whether the node itself has a native activation (link, form field, focusable, interactive
/// role or click owner). Used both for the cursor node and its activation target: a cursor on a
/// text anchor inside a button still belongs to that button (VA-P1 step 1).
fn natively_activatable_view(v: &gorca_doc::web::NodeView<'_>) -> bool {
    v.cats.intersects(
        gorca_doc::web::Cat::LINK
            | gorca_doc::web::Cat::FORM_FIELD
            | gorca_doc::web::Cat::FOCUSABLE,
    ) || is_interactive_role(view_role(v))
        || v.flags.contains(gorca_doc::web::NodeFlags::CLICKABLE)
}

fn is_secret_view(v: &gorca_doc::web::NodeView<'_>) -> bool {
    crate::speakable::node_is_secret(v)
}

/// The nearest node at or above `id` that carries virtual actions, walking at most 16 ancestors
/// (the same rule as [`Reader::vact_node_info`]). A secret node or secret ancestor hides the
/// whole subtree (`Err`).
pub(crate) fn host_vacts(
    doc: &gorca_doc::web::WebDoc,
    id: DocNodeId,
) -> Result<Option<(DocNodeId, Arc<VActs>)>, ()> {
    let mut node = id;
    for _ in 0..=16 {
        let Some(v) = doc.node(node) else {
            return Ok(None);
        };
        if is_secret_view(&v) {
            return Err(());
        }
        if let Some(arc) = v.data.and_then(|m| m.vacts.clone()) {
            return Ok(Some((node, arc)));
        }
        let Some(p) = doc.parent(node) else {
            return Ok(None);
        };
        node = p;
    }
    Ok(None)
}

/// Hint check shared by the focus presenter and browse lines: does `id` itself carry at least
/// one action available under `avail`? Ancestor hosts are deliberately not consulted here: a
/// message row's actions belong to that row, not to every text/run descendant, or the hint
/// would be spoken everywhere (M-1/M-3 owner feedback). Functional actions (`vact_node_info`)
/// still resolve the nearest host. Secret nodes and subtrees never hint.
pub(crate) fn node_has_available_vacts(
    doc: &gorca_doc::web::WebDoc,
    id: DocNodeId,
    avail: VactAvail,
) -> bool {
    if !avail.enabled {
        return false;
    }
    let Some(v) = doc.node(id) else {
        return false;
    };
    if crate::speakable::secret(doc, id) {
        return false;
    }
    v.data
        .and_then(|m| m.vacts.as_deref())
        .is_some_and(|acts| avail.any(acts))
}

impl Reader {
    // ---- lookup ---------------------------------------------------------------------

    /// The web node behind `key`, its native action words and offered actions. Walks the
    /// document ancestry (at most 16 hops) when the node itself carries no virtual actions, so a
    /// cursor on a text child reaches the host that has them.
    fn vact_node_info(&self, key: NodeKey) -> Option<NodeInfo> {
        let b = self.web.as_ref()?;
        let (doc, id) = b.join.get(key)?;
        self.vact_info_at(doc, id, Some(key))
    }

    /// The same for a document node that need not have a join entry of its own (a run leaf of a
    /// selectable row): the virtual-action host is found by walking the document tree.
    fn vact_info_at(
        &self,
        doc: DocId,
        id: DocNodeId,
        fallback_key: Option<NodeKey>,
    ) -> Option<NodeInfo> {
        let b = self.web.as_ref()?;
        let h = b.docs.get(doc)?;
        h.read.with(|d| {
            let v = d.node(id)?;
            if is_secret_view(&v) {
                return None;
            }
            let name = v
                .name
                .or_else(|| v.sem_ref().and_then(|e| e.name.as_deref()))
                .map(str::to_owned);
            let role_word = v
                .sem_ref()
                .and_then(|e| gorca_present::role_word_of(e, true))
                .map(t);
            let role = view_role(&v);
            let native_activatable = natively_activatable_view(&v);
            // The native menu lists the click entry only; named action classes are carried by
            // `invoke` steps (`DocAction::Invoke(ActionClass)`, G-4) and selected by the source
            // through `Action.GetName(i)`, never guessed here.
            let mut native: Vec<&'static str> = Vec::new();
            if v.flags.contains(gorca_doc::web::NodeFlags::CLICKABLE)
                || role == gorca_model::sem::SemRole::Link
            {
                native.push(t(M::VactionsNativeClick));
            }

            // Walk up to the nearest host that carries virtual actions, bounded by the document.
            let (host_id, host_vacts) = match host_vacts(d, id) {
                Ok(Some((host, acts))) => (host, Some((*acts).clone())),
                Ok(None) => (id, None),
                Err(()) => return None,
            };
            let host_key = b.join.key_of(doc, host_id).or(fallback_key);
            Some(NodeInfo {
                key: host_key,
                doc,
                node: host_id,
                name,
                role_word,
                native,
                native_activatable,
                vacts: host_vacts,
            })
        })
    }

    fn vact_target(&self) -> Option<(NodeKey, NodeInfo)> {
        let (key, _) = self.review_target()?;
        let info = self.vact_node_info(key)?;
        Some((key, info))
    }

    /// The runtime capability gate of virtual actions (VA-1 `[vactions] enabled`, `[vactions]
    /// pointer` and the helper pointer capability; no key injector backend exists yet).
    pub(crate) fn vact_avail(&self) -> VactAvail {
        let enabled = self.cmd.effective.vactions.enabled;
        let pointer = enabled
            && self.cmd.effective.vactions.pointer
            && self.mouse_unavailable_text().is_none();
        VactAvail {
            enabled,
            pointer,
            keys: false,
            buttons: enabled && self.cmd.effective.report.virtual_buttons,
        }
    }

    fn pointer_ready(&self) -> bool {
        self.vact_avail().pointer
    }

    fn action_available(&self, a: &VAction) -> bool {
        let av = self.vact_avail();
        av.enabled && a.available(av.pointer, av.keys)
    }

    fn action_unavailable_reason(&self, a: &VAction) -> &'static str {
        if !self.vact_avail().enabled || a.needs_keys() {
            t(M::VactionsNotAvailable)
        } else {
            t(M::VactionsMouseUnavailable)
        }
    }

    /// Current scope document: the browse document in browse mode, else the active document.
    fn vact_scope_doc(&self) -> Option<DocId> {
        let b = self.web.as_ref()?;
        match b.mode {
            crate::browse::WebMode::Browse { doc, .. } => Some(doc),
            crate::browse::WebMode::Inactive
            | crate::browse::WebMode::Loading { .. }
            | crate::browse::WebMode::Focus { .. } => b.active,
        }
    }

    /// The role and name of the host as it is now (PA-3: a rename or role change cancels).
    fn vact_host_sig(&self, doc: DocId, id: DocNodeId) -> Option<HostSig> {
        let b = self.web.as_ref()?;
        let h = b.docs.get(doc)?;
        h.read.with(|d| {
            let v = d.node(id)?;
            let role = v.data.map_or(v.role, |m| {
                if m.basis.known {
                    m.basis.native
                } else {
                    v.role
                }
            });
            let name = v
                .name
                .or_else(|| v.sem_ref().and_then(|e| e.name.as_deref()))
                .map(Arc::<str>::from);
            Some((role, name))
        })
    }

    // ---- actions menu (L4) ----------------------------------------------------------

    fn vact_build_items(&self, info: &NodeInfo, text_key: NodeKey) -> Vec<VactItem> {
        let mut items: Vec<VactItem> = Vec::new();
        // L1 native actions first, in the connector's order.
        for word in &info.native {
            items.push(VactItem {
                text: (*word).to_owned(),
                group: None,
                available: true,
                reason: None,
                choice: VactChoice::Native {
                    doc: info.doc,
                    node: info.node,
                },
            });
        }
        // L2 offered actions: first-party before third-party, then by owner id.
        if let Some(v) = &info.vacts {
            let mut acts: Vec<&VAction> = v.actions.iter().collect();
            acts.sort_by(|a, b| {
                (b.first_party(), a.owner.id.as_ref()).cmp(&(a.first_party(), b.owner.id.as_ref()))
            });
            let multi_owner = {
                let mut ids: Vec<&str> = acts.iter().map(|a| a.owner.id.as_ref()).collect();
                ids.sort_unstable();
                ids.dedup();
                ids.len() > 1
            };
            for a in acts {
                let available = self.action_available(a);
                let mut text = a.label.to_string();
                if !a.first_party() {
                    let kind = kind_word(a.kind);
                    let role = info.role_word.unwrap_or("");
                    let name = info.name.as_deref().unwrap_or("");
                    let t3 = msg!(
                        VactionsT3Item,
                        label = text.as_str(),
                        kind = kind,
                        role = role,
                        name = name
                    );
                    t3.trim().clone_into(&mut text);
                }
                if !available {
                    let un = t(M::VactionsUnavailable);
                    msg!(VactionsWithUnavailable, item = text.as_str(), reason = un)
                        .clone_into(&mut text);
                }
                let group = if multi_owner || !items.is_empty() {
                    Some(a.owner.name.to_string())
                } else {
                    None
                };
                items.push(VactItem {
                    text,
                    group,
                    available,
                    reason: (!available).then(|| self.action_unavailable_reason(a)),
                    choice: VactChoice::Virtual {
                        host: text_key,
                        host_doc: Some((info.doc, info.node)),
                        action: (*a).clone(),
                        selectors: v.selectors.clone(),
                    },
                });
            }
        }
        items
    }

    fn vact_menu_text(&mut self, title: bool) -> Option<String> {
        let m = self.vact.menu.as_mut()?;
        if m.items.is_empty() {
            return None;
        }
        let n = m.items.len();
        let i = m.index.min(n - 1);
        let item = &m.items[i];
        let group = item.group.clone();
        let mut item_text = item.text.clone();
        if let Some(g) = group
            && m.spoken_group.as_deref() != Some(g.as_str())
        {
            msg!(
                VactionsGrouped,
                group = g.as_str(),
                item = item_text.as_str()
            )
            .clone_into(&mut item_text);
            m.spoken_group = Some(g);
        }
        Some(if title {
            msg!(
                VactionsMenuEntry,
                item = item_text.as_str(),
                i = i + 1,
                n = n
            )
            .to_owned()
        } else {
            msg!(
                VactionsMenuItem,
                item = item_text.as_str(),
                i = i + 1,
                n = n
            )
            .to_owned()
        })
    }

    fn vact_refresh_grabs(&self, fx: &mut ReaderEffects) {
        fx.push(ReaderEffect::SetGrabSet(self.current_grabs()));
    }

    pub(crate) fn vactions_menu_open(&mut self, fx: &mut ReaderEffects) {
        if self.vact.menu.is_some() {
            self.vact_close_menu(false, fx);
        }
        if !self.cmd.effective.vactions.enabled {
            self.say_error(t(M::VactionsNotAvailable), fx);
            return;
        }
        let Some((key, info)) = self.vact_target() else {
            self.say(t(M::VactionsNone), fx);
            return;
        };
        let host_key = info.key.unwrap_or(key);
        let items = self.vact_build_items(&info, host_key);
        if items.is_empty() {
            self.say(t(M::VactionsNone), fx);
            return;
        }
        let target_name = info.name.unwrap_or_default();
        self.vact.menu = Some(VactMenu {
            target_name,
            items,
            index: 0,
            spoken_group: None,
            confirming: None,
        });
        self.vact_refresh_grabs(fx);
        if let Some(text) = self.vact_menu_text(true) {
            self.say(&text, fx);
        }
    }

    fn vact_close_menu(&mut self, speak_name: bool, fx: &mut ReaderEffects) {
        let Some(m) = self.vact.menu.take() else {
            return;
        };
        if speak_name && !m.target_name.is_empty() {
            self.say(&m.target_name, fx);
        }
        self.vact_refresh_grabs(fx);
    }

    fn vact_menu_move(&mut self, delta: isize, fx: &mut ReaderEffects) {
        let Some(m) = self.vact.menu.as_mut() else {
            return;
        };
        let n = m.items.len();
        if n == 0 {
            return;
        }
        m.index = if delta < 0 {
            (m.index + n - 1) % n
        } else {
            (m.index + 1) % n
        };
        if let Some(text) = self.vact_menu_text(false) {
            self.say(&text, fx);
        }
    }

    fn vact_menu_home(&mut self, end: bool, fx: &mut ReaderEffects) {
        let Some(m) = self.vact.menu.as_mut() else {
            return;
        };
        if m.items.is_empty() {
            return;
        }
        m.index = if end { m.items.len() - 1 } else { 0 };
        m.spoken_group = None;
        if let Some(text) = self.vact_menu_text(false) {
            self.say(&text, fx);
        }
    }

    fn vact_menu_letter(&mut self, ch: char, fx: &mut ReaderEffects) -> bool {
        let Some(m) = self.vact.menu.as_mut() else {
            return false;
        };
        let n = m.items.len();
        if n == 0 {
            return false;
        }
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        for step in 1..=n {
            let i = (m.index + step) % n;
            if m.items[i]
                .text
                .chars()
                .next()
                .is_some_and(|c| c.to_lowercase().next() == Some(lower))
            {
                m.index = i;
                m.spoken_group = None;
                if let Some(text) = self.vact_menu_text(false) {
                    self.say(&text, fx);
                }
                return true;
            }
        }
        false
    }

    fn vact_menu_enter(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let Some(m) = self.vact.menu.as_ref() else {
            return;
        };
        let Some(item) = m.items.get(m.index).cloned() else {
            return;
        };
        if !item.available {
            let reason = item.reason.unwrap_or_else(|| t(M::VactionsNotAvailable));
            self.say_error(reason, fx);
            return;
        }
        match item.choice.clone() {
            VactChoice::Native { doc, node } => {
                if let Some((key, info)) = self.vact_target() {
                    self.vact_record_origin(key, Some((info.doc, info.node)));
                }
                self.vact_close_menu(false, fx);
                fx.push(ReaderEffect::Web(WebEffect::Act {
                    doc,
                    node,
                    act: DocAction::Click,
                }));
            }
            VactChoice::Virtual {
                host,
                host_doc,
                action,
                selectors,
            } => {
                if action.kind.is_destructive() {
                    // VS-8: the second press must come within 2 s of the first; the deadline is
                    // stored in the menu and a timer emits VactionsCancelled on expiry.
                    let confirmed = self.vact.menu.as_ref().is_some_and(|m| {
                        m.confirming.is_some_and(|(h, id, until)| {
                            h == host && id == action.id && now <= until
                        })
                    });
                    if confirmed {
                        if let Some(m) = self.vact.menu.as_mut() {
                            m.confirming = None;
                        }
                        self.vact_close_menu(false, fx);
                        self.vact_run_destructive(host, host_doc, action, selectors, now, fx);
                    } else {
                        let until = now + CONFIRM_WINDOW;
                        if let Some(m) = self.vact.menu.as_mut() {
                            m.confirming = Some((host, action.id, until));
                        }
                        self.vact_warn(&action, now, fx);
                        fx.push(ReaderEffect::ArmTimer(until));
                    }
                    return;
                }
                if let Some(m) = self
                    .vact
                    .menu
                    .as_ref()
                    .and_then(|m| m.items.get(m.index))
                    .and_then(|it| match &it.choice {
                        VactChoice::Virtual { host_doc, .. } => *host_doc,
                        VactChoice::Native { .. } => None,
                    })
                {
                    self.vact_record_origin(host, Some(m));
                }
                self.vact_close_menu(false, fx);
                self.vact_start(host, host_doc, action, selectors, false, now, fx);
            }
        }
    }

    /// The actions menu steals keys while it is open (grabbed via `GrabSet::grab_all`). Returns
    /// true when the key was consumed by the menu; a gorca command closes the menu first and
    /// then falls through to its own handler.
    pub(crate) fn vact_on_key(
        &mut self,
        intent: &KeyIntent,
        now: Instant,
        fx: &mut ReaderEffects,
    ) -> bool {
        // VS-8: a pending destructive confirmation is completed by the SAME gesture within its
        // window, so the gesture's own key press must reach the command handler instead of
        // aborting the run first. Every other key still cancels it silently (PA-2).
        let same_gesture = match (&intent.class, &self.vact.run) {
            (KeyClass::Command(c), VactRun::Confirming { gesture, .. }) => match gesture {
                ConfirmGesture::BrowseActivate => *c == CoreCmd::BrowseActivate.id(),
                ConfirmGesture::ReviewActivate => *c == CoreCmd::ReviewActivate.id(),
                ConfirmGesture::ElementsList => {
                    *c == CoreCmd::ChooserActivateSecondary.id()
                        || *c == CoreCmd::BrowseElementsList.id()
                }
                ConfirmGesture::Primary => *c == CoreCmd::VactionsPrimary.id(),
            },
            (
                KeyClass::Reserved(gorca_input_api::ReservedKey::AcceptSecondary),
                VactRun::Confirming {
                    gesture: ConfirmGesture::ElementsList,
                    ..
                },
            ) => matches!(self.mode, crate::mode::Mode::Chooser { .. }),
            _ => false,
        };
        if self.vact.run.is_active() && intent.kind == PressKind::Press && intent.event.pressed {
            // PA-2: any user key aborts a run in flight. A pending destructive confirmation is
            // silent on another key; a stepping plan reports its cancellation.
            if matches!(self.vact.run, VactRun::Confirming { .. }) {
                if !same_gesture {
                    self.vact_cancel_silent();
                }
            } else {
                self.vact_cancel(VactError::Cancelled, fx);
            }
        }
        if self.vact.menu.is_none() {
            return false;
        }
        if intent.kind != PressKind::Press || !intent.event.pressed {
            return true;
        }
        let sym = intent.event.keysym;
        let is_enter = matches!(sym, KEY_RETURN | KEY_KP_ENTER | KEY_SPACE);
        // Any other key cancels a pending destructive confirmation silently first.
        if !is_enter {
            if let Some(m) = self.vact.menu.as_mut() {
                m.confirming = None;
            }
            if matches!(self.vact.run, VactRun::Confirming { .. }) {
                self.vact_cancel_silent();
            }
        }
        match intent.class {
            KeyClass::Command(c) => {
                if c == CoreCmd::VactionsMenu.id() {
                    self.vact_close_menu(false, fx);
                    return true;
                }
                self.vact_close_menu(false, fx);
                return false;
            }
            KeyClass::Described(_)
            | KeyClass::Ambiguous { .. }
            | KeyClass::Watched(_)
            | KeyClass::BrailleRoute(_) => {
                self.vact_close_menu(false, fx);
                return false;
            }
            KeyClass::Injected | KeyClass::Reserved(_) | KeyClass::Entry(_) => return false,
            KeyClass::Swallowed | KeyClass::PassToApp | KeyClass::ModifierPassThrough => {}
        }
        match sym {
            KEY_UP | KEY_ISO_LEFT_TAB => self.vact_menu_move(-1, fx),
            KEY_DOWN | KEY_TAB => self.vact_menu_move(1, fx),
            KEY_HOME => self.vact_menu_home(false, fx),
            KEY_END => self.vact_menu_home(true, fx),
            KEY_RETURN | KEY_KP_ENTER | KEY_SPACE => self.vact_menu_enter(now, fx),
            KEY_ESCAPE => {
                if matches!(self.vact.run, VactRun::Confirming { .. }) {
                    self.vact_cancel_silent();
                }
                self.vact_close_menu(true, fx);
            }
            _ => {
                let mods = intent.event.modifiers.without_locks();
                let printable = intent.event.unichar;
                if (mods == gorca_input_api::Modifiers::empty()
                    || mods == gorca_input_api::Modifiers::SHIFT)
                    && let Some(ch) = char::from_u32(printable)
                    && ch.is_alphanumeric()
                {
                    self.vact_menu_letter(ch, fx);
                }
            }
        }
        true
    }

    // ---- dedicated key and Enter rule ------------------------------------------------

    pub(crate) fn vactions_primary(&mut self, fx: &mut ReaderEffects) {
        let now = self.now;
        if !self.cmd.effective.vactions.enabled {
            self.say_error(t(M::VactionsNotAvailable), fx);
            return;
        }
        let Some((key, info)) = self.vact_target() else {
            self.say(t(M::VactionsNone), fx);
            return;
        };
        let Some(v) = info.vacts.clone() else {
            self.say_error(t(M::VactionsNotAvailable), fx);
            return;
        };
        let host = info.key.unwrap_or(key);
        let doc = Some((info.doc, info.node));
        // A pending destructive confirmation is completed by the same gesture.
        let pending_confirmation = matches!(
            &self.vact.run,
            VactRun::Confirming {
                gesture: ConfirmGesture::Primary,
                ..
            }
        );
        if pending_confirmation
            && let VactRun::Confirming {
                host: ch,
                action: ca,
                doc: cd,
                selectors,
                until,
                ..
            } = self.vact.run.clone()
            && ch == host
            && cd == doc
            && now <= until
        {
            self.vact_run_destructive(host, doc, ca, selectors, now, fx);
            return;
        }
        let Some(a) = v
            .actions
            .iter()
            .find(|a| a.primary)
            .or_else(|| v.primary())
            .cloned()
        else {
            self.say_error(t(M::VactionsNotAvailable), fx);
            return;
        };
        if !a.first_party() {
            self.vact_speak_t3(&info, &a, fx);
        }
        if !self.action_available(&a) {
            let reason = self.action_unavailable_reason(&a);
            self.say_error(reason, fx);
            return;
        }
        if a.kind.is_destructive() {
            self.vact_warn(&a, now, fx);
            let run = self.vact_new_run();
            self.vact_record_origin(host, Some((info.doc, info.node)));
            self.vact.run = VactRun::Confirming {
                run,
                host,
                doc,
                action: a,
                selectors: v.selectors,
                until: now + CONFIRM_WINDOW,
                gesture: ConfirmGesture::Primary,
            };
            fx.push(ReaderEffect::ArmTimer(now + CONFIRM_WINDOW));
            return;
        }
        self.vact_record_origin(host, Some((info.doc, info.node)));
        self.vact_start(host, doc, a, v.selectors, false, now, fx);
    }

    /// VA-P1: Enter/Space in browse mode. Runs a first-party primary offered action when the
    /// cursor has no native activation target. Returns true when it took the gesture.
    pub(crate) fn vact_enter_primary(
        &mut self,
        doc: DocId,
        cursor: DocNodeId,
        fx: &mut ReaderEffects,
    ) -> bool {
        if !self.cmd.effective.vactions.enabled {
            return false;
        }
        let Some(info) = self.vact_info_at(doc, cursor, None) else {
            return false;
        };
        if info.native_activatable {
            return false;
        }
        // VA-P1 step 1: Enter activates a native control under the cursor, not only when the
        // cursor node itself is the control. A text anchor inside a button (for example the
        // canvas of a voice-message play button) resolves to that button through the same
        // walk the native activation uses, so a host's primary action must not take it.
        let native_target = self
            .web
            .as_ref()
            .and_then(|b| b.docs.get(doc))
            .is_some_and(|h| {
                h.read.with(|d| {
                    crate::browse::commands::activation_target(d, cursor)
                        .and_then(|t| d.node(t))
                        .is_some_and(|v| natively_activatable_view(&v))
                })
            });
        if native_target {
            return false;
        }
        let Some(v) = info.vacts.clone() else {
            return false;
        };
        let Some(a) = v.primary().cloned() else {
            return false;
        };
        if !self.action_available(&a) {
            return false;
        }
        let Some(host) = info.key else {
            return false;
        };
        self.vact_record_origin(host, Some((info.doc, info.node)));
        self.vact_start(
            host,
            Some((info.doc, info.node)),
            a,
            v.selectors,
            true,
            self.now,
            fx,
        );
        true
    }

    /// Enter on a synthetic virtual button (ADR-0028 VA-P1, VA-3): runs the host's offered
    /// action by id after the same availability, secret and destructive checks as the menu.
    /// Returns false when `node` is not a virtual button. A synthetic node is never sent to a
    /// connector (VA-6).
    pub(crate) fn vact_activate_button(
        &mut self,
        doc: DocId,
        node: DocNodeId,
        gesture: ConfirmGesture,
        fx: &mut ReaderEffects,
    ) -> bool {
        let Some((host, action_id)) =
            self.web
                .as_ref()
                .and_then(|b| b.docs.get(doc))
                .and_then(|h| {
                    h.read.with(|d| {
                        if !d.is_attached(node) || crate::speakable::secret(d, node) {
                            return None;
                        }
                        vbutton_of(d, node)
                    })
                })
        else {
            return false;
        };
        if !self.cmd.effective.vactions.enabled {
            self.say_error(t(M::VactionsNotAvailable), fx);
            return true;
        }
        let Some(host_key) = self.web_key_of(doc, host).ok() else {
            self.say_error(t(M::VactionsChanged), fx);
            return true;
        };
        let found = self
            .web
            .as_ref()
            .and_then(|b| b.docs.get(doc))
            .and_then(|h| {
                h.read.with(|d| {
                    if crate::speakable::secret(d, host) {
                        return None;
                    }
                    let acts = d.node(host)?.vacts()?;
                    let a = acts.actions.iter().find(|a| {
                        a.id == action_id
                            && a.show == gorca_model::ShowAs::Button
                            && a.first_party()
                    })?;
                    Some((a.clone(), acts.selectors.clone()))
                })
            });
        let Some((action, selectors)) = found else {
            self.say_error(t(M::VactionsChanged), fx);
            return true;
        };
        // The second press of the same gesture on the same button completes a pending
        // destructive confirmation.
        if matches!(
            &self.vact.run,
            VactRun::Confirming { gesture: g, .. } if *g == gesture
        ) && let VactRun::Confirming {
            host: ch,
            action: ca,
            doc: cd,
            selectors,
            until,
            ..
        } = self.vact.run.clone()
            && ch == host_key
            && cd == Some((doc, host))
            && ca.id == action.id
            && self.now <= until
        {
            self.vact_run_destructive(host_key, Some((doc, host)), ca, selectors, self.now, fx);
            return true;
        }
        if !self.action_available(&action) {
            let reason = self.action_unavailable_reason(&action);
            self.say_error(reason, fx);
            return true;
        }
        if action.kind.is_destructive() {
            self.vact_warn(&action, self.now, fx);
            let run = self.vact_new_run();
            self.vact_record_origin(host_key, Some((doc, host)));
            self.vact.run = VactRun::Confirming {
                run,
                host: host_key,
                doc: Some((doc, host)),
                action,
                selectors,
                until: self.now + CONFIRM_WINDOW,
                gesture,
            };
            fx.push(ReaderEffect::ArmTimer(self.now + CONFIRM_WINDOW));
            return true;
        }
        self.vact_record_origin(host_key, Some((doc, host)));
        self.vact_start(
            host_key,
            Some((doc, host)),
            action,
            selectors,
            false,
            self.now,
            fx,
        );
        true
    }

    /// Whether activating the virtual button at `node` now would only arm a destructive
    /// confirmation (the elements list keeps the chooser open for the confirming second press).
    pub(crate) fn vact_button_arms_confirmation(&self, doc: DocId, node: DocNodeId) -> bool {
        if !self.cmd.effective.vactions.enabled {
            return false;
        }
        let Some((host, action_id)) =
            self.web
                .as_ref()
                .and_then(|b| b.docs.get(doc))
                .and_then(|h| {
                    h.read.with(|d| {
                        if !d.is_attached(node) || crate::speakable::secret(d, node) {
                            return None;
                        }
                        vbutton_of(d, node)
                    })
                })
        else {
            return false;
        };
        let Some(host_key) = self.web_key_of(doc, host).ok() else {
            return false;
        };
        let found = self
            .web
            .as_ref()
            .and_then(|b| b.docs.get(doc))
            .and_then(|h| {
                h.read.with(|d| {
                    if crate::speakable::secret(d, host) {
                        return None;
                    }
                    let acts = d.node(host)?.vacts()?;
                    let a = acts.actions.iter().find(|a| {
                        a.id == action_id
                            && a.show == gorca_model::ShowAs::Button
                            && a.first_party()
                    })?;
                    Some(a.clone())
                })
            });
        let Some(action) = found else {
            return false;
        };
        if !action.kind.is_destructive() || !self.action_available(&action) {
            return false;
        }
        let confirmed = matches!(
            &self.vact.run,
            VactRun::Confirming {
                gesture: ConfirmGesture::ElementsList,
                host: ch,
                doc: cd,
                action: ca,
                until,
                ..
            } if *ch == host_key
                && *cd == Some((doc, host))
                && ca.id == action.id
                && self.now <= *until
        );
        !confirmed
    }

    fn web_key_of(&self, doc: DocId, node: DocNodeId) -> Result<NodeKey, ()> {
        let b = self.web.as_ref().ok_or(())?;
        b.join.key_of(doc, node).ok_or(())
    }

    // ---- executor --------------------------------------------------------------------

    fn vact_new_run(&mut self) -> u64 {
        self.vact.next_run += 1;
        self.vact.next_run
    }

    fn vact_record_origin(&mut self, _cursor: NodeKey, doc: Option<(DocId, DocNodeId)>) {
        // ADR-0028 §2.0.2 L3: record the browse cursor, its item anchor and the mode before the
        // action runs (the popup follow and return rule reads it).
        if let Some((d, id)) = doc {
            self.web_record_action_origin_here(d, id);
        }
    }

    fn vact_speak_t3(&mut self, info: &NodeInfo, a: &VAction, fx: &mut ReaderEffects) {
        let kind = kind_word(a.kind);
        let role = info.role_word.unwrap_or("");
        let name = info.name.as_deref().unwrap_or("");
        let text = msg!(
            VactionsT3Item,
            label = a.label.as_ref(),
            kind = kind,
            role = role,
            name = name
        );
        self.say(text.trim(), fx);
    }

    fn vact_warn(&mut self, a: &VAction, _now: Instant, fx: &mut ReaderEffects) {
        match self.cmd.effective.report.destructive_warning {
            DestructiveWarning::Full => {
                let text = msg!(VactionsConfirmFull, label = a.label.as_ref());
                self.say(text.trim(), fx);
            }
            DestructiveWarning::Brief => {
                let text = msg!(VactionsConfirmBrief, label = a.label.as_ref());
                self.say(text.trim(), fx);
            }
            DestructiveWarning::Cue => {
                // ADR-0028 §2.2.1: the core `confirm` earcon only, no words.
                fx.push(ReaderEffect::Cue(CueId::Confirm));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vact_start(
        &mut self,
        host: NodeKey,
        doc: Option<(DocId, DocNodeId)>,
        action: VAction,
        selectors: Vec<VSelector>,
        _from_enter: bool,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        // Bounce / double-Enter guard.
        if let Some((h, id, at)) = self.vact.last_gesture
            && h == host
            && id == action.id
            && now.saturating_duration_since(at) <= BOUNCE_WINDOW
        {
            return;
        }
        self.vact.last_gesture = Some((host, action.id, now));
        if !self.action_available(&action) {
            let reason = self.action_unavailable_reason(&action);
            self.say_error(reason, fx);
            return;
        }
        let host_sig = doc.and_then(|(d, id)| self.vact_host_sig(d, id));
        let run = self.vact_new_run();
        self.vact.run = VactRun::Stepping {
            run,
            host,
            doc,
            action,
            selectors,
            index: 0,
            started: now,
            deadline: now + STEP_DEADLINE,
            pending: VactWait::None,
            moved: false,
            await_node: None,
            await_before: HashSet::new(),
            await_rev: 0,
            host_sig,
        };
        self.vact_continue(now, fx);
    }

    fn vact_run_destructive(
        &mut self,
        host: NodeKey,
        doc: Option<(DocId, DocNodeId)>,
        action: VAction,
        selectors: Vec<VSelector>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        if let VactRun::Confirming { run, .. } = self.vact.run.clone() {
            self.vact.last_idle = run;
        }
        self.vact.run = VactRun::Idle;
        self.vact_start(host, doc, action, selectors, false, now, fx);
    }

    /// Drive the active plan until it waits for a reply, finishes, or fails.
    #[allow(clippy::if_not_else)]
    fn vact_continue(&mut self, now: Instant, fx: &mut ReaderEffects) {
        loop {
            let VactRun::Stepping {
                run,
                host,
                doc,
                action,
                selectors,
                index,
                mut moved,
                await_node,
                pending,
                ..
            } = self.vact.run.clone()
            else {
                return;
            };
            if matches!(pending, VactWait::Pointer | VactWait::Await) {
                return;
            }
            let Some(step) = action.steps.get(index).cloned() else {
                self.vact_finish(run, &action, host, moved, now, fx);
                return;
            };
            self.vact_check_scope(&host, doc, &action, fx);
            if !self.vact.run.is_active() {
                return;
            }
            // Every acting target is resolved and re-checked here: it must exist, not be secret
            // (nor under a secret ancestor), and for `Sub` lie in the host's observed subtree
            // (VS-5/VS-6). This covers awaited nodes as well as manifest targets.
            let target = if matches!(step, VActStep::Keys(_) | VActStep::Await(_)) {
                None
            } else {
                match self.vact_resolve_target(doc, step_target(&step), await_node) {
                    Ok(t) => t,
                    Err(e) => {
                        self.vact_fail(run, &action, host, e, now, fx);
                        return;
                    }
                }
            };
            let aim_target = match &step {
                VActStep::Pointer(p) => match p.aim {
                    VActAim::Outside(t) => match self.vact_resolve_target(doc, t, await_node) {
                        Ok(x) => x,
                        Err(e) => {
                            self.vact_fail(run, &action, host, e, now, fx);
                            return;
                        }
                    },
                    VActAim::Centre | VActAim::At { .. } => None,
                },
                VActStep::Hover(h) => match h.aim {
                    VActAim::Outside(t) => match self.vact_resolve_target(doc, t, await_node) {
                        Ok(x) => x,
                        Err(e) => {
                            self.vact_fail(run, &action, host, e, now, fx);
                            return;
                        }
                    },
                    VActAim::Centre | VActAim::At { .. } => None,
                },
                VActStep::Invoke(..)
                | VActStep::Focus(_)
                | VActStep::ScrollIntoView(_)
                | VActStep::Cursor(_)
                | VActStep::Keys(_)
                | VActStep::Await(_) => None,
            };
            let result: Result<(), VactError> = match &step {
                VActStep::Invoke(_, class) => match (doc, target) {
                    (Some(_), Some(_)) if *class == gorca_model::ActionClass::Unknown => {
                        Err(VactError::NotAvailable)
                    }
                    (Some((d, _)), Some(node)) => {
                        // G-4 (ADR-0028, ADR-0040 W-1): the action class travels to the source,
                        // which picks the object's action by `Action.GetName(i)` and runs its
                        // real index instead of always action 0.
                        fx.push(ReaderEffect::Web(WebEffect::Act {
                            doc: d,
                            node,
                            act: DocAction::Invoke(*class),
                        }));
                        Ok(())
                    }
                    (None, _) => Err(VactError::NotAvailable),
                    (_, None) => Err(VactError::Changed),
                },
                VActStep::Focus(_) => match (doc, target) {
                    (Some((d, _)), Some(node)) => {
                        fx.push(ReaderEffect::Web(WebEffect::Act {
                            doc: d,
                            node,
                            act: DocAction::Focus,
                        }));
                        moved = true;
                        Ok(())
                    }
                    (None, _) => Err(VactError::NotAvailable),
                    (_, None) => Err(VactError::Changed),
                },
                VActStep::ScrollIntoView(_) => match (doc, target) {
                    (Some((d, _)), Some(node)) => {
                        fx.push(ReaderEffect::Web(WebEffect::Act {
                            doc: d,
                            node,
                            act: DocAction::ScrollIntoView,
                        }));
                        Ok(())
                    }
                    (None, _) => Err(VactError::NotAvailable),
                    (_, None) => Err(VactError::Changed),
                },
                VActStep::Cursor(_) => match (doc, target) {
                    (Some((d, _)), Some(node)) => {
                        self.vact_cursor_to(d, node, fx);
                        moved = true;
                        Ok(())
                    }
                    (None, _) => Err(VactError::NotAvailable),
                    (_, None) => Err(VactError::Changed),
                },
                VActStep::Pointer(p) => {
                    if !self.pointer_ready() {
                        Err(VactError::MouseUnavailable)
                    } else {
                        match self.vact_node_key(doc, Ok(target)).and_then(|node_key| {
                            let aim = self.vact_pointer_aim(doc, p.aim, aim_target)?;
                            Ok((node_key, aim))
                        }) {
                            Ok((node_key, aim)) => {
                                let id = self.next_ptr_id();
                                self.cmd.ptr_pending.insert(id, Pending::Vact(run));
                                let act = match p.clicks {
                                    2 => AtAct::DoubleClick(pointer_button(p.button)),
                                    _ => AtAct::Click(pointer_button(p.button)),
                                };
                                fx.push(ReaderEffect::PointerAt(PointerAtReq {
                                    id,
                                    node: node_key,
                                    offset: None,
                                    act,
                                    aim,
                                    if_covered: IfCovered::Refuse,
                                    item: None,
                                    fallback: false,
                                    not_after: Some(now + STEP_DEADLINE),
                                }));
                                if let VactRun::Stepping {
                                    pending,
                                    deadline,
                                    moved: m,
                                    ..
                                } = &mut self.vact.run
                                {
                                    *pending = VactWait::Pointer;
                                    *deadline = now + STEP_DEADLINE;
                                    *m = moved;
                                }
                                fx.push(ReaderEffect::ArmTimer(now + STEP_DEADLINE));
                                return;
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
                VActStep::Hover(h) => {
                    if !self.pointer_ready() {
                        Err(VactError::MouseUnavailable)
                    } else {
                        match self.vact_node_key(doc, Ok(target)).and_then(|node_key| {
                            let aim = self.vact_pointer_aim(doc, h.aim, aim_target)?;
                            Ok((node_key, aim))
                        }) {
                            Ok((node_key, aim)) => {
                                let id = self.next_ptr_id();
                                self.cmd.ptr_pending.insert(id, Pending::Vact(run));
                                fx.push(ReaderEffect::PointerAt(PointerAtReq {
                                    id,
                                    node: node_key,
                                    offset: None,
                                    act: AtAct::Hover,
                                    aim,
                                    if_covered: IfCovered::Refuse,
                                    item: None,
                                    fallback: false,
                                    not_after: Some(now + STEP_DEADLINE),
                                }));
                                if let VactRun::Stepping {
                                    pending,
                                    deadline,
                                    moved: m,
                                    ..
                                } = &mut self.vact.run
                                {
                                    *pending = VactWait::Pointer;
                                    *deadline = now + STEP_DEADLINE;
                                    *m = moved;
                                }
                                fx.push(ReaderEffect::ArmTimer(now + STEP_DEADLINE));
                                return;
                            }
                            Err(e) => Err(e),
                        }
                    }
                }
                VActStep::Keys(_) => Err(VactError::NotAvailable),
                VActStep::Await(a) => match doc {
                    Some((d, _)) => {
                        if selectors
                            .iter()
                            .any(|s| s.id == a.selector && s.owner == action.owner.id)
                        {
                            let deadline = now + Duration::from_millis(u64::from(a.within_ms));
                            let before: HashSet<DocNodeId> = self
                                .vact_doc_nodes(d)
                                .unwrap_or_default()
                                .into_iter()
                                .collect();
                            let rev = self.vact_doc_rev(d).unwrap_or(0);
                            if let VactRun::Stepping {
                                pending,
                                deadline: dl,
                                moved: m,
                                await_before,
                                await_rev,
                                ..
                            } = &mut self.vact.run
                            {
                                *pending = VactWait::Await;
                                *dl = deadline;
                                *m = moved;
                                *await_before = before;
                                *await_rev = rev;
                            }
                            fx.push(ReaderEffect::ArmTimer(deadline));
                            return;
                        }
                        Err(VactError::Changed)
                    }
                    None => Err(VactError::NotAvailable),
                },
            };
            match result {
                Ok(()) => {
                    if let VactRun::Stepping {
                        index: i,
                        moved: m,
                        deadline,
                        ..
                    } = &mut self.vact.run
                    {
                        *i += 1;
                        *m = moved;
                        *deadline = now + STEP_DEADLINE;
                    }
                }
                Err(e) => {
                    self.vact_fail(run, &action, host, e, now, fx);
                    return;
                }
            }
        }
    }

    /// Resolve a step target and verify it (VS-5/VS-6, PA-3): exists, not secret and, for
    /// `Sub`, a node of the host's observed subtree (depth 1..=8). `None` is `Changed`.
    fn vact_resolve_target(
        &self,
        doc: Option<(DocId, DocNodeId)>,
        t: VActTarget,
        await_node: Option<DocNodeId>,
    ) -> Result<Option<DocNodeId>, VactError> {
        let Some((d, host_id)) = doc else {
            return Err(VactError::NotAvailable);
        };
        let Some(h) = self.web.as_ref().and_then(|b| b.docs.get(d)) else {
            return Err(VactError::Changed);
        };
        let bad = |_why: &'static str| VactError::Changed;
        match t {
            VActTarget::Host => h.read.with(|wd| match wd.node(host_id) {
                Some(_) if !crate::speakable::secret(wd, host_id) => Ok(Some(host_id)),
                _ => Err(bad("host")),
            }),
            VActTarget::Sub(v) => {
                let node = DocNodeId::from_u64(v);
                h.read.with(|wd| {
                    let Some(_) = wd.node(node) else {
                        return Err(bad("sub"));
                    };
                    if crate::speakable::secret(wd, node) {
                        return Err(bad("secret"));
                    }
                    let mut cur = wd.parent(node);
                    let mut depth = 1u8;
                    while let Some(x) = cur {
                        if x == host_id {
                            if depth <= 8 {
                                return Ok(Some(node));
                            }
                            return Err(bad("depth"));
                        }
                        if depth >= 8 {
                            return Err(bad("depth"));
                        }
                        depth += 1;
                        cur = wd.parent(x);
                    }
                    Err(bad("subtree"))
                })
            }
            VActTarget::SubMatch(_) => Err(VactError::Changed),
            VActTarget::Awaited => match await_node {
                Some(node) => h.read.with(|wd| match wd.node(node) {
                    Some(_) if !crate::speakable::secret(wd, node) => Ok(Some(node)),
                    _ => Err(bad("awaited")),
                }),
                None => Err(VactError::Changed),
            },
        }
    }

    /// PA-3/VS-4: revalidate the run's scope before every step and await poll: the scope still
    /// shows this document, the host still exists and is not secret, the action is still attached
    /// with the same basis and owner, and the host's role and name are unchanged.
    fn vact_check_scope(
        &mut self,
        _host: &NodeKey,
        doc: Option<(DocId, DocNodeId)>,
        action: &VAction,
        fx: &mut ReaderEffects,
    ) {
        let Some((d, id)) = doc else {
            self.vact_fail_current(VactError::Changed, fx);
            return;
        };
        if let Some(cur) = self.vact_scope_doc()
            && cur != d
        {
            self.vact_fail_current(VactError::Changed, fx);
            return;
        }
        let want = match &self.vact.run {
            VactRun::Stepping { host_sig, .. } => host_sig.clone(),
            VactRun::Idle | VactRun::Confirming { .. } => None,
        };
        let (still, sig) = match self.web.as_ref().and_then(|b| b.docs.get(d)) {
            Some(h) => h.read.with(|wd| {
                let Some(v) = wd.node(id) else {
                    return (false, None);
                };
                if crate::speakable::secret(wd, id) {
                    return (false, None);
                }
                let attached = v.vacts().is_some_and(|vs| {
                    vs.actions.iter().any(|a| {
                        a.id == action.id
                            && a.basis == action.basis
                            && a.owner.id == action.owner.id
                    })
                });
                let role = v.data.map_or(v.role, |m| {
                    if m.basis.known {
                        m.basis.native
                    } else {
                        v.role
                    }
                });
                let name = v
                    .name
                    .or_else(|| v.sem_ref().and_then(|e| e.name.as_deref()))
                    .map(Arc::<str>::from);
                (attached, Some((role, name)))
            }),
            None => (false, None),
        };
        if !still {
            self.vact_fail_current(VactError::Changed, fx);
            return;
        }
        if let Some(want) = want
            && sig.as_ref() != Some(&want)
        {
            self.vact_fail_current(VactError::Changed, fx);
        }
    }

    fn vact_fail_current(&mut self, e: VactError, fx: &mut ReaderEffects) {
        let VactRun::Stepping {
            run, host, action, ..
        } = self.vact.run.clone()
        else {
            return;
        };
        self.vact_fail(run, &action, host, e, self.now, fx);
    }

    fn vact_node_key(
        &self,
        doc: Option<(DocId, DocNodeId)>,
        target: Result<Option<DocNodeId>, VactError>,
    ) -> Result<NodeKey, VactError> {
        let Some((d, host_id)) = doc else {
            return Err(VactError::NotAvailable);
        };
        let Some(id) = target? else {
            return Err(VactError::Changed);
        };
        let Some(b) = self.web.as_ref() else {
            return Err(VactError::NotAvailable);
        };
        if let Some(key) = b.join.key_of(d, id) {
            return Ok(key);
        }
        // Diagnostic for the join miss: the mirror node's identity and whether the action
        // could have pointed at a RunLayer text run or a placeholder in the first place.
        let Some(h) = b.docs.get(d) else {
            return Err(VactError::Changed);
        };
        let (local, src, synthetic, role, attached) = h.read.with(|wd| {
            let v = wd.node(id);
            (
                v.and_then(|v| v.data.and_then(|m| m.local)),
                v.and_then(|v| v.data.and_then(|m| m.src)),
                v.is_some_and(|v| v.synth().is_some()),
                v.map(|v| v.role),
                wd.is_attached(id),
            )
        });
        let (owner, action_id, host) = match &self.vact.run {
            VactRun::Stepping {
                host, action, doc, ..
            }
            | VactRun::Confirming {
                host, action, doc, ..
            } => (
                Some(Arc::clone(&action.owner.id)),
                Some(action.id),
                (*doc).map(|(_, _)| *host),
            ),
            VactRun::Idle => (None, None, None),
        };
        tracing::info!(
            target: "gorca_vact",
            owner = ?owner.as_deref(),
            action = ?action_id,
            doc = d.0,
            node = ?id,
            host = ?host_id,
            host_key = ?host,
            src = ?src,
            local = ?local,
            role = ?role,
            synthetic,
            attached,
            outcome = "target_has_no_join_key",
            "vaction pointer target has no transport key"
        );
        if attached
            && !synthetic
            && let Some(local) = local
        {
            let key = NodeKey { app: h.app, local };
            match b.join.get(key) {
                None => return Ok(key),
                Some((od, on)) if od == d && on == id => return Ok(key),
                Some((od, on)) => {
                    tracing::info!(
                        target: "gorca_vact",
                        doc = d.0,
                        node = ?id,
                        key_doc = od.0,
                        key_node = ?on,
                        outcome = "target_key_owned_by_another_node",
                        "vaction pointer target transport key is stale"
                    );
                    return Err(VactError::Changed);
                }
            }
        }
        Err(VactError::Changed)
    }

    /// Turn a plan aim into the runtime pointer aim: the excluded node is the resolved
    /// `Outside` target's joined key (a node without one has no location).
    fn vact_pointer_aim(
        &self,
        doc: Option<(DocId, DocNodeId)>,
        aim: VActAim,
        aim_target: Option<DocNodeId>,
    ) -> Result<PointerAim, VactError> {
        match aim {
            VActAim::Centre => Ok(PointerAim::Centre),
            VActAim::At { x, y } => Ok(PointerAim::At { x, y }),
            VActAim::Outside(_) => self
                .vact_node_key(doc, Ok(aim_target))
                .map(|node| PointerAim::Outside { node }),
        }
    }

    fn vact_doc_rev(&self, doc: DocId) -> Option<u64> {
        let b = self.web.as_ref()?;
        let h = b.docs.get(doc)?;
        Some(h.read.with(gorca_doc::web::WebDoc::revision))
    }

    fn vact_doc_nodes(&self, doc: DocId) -> Option<Vec<DocNodeId>> {
        let b = self.web.as_ref()?;
        let h = b.docs.get(doc)?;
        h.read.with(|d| {
            let root = d.root()?;
            let mut out = Vec::new();
            let mut stack = vec![root];
            while let Some(n) = stack.pop() {
                if out.len() > 4096 {
                    break;
                }
                out.push(n);
                for c in d.children(n) {
                    stack.push(c);
                }
            }
            Some(out)
        })
    }

    fn vact_selector_match(&self, doc: DocId, id: DocNodeId, sel: &VSelector) -> bool {
        let Some(b) = self.web.as_ref() else {
            return false;
        };
        let Some(h) = b.docs.get(doc) else {
            return false;
        };
        h.read.with(|d| {
            // A secret node or a node under a secret ancestor never matches a selector (VS-6);
            // a synthetic node is never a selector target.
            if crate::speakable::secret(d, id) || is_synthetic(d, id) {
                return false;
            }
            let Some(v) = d.node(id) else {
                return false;
            };
            let Some(data) = v.data else {
                return false;
            };
            let tag_ok = sel
                .tag
                .as_deref()
                .is_none_or(|t| data.basis.tag.as_str() == t);
            let class_ok = sel.class.as_deref().is_none_or(|c| {
                data.basis
                    .class
                    .as_deref()
                    .is_some_and(|cl| cl.split_ascii_whitespace().any(|tok| tok == c))
            });
            let role_ok = sel.aria_role.as_deref().is_none_or(|r| {
                v.sem_ref().is_some_and(|e| e.sem.role.name() == r) || v.role.name() == r
            });
            tag_ok && class_ok && role_ok
        })
    }

    fn vact_await_poll(&mut self, now: Instant, fx: &mut ReaderEffects) {
        let VactRun::Stepping {
            run,
            host,
            doc,
            action,
            index,
            moved,
            deadline,
            await_before,
            await_rev,
            selectors,
            pending: VactWait::Await,
            ..
        } = self.vact.run.clone()
        else {
            return;
        };
        // PA-3: scope, host, action and host signature are revalidated on every poll too.
        self.vact_check_scope(&host, doc, &action, fx);
        if !self.vact.run.is_active() {
            return;
        }
        let Some((d, _)) = doc else {
            self.vact_fail(run, &action, host, VactError::Changed, now, fx);
            return;
        };
        let Some(sel) = action.steps.get(index).and_then(|s| match s {
            VActStep::Await(a) => selectors
                .iter()
                .find(|x| x.id == a.selector && x.owner == action.owner.id)
                .cloned(),
            VActStep::Invoke(..)
            | VActStep::Focus(_)
            | VActStep::ScrollIntoView(_)
            | VActStep::Pointer(_)
            | VActStep::Hover(_)
            | VActStep::Keys(_)
            | VActStep::Cursor(_) => None,
        }) else {
            self.vact_fail(run, &action, host, VactError::Changed, now, fx);
            return;
        };
        // SF-3: scan the document only when its revision advanced since the last poll, and use
        // O(1) set membership for the before-nodes. A 10k-event storm on a large page costs one
        // revision check per tick instead of a full DFS under the read lock.
        let rev = self.vact_doc_rev(d).unwrap_or(0);
        let mut scanned = rev;
        if rev == await_rev {
            scanned = await_rev;
        } else {
            let nodes = self.vact_doc_nodes(d).unwrap_or_default();
            let found = nodes
                .iter()
                .copied()
                .find(|n| !await_before.contains(n) && self.vact_selector_match(d, *n, &sel));
            if let Some(n) = found {
                if let VactRun::Stepping {
                    pending,
                    index: i,
                    await_node,
                    deadline: dl,
                    moved: m,
                    await_rev: ar,
                    ..
                } = &mut self.vact.run
                {
                    *pending = VactWait::None;
                    *i += 1;
                    *await_node = Some(n);
                    *dl = now + STEP_DEADLINE;
                    *m = moved;
                    *ar = scanned;
                }
                self.vact_continue(now, fx);
                return;
            }
        }
        if let VactRun::Stepping { await_rev: ar, .. } = &mut self.vact.run {
            *ar = scanned;
        }
        if now >= deadline {
            self.vact_fail(run, &action, host, VactError::NotAvailable, now, fx);
        } else {
            fx.push(ReaderEffect::ArmTimer(deadline));
        }
    }

    /// Log the audit line of a menu confirmation that expired (VS-8/VS-9).
    fn vact_audit_menu_cancel(host: NodeKey, id: u16, action: Option<&VAction>) {
        if let Some(action) = action {
            let steps: Vec<String> = action.steps.iter().map(|s| s.code().to_string()).collect();
            tracing::info!(
                target: "gorca_vact",
                owner = %action.owner.id,
                action = action.id,
                kind = action.kind.code(),
                steps = %steps.join(","),
                outcome = "cancelled",
                "vaction run"
            );
        } else {
            let _ = (host, id);
        }
    }

    pub(crate) fn vact_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        // A pending menu confirmation expires at its deadline (VS-8): clear it, log the audit
        // line and report `Cancelled`; the menu stays open so the user can pick again.
        if let Some((host, id, until)) = self.vact.menu.as_ref().and_then(|m| m.confirming) {
            if now < until {
                fx.push(ReaderEffect::ArmTimer(until));
            } else {
                let action = self.vact.menu.as_ref().and_then(|m| {
                    m.items.iter().find_map(|it| match &it.choice {
                        VactChoice::Virtual {
                            host: h, action, ..
                        } if *h == host && action.id == id => Some(action.clone()),
                        VactChoice::Native { .. } | VactChoice::Virtual { .. } => None,
                    })
                });
                if let Some(m) = self.vact.menu.as_mut() {
                    m.confirming = None;
                }
                Self::vact_audit_menu_cancel(host, id, action.as_ref());
                self.say_error(t(M::VactionsCancelled), fx);
            }
        }
        match self.vact.run.clone() {
            VactRun::Confirming {
                action,
                host,
                until,
                ..
            } => {
                if now >= until {
                    let started = until.checked_sub(CONFIRM_WINDOW).unwrap_or(now);
                    let steps: Vec<String> =
                        action.steps.iter().map(|s| s.code().to_string()).collect();
                    tracing::info!(
                        target: "gorca_vact",
                        owner = %action.owner.id,
                        action = action.id,
                        kind = action.kind.code(),
                        steps = %steps.join(","),
                        outcome = "cancelled",
                        ms = now.saturating_duration_since(started).as_millis(),
                        "vaction run"
                    );
                    let _ = host;
                    self.vact_cancel(VactError::Cancelled, fx);
                } else {
                    fx.push(ReaderEffect::ArmTimer(until));
                }
            }
            VactRun::Stepping {
                pending: VactWait::Await,
                ..
            } => {
                self.vact_await_poll(now, fx);
            }
            VactRun::Stepping {
                deadline,
                pending: VactWait::Pointer,
                ..
            } => {
                if now >= deadline {
                    self.vact_fail_current(VactError::Busy, fx);
                }
            }
            VactRun::Idle | VactRun::Stepping { .. } => {}
        }
    }

    /// A pointer reply belonging to a virtual-action run.
    pub(crate) fn vact_pointer_result(
        &mut self,
        run: u64,
        result: Result<PointerDone, PointerError>,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let VactRun::Stepping {
            run: cur_run,
            action,
            host,
            pending,
            ..
        } = self.vact.run.clone()
        else {
            return;
        };
        if cur_run != run {
            return;
        }
        let ok = match result {
            Ok(PointerDone::Outcome(o)) => match o.kind {
                OutcomeKind::Done => Ok(()),
                OutcomeKind::Expired => Err(VactError::Busy),
                OutcomeKind::RefusedOccluded => Err(VactError::Covered),
                OutcomeKind::RefusedOutside => Err(VactError::NoLocation),
            },
            Ok(
                PointerDone::Acted
                | PointerDone::Released(_)
                | PointerDone::Pos(_)
                | PointerDone::Hit(_),
            ) => Ok(()),
            Err(e) => Err(match e {
                PointerError::Unavailable(_) | PointerError::Denied => VactError::MouseUnavailable,
                PointerError::Covered => VactError::Covered,
                PointerError::NoLocation
                | PointerError::NoWindow
                | PointerError::Stale
                | PointerError::NotVisible => VactError::NoLocation,
                PointerError::Busy
                | PointerError::RateLimited
                | PointerError::Locked
                | PointerError::Timeout
                | PointerError::NotResponding => VactError::Busy,
                PointerError::BadArgs(_) | PointerError::Failed(_) => VactError::NotAvailable,
            }),
        };
        let _ = pending;
        match ok {
            Ok(()) => {
                if let VactRun::Stepping {
                    pending,
                    index,
                    deadline,
                    ..
                } = &mut self.vact.run
                {
                    *pending = VactWait::None;
                    *index += 1;
                    *deadline = now + STEP_DEADLINE;
                }
                self.vact_continue(now, fx);
            }
            Err(e) => self.vact_fail(run, &action, host, e, now, fx),
        }
    }

    /// Called on a document notice: an `await-node` sees the new node immediately, and a run
    /// whose document went away (Gone) or whose scope left it cancels with `Changed` (PA-3).
    pub(crate) fn vact_on_doc(
        &mut self,
        notice: &crate::doc_actor::DocNotice,
        fx: &mut ReaderEffects,
    ) {
        match notice {
            crate::doc_actor::DocNotice::Changed { doc, .. } => {
                if let VactRun::Stepping {
                    doc: Some((d, _)),
                    pending: VactWait::Await,
                    ..
                } = &self.vact.run
                    && d == doc
                {
                    self.vact_await_poll(self.now, fx);
                }
            }
            crate::doc_actor::DocNotice::Gone { doc } => match &self.vact.run {
                VactRun::Stepping {
                    doc: Some((d, _)), ..
                } if d == doc => {
                    self.vact_fail_current(VactError::Changed, fx);
                }
                VactRun::Confirming {
                    doc: Some((d, _)), ..
                } if d == doc => {
                    self.vact_cancel_silent();
                }
                VactRun::Stepping { .. } | VactRun::Confirming { .. } | VactRun::Idle => {}
            },
            crate::doc_actor::DocNotice::FirstUseful { .. }
            | crate::doc_actor::DocNotice::Site { .. }
            | crate::doc_actor::DocNotice::PrivateWindow { .. }
            | crate::doc_actor::DocNotice::SecretMarked { .. }
            | crate::doc_actor::DocNotice::Policy { .. }
            | crate::doc_actor::DocNotice::NoDocument { .. }
            | crate::doc_actor::DocNotice::InDocument { .. }
            | crate::doc_actor::DocNotice::WebApp { .. }
            | crate::doc_actor::DocNotice::WebAppOff { .. }
            | crate::doc_actor::DocNotice::Loaded { .. }
            | crate::doc_actor::DocNotice::FocusFailed { .. }
            | crate::doc_actor::DocNotice::ActionFailed { .. }
            | crate::doc_actor::DocNotice::ActionNoAction { .. }
            | crate::doc_actor::DocNotice::ActionDisplaced { .. }
            | crate::doc_actor::DocNotice::Live { .. }
            | crate::doc_actor::DocNotice::Label { .. }
            | crate::doc_actor::DocNotice::Probed { .. }
            | crate::doc_actor::DocNotice::SelectionDone { .. } => {}
        }
    }

    fn vact_finish(
        &mut self,
        run: u64,
        action: &VAction,
        host: NodeKey,
        moved: bool,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let started = if let VactRun::Stepping {
            run: r, started, ..
        } = &self.vact.run
            && *r == run
        {
            *started
        } else {
            now
        };
        let steps: Vec<String> = action.steps.iter().map(|s| s.code().to_string()).collect();
        tracing::info!(
            target: "gorca_vact",
            owner = %action.owner.id,
            action = action.id,
            kind = action.kind.code(),
            steps = %steps.join(","),
            outcome = "done",
            ms = now.saturating_duration_since(started).as_millis(),
            "vaction run"
        );
        self.vact.last_idle = run;
        self.vact.run = VactRun::Idle;
        let _ = host;
        if !moved && self.cmd.effective.verbosity.confirmations != Confirmations::Brief {
            let label = action.label.as_ref();
            let done = msg!(VactionsRunDone, label = label);
            self.say_queued(done.trim(), fx);
        }
    }

    fn vact_fail(
        &mut self,
        run: u64,
        action: &VAction,
        host: NodeKey,
        e: VactError,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let started = if let VactRun::Stepping {
            run: r, started, ..
        } = &self.vact.run
            && *r == run
        {
            *started
        } else {
            now
        };
        let steps: Vec<String> = action.steps.iter().map(|s| s.code().to_string()).collect();
        tracing::info!(
            target: "gorca_vact",
            owner = %action.owner.id,
            action = action.id,
            kind = action.kind.code(),
            steps = %steps.join(","),
            outcome = "failed",
            error = ?e,
            ms = now.saturating_duration_since(started).as_millis(),
            "vaction run"
        );
        self.vact.last_idle = run;
        self.vact.run = VactRun::Idle;
        let _ = host;
        let text = self.vact_error_text(e);
        self.say_error(&text, fx);
    }

    fn vact_error_text(&self, e: VactError) -> String {
        match e {
            VactError::NotAvailable => t(M::VactionsNotAvailable).to_owned(),
            VactError::Changed => t(M::VactionsChanged).to_owned(),
            VactError::MouseUnavailable => {
                let mut s = t(M::VactionsMouseUnavailable).to_owned();
                if let Some(h) = self.cmd.pointer_hint.as_deref() {
                    s.push(' ');
                    s.push_str(h);
                }
                s
            }
            VactError::Covered => t(M::VactionsCovered).to_owned(),
            VactError::NoLocation => t(M::VactionsNoLocation).to_owned(),
            VactError::Busy => t(M::VactionsBusy).to_owned(),
            VactError::Cancelled => t(M::VactionsCancelled).to_owned(),
        }
    }

    pub(crate) fn vact_cancel(&mut self, e: VactError, fx: &mut ReaderEffects) {
        let (run, host, action) = match self.vact.run.clone() {
            VactRun::Stepping {
                run, host, action, ..
            }
            | VactRun::Confirming {
                run, host, action, ..
            } => (Some(run), Some(host), Some(action)),
            VactRun::Idle => (None, None, None),
        };
        let Some(run) = run else {
            return;
        };
        self.vact.last_idle = run;
        self.vact.run = VactRun::Idle;
        if let (Some(host), Some(action)) = (host, action) {
            self.vact_fail(run, &action, host, e, self.now, fx);
        }
    }

    pub(crate) fn vact_cancel_silent(&mut self) {
        if let VactRun::Confirming { run, .. } = self.vact.run.clone() {
            self.vact.last_idle = run;
        }
        self.vact.run = VactRun::Idle;
    }

    /// Move the browse cursor to a step target and speak its line.
    fn vact_cursor_to(&mut self, doc: DocId, node: DocNodeId, fx: &mut ReaderEffects) {
        self.browse_cursor_to(doc, node, fx);
    }
}

fn step_target(step: &VActStep) -> VActTarget {
    match step {
        VActStep::Invoke(t, _)
        | VActStep::Focus(t)
        | VActStep::ScrollIntoView(t)
        | VActStep::Cursor(t) => *t,
        VActStep::Pointer(p) => p.target,
        VActStep::Hover(h) => h.target,
        VActStep::Keys(_) | VActStep::Await(_) => VActTarget::Host,
    }
}
