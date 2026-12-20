// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional speech-viewer observer (ADR-0011 §2.6). The lane offers each utterance after it is
//! verbalised and split, before it is handed to the client, plus stop-all and cue events. With
//! no viewer attached the lane pays one atomic load; records use `try_send` on a bounded channel
//! and never block speech. The gate drops secret and echo utterance ids before they are sent.

use std::sync::Arc;

use gorca_model::{Epoch, Prio, UttId};
use gorca_output_api::CueId;
use gorca_rt::mpsc;

/// One viewer event, before JSON formatting (the daemon owns the stream format).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TapEvent {
    Speak {
        id: UttId,
        epoch: Epoch,
        prio: Prio,
        lang: Option<Arc<str>>,
        text: Arc<str>,
    },
    StopAll,
    Cue {
        cue: CueId,
        audible: bool,
    },
}

/// Returns true when the utterance id must not be shown (secret or key/typing echo).
pub type TapGate = Arc<dyn Fn(UttId) -> bool + Send + Sync>;

/// The lane's producer side of the viewer stream.
#[derive(Clone)]
pub struct SpeechTap {
    pub tx: mpsc::Sender<TapEvent>,
    pub gate: TapGate,
}

impl std::fmt::Debug for SpeechTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechTap").finish_non_exhaustive()
    }
}
