// SPDX-License-Identifier: GPL-3.0-or-later
//! The plugin runtime end to end below the browser: the real first-party Telegram plugin
//! (`plugins/telegram-web`, a wasm32-wasip2 component) loaded through the pin list, matched to a
//! verified document scope, driven through the core's `PluginBridge`, and its facts checked.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

mod util;

use gorca_core::plugin_port::{FactOp, PluginBridge, PluginService, Row, ScopeSpec, Tree};
use gorca_daemon::plugins::{PluginOptions, PluginRuntime, parse_pins};
use gorca_model::sem::SemRole;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Build the first-party plugins once (the script is incremental).
fn dist() -> PathBuf {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let st = Command::new(root().join("tools/build-plugins.sh"))
            .status()
            .expect("run tools/build-plugins.sh");
        assert!(st.success(), "plugin build failed");
    });
    root().join("plugins/dist")
}

fn pins() -> Vec<gorca_plugin_host::package::Pin> {
    parse_pins(&std::fs::read_to_string(root().join("plugins/pins.txt")).unwrap())
}

fn runtime(extra: PluginOptions) -> Arc<PluginRuntime> {
    let opts = PluginOptions {
        first_party_dir: Some(dist()),
        ..extra
    };
    PluginRuntime::load_with_pins(&opts, &pins())
}

/// The test umask may leave group-writable modes; a package must not be (ADR-0031 PK-4).
fn normalize(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let m = std::fs::symlink_metadata(p).unwrap();
    if m.is_dir() {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        for e in std::fs::read_dir(p).unwrap() {
            normalize(&e.unwrap().path());
        }
    } else if m.is_file() {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
    normalize(to);
}

fn scope(app: &str, url: &str, verified: bool) -> ScopeSpec {
    ScopeSpec {
        app: Arc::from(app),
        url: Some(Arc::from(url)),
        engine: 1,
        verified,
        doc: true,
        generation: 0,
        evidence: if verified {
            match app.strip_prefix("snap:") {
                Some(n) => gorca_model::IdentityEvidence::Snap(n.into()),
                None => match app.strip_prefix("flatpak:") {
                    Some(i) => gorca_model::IdentityEvidence::Flatpak(i.into()),
                    None => gorca_model::IdentityEvidence::Exe {
                        name: app.into(),
                        path: "".into(),
                    },
                },
            }
        } else {
            gorca_model::IdentityEvidence::Unknown
        },
        same_uid: verified,
        has_terminal: false,
    }
}

struct Flat(HashMap<u32, Vec<u32>>);

impl Tree for Flat {
    fn parent(&self, n: u32) -> Option<u32> {
        self.0.iter().find(|(_, c)| c.contains(&n)).map(|(p, _)| *p)
    }
    fn children(&self, n: u32) -> Vec<u32> {
        self.0.get(&n).cloned().unwrap_or_default()
    }
}

/// A node of a fixture: (index, parent, tag, class, text).
type N = (u32, Option<u32>, &'static str, &'static str, &'static str);

fn rows(nodes: &[N]) -> (Vec<(u32, Row)>, Flat) {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut out = Vec::new();
    for (i, p, tag, class, text) in nodes {
        if let Some(p) = p {
            kids.entry(*p).or_default().push(*i);
        }
        let leaf = !text.is_empty();
        out.push((
            *i,
            Row {
                role: if leaf {
                    SemRole::StaticText.code()
                } else {
                    SemRole::Generic.code()
                },
                name: leaf.then(|| Arc::from(*text)),
                tag: (!tag.is_empty()).then(|| Arc::from(*tag)),
                class: (!class.is_empty()).then(|| Arc::from(*class)),
                ..Row::default()
            },
        ));
    }
    (out, Flat(kids))
}

/// Web A: `div.ListItem-button` with initials, title, time, preview and badge.
const CHAT_A: &[N] = &[
    (0, None, "div", "", ""),
    (1, Some(0), "div", "ListItem-button", ""),
    (2, Some(1), "div", "status", ""),
    (3, Some(2), "div", "Avatar", ""),
    (4, Some(3), "", "", "AL"),
    (5, Some(1), "div", "info", ""),
    (6, Some(5), "div", "title", ""),
    (7, Some(6), "h3", "fullName", ""),
    (8, Some(7), "", "", "Alice"),
    (9, Some(5), "span", "time", ""),
    (10, Some(9), "", "", "15:00"),
    (11, Some(5), "div", "last-message", ""),
    (12, Some(11), "", "", "see you soon"),
    (13, Some(5), "div", "ChatBadge unread", ""),
    (14, Some(13), "", "", "1"),
];

/// Web A as read from the live Firefox ESR tree (2026-10-25): the row is a link, the badge has
/// only hashed CSS-module classes, text sits in run leaves, the preview has a sender and a colon.
const CHAT_A_LIVE: &[N] = &[
    (0, None, "div", "", ""),
    (1, Some(0), "a", "ListItem-button", ""),
    (
        2,
        Some(1),
        "div",
        "Avatar size-large peer-color-0 no-photo",
        "",
    ),
    (3, Some(2), "div", "inner", ""),
    (4, Some(3), "div", "letters", "Q"),
    (5, Some(1), "button", "fullName _8IVW0azL", ""),
    (6, Some(5), "", "", "Q148"),
    (7, Some(1), "div", "time", ""),
    (8, Some(7), "", "", "22:28"),
    (
        9,
        Some(1),
        "div",
        "last-message shared-canvas-container",
        "",
    ),
    (10, Some(9), "div", "sender-name", ""),
    (11, Some(10), "", "", "Алексей"),
    (12, Some(9), "div", "colon", ""),
    (13, Some(12), "", "", ":"),
    (14, Some(9), "div", "last-message-summary", ""),
    (15, Some(14), "", "", "see you soon"),
    (16, Some(1), "div", "NT-X2xr9 yf73Yld8 npoDLolY", ""),
    (17, Some(16), "", "", "529"),
];

/// Web K: `a.chatlist-chat` whose avatar label doubles the title.
const CHAT_K: &[N] = &[
    (0, None, "ul", "", ""),
    (1, Some(0), "a", "chatlist-chat chatlist-chat-bigger", ""),
    (2, Some(1), "div", "dialog-avatar", ""),
    (3, Some(2), "", "", "Alice"),
    (4, Some(1), "div", "user-caption", ""),
    (5, Some(4), "p", "dialog-title", ""),
    (6, Some(5), "span", "peer-title", ""),
    (7, Some(6), "", "", "Alice"),
    (8, Some(5), "span", "message-time", ""),
    (9, Some(8), "", "", "15:00"),
    (10, Some(4), "span", "user-last-message", ""),
    (11, Some(10), "", "", "see you soon"),
];

/// Web K in Chromium: the inline spans are gone, title, time and preview are bare text leaves.
const CHAT_K_CHROMIUM: &[N] = &[
    (0, None, "ul", "", ""),
    (
        1,
        Some(0),
        "a",
        "chatlist-chat chatlist-chat-bigger row-big",
        "",
    ),
    (2, Some(1), "div", "dialog-avatar", "Alice"),
    (3, Some(1), "", "", "Alice"),
    (4, Some(1), "", "", "15:00"),
    (5, Some(1), "", "", "see you soon"),
    (
        6,
        Some(1),
        "div",
        "dialog-subtitle-badge badge badge-24 unread",
        "",
    ),
    (7, Some(6), "", "", "1"),
];

const MESSAGE_A: &[N] = &[
    (0, None, "div", "", ""),
    (1, Some(0), "div", "Message message-list-item", ""),
    (2, Some(1), "div", "message-content", ""),
    (3, Some(2), "", "", "hello there"),
];

fn feed(b: &mut PluginBridge, nodes: &[N]) -> Flat {
    let (rs, tree) = rows(nodes);
    for (i, r) in rs {
        b.upsert(i, r);
    }
    tree
}

fn names(ops: &[FactOp]) -> Vec<(u32, String)> {
    ops.iter()
        .filter_map(|o| match o {
            FactOp::Patch {
                node,
                write: gorca_fuse::Write::Val(gorca_fuse::Val::Name(n)),
                ..
            } => Some((*node, n.to_string())),
            FactOp::Inferred {
                node,
                write: gorca_fuse::Write::Val(gorca_fuse::Val::Name(n)),
                ..
            } => Some((*node, n.to_string())),
            _ => None,
        })
        .collect()
}

/// Run the bridge until it has operations or `limit` passes.
fn collect(b: &mut PluginBridge, tree: &Flat, limit: Duration) -> Vec<FactOp> {
    let end = Instant::now() + limit;
    let mut ops = Vec::new();
    while Instant::now() < end {
        b.begin_turn();
        b.background(tree);
        ops.extend(b.take_ops());
        if !ops.is_empty() && !b.has_work() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    ops
}

fn open_bridge(rt: &Arc<PluginRuntime>, s: ScopeSpec) -> Option<PluginBridge> {
    let runner = rt.open(&s, Arc::new(|| {}))?;
    Some(PluginBridge::new(runner, rt.governor(), s))
}

#[test]
fn the_real_plugin_names_a_web_a_chat_row_without_initials_and_says_unread() {
    let rt = runtime(PluginOptions::default());
    assert!(rt.ids().contains(&"gorca.telegram-web".to_owned()));
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let tree = feed(&mut b, CHAT_A);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert_eq!(
        names(&ops),
        vec![(1, "Alice, 1 unread, see you soon, 15:00".to_owned())],
        "{ops:?}"
    );
    // First party: an S1 patch, plain (T0).
    assert!(matches!(ops[0], FactOp::Patch { .. }));
}

#[test]
fn the_live_web_a_row_with_a_hashed_badge_class_gets_its_unread_count() {
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#728451375", true),
    )
    .expect("scope");
    let tree = feed(&mut b, CHAT_A_LIVE);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert_eq!(
        names(&ops),
        vec![(
            1,
            "Q148, 529 unread, Алексей: see you soon, 22:28".to_owned()
        )],
        "{ops:?}"
    );
}

#[test]
fn web_k_in_chromium_is_named_from_its_bare_text_leaves() {
    let rt = runtime(PluginOptions::default());
    let mut b =
        open_bridge(&rt, scope("chromium", "https://web.telegram.org/k/", true)).expect("scope");
    let tree = feed(&mut b, CHAT_K_CHROMIUM);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert_eq!(
        names(&ops),
        vec![(1, "Alice, 1 unread, see you soon, 15:00".to_owned())],
        "{ops:?}"
    );
}

#[test]
fn web_k_name_is_not_doubled_and_web_a_messages_get_the_listitem_role() {
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("chromium", "https://web.telegram.org/k/#@x", true),
    )
    .expect("scope");
    let tree = feed(&mut b, CHAT_K);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert_eq!(
        names(&ops),
        vec![(1, "Alice, see you soon, 15:00".to_owned())]
    );
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/", true),
    )
    .expect("scope");
    let tree = feed(&mut b, MESSAGE_A);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(
        ops.iter().any(|o| matches!(
            o,
            FactOp::Patch {
                node: 1,
                write: gorca_fuse::Write::Val(gorca_fuse::Val::Role(SemRole::ListItem)),
                ..
            }
        )),
        "{ops:?}"
    );
}

#[test]
fn a_change_of_the_badge_rederives_once_and_an_unrelated_row_does_not() {
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/", true),
    )
    .expect("scope");
    let tree = feed(&mut b, CHAT_A);
    let _ = collect(&mut b, &tree, Duration::from_secs(5));
    let before = b.stats().background_jobs;
    // The badge text changes: the plugin read it, so one more derivation.
    b.begin_turn();
    b.upsert(
        14,
        Row {
            role: SemRole::StaticText.code(),
            name: Some(Arc::from("2")),
            ..Row::default()
        },
    );
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(
        names(&ops)
            .iter()
            .any(|(_, n)| n == "Alice, 2 unread, see you soon, 15:00"),
        "{ops:?}"
    );
    assert_eq!(b.stats().background_jobs, before + 1);
    // Nothing changed: no job.
    let jobs = b.stats().background_jobs;
    let _ = collect(&mut b, &tree, Duration::from_millis(30));
    assert_eq!(b.stats().background_jobs, jobs);
}

#[test]
fn an_unverified_identity_or_another_site_gets_no_plugin() {
    let rt = runtime(PluginOptions::default());
    // A self-reported name is not evidence: the URL-scoped first-party plugin is refused.
    assert!(
        open_bridge(
            &rt,
            scope("firefox-esr", "https://web.telegram.org/a/", false)
        )
        .is_none()
    );
    // The evil-suffix host and another site.
    assert!(
        open_bridge(
            &rt,
            scope("firefox-esr", "https://web.telegram.org.evil.com/a/", true)
        )
        .is_none()
    );
    assert!(open_bridge(&rt, scope("firefox-esr", "https://example.org/a/", true)).is_none());
    // An application that is not a listed browser.
    assert!(open_bridge(&rt, scope("gedit", "https://web.telegram.org/a/", true)).is_none());
    // A flatpak sandbox is named by its id and never verified.
    assert!(
        open_bridge(
            &rt,
            scope(
                "flatpak:org.mozilla.firefox",
                "https://web.telegram.org/a/",
                false
            )
        )
        .is_none()
    );
}

#[test]
fn a_tampered_first_party_package_is_refused_and_a_trusted_copy_is_tainted() {
    // Tamper: change one byte of the component in a copy of the dist directory.
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("gorca.telegram-web");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::copy(
        dist().join("gorca.telegram-web/manifest.toml"),
        pkg.join("manifest.toml"),
    )
    .unwrap();
    let mut wasm = std::fs::read(dist().join("gorca.telegram-web/plugin.wasm")).unwrap();
    let last = wasm.len() - 1;
    wasm[last] ^= 1;
    std::fs::write(pkg.join("plugin.wasm"), &wasm).unwrap();
    normalize(&pkg);
    let rt = PluginRuntime::load_with_pins(
        &PluginOptions {
            first_party_dir: Some(tmp.path().to_path_buf()),
            ..PluginOptions::default()
        },
        &pins(),
    );
    assert!(
        rt.ids().is_empty(),
        "a hash mismatch is refused, never demoted"
    );

    // The same component under another id is a third party: refused until the user trusts it,
    // then its patch is S1 but tainted (T3).
    let x = util::xdg();
    util::install(
        &dist().join("gorca.telegram-web"),
        &x.user_dir,
        "example.telegram",
        |m| util::telegram_third_party(&m, "example.telegram"),
    );
    let o = PluginOptions {
        user_dir: Some(x.user_dir.clone()),
        trust_file: Some(x.trust_file.clone()),
        ..PluginOptions::default()
    };
    let refused = PluginRuntime::load_with_pins(&o, &pins());
    assert!(
        refused.ids().is_empty(),
        "untrusted third-party code must not load"
    );
    util::trust(&x, "example.telegram");
    let rt = PluginRuntime::load_with_pins(&o, &pins());
    assert_eq!(rt.ids(), vec!["example.telegram".to_owned()]);
    // Verified identity, but third party and URL scoped.
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/", true),
    )
    .expect("scope");
    let tree = feed(&mut b, CHAT_A);
    let ops = collect(&mut b, &tree, Duration::from_secs(5));
    assert!(
        ops.iter().any(|o| matches!(o, FactOp::Patch { .. })),
        "a user-trusted plugin's patch is S1: {ops:?}"
    );
    assert!(
        ops.iter().all(|o| match o {
            FactOp::Patch { taint, .. } => *taint == gorca_model::sem::TrustTier::T3Untrusted,
            _ => true,
        }),
        "but tainted: {ops:?}"
    );
    // And an unverified identity gets no third party at all.
    assert!(
        open_bridge(
            &rt,
            scope("firefox-esr", "https://web.telegram.org/a/", false)
        )
        .is_none()
    );
}

#[test]
fn a_first_party_pin_covers_every_file_of_the_package() {
    let id = "gorca.telegram-web";
    let load = |tweak: &dyn Fn(&std::path::Path)| {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join(id);
        copy_dir(&dist().join(id), &pkg);
        tweak(&pkg);
        PluginRuntime::load_with_pins(
            &PluginOptions {
                first_party_dir: Some(tmp.path().to_path_buf()),
                ..PluginOptions::default()
            },
            &pins(),
        )
        .ids()
    };
    assert_eq!(
        load(&|_| {}),
        vec![id.to_owned()],
        "control: untouched loads"
    );
    for rel in ["manifest.toml", "plugin.wasm", "i18n/en.msg", "i18n/ru.msg"] {
        let tweak = |pkg: &std::path::Path| {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(pkg.join(rel))
                .unwrap();
            f.write_all(b"\n").unwrap();
        };
        assert!(load(&tweak).is_empty(), "{rel} is pinned");
    }
    assert!(
        load(&|pkg| std::fs::write(pkg.join("README"), b"x").unwrap()).is_empty(),
        "a file added to the package changes the digest"
    );
    assert!(
        load(&|pkg| std::fs::write(pkg.join("extra.bin"), b"x").unwrap()).is_empty(),
        "an entry outside the closed layout is refused"
    );
}

#[test]
fn a_manifest_v1_package_is_refused() {
    let id = "gorca.telegram-web";
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join(id);
    copy_dir(&dist().join(id), &pkg);
    let m = std::fs::read_to_string(pkg.join("manifest.toml")).unwrap();
    std::fs::write(
        pkg.join("manifest.toml"),
        m.replace("manifest-version = 3\n", ""),
    )
    .unwrap();
    let rt = PluginRuntime::load_with_pins(
        &PluginOptions {
            first_party_dir: Some(tmp.path().to_path_buf()),
            ..PluginOptions::default()
        },
        &pins(),
    );
    assert!(rt.ids().is_empty(), "v1 is refused with no shim");
}

#[test]
fn an_untrusted_package_is_not_loaded() {
    let user = tempfile::tempdir().unwrap();
    let pkg = user.path().join("example.third");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("manifest.toml"),
        "manifest-version = 2\n[plugin]\nid = \"example.third\"\nname = \"Third\"\nversion = \"1.0.0\"\n\
         author = \"Jane\"\nworld = \"app-module\"\nmin-gorca = \"0.12.0\"\n\
         [match]\napps = [\"firefox-esr\"]\n",
    )
    .unwrap();
    std::fs::write(pkg.join("plugin.wasm"), b"\0asm").unwrap();
    let rt = PluginRuntime::load_with_pins(
        &PluginOptions {
            first_party_dir: Some(dist()),
            user_dir: Some(user.path().to_path_buf()),
            ..PluginOptions::default()
        },
        &pins(),
    );
    // First party keeps working; the user directory contributes nothing.
    assert_eq!(rt.ids(), vec!["gorca.telegram-web".to_owned()]);
}

/// Probe (ignored): feed a live document dump (`GORCA_LIVE_TREE=<json>`, a list of
/// `{i, p, role, name, cls, tag, nch}` in document order) through the real plugin and print what
/// comes back and every fault. The dump is made with an AT-SPI script (see the diagnosis report).
#[test]
#[ignore = "needs GORCA_LIVE_TREE"]
fn live_tree_probe() {
    let Some(path) = std::env::var_os("GORCA_LIVE_TREE") else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_test_writer()
        .try_init();
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let limit = std::env::var("GORCA_LIVE_LIMIT")
        .ok()
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let list: Vec<_> = v.as_array().unwrap().iter().take(limit).collect();
    let mut nodes: Vec<N> = Vec::new();
    let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
    for x in &list {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        let name = x["name"].as_str().unwrap_or("");
        nodes.push((
            i,
            (p >= 0).then_some(p as u32),
            leak(x["tag"].as_str().unwrap_or("")),
            leak(x["cls"].as_str().unwrap_or("")),
            leak(name),
        ));
    }
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let tree = feed(&mut b, &nodes);
    let ops = collect(&mut b, &tree, Duration::from_secs(20));
    for (n, s) in names(&ops) {
        println!("name {n}: {s}");
    }
    let mut per: std::collections::BTreeMap<u32, usize> = std::collections::BTreeMap::new();
    for (n, _) in names(&ops) {
        *per.entry(n).or_default() += 1;
    }
    println!("ops per node {per:?}");
    println!("ops {} stats {:?}", ops.len(), b.stats());
}

/// A busy Web A chat list: 90 rows with long Cyrillic previews, derived in background batches.
/// One call must never be asked for more than its grant can pay (Watchdog) nor for more fact
/// text than a call may return (Malformed); every row gets its name, once.
#[test]
fn a_long_busy_chat_list_derives_without_faults_and_without_duplicate_facts() {
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let long: &'static str = Box::leak(
        "Привет, это очень длинное сообщение о ничём. "
            .repeat(14)
            .into_boxed_str(),
    );
    let mut nodes: Vec<N> = vec![(0, None, "div", "", "")];
    let rows_n = 90u32;
    for r in 0..rows_n {
        let base = 1 + r * 8;
        nodes.push((base, Some(0), "a", "ListItem-button", ""));
        nodes.push((base + 1, Some(base), "button", "fullName", ""));
        nodes.push((
            base + 2,
            Some(base + 1),
            "",
            "",
            Box::leak(format!("Чат номер {r}").into_boxed_str()),
        ));
        nodes.push((base + 3, Some(base), "div", "time", ""));
        nodes.push((base + 4, Some(base + 3), "", "", "22:28"));
        nodes.push((base + 5, Some(base), "div", "last-message", ""));
        nodes.push((base + 6, Some(base + 5), "", "", long));
        nodes.push((base + 7, Some(base), "div", "NT-X2xr9 yf73Yld8", ""));
    }
    let tree = feed(&mut b, &nodes);
    let ops = collect(&mut b, &tree, Duration::from_secs(20));
    let got = names(&ops);
    let mut per: HashMap<u32, usize> = HashMap::new();
    for (n, _) in &got {
        *per.entry(*n).or_default() += 1;
    }
    assert_eq!(
        per.len(),
        rows_n as usize,
        "every row is named: {:?}",
        b.stats()
    );
    assert!(per.values().all(|c| *c == 1), "one fact per row: {per:?}");
}

/// The rows the real document source delivered for the live Telegram Web A in Firefox ESR
/// (2026-10-26, text anonymised; made by `live_document.rs`, which reads the real browser): three
/// chat rows (`a.ListItem-button` with role link, a `h3.fullName` button, hashed badge classes,
/// text runs as separate leaves) and two messages. A fixture of the wrong panel cannot pass here:
/// the plugin must name every chat row and give every message the article role.
#[test]
fn the_rows_the_real_source_delivered_for_live_web_a_are_named_and_the_messages_are_list_items() {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root().join("tests/fixtures/web/telegram-a-live.json")).unwrap(),
    )
    .unwrap();
    let list = v.as_array().unwrap();
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let arc = |s: &str| (!s.is_empty()).then(|| Arc::<str>::from(s));
    for x in list {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        if p >= 0 {
            kids.entry(p as u32).or_default().push(i);
        }
        b.upsert(
            i,
            Row {
                role: x["role"].as_u64().unwrap() as u16,
                name: arc(x["name"].as_str().unwrap()),
                text: arc(x["text"].as_str().unwrap()),
                tag: arc(x["tag"].as_str().unwrap()),
                class: arc(x["class"].as_str().unwrap()),
                ..Row::default()
            },
        );
    }
    let tree = Flat(kids);
    let ops = collect(&mut b, &tree, Duration::from_secs(10));
    let got = names(&ops);
    let chat_rows: Vec<u32> = list
        .iter()
        .filter(|x| {
            x["class"]
                .as_str()
                .unwrap()
                .split_whitespace()
                .any(|t| t == "ListItem-button")
        })
        .map(|x| x["i"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(chat_rows.len(), 3);
    for r in &chat_rows {
        let n = got
            .iter()
            .find(|(n, _)| n == r)
            .unwrap_or_else(|| panic!("chat row {r} has no name: {ops:?}"));
        assert!(
            n.1.contains(", "),
            "a computed name, not the raw one: {}",
            n.1
        );
    }
    // The first row has the hashed-class badge "9K".
    assert!(
        got.iter()
            .any(|(n, s)| *n == chat_rows[0] && s.contains("9K unread")),
        "{got:?}"
    );
    let articles = ops
        .iter()
        .filter(|o| {
            matches!(
                o,
                FactOp::Patch {
                    write: gorca_fuse::Write::Val(gorca_fuse::Val::Role(SemRole::ListItem)),
                    ..
                }
            )
        })
        .count();
    assert_eq!(articles, 2, "{ops:?}");
}

/// The open chat of Web A as the real document source delivered it (Firefox ESR, 2026-10-26, text
/// anonymised; `live_document.rs` with `GORCA_DUMP_CHAT`): `div.messages-layout` holds the header
/// title (`h3.fullName`, role button) and the `MessageList`, whose direct children are the
/// `sticky-date` separators and the `Message` items. The message list is a list, each message a
/// list item (outgoing ones described), the title a level-1 heading, each date separator a
/// level-2 heading, and a synthetic unread divider is one too.
#[test]
fn the_open_chat_gets_a_message_list_headings_and_described_own_messages() {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root().join("tests/fixtures/web/telegram-a-open-chat.json")).unwrap(),
    )
    .unwrap();
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let arc = |s: &str| (!s.is_empty()).then(|| Arc::<str>::from(s));
    let mut class_of: HashMap<u32, String> = HashMap::new();
    let mut list_node = 0;
    let mut area_node = 0;
    for x in v.as_array().unwrap() {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        if p >= 0 {
            kids.entry(p as u32).or_default().push(i);
        }
        let class = x["class"].as_str().unwrap();
        if class.split_whitespace().any(|t| t == "MessageList") {
            list_node = i;
            area_node = p as u32;
        }
        class_of.insert(i, class.to_owned());
        b.upsert(
            i,
            Row {
                role: x["role"].as_u64().unwrap() as u16,
                name: arc(x["name"].as_str().unwrap()),
                text: arc(x["text"].as_str().unwrap()),
                tag: arc(x["tag"].as_str().unwrap()),
                class: arc(class),
                ..Row::default()
            },
        );
    }
    // A divider the dump did not have (no unread messages in that chat): a child of the list.
    let divider = 100_000;
    kids.entry(list_node).or_default().push(divider);
    class_of.insert(divider, "unread-divider".to_owned());
    b.upsert(
        divider,
        Row {
            role: SemRole::Generic.code(),
            tag: arc("div"),
            class: arc("unread-divider"),
            ..Row::default()
        },
    );
    let ops = collect(&mut b, &Flat(kids), Duration::from_secs(10));
    let with_class = |c: &str| -> Vec<u32> {
        let mut v: Vec<u32> = class_of
            .iter()
            .filter(|(_, k)| k.split_whitespace().any(|t| t == c))
            .map(|(i, _)| *i)
            .collect();
        v.sort_unstable();
        v
    };
    let patches = |n: u32, pick: fn(&gorca_fuse::Val) -> Option<String>| -> Vec<String> {
        ops.iter()
            .filter_map(|o| match o {
                FactOp::Patch {
                    node,
                    write: gorca_fuse::Write::Val(v),
                    ..
                } if *node == n => pick(v),
                _ => None,
            })
            .collect()
    };
    let role = |v: &gorca_fuse::Val| match v {
        gorca_fuse::Val::Role(r) => Some(format!("{r:?}")),
        _ => None,
    };
    let level = |v: &gorca_fuse::Val| match v {
        gorca_fuse::Val::Level(l) => Some(l.to_string()),
        _ => None,
    };
    let desc = |v: &gorca_fuse::Val| match v {
        gorca_fuse::Val::Description(d) => Some(d.to_string()),
        _ => None,
    };
    let name = |v: &gorca_fuse::Val| match v {
        gorca_fuse::Val::Name(d) => Some(d.to_string()),
        _ => None,
    };
    assert_eq!(patches(list_node, role), vec!["List"], "{ops:?}");
    assert!(
        patches(list_node, name).iter().any(|n| !n.is_empty()),
        "the list is named from the catalog: {ops:?}"
    );
    let messages = with_class("Message");
    assert!(messages.len() >= 5, "{}", messages.len());
    let mut own = 0;
    for m in &messages {
        assert_eq!(patches(*m, role), vec!["ListItem"], "message {m}");
        let is_own = class_of[m].split_whitespace().any(|t| t == "own");
        let d = patches(*m, desc);
        assert_eq!(d.len(), usize::from(is_own), "message {m}: {d:?}");
        own += usize::from(is_own);
    }
    assert!(own >= 1, "the dump has outgoing messages");
    // The title is the only `fullName` outside a chat-list row in this document.
    let header = with_class("fullName");
    assert_eq!(header.len(), 1);
    assert_eq!(patches(header[0], role), vec!["Heading"]);
    assert_eq!(patches(header[0], level), vec!["1"]);
    for d in with_class("sticky-date") {
        assert_eq!(patches(d, role), vec!["Heading"], "date separator {d}");
        assert_eq!(patches(d, level), vec!["2"]);
    }
    // Landmarks, by structure: the message area (the list's parent) and the composer, each with
    // a catalog name. The chat list gets none (see the chat-list test).
    for (what, n, r) in [
        ("message area", area_node, "Region"),
        ("composer", with_class("Composer")[0], "Region"),
    ] {
        assert_eq!(patches(n, role), vec![r], "{what}");
        assert!(
            patches(n, name).iter().any(|s| !s.is_empty()),
            "{what} is named: {ops:?}"
        );
    }
    assert_eq!(patches(divider, role), vec!["Heading"]);
    assert_eq!(patches(divider, level), vec!["2"]);
}

/// The chat list of Web A as the real source delivered it (2026-10-26, anonymised;
/// `GORCA_DUMP_LIST`): the plugin names the rows and changes nothing else about the list. The
/// list container, its parent and the row wrappers get no role (no list, no list item, no
/// navigation landmark), and the links keep their role and behaviour (owner decision: the chat
/// list stays as the browser exposes it, so Enter, quick navigation and focus mode are the
/// core's, untouched).
#[test]
fn the_chat_list_gets_names_only_and_no_list_or_landmark_structure() {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root().join("tests/fixtures/web/telegram-a-chat-list.json")).unwrap(),
    )
    .unwrap();
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let arc = |s: &str| (!s.is_empty()).then(|| Arc::<str>::from(s));
    let mut class_of: HashMap<u32, String> = HashMap::new();
    let mut parent_of: HashMap<u32, u32> = HashMap::new();
    for x in v.as_array().unwrap() {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        if p >= 0 {
            kids.entry(p as u32).or_default().push(i);
            parent_of.insert(i, p as u32);
        }
        let class = x["class"].as_str().unwrap();
        class_of.insert(i, class.to_owned());
        b.upsert(
            i,
            Row {
                role: x["role"].as_u64().unwrap() as u16,
                name: arc(x["name"].as_str().unwrap()),
                text: arc(x["text"].as_str().unwrap()),
                tag: arc(x["tag"].as_str().unwrap()),
                class: arc(class),
                ..Row::default()
            },
        );
    }
    let ops = collect(&mut b, &Flat(kids), Duration::from_secs(10));
    let with_class = |c: &str| -> Vec<u32> {
        let mut v: Vec<u32> = class_of
            .iter()
            .filter(|(_, k)| k.split_whitespace().any(|t| t == c))
            .map(|(i, _)| *i)
            .collect();
        v.sort_unstable();
        v
    };
    let roles = |n: u32| -> Vec<String> {
        ops.iter()
            .filter_map(|o| match o {
                FactOp::Patch {
                    node,
                    write: gorca_fuse::Write::Val(gorca_fuse::Val::Role(r)),
                    ..
                } if *node == n => Some(format!("{r:?}")),
                _ => None,
            })
            .collect()
    };
    let named = names(&ops);
    let list = with_class("chat-list");
    assert_eq!(list.len(), 1);
    // No fact at all on the list, its parent or the row wrappers: no role, no name.
    let mut untouched = vec![list[0], parent_of[&list[0]]];
    untouched.extend(with_class("chat-item-clickable"));
    for n in untouched {
        assert!(roles(n).is_empty(), "node {n} gets no role: {ops:?}");
        assert!(named.iter().all(|(m, _)| *m != n), "node {n} gets no name");
    }
    let links = with_class("ListItem-button");
    assert_eq!(links.len(), 3);
    for l in links {
        assert!(
            named.iter().any(|(n, _)| *n == l),
            "link {l} keeps its computed name"
        );
        assert!(roles(l).is_empty(), "link {l} keeps its role and behaviour");
    }
}

/// Synthetic fixture (`tests/web/telegram/links-fixture.json`, no real data) shaped like Web A's group
/// message: the sender name is `span.sender-title` (its click handler is delegated to the document, so
/// the accessible tree has no action on it), an @mention is `a.text-entity-link` WITHOUT an href (static
/// text for Gecko), a URL is the same anchor WITH one (a link already). The sender name and the mention
/// become links; the URL is left alone.
#[test]
fn the_sender_name_and_an_at_mention_are_links_and_a_real_link_is_left_alone() {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root().join("tests/web/telegram/links-fixture.json")).unwrap(),
    )
    .unwrap();
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let arc = |s: &str| (!s.is_empty()).then(|| Arc::<str>::from(s));
    let mut class_of: HashMap<u32, String> = HashMap::new();
    for x in v.as_array().unwrap() {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        if p >= 0 {
            kids.entry(p as u32).or_default().push(i);
        }
        class_of.insert(i, x["class"].as_str().unwrap().to_owned());
        b.upsert(
            i,
            Row {
                role: x["role"].as_u64().unwrap() as u16,
                name: arc(x["name"].as_str().unwrap()),
                text: arc(x["text"].as_str().unwrap()),
                tag: arc(x["tag"].as_str().unwrap()),
                class: arc(x["class"].as_str().unwrap()),
                ..Row::default()
            },
        );
    }
    let ops = collect(&mut b, &Flat(kids), Duration::from_secs(10));
    let role_of = |n: u32| -> Vec<SemRole> {
        ops.iter()
            .filter_map(|o| match o {
                FactOp::Patch {
                    node,
                    write: gorca_fuse::Write::Val(gorca_fuse::Val::Role(r)),
                    ..
                } if *node == n => Some(*r),
                _ => None,
            })
            .collect()
    };
    let with_class = |c: &str| -> Vec<u32> {
        let mut v: Vec<u32> = class_of
            .iter()
            .filter(|(_, k)| k.split_whitespace().any(|t| t == c))
            .map(|(i, _)| *i)
            .collect();
        v.sort_unstable();
        v
    };
    let sender = with_class("sender-title");
    assert_eq!(sender.len(), 1);
    assert_eq!(role_of(sender[0]), vec![SemRole::Link], "{ops:?}");
    let entities = with_class("text-entity-link");
    assert_eq!(entities.len(), 2);
    // The first is the @mention (static text), the second a URL that is a link already.
    assert_eq!(role_of(entities[0]), vec![SemRole::Link], "{ops:?}");
    assert!(role_of(entities[1]).is_empty(), "{ops:?}");
}

/// Gecko's shape of the same message (synthetic): the inner spans have no accessible object, the
/// title is a leaf, so the leaf is the sender link.
#[test]
fn a_gecko_flattened_message_title_is_the_sender_link() {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root().join("tests/web/telegram/links-gecko-fixture.json")).unwrap(),
    )
    .unwrap();
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let arc = |s: &str| (!s.is_empty()).then(|| Arc::<str>::from(s));
    let mut class_of: HashMap<u32, String> = HashMap::new();
    for x in v.as_array().unwrap() {
        let i = x["i"].as_u64().unwrap() as u32;
        let p = x["p"].as_i64().unwrap();
        if p >= 0 {
            kids.entry(p as u32).or_default().push(i);
        }
        class_of.insert(i, x["class"].as_str().unwrap().to_owned());
        b.upsert(
            i,
            Row {
                role: x["role"].as_u64().unwrap() as u16,
                name: arc(x["name"].as_str().unwrap()),
                text: arc(x["text"].as_str().unwrap()),
                tag: arc(x["tag"].as_str().unwrap()),
                class: arc(x["class"].as_str().unwrap()),
                ..Row::default()
            },
        );
    }
    let ops = collect(&mut b, &Flat(kids), Duration::from_secs(10));
    let role_of = |n: u32| -> Vec<SemRole> {
        ops.iter()
            .filter_map(|o| match o {
                FactOp::Patch {
                    node,
                    write: gorca_fuse::Write::Val(gorca_fuse::Val::Role(r)),
                    ..
                } if *node == n => Some(*r),
                _ => None,
            })
            .collect()
    };
    let with_class = |c: &str| -> Vec<u32> {
        let mut v: Vec<u32> = class_of
            .iter()
            .filter(|(_, k)| k.split_whitespace().any(|t| t == c))
            .map(|(i, _)| *i)
            .collect();
        v.sort_unstable();
        v
    };
    let title = with_class("message-title");
    assert_eq!(title.len(), 1);
    assert_eq!(role_of(title[0]), vec![SemRole::Link], "{ops:?}");
}

/// SN-TG1 (ADR-0029 section 2.7): the Telegram manifest groups the chat header — a flat run
/// of siblings of `div.messages-layout` before `div.Transition` — into a region named from
/// the plugin's catalog.
#[test]
fn the_telegram_manifest_groups_the_chat_header_before_the_message_pane() {
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let nodes: &[N] = &[
        (0, None, "div", "", ""),
        (1, Some(0), "div", "messages-layout", ""),
        (2, Some(1), "h3", "fullName", "Chat"),
        (3, Some(1), "div", "header-button", "Search"),
        (4, Some(1), "div", "Transition", ""),
    ];
    let tree = feed(&mut b, nodes);
    let plans = b.groups_for(1, &tree, &|i| Some(u64::from(i)));
    assert_eq!(plans.len(), 1, "one container on messages-layout");
    let p = &plans[0];
    assert_eq!(p.role, gorca_model::SynthRole::Region);
    assert_eq!(p.name.as_ref(), "Chat header");
    assert_eq!(
        p.members,
        [gorca_model::SrcNodeId(2), gorca_model::SrcNodeId(3)]
    );
    assert!(!p.tainted);
}

/// VA-TG1 (ADR-0028 §2.7, r4 G-2): the first-party Telegram manifest's `reply` action aims at
/// the message row outside its content bubble; admission and resolution keep the `outside`
/// aim instead of dropping the action, and map `sub-match = 10` to the bubble in the mirror.
#[test]
fn the_telegram_manifest_resolves_the_reply_aim_outside_the_message_bubble() {
    use gorca_model::{VActAim, VActKind, VActStep, VActTarget};
    let rt = runtime(PluginOptions::default());
    let mut b = open_bridge(
        &rt,
        scope("firefox-esr", "https://web.telegram.org/a/#1", true),
    )
    .expect("scope");
    let nodes: &[N] = &[
        (0, None, "div", "", ""),
        (1, Some(0), "div", "messages-layout", ""),
        (2, Some(1), "div", "MessageList", ""),
        (3, Some(2), "div", "Message", ""),
        (4, Some(3), "div", "message-content-wrapper", "hello"),
    ];
    let tree = feed(&mut b, nodes);
    let _ = collect(&mut b, &tree, Duration::from_secs(5));
    let got = b
        .vacts_of(3)
        .expect("the message row carries virtual actions");
    let menu = got
        .actions
        .iter()
        .find(|a| a.id == 1)
        .expect("message menu action");
    assert_eq!(
        menu.show,
        gorca_model::ShowAs::Button,
        "the message menu is a virtual button at the end of the message"
    );
    let reply = got
        .actions
        .iter()
        .find(|a| a.id == 2)
        .expect("reply action");
    assert_eq!(reply.kind, VActKind::Reply);
    match reply.steps.first() {
        Some(VActStep::Pointer(p)) => {
            assert_eq!(p.clicks, 2);
            assert_eq!(p.aim, VActAim::Outside(VActTarget::SubMatch(10)));
        }
        other => panic!("unexpected reply step {other:?}"),
    }
    let resolved = b
        .vacts_resolved(3, &tree, &|i| Some(u64::from(i) + 100), &|_| true)
        .expect("resolved actions");
    let reply = resolved
        .actions
        .iter()
        .find(|a| a.id == 2)
        .expect("reply action resolves");
    match reply.steps.first() {
        Some(VActStep::Pointer(p)) => {
            assert_eq!(p.target, VActTarget::Host);
            assert_eq!(p.aim, VActAim::Outside(VActTarget::Sub(104)));
        }
        other => panic!("unexpected resolved reply step {other:?}"),
    }
}
