// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity selectors, scope keys, foreign boundaries and the system-scope classifier of
//! ADR-0031 (§2.4 SC-3/SY-1, §2.11). The mechanism lives here with no application names: the
//! names are the closed data of the first-party `gorca.system-scopes` package ([`SystemScopes`],
//! [§2.11.4](https://example.invalid) in the ADR). [`classify_app`] fails closed (SS-0/`Unknown`)
//! whenever the package is absent, the peer is not the same uid, the evidence is missing or below
//! T3 grade, or the scope carries a terminal node (SS-5 is deferred, 12h).

use std::collections::BTreeSet;
use std::fmt;

use toml_edit::{DocumentMut, Item, TableLike};

/// Package id of the first-party system-scope data package (ADR-0031 §2.11.4).
pub const SYSTEM_SCOPES_ID: &str = "gorca.system-scopes";
/// Key of `[provides]` a data package uses for the system scopes.
pub const SYSTEM_SCOPES_PROVIDE: &str = "system-scopes";
/// Relative path of the scopes data inside that package.
pub const SCOPES_PATH: &str = "scopes.toml";
/// Schema number of `scopes.toml`.
pub const SCOPES_SCHEMA: i64 = 1;
/// Most entries a `scopes.toml` list may hold.
pub const MAX_SCOPES_LIST: usize = 256;

/// Longest selector string.
pub const MAX_SELECTOR_LEN: usize = 256;

/// One entry of a manifest's `[match] apps` (ADR-0031 MV-8). No wildcards.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IdSelector {
    /// A bare name: the `Exe` file name of the verified executable (`gedit`).
    Name(String),
    /// `exe:<canonical path>`: the canonical path of the verified executable, exact.
    Exe(String),
    /// `snap:<name>`.
    Snap(String),
    /// `flatpak:<app id>`.
    Flatpak(String),
    /// `desktop:<desktop id>`.
    Desktop(String),
}

/// Why a selector was refused (the text never quotes the selector: LG-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectorError {
    /// Empty, too long or with a control character.
    #[error("selector is empty, too long or has a control character")]
    Shape,
    /// A wildcard character.
    #[error("selectors have no wildcards")]
    Wildcard,
    /// A form that does not exist.
    #[error("not a bare name, `exe:`, `snap:`, `flatpak:` or `desktop:` selector")]
    Form,
    /// The part after the prefix is not valid for that form.
    #[error("the value after the prefix is not valid")]
    Value,
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')
}

impl IdSelector {
    /// Parse one `apps` entry.
    pub fn parse(s: &str) -> Result<Self, SelectorError> {
        if s.is_empty() || s.len() > MAX_SELECTOR_LEN || s.chars().any(char::is_control) {
            return Err(SelectorError::Shape);
        }
        if s.contains(['*', '?', '[']) {
            return Err(SelectorError::Wildcard);
        }
        let Some((prefix, value)) = s.split_once(':') else {
            return if s.bytes().all(name_char) {
                Ok(Self::Name(s.to_owned()))
            } else {
                Err(SelectorError::Value)
            };
        };
        let ok_id = |v: &str| !v.is_empty() && v.bytes().all(name_char);
        match prefix {
            "exe" => {
                let canonical = value.starts_with('/')
                    && value.len() > 1
                    && !value.ends_with('/')
                    && value
                        .split('/')
                        .skip(1)
                        .all(|c| !c.is_empty() && c != "." && c != "..");
                if canonical {
                    Ok(Self::Exe(value.to_owned()))
                } else {
                    Err(SelectorError::Value)
                }
            }
            "snap" if ok_id(value) && !value.contains('.') => Ok(Self::Snap(value.to_owned())),
            "flatpak" if ok_id(value) && value.contains('.') => Ok(Self::Flatpak(value.to_owned())),
            "desktop" if ok_id(value) => Ok(Self::Desktop(value.to_owned())),
            "snap" | "flatpak" | "desktop" => Err(SelectorError::Value),
            _ => Err(SelectorError::Form),
        }
    }

    /// The identity string a verified application of this selector carries (what the daemon
    /// compares with the scope's application identity).
    #[must_use]
    pub fn identity(&self) -> String {
        match self {
            Self::Name(n) => n.clone(),
            Self::Exe(p) => format!("exe:{p}"),
            Self::Snap(n) => format!("snap:{n}"),
            Self::Flatpak(i) => format!("flatpak:{i}"),
            Self::Desktop(i) => format!("desktop:{i}"),
        }
    }
}

impl fmt::Display for IdSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.identity())
    }
}

/// Identity of one scope, the key a plugin's state and matching are bound to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScopeKey {
    /// One document of a browser: bound to the document generation and to the origin of its
    /// top-level URL (ADR-0031 SC-2). Nothing about an origin crosses a generation.
    Document {
        /// The document actor.
        doc: u64,
        /// The document generation (a navigation starts a new one).
        generation: u64,
        /// `scheme://host:port` ([`crate::urlmatch::origin_of`]); empty when unknown.
        origin: String,
    },
    /// One application peer (12g): never classified `Ordinary` before system scopes ship.
    App {
        /// The bus peer.
        peer: String,
        /// The verified identity string.
        identity: String,
    },
}

/// What cuts the tree of a scope: a subtree behind a boundary is absent from every read of a
/// third party, never matched by a `[[watch]]` and never the target of a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Boundary {
    /// A nested document or frame inside a document scope (SC-3).
    Frame,
    /// An embedded web document seen from an application scope (SC-5, 12g).
    Document,
    /// A node owned by another peer (AS-3, 12g).
    Peer,
    /// A secret node (SS-3).
    Secret,
    /// A system scope (SS-1, SS-2, SS-4, SS-5).
    System,
}

/// The system scopes a third party may never touch (ADR-0031 §2.11.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsKind {
    /// SS-1 authentication prompters.
    Authentication,
    /// SS-2 the desktop shell and consent UI.
    Shell,
    /// SS-3 secret nodes.
    Secret,
    /// SS-4 gorca itself.
    Gorca,
    /// SS-5 credential entry in a terminal.
    TerminalCredential,
}

/// The answer of [`classify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classification {
    /// An ordinary scope: third-party code may run.
    Ordinary,
    /// A system scope: no third-party code, ever.
    System(SsKind),
    /// Not known to be ordinary: treated as a system scope (fail closed).
    Unknown,
}

/// Classify a document scope (ADR-0031 SY-1). A document scope with a usable origin is ordinary
/// (a verified browser's document is never SS-1, SS-2, SS-4 or SS-5, which are application
/// scopes; SS-3 is enforced per node); a document with no origin and any application key are
/// [`Classification::Unknown`] here. Application scopes are classified by [`classify_app`]
/// against the loaded [`SystemScopes`].
#[must_use]
pub fn classify(key: &ScopeKey) -> Classification {
    match key {
        ScopeKey::Document { origin, .. } if !origin.is_empty() => Classification::Ordinary,
        ScopeKey::Document { .. } | ScopeKey::App { .. } => Classification::Unknown,
    }
}

/// Why a `scopes.toml` or a system-scope load was refused (fail closed, no data echoed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScopesError {
    /// The file is above its cap or not UTF-8.
    #[error("system scopes data is too large or not UTF-8")]
    Shape,
    /// Not valid TOML.
    #[error("system scopes data is not valid TOML")]
    Syntax,
    /// An unknown or missing key, or an empty/oversized list.
    #[error("system scopes data has an unknown or missing key")]
    Schema,
    /// An entry is not a valid identity selector.
    #[error("system scopes data has an invalid identity selector")]
    Selector,
    /// The same identity appears more than once.
    #[error("system scopes data repeats an identity")]
    Duplicate,
    /// The package is missing, unpinned, has a wrong digest, no component rules or no scopes data.
    #[error("system scopes package is unavailable")]
    Unavailable,
}

/// Verified identity evidence of an application peer (ADR-0031 §2.11.1). Self-reported names
/// are never evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IdEvidence {
    /// `/proc/<pid>/exe`: canonical path and executable file name under a root-owned path.
    Exe {
        /// Executable file name.
        name: String,
        /// Canonical executable path.
        path: String,
    },
    /// AppArmor snap label and inode check.
    Snap(String),
    /// `.flatpak-info` agreeing with the systemd scope and an installed flatpak app.
    Flatpak(String),
    /// Root-owned desktop entry attestation for an interpreter executable.
    Desktop(String),
}

impl IdEvidence {
    /// A verified executable path (the file name is derived from the path).
    #[must_use]
    pub fn exe(path: impl Into<String>) -> Self {
        let path = path.into();
        let name = path.rsplit('/').next().unwrap_or("").to_owned();
        Self::Exe { name, path }
    }

    /// True when `selector` matches this evidence (MV-8).
    #[must_use]
    pub fn matches(&self, selector: &IdSelector) -> bool {
        match (self, selector) {
            (Self::Exe { name, .. }, IdSelector::Name(n)) => name == n,
            (Self::Exe { path, .. }, IdSelector::Exe(p)) => path == p,
            (Self::Snap(n), IdSelector::Snap(m)) => n == m,
            (Self::Flatpak(i), IdSelector::Flatpak(j))
            | (Self::Desktop(i), IdSelector::Desktop(j)) => i == j,
            _ => false,
        }
    }

    /// The identity strings this evidence carries (for the daemon's identity index).
    #[must_use]
    pub fn identities(&self) -> Vec<String> {
        match self {
            Self::Exe { name, path } => vec![name.clone(), format!("exe:{path}")],
            Self::Snap(n) => vec![format!("snap:{n}")],
            Self::Flatpak(i) => vec![format!("flatpak:{i}")],
            Self::Desktop(i) => vec![format!("desktop:{i}")],
        }
    }
}

/// The closed data of the `gorca.system-scopes` package (ADR-0031 §2.11.4). Every list is a set
/// of identity selectors; everything absent from them is an ordinary application.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SystemScopes {
    /// `[process] shell`: SS-2 desktop shell identities.
    pub shell: Vec<IdSelector>,
    /// `[process] auth`: SS-1 authentication prompters.
    pub auth: Vec<IdSelector>,
    /// `[process] consent`: SS-2 consent dialog back ends.
    pub consent: Vec<IdSelector>,
    /// `[process] gorca`: SS-4 gorca itself.
    pub gorca: Vec<IdSelector>,
    /// `[terminal] credential-programs`: SS-5 (12h, reserved).
    pub credential_programs: Vec<IdSelector>,
    /// `[identity] interpreters`: executables that identify no application alone.
    pub interpreters: Vec<IdSelector>,
}

fn closed_table(table: &dyn TableLike, allowed: &[&str]) -> Result<(), ScopesError> {
    for (k, _) in table.iter() {
        if !allowed.contains(&k) {
            return Err(ScopesError::Schema);
        }
    }
    Ok(())
}

fn selector_list(table: &dyn TableLike, key: &str) -> Result<Vec<IdSelector>, ScopesError> {
    let arr = table
        .get(key)
        .and_then(Item::as_array)
        .ok_or(ScopesError::Schema)?;
    if arr.is_empty() || arr.len() > MAX_SCOPES_LIST {
        return Err(ScopesError::Schema);
    }
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let s = v.as_str().ok_or(ScopesError::Schema)?;
        let sel = IdSelector::parse(s).map_err(|_| ScopesError::Selector)?;
        out.push(sel);
    }
    Ok(out)
}

fn section<'a>(
    doc: &'a DocumentMut,
    name: &str,
    allowed: &[&str],
) -> Result<&'a dyn TableLike, ScopesError> {
    let t = doc
        .get(name)
        .and_then(Item::as_table_like)
        .ok_or(ScopesError::Schema)?;
    closed_table(t, allowed)?;
    Ok(t)
}

/// Parse and validate `scopes.toml` (ADR-0031 §2.11.4): closed schema, schema = 1, every list
/// required, non-empty and bounded, selectors valid and unique across the file.
pub fn parse_scopes(text: &str) -> Result<SystemScopes, ScopesError> {
    if text.len() > MAX_SCOPES_LIST * 512 {
        return Err(ScopesError::Shape);
    }
    let doc: DocumentMut = text.parse().map_err(|_| ScopesError::Syntax)?;
    closed_table(
        doc.as_table(),
        &["schema", "process", "terminal", "identity"],
    )?;
    if doc.get("schema").and_then(Item::as_integer) != Some(SCOPES_SCHEMA) {
        return Err(ScopesError::Schema);
    }
    let process = section(&doc, "process", &["shell", "auth", "consent", "gorca"])?;
    let scopes = SystemScopes {
        shell: selector_list(process, "shell")?,
        auth: selector_list(process, "auth")?,
        consent: selector_list(process, "consent")?,
        gorca: selector_list(process, "gorca")?,
        credential_programs: selector_list(
            section(&doc, "terminal", &["credential-programs"])?,
            "credential-programs",
        )?,
        interpreters: selector_list(
            section(&doc, "identity", &["interpreters"])?,
            "interpreters",
        )?,
    };
    let mut seen = BTreeSet::new();
    for sel in [
        &scopes.shell,
        &scopes.auth,
        &scopes.consent,
        &scopes.gorca,
        &scopes.credential_programs,
        &scopes.interpreters,
    ]
    .into_iter()
    .flatten()
    {
        if !seen.insert(sel.identity()) {
            return Err(ScopesError::Duplicate);
        }
    }
    Ok(scopes)
}

impl SystemScopes {
    /// The SS-1/SS-2/SS-4 process class of `evidence`, if it is on a process list.
    #[must_use]
    pub fn process_class(&self, evidence: &IdEvidence) -> Option<SsKind> {
        if self.auth.iter().any(|s| evidence.matches(s)) {
            Some(SsKind::Authentication)
        } else if self
            .shell
            .iter()
            .chain(&self.consent)
            .any(|s| evidence.matches(s))
        {
            Some(SsKind::Shell)
        } else if self.gorca.iter().any(|s| evidence.matches(s)) {
            Some(SsKind::Gorca)
        } else {
            None
        }
    }

    /// True when the evidence's executable is on the interpreters list, which alone identifies
    /// no application (the peer is SS-0/`Unknown` unless it has `Desktop` evidence).
    #[must_use]
    pub fn is_interpreter(&self, evidence: &IdEvidence) -> bool {
        matches!(evidence, IdEvidence::Exe { .. })
            && self.interpreters.iter().any(|s| evidence.matches(s))
    }

    /// True when `selector` names an identity of any process class or an interpreter (MV-9).
    #[must_use]
    pub fn selector_is_system(&self, selector: &IdSelector) -> bool {
        let value = match selector {
            IdSelector::Name(s)
            | IdSelector::Snap(s)
            | IdSelector::Flatpak(s)
            | IdSelector::Desktop(s) => s.as_str(),
            IdSelector::Exe(p) => p.as_str(),
        };
        let basename = value.rsplit('/').next().unwrap_or(value);
        let lists = [
            &self.shell,
            &self.auth,
            &self.consent,
            &self.gorca,
            &self.interpreters,
        ];
        lists.into_iter().flatten().any(|entry| {
            let raw = match entry {
                IdSelector::Name(s)
                | IdSelector::Snap(s)
                | IdSelector::Flatpak(s)
                | IdSelector::Desktop(s) => s.as_str(),
                IdSelector::Exe(p) => p.as_str(),
            };
            entry.identity() == selector.identity()
                || raw == value
                || raw == basename
                || raw.rsplit('/').next() == Some(value)
        })
    }
}

/// Read the system scopes data from a package directory without checking the pin: the CLI uses
/// it to apply MV-9 at `check` and `trust` (the activation path uses [`load_system_scopes`]).
pub fn load_scopes_dir(dir: &std::path::Path) -> Result<SystemScopes, ScopesError> {
    use crate::layout::{MANIFEST_PATH, OwnerPolicy, read_package};

    if dir.file_name().and_then(|n| n.to_str()) != Some(SYSTEM_SCOPES_ID) {
        return Err(ScopesError::Unavailable);
    }
    let files = read_package(dir, OwnerPolicy::Any).map_err(|_| ScopesError::Unavailable)?;
    let mtext = files
        .get(MANIFEST_PATH)
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or(ScopesError::Unavailable)?;
    let manifest = crate::package::parse_manifest(mtext).map_err(|_| ScopesError::Unavailable)?;
    if manifest.id != SYSTEM_SCOPES_ID
        || manifest.world != crate::package::World::Data
        || manifest.provides_system_scopes.as_deref() != Some(SCOPES_PATH)
        || files.contains_key(crate::layout::COMPONENT_PATH)
    {
        return Err(ScopesError::Unavailable);
    }
    let text = files
        .get(SCOPES_PATH)
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or(ScopesError::Unavailable)?;
    parse_scopes(text)
}

/// Load the first-party `gorca.system-scopes` package at `dir`: the closed layout, the manifest
/// `world = "data"` with `[provides] system-scopes = "scopes.toml"`, the exact pin (T2) and the
/// closed `scopes.toml` schema. Any refusal returns an error and callers keep every application
/// scope SS-0/`Unknown` (ADR-0031 SY-3, G-18).
pub fn load_system_scopes(
    dir: &std::path::Path,
    pins: &[crate::package::Pin],
) -> Result<SystemScopes, ScopesError> {
    use crate::layout::{OwnerPolicy, package_digest, read_package};
    use crate::trust::TrustTier;

    if dir.file_name().and_then(|n| n.to_str()) != Some(SYSTEM_SCOPES_ID) {
        return Err(ScopesError::Unavailable);
    }
    let files = read_package(dir, OwnerPolicy::Any).map_err(|_| ScopesError::Unavailable)?;
    let digest = package_digest(&files);
    let mtext = files
        .get(crate::layout::MANIFEST_PATH)
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or(ScopesError::Unavailable)?;
    let manifest = crate::package::parse_manifest(mtext).map_err(|_| ScopesError::Unavailable)?;
    if manifest.id != SYSTEM_SCOPES_ID
        || manifest.world != crate::package::World::Data
        || manifest.provides_system_scopes.as_deref() != Some(SCOPES_PATH)
        || files.contains_key(crate::layout::COMPONENT_PATH)
    {
        return Err(ScopesError::Unavailable);
    }
    match crate::package::classify(
        &manifest.id,
        &digest,
        crate::package::Source::Installed,
        false,
        pins,
    ) {
        Ok(TrustTier::FirstParty) => {}
        _ => return Err(ScopesError::Unavailable),
    }
    let text = files
        .get(SCOPES_PATH)
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or(ScopesError::Unavailable)?;
    parse_scopes(text)
}

/// Classify one application scope (ADR-0031 §2.11.3, SS-0..SS-4; SS-5 is deferred to 12h and
/// fails closed as `Unknown`). Fails closed on every missing input.
#[must_use]
pub fn classify_app(
    scopes: Option<&SystemScopes>,
    same_uid: bool,
    evidence: Option<&IdEvidence>,
    has_terminal: bool,
) -> Classification {
    let Some(scopes) = scopes else {
        return Classification::Unknown;
    };
    if !same_uid {
        return Classification::Unknown;
    }
    let Some(evidence) = evidence else {
        return Classification::Unknown;
    };
    if let Some(kind) = scopes.process_class(evidence) {
        return Classification::System(kind);
    }
    // A terminal scope stays Unknown until SS-5 exists (12h is deferred; fail closed).
    if has_terminal {
        return Classification::Unknown;
    }
    if scopes.is_interpreter(evidence) {
        return Classification::Unknown;
    }
    Classification::Ordinary
}

/// True when `evidence` is T3-grade under `scopes` (ADR-0031 §2.11.1): `Exe` unless its file
/// name is an interpreter, `Snap`, `Flatpak` and `Desktop` are.
#[must_use]
pub fn evidence_is_t3_grade(scopes: &SystemScopes, evidence: &IdEvidence) -> bool {
    !scopes.is_interpreter(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_parse_and_refuse_wildcards() {
        let ok = [
            ("gedit", IdSelector::Name("gedit".into())),
            ("firefox-esr", IdSelector::Name("firefox-esr".into())),
            (
                "exe:/usr/lib/example/helper",
                IdSelector::Exe("/usr/lib/example/helper".into()),
            ),
            ("snap:example", IdSelector::Snap("example".into())),
            (
                "flatpak:org.example.App",
                IdSelector::Flatpak("org.example.App".into()),
            ),
            (
                "desktop:org.example.App",
                IdSelector::Desktop("org.example.App".into()),
            ),
        ];
        for (s, want) in ok {
            let got = IdSelector::parse(s).expect(s);
            assert_eq!(got, want);
            assert_eq!(got.identity(), s);
        }
        for bad in [
            "",
            "*",
            "gedit*",
            "exe:/usr/lib/*",
            "exe:usr/bin/x",
            "exe:/usr/../bin/x",
            "exe:/usr//bin/x",
            "exe:/usr/bin/",
            "exe:",
            "snap:",
            "flatpak:noid",
            "flatpak:",
            "desktop:",
            "http://x",
            "unknown:thing",
            "a/b",
            "tab\tname",
        ] {
            assert!(IdSelector::parse(bad).is_err(), "{bad:?}");
        }
        assert!(IdSelector::parse(&"a".repeat(MAX_SELECTOR_LEN + 1)).is_err());
    }

    /// G-21: every genuine evidence class matches its selector form (bare name, `exe:` path,
    /// `snap:`, `flatpak:`, `desktop:`) and never a different one.
    #[test]
    fn g21_identity_evidence_matches_its_selector_forms() {
        let exe = IdEvidence::Exe {
            name: "gedit".into(),
            path: "/usr/bin/gedit".into(),
        };
        assert!(exe.matches(&IdSelector::parse("gedit").unwrap()));
        assert!(exe.matches(&IdSelector::parse("exe:/usr/bin/gedit").unwrap()));
        assert!(!exe.matches(&IdSelector::parse("exe:/usr/bin/other").unwrap()));
        assert!(!exe.matches(&IdSelector::parse("snap:gedit").unwrap()));
        let snap = IdEvidence::Snap("chromium".into());
        assert!(snap.matches(&IdSelector::parse("snap:chromium").unwrap()));
        assert!(!snap.matches(&IdSelector::parse("desktop:chromium").unwrap()));
        let flatpak = IdEvidence::Flatpak("org.mozilla.firefox".into());
        assert!(flatpak.matches(&IdSelector::parse("flatpak:org.mozilla.firefox").unwrap()));
        assert!(!flatpak.matches(&IdSelector::parse("desktop:org.mozilla.firefox").unwrap()));
        let desktop = IdEvidence::Desktop("org.gnome.Gedit".into());
        assert!(desktop.matches(&IdSelector::parse("desktop:org.gnome.Gedit").unwrap()));
        assert!(!desktop.matches(&IdSelector::parse("flatpak:org.gnome.Gedit").unwrap()));
    }

    #[test]
    fn the_classifier_fails_closed() {
        let doc = |origin: &str| ScopeKey::Document {
            doc: 1,
            generation: 1,
            origin: origin.into(),
        };
        assert_eq!(
            classify(&doc("http://127.0.0.1:80")),
            Classification::Ordinary
        );
        assert_eq!(classify(&doc("")), Classification::Unknown);
        assert_eq!(
            classify(&ScopeKey::App {
                peer: ":1.5".into(),
                identity: "gedit".into()
            }),
            Classification::Unknown
        );
    }

    const SCOPES: &str = "schema = 1\n\
[process]\n\
shell = [\"shell-app\"]\n\
auth = [\"auth-prompt\"]\n\
consent = [\"consent-ui\"]\n\
gorca = [\"gorca\"]\n\
[terminal]\n\
credential-programs = [\"sudo\"]\n\
[identity]\n\
interpreters = [\"python3\", \"gjs-console\"]\n";

    #[test]
    fn scopes_data_is_closed_and_parses() {
        let s = parse_scopes(SCOPES).expect("scopes");
        assert_eq!(
            s.process_class(&IdEvidence::exe("/usr/bin/shell-app")),
            Some(SsKind::Shell)
        );
        assert_eq!(
            s.process_class(&IdEvidence::exe("/usr/bin/auth-prompt")),
            Some(SsKind::Authentication)
        );
        assert_eq!(
            s.process_class(&IdEvidence::exe("/usr/bin/gorca")),
            Some(SsKind::Gorca)
        );
        assert!(
            s.process_class(&IdEvidence::exe("/usr/bin/gedit"))
                .is_none()
        );
        assert!(s.is_interpreter(&IdEvidence::exe("/usr/bin/python3")));
        assert!(!s.is_interpreter(&IdEvidence::Desktop("org.example.App".into())));
        for bad in [
            "",
            "schema = 2\n[process]\nshell = []\n",
            "schema = 1\n[process]\nshell = [\"a\"]\n\nextra = [\"x\"]\n",
            "schema = 1\n[process]\nshell = [\"a\"]\nauth = []\nconsent = [\"c\"]\ngorca = [\"g\"]\n[terminal]\ncredential-programs = [\"s\"]\n[identity]\ninterpreters = [\"p\"]\n",
            "schema = 1\n[process]\nshell = [\"*\"]\nauth = [\"a\"]\nconsent = [\"c\"]\ngorca = [\"g\"]\n[terminal]\ncredential-programs = [\"s\"]\n[identity]\ninterpreters = [\"p\"]\n",
            "schema = 1\n[process]\nshell = [\"same\"]\nauth = [\"same\"]\nconsent = [\"c\"]\ngorca = [\"g\"]\n[terminal]\ncredential-programs = [\"s\"]\n[identity]\ninterpreters = [\"p\"]\n",
        ] {
            assert!(parse_scopes(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn loading_the_system_scopes_package_checks_pins_and_layout() {
        use crate::layout::tests::{put, tmp};
        use crate::package::{Pin, digest_dir};
        let d = tmp();
        let dir = d.path().join(SYSTEM_SCOPES_ID);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        put(
            &dir,
            "manifest.toml",
            b"manifest-version = 2\n[plugin]\nid = \"gorca.system-scopes\"\nname = \"System scopes\"\nversion = \"1.0.0\"\nauthor = \"The gorca authors\"\nworld = \"data\"\nmin-gorca = \"0.12.0\"\n[provides]\nsystem-scopes = \"scopes.toml\"\n",
        );
        put(&dir, "scopes.toml", SCOPES.as_bytes());
        assert!(load_scopes_dir(&dir).is_ok());
        let digest = digest_dir(&dir).unwrap();
        let pins = [Pin {
            id: SYSTEM_SCOPES_ID,
            digest,
        }];
        assert!(load_system_scopes(&dir, &pins).is_ok());
        assert!(load_system_scopes(&dir, &[]).is_err(), "unpinned");
        let wrong = [Pin {
            id: SYSTEM_SCOPES_ID,
            digest: crate::layout::PackageDigest([0; 32]),
        }];
        assert!(load_system_scopes(&dir, &wrong).is_err(), "pin mismatch");
        // A component in a data package or an extra entry is refused.
        let bad = tmp();
        let d2 = bad.path().join(SYSTEM_SCOPES_ID);
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::set_permissions(&d2, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        put(
            &d2,
            "manifest.toml",
            &std::fs::read(dir.join("manifest.toml")).unwrap(),
        );
        put(&d2, "scopes.toml", SCOPES.as_bytes());
        put(&d2, "plugin.wasm", b"\0asm");
        assert!(load_scopes_dir(&d2).is_err());
        // Malformed scopes data fails closed.
        put(&dir, "scopes.toml", b"schema = 99\n");
        assert!(load_scopes_dir(&dir).is_err());
    }

    #[test]
    fn g19_the_classifier_table_fails_closed() {
        let s = parse_scopes(SCOPES).expect("scopes");
        let app = IdEvidence::exe("/usr/bin/gedit");
        let cls = |scopes: Option<&SystemScopes>,
                   uid: bool,
                   ev: Option<&IdEvidence>,
                   term: bool| { classify_app(scopes, uid, ev, term) };
        assert_eq!(
            cls(Some(&s), true, Some(&app), false),
            Classification::Ordinary
        );
        assert_eq!(cls(None, true, Some(&app), false), Classification::Unknown);
        assert_eq!(
            cls(Some(&s), false, Some(&app), false),
            Classification::Unknown
        );
        assert_eq!(cls(Some(&s), true, None, false), Classification::Unknown);
        assert_eq!(
            cls(Some(&s), true, Some(&app), true),
            Classification::Unknown
        );
        for (path, want) in [
            ("/usr/bin/shell-app", SsKind::Shell),
            ("/usr/bin/auth-prompt", SsKind::Authentication),
            ("/usr/bin/consent-ui", SsKind::Shell),
            ("/usr/bin/gorca", SsKind::Gorca),
        ] {
            let ev = IdEvidence::exe(path);
            assert_eq!(
                cls(Some(&s), true, Some(&ev), false),
                Classification::System(want)
            );
        }
        assert_eq!(
            cls(
                Some(&s),
                true,
                Some(&IdEvidence::exe("/usr/bin/python3")),
                false
            ),
            Classification::Unknown,
            "an interpreter alone identifies no application"
        );
        assert_eq!(
            cls(
                Some(&s),
                true,
                Some(&IdEvidence::Desktop("org.example.App".into())),
                false
            ),
            Classification::Ordinary
        );
        assert_eq!(
            cls(Some(&s), true, Some(&IdEvidence::Snap("app".into())), false),
            Classification::Ordinary
        );
        assert_eq!(
            cls(
                Some(&s),
                true,
                Some(&IdEvidence::Flatpak("org.x.Y".into())),
                false
            ),
            Classification::Ordinary
        );
        // MV-9 matches selectors in every form.
        for bad in [
            "shell-app",
            "exe:/usr/bin/shell-app",
            "auth-prompt",
            "gorca",
            "python3",
            "exe:/usr/bin/python3",
        ] {
            let sel = IdSelector::parse(bad).expect("sel");
            assert!(s.selector_is_system(&sel), "{bad}");
        }
        for ok in ["gedit", "exe:/usr/bin/gedit", "snap:app", "desktop:org.x.Y"] {
            let sel = IdSelector::parse(ok).expect("sel");
            assert!(!s.selector_is_system(&sel), "{ok}");
        }
    }
}
