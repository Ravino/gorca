// SPDX-License-Identifier: GPL-3.0-or-later
//! The `gorca plugin` command (ADR-0031 §2.3.2): list, info, install, trust, untrust, enable,
//! disable, remove, check, digest. It runs in the user's terminal, **outside** the daemon's
//! sandbox, and is the only writer of `plugin-trust.toml` (TP-5). It prints everything it knows
//! (LG-3: the user's own review) and writes nothing to the journal.
//!
//! Every function takes its directories from [`Env`] and its input and output as arguments, so a
//! test drives the whole command in temporary directories.
// The command builds short terminal texts with `format!` and `push_str`; the allocation is
// irrelevant next to a person reading the output.
#![allow(clippy::format_push_string)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, Read as _, Write};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::instance::{Compiler, EngineOptions};
use crate::layout::{
    CATALOG_LANGS, COMPONENT_PATH, MANIFEST_PATH, MAX_CATALOG_BYTES, MAX_COMPONENT_BYTES,
    MAX_DOC_BYTES, MAX_MANIFEST_BYTES, OwnerPolicy, PackageDigest, package_digest, read_package,
};
use crate::local::{self, Activation, Inputs, LocalState};
use crate::package::{
    Inspection, Manifest, World, inspect_dir_with, inspect_files_with, parse_manifest,
};
use crate::sysscope::{SYSTEM_SCOPES_ID, SystemScopes, load_scopes_dir};
use crate::trust::Perms;
use crate::trust_store::{self, TRUST_FILE, TrustFile, TrustRecord};

/// Where the command looks and writes.
#[derive(Debug, Clone)]
pub struct Env {
    /// `$XDG_DATA_HOME/gorca/plugins`.
    pub user_dir: PathBuf,
    /// `$XDG_CONFIG_HOME/gorca/plugin-trust.toml`.
    pub trust_file: PathBuf,
    /// `/usr/lib/gorca/addons`.
    pub first_party_dir: PathBuf,
    /// `YYYY-MM-DD`, for the record's informational date.
    pub today: String,
}

impl Env {
    /// The directories from the environment's XDG variables (`get` reads a variable).
    #[must_use]
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |k: &str| get(k).filter(|s| !s.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let xdg = |name: &str, rel: &str| {
            var(name)
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| h.join(rel)))
        };
        Some(Self {
            user_dir: var("GORCA_PLUGINS_DIR").map(PathBuf::from).or_else(|| {
                xdg("XDG_DATA_HOME", ".local/share").map(|d| d.join("gorca/plugins"))
            })?,
            trust_file: var("GORCA_PLUGINS_TRUST_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    xdg("XDG_CONFIG_HOME", ".config").map(|d| d.join("gorca").join(TRUST_FILE))
                })?,
            first_party_dir: var("GORCA_PLUGINS_FIRST_PARTY_DIR")
                .map_or_else(|| PathBuf::from("/usr/lib/gorca/addons"), PathBuf::from),
            today: today(),
        })
    }

    fn config_dir(&self) -> PathBuf {
        self.trust_file
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    }

    /// Copies of the manifests the user trusted, for the diff of a re-trust. The daemon never
    /// reads them.
    fn manifest_copy(&self, id: &str) -> PathBuf {
        self.config_dir()
            .join("plugin-trust.d")
            .join(format!("{id}.manifest.toml"))
    }
}

/// The subcommands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// `list [--json]`.
    List {
        /// Machine-readable output.
        json: bool,
    },
    /// `info <id|dir>`.
    Info(String),
    /// `install <dir>`.
    Install(PathBuf),
    /// `trust <id> [--digest HEX] [--yes] [--consent PERM]...`.
    Trust {
        /// The plugin id.
        id: String,
        /// The digest the user expects (required with `yes`).
        digest: Option<String>,
        /// Do not ask: needs `digest`.
        yes: bool,
        /// Consent-gated permissions granted without asking (with `yes`).
        consent: Vec<String>,
    },
    /// `untrust <id>`.
    Untrust(String),
    /// `enable <id>`.
    Enable(String),
    /// `disable <id>`.
    Disable(String),
    /// `remove <id>`.
    Remove(String),
    /// `check <id|dir>`.
    Check(String),
    /// `digest <dir>`.
    Digest(PathBuf),
    /// `sdk --out DIR`: write the SDK the binary was built against (AU-1).
    Sdk {
        /// Where the SDK files go.
        out: PathBuf,
    },
    /// `new <id> (--site PATTERN | --app SELECTOR) [--out DIR]`: scaffold a project (AU-2).
    New {
        /// The plugin id.
        id: String,
        /// Site world: one exact-host URL pattern.
        site: Option<String>,
        /// Application world: one identity selector.
        app: Option<String>,
        /// Project directory (default: `./<id>`).
        out: Option<PathBuf>,
    },
    /// `build [DIR] [--install] [--trust]`: build, assemble and check (AU-3).
    Build {
        /// The project directory (default: the current one).
        dir: Option<PathBuf>,
        /// Install the built package into the user's plugins directory.
        install: bool,
        /// Trust the installed package (needs `install`).
        trust: bool,
    },
}

/// Run one command. Returns whether it succeeded (the exit status).
pub fn run(cmd: &Cmd, env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> bool {
    let r = match cmd {
        Cmd::List { json } => list(env, *json, out),
        Cmd::Info(t) => info(env, t, out),
        Cmd::Install(d) => install(env, d, out),
        Cmd::Trust {
            id,
            digest,
            yes,
            consent,
        } => trust(env, id, digest.as_deref(), *yes, consent, input, out),
        Cmd::Untrust(id) => untrust(env, id, out),
        Cmd::Enable(id) => set_enabled(env, id, true, out),
        Cmd::Disable(id) => set_enabled(env, id, false, out),
        Cmd::Remove(id) => remove(env, id, out),
        Cmd::Check(t) => check(env, t, out),
        Cmd::Digest(d) => digest(d, out),
        Cmd::Sdk { out: dir } => sdk_cmd(dir, out),
        Cmd::New {
            id,
            site,
            app,
            out: dir,
        } => new_cmd(id, site.as_deref(), app.as_deref(), dir.as_deref(), out),
        Cmd::Build {
            dir,
            install: do_install,
            trust: do_trust,
        } => build_cmd(env, dir.as_deref(), *do_install, *do_trust, input, out),
    };
    match r {
        Ok(()) => true,
        Err(e) => {
            let _ = w(out, &format!("gorca plugin: {}\n", san(&e)));
            false
        }
    }
}

type R = Result<(), String>;

/// Write to the terminal. Whatever a package put into the text, no control, escape or bidi
/// character reaches the terminal as itself (the command's own newlines stay).
fn w(out: &mut dyn Write, s: &str) -> R {
    out.write_all(crate::text::sanitize_lines(s).as_bytes())
        .map_err(|e| e.to_string())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('/') && !id.starts_with('.') && id.len() <= 64
}

/// The package a target names: a path when it has a `/` (or is `.`), else an id below `user_dir`.
fn resolve(env: &Env, target: &str) -> PathBuf {
    if target.contains('/') || target == "." || target == ".." {
        PathBuf::from(target)
    } else {
        env.user_dir.join(target)
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn writable_hint(code: &str) -> &'static str {
    if code == "writable" {
        "\n  fix the modes with: chmod -R g-w,o-w <package directory>"
    } else {
        ""
    }
}

fn refusal(e: &crate::package::PackageError) -> String {
    san(&format!("{e} [{}]{}", e.code(), writable_hint(e.code())))
}

// ---- state of a package ---------------------------------------------------------------------

struct Known {
    name: String,
    dir: PathBuf,
    inspection: Result<Inspection, crate::package::PackageError>,
    state: LocalState,
    digest: Option<PackageDigest>,
}

fn known(env: &Env, trust: &TrustFile) -> Vec<Known> {
    local::scan_with(&env.user_dir, sys_scopes(env).as_ref())
        .into_iter()
        .map(|f| {
            let record = trust.record(&f.name);
            let mut digest = None;
            let mut activation = Activation::NotTried;
            if let (Ok(insp), Some(rec)) = (&f.inspection, record)
                && rec.enabled
                && insp.manifest_sha256 == rec.manifest
            {
                digest = crate::package::digest_dir(&f.dir).ok();
                activation = if digest == Some(rec.digest) {
                    Activation::Verified
                } else {
                    Activation::DigestDiffers
                };
            }
            let state = local::derive(&Inputs {
                inspection: f
                    .inspection
                    .as_ref()
                    .map_err(crate::package::PackageError::code),
                trust,
                record,
                activation,
                quarantined: false,
            });
            Known {
                name: f.name,
                dir: f.dir,
                inspection: f.inspection,
                state,
                digest,
            }
        })
        .collect()
}

fn json_str(s: &str) -> String {
    let s = san(s);
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn world_name(w: World) -> &'static str {
    match w {
        World::Site => "site",
        World::AppModule => "app-module",
        World::Data => "data",
    }
}

fn list(env: &Env, json: bool, out: &mut dyn Write) -> R {
    let trust = trust_store::read(&env.trust_file);
    let rows = known(env, &trust);
    let first = first_party(env);
    if json {
        let mut items = Vec::new();
        for (id, name, version) in &first {
            items.push(format!(
                "{{\"id\":{},\"name\":{},\"version\":{},\"source\":\"first-party\"}}",
                json_str(id),
                json_str(name),
                json_str(version)
            ));
        }
        for k in &rows {
            let (name, version, world) = match &k.inspection {
                Ok(i) => (
                    i.manifest.name.as_str(),
                    i.manifest.version.as_str(),
                    world_name(i.manifest.world),
                ),
                Err(_) => ("", "", ""),
            };
            let code = match &k.state {
                LocalState::Invalid { code } => format!(",\"reason\":{}", json_str(code)),
                _ => String::new(),
            };
            items.push(format!(
                "{{\"id\":{},\"name\":{},\"version\":{},\"world\":{},\"state\":\"{}\"{},\"source\":\"local\"}}",
                json_str(&k.name),
                json_str(name),
                json_str(version),
                json_str(world),
                k.state.name(),
                code
            ));
        }
        return w(out, &format!("[{}]\n", items.join(",")));
    }
    if let TrustFile::Unusable(u) = &trust {
        w(
            out,
            &format!(
                "warning: the trust file is unusable ({}): every local add-on is off\n",
                u.code()
            ),
        )?;
    }
    let mut t = format!(
        "{:<28} {:<20} {:<9} {:<11} {:<12} {}\n",
        "ID", "NAME", "VERSION", "WORLD", "STATE", "DIGEST"
    );
    for (id, name, version) in &first {
        t.push_str(&format!(
            "{id:<28} {name:<20} {version:<9} {:<11} {:<12} -\n",
            "site", "first-party"
        ));
    }
    for k in &rows {
        let (name, version, world) = match &k.inspection {
            Ok(i) => (
                i.manifest.name.clone(),
                i.manifest.version.clone(),
                world_name(i.manifest.world),
            ),
            Err(_) => (String::new(), String::new(), "-"),
        };
        let mut state = k.state.name().to_owned();
        match &k.state {
            LocalState::Invalid { code } => state = format!("invalid:{code}"),
            LocalState::Trusted {
                awaiting_app_scopes: true,
                ..
            } => state = "trusted(waits)".into(),
            _ => {}
        }
        let d = k
            .digest
            .map_or_else(|| "-".to_owned(), |d| d.to_hex()[..12].to_owned());
        t.push_str(&format!(
            "{:<28} {name:<20} {version:<9} {world:<11} {state:<12} {d}\n",
            san(&k.name)
        ));
    }
    w(out, &t)
}

/// One plugin package as the read-only Control1 `Extensions.List` shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    /// Trusted and verified now (the component may run).
    pub running: bool,
    pub state: &'static str,
}

/// Every local plugin package and readable first-party package, from the plugin layer's local
/// state only (no code is compiled or run).
pub fn listed_plugins(env: &Env) -> Vec<ListedPlugin> {
    let trust = trust_store::read(&env.trust_file);
    let rows = known(env, &trust);
    let mut out = Vec::new();
    for (id, name, version) in first_party(env) {
        out.push(ListedPlugin {
            id,
            name,
            version,
            enabled: true,
            running: false,
            state: "first-party",
        });
    }
    for k in rows {
        let (name, version) = match &k.inspection {
            Ok(i) => (i.manifest.name.clone(), i.manifest.version.clone()),
            Err(_) => (String::new(), String::new()),
        };
        let enabled = !matches!(
            k.state,
            LocalState::Disabled
                | LocalState::Found
                | LocalState::Invalid { .. }
                | LocalState::Changed { .. }
                | LocalState::Incompatible
                | LocalState::Quarantined
        );
        out.push(ListedPlugin {
            id: k.name.clone(),
            name,
            version,
            enabled,
            running: k.state.runs(),
            state: k.state.name(),
        });
    }
    out
}

/// `(id, name, version)` of each readable first-party package.
fn first_party(env: &Env) -> Vec<(String, String, String)> {
    let Ok(rd) = fs::read_dir(&env.first_party_dir) else {
        return Vec::new();
    };
    let mut v: Vec<(String, String, String)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let text = fs::read_to_string(e.path().join(MANIFEST_PATH)).ok()?;
            let m = parse_manifest(&text).ok()?;
            (!matches!(m.world, World::Data)).then_some((m.id, m.name, m.version))
        })
        .collect();
    v.sort();
    v
}

// ---- review ---------------------------------------------------------------------------------

/// The loaded system scopes data of the first-party directory, for MV-9 at check, trust and the
/// local state list. `None`: application packages fail closed.
fn sys_scopes(env: &Env) -> Option<SystemScopes> {
    load_scopes_dir(&env.first_party_dir.join(SYSTEM_SCOPES_ID)).ok()
}

/// The English text of a catalog key, through the same parser and template as the daemon.
fn catalog_text(catalogs: &[(String, String)], key: &str) -> Option<String> {
    let en = catalogs.iter().find(|(l, _)| l == "en")?;
    gorca_i18n::ext::ExtCatalog::parse(&en.1).0.text(key)
}

/// A string a package supplied, made safe to print on one line.
fn san(s: &str) -> String {
    crate::text::sanitize(s)
}

/// The `gorca:ext@x.y.z` package a component imports, found in its import names.
fn imported_abi(wasm: &[u8]) -> Option<String> {
    let needle = b"gorca:ext/";
    let at = wasm.windows(needle.len()).position(|w| w == needle)?;
    let rest = &wasm[at..];
    let end = rest.iter().position(|b| !(b.is_ascii_graphic()))?;
    let name = std::str::from_utf8(&rest[..end]).ok()?;
    let ver = name.split_once('@')?.1;
    Some(format!("gorca:ext@{ver}"))
}

fn review_text(
    dir: &Path,
    insp: &Inspection,
    digest: &PackageDigest,
    wasm: &[u8],
    record: Option<&TrustRecord>,
) -> String {
    let m = &insp.manifest;
    let mut t = String::new();
    t.push_str(&format!("{} ({})\n", san(&m.name), san(&m.id)));
    t.push_str(&format!(
        "  version   {}\n  author    {}\n",
        m.version, m.author
    ));
    t.push_str(&format!("  world     {}\n", world_name(m.world)));
    t.push_str(&format!(
        "  location  {}\n",
        san(&dir.display().to_string())
    ));
    match m.world {
        World::Site => {
            t.push_str("  reads pages of these origins only:\n");
            for u in &m.urls {
                let plain = if u.is_plain_http() {
                    "   <-- plain http: not encrypted"
                } else {
                    ""
                };
                t.push_str(&format!("    {}{plain}\n", san(&u.to_string())));
            }
        }
        World::AppModule => {
            t.push_str(
                "  runs in these applications (waits for application scopes, ADR-0031 SC-6):\n",
            );
            for a in &m.apps {
                t.push_str(&format!("    {}\n", san(a)));
            }
        }
        World::Data => {
            t.push_str("  data-only package (no component):\n");
            if let Some(path) = &m.provides_system_scopes {
                t.push_str(&format!("    system-scopes = {}\n", san(path)));
            }
        }
    }
    t.push_str("  permissions:\n");
    if m.grants.is_empty() {
        t.push_str("    none\n");
    }
    for g in &m.grants {
        let reason = m
            .reasons
            .get(g)
            .and_then(|k| catalog_text(&insp.catalogs, k))
            .unwrap_or_default();
        let gate = if g == "act" {
            "  [needs your separate consent]"
        } else {
            ""
        };
        t.push_str(&format!("    {:<18} {}{gate}\n", san(g), san(&reason)));
    }
    t.push_str(&input_review(m));
    t.push_str(&format!("  memory    {} MiB\n", m.memory_mib));
    t.push_str(&format!(
        "  imports   {}\n",
        imported_abi(wasm).unwrap_or_else(|| "(none found)".into())
    ));
    t.push_str(&format!("  digest    {}\n", digest.to_hex()));
    if let Some(r) = record {
        t.push_str(&format!(
            "  trusted   {} ({})\n",
            if r.digest == *digest {
                "this exact package"
            } else {
                "an earlier version"
            },
            r.trusted_on
        ));
    }
    t
}

/// Where an `[[input]]` row applies, in the words the review and the diff use.
fn input_scope(on: crate::package::InputOn) -> String {
    match on {
        crate::package::InputOn::Page => "the whole page".to_owned(),
        crate::package::InputOn::Watch(w) => format!("nodes matching selector {w}"),
    }
}

/// Every `(pass set id, scope, chord)` the package declares, one tuple per chord and scope, in a
/// fixed order. A set that no row attaches is listed with the scope "no row uses it". This, not
/// the review text, is what the re-trust diff compares: moving a chord list between two sets, or a
/// set between a container and the page, changes a tuple.
fn pass_tuples(m: &Manifest) -> Vec<(u8, String, String)> {
    let mut out = Vec::new();
    for s in &m.pass_keys {
        let mut scopes: Vec<String> = m
            .inputs
            .iter()
            .filter(|r| r.pass_keys == Some(s.id))
            .map(|r| input_scope(r.on))
            .collect();
        scopes.sort();
        scopes.dedup();
        if scopes.is_empty() {
            scopes.push("no row uses it".to_owned());
        }
        for scope in scopes {
            for c in &s.chords {
                out.push((s.id, scope.clone(), c.to_string()));
            }
        }
    }
    out.sort();
    out
}

/// The input policy a package declares (ADR-0032 PK-1): every chord with its set and where the set
/// applies, so the review shows exactly which keys the page can take from the reader. Empty text
/// when the package declares none.
fn input_review(m: &Manifest) -> String {
    use crate::package::ItemRule;
    let mut t = String::new();
    if m.pass_keys.is_empty() && m.inputs.is_empty() {
        return t;
    }
    t.push_str("  input policy (keys the page keeps instead of the reader):\n");
    let never: std::collections::HashSet<String> = m
        .pass_keys
        .iter()
        .flat_map(|s| s.chords.iter())
        .filter(|c| c.never_passed())
        .map(ToString::to_string)
        .collect();
    for (id, scope, chord) in pass_tuples(m) {
        // "Ignored" only for what no keymap can ever pass (`ChordSpec::never_passed`, the same
        // function the enforcer uses). Every other chord is passed to the page unless the user's
        // keymap uses it (a global, Enter/Space activation, an escape hatch) or the container is
        // not a list-like one (unmodified keys): that depends on the keymap, and the review says so.
        let tag = if never.contains(&chord) {
            "ignored (never passed)"
        } else {
            "passed to the page (depends on your keymap)"
        };
        t.push_str(&format!(
            "    pass set {id} on {scope}: {} - {tag}\n",
            san(&chord)
        ));
    }
    for r in &m.inputs {
        let at = input_scope(r.on);
        let mut what = Vec::new();
        match r.items {
            Some(ItemRule::Browse) => what.push("stay in browse mode on focused items".to_owned()),
            Some(ItemRule::Core) => what.push("keep the default item rule".to_owned()),
            None => {}
        }
        if let Some(id) = r.pass_keys {
            what.push(format!("pass set {id}"));
        }
        t.push_str(&format!("    on {at}: {}\n", what.join("; ")));
    }
    t
}

/// The input-policy entries of the re-trust diff, built from the structured declarations (set id,
/// scope, chord; item rule and scope), never from review text.
fn input_entries(m: &Manifest) -> Vec<String> {
    use crate::package::ItemRule;
    let mut v: Vec<String> = pass_tuples(m)
        .into_iter()
        .map(|(id, scope, chord)| format!("input pass set {id} on {scope}: {}", san(&chord)))
        .collect();
    for r in &m.inputs {
        let rule = match r.items {
            Some(ItemRule::Browse) => "items stay in browse mode",
            Some(ItemRule::Core) => "items keep the default rule",
            None => continue,
        };
        v.push(format!("input {rule} on {}", input_scope(r.on)));
    }
    v
}

fn info(env: &Env, target: &str, out: &mut dyn Write) -> R {
    let dir = resolve(env, target);
    let files = read_package(&dir, OwnerPolicy::CurrentUser).map_err(|e| {
        let e = crate::package::PackageError::from(e);
        refusal(&e)
    })?;
    let insp =
        inspect_files_with(&dir, &files, sys_scopes(env).as_ref()).map_err(|e| refusal(&e))?;
    let digest = package_digest(&files);
    let trust = trust_store::read(&env.trust_file);
    let record = trust.record(&insp.manifest.id);
    let wasm = files.get(COMPONENT_PATH).map_or(&[][..], Vec::as_slice);
    let mut t = review_text(&dir, &insp, &digest, wasm, record);
    let st = known(env, &trust)
        .into_iter()
        .find(|k| k.dir == dir)
        .map(|k| k.state.name().to_owned());
    if let Some(s) = st {
        t.push_str(&format!("  state     {s}\n"));
    }
    w(out, &t)
}

// ---- digest / check -------------------------------------------------------------------------

fn digest(dir: &Path, out: &mut dyn Write) -> R {
    let d = crate::package::digest_dir(dir).map_err(|e| refusal(&e))?;
    w(
        out,
        &format!("{}  {}\n", d.to_hex(), san(&dir.display().to_string())),
    )
}

fn check(env: &Env, target: &str, out: &mut dyn Write) -> R {
    let dir = resolve(env, target);
    let files = read_package(&dir, OwnerPolicy::CurrentUser).map_err(|e| {
        let e = crate::package::PackageError::from(e);
        refusal(&e)
    })?;
    let insp =
        inspect_files_with(&dir, &files, sys_scopes(env).as_ref()).map_err(|e| refusal(&e))?;
    let digest = package_digest(&files);
    w(
        out,
        &format!(
            "layout and manifest: ok ({} {})\ndigest: {}\n",
            insp.manifest.id,
            insp.manifest.version,
            digest.to_hex()
        ),
    )?;
    let wasm = files.get(COMPONENT_PATH).map_or(&[][..], Vec::as_slice);
    abi_check(wasm, out)
}

/// The computed compatibility of a component with this host (ADR-0019 V-7, AU-4).
fn abi_check(wasm: &[u8], out: &mut dyn Write) -> R {
    let (compiler, _) = Compiler::new(EngineOptions::default(), None).map_err(|e| e.to_string())?;
    match compiler.check(wasm) {
        Ok(()) => w(
            out,
            &format!(
                "abi: ok (imports {})\n",
                imported_abi(wasm).unwrap_or_else(|| "no gorca:ext".into())
            ),
        ),
        Err(e) => {
            w(out, &format!("abi: INCOMPATIBLE\n  {}\n", san(&e)))?;
            Err("this component does not link against this gorca; rebuild it".into())
        }
    }
}

// ---- install --------------------------------------------------------------------------------

fn read_source_file(p: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let f = crate::fsx::open_regular(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut buf = Vec::new();
    f.take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > cap {
        return Err(format!("{}: larger than {cap} bytes", p.display()));
    }
    Ok(buf)
}

/// The files of a source directory that the closed layout names, read once. Anything else (an
/// extra entry, a symlink, a nested directory) refuses the install. The source's modes are not
/// looked at: a build output made under umask 0007 is fine, the copy is made with explicit modes.
fn read_source(src: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let meta = fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{} is not a directory", src.display()));
    }
    let mut files = Vec::new();
    let mut names: Vec<_> = fs::read_dir(src)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    names.sort_by_key(fs::DirEntry::file_name);
    for e in names {
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF-8 file name".to_owned())?;
        let ft = e.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            return Err(format!("`{name}` is a symlink: refused [symlink]"));
        }
        if ft.is_dir() {
            if name != "i18n" {
                return Err(format!("`{name}` is a directory: refused [nested-dir]"));
            }
            for c in fs::read_dir(e.path()).map_err(|e| e.to_string())? {
                let c = c.map_err(|e| e.to_string())?;
                let cn = c
                    .file_name()
                    .into_string()
                    .map_err(|_| "non-UTF-8 file name".to_owned())?;
                let lang_ok = cn
                    .strip_suffix(".msg")
                    .is_some_and(|l| CATALOG_LANGS.contains(&l));
                if !lang_ok || !c.file_type().is_ok_and(|t| t.is_file()) {
                    return Err(format!(
                        "`i18n/{cn}` is not a catalog of the layout: refused [extra-entry]"
                    ));
                }
                files.push((
                    format!("i18n/{cn}"),
                    read_source_file(&c.path(), MAX_CATALOG_BYTES)?,
                ));
            }
            continue;
        }
        let cap = match name.as_str() {
            MANIFEST_PATH => MAX_MANIFEST_BYTES,
            COMPONENT_PATH => MAX_COMPONENT_BYTES,
            n if n.starts_with("LICENSE") || n.starts_with("README") => MAX_DOC_BYTES,
            _ => {
                return Err(format!(
                    "`{name}` is not part of the package layout: refused [extra-entry]"
                ));
            }
        };
        if !ft.is_file() {
            return Err(format!(
                "`{name}` is not a regular file: refused [special-file]"
            ));
        }
        files.push((name, read_source_file(&e.path(), cap)?));
    }
    Ok(files)
}

fn random_hex() -> Result<String, String> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(hex(&b))
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) -> R {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(bytes).map_err(|e| e.to_string())?;
    // `mode` is masked by the umask at creation: set it explicitly.
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())
}

fn mkdir_mode(p: &Path, mode: u32) -> R {
    fs::DirBuilder::new()
        .mode(mode)
        .create(p)
        .map_err(|e| format!("{}: {e}", p.display()))?;
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())
}

fn install(env: &Env, src: &Path, out: &mut dyn Write) -> R {
    let files = read_source(src)?;
    let manifest_bytes = files
        .iter()
        .find(|(n, _)| n == MANIFEST_PATH)
        .map(|(_, b)| b.clone())
        .ok_or("no manifest.toml in the source directory")?;
    let manifest = parse_manifest(
        std::str::from_utf8(&manifest_bytes).map_err(|_| "manifest.toml is not UTF-8")?,
    )
    .map_err(|e| refusal(&e))?;
    let id = manifest.id.clone();
    if !valid_id(&id) {
        return Err("the plugin id is not a valid directory name".into());
    }
    // Stage, with explicit modes, then validate the staged copy exactly as the daemon will.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&env.user_dir)
        .map_err(|e| format!("{}: {e}", env.user_dir.display()))?;
    let staging = env.user_dir.join(format!(".staging-{}", random_hex()?));
    mkdir_mode(&staging, 0o700)?;
    // The package directory must carry the id's name (PK-1) for validation: stage inside a
    // directory named like the id.
    let staged = staging.join(&id);
    let result = (|| -> R {
        mkdir_mode(&staged, 0o755)?;
        for (name, bytes) in &files {
            if let Some((dir, _)) = name.split_once('/') {
                let d = staged.join(dir);
                if !d.exists() {
                    mkdir_mode(&d, 0o755)?;
                }
            }
            write_mode(&staged.join(name), bytes, 0o644)?;
        }
        let insp = inspect_dir_with(&staged, sys_scopes(env).as_ref()).map_err(|e| refusal(&e))?;
        let wasm = files
            .iter()
            .find(|(n, _)| n == COMPONENT_PATH)
            .map_or(&[][..], |(_, b)| b.as_slice());
        let (compiler, _) =
            Compiler::new(EngineOptions::default(), None).map_err(|e| e.to_string())?;
        compiler.check(wasm).map_err(|e| {
            san(&format!(
                "the component does not link against this gorca (rebuild it): {e}"
            ))
        })?;
        drop(insp);
        // Atomic: a new id is renamed into place; an existing one is exchanged, then the old
        // tree is removed. A half-copied package is never visible under its id.
        let target = env.user_dir.join(&id);
        if target.symlink_metadata().is_ok() {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &staged,
                rustix::fs::CWD,
                &target,
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .map_err(|e| format!("replacing {}: {e}", target.display()))?;
        } else {
            fs::rename(&staged, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&staging);
    result?;
    let d = crate::package::digest_dir(&env.user_dir.join(&id)).map_err(|e| refusal(&e))?;
    w(
        out,
        &format!(
            "installed {id} ({} {}) in {}\ndigest {}\nnot trusted: review it with `gorca plugin info {id}` and enable it with `gorca plugin trust {id}`\n",
            manifest.name,
            manifest.version,
            env.user_dir.display(),
            d.to_hex()
        ),
    )
}

// ---- trust ----------------------------------------------------------------------------------

fn diff_manifests(old: &Manifest, new: &Manifest) -> String {
    let mut t = String::new();
    let set = |m: &Manifest| -> BTreeSet<String> {
        let mut s: BTreeSet<String> = m
            .urls
            .iter()
            .map(|u| format!("host {}", san(&u.to_string())))
            .collect();
        s.extend(m.apps.iter().map(|a| format!("app {}", san(a))));
        s.extend(m.grants.iter().map(|g| format!("permission {g}")));
        s.extend(input_entries(m));
        s.insert(format!("world {}", world_name(m.world)));
        s
    };
    let (a, b) = (set(old), set(new));
    for x in b.difference(&a) {
        t.push_str(&format!("    + {x}\n"));
    }
    for x in a.difference(&b) {
        t.push_str(&format!("    - {x}\n"));
    }
    t
}

fn prompt(out: &mut dyn Write, input: &mut dyn BufRead, text: &str) -> Result<String, String> {
    w(out, text)?;
    out.flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    input.read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line.trim().to_owned())
}

fn trust(
    env: &Env,
    id: &str,
    digest_arg: Option<&str>,
    yes: bool,
    consent_args: &[String],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> R {
    if !valid_id(id) {
        return Err(format!("`{id}` is not a plugin id"));
    }
    let dir = env.user_dir.join(id);
    let files = read_package(&dir, OwnerPolicy::CurrentUser)
        .map_err(|e| refusal(&crate::package::PackageError::from(e)))?;
    // The review is made from the bytes that are digested below: one read, one truth.
    let insp =
        inspect_files_with(&dir, &files, sys_scopes(env).as_ref()).map_err(|e| refusal(&e))?;
    let digest = package_digest(&files);
    let manifest_sha: [u8; 32] =
        Sha256::digest(files.get(MANIFEST_PATH).map_or(&[][..], Vec::as_slice)).into();
    if manifest_sha != insp.manifest_sha256 {
        return Err("the package changed while it was being read; run the command again".into());
    }
    let trust_file = trust_store::read(&env.trust_file);
    let record = trust_file.record(id).cloned();
    let wasm = files.get(COMPONENT_PATH).map_or(&[][..], Vec::as_slice);
    let mut review = review_text(&dir, &insp, &digest, wasm, record.as_ref());
    // A re-trust shows what changed against the manifest that was trusted before.
    if let Some(r) = &record {
        if r.digest == digest && r.manifest == manifest_sha {
            review.push_str("  this exact package is already trusted\n");
        } else if let Some(old) = fs::read_to_string(env.manifest_copy(id))
            .ok()
            .and_then(|t| parse_manifest(&t).ok())
        {
            let d = diff_manifests(&old, &insp.manifest);
            if d.is_empty() {
                review.push_str("  changed since you trusted it: code changed (hosts, applications and permissions are the same)\n");
            } else {
                review.push_str(&format!("  changed since you trusted it:\n{d}"));
            }
        } else {
            review.push_str("  changed since you trusted it (no earlier manifest to compare)\n");
        }
    }
    w(out, &review)?;
    let shown = digest.to_hex();
    if let Some(d) = digest_arg
        && !d.eq_ignore_ascii_case(&shown)
    {
        return Err(format!(
            "--digest does not match the digest of the package on disk\n  given {d}\n  disk  {shown}"
        ));
    }
    if yes {
        if digest_arg.is_none() {
            return Err(
                "--yes needs --digest <hex>: the digest shown by `gorca plugin info`".into(),
            );
        }
    } else {
        let typed = prompt(
            out,
            input,
            &format!(
                "\nTrust this add-on and let it read the pages above? Type its id ({id}) to confirm: "
            ),
        )?;
        if typed != id {
            return Err("not confirmed; nothing was changed".into());
        }
    }
    // Consent-gated permissions are confirmed on their own.
    let mut consent: Vec<String> = Vec::new();
    if insp.manifest.declared.contains(Perms::ACT) {
        let granted = if yes {
            consent_args.iter().any(|c| c == "act")
        } else {
            prompt(
                out,
                input,
                "This add-on asks to act on controls (activate, focus). Type `act` to allow it, or press Enter to trust it without that: ",
            )? == "act"
        };
        if granted {
            consent.push("act".into());
        }
    }
    let rec = TrustRecord {
        id: id.to_owned(),
        digest,
        manifest: manifest_sha,
        enabled: true,
        consent,
        trusted_on: env.today.clone(),
    };
    trust_store::update(&env.trust_file, |s| {
        s.records.insert(id.to_owned(), rec);
    })
    .map_err(|e| e.to_string())?;
    save_manifest_copy(
        env,
        id,
        files.get(MANIFEST_PATH).map_or(&[][..], Vec::as_slice),
    );
    w(
        out,
        &format!(
            "trusted {id}; the running gorca picks it up at once and it applies from the next page load or reload of a matching page\n"
        ),
    )
}

fn save_manifest_copy(env: &Env, id: &str, bytes: &[u8]) {
    let p = env.manifest_copy(id);
    if let Some(d) = p.parent() {
        let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(d);
    }
    let _ = fs::remove_file(&p);
    let _ = write_mode(&p, bytes, 0o600);
}

fn untrust(env: &Env, id: &str, out: &mut dyn Write) -> R {
    let had = trust_store::update(&env.trust_file, |s| s.records.remove(id).is_some())
        .map_err(|e| e.to_string())?;
    let _ = fs::remove_file(env.manifest_copy(id));
    if had {
        w(out, &format!("untrusted {id}\n"))
    } else {
        Err(format!("{id} is not trusted"))
    }
}

fn set_enabled(env: &Env, id: &str, on: bool, out: &mut dyn Write) -> R {
    let found = trust_store::update(&env.trust_file, |s| {
        s.records.get_mut(id).map(|r| r.enabled = on).is_some()
    })
    .map_err(|e| e.to_string())?;
    if found {
        w(
            out,
            &format!("{} {id}\n", if on { "enabled" } else { "disabled" }),
        )?;
        if on {
            w(
                out,
                "if the running gorca quarantined this add-on (it was stopped after repeated faults), run `gorca plugin disable` and then `gorca plugin enable` once more, or restart gorca\n",
            )?;
        }
        Ok(())
    } else {
        Err(format!(
            "{id} is not trusted: run `gorca plugin trust {id}` first"
        ))
    }
}

fn remove(env: &Env, id: &str, out: &mut dyn Write) -> R {
    if !valid_id(id) {
        return Err(format!("`{id}` is not a plugin id"));
    }
    let dir = env.user_dir.join(id);
    let meta = fs::symlink_metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{} is not a package directory", dir.display()));
    }
    // Untrust first: the daemon stops the package before its files disappear.
    trust_store::update(&env.trust_file, |s| {
        s.records.remove(id);
    })
    .map_err(|e| e.to_string())?;
    let _ = fs::remove_file(env.manifest_copy(id));
    fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    w(out, &format!("removed {id}\n"))
}

// ---- SDK, new, build (ADR-0031 12d) ---------------------------------------------------------

/// A path argument for `resolve`/`check`: always contains a `/` so it is treated as a path.
fn path_arg(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.contains('/') {
        s.into_owned()
    } else {
        format!("./{s}")
    }
}

/// An existing directory of the output tree must be a real directory, never a symlink (a
/// symlink below `--out` could redirect the SDK files outside the author's directory).
fn ensure_real_dir(path: &Path) -> R {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(format!(
            "{} is not a directory (symlinks are refused)",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => mkdir_mode(path, 0o755),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write_tree(base: &Path, files: &[(String, Vec<u8>)], overwrite: bool) -> R {
    for (rel, bytes) in files {
        if rel.starts_with('/') || rel.split('/').any(|c| c == ".." || c.is_empty()) {
            return Err(format!("refused unsafe path `{rel}`"));
        }
        let p = base.join(rel);
        let mut cur = base.to_path_buf();
        for part in rel
            .split('/')
            .take(rel.split('/').count().saturating_sub(1))
        {
            cur = cur.join(part);
            ensure_real_dir(&cur)?;
        }
        if overwrite {
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o644)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&p)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .write_all(bytes)
                .map_err(|e| e.to_string())?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o644))
                .map_err(|e| e.to_string())?;
        } else {
            write_mode(&p, bytes, 0o644)?;
        }
    }
    Ok(())
}

fn sdk_cmd(out_dir: &Path, out: &mut dyn Write) -> R {
    let files = crate::sdk::sdk_files();
    match fs::symlink_metadata(out_dir) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a directory (symlinks are refused)",
                out_dir.display()
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(out_dir)
                .map_err(|e| format!("{}: {e}", out_dir.display()))?;
        }
        Err(e) => return Err(format!("{}: {e}", out_dir.display())),
    }
    write_tree(out_dir, &files, true)?;
    let mut t = format!(
        "wrote the gorca plugin SDK (gorca:ext@{} WIT, codes.rs, manifest schema; MIT OR Apache-2.0) to {}\n",
        crate::sdk::WIT_PACKAGE.trim_start_matches("gorca-ext-"),
        out_dir.display()
    );
    for (rel, _) in &files {
        t.push_str(&format!("  {rel}\n"));
    }
    w(out, &t)
}

fn new_cmd(
    id: &str,
    site: Option<&str>,
    app: Option<&str>,
    out_dir: Option<&Path>,
    out: &mut dyn Write,
) -> R {
    let (world, target) = match (site, app) {
        (Some(s), None) => (crate::sdk::ScaffoldWorld::Site, s),
        (None, Some(a)) => (crate::sdk::ScaffoldWorld::AppModule, a),
        (Some(_), Some(_)) => {
            return Err("give either --site PATTERN or --app SELECTOR, not both".into());
        }
        (None, None) => {
            return Err(
                "give --site PATTERN (a web plugin) or --app SELECTOR (an application plugin)"
                    .into(),
            );
        }
    };
    let files = crate::sdk::scaffold_files(id, world, target)?;
    let dir = out_dir.map_or_else(|| PathBuf::from(id), Path::to_path_buf);
    if dir.exists() {
        let non_empty = fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .next()
            .is_some();
        if non_empty {
            return Err(format!("{} already exists and is not empty", dir.display()));
        }
    } else {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    write_tree(&dir, &files, false)?;
    w(
        out,
        &format!(
            "created plugin {id} in {}\nnext: cd {} and run `gorca plugin build` (needs the wasm32-wasip2 target)\n",
            dir.display(),
            dir.display()
        ),
    )
}

/// True when the Rust standard library for `wasm32-wasip2` is installed (read from the sysroot;
/// gorca never installs a toolchain).
fn wasm_target_installed() -> bool {
    let rustc = std::ffi::OsString::from("rustc");
    let Ok(o) = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
    else {
        return false;
    };
    let sysroot = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    !sysroot.is_empty()
        && Path::new(&sysroot)
            .join("lib/rustlib/wasm32-wasip2")
            .is_dir()
}

fn build_cmd(
    env: &Env,
    dir: Option<&Path>,
    install_pkg: bool,
    trust_pkg: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> R {
    if trust_pkg && !install_pkg {
        return Err("--trust needs --install".into());
    }
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let id = crate::sdk::project_id(&dir)?;
    if !valid_id(&id) {
        return Err(format!("`{id}` is not a valid plugin id"));
    }
    let crate_name = crate::sdk::cargo_package_name(&dir)?;
    if !wasm_target_installed() {
        return Err(
            "the Rust target wasm32-wasip2 is not installed; add it with:\n  rustup target add wasm32-wasip2"
                .into(),
        );
    }
    let cargo = std::ffi::OsString::from("cargo");
    let built = std::process::Command::new(cargo)
        .current_dir(&dir)
        .args([
            "build",
            "--release",
            "--target",
            "wasm32-wasip2",
            "--target-dir",
        ])
        .arg(dir.join("target"))
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !built.status.success() {
        let mut tail: Vec<String> = String::from_utf8_lossy(&built.stderr)
            .lines()
            .rev()
            .take(12)
            .map(san)
            .collect();
        tail.reverse();
        return Err(format!("cargo build failed:\n{}", tail.join("\n")));
    }
    let wasm_path = crate::sdk::wasm_output(&dir, &crate_name);
    let wasm = fs::read(&wasm_path).map_err(|e| {
        format!(
            "cannot read the built component {}: {e}",
            wasm_path.display()
        )
    })?;
    let files = crate::sdk::package_files(&dir, &wasm)?;
    let dist = dir.join("dist");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&dist)
        .map_err(|e| format!("{}: {e}", dist.display()))?;
    let staging = dist.join(format!(".build-{}", random_hex()?));
    mkdir_mode(&staging, 0o700)?;
    let staged = staging.join(&id);
    let result = (|| -> R {
        mkdir_mode(&staged, 0o755)?;
        write_tree(&staged, &files, false)?;
        let target = dist.join(&id);
        if target.symlink_metadata().is_ok() {
            rustix::fs::renameat_with(
                rustix::fs::CWD,
                &staged,
                rustix::fs::CWD,
                &target,
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .map_err(|e| format!("replacing {}: {e}", target.display()))?;
        } else {
            fs::rename(&staged, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&staging);
    result?;
    let final_dir = dist.join(&id);
    w(out, &format!("built {id} in {}\n", final_dir.display()))?;
    check(env, &path_arg(&final_dir), out).map_err(|e| {
        format!("{e}\n(the package was assembled but failed the check; not installed)")
    })?;
    if install_pkg {
        install(env, &final_dir, out)?;
    }
    if trust_pkg {
        trust(env, &id, None, false, &[], input, out)?;
    }
    Ok(())
}

// ---- today ----------------------------------------------------------------------------------

/// `YYYY-MM-DD` (UTC) from the system clock, civil-from-days.
#[must_use]
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_is_iso() {
        let t = today();
        assert_eq!(t.len(), 10);
        assert!(t.starts_with("20"));
    }

    fn manifest_with(rest: &str) -> Manifest {
        let text = format!(
            "manifest-version = 3\n[plugin]\nid = \"example.hello\"\nname = \"Hello\"\n\
             version = \"1.0.0\"\nauthor = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
             [match]\nurls = [\"https://hello.example.org/*\"]\n\
             [[watch]]\nid = 4\nclass = \"list\"\n\
             [permissions]\ngrants = [\"input-policy\"]\n[permissions.reasons]\ninput-policy = \"r\"\n{rest}"
        );
        crate::package::parse_manifest(&text).expect("manifest")
    }

    #[test]
    fn the_review_prints_every_pass_set_and_where_it_applies_and_a_changed_set_is_in_the_diff() {
        let a = manifest_with(
            "[[pass-keys]]\nid = 1\nchords = [\"up\", \"alt+down\"]\n\
             [[input]]\non = { watch = 4 }\nitems = \"browse\"\npass-keys = 1\n\
             [[input]]\non = \"page\"\npass-keys = 1\n",
        );
        let t = input_review(&a);
        assert!(
            t.contains(
                "pass set 1 on nodes matching selector 4: up - passed to the page (depends on your keymap)"
            ),
            "{t}"
        );
        assert!(
            t.contains("pass set 1 on the whole page: alt+down - passed to the page"),
            "{t}"
        );
        assert!(t.contains("stay in browse mode"), "{t}");
        assert_eq!(input_review(&manifest_with("")), "");
        // Chords that are never released are marked, not presented as keys the page gets.
        let c = manifest_with(
            "[[pass-keys]]\nid = 1\nchords = [\"up\", \"gorca+h\", \"tab\", \"shift+tab\", \"enter\"]\n\
             [[input]]\non = \"page\"\npass-keys = 1\n",
        );
        let t = input_review(&c);
        assert!(
            t.contains(
                "pass set 1 on the whole page: enter - passed to the page (depends on your keymap)"
            ),
            "{t}"
        );
        for ch in ["gorca+h", "tab", "shift+tab"] {
            assert!(
                t.contains(&format!(
                    "pass set 1 on the whole page: {ch} - ignored (never passed)"
                )),
                "{ch}: {t}"
            );
        }
        // Re-trust: widening a set shows up as an added entry carrying its set and scope.
        let b = manifest_with(
            "[[pass-keys]]\nid = 1\nchords = [\"up\", \"alt+down\", \"ctrl+k\"]\n\
             [[input]]\non = { watch = 4 }\nitems = \"browse\"\npass-keys = 1\n\
             [[input]]\non = \"page\"\npass-keys = 1\n",
        );
        let d = diff_manifests(&a, &b);
        assert!(
            d.contains("+ input pass set 1 on the whole page: ctrl+k"),
            "{d}"
        );
        assert!(
            d.contains("+ input pass set 1 on nodes matching selector 4: ctrl+k"),
            "{d}"
        );
    }

    /// Two sets swap their chord lists: the review lines per set read alike set by set, but the
    /// (set, scope, chord) tuples differ, so the re-trust diff is not empty.
    #[test]
    fn swapping_the_chord_lists_of_two_sets_is_a_change() {
        let rows = "[[input]]\non = { watch = 4 }\npass-keys = 1\n\
                    [[input]]\non = \"page\"\npass-keys = 2\n";
        let a = manifest_with(&format!(
            "[[pass-keys]]\nid = 1\nchords = [\"up\", \"down\"]\n\
             [[pass-keys]]\nid = 2\nchords = [\"alt+up\"]\n{rows}"
        ));
        let b = manifest_with(&format!(
            "[[pass-keys]]\nid = 1\nchords = [\"alt+up\"]\n\
             [[pass-keys]]\nid = 2\nchords = [\"up\", \"down\"]\n{rows}"
        ));
        let d = diff_manifests(&a, &b);
        assert!(!d.is_empty());
        assert!(
            d.contains("+ input pass set 2 on the whole page: up")
                && d.contains("- input pass set 1 on nodes matching selector 4: up"),
            "{d}"
        );
    }

    /// The same set, the same chords, moved from a container to the page: not an empty diff.
    #[test]
    fn moving_a_set_from_a_container_to_the_page_is_a_change() {
        let sets = "[[pass-keys]]\nid = 1\nchords = [\"up\", \"down\"]\n";
        let a = manifest_with(&format!(
            "{sets}[[input]]\non = {{ watch = 4 }}\npass-keys = 1\n"
        ));
        let b = manifest_with(&format!("{sets}[[input]]\non = \"page\"\npass-keys = 1\n"));
        let d = diff_manifests(&a, &b);
        assert!(!d.is_empty());
        assert!(
            d.contains("- input pass set 1 on nodes matching selector 4: up")
                && d.contains("+ input pass set 1 on the whole page: up"),
            "{d}"
        );
        // An unchanged package gives an empty diff.
        assert!(diff_manifests(&a, &a).is_empty());
    }

    #[test]
    fn json_strings_escape() {
        assert_eq!(json_str("a\"b\\c\n"), "\"a\\\"b\\\\c\\\\u{a}\"");
    }

    #[test]
    fn the_imported_abi_is_found_in_the_bytes() {
        assert_eq!(
            imported_abi(b"\0asm...gorca:ext/model@0.11.0\0\x01more").as_deref(),
            Some("gorca:ext@0.11.0")
        );
        assert_eq!(imported_abi(b"nothing"), None);
    }
}
