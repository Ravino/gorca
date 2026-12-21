// SPDX-License-Identifier: GPL-3.0-or-later
//! Daemon wiring: `[sources] accesskit = true` binds the producer socket, a same-uid producer
//! announces an app into the core mirror, and shutdown closes the listener and unlinks the
//! socket. Uses private temp directories and no real bus, keyboard or desktop.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gorca_connector_accesskit::Hello;
use gorca_connector_accesskit::protocol::encode_hello_frame;
use gorca_daemon::{DaemonProbe, Options, SpeechMode, StateLayout, run_with_probe};
use gorca_model::ConnectorKind;
use gorca_rt::CancellationToken;
use tokio::io::AsyncWriteExt;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gorca-daemon-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_starts_accesskit_socket_announces_and_unlinks_on_shutdown() {
    let dir = temp_dir("accesskit");
    let socket = dir.join("run").join("accesskit.sock");
    let config = dir.join("gorca.toml");
    std::fs::write(
        &config,
        format!(
            "schema = 9\n[sources]\naccesskit = true\naccesskit_socket = \"{}\"\n",
            socket.display()
        ),
    )
    .unwrap();
    let opts = Options {
        speech: SpeechMode::Auto,
        no_keyboard: true,
        no_pointer: true,
        no_probe: true,
        state_dir: Some(dir.join("state")),
        home: Some(dir.clone()),
        config_path: Some(config),
        runtime_dir: Some(dir.join("run")),
        layout: StateLayout {
            state_dir: Some(dir.join("state")),
            config_dir: Some(dir.join("config")),
            cache_dir: Some(dir.join("cache")),
        },
        ..Options::isolated(
            &format!("unix:path={}", dir.join("no-a11y").display()),
            &format!("unix:path={}", dir.join("no-session").display()),
            &dir.join("no-voicego.sock"),
            &dir.join("no-ssip.sock"),
        )
    };
    let (probe_tx, probe_rx) = mpsc::channel::<DaemonProbe>();
    let shutdown = CancellationToken::new();
    let join = tokio::spawn(run_with_probe(opts, shutdown.clone(), move |probe| {
        let _ = probe_tx.send(probe);
    }));
    let probe = tokio::task::spawn_blocking(move || probe_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("on_ready handed over the probe");
    // The listener is wired after on_ready; wait for its socket.
    let start = Instant::now();
    while !socket.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "AccessKit socket was not created at {}",
            socket.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let hello = encode_hello_frame(&Hello::new(Some("AkDemo"), Some("gtk4"))).unwrap();
    stream.write_all(&hello).await.unwrap();
    stream.flush().await.unwrap();
    let start = Instant::now();
    loop {
        let ak: Vec<_> = probe
            .app_ids()
            .into_iter()
            .filter(|a| probe.connector_kind(*a) == Some(ConnectorKind::AccessKit))
            .collect();
        if !ak.is_empty() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "AccessKit app was not announced to the core"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel();
    let result = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("daemon stopped within the deadline")
        .unwrap();
    assert!(result.is_ok(), "daemon returned {result:?}");
    assert!(!socket.exists(), "the socket file is unlinked on shutdown");
    drop(stream);
    let _ = std::fs::remove_dir_all(&dir);
}
