// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-webbridge`: native-messaging host relay (ADR-0040 §2.3, W-2a).
//!
//! The browser launches this executable for the first-party `gorca-web` extension through its
//! native-messaging manifest. It relays length-prefixed JSON frames between browser stdin/stdout
//! and the gorca daemon's private same-user Unix socket
//! (`$XDG_RUNTIME_DIR/gorca/webbridge.sock`, or `GORCA_WEBBRIDGE_SOCKET`). No network, no D-Bus,
//! no logging of frame content; exits when either side closes.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use gorca_webbridge::protocol::{
    MAX_FRAME, MAX_NATIVE_OUT_FRAME, read_frame_sync, write_frame_sync,
};

fn socket_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("GORCA_WEBBRIDGE_SOCKET")
        && !p.is_empty()
    {
        return Some(PathBuf::from(p));
    }
    let xdg = std::env::var_os("XDG_RUNTIME_DIR")?;
    if xdg.is_empty() {
        return None;
    }
    Some(PathBuf::from(xdg).join("gorca").join("webbridge.sock"))
}

fn main() -> std::process::ExitCode {
    let Some(path) = socket_path() else {
        return std::process::ExitCode::from(1);
    };
    let Ok(sock) = gorca_identity::connect_unix_timeout(&path, Duration::from_millis(500)) else {
        return std::process::ExitCode::from(1);
    };
    let Ok(mut sock_r) = sock.try_clone() else {
        return std::process::ExitCode::from(1);
    };
    let mut sock_w = sock;
    let done = Arc::new((Mutex::new(false), Condvar::new()));

    let d_in = Arc::clone(&done);
    let inbound = std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        while let Ok(Some(msg)) = read_frame_sync(&mut stdin, MAX_FRAME) {
            if write_frame_sync(&mut sock_w, &msg, MAX_FRAME).is_err() {
                break;
            }
        }
        let _ = sock_w.shutdown(std::net::Shutdown::Both);
        finish(&d_in);
    });

    let d_out = Arc::clone(&done);
    let outbound = std::thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        while let Ok(Some(msg)) = read_frame_sync(&mut sock_r, MAX_FRAME) {
            if write_frame_sync(&mut stdout, &msg, MAX_NATIVE_OUT_FRAME).is_err() {
                break;
            }
        }
        let _ = sock_r.shutdown(std::net::Shutdown::Both);
        finish(&d_out);
    });

    let (lock, cv) = &*done;
    let mut finished = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !*finished {
        finished = cv
            .wait(finished)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    drop(finished);
    // The browser/daemon closed one direction: return and let process teardown close the other
    // thread's blocked descriptor (no thread can be interrupted from outside).
    let _ = (inbound, outbound);
    std::process::ExitCode::SUCCESS
}

fn finish(done: &(Mutex<bool>, Condvar)) {
    if let Ok(mut g) = done.0.lock() {
        *g = true;
    }
    done.1.notify_all();
}
