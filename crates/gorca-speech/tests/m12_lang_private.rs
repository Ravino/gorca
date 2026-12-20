// SPDX-License-Identifier: GPL-3.0-or-later
//! M12 per-segment language switching through the whole speech stack (lane -> SSIP/voicego
//! client -> fake speech server), run inside `tools/private-session.sh`:
//!
//! ```sh
//! tests/speech/run_m12_lang.sh
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_model::{Epoch, Prio, Segment, SegmentKind, UttId, Utterance};
use gorca_output_api::{SpeechClient, VoiceSetup};
use gorca_rt::{CancellationToken, EpochCell, TaskSet};
use gorca_speech::{LaneConfig, SpeechControl, SpeechHandle, SpeechLane};
use gorca_speech_ssip::{SsipClient, SsipOptions};
use gorca_speech_voicego::{VoicegoClient, VoicegoOptions};
use gorca_testkit::MockSpeechServer;
use smallvec::smallvec;

const WAIT: Duration = Duration::from_secs(5);

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gm12-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn setup() -> VoiceSetup {
    VoiceSetup {
        language: Arc::from("ru"),
        output_module: Arc::from(""),
        voice: Arc::from("ru-voice"),
        voices: vec![gorca_output_api::LangVoice {
            language: Arc::from("en"),
            voice: Arc::from("en-us"),
        }],
        auto_switch: true,
    }
}

fn mixed_utt(id: u64, epoch: Epoch) -> Utterance {
    Utterance {
        id: UttId(id),
        segments: smallvec![Segment::new(Arc::from("Привет, world"), SegmentKind::Text)],
        lang: None,
        epoch,
        prio: Prio::Interrupt,
        may_refine: false,
        survives_focus_change: false,
        ttl_secs: 0,
        refines: None,
    }
}

struct Rig {
    handle: SpeechHandle,
    epoch: Arc<EpochCell>,
    _tasks: TaskSet,
}

fn lane_with(client: Box<dyn SpeechClient>) -> Rig {
    lane_with_setup(client, setup())
}

fn lane_with_setup(client: Box<dyn SpeechClient>, setup: VoiceSetup) -> Rig {
    let mut tasks = TaskSet::new(CancellationToken::new());
    let epoch = Arc::new(EpochCell::new());
    let cfg = LaneConfig {
        down_poll: Duration::from_millis(5),
        idle_poll: Duration::from_millis(5),
        ..LaneConfig::default()
    };
    let handle = SpeechLane::spawn(&mut tasks, Arc::clone(&epoch), client, cfg);
    handle.control(SpeechControl::SetVoice(setup));
    Rig {
        handle,
        epoch,
        _tasks: tasks,
    }
}

fn owner_utt(id: u64, epoch: Epoch) -> Utterance {
    Utterance {
        id: UttId(id),
        segments: smallvec![Segment::new(
            Arc::from("Gorca отказан по несовпадению digest — про Orca Super+Alt+S"),
            SegmentKind::Text
        )],
        lang: None,
        epoch,
        prio: Prio::Interrupt,
        may_refine: false,
        survives_focus_change: false,
        ttl_secs: 0,
        refines: None,
    }
}

async fn wait_two_parts(srv: &MockSpeechServer) {
    let end = Instant::now() + WAIT;
    loop {
        let spoken = srv.spoken();
        let verbs = srv.verbs();
        let restored = verbs
            .iter()
            .filter(|l| *l == "SET self LANGUAGE ru")
            .count()
            >= 2
            && verbs
                .iter()
                .filter(|l| *l == "SET self SYNTHESIS_VOICE ru-voice")
                .count()
                >= 2;
        if spoken.len() >= 2 && restored {
            return;
        }
        assert!(
            Instant::now() < end,
            "parts did not complete: spoken={spoken:?} verbs={verbs:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn check_wire(srv: &MockSpeechServer) {
    assert_eq!(srv.spoken(), ["Привет, ", "world"]);
    let v = srv.verbs();
    let pos = |needle: &str| {
        v.iter()
            .position(|x| x == needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in {v:?}"))
    };
    let speak1 = v
        .iter()
        .position(|x| x == "SPEAK" || x.starts_with("SPEAK "))
        .unwrap_or_else(|| panic!("no first SPEAK in {v:?}"));
    let speak2 = v
        .iter()
        .rposition(|x| x == "SPEAK" || x.starts_with("SPEAK "))
        .expect("two SPEAKs");
    assert!(speak1 < speak2, "{v:?}");
    // The Russian first part uses the configured setup (sent by Configure before it); the
    // English second part sets language and voice before its SPEAK and restores the base after.
    let lang_en = pos("SET self LANGUAGE en");
    let voice_en = pos("SET self SYNTHESIS_VOICE en-us");
    assert!(
        speak1 < lang_en && lang_en < voice_en && voice_en < speak2,
        "{v:?}"
    );
    let back_lang = v
        .iter()
        .rposition(|x| x == "SET self LANGUAGE ru")
        .expect("base language restored");
    let back_voice = v
        .iter()
        .rposition(|x| x == "SET self SYNTHESIS_VOICE ru-voice")
        .expect("base voice restored");
    assert!(
        speak2 < back_lang && back_lang < back_voice,
        "the base setup is restored after the second part: {v:?}"
    );
}

#[tokio::test]
#[ignore = "runs speech sockets inside tools/private-session.sh"]
async fn per_language_parts_go_through_voicego_and_ssip() {
    assert_eq!(
        std::env::var("GORCA_PRIVATE_SESSION").as_deref(),
        Ok("1"),
        "run inside tools/private-session.sh"
    );

    // voicego
    let d = tmp("voicego");
    let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
    srv.set_speak_time(Duration::from_millis(5));
    let client = VoicegoClient::connect(
        &VoicegoOptions::with_path(srv.socket_path()),
        gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let rig = lane_with(Box::new(client));
    let e = rig.epoch.advance();
    rig.handle.submit(mixed_utt(1, e));
    wait_two_parts(&srv).await;
    check_wire(&srv);
    drop(rig);
    drop(srv);
    let _ = std::fs::remove_dir_all(&d);

    // SSIP
    let d = tmp("ssip");
    let srv = MockSpeechServer::start_ssip(&d).await.unwrap();
    srv.set_speak_time(Duration::from_millis(5));
    let client = SsipClient::connect(
        &SsipOptions::with_path(srv.socket_path()),
        gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let rig = lane_with(Box::new(client));
    let e = rig.epoch.advance();
    rig.handle.submit(mixed_utt(1, e));
    wait_two_parts(&srv).await;
    check_wire(&srv);
    drop(rig);
    drop(srv);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
#[ignore = "runs speech sockets inside tools/private-session.sh"]
async fn owner_mixed_line_without_configured_voices_is_one_plain_speak() {
    assert_eq!(
        std::env::var("GORCA_PRIVATE_SESSION").as_deref(),
        Ok("1"),
        "run inside tools/private-session.sh"
    );
    let setup = VoiceSetup {
        language: Arc::from("ru"),
        output_module: Arc::from(""),
        voice: Arc::from("ru-voice"),
        voices: Vec::new(),
        auto_switch: true,
    };
    let text = "Gorca отказан по несовпадению digest — про Orca Super+Alt+S";

    // voicego
    let d = tmp("owner-voicego");
    let srv = MockSpeechServer::start_voicego(&d).await.unwrap();
    srv.set_speak_time(Duration::from_millis(5));
    let client = VoicegoClient::connect(
        &VoicegoOptions::with_path(srv.socket_path()),
        gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let rig = lane_with_setup(Box::new(client), setup.clone());
    let e = rig.epoch.advance();
    rig.handle.submit(owner_utt(1, e));
    assert!(
        srv.wait_spoken(1, Duration::from_secs(3)).await,
        "voicego did not receive the line"
    );
    assert_eq!(srv.spoken(), [text]);
    let verbs = srv.verbs();
    assert!(
        !verbs.iter().any(|v| v.contains("SET self LANGUAGE en")),
        "unconfigured language must not switch: {verbs:?}"
    );
    assert_eq!(
        verbs
            .iter()
            .filter(|v| *v == "SPEAK" || v.starts_with("SPEAK "))
            .count(),
        1,
        "one configured voice and one Speak: {verbs:?}"
    );
    drop(rig);
    drop(srv);
    let _ = std::fs::remove_dir_all(&d);

    // SSIP
    let d = tmp("owner-ssip");
    let srv = MockSpeechServer::start_ssip(&d).await.unwrap();
    srv.set_speak_time(Duration::from_millis(5));
    let client = SsipClient::connect(
        &SsipOptions::with_path(srv.socket_path()),
        gorca_rt::Deadline(Instant::now() + Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let rig = lane_with_setup(Box::new(client), setup);
    let e = rig.epoch.advance();
    rig.handle.submit(owner_utt(1, e));
    assert!(
        srv.wait_spoken(1, Duration::from_secs(3)).await,
        "SSIP did not receive the line"
    );
    assert_eq!(srv.spoken(), [text]);
    let verbs = srv.verbs();
    assert!(
        !verbs.iter().any(|v| v.contains("SET self LANGUAGE en")),
        "unconfigured language must not switch: {verbs:?}"
    );
    assert_eq!(
        verbs
            .iter()
            .filter(|v| *v == "SPEAK" || v.starts_with("SPEAK "))
            .count(),
        1,
        "one configured voice and one Speak: {verbs:?}"
    );
    drop(rig);
    drop(srv);
    let _ = std::fs::remove_dir_all(&d);
}
