// SPDX-License-Identifier: GPL-3.0-or-later
//! S-9a: clipboard queue, `info.clipboard`, `speech.copy_last` and copy effects.

use super::*;
use crate::chooser::ChooserEffect;
use crate::clipboard::{
    ClipError, ClipText, ClipboardEffect, ClipboardMsg, ClipboardOutcome, READ_FULL_SCALARS,
};
use crate::reader::BackgroundMsg;

fn gets(fx: &ReaderEffects) -> Vec<u64> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Clipboard(ClipboardEffect::Get { req, .. }) = e {
                Some(*req)
            } else {
                None
            }
        })
        .collect()
}

fn sets(fx: &ReaderEffects) -> Vec<(u64, String)> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Clipboard(ClipboardEffect::Set { req, text, .. }) = e {
                Some((*req, text.as_str().to_owned()))
            } else {
                None
            }
        })
        .collect()
}

fn done(req: u64, result: Result<ClipboardOutcome, ClipError>) -> ReaderMsg {
    ReaderMsg::Background(BackgroundMsg::Clipboard(ClipboardMsg::Done { req, result }))
}

fn text_reply(req: u64, text: &str) -> ReaderMsg {
    done(
        req,
        Ok(ClipboardOutcome::Text(
            ClipText::new(text.to_owned()).expect("fits"),
        )),
    )
}

fn speak_id(fx: &ReaderEffects) -> Option<gorca_model::UttId> {
    fx.iter().find_map(|e| {
        if let ReaderEffect::Speak(s) = e {
            Some(s.utterance.id)
        } else {
            None
        }
    })
}

fn remember(f: &mut Fx, text: &str) -> gorca_model::UttId {
    let id = f.reader.utt_id();
    f.reader.cmd.last_spoken = Some(crate::present::message(text, id, f.epoch.current()));
    id
}

#[test]
fn info_clipboard_reads_through_the_queue_and_the_text_is_never_kept_or_shown() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    let req = gets(&fx)[0];
    let fx = f
        .reader
        .handle(text_reply(req, "canary-clipboard-7f3a"), f.now);
    assert_eq!(spoken(&fx), ["canary-clipboard-7f3a"]);
    let id = speak_id(&fx).expect("spoken");
    assert!(
        f.reader.cmd.viewer_gate.is_private(id),
        "viewer must hide it"
    );
    assert_eq!(f.reader.cmd.quick.history.items_len(), 0, "no history");
    assert!(f.reader.cmd.last_spoken.is_none(), "not repeatable");
    // The summary path is private too: nothing of the content reaches history or repeat-last.
    let long = "z".repeat(READ_FULL_SCALARS + 5);
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    let req = gets(&fx)[0];
    let fx = f.reader.handle(text_reply(req, &long), f.now);
    assert_eq!(spoken(&fx), ["clipboard: 1 line, 1029 characters"]);
    let id = speak_id(&fx).expect("spoken");
    assert!(f.reader.cmd.viewer_gate.is_private(id));
    assert_eq!(f.reader.cmd.quick.history.items_len(), 0);
    assert!(f.reader.cmd.last_spoken.is_none());
}

#[test]
fn info_clipboard_speaks_a_long_clipboard_as_a_summary_and_twice_in_full() {
    let mut f = fixture();
    let long = "word\n".repeat(300);
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    let req = gets(&fx)[0];
    let fx = f.reader.handle(text_reply(req, &long), f.now);
    assert_eq!(spoken(&fx), ["clipboard: 301 lines, 1500 characters"]);
    // The second press (x2) reads again and speaks the whole text.
    let fx = f.run(CoreCmd::InfoClipboard, 2);
    let req = gets(&fx)[0];
    let fx = f.reader.handle(text_reply(req, &long), f.now);
    assert_eq!(spoken(&fx), [long]);
}

#[test]
fn info_clipboard_handles_empty_failed_and_timed_out_reads() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    let req = gets(&fx)[0];
    let fx = f.reader.handle(
        done(req, Ok(ClipboardOutcome::Text(ClipText::empty()))),
        f.now,
    );
    assert_eq!(spoken(&fx), ["empty clipboard"]);
    // A transport failure says the clipboard is not available; transient/failed reads report a
    // failed read instead of collapsing every error class.
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    let req = gets(&fx)[0];
    let fx = f
        .reader
        .handle(done(req, Err(ClipError::Unavailable)), f.now);
    assert_eq!(spoken(&fx), ["clipboard not available"]);
    for error in [
        ClipError::Failed,
        ClipError::Timeout,
        ClipError::TooLarge,
        ClipError::Busy,
    ] {
        let fx = f.run(CoreCmd::InfoClipboard, 1);
        let req = gets(&fx)[0];
        let fx = f.reader.handle(done(req, Err(error)), f.now);
        assert_eq!(spoken(&fx), ["clipboard read failed"], "{error:?}");
    }
    // A hung sink is abandoned at the 250 ms deadline by the Reader's own timer.
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    assert_eq!(gets(&fx).len(), 1);
    f.now += Duration::from_millis(300);
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(spoken(&fx), ["clipboard read failed"]);
    // The queue is free again.
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    assert_eq!(gets(&fx).len(), 1);
}

#[test]
fn one_read_and_one_write_share_the_queue_and_the_newer_request_wins() {
    let mut f = fixture();
    remember(&mut f, "hello");
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (req1, text) = sets(&fx)[0].clone();
    assert_eq!(text, "hello");
    // The read replaces the pending write; nothing is dispatched until the first settles.
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    assert!(gets(&fx).is_empty(), "one request in flight at a time");
    let fx = f
        .reader
        .handle(done(req1, Ok(ClipboardOutcome::Written)), f.now);
    assert!(
        spoken(&fx).is_empty(),
        "the superseded write announces nothing: {:?}",
        spoken(&fx)
    );
    let req2 = gets(&fx)[0];
    let fx = f.reader.handle(text_reply(req2, "from clipboard"), f.now);
    assert_eq!(spoken(&fx), ["from clipboard"]);
}

#[test]
fn a_hung_write_fails_at_the_deadline_and_frees_the_queue() {
    let mut f = fixture();
    remember(&mut f, "hello");
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    assert_eq!(sets(&fx).len(), 1);
    f.now += Duration::from_millis(600);
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(spoken(&fx), ["copy failed"]);
    let fx = f.run(CoreCmd::InfoClipboard, 1);
    assert_eq!(gets(&fx).len(), 1, "the queue is free");
}

#[test]
fn a_failed_or_silent_write_reports_per_editing_announce_clipboard() {
    let mut f = fixture();
    remember(&mut f, "hello");
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (req, _) = sets(&fx)[0].clone();
    let fx = f.reader.handle(done(req, Err(ClipError::Locked)), f.now);
    assert_eq!(spoken(&fx), ["clipboard not available"]);
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (req, _) = sets(&fx)[0].clone();
    let fx = f.reader.handle(done(req, Err(ClipError::Failed)), f.now);
    assert_eq!(spoken(&fx), ["copy failed"]);
    // Success says "copied" only when the setting asks for it.
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (req, _) = sets(&fx)[0].clone();
    let fx = f
        .reader
        .handle(done(req, Ok(ClipboardOutcome::Written)), f.now);
    assert_eq!(spoken(&fx), ["copied"]);
    Arc::make_mut(&mut f.reader.cmd.effective)
        .editing
        .announce_clipboard = false;
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (req, _) = sets(&fx)[0].clone();
    let fx = f
        .reader
        .handle(done(req, Ok(ClipboardOutcome::Written)), f.now);
    assert!(spoken(&fx).is_empty());
}

#[test]
fn speech_copy_last_refuses_a_sensitive_utterance_and_copies_a_plain_one() {
    let mut f = fixture();
    let id = remember(&mut f, "hunter2");
    f.reader.text.sensitive_utt = Some(id);
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    assert_eq!(spoken(&fx), ["not copied, protected text"]);
    assert!(sets(&fx).is_empty(), "no sink write for a protected text");
    f.reader.text.sensitive_utt = None;
    remember(&mut f, "plain words");
    let fx = f.run(CoreCmd::SpeechCopyLast, 1);
    let (_, text) = sets(&fx)[0].clone();
    assert_eq!(text, "plain words");
}

#[test]
fn extension_copy_effects_go_through_the_queue_and_not_speech() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.apply_chooser_effects(
        vec![
            ChooserEffect::CopyText("extension text".into()),
            ChooserEffect::Speak("spoken".into()),
        ],
        &mut fx,
    );
    let (_, text) = sets(&fx)[0].clone();
    assert_eq!(text, "extension text");
    assert_eq!(spoken(&fx), ["spoken"]);
}
