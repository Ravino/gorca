// SPDX-License-Identifier: GPL-3.0-or-later
//! The `Key` arm: classification result to effect, plus key echo.

use std::sync::atomic::Ordering;
use std::time::Instant;

use gorca_input_api::{KeyClass, KeyIntent};

use crate::SpeechIntent;
use crate::mode::Mode;
use crate::present::{key_echo, key_echo_is_action, key_echo_spoken, key_echo_text};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

impl Reader {
    pub(crate) fn on_key(&mut self, mut intent: KeyIntent, now: Instant, fx: &mut ReaderEffects) {
        // E-4: adopt the epoch carried by the key press so the utterance answering it is never
        // cancelled by that same key press.
        self.epoch.observe(intent.epoch);
        // A pending `gorca.quit` confirmation belongs to its next chord: any other key press
        // except the gorca modifier needed for that chord disarms it (accidental quit).
        if intent.kind == gorca_input_api::PressKind::Press
            && intent.event.pressed
            && self.cmd.quit_deadline.is_some()
            && !matches!(
                intent.class,
                KeyClass::Command(id) if id == crate::commands::CoreCmd::GorcaQuit.id()
            )
            && !self.keys.modifiers.contains(&intent.event.keysym)
        {
            self.cmd.quit_deadline = None;
        }
        // Any key press cancels a pending find (ADR-0034 §2.5); a find command starts a new one
        // below. A release never cancels: the release of the key that submitted the query (Enter)
        // arrives right after the press started the job, and would drop every cold result.
        if intent.event.pressed && intent.kind != gorca_input_api::PressKind::Release {
            self.find_cancel_pending();
        }
        if let Some(l) = &self.cmd.links {
            // The input lane watches this counter while learn mode holds the keyboard (LM-3).
            l.reader_ack.fetch_add(1, Ordering::AcqRel);
        }
        let braille_intent = matches!(intent.class, KeyClass::BrailleRoute(_))
            || intent
                .chord
                .is_some_and(|c| matches!(c.key, gorca_input_api::KeyRef::Brl(_)));
        if !braille_intent {
            self.observe_locks(&intent, fx);
        }
        // ADR-0028: an open actions menu owns the keyboard; a running plan aborts on any key.
        if self.vact_on_key(&intent, now, fx) {
            return;
        }
        // ADR-0012 §2.9: Escape skips the tutorial or closes "what's new" with one confirmation.
        if self.onboarding_on_escape(&intent, fx) {
            return;
        }
        // Diagnostics for keyboard reports (`RUST_LOG=gorca_keys=debug`). Only the gorca
        // modifiers (Insert, KP_Insert, Caps_Lock) are named; every other key, printable or not,
        // is never logged, so a log cannot leak typed text, a PIN or the timing of capitals.
        let ev = &intent.event;
        if is_logged_key(ev.keysym, &self.keys.modifiers) {
            tracing::debug!(
                target: "gorca_keys",
                keycode = ev.keycode,
                keysym = format_args!("{:#x}", ev.keysym),
                pressed = ev.pressed,
                state = format_args!("{:#x}", ev.modifiers.bits()),
                kind = ?intent.kind,
                class = ?intent.class,
                "modifier key"
            );
        }
        if intent.kind == gorca_input_api::PressKind::Press
            && intent.event.pressed
            && matches!(intent.event.keysym, 0xffe3 | 0xffe4)
        {
            self.web_ctrl_down(fx);
        }
        if intent.event.pressed
            && self.web.as_ref().is_some_and(|w| w.mode.is_active())
            && tracing::enabled!(target: "gorca_core::browse", tracing::Level::DEBUG)
        {
            trace_web_key(self, &intent);
        }
        match intent.class {
            KeyClass::Command(cmd) | KeyClass::Watched(cmd) => {
                self.run_command(cmd, &intent, now, fx);
            }
            KeyClass::Described(cmd) => self.describe(&intent, cmd, fx),
            KeyClass::Ambiguous { committed } => {
                self.ambiguous_keys += 1;
                self.note_pass_lost(&intent.event);
                self.pass_key_seen(&intent, fx);
                // A chord that matches a command but whose fate Mutter's rules leave unknown is
                // never executed (it might also have reached the application). Tell the user to
                // press it again, so silence is not mistaken for a broken screen reader. Only
                // for a real command chord, never for a modifier or an unbound key.
                if committed.is_some() && intent.kind == gorca_input_api::PressKind::Press {
                    self.cmd.ambiguous_cues += 1;
                    self.say(gorca_i18n::t(gorca_i18n::MsgId::KeyAgain), fx);
                }
            }
            KeyClass::ModifierPassThrough => {
                // LM-5: the double tap still reaches the application in learn mode.
                if matches!(self.mode, Mode::InputHelp { .. }) {
                    self.say(gorca_i18n::t(gorca_i18n::MsgId::KeyGorcaPassed), fx);
                }
            }
            KeyClass::PassToApp => {
                self.pass_key_seen(&intent, fx);
                if intent.event.pressed && self.native_copy_key(&intent) {
                    self.note_native_copy();
                }
                if self.review_left_by_key(&intent, fx) {
                    // With `interrupt = "never"` the press did not advance the epoch, so leaving
                    // review did (to purge the queued review speech): this key's echo takes it.
                    intent.epoch = self.epoch.current().max(intent.epoch);
                }
                self.focus_audit_on_key(&intent, fx);
                // The text layer speaks typed characters and erasures of an editable object
                // itself (ADR-0007 TE-1, TE-5): the generic echo would double them.
                let text_owns = self.text_key(&intent, fx);
                if !text_owns
                    && intent.event.pressed
                    && self.cmd.effective.echo.typed_characters
                    && let Some(text) = key_echo_text(
                        intent.event.unichar,
                        intent.event.keysym,
                        intent.event.modifiers,
                    )
                    && (!key_echo_is_action(&text) || self.cmd.effective.echo.command_keys)
                {
                    let id = self.utt_id();
                    let said = key_echo_spoken(&text, &self.text.verbalizer, &self.char_opts());
                    let mut u = key_echo(&said, id, intent.epoch);
                    self.mark_capital(&mut u);
                    let cue = self.capital_cue(&u);
                    fx.push(ReaderEffect::Speak(SpeechIntent { utterance: u }));
                    if let Some(c) = cue {
                        fx.push(ReaderEffect::Cue(c));
                    }
                }
            }
            KeyClass::Reserved(r) => self.reserved_key(r, fx),
            KeyClass::Entry(key) => self.on_entry(key, fx),
            KeyClass::BrailleRoute(route) => self.on_braille_route(route, &intent, fx),
            KeyClass::Swallowed | KeyClass::Injected => {}
        }
    }

    /// A positional braille routing-key hit (ADR-0009 §6.4): focus, review and browse routing
    /// in the Reader braille state.
    pub(crate) fn on_braille_route(
        &mut self,
        route: gorca_input_api::BrailleRouteEvent,
        _intent: &KeyIntent,
        fx: &mut ReaderEffects,
    ) {
        self.on_braille_route_impl(route, fx);
    }

    /// Escape, Return, KP_Enter and Shift+Return in Chooser and Prompt (ADR-0034 §2.2). The lane
    /// already sorted them out; the reserved key maps to the matching mode message.
    fn reserved_key(&mut self, key: gorca_input_api::ReservedKey, fx: &mut ReaderEffects) {
        use gorca_input_api::ReservedKey as R;
        match (&self.mode, key) {
            (Mode::Chooser { .. }, R::Cancel) => self.chooser_cancel(fx),
            (Mode::Chooser { .. }, R::Accept) => self.chooser_activate(false, fx),
            (Mode::Chooser { .. }, R::AcceptSecondary) => self.chooser_activate(true, fx),
            (Mode::Prompt { .. }, R::Cancel) => self.cancel_prompt(fx),
            (Mode::Prompt { .. }, R::Accept | R::AcceptSecondary) => self.submit_prompt(fx),
            _ => {}
        }
    }

    /// A key press that goes to the application ends review: the user is typing into the focused
    /// object, so the text layer (typed-character echo, erasures, caret) must own the key again
    /// instead of the generic key echo naming it. Review resumes at the focus on its next
    /// command (ADR-0006 4.1). Lone modifiers never leave review. The key's own press has already
    /// advanced the epoch (and cancelled the review speech), so leaving does not advance it a
    /// second time: that made the echo of this key, or of a key typed right after it, stale.
    /// Only with `keyboard.interrupt = "never"` (the press advances nothing) does leaving
    /// advance it, so that queued review speech is still purged; true then.
    fn review_left_by_key(&mut self, intent: &KeyIntent, fx: &mut ReaderEffects) -> bool {
        if !intent.event.pressed
            || !matches!(self.mode, Mode::Review { .. })
            || (0xffe1..=0xffee).contains(&intent.event.keysym)
        {
            return false;
        }
        let never = self.cmd.effective.keyboard.interrupt == gorca_config::InterruptPolicy::Never;
        self.review_cancel_pending();
        self.on_mode_epoch(crate::mode::ModeMsg::ExitReview, never, fx);
        self.text_resync_after_review(fx);
        never
    }

    /// A key that is going to the application reaches a Reader whose picture of the focus may
    /// have been lost without a focus event (a popup or dialog closed, a lookup failed, an
    /// extension was not attached yet): every state that waits for the next focus event to be
    /// repaired is checked here, so one key press is enough, not an Alt+Tab. A terminal that
    /// holds the focus but is not tracked is tracked again; a web application that is not
    /// browsing resolves its focus again. Both are rate limited and never guess the focus: they
    /// start from the focus state the Reader already holds.
    pub(crate) fn focus_audit_on_key(&mut self, intent: &KeyIntent, fx: &mut ReaderEffects) {
        if !intent.event.pressed || !self.text_active() {
            return;
        }
        let crate::focus::FocusState::Focused {
            node, presented, ..
        } = self.focus
        else {
            return;
        };
        if self.selection_node == Some(node) {
            return;
        }
        // The focus event came, but its presentation never finished (the read failed twice, the
        // application was busy): nothing was tracked or announced. Present it again.
        if !presented && self.represent_unfinished_focus(node, fx) {
            return;
        }
        if !self.term_retrack_on_key(fx) {
            self.web_resync_on_key(node, fx);
        }
    }

    /// The focused node was never presented: ask for it again, once per `REPRESENT_INTERVAL`,
    /// and only when its first try is long over (it is not simply still in flight).
    fn represent_unfinished_focus(
        &mut self,
        node: gorca_model::NodeKey,
        fx: &mut ReaderEffects,
    ) -> bool {
        let now = self.now;
        let Some((n, at)) = self.last_focus else {
            return false;
        };
        if n != node || now.saturating_duration_since(at) < REPRESENT_AFTER {
            return false;
        }
        if let Some((rn, rat)) = self.focus_represent_at
            && rn == node
            && now.saturating_duration_since(rat) < REPRESENT_INTERVAL
        {
            return false;
        }
        self.focus_represent_at = Some((node, now));
        self.counters.focus_represented_on_key += 1;
        tracing::debug!(
            ?node,
            "focused node never presented: presenting it again at a key"
        );
        self.represent_focus(node, fx);
        true
    }
}

/// A focus whose presentation has not finished this long after the event is presented again by
/// the next key.
const REPRESENT_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);
/// The shortest time between two such presentations.
const REPRESENT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// May the keyboard diagnostics name this key? Only the configured gorca modifiers (Insert,
/// KP_Insert, Caps_Lock): non-printable keysyms, so a log cannot leak typed text, a PIN or the
/// timing of capitals. Shift, Control and every printable or keypad key stay anonymous.
fn is_logged_key(keysym: u32, gorca_modifiers: &[u32]) -> bool {
    use gorca_input_api::MODIFIER_KEYS;
    MODIFIER_KEYS
        .iter()
        .any(|m| m.keysym == keysym && gorca_modifiers.contains(&keysym))
}

/// One debug line per key press while a web document is active (`gorca_core::browse`): the
/// verdict of the input lane (a gorca command, or a key the page gets) next to the mode. The
/// keysym is named only for non-printable keys; printable ones are never logged.
fn trace_web_key(r: &Reader, intent: &KeyIntent) {
    let sym = intent.event.keysym;
    let printable = intent.event.unichar != 0 && !(0xffe1..=0xffee).contains(&sym);
    let (verdict, cmd) = match intent.class {
        KeyClass::Command(c) => ("consumed_by_gorca", crate::commands::CoreCmd::from_id(c)),
        KeyClass::Watched(c) => ("watched_command", crate::commands::CoreCmd::from_id(c)),
        KeyClass::Described(_) => ("described_in_learn_mode", None),
        KeyClass::Ambiguous { .. } => ("ambiguous_not_executed", None),
        KeyClass::ModifierPassThrough => ("modifier_passed_to_page", None),
        KeyClass::PassToApp => ("passed_to_page_not_grabbed", None),
        KeyClass::Swallowed => ("swallowed", None),
        KeyClass::Reserved(_) => ("reserved_modal_key", None),
        KeyClass::Entry(_) => ("entry_text", None),
        KeyClass::BrailleRoute(_) => ("braille_route", None),
        KeyClass::Injected => ("injected", None),
    };
    tracing::debug!(
        target: "gorca_core::browse",
        what = "web_key",
        verdict,
        cmd = ?cmd,
        keysym = %if printable { String::from("printable") } else { format!("{sym:#x}") },
        mode = ?r.mode,
        web_mode = ?r.web_mode(),
    );
}

#[cfg(test)]
mod diag_tests {
    use super::is_logged_key;

    const MODS: [u32; 3] = [0xff63, 0xff9e, 0xffe5];

    #[test]
    fn only_the_gorca_modifiers_are_named() {
        for ks in MODS {
            assert!(is_logged_key(ks, &MODS), "{ks:#x}");
        }
        // Not configured, so not named.
        assert!(!is_logged_key(0xff9e, &[0xff63]));
        // Shift and Control reveal capitals and shortcuts.
        for ks in [0xffe1, 0xffe2, 0xffe3, 0xffe4, 0xffe9, 0xffeb, 0xff7f] {
            assert!(!is_logged_key(ks, &MODS), "{ks:#x}");
        }
    }

    /// No printable or keypad keysym reaches the diagnostic log, whatever the configuration.
    #[test]
    fn no_printable_keysym_reaches_the_log() {
        for keysym in (0x20..=0xff).chain(0xff80..=0xffbf) {
            if keysym == 0xff9e {
                continue; // KP_Insert: the keypad Insert modifier itself
            }
            assert!(!is_logged_key(keysym, &MODS), "{keysym:#x}");
            // Even a printable key configured as a modifier by mistake stays anonymous.
            assert!(!is_logged_key(keysym, &[keysym]), "{keysym:#x} as modifier");
        }
    }
}
