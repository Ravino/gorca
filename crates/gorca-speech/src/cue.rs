// SPDX-License-Identifier: GPL-3.0-or-later
//! The cue sink: audio cues through the speech server (ADR-0033).
//!
//! gorca never plays audio. A cue is a [`gorca_output_api::SpeechCmd::Cue`] that the speech lane
//! hands to the active speech client, so it travels the same way speech does: the same writer
//! queue, the same failover, the same epoch staleness rule. What the user hears is decided by
//! the server (see [`gorca_output_api::CueSupport`]).

use gorca_output_api::{CueCaps, CueError, CueId, CueSink};

use crate::lane::SpeechHandle;

/// Sends cues to the speech lane. Cheap to clone.
#[derive(Clone, Debug)]
pub struct SpeechCueSink {
    handle: SpeechHandle,
}

impl SpeechCueSink {
    pub fn new(handle: SpeechHandle) -> Self {
        Self { handle }
    }
}

impl CueSink for SpeechCueSink {
    /// What the active backend gives right now: it changes with a failover switch.
    fn caps(&self) -> CueCaps {
        self.handle.cue_support().caps()
    }

    /// Never blocks and never fails: the lane drops a cue the server cannot play, a stale one
    /// and a repeated one, and counts each (`SpeechStats::cues_*`).
    fn play(&self, cue: CueId) -> Result<(), CueError> {
        self.handle.cue(cue);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeCtl, eventually, fake_client_with_cues};
    use crate::lane::{LaneConfig, SpeechControl, SpeechHandle, SpeechLane};
    use gorca_output_api::{ClientHealth, CueSupport};
    use gorca_rt::{CancellationToken, EpochCell, TaskSet};
    use std::sync::Arc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(2);

    fn start(
        support: CueSupport,
        gap_ms: u64,
    ) -> (
        SpeechCueSink,
        SpeechHandle,
        FakeCtl,
        Arc<EpochCell>,
        TaskSet,
    ) {
        let (client, ctl) = fake_client_with_cues(ClientHealth::Ready, support);
        let epoch = Arc::new(EpochCell::new());
        let mut tasks = TaskSet::new(CancellationToken::new());
        let cfg = LaneConfig {
            down_poll: Duration::from_millis(5),
            idle_poll: Duration::from_millis(5),
            cue_min_gap: Duration::from_millis(gap_ms),
            ..LaneConfig::default()
        };
        let h = SpeechLane::spawn(&mut tasks, Arc::clone(&epoch), Box::new(client), cfg);
        (SpeechCueSink::new(h.clone()), h, ctl, epoch, tasks)
    }

    #[tokio::test]
    async fn a_supported_cue_reaches_the_server_and_the_caps_say_how() {
        for (support, overlaps) in [(CueSupport::InStream, false), (CueSupport::Overlap, true)] {
            let (sink, h, ctl, _e, _t) = start(support, 0);
            assert!(
                eventually(WAIT, || sink.caps().audible).await,
                "{support:?}"
            );
            assert_eq!(sink.caps().overlaps_speech, overlaps);
            assert_eq!(sink.play(CueId::Boundary), Ok(()));
            assert!(eventually(WAIT, || ctl.cues() == [CueId::Boundary]).await);
            assert_eq!(h.stats().cues_sent, 1);
        }
    }

    #[tokio::test]
    async fn a_server_without_cues_gets_none_and_the_sink_is_silent() {
        let (sink, h, ctl, _e, _t) = start(CueSupport::None, 0);
        assert_eq!(sink.play(CueId::Busy), Ok(()));
        assert!(eventually(WAIT, || h.stats().cues_unplayable == 1).await);
        assert!(!sink.caps().audible);
        assert!(ctl.cues().is_empty(), "{:?}", ctl.cmds());
    }

    #[tokio::test]
    async fn a_down_server_plays_nothing_and_the_caps_follow_it() {
        let (sink, h, ctl, _e, _t) = start(CueSupport::Overlap, 0);
        assert!(eventually(WAIT, || sink.caps().audible).await);
        ctl.set_health(ClientHealth::Down);
        assert!(eventually(WAIT, || !sink.caps().audible).await);
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || h.stats().cues_unplayable == 1).await);
        assert!(ctl.cues().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_cue_overtaken_by_a_newer_epoch_is_dropped_like_stale_speech() {
        let (sink, h, ctl, epoch, _t) = start(CueSupport::Overlap, 0);
        // The lane has not run yet (single thread): the cue waits, then the user presses a key.
        sink.play(CueId::Busy).unwrap();
        epoch.advance();
        h.notify_epoch();
        assert!(eventually(WAIT, || h.stats().cues_stale == 1).await);
        assert!(ctl.cues().is_empty());
        // A cue asked for in the new epoch is fine.
        sink.play(CueId::Busy).unwrap();
        assert!(eventually(WAIT, || ctl.cues() == [CueId::Busy]).await);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_same_cue_asked_twice_while_waiting_is_one_cue_with_the_newer_epoch() {
        let (sink, h, ctl, epoch, _t) = start(CueSupport::Overlap, 0);
        sink.play(CueId::Boundary).unwrap();
        epoch.advance();
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || h.stats().cues_sent == 1).await);
        assert_eq!(ctl.cues(), [CueId::Boundary]);
        assert_eq!(h.stats().cues_stale, 0);
    }

    #[tokio::test]
    async fn a_repeated_cue_inside_the_gap_is_limited() {
        let (sink, h, ctl, _e, _t) = start(CueSupport::Overlap, 10_000);
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || h.stats().cues_sent == 1).await);
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || h.stats().cues_dropped == 1).await);
        // Another cue is not held back by it.
        sink.play(CueId::Busy).unwrap();
        assert!(eventually(WAIT, || h.stats().cues_sent == 2).await);
        assert_eq!(ctl.cues(), [CueId::Boundary, CueId::Busy]);
    }

    #[tokio::test]
    async fn muted_speech_plays_no_cue() {
        let (sink, h, ctl, _e, _t) = start(CueSupport::Overlap, 0);
        h.control(SpeechControl::Mute(true));
        sink.play(CueId::Boundary).unwrap();
        assert_eq!(h.stats().cues_unplayable, 1);
        h.control(SpeechControl::Mute(false));
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || ctl.cues() == [CueId::Boundary]).await);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_cue_waiting_when_speech_is_muted_does_not_play() {
        let (sink, h, ctl, _e, _t) = start(CueSupport::Overlap, 0);
        // The lane has not run yet: the cue is still in the lane's cue queue.
        sink.play(CueId::Boundary).unwrap();
        h.control(SpeechControl::Mute(true));
        assert!(eventually(WAIT, || h.stats().cues_unplayable == 1).await);
        assert!(ctl.cues().is_empty(), "{:?}", ctl.cmds());
        h.control(SpeechControl::Mute(false));
        sink.play(CueId::Boundary).unwrap();
        assert!(eventually(WAIT, || ctl.cues() == [CueId::Boundary]).await);
    }
}
