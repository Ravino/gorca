// SPDX-License-Identifier: GPL-3.0-or-later
//! Helper protocol v1 integration tests (ADR-0009 section 8.7).
//!
//! Each test spawns its own `gorca-braille-helper` child (reaped by a waiter thread) and talks
//! framed protocol v1 over stdin/stdout. `BRLAPI_HOST` points at a closed local port so an
//! enabled helper never touches a system brltty daemon.

// The harness helpers below are only called from `#[test]` functions, but clippy's
// allow-*-in-tests exemptions only recognize `#[test]` functions themselves.
#![allow(clippy::expect_used, clippy::panic, clippy::manual_assert)]

use std::io::Write;
use std::net::TcpListener;
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use gorca_braille::config::BrailleConfig;
use gorca_braille::present::{BraillePresentation, LangTag, PresentId, PresentKind, Region};
use gorca_braille::proto::{
    ClientMsg, HelperMsg, HelperNotice, MAX_FRAME_LEN, PROTO_VERSION, decode_helper_payload,
    encode_client, read_frame,
};
use gorca_braille::state::{LinkWire, UnavailableReason};
use gorca_braille::tables::TableOverride;
use gorca_model::Epoch;

const RECV_TIMEOUT: Duration = Duration::from_secs(5);

enum RxEvent {
    Msg(HelperMsg),
    CodecError(String),
    Eof,
}

enum ExitEvent {
    Status(ExitStatus),
    Error(String),
}

struct HelperProc {
    stdin: Option<ChildStdin>,
    rx: Receiver<RxEvent>,
    exit_rx: Receiver<ExitEvent>,
}

impl HelperProc {
    fn spawn() -> HelperProc {
        HelperProc::spawn_with_host("127.0.0.1:1")
    }

    fn spawn_with_host(host: &str) -> HelperProc {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gorca-braille-helper"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("BRLAPI_HOST", host)
            .env("BRLAPI_AUTH", "none")
            .spawn()
            .expect("spawn gorca-braille-helper");
        let stdin = child.stdin.take().expect("helper stdin");
        let mut stdout = child.stdout.take().expect("helper stdout");

        let (tx, rx) = channel();
        thread::spawn(move || {
            loop {
                match read_frame(&mut stdout) {
                    Ok(None) => {
                        let _ = tx.send(RxEvent::Eof);
                        break;
                    }
                    Ok(Some(frame)) => match decode_helper_payload(frame.tag, &frame.payload) {
                        Ok(msg) => {
                            if tx.send(RxEvent::Msg(msg)).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(RxEvent::CodecError(format!(
                                "helper frame 0x{:02x}: {err}",
                                frame.tag
                            )));
                            break;
                        }
                    },
                    Err(err) => {
                        let _ = tx.send(RxEvent::CodecError(format!(
                            "helper stdout framing error: {err}"
                        )));
                        break;
                    }
                }
            }
        });

        let (exit_tx, exit_rx) = channel();
        thread::spawn(move || {
            let event = match child.wait() {
                Ok(status) => ExitEvent::Status(status),
                Err(err) => ExitEvent::Error(format!("wait failed: {err}")),
            };
            let _ = exit_tx.send(event);
        });

        HelperProc {
            stdin: Some(stdin),
            rx,
            exit_rx,
        }
    }

    fn send_client(&mut self, msg: &ClientMsg) {
        let bytes = encode_client(msg).expect("encode client message");
        self.send_raw(&bytes);
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin still open");
        stdin.write_all(bytes).expect("write to helper");
        stdin.flush().expect("flush helper stdin");
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn recv_event(&mut self, timeout: Duration) -> Option<RxEvent> {
        match self.rx.recv_timeout(timeout) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                panic!("helper stdout reader disconnected unexpectedly")
            }
        }
    }

    /// Collect helper messages until `pred` matches one; panic on timeout, helper codec error,
    /// or premature EOF.
    fn wait_for(
        &mut self,
        timeout: Duration,
        mut pred: impl FnMut(&HelperMsg) -> bool,
    ) -> Vec<HelperMsg> {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let now = Instant::now();
            if now >= deadline {
                panic!("timed out waiting for helper message; saw: {seen:?}");
            }
            match self.recv_event(deadline - now) {
                Some(RxEvent::Msg(msg)) => {
                    let matched = pred(&msg);
                    seen.push(msg);
                    if matched {
                        return seen;
                    }
                }
                Some(RxEvent::CodecError(err)) => {
                    panic!("invalid helper output after {seen:?}: {err}")
                }
                Some(RxEvent::Eof) => panic!("helper exited early; saw: {seen:?}"),
                None => panic!("timed out waiting for helper message; saw: {seen:?}"),
            }
        }
    }

    fn expect_hello(&mut self, timeout: Duration) -> HelperMsg {
        let seen = self.wait_for(timeout, |msg| matches!(msg, HelperMsg::Hello { .. }));
        seen.into_iter()
            .find(|msg| matches!(msg, HelperMsg::Hello { .. }))
            .expect("hello present")
    }

    fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        match self.exit_rx.recv_timeout(timeout) {
            Ok(ExitEvent::Status(status)) => status,
            Ok(ExitEvent::Error(err)) => panic!("{err}"),
            Err(RecvTimeoutError::Timeout) => panic!("helper did not exit within {timeout:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("helper exit watcher disconnected"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LibAvailability {
    brlapi: bool,
    louis: bool,
}

fn handshake(proc: &mut HelperProc) -> LibAvailability {
    let hello = proc.expect_hello(RECV_TIMEOUT);
    match hello {
        HelperMsg::Hello {
            version,
            brlapi,
            louis,
        } => {
            assert_eq!(version, PROTO_VERSION, "helper protocol version");
            eprintln!("helper hello: brlapi={brlapi:?} louis={louis:?}");
            LibAvailability {
                brlapi: brlapi.is_some(),
                louis: louis.is_some(),
            }
        }
        other => panic!("expected Hello, got {other:?}"),
    }
}

/// Print a visible SKIP line even when libtest captures test output; tests that need the
/// optional braille runtime packages must skip rather than fail on hosts without them.
fn visible_skip(test: &str, why: &str) {
    use std::io::Write as _;
    let line = format!("SKIP: {test}: {why}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/stderr") {
        let _ = f.write_all(line.as_bytes());
    } else {
        eprintln!("{line}");
    }
}

/// Probe the helper's unavailable reason once a required library is absent from `Hello`.
/// Only `MissingLib` skips; a present but ABI-incompatible library is a real failure.
fn skip_if_missing_libs(
    proc: &mut HelperProc,
    libs: LibAvailability,
    need_brlapi: bool,
    need_louis: bool,
    test: &str,
) -> bool {
    let missing_brl = need_brlapi && !libs.brlapi;
    let missing_louis = need_louis && !libs.louis;
    if !missing_brl && !missing_louis {
        return false;
    }
    let missing = match (missing_brl, missing_louis) {
        (true, true) => "libbrlapi and liblouis",
        (true, false) => "libbrlapi",
        (false, true) => "liblouis",
        (false, false) => unreachable!(),
    };
    proc.send_client(&ClientMsg::Configure {
        config: BrailleConfig::default(),
    });
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| {
        matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Unavailable(_)
            }
        )
    });
    let reason = seen
        .iter()
        .find_map(|msg| match msg {
            HelperMsg::State {
                link: LinkWire::Unavailable(reason),
            } => Some(*reason),
            _ => None,
        })
        .expect("unavailable state reason");
    match reason {
        UnavailableReason::MissingLib => {
            visible_skip(test, &format!("{missing} not available on this host"));
            proc.close_stdin();
            let status = proc.wait_exit(RECV_TIMEOUT);
            assert!(
                status.success(),
                "helper exit status after skip: {status:?}"
            );
            true
        }
        UnavailableReason::AbiUnsupported => {
            panic!("{missing} present but ABI unsupported")
        }
        UnavailableReason::InvalidDisplay => {
            panic!("unexpected InvalidDisplay for missing {missing}")
        }
    }
}

fn assert_ping(proc: &mut HelperProc) {
    proc.send_client(&ClientMsg::Ping);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Pong));
    assert_eq!(seen.last(), Some(&HelperMsg::Pong));
}

#[test]
fn hello_ping_pong_and_clean_eof() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);
    assert_ping(&mut proc);
    // A second ping still works and no protocol noise appeared.
    assert_ping(&mut proc);
    proc.close_stdin();
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "helper exit status: {status:?}");
}

#[test]
fn hello_version_mismatch_reports_error_and_exits() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);
    proc.send_client(&ClientMsg::Hello {
        version: PROTO_VERSION.saturating_add(1),
    });
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    let error = seen
        .iter()
        .find_map(|msg| match msg {
            HelperMsg::Error { code, message } => Some((*code, message.clone())),
            _ => None,
        })
        .expect("error message");
    assert_eq!(error.0, 1, "version error code");
    assert!(
        error.1.contains("version"),
        "version error diagnostic: {}",
        error.1
    );
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::State { .. }));
    let state = seen
        .iter()
        .find_map(|msg| match msg {
            HelperMsg::State { link } => Some(link.clone()),
            _ => None,
        })
        .expect("state message");
    assert_eq!(
        state,
        LinkWire::Unavailable(UnavailableReason::AbiUnsupported)
    );
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Notice { .. }));
    assert!(seen.iter().any(|msg| matches!(
        msg,
        HelperMsg::Notice {
            notice: HelperNotice::Unavailable {
                reason: UnavailableReason::AbiUnsupported
            }
        }
    )));
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "version mismatch exit: {status:?}");
}

#[test]
fn malformed_frames_are_nonfatal() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);

    // Unknown tag with empty payload.
    proc.send_raw(&[0, 0, 0, 0, 0x7e]);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. })),
        "unknown tag error: {seen:?}"
    );
    assert_ping(&mut proc);

    // Known Ping tag with trailing payload byte.
    proc.send_raw(&[1, 0, 0, 0, 0x05, 0x00]);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. }))
    );
    assert_ping(&mut proc);

    // Truncated Show payload with invalid bytes.
    proc.send_raw(&[1, 0, 0, 0, 0x03, 0xff]);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. }))
    );
    assert_ping(&mut proc);

    // Wrong direction tag (helper tag 0x87 Pong sent as a client frame).
    proc.send_raw(&[0, 0, 0, 0, 0x87]);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. }))
    );
    assert_ping(&mut proc);

    proc.close_stdin();
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "helper exit status: {status:?}");
}

#[test]
fn overlong_frame_reports_error_and_exits() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);
    let len = u32::try_from(MAX_FRAME_LEN + 1).expect("limit fits u32");
    let mut raw = len.to_le_bytes().to_vec();
    raw.push(0x05);
    proc.send_raw(&raw);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. }))
    );
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert_eq!(status.code(), Some(1), "fatal framing exit: {status:?}");
}

#[test]
fn truncated_frame_reports_error_and_exits() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);
    // Payload length 10, Ping tag, only two payload bytes, then EOF.
    proc.send_raw(&[10, 0, 0, 0, 0x05, 0, 0]);
    proc.close_stdin();
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Error { .. }));
    assert!(
        seen.iter()
            .any(|msg| matches!(msg, HelperMsg::Error { code: 2, .. }))
    );
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert_eq!(status.code(), Some(1), "truncated frame exit: {status:?}");
}

#[test]
fn configure_disabled_then_enabled_connect_state_machine() {
    let mut proc = HelperProc::spawn();
    let libs = handshake(&mut proc);
    if skip_if_missing_libs(
        &mut proc,
        libs,
        true,
        true,
        "configure_disabled_then_enabled_connect_state_machine",
    ) {
        return;
    }

    let disabled = BrailleConfig {
        enabled: false,
        ..BrailleConfig::default()
    };
    proc.send_client(&ClientMsg::Configure { config: disabled });
    proc.send_client(&ClientMsg::Ping);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Pong));
    assert_eq!(
        seen,
        vec![HelperMsg::Pong],
        "disable while already disabled must not emit link messages"
    );

    let enabled = BrailleConfig::default();
    proc.send_client(&ClientMsg::Configure { config: enabled });
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| {
        matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Connecting
            }
        )
    });
    assert!(matches!(
        seen.last(),
        Some(HelperMsg::State {
            link: LinkWire::Connecting
        })
    ));

    // The closed port must drive Connecting -> Disconnected (backoff timer), never Ready.
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| {
        matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Disconnected { .. }
            }
        )
    });
    assert!(
        seen.iter().any(|msg| matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Disconnected { .. }
            }
        )),
        "expected Disconnected state"
    );

    let disabled_again = BrailleConfig {
        enabled: false,
        ..BrailleConfig::default()
    };
    proc.send_client(&ClientMsg::Configure {
        config: disabled_again,
    });
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| {
        matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Disabled
            }
        )
    });
    assert!(matches!(
        seen.last(),
        Some(HelperMsg::State {
            link: LinkWire::Disabled
        })
    ));

    proc.close_stdin();
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "helper exit status: {status:?}");
}

#[test]
fn invalid_table_override_falls_back_with_notice() {
    let mut proc = HelperProc::spawn();
    let libs = handshake(&mut proc);
    if skip_if_missing_libs(
        &mut proc,
        libs,
        false,
        true,
        "invalid_table_override_falls_back_with_notice",
    ) {
        return;
    }
    let lang = LangTag::default();
    let (table, issues) = TableOverride::parse("en=no-such-table.ctb", &lang);
    assert!(issues.is_empty(), "override syntax issues: {issues:?}");
    let config = BrailleConfig {
        table,
        ..BrailleConfig::default()
    };
    proc.send_client(&ClientMsg::Configure { config });
    let seen = proc.wait_for(Duration::from_secs(5), |msg| {
        matches!(
            msg,
            HelperMsg::Notice {
                notice: HelperNotice::TableFallback { .. }
            }
        )
    });
    let fallback = seen
        .iter()
        .find_map(|msg| match msg {
            HelperMsg::Notice {
                notice:
                    HelperNotice::TableFallback {
                        requested,
                        fallback,
                    },
            } => Some((requested.clone(), fallback.clone())),
            _ => None,
        })
        .expect("TableFallback notice");
    assert_eq!(fallback.0, "no-such-table.ctb");
    assert_eq!(fallback.1, "en-us-g1.ctb");
    // The helper remains responsive after validation fallback.
    assert_ping(&mut proc);
    proc.close_stdin();
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "helper exit status: {status:?}");
}

#[test]
fn show_without_display_is_accepted_and_pingable() {
    let mut proc = HelperProc::spawn();
    let _ = handshake(&mut proc);
    let config = BrailleConfig {
        enabled: false,
        ..BrailleConfig::default()
    };
    proc.send_client(&ClientMsg::Configure { config });
    let region = Region::new("Hello helper");
    let presentation = BraillePresentation::new(
        PresentId(7),
        Epoch(3),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [region],
    );
    proc.send_client(&ClientMsg::Show { presentation });
    proc.send_client(&ClientMsg::Ping);
    let seen = proc.wait_for(RECV_TIMEOUT, |msg| matches!(msg, HelperMsg::Pong));
    assert_eq!(
        seen,
        vec![HelperMsg::Pong],
        "no Shown/Notice/Error without a Ready display"
    );
    // A control command without a display is ignored safely.
    proc.send_client(&ClientMsg::Control {
        cmd: gorca_braille::keys::BrailleControl::Pan {
            dir: gorca_braille::keys::PanDir::Right,
            step: gorca_braille::keys::PanStep::Cell,
        },
    });
    proc.send_client(&ClientMsg::Control {
        cmd: gorca_braille::keys::BrailleControl::Refresh,
    });
    assert_ping(&mut proc);
    proc.close_stdin();
    let status = proc.wait_exit(RECV_TIMEOUT);
    assert!(status.success(), "helper exit status: {status:?}");
}

#[test]
fn stalled_brlapi_connect_does_not_mask_pings_and_watchdog_exits() {
    // A server that accepts the TCP connection and never speaks BrlAPI makes
    // brlapi__openConnection block before any fd is returned. Pings must not be answered by
    // the IPC thread, and the internal watchdog must terminate the helper after the hard
    // timeout so the client observes the stall.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled BrlAPI listener");
    let port = i32::from(listener.local_addr().expect("listener addr").port());
    // libbrlapi's host syntax is host:offset, where the TCP port is 4101 + offset.
    let host = format!("127.0.0.1:{}", port - 4101);
    let (conn_tx, conn_rx) = channel();
    let accept_thread = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept helper BrlAPI connection");
        let _ = conn_tx.send(stream);
    });

    let mut proc = HelperProc::spawn_with_host(&host);
    let libs = handshake(&mut proc);
    if skip_if_missing_libs(
        &mut proc,
        libs,
        true,
        true,
        "stalled_brlapi_connect_does_not_mask_pings_and_watchdog_exits",
    ) {
        return;
    }
    proc.send_client(&ClientMsg::Configure {
        config: BrailleConfig {
            enabled: true,
            ..BrailleConfig::default()
        },
    });
    proc.wait_for(RECV_TIMEOUT, |msg| {
        matches!(
            msg,
            HelperMsg::State {
                link: LinkWire::Connecting
            }
        )
    });
    let _stream = conn_rx
        .recv_timeout(RECV_TIMEOUT)
        .expect("helper did not connect to stalled server");
    let _ = accept_thread.join();

    proc.send_client(&ClientMsg::Ping);
    let deadline = Instant::now() + Duration::from_millis(600);
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match proc.recv_event(deadline - now) {
            Some(RxEvent::Msg(HelperMsg::Pong)) => {
                panic!("Pong was answered while the BrlAPI thread was blocked")
            }
            Some(RxEvent::Msg(_)) => {}
            Some(RxEvent::CodecError(err)) => panic!("invalid helper output: {err}"),
            Some(RxEvent::Eof) => panic!("helper exited before the watchdog hard timeout"),
            None => break,
        }
    }

    let status = proc.wait_exit(Duration::from_secs(4));
    assert_eq!(
        status.code(),
        Some(75),
        "watchdog hard-timeout exit status: {status:?}"
    );
}
