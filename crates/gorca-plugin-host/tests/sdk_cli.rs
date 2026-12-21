// SPDX-License-Identifier: GPL-3.0-or-later
//! Slice 12d (ADR-0031 AU-1..AU-3, gate G-15): the SDK comes from the binary; `gorca plugin new`
//! scaffolds a standalone project outside the repository and `gorca plugin build` assembles and
//! checks a package in the closed layout.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::io::Cursor;
use std::path::PathBuf;

use gorca_plugin_host::admin::{Cmd, Env, run};

fn env(root: &std::path::Path) -> Env {
    let mut e = Env {
        user_dir: root.join("data/gorca/plugins"),
        trust_file: root.join("config/gorca/plugin-trust.toml"),
        first_party_dir: root.join("none"),
        today: "2026-12-21".into(),
    };
    e.first_party_dir = root.join("first-party");
    e
}

fn run_cmd(cmd: &Cmd, env: &Env, input: &str) -> (bool, String) {
    let mut out = Vec::new();
    let ok = run(cmd, env, &mut Cursor::new(input.as_bytes()), &mut out);
    (ok, String::from_utf8_lossy(&out).into_owned())
}

fn wasm_target_installed() -> bool {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let Ok(o) = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
    else {
        return false;
    };
    let sysroot = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    PathBuf::from(sysroot)
        .join("lib/rustlib/wasm32-wasip2")
        .is_dir()
}

#[test]
fn sdk_writes_wit_codes_and_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("sdk");
    let (ok, text) = run_cmd(&Cmd::Sdk { out: out.clone() }, &env(tmp.path()), "");
    assert!(ok, "{text}");
    assert!(out.join("wit/gorca-ext-0.11/plugin.wit").is_file());
    assert!(out.join("manifest.schema.json").is_file());
    assert!(out.join("LICENSE-MIT").is_file());
    let codes = std::fs::read_to_string(out.join("src/codes.rs")).unwrap();
    assert!(codes.contains("pub const ROLE_HEADING: u16 = 28;"));
    assert!(codes.contains("pub const GROUP_NAME: u16 = 1;"));
    let schema = std::fs::read_to_string(out.join("manifest.schema.json")).unwrap();
    assert!(schema.trim_start().starts_with('{') && schema.contains("\"properties\""));
    // Running it again overwrites cleanly.
    let (ok, _) = run_cmd(&Cmd::Sdk { out }, &env(tmp.path()), "");
    assert!(ok);
}

#[test]
fn new_scaffolds_a_site_project_and_refuses_bad_options() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("helpdesk");
    let e = env(tmp.path());
    let (ok, text) = run_cmd(
        &Cmd::New {
            id: "example.helpdesk".into(),
            site: Some("https://helpdesk.example.org/*".into()),
            app: None,
            out: Some(dir.clone()),
        },
        &e,
        "",
    );
    assert!(ok, "{text}");
    assert!(dir.join("manifest.toml").is_file());
    assert!(dir.join("src/lib.rs").is_file());
    assert!(dir.join("src/codes.rs").is_file());
    assert!(dir.join("wit/gorca-ext-0.11/plugin.wit").is_file());
    assert!(dir.join("Cargo.toml").is_file());
    // A second `new` into the same non-empty directory is refused.
    let (ok, _) = run_cmd(
        &Cmd::New {
            id: "example.helpdesk".into(),
            site: Some("https://helpdesk.example.org/*".into()),
            app: None,
            out: Some(dir.clone()),
        },
        &e,
        "",
    );
    assert!(!ok);
    // Wildcards and missing world flags are refused.
    let (ok, _) = run_cmd(
        &Cmd::New {
            id: "example.wild".into(),
            site: Some("https://*.example.org/*".into()),
            app: None,
            out: None,
        },
        &e,
        "",
    );
    assert!(!ok);
    let (ok, _) = run_cmd(
        &Cmd::New {
            id: "example.none".into(),
            site: None,
            app: None,
            out: None,
        },
        &e,
        "",
    );
    assert!(!ok);
}

/// G-15: `new` + `build` in a temporary directory outside the repository produce a package that
/// passes `check` and `install` (the trust step is the ordinary review with typed confirmation).
#[test]
fn g15_new_and_build_outside_the_repository() {
    if !wasm_target_installed() {
        eprintln!("skipped: wasm32-wasip2 target is not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("hello");
    let e = env(tmp.path());
    std::fs::create_dir_all(&e.user_dir).unwrap();
    std::fs::create_dir_all(e.trust_file.parent().unwrap()).unwrap();
    let (ok, text) = run_cmd(
        &Cmd::New {
            id: "example.hello".into(),
            site: Some("https://hello.example.org/*".into()),
            app: None,
            out: Some(dir.clone()),
        },
        &e,
        "",
    );
    assert!(ok, "{text}");
    let (ok, text) = run_cmd(
        &Cmd::Build {
            dir: Some(dir.clone()),
            install: true,
            trust: true,
        },
        &e,
        "example.hello\n",
    );
    assert!(ok, "{text}");
    assert!(text.contains("abi: ok"), "{text}");
    assert!(dir.join("dist/example.hello/plugin.wasm").is_file());
    assert!(text.contains("trusted example.hello"), "{text}");
    // The installed package passes the CLI's own check and is listed.
    let (ok, text) = run_cmd(&Cmd::Check("example.hello".into()), &e, "");
    assert!(ok, "{text}");
    let (ok, text) = run_cmd(&Cmd::List { json: true }, &e, "");
    assert!(ok, "{text}");
    assert!(text.contains("\"id\":\"example.hello\""), "{text}");
}
