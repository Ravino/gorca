// SPDX-License-Identifier: GPL-3.0-or-later
//! Real speech-dispatcher check for the cue path (ADR-0033 S-1..S-3).
//!
//! Spawns a private `speech-dispatcher` with its own socket, configuration and log directory,
//! and plays through `sd_espeak-ng` with the ALSA `null` device so nothing reaches an audio
//! device. Run only inside `tools/private-session.sh` (it is ignored by default):
//!
//! ```sh
//! tools/private-session.sh --no-display -- \
//!   cargo test -p gorca-speech-ssip --test private_sd -- --ignored --nocapture
//! ```

#![allow(clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gorca_model::UttId;
use gorca_output_api::{
    ClientHealth, CueId, CueSupport, SpeechClient, SpeechCmd, SpeechEvent, Verbalized, VoiceRef,
    VoiceSetup,
};
use gorca_rt::Deadline;
use gorca_speech_ssip::{SSIP_ICON_DIR, SsipClient, SsipOptions, icons_installed, ssip_icon};

struct Sd {
    child: Child,
    dir: PathBuf,
    log: PathBuf,
    sock: PathBuf,
}

impl Drop for Sd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Sd {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("sd-cue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = dir.join("cfg");
        let modules = cfg.join("modules");
        let log = dir.join("log");
        std::fs::create_dir_all(&modules).expect("module config dir");
        std::fs::create_dir_all(&log).expect("log dir");
        let sock = dir.join("sd.sock");
        let main = format!(
            "LogLevel 4\n\
             LogDir \"{}\"\n\
             AudioOutputMethod \"alsa\"\n\
             AudioALSADevice \"null\"\n\
             AddModule \"espeak-ng\" \"sd_espeak-ng\" \"espeak-ng.conf\"\n\
             AddModule \"dummy\" \"sd_dummy\" \"dummy.conf\"\n\
             DefaultModule espeak-ng\n\
             DisableAutoSpawn\n",
            log.display()
        );
        std::fs::write(cfg.join("speechd.conf"), main).expect("speechd.conf");
        std::fs::write(
            modules.join("espeak-ng.conf"),
            "Debug 1\n\
             EspeakSoundIconFolder \"/usr/share/sounds/sound-icons/\"\n\
             EspeakSoundIconVolume 0\n\
             EspeakMinRate 80\n\
             EspeakNormalRate 170\n\
             EspeakMaxRate 449\n\
             EspeakAudioChunkSize 300\n\
             EspeakAudioQueueMaxSize 441000\n\
             EspeakIndexing 1\n\
             EspeakMbrola 0\n",
        )
        .expect("espeak-ng.conf");
        std::fs::write(modules.join("dummy.conf"), "Debug 1\n").expect("dummy.conf");
        let child = Command::new("/usr/bin/speech-dispatcher")
            .args([
                "-s",
                "-t",
                "0",
                "-S",
                &sock.to_string_lossy(),
                "-C",
                &cfg.to_string_lossy(),
                "-L",
                &log.to_string_lossy(),
                "-l",
                "4",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start speech-dispatcher");
        let sd = Self {
            child,
            dir,
            log,
            sock,
        };
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if sd.sock.exists() {
                return sd;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("speech-dispatcher did not create {}", sd.sock.display());
    }
}

fn deadline(ms: u64) -> Deadline {
    Deadline(Instant::now() + Duration::from_millis(ms))
}

async fn read_log(path: &Path, needle: &str, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.contains(needle)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
#[ignore = "spawns a private speech-dispatcher; run inside tools/private-session.sh"]
async fn a_real_speech_dispatcher_completes_mixed_language_parts_and_restores_the_base() {
    assert_eq!(
        std::env::var("GORCA_PRIVATE_SESSION").as_deref(),
        Ok("1"),
        "run inside tools/private-session.sh"
    );
    let sd = Sd::start().await;
    let mut client = SsipClient::connect(&SsipOptions::with_path(&sd.sock), deadline(3000))
        .await
        .expect("connect to the private speech-dispatcher");
    client
        .submit(SpeechCmd::Configure(VoiceSetup {
            language: std::sync::Arc::from("ru"),
            output_module: std::sync::Arc::from("espeak-ng"),
            voice: std::sync::Arc::from(""),
            ..VoiceSetup::default()
        }))
        .expect("configure");
    let parts = [
        (1u64, "Gorca ", None, VoiceRef::Default),
        (
            2,
            "hello ",
            Some("en"),
            VoiceRef::Named(std::sync::Arc::from("en-us")),
        ),
        (3, "мир", None, VoiceRef::Default),
    ];
    for (id, text, lang, voice) in parts {
        client
            .submit(SpeechCmd::Speak {
                id: UttId(id),
                text: Verbalized {
                    text: std::sync::Arc::from(text),
                    lang: lang.map(std::sync::Arc::from),
                    pitch_delta: 0,
                    cue: None,
                },
                voice,
                marks: false,
            })
            .expect("speak");
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tokio::time::timeout_at(end, client.events().recv()).await {
                Ok(Some(SpeechEvent::Ended(got))) if got == UttId(id) => break,
                Ok(Some(SpeechEvent::Stopped(got) | SpeechEvent::Error(got, _)))
                    if got == UttId(id) =>
                {
                    panic!("part {id} did not complete");
                }
                Ok(Some(_)) => {}
                Ok(None) => panic!("speech-dispatcher event stream closed"),
                Err(tokio::time::error::Elapsed { .. }) => {
                    panic!("part {id} did not end within 5 s")
                }
            }
        }
    }
    let espeak_log = sd.log.join("espeak-ng.log");
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        let text = std::fs::read_to_string(&espeak_log).unwrap_or_default();
        if text.contains("Gorca") && text.contains("hello") && text.contains("мир") {
            drop(client);
            drop(sd);
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = std::fs::read_to_string(&espeak_log).unwrap_or_default();
    panic!("the espeak-ng log does not contain all parts: {text}");
}

#[tokio::test]
#[ignore = "spawns a private speech-dispatcher; run inside tools/private-session.sh"]
async fn a_real_speech_dispatcher_plays_only_checked_short_icons_on_allowed_modules() {
    assert_eq!(
        std::env::var("GORCA_PRIVATE_SESSION").as_deref(),
        Ok("1"),
        "run inside tools/private-session.sh"
    );
    assert!(
        icons_installed(Path::new(SSIP_ICON_DIR)),
        "the stock sound-icons must be installed for this test"
    );
    let sd = Sd::start().await;
    let mut opts = SsipOptions::with_path(&sd.sock);
    opts.cue_icons = true;
    let client = SsipClient::connect(&opts, deadline(3000))
        .await
        .expect("connect to the private speech-dispatcher");
    assert_eq!(client.health(), ClientHealth::Ready);
    assert_eq!(client.cue_support(), CueSupport::InStream);

    let espeak_log = sd.log.join("espeak-ng.log");
    for cue in CueId::kinds() {
        // Capital requires an overlapping backend and is refused on InStream.
        let Some(icon) = ssip_icon(cue) else {
            assert!(
                client.submit(SpeechCmd::Cue(cue)).is_err(),
                "overlap-only cue {cue:?} must be refused on InStream"
            );
            continue;
        };
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            match client.submit(SpeechCmd::Cue(cue)) {
                Ok(()) => break,
                Err(_) if Instant::now() < end => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("cue {cue:?} not accepted on espeak-ng: {e:?}"),
            }
        }
        assert!(
            read_log(
                &espeak_log,
                &format!("Requested data: |{icon}|"),
                Duration::from_secs(3)
            )
            .await,
            "the module did not load the short stock icon {icon} for {cue:?}"
        );
    }

    // A module that speaks icon names as text is not on the allowlist: after Configure the
    // server answers `dummy` and the client refuses cues instead of sending them.
    client
        .submit(SpeechCmd::Configure(VoiceSetup {
            language: std::sync::Arc::from(""),
            output_module: std::sync::Arc::from("dummy"),
            voice: std::sync::Arc::from(""),
            ..VoiceSetup::default()
        }))
        .expect("configure");
    let end = Instant::now() + Duration::from_secs(3);
    while client.cue_support() != CueSupport::None && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(client.cue_support(), CueSupport::None);
    assert_eq!(
        client.submit(SpeechCmd::Cue(CueId::Boundary)),
        Err(gorca_output_api::SubmitError::Full)
    );

    // Back to espeak-ng: Configure re-reads the module and cues are enabled again.
    client
        .submit(SpeechCmd::Configure(VoiceSetup {
            language: std::sync::Arc::from(""),
            output_module: std::sync::Arc::from("espeak-ng"),
            voice: std::sync::Arc::from(""),
            ..VoiceSetup::default()
        }))
        .expect("configure back");
    let end = Instant::now() + Duration::from_secs(3);
    while client.cue_support() != CueSupport::InStream && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(client.cue_support(), CueSupport::InStream);

    // Plain speech still works next to cues.
    client
        .submit(SpeechCmd::Speak {
            id: UttId(1),
            text: Verbalized {
                text: std::sync::Arc::from("hello"),
                lang: None,
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Default,
            marks: false,
        })
        .expect("speak");
    assert!(
        read_log(&espeak_log, "<speak>hello</speak>", Duration::from_secs(3)).await,
        "the speech-dispatcher did not receive the utterance"
    );
    drop(client);
    drop(sd);
}
