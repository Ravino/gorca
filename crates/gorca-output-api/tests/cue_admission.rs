use gorca_model::UttId;
use gorca_output_api::queue::admit;
use gorca_output_api::{CueId, SpeechCmd, Verbalized, VoiceRef};
use std::collections::VecDeque;
use std::sync::Arc;

fn speak(id: u64) -> SpeechCmd {
    SpeechCmd::Speak {
        id: UttId(id),
        text: Verbalized {
            text: Arc::from("x"),
            lang: None,
            pitch_delta: 0,
            cue: None,
        },
        voice: VoiceRef::Default,
        marks: false,
    }
}

#[test]
fn probe_cue_into_full_queue_of_speaks() {
    let mut q: VecDeque<SpeechCmd> = VecDeque::new();
    for i in 1..=4 {
        admit(&mut q, speak(i), 4, |c| c, |c| c).unwrap();
    }
    let r = admit(&mut q, SpeechCmd::Cue(CueId::Boundary), 4, |c| c, |c| c);
    eprintln!("PROBE result={r:?} queue_len={} queue={q:?}", q.len());
    assert_eq!(r, Err(gorca_output_api::SubmitError::Full));
    assert_eq!(q.len(), 4, "the queued speaks stay");
    assert!(q.iter().all(|c| matches!(c, SpeechCmd::Speak { .. })));
}

#[test]
fn a_stop_all_cancels_a_waiting_cue() {
    let mut q: VecDeque<SpeechCmd> = VecDeque::new();
    admit(&mut q, speak(1), 4, |c| c, |c| c).unwrap();
    admit(&mut q, SpeechCmd::Cue(CueId::Boundary), 4, |c| c, |c| c).unwrap();
    admit(&mut q, SpeechCmd::StopAll, 4, |c| c, |c| c).unwrap();
    assert_eq!(q, [speak(1), SpeechCmd::StopAll]);
}
