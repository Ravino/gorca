// SPDX-License-Identifier: GPL-3.0-or-later
//! Elements list command and item actions (ADR-0034 §2.4, M15 S-8).
//!
//! `browse.elements_list` opens the in-reader chooser over the active browse document's
//! [`ElementsSource`]; an empty document says "no elements" without opening a mode. After the
//! chooser closes, the validated item action runs here: `Move` puts the browse cursor on the
//! node's line and speaks it; `Activate` sends the document's `DocAction` (`Focus` for a field
//! that takes keys, `Activate` (`Primary`) for a link, button or toggle control) with the same pass-through
//! rules as browse Enter.

use gorca_i18n::{MsgId as M, t};
use gorca_model::sem::{Press, SemRole};
use gorca_model::{ActivateIntent, Activation, DocAction, DocId, DocNodeId};

use super::commands::{SCROLL_DEBOUNCE, WebEffect, line_items, node_facts, pos_lookup};
use super::cursor;
use super::forms::{self, Reason};
use super::{ActivatedNode, WebEv, WebMode};
use crate::chooser::sources::elements::ElementsSource;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

impl Reader {
    /// `browse.elements_list`: open the chooser over the active browse document (ADR-0034 §2.4).
    pub(crate) fn elements_list(&mut self, fx: &mut ReaderEffects) {
        let Some(b) = self.web.as_ref() else {
            self.say(t(M::WebBrowseUnavailable), fx);
            return;
        };
        let doc = match b.mode {
            WebMode::Browse { doc, .. } => doc,
            WebMode::Loading { .. } => {
                self.say(t(M::WebLoading), fx);
                return;
            }
            WebMode::Focus { .. } | WebMode::Inactive => {
                self.say(t(M::WebNotInPage), fx);
                return;
            }
        };
        let Some(h) = b.docs.get(doc) else {
            self.say(t(M::WebNotInPage), fx);
            return;
        };
        let avail = self.vact_avail();
        let hints = b.docs.hints_for(doc);
        let source = ElementsSource::with_virtual_buttons_and_hints(
            doc,
            h.read.clone(),
            avail.buttons,
            Some(hints),
        );
        if source.is_empty() {
            self.say(t(M::ChooserNoElements), fx);
            return;
        }
        self.open_chooser_source(Box::new(source), fx);
    }

    /// After the chooser closed: move the browse cursor to the node's line and speak it.
    pub(crate) fn elements_move(&mut self, doc: DocId, node: DocNodeId, fx: &mut ReaderEffects) {
        let got = {
            let Some(b) = self.web.as_ref() else { return };
            let Some(h) = b.docs.get(doc) else { return };
            let max_line = b.settings.max_line;
            let pos = pos_lookup(&self.pos_memo, b, doc);
            let avail = self.vact_avail();
            h.read.with(|d| {
                if !d.is_attached(node) {
                    return None;
                }
                let off = cursor::content_start(d, node)?;
                let cur = cursor::cursor_at(d, off)?;
                Some((cur, off, line_items(d, max_line, off, Some(&pos), avail)))
            })
        };
        let Some((cur, off, items)) = got else {
            return;
        };
        if !matches!(
            self.web.as_ref().map(|b| b.mode),
            Some(WebMode::Browse { doc: d, .. }) if d == doc
        ) {
            return;
        }
        let now = self.now;
        if let Some(b) = self.web.as_mut() {
            b.grace_fallback = None;
            b.announced_change = None;
            b.displaced = None;
            b.armed_click = None;
            b.entry_wait = None;
        }
        self.web_set_cursor(doc, cur, off, now);
        self.web_speak(&items, fx);
        self.web_sync_pass_grabs(fx);
        self.note_cursor_sig();
        fx.push(ReaderEffect::ArmTimer(now + SCROLL_DEBOUNCE));
    }

    /// After the chooser closed: activate the doc node like browse Enter (`DocAction::Focus` for
    /// a field that takes keys, `DocAction::Click` otherwise; ADR-0034 §2.4).
    pub(crate) fn elements_activate(
        &mut self,
        doc: DocId,
        node: DocNodeId,
        fx: &mut ReaderEffects,
    ) {
        // A synthetic node is never sent to a connector (ADR-0028 VA-6): a virtual button runs
        // its host's offered action, a synthetic container does nothing.
        let synthetic = self
            .web
            .as_ref()
            .and_then(|b| b.docs.get(doc))
            .and_then(|h| {
                h.read.with(|d| {
                    (d.is_attached(node) && crate::vact::is_synthetic(d, node))
                        .then(|| crate::vact::vbutton_of(d, node))
                })
            });
        if let Some(button) = synthetic {
            if button.is_some() {
                self.vact_activate_button(doc, node, crate::vact::ConfirmGesture::ElementsList, fx);
            }
            return;
        }
        let facts = {
            let Some(b) = self.web.as_ref() else { return };
            let Some(h) = b.docs.get(doc) else { return };
            h.read.with(|d| {
                if !d.is_attached(node) {
                    return None;
                }
                let (role, pass_facts, toggles) = node_facts(d, node);
                let passes = forms::passes_through(role, pass_facts, Reason::Activate);
                let toggle_button = d
                    .node(node)
                    .and_then(|v| v.sem_ref())
                    .is_some_and(|e| e.sem.press != Press::NotToggle);
                let checkable = matches!(
                    role,
                    SemRole::Checkbox
                        | SemRole::MenuItemCheckbox
                        | SemRole::Radio
                        | SemRole::MenuItemRadio
                        | SemRole::Switch
                ) || (role == SemRole::Button && toggle_button);
                Some((passes, role, toggles, checkable))
            })
        };
        let Some((passes, role, toggles, checkable)) = facts else {
            return;
        };
        let cursor = match self.web.as_ref().map(|b| b.mode) {
            Some(WebMode::Browse { doc: d, cur, .. }) if d == doc => cur.node,
            _ => return,
        };
        if passes {
            // Browse -> Focus{Auto}; the machine emits `Action::Focus`.
            self.web_apply(WebEv::Activate { node, passes: true }, fx, false);
            self.web_speak(&[], fx);
            return;
        }
        let now = self.now;
        if let Some(b) = self.web.as_mut() {
            b.activated = Some(now);
            b.activated_node = Some(ActivatedNode {
                cursor,
                target: node,
                role,
                toggles,
                at: now,
            });
            b.click_target = checkable.then_some((node, now));
            b.click_pending = Some((node, now));
        }
        self.web_record_action_origin(doc, cursor);
        fx.push(ReaderEffect::Web(WebEffect::Act {
            doc,
            node,
            act: DocAction::Activate(Activation::new(ActivateIntent::Primary)),
        }));
    }
}
