// SPDX-License-Identifier: GPL-3.0-or-later
//! Gate G-20 (ADR-0031 §2.11.1 MV-9): a third-party `apps` entry naming a system identity or an
//! interpreter is refused at `check` and at `trust` (and again at activation in the daemon).
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::io::Cursor;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use gorca_plugin_host::admin::{Cmd, Env, run};

fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(path: &Path, bytes: &[u8], mode: u32) {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).unwrap();
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Copy the fixture package, turning it into an application plugin with `apps`.
fn app_package(user_dir: &Path, apps: &str) -> std::path::PathBuf {
    let src = root().join("tests/fixtures/plugins/fixture-site");
    let m = std::fs::read_to_string(src.join("manifest.toml")).unwrap();
    let m = m
        .replace("example.fixture-site", "example.app")
        .replace("world = \"site\"", "world = \"app-module\"")
        .replace(
            "urls = [\"http://127.0.0.1/*\"]",
            &format!("apps = [{apps}]"),
        );
    let dir = user_dir.join("example.app");
    write(&dir.join("manifest.toml"), m.as_bytes(), 0o644);
    write(
        &dir.join("plugin.wasm"),
        &std::fs::read(src.join("plugin.wasm")).unwrap(),
        0o644,
    );
    write(
        &dir.join("i18n/en.msg"),
        &std::fs::read(src.join("i18n/en.msg")).unwrap(),
        0o644,
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn system_scopes(first_party: &Path) {
    let src = root().join("plugins/system-scopes");
    let dir = first_party.join("gorca.system-scopes");
    write(
        &dir.join("manifest.toml"),
        &std::fs::read(src.join("manifest.toml")).unwrap(),
        0o644,
    );
    write(
        &dir.join("scopes.toml"),
        &std::fs::read(src.join("scopes.toml")).unwrap(),
        0o644,
    );
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn env(tmp: &Path) -> Env {
    Env {
        user_dir: tmp.join("data/gorca/plugins"),
        trust_file: tmp.join("config/gorca/plugin-trust.toml"),
        first_party_dir: tmp.join("first-party"),
        today: "2026-12-21".into(),
    }
}

fn run_cmd(cmd: &Cmd, env: &Env, input: &str) -> (bool, String) {
    let mut out = Vec::new();
    let ok = run(cmd, env, &mut Cursor::new(input.as_bytes()), &mut out);
    (ok, String::from_utf8_lossy(&out).into_owned())
}

/// S1 / MV-9 fail-closed: without the `gorca.system-scopes` package an application add-on is
/// refused at `check` and at `trust`, never passed on a green check.
#[test]
fn mv9_missing_system_scopes_refuse_an_app_package() {
    let tmp = tempfile::tempdir().unwrap();
    let e = env(tmp.path());
    let dir = app_package(&e.user_dir, "\"gedit\"");
    let (ok, text) = run_cmd(&Cmd::Check(dir.display().to_string()), &e, "");
    assert!(!ok, "check passed without system scopes: {text}");
    assert!(text.contains("MV-9"), "{text}");
    let digest = gorca_plugin_host::package::digest_dir(&dir)
        .unwrap()
        .to_hex();
    let (ok, text) = run_cmd(
        &Cmd::Trust {
            id: "example.app".into(),
            digest: Some(digest),
            yes: true,
            consent: vec![],
        },
        &e,
        "",
    );
    assert!(!ok, "trust passed without system scopes: {text}");
    assert!(text.contains("MV-9"), "{text}");
}

#[test]
fn g20_a_system_identity_or_interpreter_is_refused_at_check_and_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let e = env(tmp.path());
    system_scopes(&e.first_party_dir);
    for bad in [
        "\"gnome-shell\"",
        "\"exe:/usr/bin/gnome-shell\"",
        "\"python3\"",
        "\"pinentry-gnome3\"",
    ]
    .iter()
    {
        let dir = app_package(&e.user_dir, bad);
        let (ok, text) = run_cmd(&Cmd::Check(dir.display().to_string()), &e, "");
        assert!(!ok, "{bad}");
        assert!(text.contains("system-identity"), "{bad}: {text}");
        let digest = gorca_plugin_host::package::digest_dir(&dir)
            .unwrap()
            .to_hex();
        let (ok, text) = run_cmd(
            &Cmd::Trust {
                id: "example.app".into(),
                digest: Some(digest),
                yes: true,
                consent: vec![],
            },
            &e,
            "",
        );
        assert!(!ok, "{bad}");
        assert!(text.contains("system-identity"), "{bad}: {text}");
        // Remove the refused package for the next case (the id is one directory).
        std::fs::remove_dir_all(&dir).unwrap();
    }
    // An ordinary verified application passes both.
    let dir = app_package(&e.user_dir, "\"gedit\"");
    let (ok, text) = run_cmd(&Cmd::Check(dir.display().to_string()), &e, "");
    assert!(ok, "{text}");
    let digest = gorca_plugin_host::package::digest_dir(&dir)
        .unwrap()
        .to_hex();
    let (ok, text) = run_cmd(
        &Cmd::Trust {
            id: "example.app".into(),
            digest: Some(digest),
            yes: true,
            consent: vec![],
        },
        &e,
        "",
    );
    assert!(ok, "{text}");
}
