// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared helpers of the plugin tests: temp XDG directories, third-party packages built from a
//! source directory with explicit modes (the test umask may be 0007), and the user's trust
//! record written the way `gorca plugin trust` does (`trust_store::update`).
#![allow(
    dead_code,
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use gorca_core::plugin_port::{FactOp, PluginBridge, PluginService, Row, ScopeSpec, Tree};
use gorca_daemon::plugins::PluginRuntime;
use gorca_plugin_host::layout::PackageDigest;
use gorca_plugin_host::package::{digest_dir, inspect_dir, inspect_dir_with};
use gorca_plugin_host::sysscope::load_scopes_dir;
use gorca_plugin_host::trust_store::{self, TrustRecord};

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The first-party plugins, built once (the script is incremental).
pub fn dist() -> PathBuf {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let st = Command::new(root().join("tools/build-plugins.sh"))
            .status()
            .expect("run tools/build-plugins.sh");
        assert!(st.success(), "plugin build failed");
    });
    root().join("plugins/dist")
}

/// The committed fixture package (`tests/fixtures/plugins/fixture-site`).
pub fn fixture_src() -> PathBuf {
    root().join("tests/fixtures/plugins/fixture-site")
}

/// Temporary XDG-style directories of one test.
pub struct Xdg {
    pub tmp: tempfile::TempDir,
    pub user_dir: PathBuf,
    pub trust_file: PathBuf,
    pub cache_dir: PathBuf,
}

pub fn xdg() -> Xdg {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let user_dir = tmp.path().join("data/gorca/plugins");
    let cfg = tmp.path().join("config/gorca");
    mkdir(&user_dir);
    mkdir(&cfg);
    Xdg {
        trust_file: cfg.join("plugin-trust.toml"),
        cache_dir: tmp.path().join("cache/gorca/plugins-cwasm"),
        user_dir,
        tmp,
    }
}

/// `mkdir -p` with mode 0755 on every directory made.
pub fn mkdir(p: &Path) {
    std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o755)
        .create(p)
        .unwrap();
}

/// Write a file with mode 0644.
pub fn put(p: &Path, bytes: &[u8]) {
    if let Some(d) = p.parent() {
        mkdir(d);
    }
    std::fs::write(p, bytes).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
}

/// Copy the package at `src` into `user_dir/<id>` with `edit` applied to the manifest text.
pub fn install(src: &Path, user_dir: &Path, id: &str, edit: impl Fn(String) -> String) -> PathBuf {
    let dst = user_dir.join(id);
    let m = std::fs::read_to_string(src.join("manifest.toml")).unwrap();
    put(&dst.join("manifest.toml"), edit(m).as_bytes());
    put(
        &dst.join("plugin.wasm"),
        &std::fs::read(src.join("plugin.wasm")).unwrap(),
    );
    if let Ok(rd) = std::fs::read_dir(src.join("i18n")) {
        for e in rd {
            let e = e.unwrap();
            put(
                &dst.join("i18n").join(e.file_name()),
                &std::fs::read(e.path()).unwrap(),
            );
        }
    }
    dst
}

/// Turn the first-party Telegram manifest into a valid third-party one for tests that load
/// the same component as a user-trusted package: rename it and drop the parts a third party
/// may never hold (`pointer`) or that would need consent (`offer-actions` and its virtual
/// actions). The `[[selector]]` rows stay because `[[vgroup]]` spans reference them. The
/// component is unchanged; only the manifest is edited.
pub fn telegram_third_party(m: &str, id: &str) -> String {
    let m = m
        .replace("gorca.telegram-web", id)
        .replace("The gorca authors", "Example Author");
    let mut out = String::new();
    let lines: Vec<&str> = m.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("[[vaction]]") {
            i += 1;
            while i < lines.len() && !lines[i].starts_with('[') {
                i += 1;
            }
            continue;
        }
        if line.trim_start() == "[permissions.offer-actions]" {
            i += 1;
            while i < lines.len() && !lines[i].starts_with('[') {
                i += 1;
            }
            continue;
        }
        if line.starts_with("grants = [") {
            out.push_str(
                &line
                    .replace("\"pointer\"", "")
                    .replace("\"offer-actions\"", "")
                    .replace("\"web-events\"", "")
                    .replace(", ,", ",")
                    .replace(", ]", "]")
                    .replace("[ ,", "["),
            );
            out.push('\n');
        } else if line.starts_with("pointer = ")
            || line.starts_with("offer-actions = ")
            || line.starts_with("web-events = ")
        {
            // A reason for a grant the third-party copy does not declare.
        } else {
            out.push_str(line);
            out.push('\n');
        }
        i += 1;
    }
    out
}

/// Install the fixture under its own id, or under `id` with the host pattern replaced.
pub fn install_fixture(x: &Xdg, id: &str, urls: &str) -> PathBuf {
    let (id, urls) = (id.to_owned(), urls.to_owned());
    install(&fixture_src(), &x.user_dir, &id.clone(), move |m| {
        m.replace("example.fixture-site", &id)
            .replace("http://127.0.0.1/*", &urls)
    })
}

/// The trust record the CLI would write for the package in `dir` as it is now.
pub fn record_for(dir: &Path, id: &str) -> TrustRecord {
    let insp = match inspect_dir(dir) {
        Ok(i) => i,
        Err(_) => {
            let scopes = load_scopes_dir(&dist().join("gorca.system-scopes")).ok();
            inspect_dir_with(dir, scopes.as_ref()).expect("inspect")
        }
    };
    TrustRecord {
        id: id.to_owned(),
        digest: digest_dir(dir).expect("digest"),
        manifest: insp.manifest_sha256,
        enabled: true,
        consent: vec![],
        trusted_on: "2026-10-27".into(),
    }
}

/// Trust the package in `dir` (as it is now) in the trust file.
pub fn trust(x: &Xdg, id: &str) {
    let rec = record_for(&x.user_dir.join(id), id);
    trust_store::update(&x.trust_file, |s| {
        s.records.insert(id.to_owned(), rec);
    })
    .unwrap();
}

pub fn digest_of(x: &Xdg, id: &str) -> PackageDigest {
    digest_dir(&x.user_dir.join(id)).unwrap()
}

pub fn scope(app: &str, url: &str, verified: bool) -> ScopeSpec {
    ScopeSpec {
        app: Arc::from(app),
        url: Some(Arc::from(url)),
        engine: 1,
        verified,
        doc: true,
        generation: 1,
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

pub struct Flat(pub HashMap<u32, Vec<u32>>);

impl Tree for Flat {
    fn parent(&self, n: u32) -> Option<u32> {
        self.0.iter().find(|(_, c)| c.contains(&n)).map(|(p, _)| *p)
    }
    fn children(&self, n: u32) -> Vec<u32> {
        self.0.get(&n).cloned().unwrap_or_default()
    }
}

/// A document: root 0 with watched ticket rows `1..=names.len()` (class `ticket-row`) named
/// `names[i]`, so the fixture has something to derive.
pub fn ticket_rows(names: &[&str]) -> (Vec<(u32, Row)>, Flat) {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut rows = vec![(
        0,
        Row {
            role: gorca_model::sem::SemRole::Generic.code(),
            ..Row::default()
        },
    )];
    for (i, n) in names.iter().enumerate() {
        let ix = u32::try_from(i + 1).unwrap();
        kids.entry(0).or_default().push(ix);
        rows.push((
            ix,
            Row {
                role: gorca_model::sem::SemRole::Generic.code(),
                name: Some(Arc::from(*n)),
                class: Some(Arc::from("ticket-row")),
                ..Row::default()
            },
        ));
    }
    (rows, Flat(kids))
}

pub fn feed(b: &mut PluginBridge, rows: Vec<(u32, Row)>) {
    for (i, r) in rows {
        b.upsert(i, r);
    }
}

/// Run the bridge until it has settled or `limit` passes; every operation taken is returned.
pub fn collect(b: &mut PluginBridge, tree: &Flat, limit: Duration) -> Vec<FactOp> {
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

/// Keep running the bridge for `dur` (a stop takes a turn or two to arrive) and return the ops.
pub fn run_for(b: &mut PluginBridge, tree: &Flat, dur: Duration) -> Vec<FactOp> {
    let end = Instant::now() + dur;
    let mut ops = Vec::new();
    while Instant::now() < end {
        b.begin_turn();
        b.background(tree);
        ops.extend(b.take_ops());
        std::thread::sleep(Duration::from_millis(5));
    }
    ops
}

pub fn open_bridge(rt: &Arc<PluginRuntime>, s: ScopeSpec) -> Option<PluginBridge> {
    let runner = rt.open(&s, Arc::new(|| {}))?;
    Some(PluginBridge::new(runner, rt.governor(), s))
}

/// The name facts of a list of operations: (node, plugin or empty, text).
pub fn names(ops: &[FactOp]) -> Vec<(u32, String)> {
    ops.iter()
        .filter_map(|o| match o {
            FactOp::Patch {
                node,
                write: gorca_fuse::Write::Val(gorca_fuse::Val::Name(n)),
                ..
            }
            | FactOp::Inferred {
                node,
                write: gorca_fuse::Write::Val(gorca_fuse::Val::Name(n)),
                ..
            } => Some((*node, n.to_string())),
            _ => None,
        })
        .collect()
}

pub fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}
