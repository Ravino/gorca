// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca debug graph-export`: persistent graph key management and read-only JSONL export
//! (ADR-0035 §2.10, GV-1/GV-3/GV-5).
//!
//! The persistent resolution key lives in the state directory (`graph-key`, mode 600, never
//! logged and not part of the diagnostics bundle, which lists its files explicitly). Exported
//! hashes use a per-run key derived deterministically from the persistent key
//! ([`export_per_run_key`]): repeated `gorca debug graph-export` runs on the same fixture and
//! state directory are byte-equal (G3), while exported hashes are still domain-separated from
//! the persistent `StablePath` hashes. The long-lived daemon keeps a fresh random per-run key
//! for every process (see [`install_keys`]); the trade-off between per-run decorrelation and
//! CLI determinism remains the owner question of ADR-0035 §6. The debug CLI runs as a
//! short-lived process, never in the Reader.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufWriter, Read as _, Write};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(test)]
use gorca_graph::build_snapshot;
use gorca_graph::{
    AppStableId, EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope, GraphSnapshot, Key,
    NodeInfo, NodeProvider, Privacy, build_snapshot_with_ids, key_from_hex, key_to_hex, random_key,
};
use gorca_model::{ConnectorId, DocId, Epoch, LocalId, NodeKey};
use serde_json::Value;

/// File name of the persistent resolution key in the state directory.
pub const KEY_FILE: &str = "graph-key";

/// The parsed `gorca debug graph-export` command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphExportCmd {
    /// `surface:<connector>:<serial>:<local>` | `doc:<id>` | `desktop` (optional with a fixture
    /// that names its own scope; a mismatch is an error).
    pub scope: Option<String>,
    /// Only `jsonl` is defined.
    pub format: String,
    /// Output file; `None` = stdout.
    pub out: Option<PathBuf>,
    /// Read-only fixture tree for tests and offline export (never required by the format itself).
    pub fixture: Option<PathBuf>,
    /// Caller node bound (default 50 000).
    pub max_nodes: usize,
    /// Overrides the state directory for the key file.
    pub state_dir: Option<PathBuf>,
}

impl Default for GraphExportCmd {
    fn default() -> Self {
        Self {
            scope: None,
            format: "jsonl".to_owned(),
            out: None,
            fixture: None,
            max_nodes: gorca_graph::DEFAULT_MAX_NODES,
            state_dir: None,
        }
    }
}

/// Parse the arguments after `debug graph-export`.
pub fn parse_debug_args<I: IntoIterator<Item = String>>(
    args: I,
) -> std::result::Result<GraphExportCmd, crate::cli::CliError> {
    use crate::cli::CliError;
    let mut cmd = GraphExportCmd::default();
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &'static str| -> std::result::Result<String, CliError> {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or(CliError::MissingValue(name))
        };
        match flag.as_str() {
            "--scope" => cmd.scope = Some(value("--scope")?),
            "--format" => cmd.format = value("--format")?,
            "--out" => cmd.out = Some(PathBuf::from(value("--out")?)),
            "--fixture" => cmd.fixture = Some(PathBuf::from(value("--fixture")?)),
            "--max-nodes" => {
                let v = value("--max-nodes")?;
                cmd.max_nodes = v.parse().map_err(|_| CliError::BadValue {
                    flag: "--max-nodes",
                    value: v,
                    expected: "a non-negative integer",
                })?;
            }
            "--state-dir" => cmd.state_dir = Some(PathBuf::from(value("--state-dir")?)),
            other => return Err(CliError::Unknown(format!("debug graph-export {other}"))),
        }
    }
    Ok(cmd)
}

/// Parse a scope argument (`surface:<connector>:<serial>:<local>`, `doc:<id>`, `desktop`).
pub fn parse_scope(text: &str) -> Result<GraphScope> {
    let t = text.trim();
    if t == "desktop" {
        return Ok(GraphScope::Desktop);
    }
    if let Some(rest) = t.strip_prefix("doc:") {
        let id: u32 = rest
            .parse()
            .map_err(|_| anyhow!("invalid document scope `{t}` (expected doc:<id>)"))?;
        return Ok(GraphScope::Document(DocId(id)));
    }
    if let Some(rest) = t.strip_prefix("surface:") {
        let parts: Vec<&str> = rest.split(':').collect();
        let (connector, serial, local) = match parts.as_slice() {
            [local] => (0u16, 0u32, parse_u64(local, t)?),
            [connector, serial, local] => (
                parse_u16(connector, t)?,
                pars_u32(serial, t)?,
                parse_u64(local, t)?,
            ),
            _ => {
                bail!("invalid surface scope `{t}` (expected surface:<connector>:<serial>:<local>)")
            }
        };
        return Ok(GraphScope::Surface(NodeKey {
            app: gorca_model::AppId {
                connector: ConnectorId(connector),
                serial,
            },
            local: LocalId(local),
        }));
    }
    bail!(
        "invalid scope `{t}` (expected desktop, doc:<id> or surface:<connector>:<serial>:<local>)"
    )
}

fn parse_u64(s: &str, whole: &str) -> Result<u64> {
    s.parse::<u64>()
        .map_err(|_| anyhow!("invalid number in scope `{whole}`"))
}
fn parse_u16(s: &str, whole: &str) -> Result<u16> {
    s.parse::<u16>()
        .map_err(|_| anyhow!("invalid number in scope `{whole}`"))
}
fn pars_u32(s: &str, whole: &str) -> Result<u32> {
    s.parse::<u32>()
        .map_err(|_| anyhow!("invalid number in scope `{whole}`"))
}

/// Path of the persistent key file in `state_dir`.
pub fn key_path(state_dir: &Path) -> PathBuf {
    state_dir.join(KEY_FILE)
}

/// Most bytes a key file may contain: 32 hex digits plus an optional newline (the read bound is
/// larger only to detect an oversized file without reading it whole).
const KEY_BYTES_MAX: usize = 65;
const KEY_TEXT_MAX: usize = 33;

fn key_is_oversized(buf: &[u8]) -> bool {
    buf.len() > KEY_TEXT_MAX
}

/// Read and validate an existing key file without following a symlink and without blocking on
/// a FIFO: `O_NOFOLLOW | O_NONBLOCK`, `fstat` on the open descriptor as a regular file, at most
/// 65 bytes read, and the mode tightened to 600 on that same descriptor. `Ok(None)` when absent.
fn read_key_file(path: &Path) -> Result<Option<Key>> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            bail!("graph key file is a symlink; refusing to use it")
        }
        Err(e) => return Err(e).context("opening graph key file"),
    };
    let meta = file.metadata().context("inspecting graph key file")?;
    if !meta.file_type().is_file() {
        bail!("graph key file is not a regular file; refusing to use it");
    }
    if meta.permissions().mode() & 0o077 != 0 {
        // `File::set_permissions` is `fchmod` on the already-open descriptor: no path race.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .context("tightening graph key permissions")?;
    }
    let mut buf = Vec::with_capacity(KEY_TEXT_MAX + 1);
    std::io::Read::by_ref(&mut file)
        .take(KEY_BYTES_MAX as u64)
        .read_to_end(&mut buf)
        .context("reading graph key file")?;
    if key_is_oversized(&buf) {
        bail!("graph key file is malformed");
    }
    let text = std::str::from_utf8(&buf).map_err(|_| anyhow!("graph key file is malformed"))?;
    let digits = text.strip_suffix('\n').unwrap_or(text);
    if digits.len() != 32 {
        bail!("graph key file is malformed");
    }
    key_from_hex(digits)
        .map(Some)
        .ok_or_else(|| anyhow!("graph key file is malformed"))
}

/// One complete temporary file in `state_dir`, mode 600, never following a symlink.
struct TempKeyFile {
    path: PathBuf,
}

impl Drop for TempKeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_temp_key(dir: &Path, hex: &str) -> Result<TempKeyFile> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..8u32 {
        let path = dir.join(format!(
            ".{KEY_FILE}.tmp-{}-{seq}-{attempt}",
            std::process::id()
        ));
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(e) => return Err(e).context("creating graph key file"),
        };
        let written = file
            .write_all(hex.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&path);
            return Err(e).context("writing graph key file");
        }
        return Ok(TempKeyFile { path });
    }
    Err(last
        .map_or_else(|| anyhow!("creating graph key file"), |e| anyhow!(e))
        .context("creating graph key file"))
}

/// Publish the temporary key at `path` with an atomic no-replace link; `Ok(false)` when another
/// process created the file first.
fn publish_key(temp: &TempKeyFile, path: &Path) -> Result<bool> {
    match std::fs::hard_link(&temp.path, path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).context("creating graph key file"),
    }
}

/// Load the persistent resolution key from `state_dir/graph-key`, creating it (mode 600) on
/// first use. Only regular files are accepted; FIFOs/devices/directories/symlinks are refused
/// without blocking, the read is bounded and the key material is never logged or included in an
/// error message. Creation writes a complete mode-600 temporary file and links it into place
/// without replacing a concurrent creator's key.
pub fn load_or_create_persistent_key(state_dir: &Path) -> Result<Key> {
    std::fs::create_dir_all(state_dir).context("creating state directory")?;
    let path = key_path(state_dir);
    if let Some(k) = read_key_file(&path)? {
        return Ok(k);
    }
    let key = random_key();
    let hex = key_to_hex(&key);
    let temp = create_temp_key(state_dir, &hex)?;
    if publish_key(&temp, &path)? {
        return Ok(key);
    }
    // Another process won the race; its key file is complete because it was published by link.
    read_key_file(&path)?.ok_or_else(|| anyhow!("graph key file disappeared while reading"))
}

/// Load/create the persistent key and fresh per-run key, and install them process-wide.
pub fn install_keys(state_dir: &Path) -> Result<GraphKeys> {
    let persistent = load_or_create_persistent_key(state_dir)?;
    let keys = GraphKeys::from_persistent(persistent);
    gorca_graph::set_process_keys(keys);
    Ok(keys)
}

/// Domain separation for the deterministic CLI export key (never the persistent key itself).
const EXPORT_KEY_DOMAIN: &[u8] = b"gorca-graph-cli-export-per-run-v1";

/// The per-run export key for the short-lived CLI: derived from the persistent install key with
/// two domain-separated SipHash-2-4 halves, so the same state directory yields the same export
/// key across processes (G3 byte-equal reruns) without exporting the persistent key's own
/// StablePath hashes. It is not used by the daemon's process-wide keys.
fn export_per_run_key(persistent: &Key) -> Key {
    let lo = gorca_graph::hash::hash64(persistent, EXPORT_KEY_DOMAIN, b"export-key-lo");
    let hi = gorca_graph::hash::hash64(persistent, EXPORT_KEY_DOMAIN, b"export-key-hi");
    let mut key = [0u8; 16];
    key[..8].copy_from_slice(&lo.to_le_bytes());
    key[8..].copy_from_slice(&hi.to_le_bytes());
    key
}

/// Load/create the keys for [`GraphExportCmd`] without changing the process globals. The
/// per-run key is deterministic from the persistent key so CLI exports are byte-equal for the
/// same input and state directory (ADR-0035 G3); the persistent key's hashes stay internal.
pub fn command_keys(cmd: &GraphExportCmd, fallback_state_dir: Option<&Path>) -> Result<GraphKeys> {
    let dir = cmd
        .state_dir
        .as_deref()
        .or(fallback_state_dir)
        .ok_or_else(|| {
            anyhow!("no state directory (pass --state-dir or set XDG_STATE_HOME/HOME)")
        })?;
    let persistent = load_or_create_persistent_key(dir)?;
    Ok(GraphKeys::from_parts(
        persistent,
        export_per_run_key(&persistent),
    ))
}

/// Build a snapshot from a fixture JSON tree and write JSONL to `out`.
pub fn run_graph_export<W: Write>(
    cmd: &GraphExportCmd,
    fallback_state_dir: Option<&Path>,
    out: &mut W,
) -> Result<()> {
    if cmd.format != "jsonl" {
        bail!("unsupported export format `{}` (only jsonl)", cmd.format);
    }
    let keys = command_keys(cmd, fallback_state_dir)?;
    let Some(fixture) = &cmd.fixture else {
        bail!(
            "no live graph source is attached to the short-lived CLI; pass --fixture PATH (a snapshot fixture) "
        );
    };
    let text = std::fs::read_to_string(fixture)
        .with_context(|| format!("reading fixture {}", fixture.display()))?;
    let val: Value = serde_json::from_str(&text).context("parsing fixture JSON")?;
    let snap = snapshot_from_fixture(&val, cmd, keys)?;
    gorca_graph::write_jsonl(&snap, out).context("writing JSONL")?;
    Ok(())
}

/// Execute the command against stdout or `--out` (created mode 600).
pub fn execute(cmd: &GraphExportCmd, fallback_state_dir: Option<&Path>) -> Result<()> {
    if let Some(path) = &cmd.out {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut w = BufWriter::new(f);
        run_graph_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    } else {
        let stdout = std::io::stdout();
        let mut w = BufWriter::new(stdout.lock());
        run_graph_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    }
    Ok(())
}

/// Raw fixture fields of one node, aligned with the built snapshot (content export only).
#[derive(Clone, Debug)]
pub(crate) struct FixtureRaw {
    pub name: Option<String>,
    pub description: Option<String>,
    pub text: Option<String>,
    pub secret: bool,
}

/// Load a fixture file and build its GV snapshot (shared by graph-export and field-export).
pub(crate) fn load_fixture_snapshot(
    fixture: &Path,
    scope: Option<&str>,
    max_nodes: usize,
    keys: GraphKeys,
) -> Result<GraphSnapshot> {
    let text = std::fs::read_to_string(fixture)
        .with_context(|| format!("reading fixture {}", fixture.display()))?;
    let val: Value = serde_json::from_str(&text).context("parsing fixture JSON")?;
    snapshot_from_fixture_parts(&val, scope, max_nodes, keys)
}

/// Load a fixture snapshot together with the raw fields aligned to snapshot node order and the
/// fixture's application privacy metadata (fixture-only content export).
pub(crate) fn load_fixture_with_raw(
    fixture: &Path,
    scope: Option<&str>,
    max_nodes: usize,
    keys: GraphKeys,
) -> Result<(GraphSnapshot, Vec<FixtureRaw>, GraphMeta)> {
    let text = std::fs::read_to_string(fixture)
        .with_context(|| format!("reading fixture {}", fixture.display()))?;
    let val: Value = serde_json::from_str(&text).context("parsing fixture JSON")?;
    let (snap, raw, meta) = fixture_parts_with_raw(&val, scope, max_nodes, keys)?;
    Ok((snap, raw, meta))
}

fn snapshot_from_fixture(
    v: &Value,
    cmd: &GraphExportCmd,
    keys: GraphKeys,
) -> Result<GraphSnapshot> {
    snapshot_from_fixture_parts(v, cmd.scope.as_deref(), cmd.max_nodes, keys)
}

fn snapshot_from_fixture_parts(
    v: &Value,
    scope: Option<&str>,
    max_nodes: usize,
    keys: GraphKeys,
) -> Result<GraphSnapshot> {
    let (snap, _, _) = fixture_parts_with_raw(v, scope, max_nodes, keys)?;
    Ok(snap)
}

fn fixture_parts_with_raw(
    v: &Value,
    scope: Option<&str>,
    max_nodes: usize,
    keys: GraphKeys,
) -> Result<(GraphSnapshot, Vec<FixtureRaw>, GraphMeta)> {
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow!("fixture must be a JSON object"))?;
    let fixture_scope = obj
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("fixture needs a string `scope`"))?;
    let fscope = parse_scope(fixture_scope)?;
    if let Some(s) = scope {
        let requested = parse_scope(s)?;
        if requested != fscope {
            bail!("--scope does not match the fixture scope");
        }
    }
    let meta = match obj.get("meta") {
        Some(m) => {
            let mo = m
                .as_object()
                .ok_or_else(|| anyhow!("meta must be an object"))?;
            let app = mo.get("app").and_then(Value::as_str).unwrap_or("unknown");
            let toolkit = mo
                .get("toolkit")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let sensitive = mo
                .get("app_sensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            GraphMeta::new(
                AppStableId::from_name(app),
                gorca_graph::toolkit_code(toolkit),
                sensitive,
            )
        }
        None => GraphMeta::default(),
    };
    let epoch = Epoch(obj.get("epoch").and_then(Value::as_u64).unwrap_or(0));
    let revision = obj.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let arr = obj
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("fixture needs a `nodes` array"))?;
    let mut nodes = Vec::with_capacity(arr.len());
    for (i, n) in arr.iter().enumerate() {
        let no = n
            .as_object()
            .ok_or_else(|| anyhow!("node {i} must be an object"))?;
        let id = no
            .get("id")
            .and_then(Value::as_u64)
            .unwrap_or(u64::try_from(i).unwrap_or(0));
        let role = no
            .get("role")
            .and_then(Value::as_u64)
            .and_then(|r| u16::try_from(r).ok())
            .unwrap_or(0);
        let parent = no.get("parent").and_then(Value::as_u64);
        let bounds = match no.get("bounds").and_then(Value::as_array) {
            Some(b) if b.len() == 4 => {
                let mut out = [0i32; 4];
                for (j, x) in b.iter().enumerate() {
                    out[j] = x
                        .as_i64()
                        .and_then(|v| i32::try_from(v).ok())
                        .ok_or_else(|| anyhow!("node {id}: invalid bounds"))?;
                }
                Some(out)
            }
            _ => None,
        };
        nodes.push(FNode {
            id,
            parent,
            role,
            name: no.get("name").and_then(Value::as_str).map(str::to_owned),
            description: no
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            text: no.get("text").and_then(Value::as_str).map(str::to_owned),
            bounds,
            secret: no.get("secret").and_then(Value::as_bool).unwrap_or(false),
            sem_flags: no
                .get("sem_flags")
                .and_then(Value::as_u64)
                .and_then(|f| u32::try_from(f).ok())
                .unwrap_or(0),
            struct_flags: no
                .get("struct_flags")
                .and_then(Value::as_u64)
                .and_then(|f| u8::try_from(f).ok())
                .unwrap_or(0),
            struct_known: no
                .get("struct_known")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            sem_rev: no
                .get("sem_rev")
                .and_then(Value::as_u64)
                .and_then(|r| u32::try_from(r).ok())
                .unwrap_or(0),
        });
    }
    let mut relations: HashMap<u64, Vec<(EdgeKind, u64)>> = HashMap::new();
    if let Some(rs) = obj.get("relations").and_then(Value::as_array) {
        for r in rs {
            let a = r
                .as_array()
                .ok_or_else(|| anyhow!("relation must be [from, kind, to]"))?;
            if a.len() != 3 {
                bail!("relation must be [from, kind, to]");
            }
            let from = a[0].as_u64().ok_or_else(|| anyhow!("relation from"))?;
            let kindname = a[1].as_str().ok_or_else(|| anyhow!("relation kind"))?;
            let to = a[2].as_u64().ok_or_else(|| anyhow!("relation to"))?;
            let kind = match kindname {
                "labelled_by" => EdgeKind::LabelledBy,
                "described_by" => EdgeKind::DescribedBy,
                "controls" => EdgeKind::Controls,
                "flows_to" => EdgeKind::FlowsTo,
                _ => bail!("unknown relation kind `{kindname}`"),
            };
            relations.entry(from).or_default().push((kind, to));
        }
    }
    let raw_by_id: HashMap<u64, FixtureRaw> = nodes
        .iter()
        .map(|n| {
            (
                n.id,
                FixtureRaw {
                    name: n.name.clone(),
                    description: n.description.clone(),
                    text: n.text.clone(),
                    secret: n.secret,
                },
            )
        })
        .collect();
    let provider = FixtureProvider::new(nodes, relations, meta, revision)?;
    let (snap, ids) = build_snapshot_with_ids(
        &provider,
        fscope,
        GraphLimits {
            max_nodes,
            include_geometry: true,
        },
        keys,
        epoch,
    );
    let raw = ids
        .iter()
        .map(|id| {
            raw_by_id.get(id).cloned().unwrap_or(FixtureRaw {
                name: None,
                description: None,
                text: None,
                secret: false,
            })
        })
        .collect();
    Ok((snap, raw, meta))
}

#[derive(Clone, Debug)]
struct FNode {
    id: u64,
    parent: Option<u64>,
    role: u16,
    name: Option<String>,
    description: Option<String>,
    text: Option<String>,
    bounds: Option<[i32; 4]>,
    secret: bool,
    sem_flags: u32,
    struct_flags: u8,
    struct_known: bool,
    sem_rev: u32,
}

struct FixtureProvider {
    nodes: Vec<FNode>,
    index: HashMap<u64, usize>,
    children: Vec<Vec<u64>>,
    relations: HashMap<u64, Vec<(EdgeKind, u64)>>,
    root: Option<u64>,
    meta: GraphMeta,
    revision: u64,
}

impl FixtureProvider {
    fn new(
        nodes: Vec<FNode>,
        relations: HashMap<u64, Vec<(EdgeKind, u64)>>,
        meta: GraphMeta,
        revision: u64,
    ) -> Result<Self> {
        let mut index = HashMap::with_capacity(nodes.len());
        for (i, n) in nodes.iter().enumerate() {
            if index.insert(n.id, i).is_some() {
                bail!("duplicate node id {}", n.id);
            }
        }
        let mut children = vec![Vec::new(); nodes.len()];
        let mut root = None;
        for (i, n) in nodes.iter().enumerate() {
            if let Some(p) = n.parent {
                let pi = *index
                    .get(&p)
                    .ok_or_else(|| anyhow!("node {} has unknown parent {p}", n.id))?;
                children[pi].push(n.id);
            } else if root.replace(n.id).is_some() {
                bail!("fixture has more than one root");
            }
            let _ = i;
        }
        Ok(Self {
            nodes,
            index,
            children,
            relations,
            root,
            meta,
            revision,
        })
    }
}

impl NodeProvider for FixtureProvider {
    type Id = u64;

    fn root(&self) -> Option<u64> {
        self.root
    }

    fn children(&self, id: u64, f: &mut dyn FnMut(u64)) {
        if let Some(&i) = self.index.get(&id) {
            for &c in &self.children[i] {
                f(c);
            }
        }
    }

    fn child_count(&self, id: u64) -> u16 {
        self.index.get(&id).map_or(0, |&i| {
            u16::try_from(self.children[i].len()).unwrap_or(u16::MAX)
        })
    }

    fn parent(&self, id: u64) -> Option<u64> {
        if self.root == Some(id) {
            return None;
        }
        self.index.get(&id).and_then(|&i| self.nodes[i].parent)
    }

    fn sibling_index(&self, id: u64) -> u16 {
        if self.root == Some(id) {
            return 0;
        }
        let Some(&i) = self.index.get(&id) else {
            return 0;
        };
        let role = self.nodes[i].role;
        let Some(parent) = self.nodes[i].parent else {
            return 0;
        };
        let Some(&pi) = self.index.get(&parent) else {
            return 0;
        };
        let mut idx = 0u16;
        for &c in &self.children[pi] {
            if c == id {
                break;
            }
            if self
                .index
                .get(&c)
                .is_some_and(|&ci| self.nodes[ci].role == role)
            {
                idx = idx.saturating_add(1);
            }
        }
        idx
    }

    fn with_info(&self, id: u64, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        let Some(&i) = self.index.get(&id) else {
            return false;
        };
        let n = &self.nodes[i];
        let info = NodeInfo {
            role: n.role,
            sem_flags: n.sem_flags,
            struct_flags: n.struct_flags,
            struct_known: n.struct_known,
            name: n.name.as_deref(),
            description: n.description.as_deref(),
            text: n.text.as_deref(),
            bounds: n.bounds,
            sem_rev: n.sem_rev,
            secret: n.secret,
        };
        f(&info);
        true
    }

    fn role(&self, id: u64) -> Option<u16> {
        self.index.get(&id).map(|&i| self.nodes[i].role)
    }

    fn relations(&self, id: u64, f: &mut dyn FnMut(EdgeKind, u64)) {
        if let Some(rs) = self.relations.get(&id) {
            for &(k, to) in rs {
                f(k, to);
            }
        }
    }

    fn app(&self) -> AppStableId {
        self.meta.app
    }

    fn toolkit(&self) -> u8 {
        self.meta.toolkit
    }

    fn privacy(&self) -> Privacy {
        Privacy {
            app_sensitive: self.meta.app_sensitive,
            terminal_content_allowed: false,
        }
    }

    fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn tmpdir(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let d =
            std::env::temp_dir().join(format!("gorca-graph-test-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).expect("tmpdir");
        d
    }

    fn fixture_with_canaries(dir: &Path) -> PathBuf {
        let p = dir.join("fixture.json");
        let j = r#"{
          "scope": "doc:4",
          "revision": 9,
          "meta": {"app": "firefox.desktop", "toolkit": "gecko", "app_sensitive": false},
          "nodes": [
            {"id": 1, "parent": null, "role": 21, "name": "Page"},
            {"id": 2, "parent": 1, "role": 70, "name": "password-canary", "text": "hunter2-canary", "secret": true},
            {"id": 3, "parent": 1, "role": 81, "name": "Password:", "text": "x11-canary"},
            {"id": 4, "parent": 1, "role": 78, "name": "terminal-canary", "text": "term-line-canary"}
          ],
          "relations": []
        }"#;
        std::fs::write(&p, j).expect("fixture");
        p
    }

    #[test]
    fn key_file_is_mode_600_reused_and_not_logged() {
        let dir = tmpdir("key");
        let k1 = load_or_create_persistent_key(&dir).expect("key1");
        let path = key_path(&dir);
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read").trim().len(),
            32
        );
        let k2 = load_or_create_persistent_key(&dir).expect("key2");
        assert_eq!(k1, k2);
        let g = GraphKeys::from_persistent(k1);
        assert_eq!(format!("{g:?}"), "GraphKeys(..)");
        assert!(!format!("{g:?}").contains(&key_to_hex(&k1)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn key_loader_refuses_fifo_symlink_directory_oversized_and_tightens_mode() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        use std::time::Instant;

        let dir = tmpdir("safety");
        let path = key_path(&dir);
        // A FIFO must be refused without blocking (no writer ever opens it).
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo");
        assert!(made.success(), "mkfifo");
        let start = Instant::now();
        let err = load_or_create_persistent_key(&dir).expect_err("FIFO");
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "FIFO blocked for {:?}",
            start.elapsed()
        );
        assert!(err.to_string().contains("not a regular file"), "{err}");
        std::fs::remove_file(&path).expect("remove fifo");

        // A directory at the key path is refused. A device opened by opening the path is
        // not needed: fstat on the descriptor refuses every non-regular type.
        std::fs::create_dir(&path).expect("dir");
        let err = load_or_create_persistent_key(&dir).expect_err("directory");
        assert!(err.to_string().contains("not a regular file"), "{err}");
        std::fs::remove_dir(&path).expect("remove dir");

        // A symlink is refused, and the target (mode 0660) is untouched.
        let target = dir.join("target");
        let victim_hex = key_to_hex(&random_key());
        std::fs::write(&target, format!("{victim_hex}\n")).expect("target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o660)).expect("mode");
        symlink(&target, &path).expect("symlink");
        let err = load_or_create_persistent_key(&dir).expect_err("symlink");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            std::fs::metadata(&target)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o660,
            "target mode unchanged"
        );
        std::fs::remove_file(&path).expect("remove symlink");

        // Malformed and oversized files are refused without echoing key material.
        let malformed = "z".repeat(32);
        std::fs::write(&path, &malformed).expect("write malformed");
        let err = load_or_create_persistent_key(&dir).expect_err("malformed");
        assert!(err.to_string().contains("malformed"), "{err}");
        assert!(!err.to_string().contains(&malformed));
        let huge = "a".repeat(128);
        std::fs::write(&path, &huge).expect("write huge");
        let err = load_or_create_persistent_key(&dir).expect_err("oversized");
        assert!(err.to_string().contains("malformed"), "{err}");
        assert!(!err.to_string().contains(&huge));

        // A valid key with loose mode is accepted and tightened to 0600 on the open fd.
        let hex = key_to_hex(&random_key());
        std::fs::write(&path, format!("{hex}\n")).expect("write key");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).expect("mode");
        let key = load_or_create_persistent_key(&dir).expect("load");
        assert_eq!(key_from_hex(&hex), Some(key));
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o600,
            "loose key mode tightened"
        );
        // A key without trailing newline is accepted too.
        std::fs::write(&path, &hex).expect("write no newline");
        assert_eq!(load_or_create_persistent_key(&dir).expect("load"), key);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_key_creation_publishes_one_complete_key() {
        let dir = tmpdir("race");
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let dir = dir.clone();
                let barrier = &barrier;
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    load_or_create_persistent_key(&dir).expect("create key")
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("thread"))
                .collect::<Vec<_>>()
        });
        assert_eq!(results[0], results[1], "both callers see the same key");
        let files: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            files,
            vec![std::ffi::OsString::from(KEY_FILE)],
            "no temp left"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cli_export_key_is_deterministic_domain_separated_and_state_dir_bound() {
        let dir = tmpdir("detkey");
        let cmd = GraphExportCmd {
            state_dir: Some(dir.clone()),
            ..GraphExportCmd::default()
        };
        let k1 = command_keys(&cmd, None).expect("keys 1");
        let k2 = command_keys(&cmd, None).expect("keys 2");
        assert_eq!(k1.persistent(), k2.persistent());
        assert_eq!(
            k1.per_run(),
            k2.per_run(),
            "same state directory gives a deterministic export key"
        );
        assert_ne!(
            k1.per_run(),
            k1.persistent(),
            "exported hashes are not the persistent StablePath hashes"
        );
        let other = tmpdir("detkey2");
        let k3 = command_keys(
            &GraphExportCmd {
                state_dir: Some(other.clone()),
                ..GraphExportCmd::default()
            },
            None,
        )
        .expect("keys 3");
        assert_ne!(k1.persistent(), k3.persistent());
        assert_ne!(k1.per_run(), k3.per_run());
        let fixture = fixture_with_canaries(&dir);
        let export = GraphExportCmd {
            scope: Some("doc:4".to_owned()),
            format: "jsonl".to_owned(),
            fixture: Some(fixture),
            state_dir: Some(dir.clone()),
            ..GraphExportCmd::default()
        };
        let mut a = Vec::new();
        let mut b = Vec::new();
        run_graph_export(&export, None, &mut a).expect("a");
        run_graph_export(&export, None, &mut b).expect("b");
        assert_eq!(a, b, "two CLI runs on the same fixture are byte-equal");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&other).ok();
    }

    #[test]
    fn fixture_export_is_redacted_and_deterministic_with_streaming_jsonl() {
        let dir = tmpdir("export");
        let fixture = fixture_with_canaries(&dir);
        let cmd = GraphExportCmd {
            scope: Some("doc:4".to_owned()),
            format: "jsonl".to_owned(),
            out: None,
            fixture: Some(fixture),
            max_nodes: 50_000,
            state_dir: Some(dir.clone()),
        };
        let mut a = Vec::new();
        run_graph_export(&cmd, None, &mut a).expect("export a");
        // G3: repeated CLI exports of the same fixture and state dir are byte-equal (the per-run
        // export key is derived deterministically from the persistent key).
        let mut a2 = Vec::new();
        run_graph_export(&cmd, None, &mut a2).expect("export a2");
        assert_eq!(a, a2, "CLI export is byte-equal for the same input");
        assert!(!a.is_empty());
        // Determinism for the same explicit keys too.
        let persistent = load_or_create_persistent_key(&dir).expect("key");
        let fixed = GraphKeys::from_parts(persistent, [7; 16]);
        let val: Value = serde_json::from_str(
            &std::fs::read_to_string(cmd.fixture.as_ref().expect("fixture")).expect("read fixture"),
        )
        .expect("json");
        let s1 = snapshot_from_fixture(&val, &cmd, fixed).expect("s1");
        let s2 = snapshot_from_fixture(&val, &cmd, fixed).expect("s2");
        let mut b = Vec::new();
        gorca_graph::write_jsonl(&s2, &mut b).expect("write s2");
        let mut c = Vec::new();
        gorca_graph::write_jsonl(&s1, &mut c).expect("write s1");
        assert_eq!(b, c);
        let text = String::from_utf8(a).expect("utf8");
        for canary in [
            "password-canary",
            "hunter2-canary",
            "Password:",
            "x11-canary",
            "terminal-canary",
            "term-line-canary",
        ] {
            assert!(!text.contains(canary), "leaked {canary}");
        }
        // Lines: 4 node lines + 4 edges (Child x3, FlowNext x3? count) and no raw text.
        assert!(text.lines().all(|l| l.starts_with("{\"kind\":")));
        assert!(text.contains("\"redacted\":true"));
        // Truncation deterministic.
        let mut trunc_cmd = cmd.clone();
        trunc_cmd.max_nodes = 2;
        let mut t1 = Vec::new();
        run_graph_export(&trunc_cmd, None, &mut t1).expect("trunc");
        let st = String::from_utf8(t1).expect("utf8");
        assert!(
            st.lines()
                .filter(|l| l.contains("\"kind\":\"node\""))
                .count()
                <= 2
        );
        // Output file is created mode 600.
        let out = dir.join("out.jsonl");
        let mut file_cmd = cmd.clone();
        file_cmd.out = Some(out.clone());
        execute(&file_cmd, None).expect("execute");
        let mode = std::fs::metadata(&out).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn x11_prompt_state_carries_across_fixture_nodes_in_jsonl() {
        let dir = tmpdir("x11sib");
        let p = dir.join("fixture.json");
        std::fs::write(
            &p,
            r#"{"scope":"doc:4","meta":{"app":"firefox.desktop","toolkit":"gecko"},
                "nodes":[
                  {"id":1,"role":21,"name":"Page"},
                  {"id":2,"parent":1,"role":81,"name":"Password:"},
                  {"id":3,"parent":1,"role":81,"name":"hunter2-canary"},
                  {"id":4,"parent":1,"role":81,"name":"second-line-canary"},
                  {"id":5,"parent":1,"role":81,"name":"third-line-canary"},
                  {"id":6,"parent":1,"role":81,"name":"ordinary-after"}
                ]}"#,
        )
        .expect("fixture");
        let cmd = GraphExportCmd {
            fixture: Some(p),
            state_dir: Some(dir.clone()),
            ..GraphExportCmd::default()
        };
        let mut out = Vec::new();
        run_graph_export(&cmd, None, &mut out).expect("export");
        let text = String::from_utf8(out).expect("utf8");
        for canary in [
            "Password:",
            "hunter2-canary",
            "second-line-canary",
            "third-line-canary",
        ] {
            assert!(!text.contains(canary), "leaked {canary}");
        }
        let mut redacted = 0;
        for line in text.lines().filter(|l| l.contains("\"kind\":\"node\"")) {
            let v: Value = serde_json::from_str(line).expect("json line");
            let red = v["redacted"].as_bool().expect("redacted");
            if red {
                redacted += 1;
                assert_eq!(v["name_len"], 0);
                assert_eq!(v["desc_len"], 0);
                assert_eq!(v["text_len"], 0);
                assert_eq!(v["name_hash"], 0);
                assert_eq!(v["desc_hash"], 0);
                assert_eq!(v["stable_hash"], 0);
            }
            if v["name_len"] == 14 && v["redacted"] == false {
                // ordinary-after: length is the only information, names never appear.
            }
        }
        assert_eq!(redacted, 4, "prompt + three covered lines are redacted");
        assert_eq!(text.matches("\"kind\":\"node\"").count(), 6);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn x5_meta_redacts_every_fixture_record() {
        let dir = tmpdir("x5");
        let p = dir.join("fixture.json");
        std::fs::write(
            &p,
            r#"{"scope":"desktop","meta":{"app":"vault","toolkit":"gtk","app_sensitive":true},
                "nodes":[{"id":1,"role":79,"name":"secret-app"},{"id":2,"parent":1,"role":8,"name":"canary"}]}"#,
        )
        .expect("fixture");
        let cmd = GraphExportCmd {
            fixture: Some(p),
            state_dir: Some(dir.clone()),
            ..GraphExportCmd::default()
        };
        let mut out = Vec::new();
        run_graph_export(&cmd, None, &mut out).expect("export");
        let text = String::from_utf8(out).expect("utf8");
        assert!(!text.contains("secret-app") && !text.contains("canary"));
        assert_eq!(text.matches("\"redacted\":true").count(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn x11_prompt_redacts_fixture_stable_paths_with_daemon_persistent_key() {
        let dir = tmpdir("x11path");
        let persistent = load_or_create_persistent_key(&dir).expect("key");
        let keys = GraphKeys::from_parts(persistent, [0x24; 16]);
        let fnode = |id: u64, parent: Option<u64>, role: u16, name: &str| FNode {
            id,
            parent,
            role,
            name: Some(name.to_owned()),
            description: None,
            text: None,
            bounds: None,
            secret: false,
            sem_flags: 0,
            struct_flags: 0,
            struct_known: true,
            sem_rev: 0,
        };
        let nodes = vec![
            fnode(1, None, 21, "Page"),
            fnode(2, Some(1), 81, "Password:"),
            fnode(3, Some(1), 81, "hunter2-canary"),
            fnode(4, Some(1), 81, "second-line-canary"),
            fnode(5, Some(1), 81, "ordinary-after"),
            fnode(6, Some(3), 81, "descendant-canary"),
        ];
        let provider = FixtureProvider::new(
            nodes,
            std::collections::HashMap::new(),
            GraphMeta::new(
                AppStableId::from_name("firefox.desktop"),
                gorca_graph::TOOLKIT_GECKO,
                false,
            ),
            9,
        )
        .expect("fixture");
        let canary_step =
            u32::try_from(gorca_graph::hash::hash64(&persistent, b"name", b"hunter2-canary") >> 32)
                .expect("u32");
        let value = gorca_graph::StablePath::of(&provider, 3, keys).expect("value path");
        let descendant = gorca_graph::StablePath::of(&provider, 6, keys).expect("desc path");
        let second = gorca_graph::StablePath::of(&provider, 4, keys).expect("second path");
        let ordinary = gorca_graph::StablePath::of(&provider, 5, keys).expect("ordinary path");
        let value_step = value.steps[usize::from(value.depth) - 1];
        assert_eq!(value_step.name_hash, 0);
        assert_ne!(
            value_step.name_hash, canary_step,
            "persistent hash oracle for the covered value"
        );
        for i in 0..usize::from(descendant.depth) {
            assert_eq!(descendant.steps[i].name_hash, 0, "descendant step {i}");
        }
        assert_eq!(second.steps[usize::from(second.depth) - 1].name_hash, 0);
        assert_ne!(ordinary.steps[usize::from(ordinary.depth) - 1].name_hash, 0);
        let s = build_snapshot(
            &provider,
            GraphScope::Document(DocId(1)),
            GraphLimits::default(),
            keys,
            Epoch::ZERO,
        );
        // Pre-order: 0 root, 1 prompt, 2 value, 3 descendant, 4 second, 5 ordinary.
        for i in 1..=4 {
            let n = s.nodes[i];
            assert!(n.redacted, "fixture snapshot node {i} must be redacted");
            assert_eq!(
                (n.name_len, n.desc_len, n.text_len),
                (0, 0, 0),
                "node {i} leaks a length"
            );
            assert_eq!(
                (n.name_hash, n.desc_hash, n.stable_hash),
                (0, 0, 0),
                "node {i} leaks a hash"
            );
        }
        assert!(!s.nodes[5].redacted);
        let out = String::from_utf8(gorca_graph::to_jsonl(&s)).expect("utf8");
        for canary in [
            "Password:",
            "hunter2-canary",
            "descendant-canary",
            "second-line-canary",
        ] {
            assert!(!out.contains(canary), "leaked {canary}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_scope_and_args_accept_the_adr_forms() {
        assert_eq!(parse_scope("desktop").expect("d"), GraphScope::Desktop);
        assert_eq!(
            parse_scope("doc:12").expect("doc"),
            GraphScope::Document(DocId(12))
        );
        let s = parse_scope("surface:1:2:3").expect("surface");
        assert!(
            matches!(s, GraphScope::Surface(k) if k.app.connector == ConnectorId(1) && k.app.serial == 2 && k.local == LocalId(3))
        );
        let c = parse_debug_args([
            "--scope=doc:2".to_owned(),
            "--format=jsonl".to_owned(),
            "--out=/tmp/x".to_owned(),
        ])
        .expect("args");
        assert_eq!(c.scope.as_deref(), Some("doc:2"));
        assert_eq!(c.out, Some(PathBuf::from("/tmp/x")));
    }
}
