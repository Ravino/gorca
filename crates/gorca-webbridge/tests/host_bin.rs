// SPDX-License-Identifier: GPL-3.0-or-later
//! The native-messaging host binary relays length-prefixed frames between stdin/stdout and the
//! daemon socket, exits when stdin closes, and fails closed without a socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// The child-process poll below sleeps the test thread while the host exits.
#![allow(clippy::disallowed_methods)]

use std::io::Write;
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gorca_webbridge::protocol::{
    MAX_FRAME, MAX_NATIVE_OUT_FRAME, encode_frame, read_frame_sync, write_frame_sync,
};
use serde_json::{Value, json};

fn read_stdout(rx: &mpsc::Receiver<Option<Value>>) -> Option<Value> {
    rx.recv_timeout(Duration::from_secs(2))
        .expect("host relays a frame to stdout")
}

#[test]
fn host_relays_hello_and_hello_ack_then_exits_when_the_browser_closes_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("webbridge.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_gorca-webbridge"))
        .env("GORCA_WEBBRIDGE_SOCKET", &sock)
        .env_remove("XDG_RUNTIME_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut server, _) = listener.accept().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let hello = json!({
        "v": 1, "type": "hello", "proto": 1, "extension_id": "gorca-web@gorca.local",
        "browser": "firefox", "version": "0.2.0", "private": false,
        "origins": ["https://example.com/*"]
    });
    let bytes = encode_frame(&hello).unwrap();
    // Write the first frame a byte at a time: the relay must not need framing alignment.
    for b in bytes.chunks(3) {
        stdin.write_all(b).unwrap();
        stdin.flush().unwrap();
    }
    let got = read_frame_sync(&mut server, MAX_FRAME).unwrap().unwrap();
    assert_eq!(got, hello);
    let ack = json!({"v": 1, "type": "hello_ack", "proto": 1, "ok": true, "name_salt": "s", "enabled": true});
    write_frame_sync(&mut server, &ack, MAX_NATIVE_OUT_FRAME).unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut out = stdout;
        let v = read_frame_sync(&mut out, MAX_NATIVE_OUT_FRAME).unwrap();
        let _ = tx.send(v);
    });
    let relayed = read_stdout(&rx).unwrap();
    assert_eq!(relayed, ack);
    reader.join().unwrap();
    // Closing stdin ends the relay cleanly.
    drop(stdin);
    let end = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < end, "host did not exit after stdin closed");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "{status:?}");
}

#[test]
fn host_exits_with_failure_when_the_daemon_socket_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no.sock");
    let out = Command::new(env!("CARGO_BIN_EXE_gorca-webbridge"))
        .env("GORCA_WEBBRIDGE_SOCKET", &missing)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let no_env = Command::new(env!("CARGO_BIN_EXE_gorca-webbridge"))
        .env_remove("GORCA_WEBBRIDGE_SOCKET")
        .env_remove("XDG_RUNTIME_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(!no_env.status.success());
}
