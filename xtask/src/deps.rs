// SPDX-License-Identifier: GPL-3.0-or-later
//! Dependency-direction rules from ADR-0001 section 11, evaluated on the resolved dependency
//! graph (production edges only: normal and build dependencies; dev-dependencies are test-only
//! and may use anything).
//!
//! 1. Neutral crates must not depend, even transitively, on `atspi*`, `zbus*`, `accesskit*`,
//!    `wayland-*`, `wasmtime*` or `reis`/libei bindings.
//! 2. Only `gorca-dbus`, `gorca-shell-helper` (ADR-0025), `gorca-connector-atspi`, `gorca-doc-source-atspi`, `gorca-input-mutter`,
//!    `gorca-input-inject`, `gorca-daemon` and the B-6 harness `gorca-bench-web` may depend on `zbus`. Only `gorca-connector-atspi` may depend on `atspi*`; only `gorca-connector-accesskit` may depend on `accesskit*`.
//! 3. `gorca-core` must not depend on any `gorca-connector-*`, `gorca-speech-*`, `gorca-input-*`
//!    (except `-api`) or `gorca-ext-host`. Only `gorca-daemon` wires concrete implementations.
//! 4. `gorca-model`, `gorca-doc` and `gorca-text` must not depend on `tokio`.
//! 5. Extensions depend only on `gorca-ext-api` (which re-exports the pure leaf `gorca-i18n`
//!    for message references, ADR-0010).
//! 9. The WASM runtime is confined (M5): only `gorca-ext-host` and `gorca-plugin-host` may depend on `wasmtime*`, only
//!    `gorca-ext-api` (for the `wasm32` component build) on `wit-bindgen*`, and the host must not
//!    reach `zbus*` or `atspi*` (an extension sees the core's types, never a connector's).
//!
//! 10. Only `gorca-connector-atspi` and `gorca-doc-source-atspi` may depend on
//!     `gorca-sem-atspi`; `gorca-fuse`, `gorca-fact-api` and `gorca-sem-atspi` are transport-neutral,
//!     and `gorca-fuse` and `gorca-sem-atspi` are tokio-free (M22a).
//!
//! 11. Fused entries are read through `Ivm::entry_view` only; `entry_unmasked` is for the engine's
//!     own tests and is banned outside `gorca-fuse` (see `entryrule`).
//!
//! 14. Only `gorca-connector-accesskit` may depend on `gorca-sem-accesskit`; the AccessKit
//!     normaliser runs in the AccessKit connector, never in the core (ADR-0014 section 3.6).
//!
//! 12. `toml_edit` must not be built with its `unbounded` feature: the parser's own recursion
//!     limit (80 levels) is what bounds a hostile plugin manifest on any thread stack
//!     (ADR-0031 12a review R2-1), so a feature unified in by any crate fails the build.
//!
//! 15. Pure representation layer (ADR-0036 section 5.1): `gorca-represent` may depend only on
//!     `gorca-model` and `gorca-graph`; no transport, connector, hot-path or external crate.
//!
//! 16. Layer contract crate (ADR-0039 section 3.3): `gorca-layer` is neutral and tokio-free and
//!     may depend only on `gorca-model`, `serde` and `thiserror`; no runtime/transport crate.
//!
//! 17. Pure experience heuristics and model (ADR-0039 section 4): `gorca-exp` is neutral and
//!     tokio-free and may depend only on `gorca-layer`, `gorca-cpu`, `gorca-map`, `gorca-vector`,
//!     `sha2`, `smallvec` and `thiserror`.
//! 18. Pure SOM map engine (ADR-0039 section 5): `gorca-map` is neutral and tokio-free and may
//!     depend only on `gorca-vector`, `gorca-cpu`, `smallvec` and `thiserror`.
//!
//! Rules 6 and 7 (lints, release profile) are enforced by `Cargo.toml` and clippy.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, Result};
use cargo_metadata::{DependencyKind, MetadataCommand};

/// Crates that must stay transport-neutral (rule 1).
const NEUTRAL: &[&str] = &[
    "gorca-model",
    "gorca-ingress",
    "gorca-mirror",
    "gorca-connector-api",
    "gorca-doc-source-api",
    "gorca-doc",
    "gorca-text",
    "gorca-output-api",
    "gorca-braille",
    "gorca-input-api",
    "gorca-core",
    "gorca-speech",
    "gorca-config",
    // Semantic fusion (ADR-0022, ADR-0024): pure model-level crates.
    "gorca-fuse",
    "gorca-fact-api",
    "gorca-sem-atspi",
    "gorca-sem-accesskit",
    // Shared identity /proc and helper client logic: no transport, no runtime (ADR-0014 §3.4).
    "gorca-identity",
    // The presentation pipeline reads the fused model only (M22b1).
    "gorca-present",
    "gorca-present-ir",
    // The extension API is what a WASM extension links: no transport, no runtime.
    "gorca-ext-api",
    // GV-1..GV-5 graph seams (ADR-0035 2.10): pure data and hashing, no transport, no runtime.
    "gorca-graph",
    // Presentation-field math (ADR-0036): pure deterministic fixed-point math, no runtime.
    "gorca-represent",
    // Mini vectors and content-keyed features (ADR-0036 0.6c): pure RAM-only arithmetic.
    "gorca-vector",
    "gorca-features",
    // Content-backend math (ADR-0037): pure deterministic model-free arithmetic.
    "gorca-content",
    // Layer contracts and experience heuristics (ADR-0039): pure, no runtime.
    "gorca-layer",
    "gorca-exp",
    "gorca-map",
    // Runtime CPU dispatch (ADR-0027, ADR-0038): detection and kernels only.
    "gorca-cpu",
];
const MAY_USE_ZBUS: &[&str] = &[
    "gorca-dbus",
    "gorca-shell-helper",
    "gorca-connector-atspi",
    "gorca-input-mutter",
    "gorca-input-inject",
    "gorca-daemon",
    // Web document source over P2P (ADR-0003 section 6.2). It talks raw D-Bus to the browser's
    // own P2P socket and never links the `atspi` crate.
    "gorca-doc-source-atspi",
    // B-6 harness: hosts the AT-SPI arm and a bus listener, test-only.
    "gorca-bench-web",
    // B-1 harness fake application (tests/harness/b1/fakeapp): serves the AT-SPI interfaces.
    "b1-fakeapp",
];
const MAY_USE_ATSPI: &[&str] = &["gorca-connector-atspi"];
const TOKIO_FREE: &[&str] = &[
    "gorca-model",
    "gorca-doc",
    "gorca-text",
    "gorca-config",
    "gorca-fuse",
    "gorca-sem-atspi",
    "gorca-sem-accesskit",
    "gorca-identity",
    "gorca-present-ir",
    "gorca-graph",
    "gorca-represent",
    "gorca-vector",
    "gorca-features",
    "gorca-content",
    "gorca-braille",
    "gorca-layer",
    "gorca-exp",
    "gorca-map",
    "gorca-cpu",
];
/// Pure seam crates may depend only on the model (never on a hot-path or runtime crate).
const MODEL_ONLY: &[&str] = &["gorca-graph"];
/// Rule 15 (ADR-0036 §5.1): pure representation-layer dependency allowlists.
const REPRESENT_ALLOWED: &[(&str, &[&str])] = &[
    ("gorca-represent", &["gorca-model", "gorca-graph"]),
    ("gorca-vector", &["smallvec", "gorca-cpu"]),
    (
        "gorca-content",
        &[
            "gorca-vector",
            "smallvec",
            "gorca-cpu",
            "serde_json",
            "sha2",
            "thiserror",
        ],
    ),
    // ADR-0038 section 2.3: gorca-cpu stays dependency-light (tracing only).
    ("gorca-cpu", &["tracing"]),
    (
        "gorca-features",
        &[
            "gorca-model",
            "gorca-vector",
            "smallvec",
            "sha2",
            "unicode-normalization",
            "thiserror",
        ],
    ),
];
/// Rule 16 (ADR-0039 section 3.3): pure layer contract crate dependency allowlist.
const LAYER_ALLOWED: &[(&str, &[&str])] =
    &[("gorca-layer", &["gorca-model", "serde", "thiserror"])];
/// Rule 17 (ADR-0039 section 4): pure experience heuristics/model dependency allowlist.
const EXP_ALLOWED: &[(&str, &[&str])] = &[(
    "gorca-exp",
    &[
        "gorca-layer",
        "gorca-cpu",
        "gorca-map",
        "gorca-vector",
        "sha2",
        "smallvec",
        "thiserror",
    ],
)];
/// Rule 18 (ADR-0039 section 5): pure SOM map engine dependency allowlist.
const MAP_ALLOWED: &[(&str, &[&str])] = &[(
    "gorca-map",
    &["gorca-vector", "gorca-cpu", "smallvec", "thiserror"],
)];
/// The only crates that may depend directly on the AT-SPI semantic normaliser (rule 10, H-7).
const MAY_USE_SEM_ATSPI: &[&str] = &["gorca-connector-atspi", "gorca-doc-source-atspi"];
/// The only crates that may depend directly on the AccessKit normaliser (rule 14, ADR-0014).
const MAY_USE_SEM_ACCESSKIT: &[&str] = &["gorca-connector-accesskit"];
/// Concrete implementations that only `gorca-daemon` wires (rule 3, second sentence).
const CONCRETE: &[&str] = &[
    "gorca-connector-atspi",
    "gorca-connector-accesskit",
    "gorca-speech-ssip",
    "gorca-speech-voicego",
    "gorca-input-mutter",
    "gorca-input-inject",
    "gorca-input-xkb",
    "gorca-braille-brlapi",
    "gorca-ext-host",
    "gorca-plugin-host",
];

/// One package of the resolved graph.
#[derive(Debug, Clone)]
pub struct Pkg {
    pub name: String,
    pub in_workspace: bool,
    /// Lives under `extensions/`.
    pub is_extension: bool,
    /// Production dependencies (normal or build), by package name.
    pub deps: BTreeSet<String>,
    /// The features enabled in the resolved build.
    pub features: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub struct Graph {
    pub pkgs: BTreeMap<String, Pkg>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Violation {
    pub rule: u8,
    pub message: String,
}

impl Graph {
    /// Shortest dependency chain `from -> ... -> to` where the last element satisfies `hit`.
    fn path_to(&self, from: &str, hit: impl Fn(&str) -> bool) -> Option<Vec<String>> {
        let mut prev: BTreeMap<&str, &str> = BTreeMap::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut q: VecDeque<&str> = VecDeque::new();
        let start = self.pkgs.get_key_value(from)?.0.as_str();
        seen.insert(start);
        q.push_back(start);
        while let Some(cur) = q.pop_front() {
            let Some(p) = self.pkgs.get(cur) else {
                continue;
            };
            for d in &p.deps {
                let d = d.as_str();
                if !seen.insert(d) {
                    continue;
                }
                prev.insert(d, cur);
                if hit(d) {
                    let mut chain = vec![d.to_owned()];
                    let mut at = d;
                    while let Some(&p) = prev.get(at) {
                        chain.push(p.to_owned());
                        at = p;
                    }
                    chain.reverse();
                    return Some(chain);
                }
                q.push_back(d);
            }
        }
        None
    }

    fn depends_directly(&self, from: &str, hit: impl Fn(&str) -> bool) -> Option<String> {
        self.pkgs.get(from)?.deps.iter().find(|d| hit(d)).cloned()
    }
}

fn is_transport(name: &str) -> bool {
    name == "atspi"
        || name.starts_with("atspi-")
        || name.starts_with("atspi_")
        || name == "zbus"
        || name.starts_with("zbus-")
        || name.starts_with("zbus_")
        || name == "accesskit"
        || name.starts_with("accesskit-")
        || name.starts_with("accesskit_")
        || name.starts_with("wayland-")
        || name == "wasmtime"
        || name.starts_with("wasmtime-")
        || name.starts_with("wasmtime_")
        || name == "reis"
        || name.starts_with("libei")
}

fn is_zbus(name: &str) -> bool {
    name == "zbus" || name.starts_with("zbus-") || name.starts_with("zbus_")
}

fn is_wasmtime(name: &str) -> bool {
    name == "wasmtime" || name.starts_with("wasmtime-")
}

fn is_wit_bindgen(name: &str) -> bool {
    name == "wit-bindgen" || name.starts_with("wit-bindgen-")
}

fn is_atspi(name: &str) -> bool {
    name == "atspi" || name.starts_with("atspi-") || name.starts_with("atspi_")
}

fn is_accesskit(name: &str) -> bool {
    name == "accesskit" || name.starts_with("accesskit-") || name.starts_with("accesskit_")
}

fn core_forbidden(name: &str) -> bool {
    name.starts_with("gorca-connector-") && name != "gorca-connector-api"
        || name.starts_with("gorca-speech-")
        || (name.starts_with("gorca-input-") && name != "gorca-input-api")
        || name == "gorca-ext-host"
        || name == "gorca-plugin-host"
        || (name.starts_with("gorca-doc-source-") && name != "gorca-doc-source-api")
        // The normaliser runs in the connectors, never in the core (H-7); source crates are
        // wired by the daemon only (L-2).
        || name == "gorca-sem-atspi"
        || name == "gorca-sem-accesskit"
        || name == "gorca-identity"
        || is_accesskit(name)
        || name.starts_with("gorca-source-")
}

/// Evaluate every rule. An empty result means the graph is clean.
pub fn check(g: &Graph) -> Vec<Violation> {
    let mut v = Vec::new();
    let mut report = |rule: u8, message: String| v.push(Violation { rule, message });

    // Rule 1.
    for name in NEUTRAL {
        if let Some(chain) = g.path_to(name, is_transport) {
            report(
                1,
                format!(
                    "`{name}` must stay transport-neutral: {}",
                    chain.join(" -> ")
                ),
            );
        }
    }
    // Rule 2 (direct edges of workspace crates).
    for p in g.pkgs.values().filter(|p| p.in_workspace) {
        if !MAY_USE_ZBUS.contains(&p.name.as_str())
            && let Some(d) = g.depends_directly(&p.name, is_zbus)
        {
            report(2, format!("`{}` may not depend on `{d}`", p.name));
        }
        if !MAY_USE_ATSPI.contains(&p.name.as_str())
            && let Some(d) = g.depends_directly(&p.name, is_atspi)
        {
            report(2, format!("`{}` may not depend on `{d}`", p.name));
        }
        if p.name != "gorca-connector-accesskit"
            && let Some(d) = g.depends_directly(&p.name, is_accesskit)
        {
            report(
                2,
                format!(
                    "`{}` may not depend on `{d}`; only gorca-connector-accesskit does",
                    p.name
                ),
            );
        }
    }
    // Rule 3.
    if let Some(chain) = g.path_to("gorca-core", core_forbidden) {
        report(
            3,
            format!(
                "`gorca-core` reaches a concrete implementation: {}",
                chain.join(" -> ")
            ),
        );
    }
    for p in g
        .pkgs
        .values()
        .filter(|p| p.in_workspace && p.name != "gorca-daemon")
    {
        if let Some(d) = g.depends_directly(&p.name, |d| CONCRETE.contains(&d)) {
            // Concrete crates may of course depend on each other's lower layers (for example
            // the AT-SPI connector on gorca-dbus); only the wiring targets are protected.
            report(
                3,
                format!(
                    "`{}` depends on `{d}`; only `gorca-daemon` wires implementations",
                    p.name
                ),
            );
        }
    }
    // Rule 4.
    for name in TOKIO_FREE {
        if let Some(chain) = g.path_to(name, |d| d == "tokio") {
            report(
                4,
                format!("`{name}` must not depend on tokio: {}", chain.join(" -> ")),
            );
        }
    }
    // Rule 13 (GV seams): gorca-graph depends only on gorca-model (no hot-path or runtime
    // dependency), so no feature can accidentally pull the graph seams into a hot module.
    for name in MODEL_ONLY {
        if let Some(p) = g.pkgs.get(*name) {
            for d in &p.deps {
                if d != "gorca-model" {
                    report(
                        13,
                        format!("`{name}` may depend only on `gorca-model`, not `{d}`"),
                    );
                }
            }
        }
    }
    // Rule 15 (ADR-0036 §5.1): pure representation layer dependency allowlist.
    for (name, allowed) in REPRESENT_ALLOWED {
        if let Some(p) = g.pkgs.get(*name) {
            for d in &p.deps {
                if !allowed.contains(&d.as_str()) {
                    report(
                        15,
                        format!("`{name}` may depend only on {allowed:?}, not `{d}`"),
                    );
                }
            }
        }
    }
    // Rule 16 (ADR-0039 §3.3): the layer contract crate stays pure.
    for (name, allowed) in LAYER_ALLOWED {
        if let Some(p) = g.pkgs.get(*name) {
            for d in &p.deps {
                if !allowed.contains(&d.as_str()) {
                    report(
                        16,
                        format!("`{name}` may depend only on {allowed:?}, not `{d}`"),
                    );
                }
            }
        }
    }
    // Rule 17 (ADR-0039 §4): the pure experience crate stays neutral/tokio-free.
    for (name, allowed) in EXP_ALLOWED {
        if let Some(p) = g.pkgs.get(*name) {
            for d in &p.deps {
                if !allowed.contains(&d.as_str()) {
                    report(
                        17,
                        format!("`{name}` may depend only on {allowed:?}, not `{d}`"),
                    );
                }
            }
        }
    }
    // Rule 18 (ADR-0039 §5): the pure SOM map crate stays neutral/tokio-free.
    for (name, allowed) in MAP_ALLOWED {
        if let Some(p) = g.pkgs.get(*name) {
            for d in &p.deps {
                if !allowed.contains(&d.as_str()) {
                    report(
                        18,
                        format!("`{name}` may depend only on {allowed:?}, not `{d}`"),
                    );
                }
            }
        }
    }
    // Rule 5.
    for p in g.pkgs.values().filter(|p| p.is_extension) {
        let forbidden = |d: &str| {
            g.pkgs.get(d).is_some_and(|x| x.in_workspace)
                && d != "gorca-ext-api"
                && d != "gorca-i18n"
        };
        if let Some(chain) = g.path_to(&p.name, forbidden) {
            report(
                5,
                format!(
                    "extension `{}` may depend only on `gorca-ext-api`: {}",
                    p.name,
                    chain.join(" -> ")
                ),
            );
        }
    }
    // Rule 9.
    for p in g.pkgs.values().filter(|p| p.in_workspace) {
        if p.name != "gorca-ext-host"
            && p.name != "gorca-plugin-host"
            && let Some(d) = g.depends_directly(&p.name, is_wasmtime)
        {
            report(
                9,
                format!(
                    "`{}` may not depend on `{d}`; only `gorca-ext-host` and `gorca-plugin-host` run WASM",
                    p.name
                ),
            );
        }
        if p.name != "gorca-ext-api"
            && let Some(d) = g.depends_directly(&p.name, is_wit_bindgen)
        {
            report(
                9,
                format!(
                    "`{}` may not depend on `{d}`; only `gorca-ext-api` generates guest bindings",
                    p.name
                ),
            );
        }
    }
    // Rule 10.
    for p in g.pkgs.values().filter(|p| p.in_workspace) {
        if !MAY_USE_SEM_ATSPI.contains(&p.name.as_str())
            && p.name != "gorca-sem-atspi"
            && p.deps.contains("gorca-sem-atspi")
        {
            report(
                10,
                format!(
                    "`{}` may not depend on `gorca-sem-atspi`; only the AT-SPI connector and doc source run the normaliser",
                    p.name
                ),
            );
        }
    }
    // Rule 14: the AccessKit normaliser is used only by its connector.
    for p in g.pkgs.values().filter(|p| p.in_workspace) {
        if !MAY_USE_SEM_ACCESSKIT.contains(&p.name.as_str())
            && p.name != "gorca-sem-accesskit"
            && p.deps.contains("gorca-sem-accesskit")
        {
            report(
                14,
                format!(
                    "`{}` may not depend on `gorca-sem-accesskit`; only the AccessKit connector runs the normaliser",
                    p.name
                ),
            );
        }
    }
    for host in ["gorca-ext-host", "gorca-plugin-host"] {
        for banned in [is_zbus as fn(&str) -> bool, is_atspi] {
            if let Some(chain) = g.path_to(host, banned) {
                report(
                    9,
                    format!(
                        "`{host}` must not reach a connector transport: {}",
                        chain.join(" -> ")
                    ),
                );
            }
        }
    }
    // Rule 12.
    if g.pkgs
        .get("toml_edit")
        .is_some_and(|p| p.features.contains("unbounded"))
    {
        report(
            12,
            "`toml_edit` is built with its `unbounded` feature: its recursion limit is off, \
             and manifest parsing is no longer bounded on a small stack"
                .to_owned(),
        );
    }
    v
}

/// Build the graph from `cargo metadata`.
pub fn load() -> Result<Graph> {
    let md = MetadataCommand::new()
        .exec()
        .context("running cargo metadata")?;
    let resolve = md
        .resolve
        .as_ref()
        .context("cargo metadata returned no resolve graph")?;
    let ws: BTreeSet<_> = md.workspace_members.iter().collect();
    let by_id: BTreeMap<_, _> = md.packages.iter().map(|p| (&p.id, p)).collect();

    let mut g = Graph::default();
    for node in &resolve.nodes {
        let Some(pkg) = by_id.get(&node.id) else {
            continue;
        };
        let name = pkg.name.to_string();
        let deps = node
            .deps
            .iter()
            .filter(|d| {
                d.dep_kinds
                    .iter()
                    .any(|k| matches!(k.kind, DependencyKind::Normal | DependencyKind::Build))
            })
            .filter_map(|d| by_id.get(&d.pkg).map(|p| p.name.to_string()))
            .collect();
        let manifest = pkg.manifest_path.as_str();
        g.pkgs.insert(
            name.clone(),
            Pkg {
                name,
                in_workspace: ws.contains(&node.id),
                is_extension: ws.contains(&node.id) && manifest.contains("/extensions/"),
                deps,
                features: node.features.iter().map(ToString::to_string).collect(),
            },
        );
    }
    Ok(g)
}

/// `cargo xtask deps`. Returns `Ok(true)` when the graph is clean.
pub fn run() -> Result<bool> {
    let g = load()?;
    let violations = check(&g);
    let ws = g.pkgs.values().filter(|p| p.in_workspace).count();
    if violations.is_empty() {
        println!(
            "dependency rules: ok ({ws} workspace crates, {} packages)",
            g.pkgs.len()
        );
        return Ok(true);
    }
    for x in &violations {
        eprintln!("rule {}: {}", x.rule, x.message);
    }
    eprintln!("{} dependency rule violation(s)", violations.len());
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a graph from `(name, in_workspace, deps)`.
    fn graph(items: &[(&str, bool, &[&str])]) -> Graph {
        let mut g = Graph::default();
        for (name, ws, deps) in items {
            g.pkgs.insert(
                (*name).to_owned(),
                Pkg {
                    name: (*name).to_owned(),
                    in_workspace: *ws,
                    is_extension: name.starts_with("ext-"),
                    deps: deps.iter().map(|d| (*d).to_owned()).collect(),
                    features: BTreeSet::new(),
                },
            );
        }
        // Every dependency must exist as a node.
        let missing: Vec<String> = g
            .pkgs
            .values()
            .flat_map(|p| p.deps.iter().cloned())
            .filter(|d| !g.pkgs.contains_key(d))
            .collect();
        for m in missing {
            g.pkgs.insert(
                m.clone(),
                Pkg {
                    name: m,
                    in_workspace: false,
                    is_extension: false,
                    deps: BTreeSet::new(),
                    features: BTreeSet::new(),
                },
            );
        }
        g
    }

    fn rules(v: &[Violation]) -> Vec<u8> {
        v.iter().map(|x| x.rule).collect()
    }

    #[test]
    fn toml_edit_unbounded_fails_the_build() {
        let mut g = graph(&[("gorca-plugin-host", true, &["toml_edit"])]);
        assert!(check(&g).is_empty());
        if let Some(p) = g.pkgs.get_mut("toml_edit") {
            p.features.insert("parse".to_owned());
        }
        assert!(check(&g).is_empty());
        if let Some(p) = g.pkgs.get_mut("toml_edit") {
            p.features.insert("unbounded".to_owned());
        }
        assert_eq!(rules(&check(&g)), vec![12]);
    }

    #[test]
    fn clean_graph_passes() {
        let g = graph(&[
            ("gorca-model", true, &[]),
            ("gorca-core", true, &["gorca-model", "gorca-speech"]),
            ("gorca-speech", true, &["gorca-model"]),
            ("gorca-dbus", true, &["zbus"]),
            (
                "gorca-connector-atspi",
                true,
                &["gorca-dbus", "atspi", "zbus"],
            ),
            (
                "gorca-daemon",
                true,
                &["gorca-core", "gorca-connector-atspi"],
            ),
            ("zbus", false, &[]),
            ("atspi", false, &["zbus"]),
        ]);
        assert_eq!(check(&g), vec![]);
    }

    #[test]
    fn core_depending_on_a_connector_is_rejected_with_the_chain() {
        let g = graph(&[
            ("gorca-core", true, &["gorca-connector-atspi"]),
            ("gorca-connector-atspi", true, &["atspi", "zbus"]),
            ("atspi", false, &["zbus"]),
            ("zbus", false, &[]),
        ]);
        let v = check(&g);
        assert!(rules(&v).contains(&1), "{v:?}");
        assert!(rules(&v).contains(&3), "{v:?}");
        assert!(
            v.iter()
                .any(|x| x.message.contains("gorca-core -> gorca-connector-atspi"))
        );
    }

    #[test]
    fn transitive_transport_leak_through_a_neutral_crate_is_caught() {
        let g = graph(&[
            ("gorca-mirror", true, &["helper"]),
            ("helper", false, &["wasmtime-environ"]),
            ("wasmtime-environ", false, &[]),
        ]);
        let v = check(&g);
        assert_eq!(rules(&v), vec![1]);
        assert!(
            v[0].message
                .contains("gorca-mirror -> helper -> wasmtime-environ")
        );
    }

    #[test]
    fn zbus_and_atspi_are_limited_to_their_crates() {
        let g = graph(&[
            ("gorca-rt", true, &["zbus"]),
            ("gorca-dbus", true, &["atspi"]),
            ("zbus", false, &[]),
            ("atspi", false, &[]),
        ]);
        let v = check(&g);
        assert_eq!(rules(&v), vec![2, 2]);
    }

    #[test]
    fn tokio_is_forbidden_in_model_and_doc_even_transitively() {
        let g = graph(&[
            ("gorca-model", true, &["gorca-rt"]),
            ("gorca-doc", true, &["gorca-model"]),
            ("gorca-rt", true, &["tokio"]),
            ("tokio", false, &[]),
        ]);
        let v = check(&g);
        assert_eq!(rules(&v), vec![4, 4]);
    }

    #[test]
    fn extensions_may_only_use_ext_api() {
        let ok = graph(&[
            ("ext-vte", true, &["gorca-ext-api", "serde"]),
            ("gorca-ext-api", true, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("ext-vte", true, &["gorca-ext-api", "gorca-model"]),
            ("gorca-ext-api", true, &[]),
            ("gorca-model", true, &[]),
        ]);
        assert_eq!(rules(&check(&bad)), vec![5]);
    }

    #[test]
    fn the_wasm_runtime_is_confined_to_the_host() {
        let ok = graph(&[
            ("gorca-ext-host", true, &["wasmtime", "gorca-core"]),
            ("gorca-core", true, &[]),
            ("gorca-ext-api", true, &["wit-bindgen"]),
            ("wasmtime", false, &[]),
            ("wit-bindgen", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-daemon", true, &["wasmtime"]),
            ("ext-vte", true, &["gorca-ext-api", "wit-bindgen"]),
            ("gorca-ext-host", true, &["zbus"]),
            ("gorca-ext-api", true, &[]),
            ("wasmtime", false, &[]),
            ("wit-bindgen", false, &[]),
            ("zbus", false, &[]),
        ]);
        assert_eq!(rules(&check(&bad)), vec![2, 9, 9, 9]);
    }

    #[test]
    fn only_the_daemon_wires_concrete_implementations() {
        let g = graph(&[
            ("gorca-testkit", true, &["gorca-speech-ssip"]),
            ("gorca-speech-ssip", true, &[]),
            (
                "gorca-daemon",
                true,
                &["gorca-speech-ssip", "gorca-ext-host"],
            ),
            ("gorca-ext-host", true, &[]),
        ]);
        let v = check(&g);
        assert_eq!(rules(&v), vec![3]);
        assert!(v[0].message.contains("gorca-testkit"));
    }

    #[test]
    fn the_semantic_normaliser_is_confined_to_the_atspi_crates() {
        let ok = graph(&[
            ("gorca-connector-atspi", true, &["gorca-sem-atspi"]),
            ("gorca-doc-source-atspi", true, &["gorca-sem-atspi"]),
            ("gorca-sem-atspi", true, &["gorca-model"]),
            ("gorca-fuse", true, &["gorca-model"]),
            ("gorca-core", true, &["gorca-fuse"]),
            ("gorca-model", true, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        // The core reaching the normaliser breaks rule 3 (and so does anyone else: rule 10).
        let bad = graph(&[
            ("gorca-core", true, &["gorca-sem-atspi"]),
            ("gorca-testkit", true, &["gorca-sem-atspi"]),
            ("gorca-sem-atspi", true, &[]),
        ]);
        assert_eq!(rules(&check(&bad)), vec![3, 10, 10]);
    }

    #[test]
    fn fusion_crates_are_neutral_and_the_pure_ones_tokio_free() {
        let g = graph(&[
            ("gorca-fuse", true, &["gorca-rt"]),
            ("gorca-fact-api", true, &["zbus"]),
            ("gorca-rt", true, &["tokio"]),
            ("tokio", false, &[]),
            ("zbus", false, &[]),
        ]);
        let v = rules(&check(&g));
        assert!(
            v.contains(&1),
            "fact-api -> zbus must break neutrality: {v:?}"
        );
        assert!(
            v.contains(&4),
            "fuse -> rt -> tokio must break rule 4: {v:?}"
        );
    }

    #[test]
    fn the_accesskit_normaliser_is_confined_to_the_accesskit_connector() {
        let ok = graph(&[
            ("gorca-connector-accesskit", true, &["gorca-sem-accesskit"]),
            ("gorca-sem-accesskit", true, &["gorca-model"]),
            ("gorca-core", true, &["gorca-fuse"]),
            ("gorca-model", true, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-core", true, &["gorca-sem-accesskit"]),
            ("gorca-testkit", true, &["gorca-sem-accesskit"]),
            ("gorca-sem-accesskit", true, &[]),
        ]);
        let v = check(&bad);
        assert_eq!(rules(&v), vec![3, 14, 14]);
    }

    #[test]
    fn accesskit_packages_are_confined_to_the_accesskit_connector_and_core_cannot_reach_them() {
        let ok = graph(&[
            (
                "gorca-connector-accesskit",
                true,
                &["accesskit", "accesskit_consumer", "gorca-identity"],
            ),
            ("gorca-identity", true, &["gorca-model"]),
            ("gorca-model", true, &[]),
            ("gorca-core", true, &["gorca-model"]),
            ("accesskit", false, &[]),
            ("accesskit_consumer", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-daemon", true, &["accesskit"]),
            ("gorca-core", true, &["gorca-identity"]),
            ("gorca-identity", true, &["accesskit-common", "tokio"]),
            ("gorca-sem-accesskit", false, &[]),
            ("accesskit", false, &[]),
            ("accesskit-common", false, &[]),
            ("tokio", false, &[]),
        ]);
        let v = check(&bad);
        let r = rules(&v);
        assert!(r.contains(&1), "{v:?}");
        assert!(r.contains(&2), "{v:?}");
        assert!(r.contains(&3), "{v:?}");
        assert!(r.contains(&4), "{v:?}");
    }

    #[test]
    fn the_representation_layer_has_a_strict_dependency_allowlist() {
        let ok = graph(&[
            ("gorca-represent", true, &["gorca-model", "gorca-graph"]),
            ("gorca-graph", true, &["gorca-model"]),
            ("gorca-model", true, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-represent", true, &["gorca-core", "serde_json"]),
            ("gorca-core", true, &[]),
            ("serde_json", false, &[]),
        ]);
        let v = check(&bad);
        assert_eq!(rules(&v), vec![15, 15]);
    }

    #[test]
    #[allow(clippy::naive_bytecount)] // rule numbers are u8; `bytecount` is not a dependency
    fn the_layer_contract_crate_is_neutral_tokio_free_and_allowlisted() {
        let ok = graph(&[
            ("gorca-layer", true, &["gorca-model", "serde", "thiserror"]),
            ("gorca-model", true, &[]),
            ("serde", false, &[]),
            ("thiserror", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-layer", true, &["gorca-core", "serde_json"]),
            ("gorca-core", true, &["gorca-rt"]),
            ("gorca-rt", true, &["tokio"]),
            ("tokio", false, &[]),
            ("serde_json", false, &[]),
        ]);
        let v = check(&bad);
        let r = rules(&v);
        assert!(r.contains(&4), "{v:?}");
        assert_eq!(r.iter().filter(|&&x| x == 16).count(), 2, "{v:?}");
    }

    #[test]
    #[allow(clippy::naive_bytecount)] // rule numbers are u8; `bytecount` is not a dependency
    fn the_experience_heuristics_crate_is_allowlisted_and_tokio_free() {
        let ok = graph(&[
            (
                "gorca-exp",
                true,
                &[
                    "gorca-layer",
                    "gorca-cpu",
                    "gorca-map",
                    "gorca-vector",
                    "sha2",
                    "smallvec",
                    "thiserror",
                ],
            ),
            ("gorca-layer", true, &["gorca-model", "serde", "thiserror"]),
            ("gorca-model", true, &[]),
            ("gorca-cpu", true, &["tracing"]),
            (
                "gorca-map",
                true,
                &["gorca-vector", "gorca-cpu", "smallvec", "thiserror"],
            ),
            ("gorca-vector", true, &["smallvec", "gorca-cpu"]),
            ("tracing", false, &[]),
            ("sha2", false, &[]),
            ("smallvec", false, &[]),
            ("serde", false, &[]),
            ("thiserror", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-exp", true, &["gorca-core", "serde_json"]),
            ("gorca-core", true, &["gorca-rt"]),
            ("gorca-rt", true, &["tokio"]),
            ("tokio", false, &[]),
            ("serde_json", false, &[]),
        ]);
        let v = check(&bad);
        let r = rules(&v);
        assert!(r.contains(&4), "{v:?}");
        assert_eq!(r.iter().filter(|&&x| x == 17).count(), 2, "{v:?}");
    }

    #[test]
    #[allow(clippy::naive_bytecount)] // rule numbers are u8; `bytecount` is not a dependency
    fn the_som_map_crate_is_allowlisted_and_tokio_free() {
        let ok = graph(&[
            (
                "gorca-map",
                true,
                &["gorca-vector", "gorca-cpu", "smallvec", "thiserror"],
            ),
            ("gorca-vector", true, &["smallvec", "gorca-cpu"]),
            ("gorca-cpu", true, &["tracing"]),
            ("smallvec", false, &[]),
            ("thiserror", false, &[]),
            ("tracing", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-map", true, &["gorca-core", "gorca-content"]),
            ("gorca-core", true, &["gorca-rt"]),
            ("gorca-rt", true, &["tokio"]),
            ("gorca-content", true, &["gorca-vector"]),
            ("tokio", false, &[]),
        ]);
        let v = check(&bad);
        let r = rules(&v);
        assert!(r.contains(&4), "{v:?}");
        assert!(r.contains(&18), "{v:?}");
    }

    #[test]
    #[allow(clippy::naive_bytecount)] // rule numbers are u8; `bytecount` is not a dependency
    fn gorca_cpu_stays_dependency_light_and_neutral() {
        let ok = graph(&[
            ("gorca-cpu", true, &["tracing"]),
            ("gorca-vector", true, &["smallvec", "gorca-cpu"]),
            ("tracing", false, &[]),
            ("smallvec", false, &[]),
        ]);
        assert_eq!(check(&ok), vec![]);
        let bad = graph(&[
            ("gorca-cpu", true, &["tokio", "zbus"]),
            ("tokio", false, &[]),
            ("zbus", false, &[]),
        ]);
        let v = check(&bad);
        let r = rules(&v);
        assert!(r.contains(&1), "{v:?}");
        assert!(r.contains(&4), "{v:?}");
        assert_eq!(r.iter().filter(|&&x| x == 15).count(), 2, "{v:?}");
    }

    #[test]
    fn the_core_has_no_path_to_accesskit_or_identity_crates() {
        let g = load().unwrap();
        assert!(
            g.path_to("gorca-core", |n| n == "gorca-connector-accesskit"
                || n == "gorca-sem-accesskit"
                || n == "gorca-identity"
                || is_accesskit(n))
                .is_none(),
            "gorca-core must not reach AccessKit/identity crates"
        );
    }

    /// The real workspace must satisfy every rule. This is the CI gate: a forbidden edge added
    /// to any `Cargo.toml` fails `cargo test --workspace`.
    #[test]
    fn the_real_workspace_satisfies_the_adr_rules() {
        let g = load().unwrap();
        let v = check(&g);
        assert!(v.is_empty(), "dependency rule violations: {v:#?}");
        assert!(
            g.pkgs.contains_key("gorca-core"),
            "metadata must include the workspace"
        );
    }
}
