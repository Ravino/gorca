// SPDX-License-Identifier: GPL-3.0-or-later
//! The Reader's Control1 path (ADR-0011 slice S-3): every `ControlMsg::Control` request is
//! answered without I/O and without waiting; edits go through the pure S-1 plans on the
//! published [`ProfileSnapshot`], saves and reloads complete on the config task's answer, and no
//! Control1 mutation makes the Reader speak (CTL-4).

use std::sync::Arc;
use std::time::Instant;

use gorca_config::control::{self as ctl, ControlRefusal, ControlTarget};
use gorca_config::profiles::ProfileSnapshot;
use gorca_i18n::{MsgId as M, t};
use gorca_model::{Prio, SegmentKind};

use super::profiles::{save_note, to_wire_diag};
use super::state::{
    ConfigRequest, ControlOp, ControlReply, ControlRequest, ControlWireDiag, SaveKind, SaveProfiles,
};
use crate::SpeechIntent;
use crate::present::message;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

fn err_diag(code: &str, path: impl Into<String>) -> ControlWireDiag {
    to_wire_diag(ctl::error_diag(gorca_i18n::language(), code, path))
}

fn refusal_diag(r: &ControlRefusal, path: impl Into<String>) -> ControlWireDiag {
    to_wire_diag(r.diag(gorca_i18n::language(), path))
}

impl Reader {
    /// Handle one `ControlMsg::Control` request. No I/O, no awaits, no Reader speech.
    pub(crate) fn on_control_request(
        &mut self,
        req: ControlRequest,
        now: Instant,
        fx: &mut ReaderEffects,
    ) {
        let reply = req.reply;
        match req.op {
            ControlOp::Save => {
                self.control_save(now, reply, fx);
            }
            ControlOp::Revert => {
                self.control_revert(now, &reply, fx);
            }
            ControlOp::Reload => {
                self.control_reload(now, reply, fx);
            }
            ControlOp::Set { target, key, value } => {
                self.control_set(&target, &key, value, now, &reply, fx);
            }
            ControlOp::Reset { target, key } => {
                self.control_reset(&target, &key, now, &reply, fx);
            }
            ControlOp::CreateProfile { name, triggers } => {
                self.control_create_profile(&name, &triggers, now, &reply, fx);
            }
            ControlOp::RenameProfile { id, name } => {
                self.control_rename_profile(&id, &name, now, &reply, fx);
            }
            ControlOp::DeleteProfile { id } => {
                self.control_delete_profile(&id, now, &reply, fx);
            }
            ControlOp::SetEnabled { id, on } => {
                self.control_set_enabled(&id, on, now, &reply, fx);
            }
            ControlOp::SetPin { app, pin } => {
                self.control_set_pin(&app, &pin, now, &reply, fx);
            }
            ControlOp::PreviewVoice { voice, text } => {
                self.control_preview_voice(&voice, &text, &reply, fx);
            }
            ControlOp::PlayCue { cue } => {
                if !self.cmd.effective.sounds.enabled || self.safe_mode_active() {
                    let _ = reply.try_send(ControlReply::Diags(vec![err_diag(
                        "not-audible",
                        cue.name(),
                    )]));
                    return;
                }
                fx.push(ReaderEffect::Cue(cue));
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            ControlOp::TempRules(rules) => {
                if rules.is_empty() {
                    self.set_text_temp_layer(None);
                    let _ = reply.try_send(ControlReply::Diags(Vec::new()));
                    return;
                }
                let built = gorca_speech::dict::compile_rules(
                    &rules,
                    gorca_speech::dict::Limits::default(),
                )
                .and_then(|layer| {
                    gorca_speech::dict::check_silence(
                        &layer,
                        &gorca_speech::dict::ProbeCorpus::builtin(),
                    )
                    .map(|()| layer)
                });
                match built {
                    Ok(layer) => {
                        self.set_text_temp_layer(Some(Arc::new(layer)));
                        let _ = reply.try_send(ControlReply::Diags(Vec::new()));
                    }
                    Err(d) => {
                        let code = if d.message.contains("silence_guard") {
                            "silence-guard"
                        } else {
                            "rejected-rule"
                        };
                        let _ =
                            reply.try_send(ControlReply::Diags(vec![err_diag(code, "temporary")]));
                    }
                }
            }
        }
    }

    /// A refusal common to edits: no profile runtime, safe mode, a save in flight.
    fn control_edit_refusal(
        &mut self,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        need_safe: bool,
        path: &str,
    ) -> bool {
        if self.cmd.profiles.is_none() {
            let _ = reply.try_send(ControlReply::Unavailable);
            return true;
        }
        if need_safe && self.safe_mode_active() {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("safe-mode", path)]));
            return true;
        }
        if self.cmd.profiles.as_mut().is_some_and(|rt| rt.busy(now)) {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("save-pending", path)]));
            return true;
        }
        false
    }

    /// Install a planned snapshot and publish it with SW-3 ordering; no speech.
    fn control_install(&mut self, snap: ProfileSnapshot, fx: &mut ReaderEffects) {
        let changed = self
            .cmd
            .profiles
            .as_ref()
            .is_some_and(|rt| snap.generation != rt.control_snapshot().generation);
        if let Some(rt) = self.cmd.profiles.as_mut() {
            rt.control_install(snap);
        }
        if changed {
            self.profile_switched(fx);
        }
    }

    fn control_save(
        &mut self,
        now: Instant,
        reply: gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        let Some(rt) = self.cmd.profiles.as_mut() else {
            let _ = reply.try_send(ControlReply::Unavailable);
            return;
        };
        if rt.busy(now) {
            let _ = reply.try_send(ControlReply::Busy);
            return;
        }
        let note = save_note(rt.control_snapshot());
        if !note.global && note.profiles.is_empty() {
            let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            return;
        }
        let id = rt.control_begin_save(note, now, reply);
        let req = SaveProfiles {
            id,
            snapshot: rt.published(),
            kind: SaveKind::All,
        };
        fx.push(ReaderEffect::Config(ConfigRequest::SaveProfiles(Box::new(
            req,
        ))));
    }

    fn control_revert(
        &mut self,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        let Some(rt) = self.cmd.profiles.as_mut() else {
            let _ = reply.try_send(ControlReply::Unavailable);
            return;
        };
        if rt.busy(now) {
            let _ = reply.try_send(ControlReply::Busy);
            return;
        }
        let reverted = rt.control_snapshot().revert();
        rt.control_install(reverted);
        self.profile_switched(fx);
        let _ = reply.try_send(ControlReply::Diags(Vec::new()));
    }

    fn control_reload(
        &mut self,
        now: Instant,
        reply: gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        let Some(rt) = self.cmd.profiles.as_mut() else {
            let _ = reply.try_send(ControlReply::Unavailable);
            return;
        };
        if rt.busy(now) {
            let _ = reply.try_send(ControlReply::Busy);
            return;
        }
        rt.control_begin_reload(reply);
        fx.push(ReaderEffect::Config(ConfigRequest::Reload));
    }

    fn control_set(
        &mut self,
        target: &str,
        key: &str,
        value: gorca_config::Value,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, false, key) {
            return;
        }
        let Some(t) = ControlTarget::parse(target) else {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("parse", target)]));
            return;
        };
        if matches!(t, ControlTarget::Profile(_)) && self.safe_mode_active() {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("safe-mode", key)]));
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        let kref = match ctl::key_ref(&snap, key) {
            Ok(k) => k,
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, key)]));
                return;
            }
        };
        match ctl::plan_control_set(&snap, &t, &kref, value) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, key)]));
            }
        }
    }

    fn control_reset(
        &mut self,
        target: &str,
        key: &str,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, false, key) {
            return;
        }
        let Some(t) = ControlTarget::parse(target) else {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("parse", target)]));
            return;
        };
        if matches!(t, ControlTarget::Profile(_)) && self.safe_mode_active() {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("safe-mode", key)]));
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        let kref = match ctl::key_ref(&snap, key) {
            Ok(k) => k,
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, key)]));
                return;
            }
        };
        match ctl::plan_control_reset(&snap, &t, &kref) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, key)]));
            }
        }
    }

    fn control_create_profile(
        &mut self,
        name: &str,
        triggers: &[ctl::TriggerSpec],
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        let _ = fx;
        if self.control_edit_refusal(now, reply, true, "profile") {
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        match ctl::plan_profile_create(&snap, name, triggers) {
            Ok((next, id)) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::ProfileCreated {
                    id,
                    diags: Vec::new(),
                });
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, "profile")]));
            }
        }
    }

    fn control_rename_profile(
        &mut self,
        id: &str,
        name: &str,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, true, id) {
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        match ctl::plan_profile_rename(&snap, id, name) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, id)]));
            }
        }
    }

    fn control_delete_profile(
        &mut self,
        id: &str,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, true, id) {
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        match ctl::plan_profile_delete(&snap, id) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, id)]));
            }
        }
    }

    fn control_set_enabled(
        &mut self,
        id: &str,
        on: bool,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, true, id) {
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        match ctl::plan_profile_enabled(&snap, id, on) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, id)]));
            }
        }
    }

    fn control_set_pin(
        &mut self,
        app: &str,
        pin: &str,
        now: Instant,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if self.control_edit_refusal(now, reply, true, app) {
            return;
        }
        let Some(rt) = self.cmd.profiles.as_ref() else {
            return;
        };
        let snap = rt.control_snapshot().clone();
        match ctl::plan_profile_pin(&snap, app, pin) {
            Ok(next) => {
                self.control_install(next, fx);
                let _ = reply.try_send(ControlReply::Diags(Vec::new()));
            }
            Err(r) => {
                let _ = reply.try_send(ControlReply::Diags(vec![refusal_diag(&r, app)]));
            }
        }
    }

    fn control_preview_voice(
        &mut self,
        voice: &str,
        text: &str,
        reply: &gorca_rt::mpsc::Sender<ControlReply>,
        fx: &mut ReaderEffects,
    ) {
        if !self.cmd.speech_on {
            let _ = reply.try_send(ControlReply::Diags(vec![err_diag("speech-off", voice)]));
            return;
        }
        let sample = if text.trim().is_empty() {
            t(M::SettingsPreviewSample).to_owned()
        } else {
            text.to_owned()
        };
        let id = self.utt_id();
        let mut u = message(&sample, id, self.epoch.current());
        u.prio = Prio::Notification;
        for s in &mut u.segments {
            s.kind = SegmentKind::Text;
        }
        let voice = (!voice.trim().is_empty()).then(|| Arc::from(voice.trim()));
        fx.push(ReaderEffect::PreviewVoice {
            intent: SpeechIntent { utterance: u },
            voice,
        });
        let _ = reply.try_send(ControlReply::Diags(Vec::new()));
    }
}

/// Reply to a Control1 `Reload` once the explicit load landed: load problems are warnings, and a
/// file from a newer gorca is an error.
pub(crate) fn reply_reload(
    reply: &gorca_rt::mpsc::Sender<ControlReply>,
    loaded: &super::state::LoadedSettings,
) {
    let lang = gorca_i18n::language();
    let mut diags = Vec::new();
    if loaded.newer_schema {
        diags.push(to_wire_diag(ctl::error_diag(
            lang,
            "newer-schema",
            "global",
        )));
    }
    for p in &loaded.problems {
        let mut d = ctl::warning_diag(lang, "parse", "");
        d.message = p.to_string();
        diags.push(to_wire_diag(d));
    }
    let _ = reply.try_send(ControlReply::Diags(diags));
}
