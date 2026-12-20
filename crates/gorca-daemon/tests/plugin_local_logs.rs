// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0031 G-11 / LG-2: while third-party packages load, run, trap, change and get refused, no
//! log line carries a URL, a host, a node's text, a fact value, a `diag.log` line, a manifest
//! pattern or a permission reason. One test binary with one test: the subscriber is global.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod util;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gorca_daemon::plugins::{PluginOptions, PluginRuntime, parse_pins};
use tracing_subscriber::fmt::MakeWriter;
use util::*;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

#[test]
fn g11_no_marker_reaches_a_log() {
    let cap = Capture::default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(cap.clone())
        .try_init()
        .expect("one global subscriber in this binary");

    let host = "marker-host-7f3a.example.org";
    let x = xdg();
    // A trusted package whose host is a marker, its reason text carries a marker too.
    let id = "example.logs";
    let dir = install_fixture(&x, id, &format!("http://{host}/*"));
    let en = dir.join("i18n/en.msg");
    let mut t = std::fs::read_to_string(&en).unwrap();
    t.push_str("reason-marker = REASONMARKER77\n");
    put(&en, t.as_bytes());
    let m = dir.join("manifest.toml");
    let text = std::fs::read_to_string(&m).unwrap();
    put(&m, text.replace("reason-facts", "reason-marker").as_bytes());
    trust(&x, id);
    // An invalid package: a wildcard with a marker in the pattern (MV-1), another with a marker
    // in an unknown manifest key (MV-7).
    install_fixture(
        &x,
        "example.wild",
        "https://*.marker-wild-3c1.example.org/*",
    );
    let other = install_fixture(&x, "example.keys", &format!("http://{host}/*"));
    let m = other.join("manifest.toml");
    let text = std::fs::read_to_string(&m).unwrap();
    put(&m, format!("{text}\nmarker-key-9e2 = 1\n").as_bytes());

    let pins = parse_pins(&std::fs::read_to_string(root().join("plugins/pins.txt")).unwrap());
    let rt = PluginRuntime::load_with_pins(
        &PluginOptions {
            user_dir: Some(x.user_dir.clone()),
            trust_file: Some(x.trust_file.clone()),
            cache_dir: Some(x.cache_dir.clone()),
            ..PluginOptions::default()
        },
        &pins,
    );
    assert!(rt.start_watch());
    let url = format!("http://{host}/path?q=URLMARKER9d");
    let mut b = open_bridge(&rt, scope("firefox", &url, true)).expect("scope");
    let (rows, tree) = ticket_rows(&[
        "NODEMARKER31",
        "TRAP",
        "Other",
        "MSG:msgid-marker-5d1/https://marker-host-7f3a.example.org/x",
    ]);
    feed(&mut b, rows);
    // Derive (fact values, diag.log lines) and a forced trap, for long enough to strike.
    let _ = run_for(&mut b, &tree, Duration::from_millis(600));
    // A change under the running package and the stop that follows.
    append_marker(&dir.join("i18n/en.msg"));
    let _ = run_for(&mut b, &tree, Duration::from_millis(1200));
    drop(b);
    drop(rt);

    let log = String::from_utf8(cap.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("local plugin package"),
        "the capture works and the loader logged: {log:.2000}"
    );
    for marker in [
        "URLMARKER9d",
        "marker-host-7f3a",
        "marker-wild-3c1",
        "NODEMARKER31",
        "fixture-marker-log-line",
        "REASONMARKER77",
        "marker-key-9e2",
        "msgid-marker-5d1",
        "/path",
    ] {
        assert!(!log.contains(marker), "`{marker}` reached a log:\n{log}");
    }
    // The ids, states and codes are there.
    assert!(
        log.contains("example.wild") && log.contains("mv-1"),
        "{log}"
    );
    assert!(
        log.contains("example.keys") && log.contains("manifest"),
        "{log}"
    );
}

fn append_marker(p: &std::path::Path) {
    let mut t = std::fs::read(p).unwrap();
    t.extend_from_slice(b"# changed\n");
    std::fs::write(p, t).unwrap();
}
