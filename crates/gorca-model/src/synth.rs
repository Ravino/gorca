// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic nodes (ADR-0029): virtual containers, buttons and checkable controls in the
//! published model.
//!
//! A synthetic node is a node of the document mirror that no source has. Containers are declared
//! by a plugin over a contiguous run of siblings (`structure.group` / manifest `[[vgroup]]`);
//! buttons and checkables are the leaf cases built from a first-party `vactions.offer` with
//! `show = button` / `show = checkbox`. The observed view, selectors and connector requests
//! never see one (SN-I1).

use std::sync::Arc;

use crate::sem::{Check, Select, SemEntry, SemRole};
use crate::vact::VActOwner;
use crate::{DocNodeId, SrcNodeId};

/// Most containers one owner may declare in one scope (SN-6).
pub const MAX_VGROUPS_PER_OWNER: usize = 64;
/// Most synthetic nodes (containers, buttons and checkables together) in one document (SN-6).
pub const MAX_SYNTH_NODES: usize = 256;
/// Most members one container may span (SN-6).
pub const MAX_VGROUP_MEMBERS: usize = 256;
/// Deepest nesting of synthetic containers (SN-6).
pub const MAX_SYNTH_DEPTH: u8 = 2;
/// Longest catalog key of a container name.
pub const MAX_VGROUP_NAME: usize = 64;
/// Longest host-name snippet in a virtual checkable's accessible name (ADR-0029 r2 SN-I7).
pub const MAX_CHECKABLE_HOST_NAME: usize = 80;
/// How long activation waits for the host's published Check/Select state (ADR-0029 r2 SN-I9).
pub const CHECKABLE_VERIFY_MS: u16 = 300;

/// Registry code of a container's role (append-only, WIT `synth-role`, SN-7).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum SynthRole {
    /// A named region (the name is required).
    Region,
    Group,
    Toolbar,
    /// A list: built only when every member is already a list item in the published view.
    List,
    Banner,
    Navigation,
    Main,
    Complementary,
    ContentInfo,
    Search,
    Form,
}

impl SynthRole {
    /// Every allowed role (SN-7: nothing interactive, no dialog, application or document).
    pub const ALL: [SynthRole; 11] = [
        SynthRole::Region,
        SynthRole::Group,
        SynthRole::Toolbar,
        SynthRole::List,
        SynthRole::Banner,
        SynthRole::Navigation,
        SynthRole::Main,
        SynthRole::Complementary,
        SynthRole::ContentInfo,
        SynthRole::Search,
        SynthRole::Form,
    ];

    /// From the WIT registry code; `None` for unknown or refused codes.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<SynthRole> {
        Some(match code {
            1 => SynthRole::Region,
            2 => SynthRole::Group,
            3 => SynthRole::Toolbar,
            4 => SynthRole::List,
            16 => SynthRole::Banner,
            17 => SynthRole::Navigation,
            18 => SynthRole::Main,
            19 => SynthRole::Complementary,
            20 => SynthRole::ContentInfo,
            21 => SynthRole::Search,
            22 => SynthRole::Form,
            _ => return None,
        })
    }

    /// The registry code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            SynthRole::Region => 1,
            SynthRole::Group => 2,
            SynthRole::Toolbar => 3,
            SynthRole::List => 4,
            SynthRole::Banner => 16,
            SynthRole::Navigation => 17,
            SynthRole::Main => 18,
            SynthRole::Complementary => 19,
            SynthRole::ContentInfo => 20,
            SynthRole::Search => 21,
            SynthRole::Form => 22,
        }
    }

    /// From the manifest or WIT name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<SynthRole> {
        Some(match name {
            "region" => SynthRole::Region,
            "group" => SynthRole::Group,
            "toolbar" => SynthRole::Toolbar,
            "list" => SynthRole::List,
            "banner" => SynthRole::Banner,
            "navigation" => SynthRole::Navigation,
            "main" => SynthRole::Main,
            "complementary" => SynthRole::Complementary,
            "contentinfo" => SynthRole::ContentInfo,
            "search" => SynthRole::Search,
            "form" => SynthRole::Form,
            _ => return None,
        })
    }

    /// The manifest name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SynthRole::Region => "region",
            SynthRole::Group => "group",
            SynthRole::Toolbar => "toolbar",
            SynthRole::List => "list",
            SynthRole::Banner => "banner",
            SynthRole::Navigation => "navigation",
            SynthRole::Main => "main",
            SynthRole::Complementary => "complementary",
            SynthRole::ContentInfo => "contentinfo",
            SynthRole::Search => "search",
            SynthRole::Form => "form",
        }
    }

    /// The fused role an ordinary node of this synthetic role carries.
    #[must_use]
    pub const fn sem_role(self) -> SemRole {
        match self {
            SynthRole::Region => SemRole::Region,
            SynthRole::Group => SemRole::Group,
            SynthRole::Toolbar => SemRole::Toolbar,
            SynthRole::List => SemRole::List,
            SynthRole::Banner => SemRole::Banner,
            SynthRole::Navigation => SemRole::Navigation,
            SynthRole::Main => SemRole::Main,
            SynthRole::Complementary => SemRole::Complementary,
            SynthRole::ContentInfo => SemRole::ContentInfo,
            SynthRole::Search => SemRole::Search,
            SynthRole::Form => SemRole::Form,
        }
    }

    /// A landmark role (quick nav D and the elements list).
    #[must_use]
    pub const fn is_landmark(self) -> bool {
        !matches!(
            self,
            SynthRole::Group | SynthRole::Toolbar | SynthRole::List
        )
    }

    /// A role that requires a non-empty name (`region`, SN-7).
    #[must_use]
    pub const fn requires_name(self) -> bool {
        matches!(self, SynthRole::Region)
    }
}

/// One end of a declared span: a node handle (guest code), or a native selector match among the
/// parent's observed children (manifest data).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MemberSpec {
    /// A node index handed by guest code (an observed child of the parent).
    Node(u64),
    /// The first child of the parent.
    FirstChild,
    /// The first child matching the owner's manifest selector `id`.
    FirstMatch(u16),
    /// The last child matching the owner's manifest selector `id`.
    LastMatch(u16),
}

/// The run of siblings a container groups (WIT `span`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SpanSpec {
    /// From `first` to `last`, both included.
    Range(MemberSpec, MemberSpec),
    /// From `first` up to, not including, the first later sibling matching selector `id`.
    Until(MemberSpec, u16),
    /// Exactly the children matching selector `id`; they must be contiguous.
    Set(u16),
}

/// A declared virtual container (WIT `vgroup`, manifest `[[vgroup]]`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VGroup {
    /// Plugin-local id, unique per declared parent.
    pub id: u16,
    /// Role (SN-7).
    pub role: SynthRole,
    /// Resolved catalog name (localised by the daemon).
    pub name: Arc<str>,
    /// Which children form the run.
    pub span: SpanSpec,
}

/// A container declaration with its owner (manifest data or a guest `structure.group` effect).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VGroupSpec {
    /// Owning add-on.
    pub owner: VActOwner,
    /// The declaration.
    pub group: VGroup,
}

/// Stable identity of a synthetic node: owner slot + anchor of the declared parent/host + local
/// id (ADR-0029 §2.1). The owner slot is a hash of the plugin id, so the same declaration keeps
/// its key across scope rebuilds of the same document.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct SynthKey {
    /// Owner slot (hash of the plugin id; never a connector node key).
    pub owner: u32,
    /// Host-minted anchor of the declared parent (DOM id hash) or host.
    pub anchor: u64,
    /// Owner-local id.
    pub local: u16,
}

impl SynthKey {
    /// FNV-1a 32-bit owner slot of a plugin id.
    #[must_use]
    pub fn owner_slot(plugin_id: &str) -> u32 {
        let mut h: u32 = 0x811c_9dc5;
        for b in plugin_id.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        h
    }

    /// FNV-1a 64-bit anchor of a DOM id or other stable host string.
    #[must_use]
    pub fn anchor_hash(s: &str) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// A key for `plugin_id` over the anchor `anchor` and local id `local`.
    #[must_use]
    pub fn new(plugin_id: &str, anchor: u64, local: u16) -> Self {
        Self {
            owner: Self::owner_slot(plugin_id),
            anchor,
            local,
        }
    }
}

/// What kind of synthetic node this is (ADR-0029 §2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SynthKind {
    /// A container over a contiguous run of siblings.
    Container {
        /// Its synthetic role.
        role: SynthRole,
    },
    /// A leaf button right after its host (ADR-0028 VA-3).
    Button {
        /// The observed host node in the mirror.
        host: DocNodeId,
        /// Owner-local action id offered on the host.
        action: u16,
    },
    /// A leaf checkable control right after its host (ADR-0029 r2): role Checkbox, state
    /// read-only from the host's published Check/Select facts.
    Checkable {
        /// The observed host node in the mirror.
        host: DocNodeId,
        /// Owner-local action id offered on the host.
        action: u16,
    },
}

/// What is published with a synthetic node (its `NodeData` side table, like `policy`/`vacts`):
/// identity, kind and attribution for `explain`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SynthInfo {
    /// Stable identity.
    pub key: SynthKey,
    /// Kind.
    pub kind: SynthKind,
    /// Owning plugin id.
    pub plugin: Arc<str>,
    /// Display name of the owning add-on.
    pub owner: Arc<str>,
    /// T3-trusted declaration built tainted (SN-I6).
    pub tainted: bool,
}

/// Why a container dissolved (ADR-0029 §2.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Dissolve {
    /// Fewer than two members or a missing end.
    MembersGone,
    /// The members are no longer contiguous siblings.
    NotContiguous,
    /// A partial overlap with an already accepted container.
    Overlap,
    /// A secret node is among the members or their subtrees (SN-4).
    Secret,
    /// The owner withdrew the declaration (`ungroup`).
    Withdrawn,
    /// The parent or a member sits behind a frame boundary the owner may not cross.
    SourceMasked,
    /// The plugin scope closed.
    ScopeClosed,
    /// A bound of SN-6 was exceeded (nesting depth, per-owner count, total, members).
    Limit,
    /// A `list` whose members are not all list items in the published view (SN-7).
    ListNotItems,
    /// The host has no resolved, conflict-free Check/Select state (SN-I7).
    StateUnavailable,
    /// The host or a visible descendant is already a native checkable role (SN-I8).
    NativeControlPresent,
}

/// State of a container declaration in the writer (ADR-0029 §2.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SynthState {
    /// Declared, not resolved to an active run.
    Resolving,
    /// Built: the run is active in the mirror.
    Active {
        /// First member (source id).
        first: SrcNodeId,
        /// Last member (source id).
        last: SrcNodeId,
        /// Number of members.
        len: u16,
    },
    /// Not built; the members stay in the parent.
    Dissolved(Dissolve),
}

/// Whether a role is a native checkable control that suppresses a virtual Checkable (SN-I8).
#[must_use]
pub const fn is_native_checkable_role(role: SemRole) -> bool {
    matches!(
        role,
        SemRole::Checkbox
            | SemRole::MenuItemCheckbox
            | SemRole::MenuItemRadio
            | SemRole::Radio
            | SemRole::Switch
    )
}

/// The read-only Check value a virtual Checkable mirrors from its host's fused state (SN-I7,
/// ADR-0029 r2 §8 truth table):
///
/// * host `check` On/Off/Mixed and `select` not selectable -> that check value;
/// * host `check` NotCheckable and `select` On/Off -> On/Off;
/// * both active and equal -> that state; both active and unequal -> conflict (`None`);
/// * neither -> unavailable (`None`).
#[must_use]
pub const fn checkable_state(host_sem: &SemEntry) -> Option<Check> {
    let check = match host_sem.sem.check {
        Check::On => Some(Check::On),
        Check::Off => Some(Check::Off),
        Check::Mixed => Some(Check::Mixed),
        Check::NotCheckable => None,
    };
    let select = match host_sem.sem.select {
        Select::On => Some(Check::On),
        Select::Off => Some(Check::Off),
        Select::NotSelectable => None,
    };
    match (check, select) {
        (Some(c), Some(s)) => {
            if matches!(
                (c, s),
                (Check::On, Check::On) | (Check::Off, Check::Off) | (Check::Mixed, Check::Mixed)
            ) {
                Some(c)
            } else {
                None
            }
        }
        (Some(c), None) => Some(c),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

/// The state a checkable activation expects after toggling `current` (Off -> On, On -> Off,
/// Mixed -> On; unavailable -> `None`).
#[must_use]
pub const fn checkable_expected(current: Check) -> Option<Check> {
    match current {
        Check::Off | Check::Mixed => Some(Check::On),
        Check::On => Some(Check::Off),
        Check::NotCheckable => None,
    }
}

/// Compose a virtual checkable's accessible name: the stable action label plus the host's
/// published name as bounded context (whitespace-normalized, at most
/// [`MAX_CHECKABLE_HOST_NAME`] chars on a char boundary; omitted when empty).
#[must_use]
pub fn checkable_name(label: &str, host_name: Option<&str>) -> String {
    let Some(host_name) = host_name else {
        return label.to_owned();
    };
    let normalized: String = host_name.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return label.to_owned();
    }
    let snippet: String = normalized.chars().take(MAX_CHECKABLE_HOST_NAME).collect();
    if label.is_empty() {
        snippet
    } else {
        format!("{label}, {snippet}")
    }
}

/// One synthetic node and its state (per declaration, owned by the node writer).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SynthNode {
    /// Identity.
    pub key: SynthKey,
    /// Kind.
    pub kind: SynthKind,
    /// State.
    pub state: SynthState,
}

/// A container resolved by the plugin bridge for one parent (engine indices mapped to source
/// ids by the fusion stage): the writer's input for the synthetic structure pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SynthPlan {
    /// Stable identity (owner slot + anchor + local id).
    pub key: SynthKey,
    /// Synthetic role.
    pub role: SynthRole,
    /// Resolved name.
    pub name: Arc<str>,
    /// Owning plugin id.
    pub plugin: Arc<str>,
    /// Display name of the owning add-on.
    pub owner: Arc<str>,
    /// T3-trusted declaration: name tainted, attributed in `explain` (SN-I6).
    pub tainted: bool,
    /// Members in source order (observed siblings, at least two).
    pub members: Vec<SrcNodeId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_codes_round_trip_and_names_match() {
        for r in SynthRole::ALL {
            assert_eq!(SynthRole::from_code(r.code()), Some(r));
            assert_eq!(SynthRole::from_name(r.name()), Some(r));
            assert!(SynthRole::from_name(r.sem_role().name()).is_some() || r == SynthRole::Region);
        }
        for bad in [0u8, 5, 6, 7, 15, 23, 255] {
            assert_eq!(SynthRole::from_code(bad), None, "code {bad}");
        }
        assert_eq!(SynthRole::from_name("dialog"), None);
        assert_eq!(SynthRole::from_name("application"), None);
        assert!(SynthRole::Region.requires_name());
        assert!(!SynthRole::Group.requires_name());
        assert!(SynthRole::Banner.is_landmark());
        assert!(!SynthRole::Toolbar.is_landmark());
    }

    fn sem(check: Check, select: Select) -> SemEntry {
        let mut e = SemEntry::default();
        e.sem.check = check;
        e.sem.select = select;
        e
    }

    #[test]
    fn checkable_state_truth_table() {
        use Check::{Mixed, NotCheckable, Off, On};
        use Select::NotSelectable;
        // Check alone: On/Off/Mixed are mirrored; NotCheckable with no Select is unavailable.
        assert_eq!(checkable_state(&sem(On, NotSelectable)), Some(On));
        assert_eq!(checkable_state(&sem(Off, NotSelectable)), Some(Off));
        assert_eq!(checkable_state(&sem(Mixed, NotSelectable)), Some(Mixed));
        assert_eq!(checkable_state(&sem(NotCheckable, NotSelectable)), None);
        // Select alone supplies On/Off.
        assert_eq!(checkable_state(&sem(NotCheckable, Select::On)), Some(On));
        assert_eq!(checkable_state(&sem(NotCheckable, Select::Off)), Some(Off));
        // Agreement keeps the state; disagreement is a conflict (unavailable).
        assert_eq!(checkable_state(&sem(On, Select::On)), Some(On));
        assert_eq!(checkable_state(&sem(Off, Select::Off)), Some(Off));
        assert_eq!(checkable_state(&sem(On, Select::Off)), None);
        assert_eq!(checkable_state(&sem(Off, Select::On)), None);
        assert_eq!(checkable_state(&sem(Mixed, Select::On)), None);
        assert_eq!(checkable_state(&sem(Mixed, Select::Off)), None);
    }

    #[test]
    fn checkable_expected_toggles_and_mixed_goes_on() {
        assert_eq!(checkable_expected(Check::Off), Some(Check::On));
        assert_eq!(checkable_expected(Check::On), Some(Check::Off));
        assert_eq!(checkable_expected(Check::Mixed), Some(Check::On));
        assert_eq!(checkable_expected(Check::NotCheckable), None);
    }

    #[test]
    fn checkable_name_adds_bounded_host_context() {
        assert_eq!(
            checkable_name("Select message", Some("Hello")),
            "Select message, Hello"
        );
        assert_eq!(
            checkable_name("Select message", Some("  Hello\n  world\t ")),
            "Select message, Hello world"
        );
        assert_eq!(
            checkable_name("Select message", Some("   ")),
            "Select message"
        );
        assert_eq!(checkable_name("Select message", None), "Select message");
        assert_eq!(checkable_name("", Some("Host")), "Host");
        let long = "x".repeat(MAX_CHECKABLE_HOST_NAME + 20);
        let name = checkable_name("Select", Some(&long));
        assert_eq!(
            name,
            format!("Select, {}", "x".repeat(MAX_CHECKABLE_HOST_NAME))
        );
        // Truncation stays on a char boundary and counts chars, not bytes.
        let unicode = "я".repeat(MAX_CHECKABLE_HOST_NAME + 5);
        let name = checkable_name("Выделить", Some(&unicode));
        assert_eq!(
            name,
            format!("Выделить, {}", "я".repeat(MAX_CHECKABLE_HOST_NAME))
        );
        assert!(name.is_char_boundary(name.len()));
    }

    #[test]
    fn native_checkable_roles_are_exact() {
        for role in [
            SemRole::Checkbox,
            SemRole::MenuItemCheckbox,
            SemRole::MenuItemRadio,
            SemRole::Radio,
            SemRole::Switch,
        ] {
            assert!(is_native_checkable_role(role), "{role:?}");
        }
        for role in [
            SemRole::Button,
            SemRole::Link,
            SemRole::ListItem,
            SemRole::MenuItem,
            SemRole::Unknown,
        ] {
            assert!(!is_native_checkable_role(role), "{role:?}");
        }
    }

    #[test]
    fn keys_are_stable_for_an_owner_and_anchor() {
        let a = SynthKey::new("gorca.telegram-web", SynthKey::anchor_hash("layout"), 1);
        let b = SynthKey::new("gorca.telegram-web", SynthKey::anchor_hash("layout"), 1);
        assert_eq!(a, b);
        let c = SynthKey::new("gorca.other", SynthKey::anchor_hash("layout"), 1);
        assert_ne!(a.owner, c.owner);
        assert_ne!(SynthKey::anchor_hash("a"), SynthKey::anchor_hash("b"));
    }
}
