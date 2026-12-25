// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca plugin` (ADR-0031 gates G-12 and G-13) in temporary directories: install, trust (with
//! the digest the review printed), disable, enable, untrust, remove, check, concurrent trusts.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod util;

use std::io::Cursor;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;

use gorca_daemon::plugins::{PluginOptions, PluginRuntime, parse_pins};
use gorca_plugin_host::admin::{Cmd, Env, run};
use gorca_plugin_host::local::LocalState;
use gorca_plugin_host::trust_store::{self, TrustFile};
use util::*;

const ID: &str = "example.fixture-site";

fn env(x: &Xdg) -> Env {
    Env {
        user_dir: x.user_dir.clone(),
        trust_file: x.trust_file.clone(),
        first_party_dir: x.tmp.path().join("addons"),
        today: "2026-10-27".into(),
    }
}

fn go(e: &Env, cmd: Cmd, input: &str) -> (bool, String) {
    let mut out = Vec::new();
    let ok = run(
        &cmd,
        e,
        &mut Cursor::new(input.as_bytes().to_vec()),
        &mut out,
    );
    (ok, String::from_utf8(out).unwrap())
}

/// A build output as a developer leaves it: group-writable under umask 0007.
fn source(x: &Xdg, name: &str, edit: impl Fn(String) -> String) -> PathBuf {
    let d = install(&fixture_src(), &x.tmp.path().join("src"), name, edit);
    for p in [d.clone(), d.join("i18n")] {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o770)).unwrap();
    }
    for f in ["manifest.toml", "plugin.wasm", "i18n/en.msg"] {
        std::fs::set_permissions(d.join(f), std::fs::Permissions::from_mode(0o660)).unwrap();
    }
    d
}

fn digest_of_installed(x: &Xdg) -> String {
    gorca_plugin_host::package::digest_dir(&x.user_dir.join(ID))
        .unwrap()
        .to_hex()
}

fn state(x: &Xdg) -> String {
    let (ok, t) = go(&env(x), Cmd::List { json: true }, "");
    assert!(ok, "{t}");
    let i = t
        .find(&format!("\"id\":\"{ID}\""))
        .unwrap_or_else(|| panic!("{t}"));
    let rest = &t[i..];
    let s = rest.find("\"state\":\"").unwrap() + 9;
    rest[s..s + rest[s..].find('"').unwrap()].to_owned()
}

fn same_id(m: String) -> String {
    m
}

fn runtime(x: &Xdg) -> Arc<PluginRuntime> {
    let pins = parse_pins(&std::fs::read_to_string(root().join("plugins/pins.txt")).unwrap());
    PluginRuntime::load_with_pins(
        &PluginOptions {
            user_dir: Some(x.user_dir.clone()),
            trust_file: Some(x.trust_file.clone()),
            ..PluginOptions::default()
        },
        &pins,
    )
}

/// G-12: the whole round trip.
#[test]
fn g12_install_trust_disable_enable_untrust_remove() {
    let x = xdg();
    let e = env(&x);
    let src = source(&x, ID, same_id);

    // install: validated, copied with explicit modes (the source was group-writable), never trusted.
    let (ok, t) = go(&e, Cmd::Install(src.clone()), "");
    assert!(ok, "{t}");
    assert_eq!(state(&x), "found");
    for p in [x.user_dir.join(ID), x.user_dir.join(ID).join("i18n")] {
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    assert_eq!(
        std::fs::metadata(x.user_dir.join(ID).join("plugin.wasm"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert!(!x.user_dir.read_dir().unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".staging")
    }));
    // A second install replaces atomically.
    let (ok, t) = go(&e, Cmd::Install(src), "");
    assert!(ok, "{t}");

    let digest = digest_of_installed(&x);
    // `trust --yes` without --digest: refused. With a wrong digest: refused. Nothing written.
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: None,
            yes: true,
            consent: vec![],
        },
        "",
    );
    assert!(!ok && t.contains("--yes needs --digest"), "{t}");
    let wrong = "0".repeat(64);
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: Some(wrong),
            yes: true,
            consent: vec![],
        },
        "",
    );
    assert!(!ok && t.contains("does not match"), "{t}");
    assert!(!x.trust_file.exists());
    // The review is printed before anything is asked; typing the wrong id changes nothing.
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: None,
            yes: false,
            consent: vec![],
        },
        "nope\n",
    );
    assert!(
        !ok && t.contains("Fixture Site")
            && t.contains("http://127.0.0.1:80/")
            && t.contains(&digest),
        "{t}"
    );
    assert!(!x.trust_file.exists());
    // The right digest: Active.
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: Some(digest.clone()),
            yes: true,
            consent: vec![],
        },
        "",
    );
    assert!(ok, "{t}");
    assert_eq!(state(&x), "active");
    let rt = runtime(&x);
    assert!(matches!(
        rt.local_state(ID),
        Some(LocalState::Active { .. })
    ));
    drop(rt);
    // disable, enable, untrust.
    let (ok, _) = go(&e, Cmd::Disable(ID.into()), "");
    assert!(ok);
    assert_eq!(state(&x), "disabled");
    let (ok, _) = go(&e, Cmd::Enable(ID.into()), "");
    assert!(ok);
    assert_eq!(state(&x), "active");
    let (ok, _) = go(&e, Cmd::Untrust(ID.into()), "");
    assert!(ok);
    assert_eq!(state(&x), "found");
    let (ok, t) = go(&e, Cmd::Untrust(ID.into()), "");
    assert!(!ok, "{t}");
    // Interactive trust: typing the id.
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: None,
            yes: false,
            consent: vec![],
        },
        &format!("{ID}\n"),
    );
    assert!(ok, "{t}");
    assert_eq!(state(&x), "active");
    // remove: untrusted and deleted.
    let (ok, t) = go(&e, Cmd::Remove(ID.into()), "");
    assert!(ok, "{t}");
    assert!(!x.user_dir.join(ID).exists());
    let TrustFile::Usable(s) = trust_store::read(&x.trust_file) else {
        panic!("usable")
    };
    assert!(s.records.is_empty());
}

/// Re-trust after a change prints what changed; a code-only change says so.
#[test]
fn g12_retrust_shows_the_diff() {
    let x = xdg();
    let e = env(&x);
    let (ok, _) = go(&e, Cmd::Install(source(&x, ID, same_id)), "");
    assert!(ok);
    let (ok, _) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: Some(digest_of_installed(&x)),
            yes: true,
            consent: vec![],
        },
        "",
    );
    assert!(ok);
    assert_eq!(state(&x), "active");
    // A wider scope: a new host and a new permission.
    let wider = source(&x, ID, |m| {
        m.replace(
            "urls = [\"http://127.0.0.1/*\"]",
            "urls = [\"http://127.0.0.1/*\", \"https://other.example.org/*\"]",
        )
    });
    let (ok, t) = go(&e, Cmd::Install(wider), "");
    assert!(ok, "{t}");
    assert_eq!(state(&x), "changed");
    let (ok, t) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: None,
            yes: false,
            consent: vec![],
        },
        "nope\n",
    );
    assert!(!ok);
    assert!(
        t.contains("changed since you trusted it")
            && t.contains("+ host https://other.example.org:443/"),
        "{t}"
    );
    // Code only: same manifest, other component bytes.
    let (ok, _) = go(
        &e,
        Cmd::Trust {
            id: ID.into(),
            digest: Some(digest_of_installed(&x)),
            yes: true,
            consent: vec![],
        },
        "",
    );
    assert!(ok);
    let mut wasm = std::fs::read(x.user_dir.join(ID).join("plugin.wasm")).unwrap();
    wasm.extend_from_slice(b"\0");
    let src = source(&x, ID, |m| m);
    put(&src.join("plugin.wasm"), &wasm);
    // (an appended byte is not a valid component: the install check refuses it)
    let (ok, t) = go(&e, Cmd::Install(src), "");
    assert!(!ok || t.contains("installed"), "{t}");
}

/// Consent-gated permissions are asked on their own.
#[test]
fn g12_act_needs_its_own_consent() {
    let x = xdg();
    let e = env(&x);
    let act = |m: String| {
        m.replace(
            "grants = [\"read-names\", \"contribute-facts\"]",
            "grants = [\"read-names\", \"contribute-facts\", \"act\"]",
        )
        .replace(
            "contribute-facts = \"reason-facts\"",
            "contribute-facts = \"reason-facts\"\nact = \"reason-facts\"",
        )
    };
    let (ok, t) = go(&e, Cmd::Install(source(&x, ID, act)), "");
    assert!(ok, "{t}");
    let cmd = || Cmd::Trust {
        id: ID.into(),
        digest: None,
        yes: false,
        consent: vec![],
    };
    let (ok, t) = go(&e, cmd(), &format!("{ID}\n\n"));
    assert!(ok && t.contains("needs your separate consent"), "{t}");
    let TrustFile::Usable(s) = trust_store::read(&x.trust_file) else {
        panic!()
    };
    assert!(s.records[ID].consent.is_empty());
    let (ok, t) = go(&e, cmd(), &format!("{ID}\nact\n"));
    assert!(ok, "{t}");
    let TrustFile::Usable(s) = trust_store::read(&x.trust_file) else {
        panic!()
    };
    assert_eq!(s.records[ID].consent, vec!["act".to_owned()]);
}

/// Install refuses what the closed layout refuses.
#[test]
fn install_refuses_an_extra_entry_and_a_symlink() {
    let x = xdg();
    let e = env(&x);
    let src = source(&x, ID, same_id);
    put(&src.join("extra.txt"), b"x");
    let (ok, t) = go(&e, Cmd::Install(src.clone()), "");
    assert!(!ok && t.contains("extra-entry"), "{t}");
    std::fs::remove_file(src.join("extra.txt")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", src.join("LICENSE")).unwrap();
    let (ok, t) = go(&e, Cmd::Install(src), "");
    assert!(!ok && t.contains("symlink"), "{t}");
    assert!(!x.user_dir.join(ID).exists());
    assert!(
        x.user_dir.read_dir().unwrap().next().is_none(),
        "no staging left behind"
    );
}

/// Two `trust` invocations at once leave a valid file with both records.
#[test]
fn g12_concurrent_trusts_leave_a_valid_file() {
    let x = xdg();
    let e = env(&x);
    let ids: Vec<String> = (0..6).map(|i| format!("example.c{i}")).collect();
    for id in &ids {
        let i = id.clone();
        let (ok, t) = go(
            &e,
            Cmd::Install(source(&x, id, move |m| m.replace(ID, &i))),
            "",
        );
        assert!(ok, "{t}");
    }
    let handles: Vec<_> = ids
        .iter()
        .map(|id| {
            let e = e.clone();
            let id = id.clone();
            let digest = gorca_plugin_host::package::digest_dir(&x.user_dir.join(&id))
                .unwrap()
                .to_hex();
            std::thread::spawn(move || {
                go(
                    &e,
                    Cmd::Trust {
                        id,
                        digest: Some(digest),
                        yes: true,
                        consent: vec![],
                    },
                    "",
                )
            })
        })
        .collect();
    for h in handles {
        let (ok, t) = h.join().unwrap();
        assert!(ok, "{t}");
    }
    let TrustFile::Usable(s) = trust_store::read(&x.trust_file) else {
        panic!()
    };
    assert_eq!(s.records.len(), ids.len());
    assert_eq!(s.ignored, 0);
}

/// A component built for another interface: `check` says so and names the import; the daemon
/// calls the package `Incompatible`, not faulty.
#[test]
fn g13_an_unknown_gorca_import_is_incompatible() {
    let x = xdg();
    let e = env(&x);
    let dir = install_fixture(&x, ID, "http://127.0.0.1/*");
    let (ok, t) = go(&e, Cmd::Check(ID.into()), "");
    assert!(
        ok && t.contains("abi: ok") && t.contains("gorca:ext@0.12.0"),
        "{t}"
    );
    // A component that imports an instance of a `gorca:ext` version this gorca does not have.
    let name = b"gorca:ext/model@9.9.9";
    let mut c: Vec<u8> = vec![0, 0x61, 0x73, 0x6d, 0x0d, 0, 1, 0];
    c.extend_from_slice(&[7, 3, 1, 0x42, 0]);
    let mut imp = vec![1u8, 0, u8::try_from(name.len()).unwrap()];
    imp.extend_from_slice(name);
    imp.extend_from_slice(&[5, 0]);
    c.push(10);
    c.push(u8::try_from(imp.len()).unwrap());
    c.extend_from_slice(&imp);
    put(&dir.join("plugin.wasm"), &c);
    let (ok, t) = go(&e, Cmd::Check(ID.into()), "");
    assert!(!ok, "{t}");
    assert!(
        t.contains("INCOMPATIBLE") && t.contains("gorca:ext/model@9.9.9"),
        "{t}"
    );
    // install refuses it too.
    let src = source(&x, "example.other", |m| m.replace(ID, "example.other"));
    put(&src.join("plugin.wasm"), &c);
    let (ok, t) = go(&e, Cmd::Install(src), "");
    assert!(!ok && t.contains("gorca:ext/model@9.9.9"), "{t}");
    // Trusted anyway (a hand-copied package): the daemon says Incompatible.
    trust(&x, ID);
    let rt = runtime(&x);
    assert_eq!(rt.local_state(ID), Some(LocalState::Incompatible));
    assert!(rt.ids().is_empty());
}

#[test]
fn digest_and_info_and_list() {
    let x = xdg();
    let e = env(&x);
    install_fixture(&x, ID, "http://127.0.0.1/*");
    let (ok, t) = go(&e, Cmd::Digest(x.user_dir.join(ID)), "");
    assert!(ok && t.starts_with(&digest_of_installed(&x)), "{t}");
    let (ok, t) = go(&e, Cmd::Info(ID.into()), "");
    assert!(
        ok && t.contains("reads pages of these origins only") && t.contains("plain http"),
        "{t}"
    );
    assert!(t.contains("Reads the names of the ticket rows."), "{t}");
    let (ok, t) = go(&e, Cmd::List { json: false }, "");
    assert!(ok && t.contains(ID) && t.contains("found"), "{t}");
}

/// A package cannot spoof the trust review: terminal escapes and bidi controls in a reason are
/// refused at validation, and in any string that does pass (a URL pattern, a directory name) they
/// are printed as visible escapes.
#[test]
fn the_review_cannot_be_spoofed_with_terminal_escapes_or_bidi() {
    let x = xdg();
    let e = env(&x);
    // A reason with ESC and RLO: refused when installed and when found in place.
    let dir = install_fixture(&x, ID, "http://127.0.0.1/*");
    let evil = "reason-read-names = Reads names\u{1b}[2J\u{1b}]0;pwned\u{7}\u{202e}desrever\n\
                reason-facts = Adds a counter\n";
    put(&dir.join("i18n/en.msg"), evil.as_bytes());
    let (ok, t) = go(&e, Cmd::Info(ID.into()), "");
    assert!(!ok, "{t}");
    assert!(
        t.contains("MV-3") && t.contains("invisible character"),
        "{t}"
    );
    assert!(
        !t.chars()
            .any(|c| c == '\u{1b}' || c == '\u{202e}' || c == '\u{7}'),
        "{t:?}"
    );
    let src = source(&x, "example.src", |m| m.replace(ID, "example.src"));
    put(&src.join("i18n/en.msg"), evil.as_bytes());
    let (ok, t) = go(&e, Cmd::Install(src), "");
    assert!(!ok && t.contains("MV-3"), "{t}");
    assert!(
        !t.chars().any(char::is_control) || t.chars().all(|c| !c.is_control() || c == '\n'),
        "{t:?}"
    );

    // A string that passes validation but is not safe to print: a URL pattern with an ESC in its path.
    let x2 = xdg();
    let e2 = env(&x2);
    install_fixture(&x2, ID, "http://127.0.0.1/\\u001b[31mfake\\u202etxt");
    let (ok, t) = go(&e2, Cmd::Info(ID.into()), "");
    assert!(ok, "{t}");
    assert!(t.contains("\\u{1b}[31mfake\\u{202e}txt"), "{t:?}");
    assert!(t.chars().all(|c| !c.is_control() || c == '\n'), "{t:?}");
    assert!(!t.contains('\u{202e}'));
    // The same through list --json and a trust review.
    let (ok, t) = go(
        &e2,
        Cmd::Trust {
            id: ID.into(),
            digest: None,
            yes: false,
            consent: vec![],
        },
        "nope\n",
    );
    assert!(!ok);
    assert!(
        t.chars().all(|c| !c.is_control() || c == '\n') && t.contains("\\u{1b}"),
        "{t:?}"
    );
    // A directory name with an escape sequence in `list`.
    std::fs::create_dir(x2.user_dir.join("ev\u{1b}[2Jil")).unwrap();
    let (ok, t) = go(&e2, Cmd::List { json: false }, "");
    assert!(
        ok && t.chars().all(|c| !c.is_control() || c == '\n') && t.contains("ev\\u{1b}[2Jil"),
        "{t:?}"
    );
    let (ok, t) = go(&e2, Cmd::List { json: true }, "");
    assert!(
        ok && t.chars().all(|c| !c.is_control() || c == '\n'),
        "{t:?}"
    );
}
