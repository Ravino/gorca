// SPDX-License-Identifier: GPL-3.0-or-later
//! The `Mode` arm: mode state machine steps and their effects.

use gorca_model::Lookup;

use crate::mode::{BaseMode, Mode, ModeEffect, ModeMsg, ReviewFrom};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

impl Reader {
    pub(crate) fn on_mode(&mut self, m: ModeMsg, fx: &mut ReaderEffects) {
        self.on_mode_epoch(m, true, fx);
    }

    /// [`Reader::on_mode`]; `advance` false drops the epoch advance of the step. A key press that
    /// causes the step has advanced the epoch itself (the input lane, `interrupt_on_keys`), and
    /// advancing again would make this key's echo, and any key typed before the Reader runs,
    /// older than the epoch: the speech lane drops stale utterances.
    pub(crate) fn on_mode_epoch(&mut self, m: ModeMsg, advance: bool, fx: &mut ReaderEffects) {
        let old = self.mode;
        let (mut next, effects) = self.mode.step(m, &self.keys);
        if next != old
            && let ModeMsg::Abort { .. } = m
            && let Some(resume) = match old {
                Mode::Chooser { resume, .. } | Mode::Prompt { resume, .. } => Some(resume),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Map { .. } => None,
            }
            && !self.resume_is_live(resume)
        {
            // ADR-0034 §2.1: an abort restores `resume` only after revalidating it; a gone
            // Browse document or Review origin falls back to Focus.
            next = Mode::Focus;
        }
        self.mode = next;
        if !matches!(self.mode, Mode::Map { .. }) {
            self.map_mode = None;
        }
        // The virtual-copy gate follows the mode: refresh before any `current_grabs` the mode
        // effects build (ADR-0021 SM-7).
        self.refresh_open_gates();
        if next != old {
            // A mode change cancels a pending find (ADR-0034 §2.5); a find command starts a new
            // one after its mode change.
            self.find_cancel_pending();
        }
        for e in effects {
            match e {
                ModeEffect::AdvanceEpoch => {
                    if advance {
                        self.epoch.advance();
                    }
                }
                ModeEffect::SetGrabSet(_) => {
                    fx.push(ReaderEffect::SetGrabSet(self.current_grabs()));
                }
            }
        }
        self.modal_after_mode(old, m, fx);
    }

    /// Revalidate a base mode against the live document registry and mirror (ADR-0034 §2.1).
    pub(crate) fn resume_is_live(&self, base: BaseMode) -> bool {
        let doc_live = |doc| {
            self.web
                .as_ref()
                .is_some_and(|web| web.docs.get(doc).is_some())
        };
        match base {
            BaseMode::Focus => true,
            BaseMode::Browse { doc, .. } => doc_live(doc),
            BaseMode::Review { origin, .. } => {
                let gone = match origin.node {
                    crate::review::ReviewNode::Node(k) => {
                        matches!(self.dir.view(k), Lookup::Gone)
                    }
                    crate::review::ReviewNode::Doc { doc, .. } => !doc_live(doc),
                    crate::review::ReviewNode::Desktop => false,
                };
                if gone {
                    return false;
                }
                match origin.from {
                    ReviewFrom::Focus => true,
                    ReviewFrom::Browse { doc, .. } => doc_live(doc),
                }
            }
        }
    }
}
