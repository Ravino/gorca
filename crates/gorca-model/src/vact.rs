// SPDX-License-Identifier: GPL-3.0-or-later
//! Virtual actions: a per-node side table of the fused model (ADR-0028).
//!
//! A virtual action is data declared by an add-on or, later, a connector: a label, a kind and a
//! plan of closed host-performed steps. It is not a semantic group (the fixed `Semantics` budget
//! cannot carry variable lists), so it lives beside the fused entry like the list extent and the
//! input policy, written only by the node's writer and gone with its source.

use std::sync::Arc;

use smallvec::SmallVec;

/// Most actions one owner may attach to one host node (ADR-0028 §2.1).
pub const MAX_VACTIONS: usize = 8;
/// Longest step list of one plan (PA-5: the host call-size check, never a product cap).
pub const MAX_VACT_STEPS: usize = 64;
/// Shortest and longest `await-node` wait (WIT `await-step.within-ms`).
pub const MIN_AWAIT_MS: u16 = 50;
/// See [`MIN_AWAIT_MS`].
pub const MAX_AWAIT_MS: u16 = 1500;

/// Registry code of an action's kind (append-only, ADR-0028 §2.1, WIT `vaction-kind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum VActKind {
    Other,
    Activate,
    OpenMenu,
    Reply,
    Open,
    Expand,
    Toggle,
    Copy,
    React,
    Forward,
    Edit,
    Select,
    Delete,
    Leave,
    Block,
    Send,
    Report,
    /// A code this core does not know: kept verbatim (raw registry code in the audit line).
    /// Codes 64 and above are still destructive (fail closed, VS-8).
    Unknown(u8),
}

impl VActKind {
    /// From the WIT registry code; unknown codes stay [`VActKind::Unknown`] so they can be
    /// audited and treated as destructive when in the 64+ range.
    #[must_use]
    pub const fn from_code(code: u8) -> VActKind {
        match code {
            1 => VActKind::Activate,
            2 => VActKind::OpenMenu,
            3 => VActKind::Reply,
            4 => VActKind::Open,
            5 => VActKind::Expand,
            6 => VActKind::Toggle,
            7 => VActKind::Copy,
            8 => VActKind::React,
            9 => VActKind::Forward,
            10 => VActKind::Edit,
            11 => VActKind::Select,
            64 => VActKind::Delete,
            65 => VActKind::Leave,
            66 => VActKind::Block,
            67 => VActKind::Send,
            68 => VActKind::Report,
            0 => VActKind::Other,
            other => VActKind::Unknown(other),
        }
    }

    /// The registry code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            VActKind::Other => 0,
            VActKind::Activate => 1,
            VActKind::OpenMenu => 2,
            VActKind::Reply => 3,
            VActKind::Open => 4,
            VActKind::Expand => 5,
            VActKind::Toggle => 6,
            VActKind::Copy => 7,
            VActKind::React => 8,
            VActKind::Forward => 9,
            VActKind::Edit => 10,
            VActKind::Select => 11,
            VActKind::Delete => 64,
            VActKind::Leave => 65,
            VActKind::Block => 66,
            VActKind::Send => 67,
            VActKind::Report => 68,
            VActKind::Unknown(c) => c,
        }
    }

    /// Destructive kinds (code >= 64) are confirmed and never primary (VS-8).
    #[must_use]
    pub const fn is_destructive(self) -> bool {
        match self {
            VActKind::Delete
            | VActKind::Leave
            | VActKind::Block
            | VActKind::Send
            | VActKind::Report => true,
            VActKind::Unknown(c) => c >= 64,
            VActKind::Other
            | VActKind::Activate
            | VActKind::OpenMenu
            | VActKind::Reply
            | VActKind::Open
            | VActKind::Expand
            | VActKind::Toggle
            | VActKind::Copy
            | VActKind::React
            | VActKind::Forward
            | VActKind::Edit
            | VActKind::Select => false,
        }
    }
}

/// The class of a connector action (`Invoke` step, WIT `action-code`, ADR-0028 G-4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ActionClass {
    Click,
    Press,
    Activate,
    Open,
    ShowContextMenu,
    Expand,
    Toggle,
    Select,
    Focus,
    Unknown,
}

impl ActionClass {
    /// From the registry code.
    #[must_use]
    pub const fn from_code(code: u16) -> ActionClass {
        match code {
            0 => ActionClass::Click,
            1 => ActionClass::Press,
            2 => ActionClass::Activate,
            3 => ActionClass::Open,
            4 => ActionClass::ShowContextMenu,
            5 => ActionClass::Expand,
            6 => ActionClass::Toggle,
            7 => ActionClass::Select,
            8 => ActionClass::Focus,
            _ => ActionClass::Unknown,
        }
    }

    /// The registry code.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            ActionClass::Click => 0,
            ActionClass::Press => 1,
            ActionClass::Activate => 2,
            ActionClass::Open => 3,
            ActionClass::ShowContextMenu => 4,
            ActionClass::Expand => 5,
            ActionClass::Toggle => 6,
            ActionClass::Select => 7,
            ActionClass::Focus => 8,
            ActionClass::Unknown => u16::MAX,
        }
    }
}

/// The owner of an action (provenance and tier).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VActOwner {
    /// Stable plugin id (orders ties; names the source in the audit line).
    pub id: Arc<str>,
    /// Display name of the owning add-on (the group name in the actions menu).
    pub name: Arc<str>,
    /// T2 first-party: trusted labels, Enter, virtual buttons, pointer use.
    pub first_party: bool,
    /// T3-trusted declaration: tainted (never pointer clicks, keys, Enter or virtual buttons).
    pub tainted: bool,
}

/// A node a step acts on (neutral node key at publish time, never a connector object).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VActTarget {
    /// The host node the action is attached to.
    Host,
    /// A descendant of the host's observed subtree (depth <= 8), carried as a neutral node key.
    Sub(u64),
    /// A manifest selector of the host's subtree, resolved by the writer at admission.
    SubMatch(u16),
    /// The node the plan's last `await-node` step found.
    Awaited,
}

impl VActTarget {
    /// The neutral node key of a `Sub` target.
    #[must_use]
    pub const fn node(self) -> Option<u64> {
        match self {
            VActTarget::Sub(n) => Some(n),
            VActTarget::Host | VActTarget::SubMatch(_) | VActTarget::Awaited => None,
        }
    }
}

/// Where a pointer step aims inside its target (WIT `aim`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VActAim {
    Centre,
    /// Coordinates in 1/1000 of the target's visible rectangle.
    At {
        x: u16,
        y: u16,
    },
    /// Inside the target and outside this descendant.
    Outside(VActTarget),
}

/// Logical pointer button.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VActButton {
    Left,
    Middle,
    Right,
}

/// A pointer step (first-party plugins only).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VActPointer {
    pub target: VActTarget,
    pub button: VActButton,
    /// 1 or 2 clicks.
    pub clicks: u8,
    pub aim: VActAim,
}

/// A pointer motion step without a button (ADR-0032 H-2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VActHover {
    pub target: VActTarget,
    pub aim: VActAim,
}

/// One key chord: X keysym and modifier mask (bit 0 shift, 1 control, 2 alt).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VActChord {
    pub keysym: u32,
    pub mods: u8,
}

/// An `await-node` step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VActAwait {
    pub selector: u16,
    pub within_ms: u16,
}

/// What an `activate` step asks the source to do (ADR-0040 §2.2): semantic intent only.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ActivateIntent {
    Primary,
    DoubleClick,
    ContextMenu,
    Toggle,
    Select,
    Expand,
}

impl ActivateIntent {
    /// The transport code (manifest order, append-only).
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            ActivateIntent::Primary => 0,
            ActivateIntent::DoubleClick => 1,
            ActivateIntent::ContextMenu => 2,
            ActivateIntent::Toggle => 3,
            ActivateIntent::Select => 4,
            ActivateIntent::Expand => 5,
        }
    }

    /// From the transport code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<ActivateIntent> {
        Some(match code {
            0 => ActivateIntent::Primary,
            1 => ActivateIntent::DoubleClick,
            2 => ActivateIntent::ContextMenu,
            3 => ActivateIntent::Toggle,
            4 => ActivateIntent::Select,
            5 => ActivateIntent::Expand,
            _ => return None,
        })
    }

    /// The engine-native action class this intent prefers at the L0 rung.
    #[must_use]
    pub const fn action_class(self) -> ActionClass {
        match self {
            ActivateIntent::Primary | ActivateIntent::DoubleClick => ActionClass::Click,
            ActivateIntent::ContextMenu => ActionClass::ShowContextMenu,
            ActivateIntent::Toggle => ActionClass::Toggle,
            ActivateIntent::Select => ActionClass::Select,
            ActivateIntent::Expand => ActionClass::Expand,
        }
    }
}

/// The observable condition verified after an activation step.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum VerifyKind {
    State,
    Children,
    FocusOrWindow,
    Any,
}

impl VerifyKind {
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            VerifyKind::State => 0,
            VerifyKind::Children => 1,
            VerifyKind::FocusOrWindow => 2,
            VerifyKind::Any => 3,
        }
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<VerifyKind> {
        Some(match code {
            0 => VerifyKind::State,
            1 => VerifyKind::Children,
            2 => VerifyKind::FocusOrWindow,
            3 => VerifyKind::Any,
            _ => return None,
        })
    }
}

/// An explicit verification window of an `activate` step.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct VerifySpec {
    pub kind: VerifyKind,
    /// 50..=1500 ms.
    pub within_ms: u16,
}

/// An `activate` step (ADR-0040 §2.2): semantic activation through the source ladder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VActActivate {
    pub target: VActTarget,
    pub intent: ActivateIntent,
    pub verify: Option<VerifySpec>,
    /// The plugin holds the `web-events` grant for L1 bridge dispatch (ADR-0040 §2.5).
    pub web_events: bool,
}

/// One step of the closed effect set (ADR-0028 §2.3, ADR-0032 §4, ADR-0040 §2.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VActStep {
    Invoke(VActTarget, ActionClass),
    Focus(VActTarget),
    ScrollIntoView(VActTarget),
    Pointer(VActPointer),
    Hover(VActHover),
    Keys(Vec<VActChord>),
    Await(VActAwait),
    Cursor(VActTarget),
    Activate(VActActivate),
}

impl VActStep {
    /// The step kind code of the audit line (`steps=<kinds>`).
    #[must_use]
    pub const fn code(&self) -> u8 {
        match self {
            VActStep::Invoke(..) => 0,
            VActStep::Focus(_) => 1,
            VActStep::ScrollIntoView(_) => 2,
            VActStep::Pointer(_) => 3,
            VActStep::Hover(_) => 4,
            VActStep::Keys(_) => 5,
            VActStep::Await(_) => 6,
            VActStep::Cursor(_) => 7,
            VActStep::Activate(_) => 8,
        }
    }

    /// True when the step needs the pointer service (helper pointer capability).
    #[must_use]
    pub const fn needs_pointer(&self) -> bool {
        matches!(self, VActStep::Pointer(_) | VActStep::Hover(_))
    }

    /// True when the step needs the key injector.
    #[must_use]
    pub const fn needs_keys(&self) -> bool {
        matches!(self, VActStep::Keys(_))
    }
}

/// How an action is presented.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShowAs {
    Attached,
    /// Additionally a virtual button (first-party only; degrades to `Attached` otherwise).
    Button,
    /// Additionally a virtual checkable leaf (first-party only; Toggle/Select
    /// non-destructive only; degrades to `Attached` otherwise).
    Checkbox,
}

impl ShowAs {
    /// True for a virtual button or checkable leaf.
    #[must_use]
    pub const fn is_synthetic(self) -> bool {
        matches!(self, ShowAs::Button | ShowAs::Checkbox)
    }
}

/// One declared virtual action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VAction {
    /// Owner/provenance.
    pub owner: VActOwner,
    /// Owner-local id, unique per host node.
    pub id: u16,
    /// Resolved label text (the owner's catalog, UI language at resolution time).
    pub label: Arc<str>,
    /// Registry kind.
    pub kind: VActKind,
    /// Enter candidate in browse mode (first-party only, never destructive, at most one).
    pub primary: bool,
    /// Presentation.
    pub show: ShowAs,
    /// Plan steps (1..=64).
    pub steps: SmallVec<[VActStep; 4]>,
    /// Revision token of the admitting call (VS-4: validation refuses a changed action).
    pub basis: u64,
}

impl VAction {
    /// True when the action is first-party (T2).
    #[must_use]
    pub fn first_party(&self) -> bool {
        self.owner.first_party && !self.owner.tainted
    }

    /// True when the plan uses a capability that is absent: pointer service or key injection.
    #[must_use]
    pub fn available(&self, pointer: bool, keys: bool) -> bool {
        self.steps
            .iter()
            .all(|s| (!s.needs_pointer() || pointer) && (!s.needs_keys() || keys))
    }

    /// True when the action needs the pointer service.
    #[must_use]
    pub fn needs_pointer(&self) -> bool {
        self.steps.iter().any(VActStep::needs_pointer)
    }

    /// True when the action needs the key injector.
    #[must_use]
    pub fn needs_keys(&self) -> bool {
        self.steps.iter().any(VActStep::needs_keys)
    }

    /// The audit `kind=<code>`.
    #[must_use]
    pub const fn kind_code(&self) -> u8 {
        self.kind.code()
    }
}

/// A manifest selector definition carried with the actions that use it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VSelector {
    /// Owning plugin id: selectors are owner-scoped, never resolved across owners (SF-4).
    pub owner: Arc<str>,
    pub id: u16,
    pub tag: Option<Arc<str>>,
    pub class: Option<Arc<str>>,
    pub aria_role: Option<Arc<str>>,
}

impl VSelector {
    /// True when observed attributes satisfy every condition.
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

/// The virtual actions of one host node.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VActs {
    /// Offered actions (at most eight per owner; the admission enforces the per-node bound).
    pub actions: Vec<VAction>,
    /// Manifest selectors used by `SubMatch` and `Await` steps of these actions.
    pub selectors: Vec<VSelector>,
}

impl VActs {
    /// True when no action is attached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// At least one action whose plan has every capability it needs.
    #[must_use]
    pub fn has_available(&self, pointer: bool, keys: bool) -> bool {
        self.actions.iter().any(|a| a.available(pointer, keys))
    }

    /// The first-party primary action (Enter rule VA-P1), if any.
    #[must_use]
    pub fn primary(&self) -> Option<&VAction> {
        self.actions
            .iter()
            .find(|a| a.primary && a.first_party() && !a.kind.is_destructive())
    }

    /// The selector with this id owned by `owner` (owner-scoped: never another plugin's).
    #[must_use]
    pub fn selector(&self, owner: &str, id: u16) -> Option<&VSelector> {
        self.selectors
            .iter()
            .find(|s| s.id == id && &*s.owner == owner)
    }

    /// Drop actions and selectors that refer to nothing; keep the order.
    pub fn retain_actions(&mut self, mut keep: impl FnMut(&VAction) -> bool) {
        self.actions.retain(|a| keep(a));
        if self.actions.is_empty() {
            self.selectors.clear();
        }
    }
}

/// A key space for virtual nodes (ADR-0028 §2.2): owner slot, host, action id.
///
/// The value is a neutral packed identity (`u64`), never a source node; the core never sends it
/// to a connector (VA-6).
#[must_use]
pub fn virtual_node_key(owner: u32, host: u64, id: u16) -> u64 {
    // 16 bits owner, 16 bits action id, 32 bits host hash: a packed identity only.
    let h = host ^ (host >> 32);
    (u64::from(owner & 0xffff) << 48) | (u64::from(id) << 32) | (h & 0xffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_codes_round_trip_and_destructive_is_64_plus() {
        for c in [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 64, 65, 66, 67, 68] {
            assert_eq!(VActKind::from_code(c).code(), c);
            assert_eq!(VActKind::from_code(c).is_destructive(), c >= 64);
        }
        assert_eq!(VActKind::from_code(200).code(), 200);
        assert!(VActKind::from_code(200).is_destructive());
        assert_eq!(VActKind::from_code(12).code(), 12);
        assert!(!VActKind::from_code(12).is_destructive());
        assert_eq!(VActKind::from_code(69).code(), 69);
        assert!(VActKind::from_code(69).is_destructive());
    }

    #[test]
    fn activate_and_show_codes_round_trip() {
        for (code, intent, class) in [
            (0, ActivateIntent::Primary, ActionClass::Click),
            (1, ActivateIntent::DoubleClick, ActionClass::Click),
            (2, ActivateIntent::ContextMenu, ActionClass::ShowContextMenu),
            (3, ActivateIntent::Toggle, ActionClass::Toggle),
            (4, ActivateIntent::Select, ActionClass::Select),
            (5, ActivateIntent::Expand, ActionClass::Expand),
        ] {
            assert_eq!(intent.code(), code);
            assert_eq!(ActivateIntent::from_code(code), Some(intent));
            assert_eq!(intent.action_class(), class);
        }
        assert_eq!(ActivateIntent::from_code(6), None);
        assert_eq!(ActivateIntent::from_code(255), None);
        for (code, kind) in [
            (0, VerifyKind::State),
            (1, VerifyKind::Children),
            (2, VerifyKind::FocusOrWindow),
            (3, VerifyKind::Any),
        ] {
            assert_eq!(kind.code(), code);
            assert_eq!(VerifyKind::from_code(code), Some(kind));
        }
        assert_eq!(VerifyKind::from_code(4), None);
        let step = VActStep::Activate(VActActivate {
            target: VActTarget::Host,
            intent: ActivateIntent::Toggle,
            verify: Some(VerifySpec {
                kind: VerifyKind::State,
                within_ms: 300,
            }),
            web_events: true,
        });
        assert_eq!(step.code(), 8);
        assert!(!step.needs_pointer());
        assert!(!step.needs_keys());
        assert!(ShowAs::Checkbox.is_synthetic());
        assert!(ShowAs::Button.is_synthetic());
        assert!(!ShowAs::Attached.is_synthetic());
    }

    #[test]
    fn primary_is_first_party_non_destructive_only() {
        let owner = |first_party, tainted| VActOwner {
            id: Arc::from("a.b"),
            name: Arc::from("A"),
            first_party,
            tainted,
        };
        let act = |owner: VActOwner, kind, primary| VAction {
            owner,
            id: 1,
            label: Arc::from("Reply"),
            kind,
            primary,
            show: ShowAs::Attached,
            steps: smallvec::smallvec![VActStep::Cursor(VActTarget::Host)],
            basis: 1,
        };
        let ok = VActs {
            actions: vec![act(owner(true, false), VActKind::Reply, true)],
            selectors: Vec::new(),
        };
        assert!(ok.primary().is_some());
        let third = VActs {
            actions: vec![act(owner(false, false), VActKind::Reply, true)],
            selectors: Vec::new(),
        };
        assert!(third.primary().is_none());
        let danger = VActs {
            actions: vec![act(owner(true, false), VActKind::Delete, true)],
            selectors: Vec::new(),
        };
        assert!(danger.primary().is_none());
    }

    #[test]
    fn availability_reflects_capabilities() {
        let a = VAction {
            owner: VActOwner {
                id: Arc::from("a.b"),
                name: Arc::from("A"),
                first_party: true,
                tainted: false,
            },
            id: 1,
            label: Arc::from("Menu"),
            kind: VActKind::OpenMenu,
            primary: true,
            show: ShowAs::Attached,
            steps: smallvec::smallvec![VActStep::Pointer(VActPointer {
                target: VActTarget::Host,
                button: VActButton::Right,
                clicks: 1,
                aim: VActAim::Centre,
            })],
            basis: 1,
        };
        assert!(!a.available(false, true));
        assert!(a.available(true, false));
        let acts = VActs {
            actions: vec![a],
            selectors: Vec::new(),
        };
        assert!(!acts.has_available(false, true));
        assert!(acts.has_available(true, false));
    }
}
