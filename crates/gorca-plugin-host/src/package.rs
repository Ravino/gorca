// SPDX-License-Identifier: GPL-3.0-or-later
//! Package loading: manifest v2, the package digest, the first-party pin list, tier
//! classification (ADR-0026 §2.5.3, §2.7; ADR-0031 §2.2).
//!
//! A package is a closed directory (see [`crate::layout`]). The loader reads every file once,
//! hashes those bytes into the package digest and uses only those bytes afterwards: the manifest
//! it parses, the component it compiles and the catalogs it registers are the ones the digest
//! covers.

use std::collections::BTreeMap;
use std::path::Path;

use gorca_i18n::ext::ExtCatalog;
use gorca_model::sem::{EvidenceKind, Group};
use sha2::{Digest as _, Sha256};
use toml_edit::{DocumentMut, Item, TableLike};

use crate::layout::{
    COMPONENT_PATH, Content, LayoutError, MANIFEST_PATH, OwnerPolicy, PackageDigest, PackageFiles,
    RefuseCode, package_digest, read_package, read_package_with,
};
use crate::sysscope::{IdSelector, SCOPES_PATH, SystemScopes};
use crate::text::{Field, ascii_identity, attribution_conflict};
use crate::trust::{PermError, Perms, TrustTier, effective_grants, parse_perm};
use crate::urlmatch::UrlPattern;

pub use crate::layout::{
    MAX_COMPONENT_BYTES, MAX_MANIFEST_BYTES, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES,
};

/// The base manifest version. v1 (no `manifest-version`) is refused.
pub const MANIFEST_VERSION: i64 = 2;
/// The newest manifest version this host reads. Version 3 adds `[[input]]` and `[[pass-keys]]`
/// and the `input-policy` grant (ADR-0032 section 5, slices IP-1 and IP-2); version 4 adds
/// `show = "checkbox"` and the `activate` effect/step (ADR-0028 r5, ADR-0040 §2.2) with WIT
/// 0.12. Versions 2, 3 and 4 are read.
pub const MANIFEST_VERSION_MAX: i64 = 4;
/// `[[pass-keys]]` tables per plugin (ADR-0032 PK-11).
pub const MAX_PASS_SETS: usize = 8;
/// Chords per pass set (PK-1).
pub const MAX_PASS_CHORDS: usize = 16;
/// `[[input]]` rows per plugin (PK-11: 64 declarations per scope and plugin).
pub const MAX_INPUT_ROWS: usize = 64;
/// `[[selector]]` rows per plugin (ADR-0028 G-7).
pub const MAX_SELECTORS: usize = 32;
/// `[[vaction]]` rows per plugin.
pub const MAX_VACTION_ROWS: usize = 64;
/// `[[vgroup]]` rows per plugin (ADR-0029 SN-6: 64 containers per owner).
pub const MAX_VGROUP_ROWS: usize = 64;
/// Steps of one manifest virtual action (ADR-0028 PA-5: the host call-size check, never a cap).
pub const MAX_VACTION_STEPS: usize = 64;
/// Default instance memory (B-7).
pub const DEFAULT_MEMORY_MIB: u32 = 16;
/// Maximum a first-party manifest may ask for (B-7).
pub const MAX_MEMORY_MIB: u32 = 64;
/// Reserved id prefix.
pub const RESERVED_PREFIX: &str = "gorca.";
/// Prefix a plugin under development loads under.
pub const DEV_PREFIX: &str = "dev.";
/// Longest display name (printable characters).
pub const MAX_NAME_CHARS: usize = 40;
/// Longest author string (bytes).
pub const MAX_AUTHOR_BYTES: usize = 80;
/// First line of `plugins/pins.txt`.
pub const PINS_FORMAT_LINE: &str = "# gorca-pins v2";

/// One entry of the compiled-in first-party list.
#[derive(Debug, Clone, Copy)]
pub struct Pin {
    /// Plugin id (reserved).
    pub id: &'static str,
    /// The package digest (PD-1): manifest, component and catalogs.
    pub digest: PackageDigest,
}

/// The first-party pin list compiled into the daemon (kept empty here; the daemon compiles in
/// `plugins/pins.txt` and passes the parsed list).
pub const FIRST_PARTY_PINS: &[Pin] = &[];

/// The result of reading a pin list, with what was skipped.
#[derive(Debug)]
pub struct PinParse {
    /// The pins read (empty when the format line is missing).
    pub pins: Vec<Pin>,
    /// False when the first line is not [`PINS_FORMAT_LINE`] (the v1 shape).
    pub format_ok: bool,
    /// 1-based numbers of the lines that are neither blank, comment nor a valid `<id> <digest>`.
    pub bad_lines: Vec<usize>,
}

/// Read a pin list: the line [`PINS_FORMAT_LINE`] first, then `<id> <64 hex digits>` per line;
/// other `#` comments and blank lines are ignored.
#[must_use]
pub fn parse_pins_checked(text: &str) -> PinParse {
    let mut out = PinParse {
        pins: Vec::new(),
        format_ok: false,
        bad_lines: Vec::new(),
    };
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty());
    match lines.next() {
        Some((_, l)) if l == PINS_FORMAT_LINE => out.format_ok = true,
        _ => return out,
    }
    for (n, l) in lines.filter(|(_, l)| !l.starts_with('#')) {
        let parsed = l.split_once(char::is_whitespace).and_then(|(id, hex)| {
            let digest = PackageDigest::from_hex(hex.trim())?;
            Some((id, digest))
        });
        match parsed {
            Some((id, digest)) if !out.pins.iter().any(|p| p.id == id) => {
                // The list lives as long as the daemon.
                let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
                out.pins.push(Pin { id, digest });
            }
            _ => out.bad_lines.push(n),
        }
    }
    out
}

/// Parse a pin list for use: a list without the v2 format line is empty and a bad line is
/// skipped (and logged by number): an unpinned package is refused, which fails closed.
#[must_use]
pub fn parse_pins(text: &str) -> Vec<Pin> {
    let r = parse_pins_checked(text);
    if !r.format_ok {
        tracing::warn!("pin list has no `{PINS_FORMAT_LINE}` first line: no first-party pin");
    }
    for n in &r.bad_lines {
        tracing::warn!(
            line = n,
            "pin list line skipped: not `<id> <package digest>`"
        );
    }
    r.pins
}

/// Where a package came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `/usr/lib/gorca/addons/`: eligible for T2 if pinned.
    Installed,
    /// A local third-party package (`$XDG_DATA_HOME/gorca/plugins`).
    User,
    /// `--ext-dev DIR`.
    DevDir,
}

/// The plugin world a component targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum World {
    /// `app-module`.
    AppModule,
    /// `site`.
    Site,
    /// `data`: a K0 data-only package (no component, T2 only, ADR-0031 §2.11.4).
    Data,
}

/// What the writer may do about a plugin on a focus change (manifest `[plugin] class`). A label
/// is a prior and a hard constraint of the scheduler, never a promise (ADR-0026 section
/// 2.4.7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Priority {
    /// No label: the scheduler starts from the middle prior and learns the rest.
    #[default]
    Unlabelled,
    /// The writer may wait for it, up to the 0.3 ms bound: for work that is cheap enough to be
    /// in the first utterance (the row names of a chat list).
    Interactive,
    /// The writer never waits for it and it never gates a turn: its facts always arrive as
    /// refinements. For anything heavier.
    Refinement,
}

/// `[permissions.contribute-facts]`: the groups and class an add-on asks to contribute
/// (ADR-0024 §2.10). The grant bridge turns this into a `GrantRequest`; the policy still
/// clamps every limit and rejects primary-only groups and non-first-party `secondary`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContributeFacts {
    /// Requested group names (`Group` or `EvidenceKind` registry names). `None` means the
    /// permission default: every non-primary semantic group and all evidence.
    pub groups: Option<Vec<String>>,
    /// Requested class: `"inferred"` (default) or `"secondary"` (first-party only).
    pub class: Option<String>,
}

/// A validated manifest (v2).
#[derive(Debug, Clone)]
pub struct Manifest {
    /// Plugin id.
    pub id: String,
    /// Display name for attribution and review.
    pub name: String,
    /// Version string (semver, informational).
    pub version: String,
    /// Author (free text, shown in review).
    pub author: String,
    /// Behaviour floor (`x.y.z`); compatibility itself is computed by linking (ADR-0019 V-7).
    pub min_gorca: String,
    /// World.
    pub world: World,
    /// Declared permissions (not yet granted).
    pub declared: Perms,
    /// The declared grants by name, in manifest order.
    pub grants: Vec<String>,
    /// `[permissions.contribute-facts]`: requested fact groups and class.
    pub contribute_facts: Option<ContributeFacts>,
    /// `[permissions.reasons]`: grant name to a key of the package's own catalog.
    pub reasons: BTreeMap<String, String>,
    /// Requested instance memory in MiB.
    pub memory_mib: u32,
    /// `[plugin] class`: whether the writer may wait for this plugin's facts.
    pub priority: Priority,
    /// `[match] apps`: application identities; empty = any application.
    pub apps: Vec<String>,
    /// The same entries parsed as identity selectors (MV-8).
    pub selectors: Vec<IdSelector>,
    /// `[match] urls`: document URL patterns (structured, see `urlmatch`); empty = no URL
    /// condition.
    pub urls: Vec<UrlPattern>,
    /// `[[watch]]` selectors: the nodes the plugin's `derive` is called for.
    pub watches: Vec<Watch>,
    /// `manifest-version` as written (2 or 3).
    pub manifest_version: i64,
    /// `[[pass-keys]]` chord sets (manifest v3).
    pub pass_keys: Vec<PassKeys>,
    /// `[[input]]` rows (manifest v3): item focus and pass sets per node or page.
    pub inputs: Vec<InputRow>,
    /// `[[selector]]` rows (manifest v3, ADR-0028 G-7): selector ids used by virtual actions.
    pub action_selectors: Vec<SelectorRow>,
    /// `[[vaction]]` rows (manifest v3, ADR-0028 §2.7): native manifest virtual actions.
    pub vaction_rows: Vec<VActionRow>,
    /// `[permissions.structure] roles`: the synthetic roles the package may declare
    /// (ADR-0029 SN-7, registry codes).
    pub structure_roles: Vec<u8>,
    /// `[[vgroup]]` rows (manifest v3, ADR-0029): native manifest virtual containers.
    pub vgroup_rows: Vec<VGroupRow>,
    /// `[permissions.offer-actions] kinds`: the action kinds the package may offer.
    pub offer_kinds: Vec<u8>,
    /// `[permissions.offer-actions] effects`: the step kinds the package may use.
    pub offer_effects: Vec<StepKind>,
    /// `[permissions.keys] chords`: the chords a `keys` step may inject (ADR-0032 KS-1).
    pub key_chords: Vec<String>,
    /// `[provides] system-scopes`: the file of `world = "data"` packages (ADR-0031 §2.11.4).
    pub provides_system_scopes: Option<String>,
}

/// One `[[selector]]` row: the native matcher conditions of a manifest selector id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorRow {
    /// Selector id (non-zero, unique per manifest).
    pub id: u16,
    /// HTML tag.
    pub tag: Option<String>,
    /// One class token.
    pub class: Option<String>,
    /// Authored ARIA role.
    pub aria_role: Option<String>,
}

impl SelectorRow {
    /// True when the node's observed attributes satisfy every condition.
    #[must_use]
    pub fn matches(&self, tag: Option<&str>, class: Option<&str>, aria_role: Option<&str>) -> bool {
        self.tag.as_deref().is_none_or(|t| tag == Some(t))
            && self
                .class
                .as_deref()
                .is_none_or(|c| class.is_some_and(|cl| cl.split_ascii_whitespace().any(|x| x == c)))
            && self
                .aria_role
                .as_deref()
                .is_none_or(|r| aria_role == Some(r))
    }
}

/// A step kind of the closed set (permissions `effects`, manifest rows).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StepKind {
    Invoke,
    Focus,
    ScrollIntoView,
    Pointer,
    Hover,
    Keys,
    AwaitNode,
    Cursor,
    Activate,
}

impl StepKind {
    /// The manifest name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            StepKind::Invoke => "invoke",
            StepKind::Focus => "focus",
            StepKind::ScrollIntoView => "scroll-into-view",
            StepKind::Pointer => "pointer",
            StepKind::Hover => "hover",
            StepKind::Keys => "keys",
            StepKind::AwaitNode => "await-node",
            StepKind::Cursor => "cursor",
            StepKind::Activate => "activate",
        }
    }

    fn parse(s: &str) -> Option<StepKind> {
        Some(match s {
            "invoke" => StepKind::Invoke,
            "focus" => StepKind::Focus,
            "scroll-into-view" => StepKind::ScrollIntoView,
            "pointer" => StepKind::Pointer,
            "hover" => StepKind::Hover,
            "keys" => StepKind::Keys,
            "await-node" => StepKind::AwaitNode,
            "cursor" => StepKind::Cursor,
            "activate" => StepKind::Activate,
            _ => return None,
        })
    }
}

/// Where a manifest `[[vaction]]` row applies.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VActionOn {
    /// Every node a `[[watch]]` selector with this id matches.
    Watch(u16),
    /// Every node a `[[selector]]` with this id matches.
    Selector(u16),
}

/// The node a manifest step acts on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VTargetRow {
    Host,
    SubMatch(u16),
    Awaited,
}

/// Where a pointer step aims.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AimRow {
    Centre,
    At { x: u16, y: u16 },
    Outside(VTargetRow),
}

/// Logical pointer button.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ButtonRow {
    Left,
    Middle,
    Right,
}

/// A manifest pointer step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointerRow {
    pub target: VTargetRow,
    pub button: ButtonRow,
    pub clicks: u8,
    pub aim: AimRow,
}

/// A manifest hover step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverRow {
    pub target: VTargetRow,
    pub aim: AimRow,
}

/// A manifest await-node step.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AwaitRow {
    pub selector: u16,
    pub within_ms: u16,
}

/// One key chord of a manifest `keys` step.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ChordRow {
    pub keysym: u32,
    pub mods: u8,
}

/// What a manifest `activate` step asks for (ADR-0040 §2.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ActivateIntentRow {
    Primary,
    DoubleClick,
    ContextMenu,
    Toggle,
    Select,
    Expand,
}

/// What a manifest `activate` step verifies (ADR-0040 §2.6).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VerifyKindRow {
    State,
    Children,
    FocusOrWindow,
    Any,
}

/// A manifest `verify` spec.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct VerifySpecRow {
    pub kind: VerifyKindRow,
    pub within_ms: u16,
}

/// A manifest `activate` step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivationRow {
    pub target: VTargetRow,
    pub intent: ActivateIntentRow,
    pub verify: Option<VerifySpecRow>,
}

/// One step of a manifest virtual action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VStepRow {
    Invoke(VTargetRow, u16),
    Focus(VTargetRow),
    ScrollIntoView(VTargetRow),
    Pointer(PointerRow),
    Hover(HoverRow),
    Keys(Vec<ChordRow>),
    Await(AwaitRow),
    Cursor(VTargetRow),
    Activate(ActivationRow),
}

impl VStepRow {
    /// The step kind.
    #[must_use]
    pub const fn kind(&self) -> StepKind {
        match self {
            VStepRow::Invoke(..) => StepKind::Invoke,
            VStepRow::Focus(_) => StepKind::Focus,
            VStepRow::ScrollIntoView(_) => StepKind::ScrollIntoView,
            VStepRow::Pointer(_) => StepKind::Pointer,
            VStepRow::Hover(_) => StepKind::Hover,
            VStepRow::Keys(_) => StepKind::Keys,
            VStepRow::Await(_) => StepKind::AwaitNode,
            VStepRow::Cursor(_) => StepKind::Cursor,
            VStepRow::Activate(_) => StepKind::Activate,
        }
    }
}

/// How a manifest virtual action is presented.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShowRow {
    Attached,
    Button,
    Checkbox,
}

/// Where a manifest `[[vgroup]]` row's declared parent is matched.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VGroupOn {
    /// Every node a `[[watch]]` selector with this id matches.
    Watch(u16),
    /// Every node a `[[selector]]` with this id matches.
    Selector(u16),
}

/// One end of a manifest span (the native side of WIT `member-spec`; no node handles in data).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MemberRow {
    FirstChild,
    FirstMatch(u16),
    LastMatch(u16),
}

/// A manifest `span`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanRow {
    Range(MemberRow, MemberRow),
    Until(MemberRow, u16),
    Set(u16),
}

/// One `[[vgroup]]` row: a virtual container declared as data (ADR-0029 §2.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VGroupRow {
    /// Where the declared parent is matched.
    pub parent: VGroupOn,
    /// Plugin-local id, unique per parent.
    pub id: u16,
    /// Role registry code (SN-7).
    pub role: u8,
    /// Catalog key of the owner's i18n catalog.
    pub name: String,
    /// The run of siblings.
    pub span: SpanRow,
}

/// One `[[vaction]]` row: a virtual action declared as data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VActionRow {
    /// Where the action applies.
    pub on: VActionOn,
    /// Plugin-local id.
    pub id: u16,
    /// Catalog key of the owner's i18n catalog.
    pub label: String,
    /// Action kind registry code.
    pub kind: u8,
    /// Enter candidate.
    pub primary: bool,
    /// Presentation.
    pub show: ShowRow,
    /// Plan steps (1..=64).
    pub steps: Vec<VStepRow>,
}

/// One `[[pass-keys]]` table: a chord list the plugin asks the reader not to grab while the set
/// is active (ADR-0032 PK-1). The chords are syntactically valid (ADR-0005 chord syntax, one
/// press, no modifier-only key); which of them may actually pass is decided against the
/// effective keymap (PK-2), not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassKeys {
    /// Set id, 1..=8.
    pub id: u8,
    /// The chords, 1..=16.
    pub chords: Vec<gorca_config::ChordSpec>,
}

/// Where an `[[input]]` row applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOn {
    /// Every node a `[[watch]]` selector with this id matches.
    Watch(u16),
    /// The root of every document of the plugin's scope.
    Page,
}

/// An item-focus rule (`items = "browse" | "core"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRule {
    /// Stay in browse mode when focus lands on an item (IF-3).
    Browse,
    /// Keep the default rule explicitly.
    Core,
}

/// One `[[input]]` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputRow {
    /// Where it applies.
    pub on: InputOn,
    /// The item-focus rule, if any.
    pub items: Option<ItemRule>,
    /// The `[[pass-keys]]` id attached, if any.
    pub pass_keys: Option<u8>,
}

/// Longest list in `[match]` and number of `[[watch]]` tables (a manifest is untrusted input).
pub const MAX_MATCH_ENTRIES: usize = 32;
/// Longest single matcher string.
pub const MAX_MATCH_LEN: usize = 256;

/// A `[[watch]]` selector: every condition present must hold. Evaluated natively against the
/// observed (S0) attributes of a node; guest code runs only for nodes a selector matched (PM-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    /// Selector id handed to `derive` in `dirty.watch` (non-zero).
    pub id: u16,
    /// HTML tag (neutral attribute `tag`).
    pub tag: Option<String>,
    /// One class token (neutral attribute `class`, whitespace separated).
    pub class: Option<String>,
    /// Authored ARIA role (neutral attribute `aria-role`).
    pub aria_role: Option<String>,
    /// Registry role name (`SemRole::name`, AP-8): the node's observed semantic role.
    pub role: Option<String>,
    /// AT-SPI `AccessibleId` (AP-8), additive to the web attribute keys.
    pub accessible_id: Option<String>,
}

impl Watch {
    /// True when the node's attributes satisfy every condition (the web keys).
    #[must_use]
    pub fn matches(&self, tag: Option<&str>, class: Option<&str>, aria_role: Option<&str>) -> bool {
        self.tag.as_deref().is_none_or(|t| tag == Some(t))
            && self
                .class
                .as_deref()
                .is_none_or(|c| class.is_some_and(|cl| cl.split_ascii_whitespace().any(|x| x == c)))
            && self
                .aria_role
                .as_deref()
                .is_none_or(|r| aria_role == Some(r))
    }

    /// True when every condition matches, including the additive application keys `role` and
    /// `accessible-id` (AP-8, manifest-version 2 additions).
    #[must_use]
    pub fn matches_ext(
        &self,
        tag: Option<&str>,
        class: Option<&str>,
        aria_role: Option<&str>,
        role: Option<&str>,
        accessible_id: Option<&str>,
    ) -> bool {
        self.matches(tag, class, aria_role)
            && self.role.as_deref().is_none_or(|r| role == Some(r))
            && self
                .accessible_id
                .as_deref()
                .is_none_or(|a| accessible_id == Some(a))
    }
}

impl Manifest {
    /// True when `app` (and, when URL globs are declared, `url`) satisfy `[match]`.
    #[must_use]
    pub fn matches_scope(&self, app: &str, url: Option<&str>) -> bool {
        let app_ok = self.apps.is_empty() || self.apps.iter().any(|a| a == app);
        let url_ok =
            self.urls.is_empty() || url.is_some_and(|u| self.urls.iter().any(|g| g.matches(u)));
        app_ok && url_ok
    }
}

/// Why a package was refused.
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    /// The closed layout, a cap, an owner or a mode was refused.
    #[error(transparent)]
    Layout(#[from] LayoutError),
    /// Manifest is not valid.
    #[error("manifest: {0}")]
    Manifest(String),
    /// `manifest-version` is absent (v1) or not a supported one.
    #[error(
        "manifest version {0} is not supported: this gorca reads manifest-version = 2, 3 or 4 only"
    )]
    ManifestVersion(String),
    /// A third-party manifest rule (ADR-0031 MV-1..MV-6) failed.
    #[error("manifest rule {rule}: {why}")]
    Rule {
        /// `MV-1`..`MV-6`.
        rule: &'static str,
        /// What is wrong.
        why: String,
    },
    /// A permission is unknown or not allowed.
    #[error(transparent)]
    Perm(#[from] PermError),
    /// The id is reserved and the package is not the pinned first-party one.
    #[error("id `{0}` is reserved")]
    ReservedId(String),
    /// Installed under the first-party directory but the digest differs from the pin.
    #[error("package digest of `{0}` does not match its first-party pin")]
    PinMismatch(String),
    /// Installed under the first-party directory but not on the pin list.
    #[error("`{0}` is not on the first-party pin list")]
    NotPinned(String),
    /// A dev package must load as `dev.<id>`.
    #[error("dev package id `{0}` must start with `dev.`")]
    DevIdPrefix(String),
}

impl PackageError {
    /// A stable code for logs: no manifest text, no pattern, no host (ADR-0031 LG-2).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Layout(e) => e.code.as_str(),
            Self::Manifest(_) => "manifest",
            Self::ManifestVersion(_) => "manifest-version",
            Self::Rule { rule, .. } => match *rule {
                "MV-1" => "mv-1",
                "MV-2" => "mv-2",
                "MV-3" => "mv-3",
                "MV-4" => "mv-4",
                "MV-5" => "mv-5",
                "MV-6" => "mv-6",
                "MV-9" => "system-identity",
                _ => "mv",
            },
            Self::Perm(_) => "permission",
            Self::ReservedId(_) => "reserved-id",
            Self::PinMismatch(_) => "pin-mismatch",
            Self::NotPinned(_) => "not-pinned",
            Self::DevIdPrefix(_) => "dev-id-prefix",
        }
    }
}

fn mf(msg: impl Into<String>) -> PackageError {
    PackageError::Manifest(msg.into())
}

/// Keys of `table` must all be in `allowed` (MV-7: the schema is closed).
fn closed(table: &dyn TableLike, allowed: &[&str], ctx: &str) -> Result<(), PackageError> {
    for (k, _) in table.iter() {
        if !allowed.contains(&k) {
            return Err(mf(format!("unknown key `{k}` in {ctx}")));
        }
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    // [a-z0-9-]+(\.[a-z0-9-]+)+ , at most 64 bytes.
    id.len() <= 64
        && id.split('.').count() >= 2
        && id.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The plugin id rule (`[a-z0-9-]+(\.[a-z0-9-]+)+`, at most 64 bytes), exposed for the SDK
/// scaffold and the CLI (QL-5).
#[must_use]
pub fn valid_plugin_id(id: &str) -> bool {
    valid_id(id)
}

fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
}

/// `x.y.z` with an optional `-pre` and `+build` suffix of `[0-9A-Za-z.-]`.
fn valid_semver(v: &str) -> bool {
    if v.len() > 64 {
        return false;
    }
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => (&v[..i], &v[i + 1..]),
        None => (v, ""),
    };
    let ok_rest = rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'+');
    let parts: Vec<&str> = core.split('.').collect();
    ok_rest && parts.len() == 3 && parts.iter().all(|p| numeric(p))
}

/// Parse and validate manifest text: manifest v2, closed schema (MV-7), the rules that hold for
/// every tier. Nesting depth is bounded by `toml_edit`'s own recursion limit. The third-party rules MV-1..MV-6 are [`check_third_party`]; MV-3 is
/// [`check_reasons`].
pub fn parse_manifest(text: &str) -> Result<Manifest, PackageError> {
    let doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| mf(e.to_string()))?;
    match doc.get("manifest-version") {
        None => {
            return Err(PackageError::ManifestVersion(
                "1 (no manifest-version)".into(),
            ));
        }
        Some(v) => match v.as_integer() {
            Some(MANIFEST_VERSION..=MANIFEST_VERSION_MAX) => {}
            Some(n) => return Err(PackageError::ManifestVersion(n.to_string())),
            None => return Err(PackageError::ManifestVersion("(not an integer)".into())),
        },
    }
    let manifest_version = doc
        .get("manifest-version")
        .and_then(Item::as_integer)
        .unwrap_or(MANIFEST_VERSION);
    closed(
        doc.as_table(),
        &[
            "manifest-version",
            "plugin",
            "permissions",
            "match",
            "watch",
            "input",
            "pass-keys",
            "selector",
            "vaction",
            "vgroup",
            "provides",
        ],
        "the manifest",
    )?;
    // MV-7: a closed schema grows only with a version.
    if manifest_version < 3 {
        for t in ["input", "pass-keys", "selector", "vaction", "vgroup"] {
            if doc.get(t).is_some() {
                return Err(mf(format!("[[{t}]] needs manifest-version = 3")));
            }
        }
    }
    let plugin = doc
        .get("plugin")
        .and_then(Item::as_table_like)
        .ok_or_else(|| mf("missing [plugin]"))?;
    closed(
        plugin,
        &[
            "id",
            "name",
            "version",
            "author",
            "world",
            "class",
            "min-gorca",
            "memory-mib",
        ],
        "[plugin]",
    )?;
    let get = |k: &str| -> Result<&str, PackageError> {
        plugin
            .get(k)
            .and_then(Item::as_str)
            .ok_or_else(|| mf(format!("missing or non-string plugin.{k}")))
    };
    let id = get("id")?;
    if !valid_id(id) {
        return Err(mf(format!("bad plugin.id `{id}`")));
    }
    let name = get("name")?;
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || !ascii_identity(name)
        || name.trim() != name
    {
        return Err(mf(
            "plugin.name must be 1..40 ASCII characters: letters, digits, space and . - _ ' ( ) &",
        ));
    }
    let version = get("version")?;
    if !valid_semver(version) {
        return Err(mf("plugin.version must be a semantic version"));
    }
    let author = get("author")?;
    if author.is_empty()
        || author.len() > MAX_AUTHOR_BYTES
        || !ascii_identity(author)
        || author.trim() != author
    {
        return Err(mf(
            "plugin.author must be 1..80 ASCII characters: letters, digits, space and . - _ ' ( ) &",
        ));
    }
    let min_gorca = get("min-gorca")?;
    if min_gorca.split('.').count() != 3 || !min_gorca.split('.').all(numeric) {
        return Err(mf("plugin.min-gorca must be x.y.z"));
    }
    let world = match get("world")? {
        "app-module" => World::AppModule,
        "site" => World::Site,
        "data" => World::Data,
        w => return Err(mf(format!("unknown world `{w}`"))),
    };
    let provides_system_scopes = match doc.get("provides") {
        None => None,
        Some(t) => {
            let t = t
                .as_table_like()
                .ok_or_else(|| mf("[provides] is not a table"))?;
            closed(t, &["system-scopes"], "[provides]")?;
            let value = t
                .get("system-scopes")
                .and_then(Item::as_str)
                .map(str::to_owned);
            if t.len() != 1 || value.is_none() {
                return Err(mf("[provides] needs a string `system-scopes`"));
            }
            value
        }
    };
    if matches!(world, World::Data) {
        if provides_system_scopes.as_deref() != Some(SCOPES_PATH) {
            return Err(mf(
                "world = \"data\" requires [provides] system-scopes = \"scopes.toml\"",
            ));
        }
    } else if provides_system_scopes.is_some() {
        return Err(mf("[provides] is only for world = \"data\""));
    }
    let priority = match plugin.get("class") {
        None => Priority::Unlabelled,
        Some(c) => match c.as_str() {
            Some("interactive") => Priority::Interactive,
            Some("refinement") => Priority::Refinement,
            _ => return Err(mf("unknown plugin.class")),
        },
    };
    let memory_mib = match plugin.get("memory-mib") {
        None => DEFAULT_MEMORY_MIB,
        Some(v) => v
            .as_integer()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (1..=MAX_MEMORY_MIB).contains(n))
            .ok_or_else(|| mf("memory-mib out of range"))?,
    };
    let perms = parse_permissions(&doc)?;
    let (declared, grants, reasons) = (perms.declared, perms.grants.clone(), perms.reasons.clone());
    let (apps, urls) = parse_match(&doc)?;
    let selectors = apps
        .iter()
        .map(|a| IdSelector::parse(a).map_err(|e| mf(format!("match.apps: {e}"))))
        .collect::<Result<Vec<_>, _>>()?;
    let watches = parse_watches(&doc)?;
    let pass_keys = parse_pass_keys(&doc)?;
    let inputs = parse_inputs(&doc, &watches, &pass_keys)?;
    let action_selectors = parse_selector_rows(&doc)?;
    let vaction_rows =
        parse_vaction_rows(&doc, &watches, &action_selectors, &perms, manifest_version)?;
    let vgroup_rows = parse_vgroup_rows(&doc, &watches, &action_selectors, &perms)?;
    if manifest_version < 3 && declared.contains(Perms::INPUT_POLICY) {
        return Err(mf("the `input-policy` grant needs manifest-version = 3"));
    }
    if manifest_version < 3
        && (declared.contains(Perms::OFFER_ACTIONS)
            || declared.contains(Perms::KEYS)
            || declared.contains(Perms::HOVER))
    {
        return Err(mf("the virtual-action grants need manifest-version = 3"));
    }
    if manifest_version < 4
        && (perms.offer_effects.contains(&StepKind::Activate)
            || declared.contains(Perms::WEB_EVENTS))
    {
        return Err(mf(
            "the `activate` effect and `web-events` grant need manifest-version = 4",
        ));
    }
    if (!inputs.is_empty() || !pass_keys.is_empty()) && !declared.contains(Perms::INPUT_POLICY) {
        return Err(mf(
            "[[input]] and [[pass-keys]] need the `input-policy` grant",
        ));
    }
    if !vaction_rows.is_empty() && !declared.contains(Perms::OFFER_ACTIONS) {
        return Err(mf("[[vaction]] needs the `offer-actions` grant"));
    }
    if (!action_selectors.is_empty() || !vaction_rows.is_empty()) && manifest_version < 3 {
        return Err(mf("[[selector]] and [[vaction]] need manifest-version = 3"));
    }
    if !perms.structure_roles.is_empty() && !declared.contains(Perms::STRUCTURE) {
        return Err(mf("[permissions.structure] needs the `structure` grant"));
    }
    if !vgroup_rows.is_empty() && !declared.contains(Perms::STRUCTURE) {
        return Err(mf("[[vgroup]] needs the `structure` grant"));
    }
    if !vgroup_rows.is_empty() && manifest_version < 3 {
        return Err(mf("[[vgroup]] needs manifest-version = 3"));
    }
    if !perms.key_chords.is_empty() && !declared.contains(Perms::KEYS) {
        return Err(mf("[permissions.keys] needs the `keys` grant"));
    }
    if perms.offer_effects.contains(&StepKind::Keys) && !declared.contains(Perms::KEYS) {
        return Err(mf("the `keys` effect needs the `keys` grant"));
    }
    if !perms.offer_kinds.is_empty() && !declared.contains(Perms::OFFER_ACTIONS) {
        return Err(mf(
            "[permissions.offer-actions] needs the `offer-actions` grant",
        ));
    }
    for kind in &perms.offer_effects {
        if let Some(g) = step_grant(*kind)
            && !declared.contains(g)
        {
            return Err(mf(format!(
                "the `{}` effect needs its own grant",
                kind.name()
            )));
        }
    }
    if matches!(world, World::Data)
        && (!declared.is_empty()
            || !grants.is_empty()
            || !apps.is_empty()
            || !urls.is_empty()
            || !watches.is_empty()
            || !pass_keys.is_empty()
            || !inputs.is_empty()
            || !action_selectors.is_empty()
            || !vaction_rows.is_empty()
            || !vgroup_rows.is_empty()
            || !perms.structure_roles.is_empty())
    {
        return Err(mf(
            "a world = \"data\" package has no component, grants, match or UI rows",
        ));
    }
    Ok(Manifest {
        id: id.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        author: author.to_string(),
        min_gorca: min_gorca.to_string(),
        world,
        declared,
        grants,
        contribute_facts: perms.contribute_facts.clone(),
        reasons,
        memory_mib,
        priority,
        apps,
        selectors,
        urls,
        watches,
        manifest_version,
        pass_keys,
        inputs,
        action_selectors,
        vaction_rows,
        structure_roles: perms.structure_roles.clone(),
        vgroup_rows,
        offer_kinds: perms.offer_kinds.clone(),
        offer_effects: perms.offer_effects.clone(),
        key_chords: perms.key_chords.clone(),
        provides_system_scopes,
    })
}

fn array_of_tables<'a>(
    doc: &'a DocumentMut,
    key: &str,
    max: usize,
) -> Result<Option<&'a toml_edit::ArrayOfTables>, PackageError> {
    let Some(w) = doc.get(key) else {
        return Ok(None);
    };
    let tables = w
        .as_array_of_tables()
        .ok_or_else(|| mf(format!("{key} must be an array of tables")))?;
    if tables.len() > max {
        return Err(mf(format!("too many [[{key}]] tables")));
    }
    Ok(Some(tables))
}

/// `[[pass-keys]]`: `id = 1..=8`, `chords = [1..=16 chords]` (ADR-0032 PK-1).
fn parse_pass_keys(doc: &DocumentMut) -> Result<Vec<PassKeys>, PackageError> {
    let Some(tables) = array_of_tables(doc, "pass-keys", MAX_PASS_SETS)? else {
        return Ok(Vec::new());
    };
    let mut out: Vec<PassKeys> = Vec::new();
    for t in tables {
        closed(t, &["id", "chords"], "[[pass-keys]]")?;
        let id = t
            .get("id")
            .and_then(Item::as_integer)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=8).contains(n))
            .ok_or_else(|| mf("pass-keys.id must be 1..8"))?;
        if out.iter().any(|p| p.id == id) {
            return Err(mf(format!("duplicate pass-keys.id {id}")));
        }
        let arr = t
            .get("chords")
            .and_then(Item::as_array)
            .ok_or_else(|| mf("pass-keys.chords must be an array of strings"))?;
        if arr.is_empty() || arr.len() > MAX_PASS_CHORDS {
            return Err(mf("pass-keys.chords must hold 1..16 chords"));
        }
        let mut chords: Vec<gorca_config::ChordSpec> = Vec::with_capacity(arr.len());
        for v in arr {
            let text = v
                .as_str()
                .filter(|s| s.len() <= MAX_MATCH_LEN)
                .ok_or_else(|| mf("a pass-keys chord is not a string"))?;
            let spec = gorca_config::ChordSpec::parse(text)
                .map_err(|why| mf(format!("bad pass-keys chord: {why}")))?;
            if spec.presses != 1 {
                return Err(mf("a pass-keys chord is a single press"));
            }
            if !chords.contains(&spec) {
                chords.push(spec);
            }
        }
        out.push(PassKeys { id, chords });
    }
    Ok(out)
}

/// `[[input]]`: `on = "page" | { watch = N }`, `items = "browse" | "core"`, `pass-keys = N`.
fn parse_inputs(
    doc: &DocumentMut,
    watches: &[Watch],
    sets: &[PassKeys],
) -> Result<Vec<InputRow>, PackageError> {
    let Some(tables) = array_of_tables(doc, "input", MAX_INPUT_ROWS)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for t in tables {
        closed(t, &["on", "items", "pass-keys"], "[[input]]")?;
        let on_item = t.get("on").ok_or_else(|| mf("[[input]] needs `on`"))?;
        let on = if on_item.as_str() == Some("page") {
            InputOn::Page
        } else if let Some(w) = on_item.as_table_like() {
            closed(w, &["watch"], "input.on")?;
            let id = w
                .get("watch")
                .and_then(Item::as_integer)
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n != 0)
                .ok_or_else(|| mf("input.on.watch must be 1..65535"))?;
            if !watches.iter().any(|x| x.id == id) {
                return Err(mf("input.on.watch names no [[watch]] id"));
            }
            InputOn::Watch(id)
        } else {
            return Err(mf("input.on must be \"page\" or { watch = N }"));
        };
        let items = match t.get("items") {
            None => None,
            Some(v) => match v.as_str() {
                Some("browse") => Some(ItemRule::Browse),
                Some("core") => Some(ItemRule::Core),
                _ => return Err(mf("input.items must be \"browse\" or \"core\"")),
            },
        };
        let pass_keys = match t.get("pass-keys") {
            None => None,
            Some(v) => {
                let id = v
                    .as_integer()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| mf("input.pass-keys must be a [[pass-keys]] id"))?;
                if !sets.iter().any(|s| s.id == id) {
                    return Err(mf("input.pass-keys names no [[pass-keys]] id"));
                }
                Some(id)
            }
        };
        if items.is_none() && pass_keys.is_none() {
            return Err(mf("an [[input]] row needs `items` or `pass-keys`"));
        }
        out.push(InputRow {
            on,
            items,
            pass_keys,
        });
    }
    Ok(out)
}

struct ParsedPermissions {
    declared: Perms,
    grants: Vec<String>,
    contribute_facts: Option<ContributeFacts>,
    reasons: BTreeMap<String, String>,
    offer_kinds: Vec<u8>,
    offer_effects: Vec<StepKind>,
    key_chords: Vec<String>,
    structure_roles: Vec<u8>,
}

fn parse_permissions(doc: &DocumentMut) -> Result<ParsedPermissions, PackageError> {
    let mut declared = Perms::empty();
    let mut grants: Vec<String> = Vec::new();
    let mut contribute_facts = None;
    let mut reasons = BTreeMap::new();
    let mut offer_kinds = Vec::new();
    let mut offer_effects = Vec::new();
    let mut key_chords = Vec::new();
    let mut structure_roles = Vec::new();
    let Some(t) = doc.get("permissions") else {
        return Ok(ParsedPermissions {
            declared,
            grants,
            contribute_facts,
            reasons,
            offer_kinds,
            offer_effects,
            key_chords,
            structure_roles,
        });
    };
    let t = t
        .as_table_like()
        .ok_or_else(|| mf("[permissions] is not a table"))?;
    closed(
        t,
        &[
            "grants",
            "reasons",
            "contribute-facts",
            "offer-actions",
            "keys",
            "structure",
        ],
        "[permissions]",
    )?;
    if let Some(arr) = t.get("grants") {
        let arr = arr
            .as_array()
            .ok_or_else(|| mf("permissions.grants is not an array"))?;
        for v in arr {
            let name = v.as_str().ok_or_else(|| mf("permission is not a string"))?;
            declared |= parse_perm(name)?;
            if grants.iter().any(|g| g == name) {
                return Err(mf(format!("duplicate grant `{name}`")));
            }
            grants.push(name.to_owned());
        }
    }
    if let Some(cf) = t.get("contribute-facts") {
        if !declared.contains(Perms::CONTRIBUTE_FACTS) {
            return Err(mf(
                "[permissions.contribute-facts] needs the `contribute-facts` grant",
            ));
        }
        let cf = cf
            .as_table_like()
            .ok_or_else(|| mf("permissions.contribute-facts is not a table"))?;
        closed(cf, &["groups", "class"], "[permissions.contribute-facts]")?;
        let mut parsed = ContributeFacts::default();
        if let Some(arr) = cf.get("groups") {
            let arr = arr
                .as_array()
                .ok_or_else(|| mf("permissions.contribute-facts.groups is not an array"))?;
            if arr.len() > 32 {
                return Err(mf(
                    "permissions.contribute-facts.groups holds at most 32 groups",
                ));
            }
            let mut groups: Vec<String> = Vec::new();
            for v in arr {
                let name = v
                    .as_str()
                    .ok_or_else(|| mf("contribute-facts group is not a string"))?;
                if let Some(g) = Group::from_name(name) {
                    if g.is_primary_only() {
                        return Err(mf(format!(
                            "contribute-facts group `{name}` is primary-only"
                        )));
                    }
                } else if EvidenceKind::from_name(name).is_none() {
                    return Err(mf(format!("unknown contribute-facts group `{name}`")));
                }
                if !groups.iter().any(|g| g == name) {
                    groups.push(name.to_owned());
                }
            }
            parsed.groups = Some(groups);
        }
        if let Some(cls) = cf.get("class") {
            let cls = cls
                .as_str()
                .ok_or_else(|| mf("permissions.contribute-facts.class is not a string"))?;
            if !matches!(cls, "inferred" | "secondary") {
                return Err(mf(
                    "permissions.contribute-facts.class must be \"inferred\" or \"secondary\"",
                ));
            }
            parsed.class = Some(cls.to_owned());
        }
        contribute_facts = Some(parsed);
    }
    if let Some(r) = t.get("reasons") {
        let r = r
            .as_table_like()
            .ok_or_else(|| mf("permissions.reasons is not a table"))?;
        for (k, v) in r.iter() {
            let key = v
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .ok_or_else(|| mf(format!("bad reason for `{k}`")))?;
            reasons.insert(k.to_owned(), key.to_owned());
        }
    }
    if let Some(o) = t.get("offer-actions") {
        let o = o
            .as_table_like()
            .ok_or_else(|| mf("permissions.offer-actions is not a table"))?;
        closed(o, &["kinds", "effects"], "[permissions.offer-actions]")?;
        if let Some(arr) = o.get("kinds") {
            let arr = arr
                .as_array()
                .ok_or_else(|| mf("permissions.offer-actions.kinds is not an array"))?;
            if arr.len() > 32 {
                return Err(mf("too many offer-actions kinds"));
            }
            for v in arr {
                let name = v
                    .as_str()
                    .ok_or_else(|| mf("offer-actions kind is not a string"))?;
                let code = vact_kind_code(name)
                    .ok_or_else(|| mf(format!("unknown offer-actions kind `{name}`")))?;
                if !offer_kinds.contains(&code) {
                    offer_kinds.push(code);
                }
            }
        }
        if let Some(arr) = o.get("effects") {
            let arr = arr
                .as_array()
                .ok_or_else(|| mf("permissions.offer-actions.effects is not an array"))?;
            if arr.len() > 16 {
                return Err(mf("too many offer-actions effects"));
            }
            for v in arr {
                let name = v
                    .as_str()
                    .ok_or_else(|| mf("offer-actions effect is not a string"))?;
                let kind = StepKind::parse(name)
                    .ok_or_else(|| mf(format!("unknown offer-actions effect `{name}`")))?;
                if !offer_effects.contains(&kind) {
                    offer_effects.push(kind);
                }
            }
        }
    }
    if let Some(k) = t.get("keys") {
        let k = k
            .as_table_like()
            .ok_or_else(|| mf("permissions.keys is not a table"))?;
        closed(k, &["chords"], "[permissions.keys]")?;
        if let Some(arr) = k.get("chords") {
            let arr = arr
                .as_array()
                .ok_or_else(|| mf("permissions.keys.chords is not an array"))?;
            if arr.len() > 16 {
                return Err(mf("permissions.keys.chords holds at most 16 chords"));
            }
            for v in arr {
                let text = v
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .ok_or_else(|| mf("a permissions.keys chord is not a string"))?;
                let spec = gorca_config::ChordSpec::parse(text)
                    .map_err(|why| mf(format!("bad permissions.keys chord: {why}")))?;
                if spec.presses != 1 {
                    return Err(mf("a permissions.keys chord is a single press"));
                }
                if key_chord_codes(text).is_none() {
                    return Err(mf(
                        "a permissions.keys chord must be a named key with shift/ctrl/alt only",
                    ));
                }
                if !key_chords.iter().any(|c| c == text) {
                    key_chords.push(text.to_owned());
                }
            }
        }
    }
    if let Some(s) = t.get("structure") {
        let s = s
            .as_table_like()
            .ok_or_else(|| mf("permissions.structure is not a table"))?;
        closed(s, &["roles"], "[permissions.structure]")?;
        if let Some(arr) = s.get("roles") {
            let arr = arr
                .as_array()
                .ok_or_else(|| mf("permissions.structure.roles is not an array"))?;
            if arr.is_empty() || arr.len() > 16 {
                return Err(mf("permissions.structure.roles holds 1..=16 roles"));
            }
            for v in arr {
                let name = v
                    .as_str()
                    .ok_or_else(|| mf("permissions.structure.roles entry is not a string"))?;
                let code = synth_role_code(name)
                    .ok_or_else(|| mf(format!("unknown structure role `{name}` (SN-7)")))?;
                if !structure_roles.contains(&code) {
                    structure_roles.push(code);
                }
            }
        }
    }
    Ok(ParsedPermissions {
        declared,
        grants,
        contribute_facts,
        reasons,
        offer_kinds,
        offer_effects,
        key_chords,
        structure_roles,
    })
}

/// Registry codes of the SN-7 synthetic roles (WIT `synth-role`).
fn synth_role_code(name: &str) -> Option<u8> {
    Some(match name {
        "region" => 1,
        "group" => 2,
        "toolbar" => 3,
        "list" => 4,
        "banner" => 16,
        "navigation" => 17,
        "main" => 18,
        "complementary" => 19,
        "contentinfo" => 20,
        "search" => 21,
        "form" => 22,
        _ => return None,
    })
}

/// Action-kind names of the manifest data form (ADR-0028 §2.1 registry).
fn vact_kind_code(name: &str) -> Option<u8> {
    Some(match name {
        "other" => 0,
        "activate" => 1,
        "open-menu" => 2,
        "reply" => 3,
        "open" => 4,
        "expand" => 5,
        "toggle" => 6,
        "copy" => 7,
        "react" => 8,
        "forward" => 9,
        "edit" => 10,
        "select" => 11,
        "delete" => 64,
        "leave" => 65,
        "block" => 66,
        "send" => 67,
        "report" => 68,
        _ => return None,
    })
}

/// `[[selector]]`: `id = 1..=65535`, `tag`, `class`, `aria-role` (at least one) — the same
/// native matcher as `[[watch]]`, with an explicit id (ADR-0028 G-7).
fn parse_selector_rows(doc: &DocumentMut) -> Result<Vec<SelectorRow>, PackageError> {
    let Some(tables) = array_of_tables(doc, "selector", MAX_SELECTORS)? else {
        return Ok(Vec::new());
    };
    let mut out: Vec<SelectorRow> = Vec::new();
    for t in tables {
        closed(t, &["id", "tag", "class", "aria-role"], "[[selector]]")?;
        let id = t
            .get("id")
            .and_then(Item::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| mf("selector.id must be 1..65535"))?;
        if out.iter().any(|s| s.id == id) {
            return Err(mf(format!("duplicate selector.id {id}")));
        }
        let opt = |k: &str| -> Result<Option<String>, PackageError> {
            match t.get(k) {
                None => Ok(None),
                Some(v) => v
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= MAX_MATCH_LEN)
                    .map(|s| Some(s.to_owned()))
                    .ok_or_else(|| mf(format!("bad selector.{k}"))),
            }
        };
        let row = SelectorRow {
            id,
            tag: opt("tag")?,
            class: opt("class")?,
            aria_role: opt("aria-role")?,
        };
        if row.tag.is_none() && row.class.is_none() && row.aria_role.is_none() {
            return Err(mf("a [[selector]] needs tag, class or aria-role"));
        }
        out.push(row);
    }
    Ok(out)
}

fn parse_target(item: &Item, selectors: &[SelectorRow]) -> Result<VTargetRow, PackageError> {
    if let Some(s) = item.as_str() {
        return match s {
            "host" => Ok(VTargetRow::Host),
            "awaited" => Ok(VTargetRow::Awaited),
            _ => Err(mf(
                "a step target is \"host\", \"awaited\" or { sub-match = N }",
            )),
        };
    }
    if let Some(t) = item.as_table_like() {
        closed(t, &["sub-match"], "vaction step target")?;
        let id = t
            .get("sub-match")
            .and_then(Item::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| mf("sub-match must be a selector id"))?;
        if !selectors.iter().any(|s| s.id == id) {
            return Err(mf(format!("sub-match names no [[selector]] id {id}")));
        }
        return Ok(VTargetRow::SubMatch(id));
    }
    Err(mf(
        "a step target is \"host\", \"awaited\" or { sub-match = N }",
    ))
}

fn parse_aim(item: &Item, selectors: &[SelectorRow]) -> Result<AimRow, PackageError> {
    if let Some(s) = item.as_str() {
        return match s {
            "centre" => Ok(AimRow::Centre),
            _ => Err(mf(
                "aim must be \"centre\", { at = [x, y] } or { outside = target }",
            )),
        };
    }
    let Some(t) = item.as_table_like() else {
        return Err(mf(
            "aim must be \"centre\", { at = [x, y] } or { outside = target }",
        ));
    };
    closed(t, &["at", "outside"], "vaction aim")?;
    if let Some(a) = t.get("at") {
        if t.get("outside").is_some() {
            return Err(mf("aim has both at and outside"));
        }
        let arr = a.as_array().ok_or_else(|| mf("aim.at must be [x, y]"))?;
        if arr.len() != 2 {
            return Err(mf("aim.at must be [x, y]"));
        }
        let x = arr
            .get(0)
            .and_then(toml_edit::Value::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n <= 1000)
            .ok_or_else(|| mf("aim.at x must be 0..=1000"))?;
        let y = arr
            .get(1)
            .and_then(toml_edit::Value::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n <= 1000)
            .ok_or_else(|| mf("aim.at y must be 0..=1000"))?;
        return Ok(AimRow::At { x, y });
    }
    let target = t
        .get("outside")
        .ok_or_else(|| mf("aim must be { at = [x, y] } or { outside = target }"))?;
    Ok(AimRow::Outside(parse_target(target, selectors)?))
}

fn parse_verify_kind(kind: &str) -> Option<VerifyKindRow> {
    Some(match kind {
        "state" => VerifyKindRow::State,
        "children" => VerifyKindRow::Children,
        "focus-or-window" => VerifyKindRow::FocusOrWindow,
        "any" => VerifyKindRow::Any,
        _ => return None,
    })
}

fn parse_verify(value: &Item) -> Result<VerifySpecRow, PackageError> {
    if let Some(kind) = value.as_str() {
        let kind = parse_verify_kind(kind)
            .ok_or_else(|| mf("verify must be state, children, focus-or-window or any"))?;
        return Ok(VerifySpecRow {
            kind,
            within_ms: 300,
        });
    }
    let t: &dyn TableLike = value
        .as_inline_table()
        .ok_or_else(|| mf("verify must be a kind name or a table"))?;
    closed(t, &["kind", "within_ms", "within-ms"], "vaction verify")?;
    let kind = t
        .get("kind")
        .and_then(Item::as_str)
        .and_then(parse_verify_kind)
        .ok_or_else(|| mf("verify.kind must be state, children, focus-or-window or any"))?;
    let raw = match (t.get("within_ms"), t.get("within-ms")) {
        (Some(_), Some(_)) => return Err(mf("verify has both within_ms and within-ms")),
        (Some(v), None) | (None, Some(v)) => Some(v),
        (None, None) => None,
    };
    let within_ms = match raw {
        None => 300,
        Some(v) => v
            .as_integer()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| (50..=1500).contains(n))
            .ok_or_else(|| mf("verify.within_ms must be 50..=1500"))?,
    };
    Ok(VerifySpecRow { kind, within_ms })
}

fn parse_step(
    key: &str,
    value: &Item,
    selectors: &[SelectorRow],
) -> Result<VStepRow, PackageError> {
    if !matches!(
        key,
        "invoke"
            | "focus"
            | "scroll-into-view"
            | "pointer"
            | "hover"
            | "keys"
            | "await-node"
            | "cursor"
            | "activate"
    ) {
        return Err(mf(format!("unknown step `{key}`")));
    }
    match key {
        "focus" => Ok(VStepRow::Focus(parse_target(value, selectors)?)),
        "scroll-into-view" => Ok(VStepRow::ScrollIntoView(parse_target(value, selectors)?)),
        "cursor" => Ok(VStepRow::Cursor(parse_target(value, selectors)?)),
        "invoke" => {
            let t: &dyn TableLike = value
                .as_inline_table()
                .ok_or_else(|| mf("invoke must be { target = ..., class = ... }"))?;
            closed(t, &["target", "class"], "vaction invoke step")?;
            let target = parse_target(
                t.get("target").ok_or_else(|| mf("invoke needs target"))?,
                selectors,
            )?;
            let class = match t.get("class").and_then(Item::as_str) {
                Some("click") => 0,
                Some("press") => 1,
                Some("activate") => 2,
                Some("open") => 3,
                Some("show-context-menu") => 4,
                Some("expand") => 5,
                Some("toggle") => 6,
                Some("select") => 7,
                Some("focus") => 8,
                Some(other) => return Err(mf(format!("unknown action class `{other}`"))),
                None => t
                    .get("class")
                    .and_then(Item::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| mf("invoke class must be a name or code"))?,
            };
            Ok(VStepRow::Invoke(target, class))
        }
        "pointer" => {
            let t: &dyn TableLike = value
                .as_inline_table()
                .ok_or_else(|| mf("pointer must be a table"))?;
            closed(
                t,
                &["target", "button", "clicks", "aim"],
                "vaction pointer step",
            )?;
            let target = parse_target(
                t.get("target").ok_or_else(|| mf("pointer needs target"))?,
                selectors,
            )?;
            let button = match t.get("button").and_then(Item::as_str) {
                Some("left") => ButtonRow::Left,
                Some("middle") => ButtonRow::Middle,
                Some("right") => ButtonRow::Right,
                _ => return Err(mf("pointer.button must be left, middle or right")),
            };
            let clicks = t
                .get("clicks")
                .and_then(Item::as_integer)
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| *n == 1 || *n == 2)
                .ok_or_else(|| mf("pointer.clicks must be 1 or 2"))?;
            let aim = match t.get("aim") {
                None => AimRow::Centre,
                Some(a) => parse_aim(a, selectors)?,
            };
            Ok(VStepRow::Pointer(PointerRow {
                target,
                button,
                clicks,
                aim,
            }))
        }
        "hover" => {
            let t: &dyn TableLike = value
                .as_inline_table()
                .ok_or_else(|| mf("hover must be a table"))?;
            closed(t, &["target", "aim"], "vaction hover step")?;
            let target = parse_target(
                t.get("target").ok_or_else(|| mf("hover needs target"))?,
                selectors,
            )?;
            let aim = match t.get("aim") {
                None => AimRow::Centre,
                Some(a) => parse_aim(a, selectors)?,
            };
            Ok(VStepRow::Hover(HoverRow { target, aim }))
        }
        "await-node" => {
            let t: &dyn TableLike = value
                .as_inline_table()
                .ok_or_else(|| mf("await-node must be a table"))?;
            closed(
                t,
                &["selector", "within_ms", "within-ms"],
                "vaction await-step",
            )?;
            let id = t
                .get("selector")
                .and_then(Item::as_integer)
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| mf("await-node.selector must be a selector id"))?;
            if !selectors.iter().any(|s| s.id == id) {
                return Err(mf(format!("await-node names no [[selector]] id {id}")));
            }
            let raw = match (t.get("within_ms"), t.get("within-ms")) {
                (Some(_), Some(_)) => {
                    return Err(mf("await-node has both within_ms and within-ms"));
                }
                (Some(v), None) | (None, Some(v)) => v,
                (None, None) => return Err(mf("await-node needs within_ms")),
            };
            let within_ms = raw
                .as_integer()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (50..=1500).contains(n))
                .ok_or_else(|| mf("await-node.within_ms must be 50..=1500"))?;
            Ok(VStepRow::Await(AwaitRow {
                selector: id,
                within_ms,
            }))
        }
        "activate" => {
            let t: &dyn TableLike = value
                .as_inline_table()
                .ok_or_else(|| mf("activate must be a table"))?;
            closed(t, &["target", "intent", "verify"], "vaction activate step")?;
            let target = parse_target(
                t.get("target").ok_or_else(|| mf("activate needs target"))?,
                selectors,
            )?;
            let intent = match t.get("intent").and_then(Item::as_str) {
                Some("primary") => ActivateIntentRow::Primary,
                Some("double-click") => ActivateIntentRow::DoubleClick,
                Some("context-menu") => ActivateIntentRow::ContextMenu,
                Some("toggle") => ActivateIntentRow::Toggle,
                Some("select") => ActivateIntentRow::Select,
                Some("expand") => ActivateIntentRow::Expand,
                _ => {
                    return Err(mf(
                        "activate.intent must be primary, double-click, context-menu, toggle, select or expand",
                    ));
                }
            };
            let verify = match t.get("verify") {
                None | Some(Item::None) => None,
                Some(v) => Some(parse_verify(v)?),
            };
            Ok(VStepRow::Activate(ActivationRow {
                target,
                intent,
                verify,
            }))
        }
        "keys" => {
            let arr = value
                .as_array()
                .ok_or_else(|| mf("keys must be an array"))?;
            if arr.is_empty() || arr.len() > MAX_VACTION_STEPS {
                return Err(mf("keys step holds 1..=64 chords"));
            }
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                let c: &dyn TableLike = v
                    .as_inline_table()
                    .ok_or_else(|| mf("a key chord is a table"))?;
                closed(c, &["keysym", "mods"], "vaction key-chord")?;
                let keysym = c
                    .get("keysym")
                    .and_then(Item::as_integer)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| mf("key-chord.keysym must be a u32"))?;
                let mods = c
                    .get("mods")
                    .and_then(Item::as_integer)
                    .and_then(|n| u8::try_from(n).ok())
                    .filter(|m| m & !0b111 == 0)
                    .ok_or_else(|| mf("key-chord.mods must be bits 0..=2"))?;
                let printable =
                    (0x20..=0x7e).contains(&keysym) || (0xa0..=0x2fff).contains(&keysym);
                if printable && mods & 0b110 == 0 {
                    return Err(mf(
                        "a printable key chord needs control or alt (VS-7, no text entry)",
                    ));
                }
                out.push(ChordRow { keysym, mods });
            }
            Ok(VStepRow::Keys(out))
        }
        _ => Err(mf(format!("unknown step `{key}`"))),
    }
}

/// The grant a step needs (ADR-0028 §2.4, ADR-0032 §4.5): every step kind has its own.
#[must_use]
pub const fn step_grant(kind: StepKind) -> Option<Perms> {
    match kind {
        StepKind::Invoke | StepKind::Focus => Some(Perms::ACT),
        StepKind::Activate => Some(Perms::WEB_EVENTS),
        StepKind::ScrollIntoView | StepKind::Cursor => Some(Perms::NAVIGATE),
        StepKind::Pointer => Some(Perms::POINTER),
        StepKind::Hover => Some(Perms::HOVER),
        StepKind::Keys => Some(Perms::KEYS),
        StepKind::AwaitNode => None,
    }
}

/// Parse a declared `[permissions.keys]` chord into `(keysym, mods bits)` (KS-1/KS-4: single
/// press, no `gorca` or Super, bits 0..=2 only).
#[must_use]
pub fn key_chord_codes(text: &str) -> Option<(u32, u8)> {
    let spec = gorca_config::ChordSpec::parse(text).ok()?;
    if spec.presses != 1 || spec.gorca || spec.mods.super_ {
        return None;
    }
    let keysym = gorca_input_api::static_keysym(&spec.key)?;
    let mut mods = 0u8;
    if spec.mods.shift {
        mods |= 1;
    }
    if spec.mods.ctrl {
        mods |= 2;
    }
    if spec.mods.alt {
        mods |= 4;
    }
    Some((keysym, mods))
}

/// The parsed declared key chords of a manifest (KS-1 membership check).
#[must_use]
pub fn declared_key_chords(chords: &[String]) -> Vec<(u32, u8)> {
    chords.iter().filter_map(|c| key_chord_codes(c)).collect()
}

/// True when `keysym`/`mods` is one of the declared chords (KS-1).
#[must_use]
pub fn chord_is_declared(chords: &[String], keysym: u32, mods: u8) -> bool {
    chords
        .iter()
        .any(|c| key_chord_codes(c) == Some((keysym, mods)))
}

/// One validator for a virtual action plan: every step's grant, the KS-1 chord membership and
/// VS-7 (no printable typing). `third_party` adds the T3 await-node ordering (ADR-0032 §4.5).
pub fn validate_vaction_plan(
    steps: &[VStepRow],
    grants: Perms,
    key_chords: &[String],
    third_party: bool,
) -> Result<(), PackageError> {
    let mut after_action = false;
    for step in steps {
        if let Some(g) = step_grant(step.kind())
            && !grants.contains(g)
        {
            return Err(mf(format!(
                "step `{}` needs its own grant",
                step.kind().name()
            )));
        }
        if matches!(step, VStepRow::Await(_)) && third_party && !after_action {
            return Err(mf(
                "a third-party await-node must follow invoke, focus or hover",
            ));
        }
        if matches!(
            step,
            VStepRow::Invoke(..) | VStepRow::Focus(_) | VStepRow::Hover(_) | VStepRow::Activate(_)
        ) {
            after_action = true;
        }
        if let VStepRow::Keys(chords) = step {
            for c in chords {
                if !chord_is_declared(key_chords, c.keysym, c.mods) {
                    return Err(mf(format!(
                        "keys step chord keysym 0x{:x} mods {:#b} is not in [permissions.keys] chords",
                        c.keysym, c.mods
                    )));
                }
            }
        }
    }
    Ok(())
}

fn parse_vaction_rows(
    doc: &DocumentMut,
    watches: &[Watch],
    selectors: &[SelectorRow],
    perms: &ParsedPermissions,
    manifest_version: i64,
) -> Result<Vec<VActionRow>, PackageError> {
    let Some(tables) = array_of_tables(doc, "vaction", MAX_VACTION_ROWS)? else {
        return Ok(Vec::new());
    };
    let mut out: Vec<VActionRow> = Vec::new();
    for t in tables {
        closed(
            t,
            &["on", "id", "label", "kind", "primary", "show", "steps"],
            "[[vaction]]",
        )?;
        let on_item = t.get("on").ok_or_else(|| mf("[[vaction]] needs `on`"))?;
        let on_table = on_item
            .as_table_like()
            .ok_or_else(|| mf("vaction.on must be { watch = N } or { selector = N }"))?;
        closed(on_table, &["watch", "selector"], "vaction.on")?;
        let on = match (on_table.get("watch"), on_table.get("selector")) {
            (Some(w), None) => {
                let id = w
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vaction.on.watch must be 1..65535"))?;
                if !watches.iter().any(|x| x.id == id) {
                    return Err(mf("vaction.on.watch names no [[watch]] id"));
                }
                VActionOn::Watch(id)
            }
            (None, Some(s)) => {
                let id = s
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vaction.on.selector must be 1..65535"))?;
                if !selectors.iter().any(|x| x.id == id) {
                    return Err(mf("vaction.on.selector names no [[selector]] id"));
                }
                VActionOn::Selector(id)
            }
            _ => return Err(mf("vaction.on needs exactly one of watch or selector")),
        };
        let id = t
            .get("id")
            .and_then(Item::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| mf("vaction.id must be 1..65535"))?;
        if out.iter().any(|v| v.on == on && v.id == id) {
            return Err(mf(format!(
                "duplicate vaction.id {id} for one host selector"
            )));
        }
        let label = t
            .get("label")
            .and_then(Item::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or_else(|| mf("vaction.label must be a catalog key"))?
            .to_owned();
        let kind_name = t
            .get("kind")
            .and_then(Item::as_str)
            .ok_or_else(|| mf("vaction.kind must be a name"))?;
        let kind = vact_kind_code(kind_name)
            .ok_or_else(|| mf(format!("unknown vaction.kind `{kind_name}`")))?;
        if !perms.offer_kinds.contains(&kind) {
            return Err(mf(
                "vaction.kind is not listed in [permissions.offer-actions] kinds",
            ));
        }
        let primary = match t.get("primary") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| mf("vaction.primary must be a bool"))?,
        };
        if primary && kind >= 64 {
            return Err(mf("a destructive vaction cannot be primary"));
        }
        let show = match t.get("show") {
            None | Some(Item::None) => ShowRow::Attached,
            Some(v) => match v.as_str() {
                Some("attached") => ShowRow::Attached,
                Some("button") => ShowRow::Button,
                Some("checkbox") if manifest_version >= 4 => ShowRow::Checkbox,
                Some("checkbox") => {
                    return Err(mf("vaction.show = checkbox needs manifest-version = 4"));
                }
                _ => return Err(mf("vaction.show must be attached, button or checkbox")),
            },
        };
        let steps_arr = t
            .get("steps")
            .and_then(Item::as_array)
            .ok_or_else(|| mf("vaction.steps must be an array"))?;
        if steps_arr.is_empty() || steps_arr.len() > MAX_VACTION_STEPS {
            return Err(mf("vaction.steps must hold 1..=64 steps"));
        }
        let allowed = [
            "invoke",
            "focus",
            "scroll-into-view",
            "pointer",
            "hover",
            "keys",
            "await-node",
            "cursor",
            "activate",
        ];
        let mut steps = Vec::with_capacity(steps_arr.len());
        for s in steps_arr {
            let table: &dyn TableLike = s
                .as_inline_table()
                .ok_or_else(|| mf("each vaction step is a table with one key"))?;
            closed(table, &allowed, "vaction step")?;
            let mut found = None;
            for (k, v) in table.iter() {
                if found.is_some() {
                    return Err(mf("a vaction step has exactly one key"));
                }
                found = Some((k, v));
            }
            let (key, value) = found.ok_or_else(|| mf("an empty vaction step"))?;
            let step = parse_step(key, value, selectors)?;
            if matches!(step, VStepRow::Activate(_)) && manifest_version < 4 {
                return Err(mf("the activate step needs manifest-version = 4"));
            }
            if !perms.offer_effects.contains(&step.kind()) {
                return Err(mf(format!(
                    "step `{}` is not listed in [permissions.offer-actions] effects",
                    step.kind().name()
                )));
            }
            if matches!(step.kind(), StepKind::Keys) && perms.key_chords.is_empty() {
                return Err(mf("a keys step needs [permissions.keys] chords"));
            }
            steps.push(step);
        }
        validate_vaction_plan(&steps, perms.declared, &perms.key_chords, false)?;
        out.push(VActionRow {
            on,
            id,
            label,
            kind,
            primary,
            show,
            steps,
        });
    }
    Ok(out)
}

/// `[[vgroup]]` (manifest v3, ADR-0029 §2.6): the native data form of a virtual container.
fn parse_vgroup_rows(
    doc: &DocumentMut,
    watches: &[Watch],
    selectors: &[SelectorRow],
    perms: &ParsedPermissions,
) -> Result<Vec<VGroupRow>, PackageError> {
    let Some(tables) = array_of_tables(doc, "vgroup", MAX_VGROUP_ROWS)? else {
        return Ok(Vec::new());
    };
    let has_selector = |id: u16| selectors.iter().any(|s| s.id == id);
    let member = |item: &Item, ctx: &str| -> Result<MemberRow, PackageError> {
        if let Some(s) = item.as_str() {
            return match s {
                "first-child" => Ok(MemberRow::FirstChild),
                _ => Err(mf(format!(
                    "{ctx}: a member is \"first-child\", {{ first-match = N }} or {{ last-match = N }}"
                ))),
            };
        }
        let Some(t) = item.as_table_like() else {
            return Err(mf(format!(
                "{ctx}: a member is \"first-child\", {{ first-match = N }} or {{ last-match = N }}"
            )));
        };
        closed(t, &["first-match", "last-match"], ctx)?;
        match (t.get("first-match"), t.get("last-match")) {
            (Some(v), None) | (None, Some(v)) => {
                let id = v
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf(format!("{ctx}: selector id must be 1..65535")))?;
                if !has_selector(id) {
                    return Err(mf(format!("{ctx}: names no [[selector]] id {id}")));
                }
                if t.get("first-match").is_some() {
                    Ok(MemberRow::FirstMatch(id))
                } else {
                    Ok(MemberRow::LastMatch(id))
                }
            }
            _ => Err(mf(format!(
                "{ctx}: a member needs exactly one of first-match or last-match"
            ))),
        }
    };
    let mut out: Vec<VGroupRow> = Vec::new();
    for t in tables {
        closed(t, &["parent", "id", "role", "name", "span"], "[[vgroup]]")?;
        let parent_item = t
            .get("parent")
            .ok_or_else(|| mf("[[vgroup]] needs `parent`"))?;
        let parent_table = parent_item
            .as_table_like()
            .ok_or_else(|| mf("vgroup.parent must be { watch = N } or { selector = N }"))?;
        closed(parent_table, &["watch", "selector"], "vgroup.parent")?;
        let parent = match (parent_table.get("watch"), parent_table.get("selector")) {
            (Some(w), None) => {
                let id = w
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vgroup.parent.watch must be 1..65535"))?;
                if !watches.iter().any(|x| x.id == id) {
                    return Err(mf("vgroup.parent.watch names no [[watch]] id"));
                }
                VGroupOn::Watch(id)
            }
            (None, Some(s)) => {
                let id = s
                    .as_integer()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vgroup.parent.selector must be 1..65535"))?;
                if !has_selector(id) {
                    return Err(mf("vgroup.parent.selector names no [[selector]] id"));
                }
                VGroupOn::Selector(id)
            }
            _ => return Err(mf("vgroup.parent needs exactly one of watch or selector")),
        };
        let id = t
            .get("id")
            .and_then(Item::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| mf("vgroup.id must be 1..65535"))?;
        if out.iter().any(|v| v.parent == parent && v.id == id) {
            return Err(mf(format!(
                "duplicate vgroup.id {id} for one declared parent"
            )));
        }
        let role_name = t
            .get("role")
            .and_then(Item::as_str)
            .ok_or_else(|| mf("vgroup.role must be a name"))?;
        let role = synth_role_code(role_name)
            .ok_or_else(|| mf(format!("unknown vgroup.role `{role_name}` (SN-7)")))?;
        if !perms.structure_roles.contains(&role) {
            return Err(mf(
                "vgroup.role is not listed in [permissions.structure] roles",
            ));
        }
        let name = match t.get("name") {
            Some(v) => v
                .as_str()
                .filter(|s| s.len() <= 64)
                .ok_or_else(|| mf("vgroup.name must be a catalog key of at most 64 bytes"))?
                .to_owned(),
            None => String::new(),
        };
        // Only a region requires a name (SN-7); 1 is its registry code.
        if role == 1 && name.trim().is_empty() {
            return Err(mf("vgroup.name is required for a region"));
        }
        let span_item = t.get("span").ok_or_else(|| mf("[[vgroup]] needs `span`"))?;
        let span_table = span_item
            .as_table_like()
            .ok_or_else(|| mf("vgroup.span must be a table"))?;
        closed(span_table, &["range", "until", "set"], "vgroup.span")?;
        let keys = [
            span_table.get("range").map(|_| "range"),
            span_table.get("until").map(|_| "until"),
            span_table.get("set").map(|_| "set"),
        ];
        let Some(kind) = keys.iter().flatten().next().copied() else {
            return Err(mf("vgroup.span needs range, until or set"));
        };
        if keys.iter().flatten().count() != 1 {
            return Err(mf("vgroup.span has exactly one of range, until or set"));
        }
        let span = match kind {
            "set" => {
                let id = span_table
                    .get("set")
                    .and_then(Item::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vgroup.span.set must be a selector id"))?;
                if !has_selector(id) {
                    return Err(mf(format!("vgroup.span.set names no [[selector]] id {id}")));
                }
                SpanRow::Set(id)
            }
            "range" => {
                let r = span_table
                    .get("range")
                    .and_then(Item::as_table_like)
                    .ok_or_else(|| mf("vgroup.span.range must be { first = ..., last = ... }"))?;
                closed(r, &["first", "last"], "vgroup.span.range")?;
                let first = r
                    .get("first")
                    .ok_or_else(|| mf("vgroup.span.range needs first"))?;
                let last = r
                    .get("last")
                    .ok_or_else(|| mf("vgroup.span.range needs last"))?;
                SpanRow::Range(
                    member(first, "vgroup.span.range.first")?,
                    member(last, "vgroup.span.range.last")?,
                )
            }
            "until" => {
                let u = span_table
                    .get("until")
                    .and_then(Item::as_table_like)
                    .ok_or_else(|| mf("vgroup.span.until must be { first = ..., stop = N }"))?;
                closed(u, &["first", "stop"], "vgroup.span.until")?;
                let first = u
                    .get("first")
                    .ok_or_else(|| mf("vgroup.span.until needs first"))?;
                let stop = u
                    .get("stop")
                    .and_then(Item::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(|| mf("vgroup.span.until.stop must be a selector id"))?;
                if !has_selector(stop) {
                    return Err(mf(format!(
                        "vgroup.span.until.stop names no [[selector]] id {stop}"
                    )));
                }
                SpanRow::Until(member(first, "vgroup.span.until.first")?, stop)
            }
            _ => unreachable!(),
        };
        out.push(VGroupRow {
            parent,
            id,
            role,
            name,
            span,
        });
    }
    Ok(out)
}

type Matchers = (Vec<String>, Vec<UrlPattern>);

fn parse_match(doc: &DocumentMut) -> Result<Matchers, PackageError> {
    if let Some(t) = doc.get("match") {
        let t = t
            .as_table_like()
            .ok_or_else(|| mf("[match] is not a table"))?;
        closed(t, &["apps", "urls"], "[match]")?;
    }
    let apps = string_list(doc, "apps")?;
    let urls = string_list(doc, "urls")?
        .iter()
        .map(|u| UrlPattern::parse(u).map_err(|e| mf(e.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((apps, urls))
}

fn string_list(doc: &DocumentMut, key: &str) -> Result<Vec<String>, PackageError> {
    let Some(arr) = doc.get("match").and_then(|t| t.get(key)) else {
        return Ok(Vec::new());
    };
    let arr = arr
        .as_array()
        .ok_or_else(|| mf(format!("match.{key} is not an array")))?;
    if arr.len() > MAX_MATCH_ENTRIES {
        return Err(mf(format!("match.{key} has too many entries")));
    }
    arr.iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.len() <= MAX_MATCH_LEN)
                .map(str::to_owned)
                .ok_or_else(|| mf(format!("bad entry in match.{key}")))
        })
        .collect()
}

fn parse_watches(doc: &DocumentMut) -> Result<Vec<Watch>, PackageError> {
    let Some(w) = doc.get("watch") else {
        return Ok(Vec::new());
    };
    let tables = w
        .as_array_of_tables()
        .ok_or_else(|| mf("watch must be an array of tables"))?;
    if tables.len() > MAX_MATCH_ENTRIES {
        return Err(mf("too many [[watch]] tables"));
    }
    let mut out: Vec<Watch> = Vec::new();
    for t in tables {
        closed(
            t,
            &["id", "tag", "class", "aria-role", "role", "accessible-id"],
            "[[watch]]",
        )?;
        let id = t
            .get("id")
            .and_then(Item::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| mf("watch.id must be 1..65535"))?;
        if out.iter().any(|w| w.id == id) {
            return Err(mf(format!("duplicate watch.id {id}")));
        }
        let opt = |k: &str| -> Result<Option<String>, PackageError> {
            match t.get(k) {
                None => Ok(None),
                Some(v) => v
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= MAX_MATCH_LEN)
                    .map(|s| Some(s.to_owned()))
                    .ok_or_else(|| mf(format!("bad watch.{k}"))),
            }
        };
        let role = opt("role")?;
        if let Some(r) = &role
            && gorca_model::sem::SemRole::from_name(r).is_none()
        {
            return Err(mf("watch.role is not a registry role name"));
        }
        let w = Watch {
            id,
            tag: opt("tag")?,
            class: opt("class")?,
            aria_role: opt("aria-role")?,
            role,
            accessible_id: opt("accessible-id")?,
        };
        if w.tag.is_none()
            && w.class.is_none()
            && w.aria_role.is_none()
            && w.role.is_none()
            && w.accessible_id.is_none()
        {
            return Err(mf(
                "a [[watch]] needs tag, class, aria-role, role or accessible-id",
            ));
        }
        out.push(w);
    }
    Ok(out)
}

fn rule(rule: &'static str, why: impl Into<String>) -> PackageError {
    PackageError::Rule {
        rule,
        why: why.into(),
    }
}

/// The strict host rules for a third-party package (MV-1, MV-2, MV-4, MV-5, MV-6). One
/// validator for the daemon and, later, the CLI.
pub fn check_third_party(m: &Manifest) -> Result<(), PackageError> {
    match m.world {
        World::Site => {
            if m.urls.is_empty() {
                return Err(rule("MV-1", "a site plugin needs a non-empty [match] urls"));
            }
            if m.urls.iter().any(|u| !u.is_exact_host()) {
                return Err(rule(
                    "MV-1",
                    "a third-party site plugin names exact hosts only (no `*.` wildcard)",
                ));
            }
        }
        World::AppModule => {
            if m.apps.is_empty() {
                return Err(rule(
                    "MV-2",
                    "an app-module plugin needs a non-empty [match] apps",
                ));
            }
        }
        World::Data => {
            return Err(rule("MV-2", "world = \"data\" is first-party only"));
        }
    }
    if m.declared.contains(Perms::POINTER) {
        return Err(rule(
            "MV-4",
            "`pointer` is never available to a third party",
        ));
    }
    for row in &m.vaction_rows {
        validate_vaction_plan(&row.steps, m.declared, &m.key_chords, true)?;
    }
    if m.memory_mib > DEFAULT_MEMORY_MIB {
        return Err(rule(
            "MV-5",
            "memory-mib above 16 is for first-party plugins only",
        ));
    }
    check_attribution(Field::Name, &m.name)?;
    check_attribution(Field::Author, &m.author)
}

/// MV-9: a third-party `apps` entry may name no identity of any system process class and no
/// interpreter (`system-identity`). Checked at check, trust and activation with the loaded
/// system scopes data.
pub fn check_mv9(m: &Manifest, scopes: &SystemScopes) -> Result<(), PackageError> {
    if m.selectors.iter().any(|s| scopes.selector_is_system(s)) {
        return Err(rule(
            "MV-9",
            "a third-party apps entry names a system scope or an interpreter",
        ));
    }
    Ok(())
}

/// MV-6 on one display string: the ASCII fold and phonetic checks of [`crate::text`] against the
/// brand and the reserved cue words (identity strings are ASCII only).
fn check_attribution(field: Field, text: &str) -> Result<(), PackageError> {
    match attribution_conflict(field, text) {
        None => Ok(()),
        Some(why) => Err(rule(
            "MV-6",
            format!(
                "the {} {why}",
                if field == Field::Name {
                    "name"
                } else {
                    "author"
                }
            ),
        )),
    }
}

/// MV-3: every declared grant has a reason, and the reason is a key of `en_msg` (the package's
/// own English catalog). A reason for a grant that is not declared is refused too.
pub fn check_reasons(m: &Manifest, en_msg: Option<&str>) -> Result<(), PackageError> {
    // The keys the real catalog parser keeps: it drops over-long lines and keys, templates that
    // do not parse and entries past its limit, so a reason that is not in this set never resolves.
    let (cat, _) = ExtCatalog::parse(en_msg.unwrap_or(""));
    let keys: Vec<&str> = cat.keys().collect();
    for g in &m.grants {
        let key = m
            .reasons
            .get(g)
            .ok_or_else(|| rule("MV-3", format!("grant `{g}` has no reason")))?;
        if !keys.contains(&key.as_str()) {
            return Err(rule(
                "MV-3",
                format!("the reason of `{g}` is not a key of i18n/en.msg"),
            ));
        }
    }
    if let Some(extra) = m.reasons.keys().find(|k| !m.grants.contains(k)) {
        return Err(rule(
            "MV-3",
            format!("reason for undeclared grant `{extra}`"),
        ));
    }
    Ok(())
}

/// The reason of each grant is shown to the user in the trust review, so in every catalog of the
/// package (not only English) it must be plain text: no terminal escape, bidi, zero-width or other
/// invisible character that could make the review read differently from what it is.
pub fn check_reason_text(m: &Manifest, catalogs: &[(String, String)]) -> Result<(), PackageError> {
    for (lang, text) in catalogs {
        let (cat, _) = ExtCatalog::parse(text);
        for (g, key) in &m.reasons {
            if let Some(t) = cat.text(key)
                && !crate::text::display_safe(&t)
            {
                return Err(rule(
                    "MV-3",
                    format!(
                        "the reason of `{g}` in i18n/{lang}.msg has a control, bidi or invisible character"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Classify a package into a trust tier. First-party status needs the installed location,
/// the reserved id and the exact pinned package digest; anything else claiming a reserved id is
/// refused.
pub fn classify(
    id: &str,
    digest: &PackageDigest,
    source: Source,
    user_trusted: bool,
    pins: &[Pin],
) -> Result<TrustTier, PackageError> {
    let pin = pins.iter().find(|p| p.id == id);
    let reserved = pin.is_some() || id.starts_with(RESERVED_PREFIX);
    match source {
        Source::Installed => match pin {
            Some(p) if p.digest == *digest => Ok(TrustTier::FirstParty),
            Some(_) => Err(PackageError::PinMismatch(id.to_string())),
            None => Err(PackageError::NotPinned(id.to_string())),
        },
        Source::User => {
            if reserved || id.starts_with(DEV_PREFIX) {
                Err(PackageError::ReservedId(id.to_string()))
            } else if user_trusted {
                Ok(TrustTier::TrustedThirdParty)
            } else {
                Ok(TrustTier::Untrusted)
            }
        }
        Source::DevDir => {
            if reserved {
                Err(PackageError::ReservedId(id.to_string()))
            } else if !id.starts_with(DEV_PREFIX) {
                Err(PackageError::DevIdPrefix(id.to_string()))
            } else {
                Ok(TrustTier::Dev)
            }
        }
    }
}

/// A loaded, classified package. The granted permissions are the effective set; default none.
#[derive(Debug)]
pub struct Package {
    /// Validated manifest.
    pub manifest: Manifest,
    /// The component bytes (the ones the digest covers).
    pub wasm: Vec<u8>,
    /// sha256 of `wasm` alone.
    pub wasm_sha256: [u8; 32],
    /// The package digest (PD-1).
    pub digest: PackageDigest,
    /// The verified message catalogs `(language code, text)`, from the bytes the digest covers.
    pub catalogs: Vec<(String, String)>,
    /// Trust tier.
    pub tier: TrustTier,
    /// Effective permissions.
    pub grants: Perms,
}

/// The owner policy of a source (PK-4).
#[must_use]
pub fn owner_policy(source: Source) -> OwnerPolicy {
    match source {
        Source::Installed => OwnerPolicy::Any,
        Source::User | Source::DevDir => OwnerPolicy::CurrentUser,
    }
}

/// The package digest of the directory `dir` under the closed layout (the function behind
/// `tools/build-plugins.sh`). Any owner is accepted.
pub fn digest_dir(dir: &Path) -> Result<PackageDigest, PackageError> {
    Ok(package_digest(&read_package(dir, OwnerPolicy::Any)?))
}

/// Load the package in `dir`: read every file once, digest those bytes, parse the manifest from
/// them, classify, validate. Nothing is read from disk after this returns.
pub fn load_dir(
    dir: &Path,
    source: Source,
    user_trusted: bool,
    consented: Perms,
    pins: &[Pin],
) -> Result<Package, PackageError> {
    load_dir_traced(dir, source, user_trusted, consented, pins).0
}

/// [`load_dir`] that also returns the package digest when the files were read, so a refusal can
/// be logged by id, digest prefix and [`PackageError::code`] only.
pub fn load_dir_traced(
    dir: &Path,
    source: Source,
    user_trusted: bool,
    consented: Perms,
    pins: &[Pin],
) -> (Result<Package, PackageError>, Option<PackageDigest>) {
    load_dir_traced_scoped(dir, source, user_trusted, consented, pins, None)
}

/// [`load_dir_traced`] with the loaded system scopes data for MV-9 (ADR-0031 §2.11.4).
pub fn load_dir_traced_scoped(
    dir: &Path,
    source: Source,
    user_trusted: bool,
    consented: Perms,
    pins: &[Pin],
    scopes: Option<&SystemScopes>,
) -> (Result<Package, PackageError>, Option<PackageDigest>) {
    let mut seen = None;
    let r = load_inner(
        dir,
        source,
        user_trusted,
        consented,
        pins,
        scopes,
        &mut seen,
    );
    (r, seen)
}

/// What validating the files of a package yields.
struct Validated {
    manifest: Manifest,
    catalogs: Vec<(String, String)>,
    tier: TrustTier,
    grants: Perms,
}

/// Validate the manifest and catalogs in `files` (the component is not looked at): parse,
/// PK-1, classify, MV-3, and the third-party rules for a third-party tier.
#[allow(clippy::too_many_arguments)]
fn validate(
    dir: &Path,
    files: &PackageFiles,
    digest: &PackageDigest,
    source: Source,
    user_trusted: bool,
    consented: Perms,
    pins: &[Pin],
    scopes: Option<&SystemScopes>,
) -> Result<Validated, PackageError> {
    let mtext = files
        .get(MANIFEST_PATH)
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or_else(|| mf("manifest is not UTF-8"))?;
    let manifest = parse_manifest(mtext)?;
    // PK-1: the directory name is the plugin id.
    if dir.file_name().and_then(|n| n.to_str()) != Some(manifest.id.as_str()) {
        return Err(LayoutError {
            code: RefuseCode::NameMismatch,
            entry: ".".into(),
        }
        .into());
    }
    let mut catalogs = Vec::new();
    for lang in crate::layout::CATALOG_LANGS {
        if let Some(b) = files.get(&format!("i18n/{lang}.msg")) {
            let text = String::from_utf8(b.clone()).map_err(|_| LayoutError {
                code: RefuseCode::NotUtf8,
                entry: format!("i18n/{lang}.msg"),
            })?;
            catalogs.push((lang.to_owned(), text));
        }
    }
    let tier = classify(&manifest.id, digest, source, user_trusted, pins)?;
    // K0 world = "data" (ADR-0031 PK layout / §2.11.4): no component, only a pinned T2 package,
    // and scopes.toml is allowed for no other package.
    let has_component = files.contains_key(COMPONENT_PATH);
    let has_scopes = files.contains_key(SCOPES_PATH);
    if matches!(manifest.world, World::Data) {
        if has_component {
            return Err(LayoutError {
                code: RefuseCode::ExtraEntry,
                entry: COMPONENT_PATH.into(),
            }
            .into());
        }
        if !has_scopes {
            return Err(LayoutError {
                code: RefuseCode::Missing,
                entry: SCOPES_PATH.into(),
            }
            .into());
        }
        if tier != TrustTier::FirstParty {
            return Err(rule(
                "MV-2",
                "world = \"data\" is reserved to a pinned first-party package",
            ));
        }
        let text = files
            .get(SCOPES_PATH)
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| mf("scopes.toml is not UTF-8"))?;
        crate::sysscope::parse_scopes(text).map_err(|_| mf("scopes.toml is not valid"))?;
    } else {
        if !has_component {
            return Err(LayoutError {
                code: RefuseCode::Missing,
                entry: COMPONENT_PATH.into(),
            }
            .into());
        }
        if has_scopes {
            return Err(LayoutError {
                code: RefuseCode::ExtraEntry,
                entry: SCOPES_PATH.into(),
            }
            .into());
        }
    }
    check_reasons(
        &manifest,
        catalogs
            .iter()
            .find(|(l, _)| l == "en")
            .map(|(_, t)| t.as_str()),
    )?;
    check_reason_text(&manifest, &catalogs)?;
    if tier.is_third_party() {
        check_third_party(&manifest)?;
        if matches!(manifest.world, World::AppModule) {
            // MV-9 fails closed when the system-scopes data is unavailable: an application
            // add-on is never accepted without the system identity check (ADR-0031 SY-3).
            let Some(scopes) = scopes else {
                return Err(rule(
                    "MV-9",
                    "the system-scopes package is unavailable; an application add-on cannot be checked",
                ));
            };
            check_mv9(&manifest, scopes)?;
        }
    }
    let grants = effective_grants(manifest.declared, tier, consented);
    Ok(Validated {
        manifest,
        catalogs,
        tier,
        grants,
    })
}

fn load_inner(
    dir: &Path,
    source: Source,
    user_trusted: bool,
    consented: Perms,
    pins: &[Pin],
    scopes: Option<&SystemScopes>,
    seen: &mut Option<PackageDigest>,
) -> Result<Package, PackageError> {
    let mut files: PackageFiles = read_package(dir, owner_policy(source))?;
    let digest = package_digest(&files);
    *seen = Some(digest);
    let v = validate(
        dir,
        &files,
        &digest,
        source,
        user_trusted,
        consented,
        pins,
        scopes,
    )?;
    let wasm = if matches!(v.manifest.world, World::Data) {
        Vec::new()
    } else {
        files
            .remove(COMPONENT_PATH)
            .ok_or_else(|| mf("missing plugin.wasm"))?
    };
    let wasm_sha256: [u8; 32] = Sha256::digest(&wasm).into();
    Ok(Package {
        manifest: v.manifest,
        wasm,
        wasm_sha256,
        digest,
        catalogs: v.catalogs,
        tier: v.tier,
        grants: v.grants,
    })
}

/// A package looked at without reading its component (ADR-0031 LS-2): enough to list it, to
/// show its review and to compare its manifest with a trust record.
#[derive(Debug, Clone)]
pub struct Inspection {
    /// The validated manifest (third-party rules applied).
    pub manifest: Manifest,
    /// SHA-256 of `manifest.toml` alone (the record's `manifest` field).
    pub manifest_sha256: [u8; 32],
    /// The verified message catalogs `(language code, text)`.
    pub catalogs: Vec<(String, String)>,
}

/// Inspect the third-party package in `dir`: closed layout, ownership and caps checked on every
/// file, manifest and catalogs read, **the component not read**. The digest of such a read is not
/// meaningful, so none is returned; activation reads everything again ([`load_dir`]).
pub fn inspect_dir(dir: &Path) -> Result<Inspection, PackageError> {
    inspect_dir_with(dir, None)
}

/// [`inspect_dir`] with the system scopes data for MV-9 (the CLI `check` / `trust` pass the
/// loaded first-party data).
pub fn inspect_dir_with(
    dir: &Path,
    scopes: Option<&SystemScopes>,
) -> Result<Inspection, PackageError> {
    let files = read_package_with(dir, owner_policy(Source::User), Content::SkipComponent)?;
    inspect_files_with(dir, &files, scopes)
}

/// [`inspect_dir`] over files that were already read (every printed review is made from the same
/// bytes that were digested). The component's bytes are not looked at.
pub fn inspect_files(dir: &Path, files: &PackageFiles) -> Result<Inspection, PackageError> {
    inspect_files_with(dir, files, None)
}

/// [`inspect_files`] with the system scopes data for MV-9.
pub fn inspect_files_with(
    dir: &Path,
    files: &PackageFiles,
    scopes: Option<&SystemScopes>,
) -> Result<Inspection, PackageError> {
    let v = validate(
        dir,
        files,
        &PackageDigest([0; 32]),
        Source::User,
        false,
        Perms::empty(),
        &[],
        scopes,
    )?;
    let manifest_sha256: [u8; 32] = Sha256::digest(
        files
            .get(MANIFEST_PATH)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    )
    .into();
    Ok(Inspection {
        manifest: v.manifest,
        manifest_sha256,
        catalogs: v.catalogs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A minimal valid manifest body for `example.hello` (a site plugin).
    fn man(extra_plugin: &str, rest: &str) -> String {
        format!(
            "manifest-version = 2\n[plugin]\nid = \"example.hello\"\nname = \"Hello\"\n\
             version = \"1.0.0\"\nauthor = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
             {extra_plugin}\n[match]\nurls = [\"https://hello.example.org/*\"]\n{rest}"
        )
    }

    fn base() -> String {
        man("", "")
    }

    #[test]
    fn class_defaults_to_unlabelled_and_rejects_unknown_names() {
        assert_eq!(
            parse_manifest(&base()).expect("m").priority,
            Priority::Unlabelled
        );
        let i = man("class = \"interactive\"", "");
        assert_eq!(
            parse_manifest(&i).expect("m").priority,
            Priority::Interactive
        );
        let r = man("class = \"refinement\"", "");
        assert_eq!(
            parse_manifest(&r).expect("m").priority,
            Priority::Refinement
        );
        assert!(parse_manifest(&man("class = \"urgent\"", "")).is_err());
        // The v1 key name `priority` is gone (closed schema).
        assert!(parse_manifest(&man("priority = \"refinement\"", "")).is_err());
    }

    #[test]
    fn telegram_manifest_parses_with_its_virtual_actions() {
        let text = include_str!("../../../plugins/telegram-web/manifest.toml");
        let m = parse_manifest(text).expect("telegram manifest");
        assert_eq!(m.manifest_version, 4);
        assert_eq!(m.action_selectors.len(), 3);
        assert_eq!(m.vaction_rows.len(), 4);
        assert_eq!(m.vgroup_rows.len(), 1);
        assert_eq!(m.structure_roles, vec![1]);
        assert_eq!(m.offer_kinds, vec![2, 3, 4, 1, 11]);
        assert!(
            m.offer_effects
                .contains(&crate::package::StepKind::Activate),
            "the manifest allows the selection checkbox activate step"
        );
        // The message menu is an explicit button after the message, never the message's Enter
        // primary: non-native message content (text, voice controls, quotes) must not right-click.
        let menu = m
            .vaction_rows
            .iter()
            .find(|r| r.on == VActionOn::Watch(3) && r.id == 1)
            .expect("message menu action");
        assert_eq!(menu.kind, 2);
        assert!(!menu.primary, "message menu must not be primary");
        assert_eq!(menu.show, ShowRow::Button);
        assert!(matches!(
            menu.steps.first(),
            Some(VStepRow::Pointer(PointerRow {
                target: VTargetRow::Host,
                button: ButtonRow::Right,
                clicks: 1,
                aim: AimRow::Centre,
            }))
        ));
        // The quoted reply invokes the real wrapper's click action from Enter.
        let quote = m
            .vaction_rows
            .iter()
            .find(|r| r.on == VActionOn::Watch(18) && r.id == 1)
            .expect("quote jump action");
        assert_eq!(quote.kind, 4);
        assert!(quote.primary);
        assert_eq!(quote.steps, vec![VStepRow::Invoke(VTargetRow::Host, 0)]);
        // The chat header info opens the profile side panel with a real pointer click.
        let profile = m
            .vaction_rows
            .iter()
            .find(|r| r.on == VActionOn::Watch(22) && r.id == 1)
            .expect("chat profile action");
        assert_eq!(profile.kind, 1);
        assert!(profile.primary);
        assert!(matches!(
            profile.steps.as_slice(),
            [VStepRow::Pointer(PointerRow {
                target: VTargetRow::Host,
                button: ButtonRow::Left,
                clicks: 1,
                aim: AimRow::Centre,
            })]
        ));
        // The new watches exist with their ids.
        for (id, class, accessible) in [
            (18, Some("EmbeddedMessage"), None),
            (19, Some("MessageSelectToolbar"), None),
            (20, Some("HeaderMenuContainer"), None),
            (21, Some("Menu"), None),
            (22, Some("chat-info-wrapper"), None),
            (23, None, Some("RightColumn")),
            (24, Some("Button"), None),
            (25, Some("MessageSelectToolbar-count"), None),
            (26, Some("message-select-control"), None),
        ] {
            let w = m
                .watches
                .iter()
                .find(|w| w.id == id)
                .unwrap_or_else(|| panic!("watch {id}"));
            assert_eq!(w.class.as_deref(), class, "watch {id} class");
            assert_eq!(w.accessible_id.as_deref(), accessible, "watch {id} id");
        }
        let en = include_str!("../../../plugins/telegram-web/i18n/en.msg");
        let ru = include_str!("../../../plugins/telegram-web/i18n/ru.msg");
        assert!(check_reasons(&m, Some(en)).is_ok());
        assert!(check_reasons(&m, Some(ru)).is_ok());
        for key in [
            "vgroup.chat_header",
            "vact-jump-reply",
            "vact-play-audio",
            "vact-open-profile",
            "reply-quote",
            "transcribe-voice",
            "selection-toolbar",
            "chat-info",
            "chat-profile",
            "menu-header",
        ] {
            assert!(en.contains(&format!("{key} =")), "en {key}");
            assert!(ru.contains(&format!("{key} =")), "ru {key}");
        }
        for row in &m.vaction_rows {
            assert!(
                en.contains(&format!("{} =", row.label)),
                "en label {}",
                row.label
            );
            assert!(
                ru.contains(&format!("{} =", row.label)),
                "ru label {}",
                row.label
            );
        }
    }

    /// A v3 manifest holding the `structure` grant, its roles and `rest`.
    fn man_structure(roles: &str, rest: &str) -> String {
        man(
            "",
            &format!(
                "[permissions]\ngrants = [\"structure\"]\n[permissions.reasons]\nstructure = \"r\"\n[permissions.structure]\nroles = [{roles}]\n{rest}"
            ),
        )
        .replace("manifest-version = 2", "manifest-version = 3")
    }

    const VGROUP_OK: &str = "[[watch]]\nid = 5\nclass = \"layout\"\n[[selector]]\nid = 20\nclass = \"pane\"\n        [[vgroup]]\nparent = { watch = 5 }\nid = 1\nrole = \"region\"\nname = \"vgroup.header\"\n        span = { until = { first = \"first-child\", stop = 20 } }\n";

    /// ADR-0029 section 2.6: `[permissions.structure] roles` and `[[vgroup]]` rows parse from a
    /// v3 manifest; every closed schema, grant, role and selector rule is refused.
    #[test]
    fn vgroup_tables_parse_in_manifest_v3_and_are_refused_when_bad() {
        let m = parse_manifest(&man_structure("\"region\"", VGROUP_OK)).expect("vgroup manifest");
        assert_eq!(m.structure_roles, vec![1]);
        assert_eq!(m.vgroup_rows.len(), 1);
        let row = &m.vgroup_rows[0];
        assert_eq!(row.parent, VGroupOn::Watch(5));
        assert_eq!(row.id, 1);
        assert_eq!(row.role, 1);
        assert_eq!(row.name, "vgroup.header");
        assert_eq!(row.span, SpanRow::Until(MemberRow::FirstChild, 20));
        // `range` and `set` spans decode to the same three shapes.
        for (span, want) in [
            (
                "span = { range = { first = \"first-child\", last = { last-match = 20 } } }",
                SpanRow::Range(MemberRow::FirstChild, MemberRow::LastMatch(20)),
            ),
            ("span = { set = 20 }", SpanRow::Set(20)),
        ] {
            let rest = VGROUP_OK.replace(
                "span = { until = { first = \"first-child\", stop = 20 } }",
                span,
            );
            let m = parse_manifest(&man_structure("\"region\"", &rest)).expect("span");
            assert_eq!(m.vgroup_rows[0].span, want);
        }
        // A non-region container may omit its name; a region may not.
        let unnamed = VGROUP_OK
            .replace("role = \"region\"", "role = \"group\"")
            .replace("name = \"vgroup.header\"\n", "");
        let m = parse_manifest(&man_structure("\"group\"", &unnamed)).expect("unnamed group");
        assert_eq!(m.vgroup_rows[0].name, "");
        let nameless_region = VGROUP_OK.replace("name = \"vgroup.header\"\n", "");
        assert!(parse_manifest(&man_structure("\"region\"", &nameless_region)).is_err());
        // Every role of SN-7 is accepted in the grant and a row; an interactive role is not.
        let all = man_structure(
            "\"group\", \"toolbar\", \"list\", \"banner\", \"navigation\", \"main\",              \"complementary\", \"contentinfo\", \"search\", \"form\"",
            "",
        );
        assert_eq!(
            parse_manifest(&all).expect("roles").structure_roles.len(),
            10
        );
        for role in ["button", "dialog", "application", "document"] {
            assert!(
                parse_manifest(&man_structure(&format!("\"{role}\""), "")).is_err(),
                "role {role} must be refused"
            );
            let bad = VGROUP_OK.replace("role = \"region\"", &format!("role = \"{role}\""));
            assert!(parse_manifest(&man_structure(&format!("\"{role}\""), &bad)).is_err());
        }
        // Bad rows: role not granted, no grant, v2, duplicate, unknown parent/selector, two spans,
        // empty name.
        let cases = [
            man_structure("\"group\"", VGROUP_OK),
            man("", "[permissions]\ngrants = [\"structure\"]\n[permissions.reasons]\nstructure = \"r\"\n[[watch]]\nid = 5\nclass = \"layout\"\n[[selector]]\nid = 20\nclass = \"pane\"\n[[vgroup]]\nparent = { watch = 5 }\nid = 1\nrole = \"region\"\nname = \"vgroup.header\"\nspan = { set = 20 }\n").replace("manifest-version = 2", "manifest-version = 3"),
            man_structure("\"region\"", VGROUP_OK).replace("manifest-version = 3", "manifest-version = 2"),
            man_structure("\"region\"", &format!("{VGROUP_OK}{VGROUP_OK}")),
            man_structure("\"region\"", &VGROUP_OK.replace("watch = 5", "watch = 9")),
            man_structure("\"region\"", &VGROUP_OK.replace("stop = 20", "stop = 21")),
            man_structure("\"region\"", &VGROUP_OK.replace("first-child", "first-match = 20").replace("stop = 20", "stop = 20 }\nspan2 = 1")),
            man_structure("\"region\"", &VGROUP_OK.replace("span = { until = { first = \"first-child\", stop = 20 } }", "span = { set = 20, range = { first = \"first-child\", last = \"first-child\" } }")),
            man_structure("\"region\"", &VGROUP_OK.replace("name = \"vgroup.header\"", "name = \"\"")),
            man_structure("\"region\"", &VGROUP_OK.replace("id = 1", "id = 0")),
            man_structure("\"region\"", &VGROUP_OK.replace("first-child", "\"middle\"")),
        ];
        for (i, text) in cases.iter().enumerate() {
            assert!(parse_manifest(text).is_err(), "bad vgroup case {i} parsed");
        }
        // A `[permissions.structure]` table without the grant is refused.
        let no_grant = man(
            "",
            "[permissions]\ngrants = [\"read-names\"]\n[permissions.reasons]\nread-names = \"r\"\n[permissions.structure]\nroles = [\"region\"]\n",
        )
        .replace("manifest-version = 2", "manifest-version = 3");
        assert!(parse_manifest(&no_grant).is_err());
    }

    #[test]
    fn manifest_v1_is_refused() {
        let v1 = "[plugin]\nid = \"example.hello\"\nversion = \"1\"\n";
        assert!(matches!(
            parse_manifest(v1),
            Err(PackageError::ManifestVersion(_))
        ));
        let v5 = base().replace("manifest-version = 2", "manifest-version = 5");
        assert!(matches!(
            parse_manifest(&v5),
            Err(PackageError::ManifestVersion(_))
        ));
        // Version 3 (ADR-0032 slices IP-1/IP-2) and version 4 (WIT 0.12) are read.
        let v3 = base().replace("manifest-version = 2", "manifest-version = 3");
        assert_eq!(parse_manifest(&v3).expect("v3").manifest_version, 3);
        let v4 = base().replace("manifest-version = 2", "manifest-version = 4");
        assert_eq!(parse_manifest(&v4).expect("v4").manifest_version, 4);
    }

    /// Manifest v4 accepts `show = "checkbox"` and the `activate` step (ADR-0028 r5, ADR-0040).
    #[test]
    fn v4_parses_checkbox_and_activate_steps() {
        let v4 = |extra: &str| {
            man(
                "[permissions]\ngrants = [\"offer-actions\", \"act\", \"pointer\", \"web-events\"]\n\
                 [permissions.reasons]\noffer-actions = \"r\"\nact = \"r\"\npointer = \"r\"\nweb-events = \"r\"\n\
                 [[watch]]\nid = 1\nclass = \"row\"\n\
                 [permissions.offer-actions]\nkinds = [\"toggle\", \"select\", \"open-menu\"]\n\
                 effects = [\"activate\"]\n",
                extra,
            )
            .replace("manifest-version = 2", "manifest-version = 4")
        };
        // The `activate` effect and step require the `web-events` grant (ADR-0040 §2.5).
        let effect_only = v4("");
        assert!(parse_manifest(&effect_only).is_ok());
        let no_grant = effect_only
            .replace(", \"web-events\"", "")
            .replace("web-events = \"r\"\n", "");
        assert!(parse_manifest(&no_grant).is_err());
        let v3_web_events = effect_only.replace("manifest-version = 4", "manifest-version = 3");
        assert!(parse_manifest(&v3_web_events).is_err());
        let text = v4(
            "[[vaction]]\non = { watch = 1 }\nid = 3\nlabel = \"act\"\nkind = \"toggle\"\n\
             show = \"checkbox\"\nprimary = true\n\
             steps = [{ activate = { target = \"host\", intent = \"toggle\", verify = { kind = \"state\", within_ms = 300 } } }]\n",
        );
        let m = parse_manifest(&text).expect("v4 manifest");
        let row = &m.vaction_rows[0];
        assert_eq!(row.show, ShowRow::Checkbox);
        assert_eq!(row.kind, 6);
        assert_eq!(
            row.steps,
            vec![VStepRow::Activate(ActivationRow {
                target: VTargetRow::Host,
                intent: ActivateIntentRow::Toggle,
                verify: Some(VerifySpecRow {
                    kind: VerifyKindRow::State,
                    within_ms: 300,
                }),
            })]
        );
        // The verify shorthand and default window are accepted; bad values are refused.
        let short = v4(
            "[[vaction]]\non = { watch = 1 }\nid = 4\nlabel = \"act\"\nkind = \"select\"\n\
             show = \"checkbox\"\nsteps = [{ activate = { target = \"host\", intent = \"select\", verify = \"state\" } }]\n",
        );
        let m = parse_manifest(&short).expect("short verify");
        assert!(matches!(
            &m.vaction_rows[0].steps[0],
            VStepRow::Activate(ActivationRow {
                verify: Some(VerifySpecRow {
                    kind: VerifyKindRow::State,
                    within_ms: 300
                }),
                ..
            })
        ));
        for bad in [
            "verify = { kind = \"state\", within_ms = 10 }",
            "verify = { kind = \"bogus\", within_ms = 100 }",
            "verify = { kind = \"state\", within_ms = 2000 }",
        ] {
            let text = v4(&format!(
                "[[vaction]]\non = {{ watch = 1 }}\nid = 5\nlabel = \"act\"\nkind = \"toggle\"\nsteps = [{{ activate = {{ target = \"host\", intent = \"toggle\", {bad} }} }}]\n"
            ));
            assert!(parse_manifest(&text).is_err(), "bad verify accepted: {bad}");
        }
        // `show = checkbox` and `activate` are v4-only (MV-7).
        let show_only = v4(
            "[[vaction]]\non = { watch = 1 }\nid = 7\nlabel = \"act\"\nkind = \"toggle\"\n\
             show = \"checkbox\"\nsteps = [{ focus = \"host\" }]\n",
        )
        .replace(
            "effects = [\"activate\"]",
            "effects = [\"activate\", \"focus\"]",
        );
        assert_eq!(
            parse_manifest(&show_only).expect("v4 show").vaction_rows[0].show,
            ShowRow::Checkbox
        );
        let v3_show = show_only.replace("manifest-version = 4", "manifest-version = 3");
        assert!(parse_manifest(&v3_show).is_err());
        let activate_only = v4(
            "[[vaction]]\non = { watch = 1 }\nid = 6\nlabel = \"act\"\nkind = \"toggle\"\n\
             steps = [{ activate = { target = \"host\", intent = \"toggle\" } }]\n",
        );
        let v3_activate = activate_only.replace("manifest-version = 4", "manifest-version = 3");
        assert!(parse_manifest(&v3_activate).is_err());
        let bad_show = activate_only.replace("steps =", "show = \"radio\"\nsteps =");
        assert!(parse_manifest(&bad_show).is_err());
    }

    /// A v3 manifest with the `input-policy` grant and `rest` appended.
    fn man3(rest: &str) -> String {
        man(
            "",
            &format!(
                "[[watch]]\nid = 4\nclass = \"list\"\n\
                 [permissions]\ngrants = [\"read-names\", \"input-policy\"]\n\
                 [permissions.reasons]\nread-names = \"r\"\ninput-policy = \"r\"\n{rest}"
            ),
        )
        .replace("manifest-version = 2", "manifest-version = 3")
    }

    const INPUT_OK: &str = "[[pass-keys]]\nid = 1\nchords = [\"up\", \"down\"]\n\
        [[pass-keys]]\nid = 2\nchords = [\"alt+shift+up\", \"ctrl+k\"]\n\
        [[input]]\non = { watch = 4 }\nitems = \"browse\"\npass-keys = 1\n\
        [[input]]\non = \"page\"\npass-keys = 2\n";

    #[test]
    fn input_and_pass_key_tables_parse_in_manifest_v3() {
        let m = parse_manifest(&man3(INPUT_OK)).expect("v3");
        assert!(m.declared.contains(Perms::INPUT_POLICY));
        assert_eq!(m.pass_keys.len(), 2);
        assert_eq!(m.pass_keys[0].chords.len(), 2);
        assert_eq!(m.pass_keys[1].chords[0].to_string(), "alt+shift+up");
        assert_eq!(
            m.inputs,
            vec![
                InputRow {
                    on: InputOn::Watch(4),
                    items: Some(ItemRule::Browse),
                    pass_keys: Some(1)
                },
                InputRow {
                    on: InputOn::Page,
                    items: None,
                    pass_keys: Some(2)
                },
            ]
        );
    }

    #[test]
    fn input_tables_are_refused_in_v2_and_without_the_grant() {
        // A v2 manifest has a closed schema: the new tables and the grant need version 3.
        let v2 = man3(INPUT_OK).replace("manifest-version = 3", "manifest-version = 2");
        assert!(parse_manifest(&v2).is_err());
        let v2_grant = man("", "[permissions]\ngrants = [\"input-policy\"]\n");
        assert!(parse_manifest(&v2_grant).is_err());
        // Rows without the grant.
        let no_grant = man(
            "",
            "[[watch]]\nid = 4\nclass = \"list\"\n[[pass-keys]]\nid = 1\nchords = [\"up\"]\n",
        )
        .replace("manifest-version = 2", "manifest-version = 3");
        assert!(parse_manifest(&no_grant).is_err());
    }

    #[test]
    fn bad_input_tables_are_refused() {
        let bad = [
            // unknown watch, unknown set, empty row, unknown key, bad `on`, bad items
            "[[pass-keys]]\nid = 1\nchords = [\"up\"]\n[[input]]\non = { watch = 9 }\nitems = \"core\"\n",
            "[[input]]\non = { watch = 4 }\npass-keys = 3\n",
            "[[input]]\non = { watch = 4 }\n",
            "[[input]]\non = { watch = 4 }\nitems = \"core\"\nfoo = 1\n",
            "[[input]]\non = \"everywhere\"\nitems = \"core\"\n",
            "[[input]]\non = { watch = 4 }\nitems = \"always\"\n",
            // pass sets: id range, duplicates, empty, too many chords, bad chord, multi-press
            "[[pass-keys]]\nid = 0\nchords = [\"up\"]\n",
            "[[pass-keys]]\nid = 9\nchords = [\"up\"]\n",
            "[[pass-keys]]\nid = 1\nchords = [\"up\"]\n[[pass-keys]]\nid = 1\nchords = [\"down\"]\n",
            "[[pass-keys]]\nid = 1\nchords = []\n",
            "[[pass-keys]]\nid = 1\nchords = [\"shift_l\"]\n",
            "[[pass-keys]]\nid = 1\nchords = [\"up*2\"]\n",
            "[[pass-keys]]\nid = 1\nchords = [\"\"]\n",
            "[[pass-keys]]\nid = 1\nchords = [1]\n",
            "[[pass-keys]]\nid = 1\nchords = [\"up\"]\nextra = 1\n",
        ];
        for b in bad {
            assert!(parse_manifest(&man3(b)).is_err(), "accepted: {b}");
        }
        // 17 distinct chords.
        let many: Vec<String> = (1..=17).map(|n| format!("\"f{n}\"")).collect();
        let t = format!("[[pass-keys]]\nid = 1\nchords = [{}]\n", many.join(","));
        assert!(parse_manifest(&man3(&t)).is_err());
        // 9 sets, 65 rows.
        let sets: String = (1..=9)
            .map(|n| {
                [
                    "[[pass-keys]]\nid = ",
                    &n.to_string(),
                    "\nchords = [\"up\"]\n",
                ]
                .concat()
            })
            .collect();
        assert!(parse_manifest(&man3(&sets)).is_err());
        let rows = format!(
            "[[pass-keys]]\nid = 1\nchords = [\"up\"]\n{}",
            "[[input]]\non = \"page\"\npass-keys = 1\n".repeat(65)
        );
        assert!(parse_manifest(&man3(&rows)).is_err());
        let ok_rows = format!(
            "[[pass-keys]]\nid = 1\nchords = [\"up\"]\n{}",
            "[[input]]\non = \"page\"\npass-keys = 1\n".repeat(64)
        );
        assert!(parse_manifest(&man3(&ok_rows)).is_ok());
    }

    /// G-2e: the manifest chord parser takes whatever bytes a hostile package puts in a chord and
    /// never panics, hangs or accepts a chord the keymap syntax refuses. `GORCA_FUZZ_SECS` sets
    /// the run time (default 3 s; the gate runs it for 600 s).
    #[test]
    #[allow(clippy::items_after_statements, clippy::cast_possible_truncation)]
    fn g_2e_fuzz_the_manifest_chord_parser() {
        let secs: u64 = std::env::var("GORCA_FUZZ_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        const PIECES: &[&str] = &[
            "ctrl",
            "alt",
            "shift",
            "super",
            "gorca",
            "insert",
            "tab",
            "up",
            "down",
            "f1",
            "f24",
            "f25",
            "kp_enter",
            "a",
            "ä",
            "ё",
            "+",
            "++",
            "*",
            "*2",
            "*0",
            "*99",
            " ",
            "\t",
            "\"",
            "\\",
            "\n",
            "\u{0}",
            "\u{202e}",
            "shift_l",
            "iso_level3_shift",
            "caps_lock",
            "",
        ];
        let start = std::time::Instant::now();
        let (mut ok, mut bad) = (0u64, 0u64);
        while start.elapsed().as_secs() < secs {
            let n = 1 + (next() % 8) as usize;
            let mut chord = String::new();
            for _ in 0..n {
                chord.push_str(PIECES[(next() % PIECES.len() as u64) as usize]);
                if next() % 3 == 0 {
                    chord.push('+');
                }
            }
            // Raw junk too: bytes that are valid UTF-8 but nonsense.
            if next() % 7 == 0 {
                chord = (0..(next() % 40))
                    .filter_map(|_| char::from_u32((next() % 0x2fff) as u32))
                    .collect();
            }
            // Through a TOML string (escaped by hand: a quote or backslash must not break out).
            let esc = chord.replace('\\', "\\\\").replace('"', "\\\"");
            let esc: String = esc
                .chars()
                .map(|c| {
                    if c.is_control() {
                        format!("\\u{:04x}", c as u32)
                    } else {
                        c.to_string()
                    }
                })
                .collect();
            let t = format!("[[pass-keys]]\nid = 1\nchords = [\"{esc}\"]\n");
            match parse_manifest(&man3(&t)) {
                Ok(m) => {
                    ok += 1;
                    // Whatever got through is a normalised single-press chord the keymap
                    // parser reads back to the same value.
                    for c in &m.pass_keys[0].chords {
                        let again =
                            gorca_config::ChordSpec::parse(&c.to_string()).expect("round trip");
                        assert_eq!(&again, c);
                        assert_eq!(c.presses, 1);
                    }
                }
                Err(_) => bad += 1,
            }
        }
        eprintln!("G-2e: {ok} chords accepted, {bad} refused in {secs} s, no panic");
        assert!(ok > 0 && bad > 0);
    }

    #[test]
    fn a_pass_chord_with_the_gorca_modifier_parses_and_is_dropped_later() {
        // PK-2 is decided against the effective keymap, not by the manifest parser.
        let t = "[[pass-keys]]\nid = 1\nchords = [\"gorca+x\", \"tab\"]\n";
        let m = parse_manifest(&man3(t)).expect("parses");
        assert_eq!(m.pass_keys[0].chords.len(), 2);
    }

    #[test]
    fn match_and_watch_tables_parse() {
        let t = format!(
            "{}[[watch]]\nid = 1\nclass = \"Message\"\n[[watch]]\nid = 2\ntag = \"a\"\nclass = \"chat\"\n",
            man("", "").replace("hello.example.org/*", "web.example.org/a/*")
        );
        let t = t.replace("[match]\n", "[match]\napps = [\"firefox\"]\n");
        let m = parse_manifest(&t).expect("manifest");
        assert!(m.matches_scope("firefox", Some("https://web.example.org/a/#1")));
        assert!(!m.matches_scope("firefox", Some("https://web.example.org/k/")));
        assert!(!m.matches_scope("firefox", None));
        assert!(!m.matches_scope("gedit", Some("https://web.example.org/a/")));
        assert!(!m.matches_scope("firefox", Some("https://web.example.org.evil.com/a/")));
        assert_eq!(m.watches.len(), 2);
        assert!(m.watches[0].matches(Some("div"), Some("Message x"), None));
        assert!(!m.watches[0].matches(Some("div"), Some("Messages"), None));
        assert!(m.watches[1].matches(Some("a"), Some("foo chat"), None));
        assert!(!m.watches[1].matches(Some("div"), Some("chat"), None));
        for bad in [
            "[[watch]]\nid = 0\nclass = \"x\"\n",
            "[[watch]]\nid = 1\n",
            "[[watch]]\nid = 1\nclass = \"x\"\nfoo = 1\n",
        ] {
            assert!(
                parse_manifest(&format!("{}{bad}", base())).is_err(),
                "{bad}"
            );
        }
        assert!(
            parse_manifest(
                &man("", "").replace("urls = [\"https://hello.example.org/*\"]", "apps = [1]")
            )
            .is_err()
        );
        assert!(
            parse_manifest(&man("", "").replace("hello.example.org/*", "hello.example.org*"))
                .is_err()
        );
    }

    #[test]
    fn declared_permissions_parse_and_bad_ones_fail() {
        let ok = man("", "[permissions]\ngrants = [\"read-names\", \"speak\"]\n");
        let m = parse_manifest(&ok).expect("ok");
        assert_eq!(m.declared, Perms::READ_NAMES | Perms::SPEAK);
        let bad = man("", "[permissions]\ngrants = [\"net:any\"]\n");
        assert!(matches!(parse_manifest(&bad), Err(PackageError::Perm(_))));
        let dup = man("", "[permissions]\ngrants = [\"speak\", \"speak\"]\n");
        assert!(parse_manifest(&dup).is_err());
        assert_eq!(parse_manifest(&base()).expect("m").declared, Perms::empty());
    }

    /// G-3 (part): MV-7, the schema is closed at every level.
    #[test]
    fn unknown_keys_and_tables_refuse_the_manifest() {
        for extra in [
            "[extra]\nx = 1\n",
            "[permissions]\ngrants = []\nfoo = 1\n",
            "[match]\nhosts = []\n",
        ] {
            let t = man("", extra);
            // A duplicate [match] table is a TOML error itself; either way it is refused.
            assert!(parse_manifest(&t).is_err(), "{extra}");
        }
        assert!(parse_manifest(&format!("top = 1\n{}", base())).is_err());
        assert!(parse_manifest(&man("flavour = \"x\"", "")).is_err());
    }

    #[test]
    fn plugin_table_fields_are_validated() {
        for (from, to) in [
            ("id = \"example.hello\"", "id = \"hello\""),
            ("id = \"example.hello\"", "id = \"Example.hello\""),
            ("id = \"example.hello\"", "id = \"example..hello\""),
            ("name = \"Hello\"", "name = \"\""),
            ("name = \"Hello\"", "name = \"Hello\\u0007\""),
            ("version = \"1.0.0\"", "version = \"1\""),
            ("author = \"Jane\"", "author = \"\""),
            ("min-gorca = \"0.12.0\"", "min-gorca = \"0.12\""),
            ("world = \"site\"", "world = \"pointer\""),
        ] {
            assert!(parse_manifest(&base().replace(from, to)).is_err(), "{to}");
        }
        let long = format!("name = \"{}\"", "n".repeat(MAX_NAME_CHARS + 1));
        assert!(parse_manifest(&base().replace("name = \"Hello\"", &long)).is_err());
        let long = format!("author = \"{}\"", "a".repeat(MAX_AUTHOR_BYTES + 1));
        assert!(parse_manifest(&base().replace("author = \"Jane\"", &long)).is_err());
        let long = format!("id = \"example.{}\"", "a".repeat(60));
        assert!(parse_manifest(&base().replace("id = \"example.hello\"", &long)).is_err());
    }

    /// G-3: MV-1..MV-6 as a table.
    #[test]
    fn third_party_rules_table() {
        let site = |urls: &str| {
            base().replace(
                "urls = [\"https://hello.example.org/*\"]",
                &format!("urls = {urls}"),
            )
        };
        let app = |apps: &str| {
            base()
                .replace("world = \"site\"", "world = \"app-module\"")
                .replace(
                    "urls = [\"https://hello.example.org/*\"]",
                    &format!("apps = {apps}"),
                )
        };
        let cases: Vec<(&str, String, Option<&str>)> = vec![
            ("ok exact", site("[\"https://hello.example.org/*\"]"), None),
            (
                "wildcard is refused for a third party",
                site("[\"https://*.example.org/*\"]"),
                Some("MV-1"),
            ),
            (
                "one wildcard among exact hosts",
                site("[\"https://a.example.org/*\", \"https://*.example.org/*\"]"),
                Some("MV-1"),
            ),
            (
                "several exact hosts",
                site("[\"https://a.example.org/*\", \"https://b.example.org:8443/x/*\"]"),
                None,
            ),
            ("ok http", site("[\"http://127.0.0.1/*\"]"), None),
            ("*.org", site("[\"https://*.org/*\"]"), Some("MV-1")),
            ("*.co.uk", site("[\"https://*.co.uk/*\"]"), Some("MV-1")),
            (
                "*.github.io",
                site("[\"https://*.github.io/*\"]"),
                Some("MV-1"),
            ),
            ("*.co", site("[\"https://*.co/*\"]"), Some("MV-1")),
            ("ip wildcard", site("[\"https://*.0.0.1/*\"]"), Some("MV-1")),
            ("empty urls", site("[]"), Some("MV-1")),
            ("app ok", app("[\"gedit\"]"), None),
            ("empty apps", app("[]"), Some("MV-2")),
            (
                "pointer",
                man("", "[permissions]\ngrants = [\"pointer\"]\n"),
                Some("MV-4"),
            ),
            ("memory 32", man("memory-mib = 32", ""), Some("MV-5")),
            ("memory 16", man("memory-mib = 16", ""), None),
            (
                "gorca name",
                base().replace("name = \"Hello\"", "name = \"gorca helper\""),
                Some("MV-6"),
            ),
            (
                "Gorca name",
                base().replace("name = \"Hello\"", "name = \"GorcaX\""),
                Some("MV-6"),
            ),
            (
                "system name",
                base().replace("name = \"Hello\"", "name = \"GNOME Shell\""),
                Some("MV-6"),
            ),
        ];
        for (label, text, want) in cases {
            let m = match parse_manifest(&text) {
                Ok(m) => m,
                Err(e) => panic!("{label}: structure should parse: {e}"),
            };
            match (check_third_party(&m), want) {
                (Ok(()), None) => {}
                (Err(PackageError::Rule { rule, .. }), Some(w)) => assert_eq!(rule, w, "{label}"),
                (r, w) => panic!("{label}: got {r:?}, want {w:?}"),
            }
        }
        // `*` alone and a wildcard in the middle fail to parse at all.
        assert!(parse_manifest(&site("[\"*\"]")).is_err());
        assert!(parse_manifest(&site("[\"https://a.*.org/*\"]")).is_err());
        assert!(parse_manifest(&site("[\"ftp://example.org/*\"]")).is_err());
    }

    /// A first-party manifest keeps its wildcard hosts (the MV rules are for third parties).
    #[test]
    fn a_first_party_manifest_may_use_a_wildcard_host() {
        let m = parse_manifest(&base().replace("hello.example.org/*", "*.example.org/*"))
            .expect("parses");
        assert!(m.matches_scope("x", Some("https://a.example.org/")));
        assert!(!m.urls[0].is_exact_host());
    }

    /// MV-6 on name and author. Owner decision: identity strings are ASCII only, so every
    /// invisible, bidi, compatibility-form and other-script spelling is a parse error; the ASCII
    /// spellings of `gorca` and of a reserved name are refused by MV-6.
    #[test]
    fn spoofed_names_and_authors_are_refused() {
        let with = |field: &str, v: &str| {
            let t = if field == "name" {
                base().replace("name = \"Hello\"", &format!("name = \"{v}\""))
            } else {
                base().replace("author = \"Jane\"", &format!("author = \"{v}\""))
            };
            parse_manifest(&t)
        };
        for field in ["name", "author"] {
            for bad in [
                "\\u200Bgorca helper",
                "g\\u200Dorca helper",
                "\\u202Eacrog",
                "\\uFEFFgorca",
                "\\u00A0Gorca",
                "System\\u200B",
                "GNOME\\u00A0Shell",
                "\\uE000x",
                "\u{ff47}\u{ff4f}\u{ff52}\u{ff43}\u{ff41} helper",
                "G\u{00f3}rca",
                "g\u{043e}rca",
                "\u{0441}\u{0438}\u{0441}\u{0442}\u{0435}\u{043c}\u{0430}",
                "\u{0421}\u{0438}\u{0441}\u{0442}\u{0435}\u{043c}\u{0430}",
                "\u{0413}\u{043e}\u{0440}\u{043a}\u{0430}",
                "Pa\u{00df}word",
                "tab\\there",
            ] {
                assert!(with(field, bad).is_err(), "{field}: {bad:?} must not parse");
            }
            let must_conflict: &[&str] = if field == "name" {
                &[
                    "GORCA",
                    "g-o-r-c-a",
                    "G0rca",
                    "Gorca Helper",
                    "Gnome  Shell",
                    "gnome-shell",
                    "Err0r",
                    "Systern",
                    "Passw0rd",
                ]
            } else {
                &[
                    "GORCA",
                    "g-o-r-c-a",
                    "G0rca",
                    "Jane Gorca",
                    "GorcaSoft",
                    "System",
                ]
            };
            for bad in must_conflict {
                let m = with(field, bad).unwrap_or_else(|e| panic!("{bad}: {e}"));
                let e = check_third_party(&m).expect_err(bad);
                assert!(
                    matches!(e, PackageError::Rule { rule: "MV-6", .. }),
                    "{field} {bad}: {e}"
                );
            }
            for good in [
                "Helpdesk Assistant",
                "Jane O'Neil-Smith",
                "Acme (Support) & Co.",
            ] {
                let m = with(field, good).expect("parses");
                assert!(check_third_party(&m).is_ok(), "{field} {good}");
            }
        }
        // A real surname that only begins with the letters passes as an author, not as a name.
        let m =
            parse_manifest(&base().replace("author = \"Jane\"", "author = \"Lukas Gorcakova\""))
                .expect("parses");
        assert!(check_third_party(&m).is_ok());
    }

    /// Nesting is bounded by `toml_edit`'s own recursion limit (its `unbounded` feature is off;
    /// `xtask deps` rule 12 fails the build otherwise): 30 000 levels, also hidden behind a
    /// multi-line string closer with extra quotes, are a parse error on a default 2 MiB stack.
    #[test]
    fn deeply_nested_manifest_is_a_parse_error_on_a_default_stack() {
        let texts = [
            format!(
                "manifest-version = 2\nx = {}1{}\n",
                "[".repeat(30_000),
                "]".repeat(30_000)
            ),
            format!(
                "manifest-version = 2\nx = {}1{}\n",
                "{a=".repeat(30_000),
                "}".repeat(30_000)
            ),
            format!(
                "manifest-version = 2\nx = [\"\"\"a\"\"\"\", {}{}]\n",
                "[".repeat(30_000),
                "]".repeat(30_000)
            ),
        ];
        for text in texts {
            let r = std::thread::Builder::new()
                .stack_size(2 << 20)
                .spawn(move || parse_manifest(&text).is_err())
                .expect("spawn")
                .join()
                .expect("no stack overflow");
            assert!(r);
        }
    }

    #[test]
    fn reasons_resolve_in_the_english_catalog() {
        let t = man(
            "",
            "[permissions]\ngrants = [\"read-names\"]\n[permissions.reasons]\nread-names = \"reason-names\"\n",
        );
        let m = parse_manifest(&t).expect("m");
        assert!(check_reasons(&m, Some("# c\nreason-names = see names\n")).is_ok());
        for en in [None, Some(""), Some("other = x\n")] {
            assert!(
                matches!(
                    check_reasons(&m, en),
                    Err(PackageError::Rule { rule: "MV-3", .. })
                ),
                "{en:?}"
            );
        }
        let no_reason = man("", "[permissions]\ngrants = [\"read-names\"]\n");
        assert!(check_reasons(&parse_manifest(&no_reason).expect("m"), Some("a = b\n")).is_err());
        let extra = man(
            "",
            "[permissions]\ngrants = []\n[permissions.reasons]\nspeak = \"k\"\n",
        );
        assert!(check_reasons(&parse_manifest(&extra).expect("m"), Some("k = b\n")).is_err());
    }

    fn digest(b: u8) -> PackageDigest {
        PackageDigest([b; 32])
    }

    #[test]
    fn pin_list_needs_the_v2_format_line() {
        let h = "ab".repeat(32);
        let pins = parse_pins(&format!(
            "{PINS_FORMAT_LINE}\n# c\n\ngorca.x {h}\nshort 12\nbad zz\n"
        ));
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].id, "gorca.x");
        assert_eq!(pins[0].digest.0[0], 0xab);
        // The v1 shape (no format line, "sha256 of plugin.wasm") yields nothing: fail closed.
        assert!(parse_pins(&format!("# first-party plugin pins\ngorca.x {h}\n")).is_empty());
        assert!(parse_pins(&format!("gorca.x {h}\n")).is_empty());
    }

    #[test]
    fn pin_rules() {
        let h = digest(7);
        let pins = [Pin {
            id: "gorca.system-scopes",
            digest: h,
        }];
        assert_eq!(
            classify("gorca.system-scopes", &h, Source::Installed, false, &pins).expect("t2"),
            TrustTier::FirstParty
        );
        assert!(matches!(
            classify(
                "gorca.system-scopes",
                &digest(8),
                Source::Installed,
                false,
                &pins
            ),
            Err(PackageError::PinMismatch(_))
        ));
        assert!(matches!(
            classify("other", &h, Source::Installed, false, &pins),
            Err(PackageError::NotPinned(_))
        ));
        // Reserved ids are refused from every other source, even with the right digest.
        for s in [Source::User, Source::DevDir] {
            assert!(matches!(
                classify("gorca.system-scopes", &h, s, true, &pins),
                Err(PackageError::ReservedId(_))
            ));
            assert!(matches!(
                classify("gorca.anything", &h, s, true, &pins),
                Err(PackageError::ReservedId(_))
            ));
        }
        assert!(matches!(
            classify("dev.thing", &h, Source::User, true, &pins),
            Err(PackageError::ReservedId(_))
        ));
        assert_eq!(
            classify("x.y", &h, Source::User, false, &pins).expect("t3"),
            TrustTier::Untrusted
        );
        assert_eq!(
            classify("x.y", &h, Source::User, true, &pins).expect("t3t"),
            TrustTier::TrustedThirdParty
        );
        assert_eq!(
            classify("dev.y", &h, Source::DevDir, false, &pins).expect("dev"),
            TrustTier::Dev
        );
        assert!(matches!(
            classify("y", &h, Source::DevDir, false, &pins),
            Err(PackageError::DevIdPrefix(_))
        ));
    }

    /// Write a complete good package named `example.hello` under `root`.
    fn write_pkg(root: &Path, manifest: &str) -> std::path::PathBuf {
        write_named(root, "example.hello", manifest)
    }

    fn write_named(root: &Path, name: &str, manifest: &str) -> std::path::PathBuf {
        use crate::layout::tests::put;
        let d = root.join(name);
        put(&d, "manifest.toml", manifest.as_bytes());
        put(&d, "plugin.wasm", b"\0asm");
        put(&d, "i18n/en.msg", b"hello = hi\n");
        d
    }

    fn tmp() -> tempfile::TempDir {
        crate::layout::tests::tmp()
    }

    #[test]
    fn a_good_third_party_package_loads_with_its_digest_and_catalogs() {
        let tmp = tmp();
        let d = write_pkg(tmp.path(), &base());
        let p = load_dir(&d, Source::User, false, Perms::empty(), &[]).expect("load");
        assert_eq!(p.tier, TrustTier::Untrusted);
        assert_eq!(
            p.catalogs,
            vec![("en".to_owned(), "hello = hi\n".to_owned())]
        );
        assert_eq!(p.digest, digest_dir(&d).expect("digest"));
        assert_eq!(p.wasm, b"\0asm");
    }

    #[test]
    fn the_directory_must_be_named_after_the_id() {
        let tmp = tmp();
        let d = write_pkg(tmp.path(), &base());
        let moved = tmp.path().join("other.name");
        fs::rename(&d, &moved).expect("mv");
        let e = load_dir(&moved, Source::User, false, Perms::empty(), &[]).expect_err("name");
        assert!(matches!(
            e,
            PackageError::Layout(LayoutError {
                code: RefuseCode::NameMismatch,
                ..
            })
        ));
    }

    #[test]
    fn a_pin_covers_manifest_component_and_catalogs() {
        let tmp = tmp();
        let id = "gorca.hello";
        let m = base().replace("example.hello", id);
        let d = write_named(tmp.path(), id, &m);
        let pin = Pin {
            id: "gorca.hello",
            digest: digest_dir(&d).expect("digest"),
        };
        let load = || load_dir(&d, Source::Installed, false, Perms::empty(), &[pin]);
        assert_eq!(load().expect("t2").tier, TrustTier::FirstParty);
        // Each of the three kinds of bytes, changed alone, breaks the pin.
        fs::write(d.join("i18n/en.msg"), "hello = ho\n").expect("w");
        assert!(matches!(load(), Err(PackageError::PinMismatch(_))));
        fs::write(d.join("i18n/en.msg"), "hello = hi\n").expect("w");
        assert!(load().is_ok());
        fs::write(d.join("manifest.toml"), format!("{m}\n# edit\n")).expect("w");
        assert!(matches!(load(), Err(PackageError::PinMismatch(_))));
        fs::write(d.join("manifest.toml"), &m).expect("w");
        fs::write(d.join("plugin.wasm"), b"\0asn").expect("w");
        assert!(matches!(load(), Err(PackageError::PinMismatch(_))));
        fs::write(d.join("plugin.wasm"), b"\0asm").expect("w");
        crate::layout::tests::put(&d, "README", b"x");
        assert!(matches!(load(), Err(PackageError::PinMismatch(_))));
    }

    #[test]
    fn third_party_rules_apply_at_load() {
        let tmp = tmp();
        let d = write_pkg(tmp.path(), &man("memory-mib = 32", ""));
        let e = load_dir(&d, Source::User, false, Perms::empty(), &[]).expect_err("mv5");
        assert!(matches!(e, PackageError::Rule { rule: "MV-5", .. }));
    }

    #[test]
    fn oversize_component_is_refused_before_reading() {
        let tmp = tmp();
        let d = write_pkg(tmp.path(), &base());
        let f = fs::File::create(d.join("plugin.wasm")).expect("c");
        f.set_len(MAX_COMPONENT_BYTES + 1).expect("sparse");
        let e = load_dir(&d, Source::User, false, Perms::empty(), &[]);
        assert!(matches!(
            e,
            Err(PackageError::Layout(LayoutError {
                code: RefuseCode::TooLarge,
                ..
            }))
        ));
    }

    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let tmp = tmp();
        let d = write_pkg(tmp.path(), &base());
        fs::remove_file(d.join("plugin.wasm")).expect("rm");
        let st = std::process::Command::new("mkfifo")
            .arg(d.join("plugin.wasm"))
            .status()
            .expect("mkfifo");
        assert!(st.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let r = load_dir(&d, Source::User, false, Perms::empty(), &[]);
            let _ = tx.send(r.is_err());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(true),
            "a FIFO must be refused, not blocked on"
        );
    }
    /// MF-1/SF-5: manifest v3 virtual actions enforce per-step grants, T3 await ordering, KS-1
    /// chord membership and VS-7, and accept a repeated chord list beyond 16 items.
    #[test]
    fn vaction_manifest_enforces_grants_await_order_and_chords() {
        let v3 = |rest: &str| man("", rest).replace("manifest-version = 2", "manifest-version = 3");
        // Focus step/effect without the `act` grant.
        let no_act = v3("[permissions]\ngrants = [\"offer-actions\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"focus\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{ focus = \"host\" }]\n");
        assert!(parse_manifest(&no_act).is_err(), "focus without act");
        // Hover without the `hover` grant.
        let no_hover = v3("[permissions]\ngrants = [\"offer-actions\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"hover\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{ hover = { target = \"host\" } }]\n");
        assert!(parse_manifest(&no_hover).is_err(), "hover without hover");
        // T3 await-node before any invoke/focus/hover is refused by check_third_party.
        let await_first = v3("[[selector]]\nid = 1\nclass = \"item\"\n\
             [permissions]\ngrants = [\"offer-actions\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"await-node\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{ await-node = { selector = 1, within_ms = 100 } }]\n");
        let m = parse_manifest(&await_first).expect("first-party await first parses");
        assert!(check_third_party(&m).is_err(), "T3 await first");
        // A keys step must use only declared chords (ctrl+v is not in the list).
        let undeclared = v3("[permissions]\ngrants = [\"offer-actions\", \"keys\"]\n\
             [permissions.keys]\nchords = [\"ctrl+c\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"keys\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{ keys = [{ keysym = 118, mods = 2 }] }]\n");
        assert!(parse_manifest(&undeclared).is_err(), "undeclared chord");
        // VS-7: a printable keysym without control or alt is refused.
        let typing = v3("[permissions]\ngrants = [\"offer-actions\", \"keys\"]\n\
             [permissions.keys]\nchords = [\"c\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"keys\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = { watch = 1 }\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{ keys = [{ keysym = 99, mods = 0 }] }]\n");
        assert!(parse_manifest(&typing).is_err(), "printable typing chord");
        // SF-5: 20 repetitions of a declared chord are accepted (no arbitrary 16 cap).
        let repeated: Vec<&str> = vec!["{ keysym = 99, mods = 2 }"; 20];
        let many = v3(&format!(
            "[permissions]\ngrants = [\"offer-actions\", \"keys\"]\n\
             [permissions.keys]\nchords = [\"ctrl+c\"]\n\
             [permissions.offer-actions]\nkinds = [\"open-menu\"]\neffects = [\"keys\"]\n\
             [[watch]]\nid = 1\nclass = \"row\"\n\
             [[vaction]]\non = {{ watch = 1 }}\nid = 1\nlabel = \"x\"\nkind = \"open-menu\"\n\
             steps = [{{ keys = [{}] }}]\n",
            repeated.join(", ")
        ));
        let m = parse_manifest(&many).expect("20 repeated chords");
        assert_eq!(m.vaction_rows.len(), 1);
    }

    #[test]
    fn contribute_facts_table_parses_subset_and_rejects_bad_groups() {
        let perms = |extra: &str| {
            man(
                "",
                &format!(
                    "[permissions]\ngrants = [\"contribute-facts\"]\n\
                     [permissions.reasons]\ncontribute-facts = \"reason-facts\"\n{extra}"
                ),
            )
        };
        let m = parse_manifest(&perms(
            "[permissions.contribute-facts]\ngroups = [\"name\", \"hint.title_attr\"]\nclass = \"inferred\"\n",
        ))
        .expect("contribute-facts subset");
        let cf = m.contribute_facts.expect("spec");
        assert_eq!(
            cf.groups,
            Some(vec!["name".to_owned(), "hint.title_attr".to_owned()])
        );
        assert_eq!(cf.class.as_deref(), Some("inferred"));
        // A table with only class keeps the default group set.
        let m = parse_manifest(&perms(
            "[permissions.contribute-facts]\nclass = \"secondary\"\n",
        ))
        .expect("class only");
        let cf = m.contribute_facts.expect("spec");
        assert_eq!(cf.groups, None);
        assert_eq!(cf.class.as_deref(), Some("secondary"));
        // No table: the permission uses the grant default.
        let m = parse_manifest(&perms("")).expect("default");
        assert!(m.contribute_facts.is_none());
        for bad in [
            "[permissions.contribute-facts]\ngroups = [\"roledescription\"]\n",
            "[permissions.contribute-facts]\ngroups = [\"no-such-group\"]\n",
            "[permissions.contribute-facts]\nclass = \"primary\"\n",
            "[permissions.contribute-facts]\nextra = true\n",
            "[permissions.contribute-facts]\ngroups = \"name\"\n",
        ] {
            assert!(parse_manifest(&perms(bad)).is_err(), "must reject: {bad}");
        }
        // The table needs the grant.
        let no_grant = man(
            "",
            "[permissions]\ngrants = [\"read-names\"]\n\
             [permissions.reasons]\nread-names = \"r\"\n\
             [permissions.contribute-facts]\ngroups = [\"name\"]\n",
        );
        assert!(parse_manifest(&no_grant).is_err());
    }

    /// AP-8: `[[watch]]` accepts the additive `role` and `accessible-id` keys and still needs
    /// at least one of the five; an unknown role name is refused.
    #[test]
    fn watches_take_role_and_accessible_id() {
        let m = parse_manifest(&(base() + "[[watch]]\nid = 1\nrole = \"terminal\"\n")).unwrap();
        assert_eq!(m.watches[0].role.as_deref(), Some("terminal"));
        assert!(m.watches[0].matches_ext(None, None, None, Some("terminal"), None));
        assert!(!m.watches[0].matches_ext(None, None, None, Some("button"), None));
        let m =
            parse_manifest(&(base() + "[[watch]]\nid = 2\naccessible-id = \"send\"\n")).unwrap();
        assert!(m.watches[0].matches_ext(None, None, None, Some("button"), Some("send")));
        assert!(!m.watches[0].matches_ext(None, None, None, Some("button"), Some("other")));
        assert!(
            parse_manifest(&(base() + "[[watch]]\nid = 3\nrole = \"no-such-role\"\n")).is_err()
        );
        assert!(parse_manifest(&(base() + "[[watch]]\nid = 4\n")).is_err());
    }
}
