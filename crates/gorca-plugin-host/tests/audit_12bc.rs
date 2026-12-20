// SPDX-License-Identifier: GPL-3.0-or-later
//! Reviewer probes for ADR-0031 slices 12b/12c. Each test states the behaviour the ADR requires
//! and fails on the reviewed head (`-- --include-ignored`).
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gorca_plugin_host::text::{Field, attribution_conflict};
use gorca_plugin_host::watch::{Change, WatchSpec, Watcher};

fn wait_for(rx: &mpsc::Receiver<Change>, want: &Change, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(c) if c == *want => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

/// ADR-0031 §2.3.2 / fail closed on missed events: the configuration directory is moved away
/// (a backup, a dotfile manager) and recreated, then `gorca plugin untrust` writes a new trust
/// file. The watch followed the old inode (MOVE_SELF is ignored for the config target), so the
/// daemon never re-reads the trust file and an untrusted plugin keeps running until restart.
#[test]
fn a_recreated_config_dir_still_reports_trust_changes() {
    let tmp = tempfile::tempdir().expect("tmp");
    let cfg = tmp.path().join("config/gorca");
    let user = tmp.path().join("data/gorca/plugins");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    std::fs::create_dir_all(&user).expect("mkdir");
    std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n").expect("w");
    let (tx, rx) = mpsc::channel::<Change>();
    let tx = Mutex::new(tx);
    let w = Watcher::start(
        WatchSpec {
            config_dir: cfg.clone(),
            trust_file: "plugin-trust.toml".into(),
            user_dir: user.clone(),
        },
        move |c| {
            let _ = tx.lock().expect("lock").send(c.clone());
        },
        || {},
    )
    .expect("watcher");
    // Move the directory away, recreate it, write a new trust file.
    std::fs::rename(&cfg, tmp.path().join("config/gorca.bak")).expect("mv");
    std::thread::park_timeout(Duration::from_millis(400));
    std::fs::create_dir_all(&cfg).expect("mkdir");
    std::fs::write(cfg.join("plugin-trust.toml"), "version = 1\n# untrusted\n").expect("w");
    assert!(
        wait_for(&rx, &Change::Trust, 3),
        "the new trust file was never reported: the daemon keeps the old trust state"
    );
    drop(w);
}

/// MV-6 intent ("a third party cannot be attributed as the system"): whole-key equality with a
/// short English list lets compound system phrases and `1`-for-`i` spellings through. These are
/// spoken as the attribution of plugin output ("System Alert: ...").
#[test]
fn system_like_names_are_refused() {
    for n in [
        "System Alert",
        "Security Warning",
        "Password Manager",
        "GNOME Settings",
        "Warn1ng",
        "Not1fication",
        "Orca",
        "Oshibka",
        "Parol",
    ] {
        assert!(
            attribution_conflict(Field::Name, n).is_some(),
            "name `{n}` is accepted"
        );
    }
}
