// SPDX-License-Identifier: GPL-3.0-or-later
//! Local third-party site plugins end to end below the browser (ADR-0031 gates G-4..G-10, G-14):
//! the fixture package of `tests/fixtures/plugins/fixture-site` in temporary XDG directories,
//! trusted through the same `trust_store` the CLI writes, loaded by the real runtime, driven
//! through the core's `PluginBridge`. The log gate (G-11) is `plugin_local_logs.rs`.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod util;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::Duration;

use gorca_core::plugin_port::{FactOp, PluginService};
use gorca_daemon::plugins::{Notice, PluginOptions, PluginRuntime, parse_pins};
use gorca_plugin_host::local::LocalState;
use gorca_plugin_host::package::Pin;
use gorca_plugin_host::trust_store;
use util::*;

const ID: &str = "example.fixture-site";
const URL: &str = "http://127.0.0.1/app";

fn pins() -> Vec<Pin> {
    parse_pins(&std::fs::read_to_string(root().join("plugins/pins.txt")).unwrap())
}

fn opts(x: &Xdg) -> PluginOptions {
    PluginOptions {
        user_dir: Some(x.user_dir.clone()),
        trust_file: Some(x.trust_file.clone()),
        cache_dir: Some(x.cache_dir.clone()),
        ..PluginOptions::default()
    }
}

fn load(o: &PluginOptions) -> Arc<PluginRuntime> {
    PluginRuntime::load_with_pins(o, &pins())
}

/// A runtime over the fixture, installed and trusted.
fn trusted() -> (Xdg, Arc<PluginRuntime>) {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    trust(&x, ID);
    let rt = load(&opts(&x));
    (x, rt)
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let src = e.path();
        let dst = to.join(e.file_name());
        if src.is_dir() {
            copy_tree(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
            let mode = std::fs::metadata(&src).unwrap().permissions().mode() & 0o777;
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }
    let mode = std::fs::metadata(from).unwrap().permissions().mode() & 0o777;
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn state(rt: &PluginRuntime) -> LocalState {
    rt.local_state(ID).expect("the package is known")
}

/// G-4: an untrusted package is listed `Found`; the code generator never sees it, the cache
/// directory is untouched, no actor is created; a first-party plugin still works.
#[test]
fn g4_an_untrusted_package_is_found_and_never_compiled() {
    let base = xdg();
    let mut bo = opts(&base);
    bo.first_party_dir = Some(dist());
    let rt0 = load(&bo);
    let links0 = rt0.link_count();
    let cache0 = listing(&base.cache_dir);

    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    assert_eq!(state(&rt), LocalState::Found);
    assert_eq!(
        rt.link_count(),
        links0,
        "the component was never compiled or loaded"
    );
    assert_eq!(
        listing(&x.cache_dir),
        cache0,
        "the cache directory is unchanged"
    );
    assert_eq!(rt.ids(), vec!["gorca.telegram-web".to_owned()]);
    assert!(
        open_bridge(&rt, scope("firefox-esr", URL, true)).is_none(),
        "no actor"
    );
    // The first-party plugin still produces its facts.
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("first-party scope");
    assert_eq!(b.metas().len(), 1);
    let mut kids: std::collections::HashMap<u32, Vec<u32>> = Default::default();
    for (i, p, tag, class, text) in CHAT {
        if let Some(p) = p {
            kids.entry(*p).or_default().push(*i);
        }
        b.upsert(*i, row(tag, class, text));
    }
    let tree = Flat(kids);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(!names(&ops).is_empty(), "first-party facts: {ops:?}");
}

/// (index, parent, tag, class, text): a Telegram Web A chat row.
const CHAT: &[(u32, Option<u32>, &str, &str, &str)] = &[
    (0, None, "div", "", ""),
    (1, Some(0), "div", "ListItem-button", ""),
    (2, Some(1), "h3", "fullName", ""),
    (3, Some(2), "", "", "Alice"),
    (4, Some(1), "div", "last-message", ""),
    (5, Some(4), "", "", "see you soon"),
];

fn row(tag: &str, class: &str, text: &str) -> gorca_core::plugin_port::Row {
    gorca_core::plugin_port::Row {
        role: gorca_model::sem::SemRole::Generic.code(),
        name: (!text.is_empty()).then(|| Arc::from(text)),
        tag: (!tag.is_empty()).then(|| Arc::from(tag)),
        class: (!class.is_empty()).then(|| Arc::from(class)),
        ..Default::default()
    }
}

fn listing(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// G-5: trusted through the store, the package is `Active`; its fact is admitted at S1 but
/// tainted, attributed to the plugin's id.
#[test]
fn g5_a_trusted_package_is_active_and_its_fact_is_tainted_and_attributed() {
    let (_x, rt) = trusted();
    assert!(
        matches!(state(&rt), LocalState::Active { .. }),
        "{:?}",
        state(&rt)
    );
    assert_eq!(rt.ids(), vec![ID.to_owned()]);
    let mut b = open_bridge(&rt, scope("firefox-esr", URL, true)).expect("scope");
    let (rows, tree) = ticket_rows(&["Alice"]);
    feed(&mut b, rows);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert_eq!(names(&ops), vec![(1, "Alice#1".to_owned())]);
    for o in &ops {
        if let FactOp::Patch { plugin, taint, .. } = o {
            assert_eq!(&**plugin, ID, "attributed to the plugin");
            assert_eq!(*taint, gorca_model::sem::TrustTier::T3Untrusted, "tainted");
        }
    }
    assert!(
        ops.iter().any(|o| matches!(o, FactOp::Patch { .. })),
        "an S1 patch: {ops:?}"
    );
}

/// G-6: a changed byte of any file of a trusted package stops it (facts retracted at the scope's
/// next turn) and the state is `Changed`; restoring the bytes brings it back.
#[test]
fn g6_every_file_is_pinned_and_a_change_stops_the_package() {
    type Tamper = (&'static str, fn(&std::path::Path), fn(&std::path::Path));
    let cases: [Tamper; 4] = [
        (
            "manifest.toml",
            |d| append_to(&d.join("manifest.toml")),
            |d| undo_append(&d.join("manifest.toml")),
        ),
        (
            "plugin.wasm",
            |d| flip_last(&d.join("plugin.wasm")),
            |d| flip_last(&d.join("plugin.wasm")),
        ),
        (
            "i18n/en.msg",
            |d| append_to(&d.join("i18n/en.msg")),
            |d| undo_append(&d.join("i18n/en.msg")),
        ),
        (
            "README",
            |d| put(&d.join("README"), b"hello"),
            |d| std::fs::remove_file(d.join("README")).unwrap(),
        ),
    ];
    for (what, tamper, restore) in cases {
        let (x, rt) = trusted();
        assert!(rt.start_watch(), "watcher");
        assert!(matches!(state(&rt), LocalState::Active { .. }), "{what}");
        let mut b = open_bridge(&rt, scope("firefox-esr", URL, true)).expect("scope");
        let (rows, tree) = ticket_rows(&["Alice"]);
        feed(&mut b, rows);
        assert_eq!(
            names(&collect(&mut b, &tree, Duration::from_secs(5))),
            vec![(1, "Alice#1".to_owned())]
        );

        tamper(&x.user_dir.join(ID));
        let mut ops = Vec::new();
        let mut changed = false;
        for _ in 0..200 {
            ops.extend(run_for(&mut b, &tree, Duration::from_millis(25)));
            if matches!(rt.local_state(ID), Some(LocalState::Changed { .. })) {
                changed = true;
            }
            if changed && ops.iter().any(|o| matches!(o, FactOp::Mask { .. })) {
                break;
            }
        }
        assert!(changed, "{what}: state is {:?}", rt.local_state(ID));
        assert!(
            ops.iter().any(|o| matches!(o, FactOp::Mask { plugin: 0 })),
            "{what}: facts retracted by the mask: {ops:?}"
        );
        assert!(rt.ids().is_empty(), "{what}: no longer running");
        assert!(
            open_bridge(&rt, scope("firefox-esr", URL, true)).is_none(),
            "{what}"
        );

        restore(&x.user_dir.join(ID));
        assert!(
            wait_until(Duration::from_secs(8), || matches!(
                rt.local_state(ID),
                Some(LocalState::Active { .. })
            )),
            "{what}: restoring the bytes brings it back, state {:?}",
            rt.local_state(ID)
        );
        assert!(
            open_bridge(&rt, scope("firefox-esr", URL, true)).is_some(),
            "{what}"
        );
    }
}

fn append_to(p: &std::path::Path) {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .append(true)
        .open(p)
        .unwrap()
        .write_all(b"\n# t\n")
        .unwrap();
}

fn undo_append(p: &std::path::Path) {
    let mut b = std::fs::read(p).unwrap();
    b.truncate(b.len() - b"\n# t\n".len());
    std::fs::write(p, b).unwrap();
}

fn flip_last(p: &std::path::Path) {
    let mut b = std::fs::read(p).unwrap();
    let n = b.len() - 1;
    b[n] ^= 1;
    std::fs::write(p, b).unwrap();
}

/// G-7: an origin that is not the manifest's gets no scope: other host, other port, https
/// against http, a host that merely starts with it, userinfo, an IDN look-alike.
#[test]
fn g7_the_origin_matrix() {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    install_fixture(&x, "example.idn", "http://example.org/*");
    trust(&x, ID);
    trust(&x, "example.idn");
    let rt = load(&opts(&x));
    assert_eq!(rt.ids().len(), 2);
    for (url, label) in [
        ("http://127.0.0.1/app", "same origin"),
        ("http://127.0.0.1:80/app?x=1#f", "default port spelled out"),
        ("HTTP://127.0.0.1/app", "scheme case"),
    ] {
        assert!(
            open_bridge(&rt, scope("firefox", url, true)).is_some(),
            "{label}"
        );
    }
    for (url, label) in [
        ("http://evil.test/app", "other host"),
        ("http://127.0.0.1:8080/app", "other port"),
        ("https://127.0.0.1/app", "https against http"),
        ("http://127.0.0.1.evil.test/app", "host that starts with it"),
        ("http://user@127.0.0.1/app", "userinfo"),
        ("http://127.0.0.1@evil.test/app", "userinfo trick"),
        ("http://xn--exmple-cua.org/app", "punycode look-alike"),
        (
            "http://ex\u{430}mple.org/app",
            "IDN look-alike (Cyrillic a)",
        ),
        ("http://example.org.evil.test/", "suffix trick"),
        ("file:///etc/passwd", "file"),
        ("about:blank", "about"),
        ("data:text/html,x", "data"),
    ] {
        assert!(
            open_bridge(&rt, scope("firefox", url, true)).is_none(),
            "{label}: {url}"
        );
    }
    assert!(open_bridge(&rt, scope("firefox", "http://example.org/", true)).is_some());
    assert!(open_bridge(&rt, scope("firefox", "http://EXAMPLE.org:80/x", true)).is_some());
}

/// G-10: an unverified identity gets no third party; an application plugin waits for application
/// scopes (`Trusted`, never compiled); an unusable trust file turns every third party off while
/// first-party plugins keep running.
#[test]
fn g10_identity_application_scopes_and_the_trust_file() {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
    });
    trust(&x, ID);
    trust(&x, "example.app");
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    assert!(
        open_bridge(&rt, scope("firefox", URL, false)).is_none(),
        "unverified identity"
    );
    assert!(open_bridge(&rt, scope("firefox", URL, true)).is_some());
    // 12g: once trusted and with the system scopes package loaded, an application plugin is
    // Active and runs on an Ordinary application scope (gedit).
    assert_eq!(
        rt.local_state("example.app"),
        Some(LocalState::Active {
            digest: digest_of(&x, "example.app"),
        })
    );
    assert!(rt.ids().contains(&"example.app".to_owned()));
    let mut app_scope = scope("gedit", URL, true);
    app_scope.doc = false;
    app_scope.url = None;
    assert!(
        open_bridge(&rt, app_scope).is_some(),
        "an Ordinary application scope opens the trusted app plugin"
    );
    // A system scope (gnome-shell) stays System: no third-party app plugin.
    let mut shell_scope = scope("gnome-shell", URL, true);
    shell_scope.doc = false;
    shell_scope.url = None;
    assert!(open_bridge(&rt, shell_scope).is_none(), "SS-2");

    // TR-2: group-writable, symlink, unparsable: every third party off, first party on, one notice.
    let before = std::fs::read(&x.trust_file).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    for (label, code) in [
        ("writable", "writable"),
        ("symlink", "symlink"),
        ("garbage", "parse"),
    ] {
        match label {
            "writable" => {
                std::fs::set_permissions(&x.trust_file, std::fs::Permissions::from_mode(0o660))
                    .unwrap()
            }
            "symlink" => {
                let real = x.tmp.path().join("real-trust.toml");
                put(&real, &before);
                std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
                std::fs::remove_file(&x.trust_file).unwrap();
                std::os::unix::fs::symlink(&real, &x.trust_file).unwrap();
            }
            _ => {
                std::fs::remove_file(&x.trust_file).unwrap();
                std::fs::write(&x.trust_file, "this is [[ not toml").unwrap();
                std::fs::set_permissions(&x.trust_file, std::fs::Permissions::from_mode(0o600))
                    .unwrap();
            }
        }
        rt.reload_now();
        rt.reload_now();
        assert_eq!(
            rt.ids(),
            vec!["gorca.telegram-web".to_owned()],
            "{label}: third parties off"
        );
        assert_eq!(state(&rt), LocalState::Found, "{label}");
        let notices = rt.take_notices();
        assert_eq!(notices.len(), 1, "{label}: one notice, not one per reload");
        assert!(
            matches!(&notices[0], Notice::TrustFileUnusable(c) if *c == code),
            "{label}: {notices:?}"
        );
        assert!(
            open_bridge(
                &rt,
                scope("firefox-esr", "https://web.telegram.org/a/", true)
            )
            .is_some()
        );
        // Back to a good file.
        let _ = std::fs::remove_file(&x.trust_file);
        put(&x.trust_file, &before);
        std::fs::set_permissions(&x.trust_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        rt.reload_now();
        assert!(
            matches!(state(&rt), LocalState::Active { .. }),
            "{label}: recovers"
        );
    }
}

/// G-18 (ADR-0031 SY-3): missing, pin-mismatched or unparsable system scopes data leaves every
/// application scope Unknown with 0 third-party application actors; site plugins and first-party
/// plugins are unaffected.
#[test]
fn g18_missing_or_bad_system_scopes_keep_app_plugins_off() {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
    });
    trust(&x, ID);
    trust(&x, "example.app");

    for mode in ["missing", "tampered", "unparsable"] {
        let fp = x.tmp.path().join(format!("addons-{mode}"));
        mkdir(&fp);
        copy_tree(
            &dist().join("gorca.telegram-web"),
            &fp.join("gorca.telegram-web"),
        );
        if mode != "missing" {
            let scopes = fp.join("gorca.system-scopes");
            copy_tree(&dist().join("gorca.system-scopes"), &scopes);
            let p = scopes.join("scopes.toml");
            let mut text = std::fs::read_to_string(&p).unwrap();
            if mode == "unparsable" {
                text.push_str("\nnot valid toml = [\n");
            } else {
                text.push_str("\n# tampered\n");
            }
            std::fs::write(&p, text).unwrap();
        }
        let mut o = opts(&x);
        o.first_party_dir = Some(fp);
        let rt = load(&o);
        assert!(
            open_bridge(&rt, scope("firefox", URL, true)).is_some(),
            "{mode}: a trusted site plugin still opens"
        );
        let mut app_scope = scope("gedit", URL, true);
        app_scope.doc = false;
        app_scope.url = None;
        assert!(
            open_bridge(&rt, app_scope).is_none(),
            "{mode}: no application third-party actor"
        );
        assert!(
            !rt.ids().contains(&"example.app".to_owned()),
            "{mode}: no application third-party id"
        );
        assert!(
            !rt.local_state("example.app").is_some_and(|s| s.runs()),
            "{mode}: never Active"
        );
        assert!(
            rt.ids().contains(&"gorca.telegram-web".to_owned()),
            "{mode}: first-party plugins are unaffected"
        );
    }
    // Control: the real first-party dist with the pinned system scopes loads the app plugin.
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    assert!(rt.ids().contains(&"gorca.telegram-web".to_owned()));
    assert!(rt.system_scopes().is_some());
}

/// G-20 at activation: the system scopes data can change after trust; a package whose apps
/// selector now names a process class identity is Invalid (`system-identity`), 0 actors.
#[test]
fn g20_changed_system_scopes_invalidate_a_trusted_app_package() {
    let x = xdg();
    install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
    });
    trust(&x, "example.app");
    let fp = x.tmp.path().join("addons");
    mkdir(&fp);
    copy_tree(
        &dist().join("gorca.telegram-web"),
        &fp.join("gorca.telegram-web"),
    );
    let scopes = fp.join("gorca.system-scopes");
    copy_tree(&dist().join("gorca.system-scopes"), &scopes);
    let p = scopes.join("scopes.toml");
    let text = std::fs::read_to_string(&p).unwrap().replace(
        "auth = [\"gcr-prompter\",",
        "auth = [\"gedit\", \"gcr-prompter\",",
    );
    std::fs::write(&p, text).unwrap();
    let new_digest = gorca_plugin_host::package::digest_dir(&scopes).unwrap();
    let mut ps = pins();
    for pin in &mut ps {
        if pin.id == "gorca.system-scopes" {
            pin.digest = new_digest;
        }
    }
    let mut o = opts(&x);
    o.first_party_dir = Some(fp);
    let rt = PluginRuntime::load_with_pins(&o, &ps);
    assert_eq!(
        rt.local_state("example.app"),
        Some(LocalState::Invalid {
            code: "system-identity".into()
        })
    );
    assert!(!rt.ids().contains(&"example.app".to_owned()));
    let mut app_scope = scope("gedit", URL, true);
    app_scope.doc = false;
    app_scope.url = None;
    assert!(open_bridge(&rt, app_scope).is_none());
}

/// G-16 (ADR-0031 §2.3.2): the add-on notices fire once per (id, digest) per session for found,
/// changed and incompatible packages, the unusable trust file notice is separate, and a live
/// sink receives new notices without polling.
#[test]
fn g16_addon_notices_once_per_package_state_and_a_live_sink() {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    let rt = load(&opts(&x));
    let n = rt.take_notices();
    assert!(
        matches!(n.as_slice(), [Notice::AddonFound { id, name }] if id == ID && name == "Fixture Site"),
        "{n:?}"
    );
    rt.reload_now();
    assert!(rt.take_notices().is_empty(), "found is once per digest");

    // Trusted: Active, no notice.
    trust(&x, ID);
    rt.reload_now();
    assert!(rt.take_notices().is_empty());

    // A changed file stops it and says so once.
    append_to(&x.user_dir.join(ID).join("manifest.toml"));
    rt.reload_now();
    let n = rt.take_notices();
    assert!(
        matches!(n.as_slice(), [Notice::AddonChanged { id, .. }] if id == ID),
        "{n:?}"
    );
    rt.reload_now();
    assert!(rt.take_notices().is_empty(), "changed is deduplicated");

    // A live sink gets the notice as soon as it happens.
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    rt.set_notice_sink(move |n| sink.lock().unwrap().push(n));
    undo_append(&x.user_dir.join(ID).join("manifest.toml"));
    rt.reload_now();
    assert_eq!(seen.lock().unwrap().len(), 0, "back to the trusted bytes");
    // Make the trust file unusable: one security notice, no add-on notices.
    std::fs::set_permissions(
        &x.trust_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o666),
    )
    .unwrap();
    rt.reload_now();
    assert!(
        matches!(
            seen.lock().unwrap().as_slice(),
            [Notice::TrustFileUnusable("writable")]
        ),
        "{:?}",
        seen.lock().unwrap()
    );
    rt.reload_now();
    assert_eq!(seen.lock().unwrap().len(), 1, "not repeated");
}

/// G-13: a trusted package that does not link is `Incompatible` and says so once.
#[test]
fn g13_g16_an_incompatible_package_has_one_notice() {
    let x = xdg();
    let dir = install_fixture(&x, ID, "http://127.0.0.1/*");
    let empty: &[u8] = &[0, 0x61, 0x73, 0x6d, 0x0d, 0, 1, 0];
    put(&dir.join("plugin.wasm"), empty);
    trust(&x, ID);
    let rt = load(&opts(&x));
    assert_eq!(state(&rt), LocalState::Incompatible);
    let n = rt.take_notices();
    assert!(
        matches!(n.as_slice(), [Notice::AddonIncompatible { id, .. }] if id == ID),
        "{n:?}"
    );
    rt.reload_now();
    assert!(rt.take_notices().is_empty());
}

/// The table of ADR-0031 section 2.3.3 through the running runtime: a record written, disabled,
/// enabled and removed while the daemon runs.
#[test]
fn local_states_follow_the_trust_record_while_running() {
    let x = xdg();
    install_fixture(&x, ID, "http://127.0.0.1/*");
    let rt = load(&opts(&x));
    assert!(rt.start_watch());
    assert_eq!(state(&rt), LocalState::Found);
    // Trusted by the CLI's function while the daemon runs: Active within the watcher's delay.
    trust(&x, ID);
    assert!(wait_until(Duration::from_secs(5), || matches!(
        rt.local_state(ID),
        Some(LocalState::Active { .. })
    )));
    let mut b = open_bridge(&rt, scope("firefox", URL, true)).expect("scope");
    let (rows, tree) = ticket_rows(&["Alice"]);
    feed(&mut b, rows);
    assert_eq!(
        names(&collect(&mut b, &tree, Duration::from_secs(5))),
        vec![(1, "Alice#1".to_owned())]
    );
    // disable: stopped at the scope's next turn, facts retracted.
    trust_store::update(&x.trust_file, |s| {
        s.records.get_mut(ID).unwrap().enabled = false
    })
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || rt.local_state(ID)
        == Some(LocalState::Disabled)));
    let ops = run_for(&mut b, &tree, Duration::from_millis(300));
    assert!(
        ops.iter().any(|o| matches!(o, FactOp::Mask { .. })),
        "{ops:?}"
    );
    assert!(open_bridge(&rt, scope("firefox", URL, true)).is_none());
    // enable: running again.
    trust_store::update(&x.trust_file, |s| {
        s.records.get_mut(ID).unwrap().enabled = true
    })
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || matches!(
        rt.local_state(ID),
        Some(LocalState::Active { .. })
    )));
    // untrust: Found, stopped.
    trust_store::update(&x.trust_file, |s| {
        s.records.remove(ID);
    })
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || rt.local_state(ID)
        == Some(LocalState::Found)));
    assert!(open_bridge(&rt, scope("firefox", URL, true)).is_none());
}

/// G-14: a third party's `derive` runs on a fresh instance each time: the fixture's in-memory
/// counter never advances over 1 000 identical calls, while the same component as a first-party
/// plugin (one persistent instance) does; and no more than eight third parties run in one scope.
#[test]
fn g14_fresh_instance_per_call_and_the_per_scope_cap() {
    let (_x, rt) = trusted();
    let mut b = open_bridge(&rt, scope("firefox", URL, true)).expect("scope");
    let (rows, tree) = ticket_rows(&["Alice"]);
    feed(&mut b, rows.clone());
    let mut last = Vec::new();
    for i in 0..1000u32 {
        let mut r = rows[1].1.clone();
        // AP-2: a text-only change never triggers a third-party derive; an attribute change does.
        r.class = Some(Arc::from(if i % 2 == 0 {
            "ticket-row a"
        } else {
            "ticket-row b"
        }));
        r.text = Some(Arc::from(i.to_string()));
        b.upsert(1, r);
        let ops = collect(&mut b, &tree, Duration::from_secs(5));
        last = names(&ops);
        assert_eq!(last, vec![(1, "Alice#1".to_owned())], "call {i}");
    }
    assert_eq!(last.len(), 1);

    // Control: as a first-party plugin the instance persists, so the counter advances.
    let ctl = xdg();
    let fp = ctl.tmp.path().join("addons");
    mkdir(&fp);
    install(&fixture_src(), &fp, ID, |m| m);
    let d = gorca_plugin_host::package::digest_dir(&fp.join(ID)).unwrap();
    let pin = Pin {
        id: Box::leak(ID.to_owned().into_boxed_str()),
        digest: d,
    };
    let rt2 = PluginRuntime::load_with_pins(
        &PluginOptions {
            first_party_dir: Some(fp),
            ..PluginOptions::default()
        },
        &[pin],
    );
    let mut b = open_bridge(&rt2, scope("firefox", URL, true)).expect("scope");
    let (rows, tree) = ticket_rows(&["Alice"]);
    feed(&mut b, rows.clone());
    let mut seen = Vec::new();
    for i in 0..5u32 {
        let mut r = rows[1].1.clone();
        r.text = Some(Arc::from(i.to_string()));
        b.upsert(1, r);
        seen.extend(names(&collect(&mut b, &tree, Duration::from_secs(5))));
    }
    assert!(
        seen.iter().any(|(_, n)| n != "Alice#1"),
        "the control must show state: {seen:?}"
    );

    // SC-7: ten trusted packages on one host, eight run.
    let many = xdg();
    for i in 0..10 {
        let id = format!("example.many{i}");
        install_fixture(&many, &id, "http://127.0.0.1/*");
        trust(&many, &id);
    }
    let rt3 = load(&opts(&many));
    assert_eq!(rt3.ids().len(), 10);
    let b = open_bridge(&rt3, scope("firefox", URL, true)).expect("scope");
    assert_eq!(b.metas().len(), 8, "at most eight third parties per scope");
    let ids: Vec<String> = b.metas().iter().map(|m| m.name.to_string()).collect();
    assert_eq!(
        ids,
        (0..8)
            .map(|i| format!("example.many{i}"))
            .collect::<Vec<_>>(),
        "in id order"
    );
}

/// A package that does not link is `Incompatible`, not a fault (G-13, daemon side).
#[test]
fn g13_a_component_that_does_not_link_is_incompatible_with_no_strike() {
    let x = xdg();
    let dir = install_fixture(&x, ID, "http://127.0.0.1/*");
    // A valid empty component: it compiles but imports and exports nothing of the host world.
    let empty: &[u8] = &[0, 0x61, 0x73, 0x6d, 0x0d, 0, 1, 0];
    put(&dir.join("plugin.wasm"), empty);
    trust(&x, ID);
    let rt = load(&opts(&x));
    assert_eq!(state(&rt), LocalState::Incompatible);
    assert!(rt.ids().is_empty());
    assert!(open_bridge(&rt, scope("firefox", URL, true)).is_none());
}

/// A row decoded by the real AT-SPI connector path: raw node (role, name, `AccessibleId`
/// property) -> `snapshot_from_raw` (sem-atspi normalise) -> `Row::from_snapshot`, never a
/// hand-built `dom_id` (M3-1 / G-23).
fn connector_app_row(
    raw_role: u32,
    name: &str,
    accessible_id: Option<&str>,
) -> gorca_core::plugin_port::Row {
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey, PropMask};
    let raw = gorca_connector_atspi::RawAtspiNode {
        role: raw_role,
        name: (!name.is_empty()).then(|| name.to_owned()),
        accessible_id: accessible_id.map(str::to_owned),
        have: PropMask::ROLE | PropMask::NAME | PropMask::STATES,
        ..Default::default()
    };
    let key = NodeKey {
        app: AppId {
            connector: ConnectorId(1),
            serial: 1,
        },
        local: LocalId(1),
    };
    let snap = gorca_connector_atspi::snapshot_from_raw(key, &raw, std::time::Instant::now());
    gorca_core::plugin_port::Row::from_snapshot(&snap).expect("decoded row")
}

/// M3 / AP-8 / G-23: an application row's AT-SPI `AccessibleId` (read by the connector into
/// the source record's `dom_id`) matches `[[watch]] accessible-id`; the plugin derives on the
/// right row only. The rows go through the real connector decode path (`RawAtspiNode` ->
/// `snapshot_from_raw` -> `Row`), not a hand-filled `Row` (r2 SF-2 / M3-1).
#[test]
fn g23_watch_accessible_id_matches_an_application_row() {
    let x = xdg();
    install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
            .replace("class = \"ticket-row\"", "accessible-id = \"ticket-1\"")
    });
    trust(&x, "example.app");
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    assert_eq!(
        rt.local_state("example.app"),
        Some(LocalState::Active {
            digest: digest_of(&x, "example.app"),
        })
    );
    let mut app_scope = scope("gedit", URL, true);
    app_scope.doc = false;
    app_scope.url = None;
    let mut b = open_bridge(&rt, app_scope).expect("the app plugin opens on gedit");
    use gorca_model::sem::SemRole;
    // Raw AT-SPI roles: 23 = frame, 43 = push button.
    let root = connector_app_row(23, "", None);
    let matched = connector_app_row(43, "Alice", Some("ticket-1"));
    let other = connector_app_row(43, "Bob", Some("ticket-2"));
    assert_eq!(matched.role, SemRole::Button.code());
    assert_eq!(matched.dom_id.as_deref(), Some("ticket-1"));
    assert_eq!(other.dom_id.as_deref(), Some("ticket-2"));
    feed(&mut b, vec![(0, root), (1, matched), (2, other)]);
    assert_eq!(
        b.row(1).and_then(|r| r.attr("accessible-id")),
        Some("ticket-1")
    );
    let kids = Flat(
        [(0, vec![1, 2])]
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(),
    );
    let ops = collect(&mut b, &kids, Duration::from_secs(5));
    assert_eq!(names(&ops), vec![(1, "Alice#1".to_owned())]);
}

/// S2 / ADR-0032 UP-3 / SF-4: `[[input]]` and `[[pass-keys]]` are document-scope features.
/// A site plugin declaring them still makes `declares_pass` true on an Ordinary verified
/// document scope; an application plugin's declaration is inert (the app actor has no policy
/// consumer), so `declares_pass` is false and no node policy is attached in the app scope.
#[test]
fn s2_app_scope_input_policies_are_inert_and_document_scope_declares_pass() {
    let x = xdg();
    let dir = install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("manifest-version = 2", "manifest-version = 3")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
            .replace(
                "grants = [\"read-names\", \"contribute-facts\"]",
                "grants = [\"read-names\", \"contribute-facts\", \"input-policy\"]",
            )
            .replace(
                "contribute-facts = \"reason-facts\"",
                "contribute-facts = \"reason-facts\"\ninput-policy = \"reason-input-policy\"",
            )
            + "\n[[pass-keys]]\nid = 1\nchords = [\"up\", \"down\"]\n\
               [[input]]\non = \"page\"\npass-keys = 1\n"
    });
    let en = dir.join("i18n/en.msg");
    let mut text = std::fs::read_to_string(&en).unwrap();
    text.push_str("\nreason-input-policy = Keeps the page's arrow keys.\n");
    put(&en, text.as_bytes());
    trust(&x, "example.app");
    // A site plugin with the same declarations: the document-scope policy path stays live.
    let site_dir = install(&fixture_src(), &x.user_dir, "example.sitekeys", |m| {
        m.replace("example.fixture-site", "example.sitekeys")
            .replace("manifest-version = 2", "manifest-version = 3")
            .replace(
                "grants = [\"read-names\", \"contribute-facts\"]",
                "grants = [\"read-names\", \"contribute-facts\", \"input-policy\"]",
            )
            .replace(
                "contribute-facts = \"reason-facts\"",
                "contribute-facts = \"reason-facts\"\ninput-policy = \"reason-input-policy\"",
            )
            + "\n[[pass-keys]]\nid = 1\nchords = [\"up\", \"down\"]\n\
               [[input]]\non = \"page\"\npass-keys = 1\n"
    });
    let en = site_dir.join("i18n/en.msg");
    let mut text = std::fs::read_to_string(&en).unwrap();
    text.push_str("\nreason-input-policy = Keeps the page's arrow keys.\n");
    put(&en, text.as_bytes());
    trust(&x, "example.sitekeys");
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    assert_eq!(
        rt.local_state("example.app"),
        Some(LocalState::Active {
            digest: digest_of(&x, "example.app"),
        })
    );
    let mut app_scope = scope("gedit", URL, true);
    app_scope.doc = false;
    app_scope.url = None;
    assert!(
        !rt.declares_pass(&app_scope),
        "SF-4: app-scope input policies are not supported"
    );
    let doc_scope = scope("firefox-esr", URL, true);
    assert!(
        rt.declares_pass(&doc_scope),
        "document-scope T3 input policy still declares pass"
    );
    // In the app scope no policy is attached to the row either.
    let mut b = open_bridge(&rt, app_scope).expect("the app plugin opens on gedit");
    use gorca_core::plugin_port::Row;
    use gorca_model::sem::SemRole;
    let root = Row {
        role: SemRole::Generic.code(),
        ..Row::default()
    };
    let watched = Row {
        role: SemRole::Button.code(),
        name: Some(Arc::from("Alice")),
        class: Some(Arc::from("ticket-row")),
        ..Row::default()
    };
    feed(&mut b, vec![(0, root), (1, watched)]);
    assert!(b.policy_nodes().is_empty(), "no app-scope node policy");
    assert!(
        b.take_policy_dirty().is_empty(),
        "no policy change reported"
    );
}

/// S6 / RS-1: only entries that actually opened are counted (never over the per-scope cap of
/// 8), and the decayed activation history survives a reload that recreates the entry.
#[test]
fn s6_rs1_counts_only_opened_entries_and_survives_a_reload() {
    let x = xdg();
    for i in 0..10 {
        let id = format!("example.many{i}");
        let name = id.clone();
        install(&fixture_src(), &x.user_dir, &id, move |m| {
            m.replace("example.fixture-site", &name).replace(
                "min-gorca = \"0.12.0\"",
                "memory-mib = 1\nmin-gorca = \"0.12.0\"",
            )
        });
        trust(&x, &id);
    }
    let rt = load(&opts(&x));
    let before = rt.residency_plan();
    assert!(before.resident.is_empty(), "never activated: on demand");
    assert_eq!(before.on_demand.len(), 10);
    let b = open_bridge(&rt, scope("firefox", URL, true)).expect("scope");
    assert_eq!(b.metas().len(), 8, "SC-7 cap");
    let after = rt.residency_plan();
    assert_eq!(
        after.resident,
        (0..8)
            .map(|i| format!("example.many{i}"))
            .collect::<Vec<_>>(),
        "the eight opened entries are counted and ordered before the over-cap two"
    );
    assert_eq!(
        after.on_demand,
        vec!["example.many8".to_owned(), "example.many9".to_owned()],
        "over-cap entries never opened and are never resident"
    );
    // Recreate the entries: untrust all and reload (entries gone), then trust again and reload.
    for i in 0..10 {
        trust_store::update(&x.trust_file, |s| {
            s.records.remove(&format!("example.many{i}"));
        })
        .unwrap();
    }
    rt.reload_now();
    assert!(!rt.ids().iter().any(|id| id.starts_with("example.many")));
    for i in 0..10 {
        trust(&x, &format!("example.many{i}"));
    }
    rt.reload_now();
    let reloaded = rt.residency_plan();
    assert_eq!(
        reloaded.resident,
        (0..8)
            .map(|i| format!("example.many{i}"))
            .collect::<Vec<_>>(),
        "decayed activation history is kept across entry reloads"
    );
    assert_eq!(
        reloaded.on_demand,
        vec!["example.many8".to_owned(), "example.many9".to_owned()],
        "the over-cap entries stay unused"
    );
}

/// G-22 (AS-1/AS-2; annotation r2 SF-2): synthetic per-peer scope fixture (not two live
/// processes; the cross-bus peer boundary itself is tested in the connector fake-app suite).
/// A plugin naming one executable receives only that peer's scope; naming both yields two
/// independent scopes, one per peer, and each bridge derives only from rows fed to its scope.
#[test]
fn g22_each_application_peer_gets_its_own_scope() {
    let x = xdg();
    for (id, apps) in [
        ("example.first", "\"gedit\""),
        ("example.both", "\"gedit\", \"gedit-helper\""),
    ] {
        install(&fixture_src(), &x.user_dir, id, move |m| {
            m.replace("example.fixture-site", id)
                .replace("world = \"site\"", "world = \"app-module\"")
                .replace(
                    "urls = [\"http://127.0.0.1/*\"]",
                    &format!("apps = [{apps}]"),
                )
        });
        trust(&x, id);
    }
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    let peer_scope = |name: &str| {
        let mut s = scope(name, URL, true);
        s.doc = false;
        s.url = None;
        s
    };
    let mut first = open_bridge(&rt, peer_scope("gedit")).expect("the first peer matches");
    let metas1: Vec<String> = first.metas().iter().map(|m| m.name.to_string()).collect();
    assert_eq!(metas1, vec!["example.both", "example.first"]);
    // The second peer is a different executable: only the plugin naming both receives it,
    // through its own scope/runner (not the first peer's).
    let mut second = open_bridge(&rt, peer_scope("gedit-helper")).expect("the second peer matches");
    let names2: Vec<String> = second.metas().iter().map(|m| m.name.to_string()).collect();
    assert_eq!(names2, vec!["example.both"]);
    // Rows fed to one peer's bridge derive only there; the other bridge never sees them.
    let (rows1, tree1) = ticket_rows(&["Alice"]);
    feed(&mut first, rows1);
    let ops1 = collect(&mut first, &tree1, Duration::from_secs(5));
    assert!(
        names(&ops1).iter().any(|(_, n)| n == "Alice#1"),
        "first peer derives its own row: {ops1:?}"
    );
    let (rows2, tree2) = ticket_rows(&["Bob"]);
    feed(&mut second, rows2);
    let ops2 = collect(&mut second, &tree2, Duration::from_secs(5));
    let n2 = names(&ops2);
    assert!(
        n2.iter().any(|(_, n)| n == "Bob#1"),
        "second peer derives its own row: {ops2:?}"
    );
    assert!(
        n2.iter().all(|(_, n)| n != "Alice#1"),
        "second peer never receives the first peer's row"
    );
    // No cross-peer rows: the first plugin's scope is the gedit peer only.
    assert!(open_bridge(&rt, peer_scope("other-app")).is_none());
}

/// G-28 / AP-3 / M1 in the real runtime: a terminal scope never opens a third-party app
/// plugin, and once the terminal row arrives no third-party fact survives (a fact produced
/// before it is retracted, an in-flight reply is dropped); a later change schedules no
/// third-party work. The deterministic in-flight ordering is covered by the core bridge test
/// `ap3_an_in_flight_third_party_reply_is_dropped_after_a_terminal`.
#[test]
fn g28_a_terminal_application_scope_keeps_third_party_plugins_off() {
    let x = xdg();
    install(&fixture_src(), &x.user_dir, "example.app", |m| {
        m.replace("example.fixture-site", "example.app")
            .replace("world = \"site\"", "world = \"app-module\"")
            .replace("urls = [\"http://127.0.0.1/*\"]", "apps = [\"gedit\"]")
    });
    trust(&x, "example.app");
    let mut o = opts(&x);
    o.first_party_dir = Some(dist());
    let rt = load(&o);
    let mut app_scope = scope("gedit", URL, true);
    app_scope.doc = false;
    app_scope.url = None;
    let mut terminal_scope = app_scope.clone();
    terminal_scope.has_terminal = true;
    assert!(
        open_bridge(&rt, terminal_scope).is_none(),
        "G-28: a scope with a terminal classifies Unknown for T3"
    );
    let mut b = open_bridge(&rt, app_scope).expect("the app scope opens");
    use gorca_core::plugin_port::Row;
    use gorca_model::sem::SemRole;
    let root = Row {
        role: SemRole::Generic.code(),
        ..Row::default()
    };
    let watched = Row {
        role: SemRole::Button.code(),
        name: Some(Arc::from("Alice")),
        class: Some(Arc::from("ticket-row")),
        ..Row::default()
    };
    let tree = Flat([(0, vec![1])].into_iter().collect());
    feed(&mut b, vec![(0, root), (1, watched.clone())]);
    b.begin_turn();
    b.background(&tree);
    // A fast worker may already have replied before the terminal row arrives; take those
    // pre-terminal operations so the assertions below cover only the post-terminal latch.
    let _pre_terminal = b.take_ops();
    let terminal = Row {
        role: SemRole::Terminal.code(),
        name: Some(Arc::from("Terminal")),
        ..Row::default()
    };
    b.upsert(2, terminal);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(
        !ops.iter().any(|o| matches!(o, FactOp::Patch { .. })),
        "no third-party fact from the terminal scope: {ops:?}"
    );
    let mut changed = watched;
    changed.class = Some(Arc::from("ticket-row changed"));
    b.upsert(1, changed);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(
        !ops.iter().any(|o| matches!(o, FactOp::Patch { .. })),
        "no third-party fact after the terminal: {ops:?}"
    );
    assert_eq!(b.live_len(), 0);
}
