// SPDX-License-Identifier: GPL-3.0-or-later
//! `AtspiDocSource`: the `DocSource` that feeds one browser document into the mirror.
//!
//! Life cycle: build (block fetch, [`crate::fetch`]) -> live (events -> dirty set -> settle ->
//! plan -> refetch only what changed -> deltas) -> detached. Every IPC call carries a deadline
//! (ADR-0001 D-4) and a hung browser only stalls this actor's own loop; the sink never blocks
//! (SL-1).
//!
//! Contract notes for the consumer (`gorca-doc`), also recorded in the web-prep report:
//!
//! * The first batch is `Reset`, chunked `Upsert`s in DFS order, then every `Children` list.
//! * Incremental batches are `Upsert`s (parents before children), complete `Children` lists, then
//!   `Removed` for subtrees that continue nowhere. A node that the page re-created keeps its
//!   `SrcNodeId` (identity variant C), so the mirror sees an in-place `Upsert`, not remove + add.
//! * `Upsert` replaces `text` wholesale. With the text tier disabled (`TextPolicy::None`) `text`
//!   is always `None` and text is only delivered through `DocRequest::Text`.
//! * `Settled` is not emitted: the doc actor infers settle (ADR-0003 9.3).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gorca_dbus::DbusError;
use gorca_doc_source_api::{
    ActionCaps, ActivationBridge, ActivationFailure, Activity, BridgeActivate, BridgeAncestor,
    BridgeDescriptor, BridgeError, BridgeErrorCode, BridgePhase, BridgeState, DeltaSink, DocAction,
    DocEvent, DocRequest, DocSource, DocSourceCtx, JoinKeyCaps, RepairReport, SourceCaps,
    SourceError, SourceKind, web_attrs,
};
use gorca_model::{
    ActionClass, ActivateIntent, Activation, ActivationOutcome, AppId, DocDelta, DocHint, LocalId,
    NodeEvent, NodeKey, PropMask, Role, SrcNode, SrcNodeId, TextEdit, TextUnit, WebEngine,
};
use gorca_rt::{BoxFuture, Deadline, mpsc};
use smallvec::SmallVec;

use crate::events::{AtspiEvent, Dirty, DirtySet, EventKind, SettlePolicy};
use crate::factory::PathResolver;
use crate::fetch::{
    FetchError, FetchOpts, FetchTimings, FetchedDoc, PathTable, TextPolicy, fetch_document,
    fetch_first_block, fetch_forest,
};
use crate::identity::{IdentityMap, MatchStats, SibInfo, Sig, WebFacts};
use crate::p2p::AppConn;
use crate::privacy::{self, Detection};
use crate::roles;
use crate::runs::RunLayer;
use crate::wake;
use crate::wire::{self, AttrInterner, PathKey};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const TEXT: &str = "org.a11y.atspi.Text";
const COMPONENT: &str = "org.a11y.atspi.Component";
/// Frames woken per document, polls of one frame and the gap between them.
const WAKE_FRAMES_MAX: usize = 12;
const ACTION: &str = "org.a11y.atspi.Action";

/// Action names that fulfil an `ActionClass`, in priority order (AT-SPI `Action.GetName(i)`).
/// Gecko names links `jump`, buttons `press`, click owners `click` and their descendants
/// `clickAncestor`; Blink names blocks `activate`. The context-menu names are MO-5b's.
fn class_action_names(class: ActionClass) -> &'static [&'static str] {
    match class {
        ActionClass::Click => &[
            "click",
            "press",
            "jump",
            "open",
            "activate",
            "clickAncestor",
        ],
        ActionClass::Press => &["press", "click", "activate"],
        ActionClass::Activate => &["activate", "click", "press", "jump", "open"],
        ActionClass::Open => &["open", "jump", "activate", "click", "press"],
        ActionClass::ShowContextMenu => &["show-context-menu", "menu", "context-menu"],
        ActionClass::Expand => &["expand", "show-menu", "open", "activate", "click"],
        ActionClass::Toggle => &["toggle", "check", "uncheck", "click", "press", "activate"],
        ActionClass::Select => &["select", "click", "press", "activate"],
        ActionClass::Focus => &["focus"],
        ActionClass::Unknown => &[],
    }
}

#[derive(Clone, Debug)]
pub struct SourceConfig {
    pub fetch: FetchOpts,
    pub settle: SettlePolicy,
    pub text_unit: TextUnit,
    /// More distinct dirty nodes than this in one burst: re-fetch the whole document instead of
    /// planning per node (ADR-0003 9.5 overload).
    pub resync_threshold: usize,
    /// Chunk size of the initial `Upsert`s.
    pub chunk: usize,
    pub nav_id: u64,
    /// Deadline for one `GetChildren` / property read during updates (Prefetch class).
    pub call_timeout: Duration,
    /// Use DOM ids as the IL-2 rung. Off only for the identity ablation in the benchmark.
    pub use_dom_id: bool,
    /// Viewport-first build (ADR-0003 section 8): push the top of the document, at least this many
    /// nodes, as soon as they are complete, then the rest. 0 disables it.
    pub first_nodes: usize,
    /// Split container text into run leaves (TX-1, FT-2). Needs `fetch.text == All` to do
    /// anything; off for the B-6 harness, which compares against raw fetches.
    pub runs: bool,
    /// What this engine's AT-SPI tree needs on top of the generic build (data from the
    /// connector's quirk table, never decided here from a name).
    pub quirks: EngineQuirks,
    /// Read the document URL (`Document.GetAttributes`) and report it as a `RouteChanged` hint.
    /// Only when some loaded plugin matches on URLs: otherwise the round trip is never made.
    /// The read runs beside the build and **never delays the first block**: the hint follows as
    /// a batch of its own when the answer arrives (and after every later `Reset`).
    pub report_url: bool,
    /// Events that did not fit while dormant, after which a wake rebuilds from scratch anyway.
    pub dormant_marks: usize,
    /// ADR-0002 X-10: which browser engine's private/incognito window markers to look for on
    /// the top-level window frame. `WebEngine::None` disables the probe (non-factory sources).
    pub privacy: WebEngine,
}

/// The hypertext range Gecko takes for `sp` (Firefox 153 ESR, measured): an end offset that names
/// an embedded hypertext child includes it, so a range that ends on such a child names the child
/// (`end - 1`), and a range that ends right before one leaves out its white space (`end - 1`) or
/// takes the child along. An image is not hypertext: ending after it needs no adjustment.
pub(crate) fn gecko_range(sp: &gorca_model::SelSpan<SrcNodeId>) -> std::ops::Range<u32> {
    let end = sp.range.end;
    let end = if (sp.end_on_child || (sp.child_follows && sp.trim_ws)) && end > sp.range.start {
        end - 1
    } else {
        end
    };
    sp.range.start..end
}

/// Engine quirks of the tree the source reads (Blink today). A quirk table: one flag per quirk.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EngineQuirks {
    /// Chromium reorders keyed lists without an event (`SourceCaps::silent_reorders`).
    pub silent_reorders: bool,
    /// Blink: `static` children repeat the text the parent's hypertext already holds (connector
    /// quirk row `Toolkit::text_leaf_children_repeat_parent_text`), so the run layer drops them.
    pub static_leaves_repeat_text: bool,
    /// Blink renders (and so serializes) a cross-process iframe only while it intersects the
    /// viewport: an `internal frame` that is empty and not showing has its content as soon as it
    /// is scrolled into view. The source scrolls each such frame into view once, then back
    /// (`docs/reports/m9-impl.md`, iframes).
    pub wake_offscreen_frames: bool,
    /// Blink keeps a single selection range and reads a selection end offset as exclusive
    /// (Gecko adds ranges and ends after an embedded child that the offset names).
    pub selection_single_exclusive: bool,
}

impl EngineQuirks {
    /// Every Blink quirk on, none otherwise.
    pub fn blink(on: bool) -> Self {
        Self {
            silent_reorders: on,
            static_leaves_repeat_text: on,
            wake_offscreen_frames: on,
            selection_single_exclusive: on,
        }
    }
}

impl SourceConfig {
    /// The browse-mode configuration (browse design FT-1): text tier on, runs on.
    pub fn browse(text_unit: TextUnit, chromium: bool) -> Self {
        Self {
            fetch: FetchOpts {
                text: TextPolicy::All,
                ..FetchOpts::default()
            },
            text_unit,
            runs: true,
            quirks: EngineQuirks::blink(chromium),
            report_url: false,
            ..Self::default()
        }
    }
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            fetch: FetchOpts::default(),
            settle: SettlePolicy::default(),
            text_unit: TextUnit::Utf16Bom,
            resync_threshold: 400,
            chunk: 2048,
            nav_id: 1,
            call_timeout: Duration::from_millis(300),
            use_dom_id: true,
            first_nodes: 400,
            runs: false,
            quirks: EngineQuirks::default(),
            report_url: false,
            dormant_marks: 100_000,
            privacy: WebEngine::None,
        }
    }
}

/// What one processed burst cost and did, for the B-6 harness (WM-4, M-13).
#[derive(Clone, Debug)]
pub struct UpdateRecord {
    pub events: u32,
    pub dirty_nodes: usize,
    pub first_event: Option<Instant>,
    pub last_event: Option<Instant>,
    pub planned_at: Instant,
    pub pushed_at: Instant,
    pub parents_refreshed: u32,
    pub props_refreshed: u32,
    pub nodes_fetched: usize,
    pub deltas: usize,
    pub stats: MatchStats,
    pub resync: bool,
    pub rewrite: bool,
    /// Why a rewrite was declared (parent id, changed siblings, first old/new signature).
    pub rewrite_note: Option<String>,
    pub errors: u32,
}

#[derive(Debug, Default)]
struct MetricsInner {
    build: Option<FetchTimings>,
    build_nodes: usize,
    first_block: Option<(Duration, usize)>,
    updates: Vec<UpdateRecord>,
}

/// Shared handle to the source's measurements.
#[derive(Clone, Debug, Default)]
pub struct SourceMetrics {
    inner: Arc<Mutex<MetricsInner>>,
}

impl SourceMetrics {
    pub fn build(&self) -> Option<(FetchTimings, usize)> {
        let g = self.inner.lock().ok()?;
        g.build.clone().map(|b| (b, g.build_nodes))
    }

    pub fn updates(&self) -> Vec<UpdateRecord> {
        self.inner
            .lock()
            .map(|g| g.updates.clone())
            .unwrap_or_default()
    }

    /// Time from attach to the first pushed block (the top of the document, speakable) and its size.
    pub fn first_block(&self) -> Option<(Duration, usize)> {
        self.inner.lock().ok().and_then(|g| g.first_block)
    }

    fn set_first_block(&self, d: Duration, nodes: usize) {
        if let Ok(mut g) = self.inner.lock() {
            g.first_block = Some((d, nodes));
        }
    }

    fn set_build(&self, t: FetchTimings, nodes: usize) {
        if let Ok(mut g) = self.inner.lock() {
            g.build = Some(t);
            g.build_nodes = nodes;
        }
    }

    fn push(&self, r: UpdateRecord) {
        if let Ok(mut g) = self.inner.lock()
            && g.updates.len() < 100_000
        {
            g.updates.push(r);
        }
    }
}

pub struct AtspiDocSource {
    app: Arc<AppConn>,
    root_path: String,
    interner: Arc<AttrInterner>,
    config: SourceConfig,
    events: mpsc::Receiver<AtspiEvent>,
    metrics: SourceMetrics,
    /// The engine's fusion tables for the document actor (`None`: no fused semantics).
    fuse: Option<gorca_doc_source_api::FuseSetup>,
    /// Connector path-table bridge for `Locate` (M-1).
    path_bridge: Option<PathBridge>,
    /// Optional first-party Web Bridge port (ADR-0040 W-2); `None` means L0 + geometry pointer.
    bridge: Option<Arc<dyn ActivationBridge>>,
}

struct PathBridge {
    app: AppId,
    resolver: Arc<dyn PathResolver>,
}

impl std::fmt::Debug for PathBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathBridge")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for AtspiDocSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtspiDocSource")
            .field("root_path", &self.root_path)
            .finish_non_exhaustive()
    }
}

impl AtspiDocSource {
    /// `events` is fed by whoever owns the bus ingress (the connector) or, in the B-6 harness,
    /// by [`crate::bus::subscribe`].
    pub fn new(
        app: Arc<AppConn>,
        root_path: String,
        config: SourceConfig,
        events: mpsc::Receiver<AtspiEvent>,
    ) -> (Self, SourceMetrics) {
        let metrics = SourceMetrics::default();
        (
            Self {
                app,
                root_path,
                interner: Arc::new(AttrInterner::default()),
                config,
                events,
                metrics: metrics.clone(),
                fuse: None,
                path_bridge: None,
                bridge: None,
            },
            metrics,
        )
    }

    /// Hand the document actor the engine's fusion tables (chosen by `norm::fuse_setup`).
    #[must_use]
    pub fn with_fuse_setup(mut self, setup: Option<gorca_doc_source_api::FuseSetup>) -> Self {
        self.fuse = setup;
        self
    }

    /// Hand the source an optional Web Bridge port (ADR-0040 W-2). Without one `activate` runs
    /// the engine rung and falls back to the existing geometry pointer.
    #[must_use]
    pub fn with_activation_bridge(mut self, bridge: Arc<dyn ActivationBridge>) -> Self {
        self.bridge = Some(bridge);
        self
    }

    /// Hand fetched node paths to the connector's reverse table so `Locate` resolves the joined
    /// document keys (factory sources; tests and tools without a connector leave it unset).
    #[must_use]
    pub fn with_path_bridge(mut self, app: AppId, resolver: Arc<dyn PathResolver>) -> Self {
        self.path_bridge = Some(PathBridge { app, resolver });
        self
    }

    pub fn interner(&self) -> Arc<AttrInterner> {
        Arc::clone(&self.interner)
    }

    /// Share the attribute interner of the application (keys must agree across its documents).
    #[must_use]
    pub fn with_interner(mut self, interner: Arc<AttrInterner>) -> Self {
        self.interner = interner;
        self
    }
}

impl DocSource for AtspiDocSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Atspi
    }

    fn caps(&self) -> SourceCaps {
        SourceCaps {
            bulk_snapshot: true,
            push_deltas: true,
            settled_markers: true,
            text_unit: self.config.text_unit,
            actions: ActionCaps::FOCUS
                | ActionCaps::CLICK
                | ActionCaps::SCROLL_INTO_VIEW
                | ActionCaps::SET_CARET
                | ActionCaps::SET_SELECTION
                | ActionCaps::ACTIVATE,
            activation: gorca_doc_source_api::ActivationCaps::ENGINE_ACTIONS
                | if self.bridge.is_some() {
                    gorca_doc_source_api::ActivationCaps::EVENT_DISPATCH
                } else {
                    gorca_doc_source_api::ActivationCaps::empty()
                },
            bridge: self
                .bridge
                .as_ref()
                .map_or(gorca_doc_source_api::BridgeState::Absent, |b| b.state()),
            // The object path validated by a DOM id and a signature is the heuristic key.
            join_keys: JoinKeyCaps::EXACT | JoinKeyCaps::HEURISTIC,
            silent_reorders: self.config.quirks.silent_reorders,
        }
    }

    fn attach(self: Box<Self>, ctx: DocSourceCtx) -> BoxFuture<'static, Result<(), SourceError>> {
        Box::pin(async move { (*self).run(ctx).await })
    }

    fn fuse_setup(&self) -> Option<gorca_doc_source_api::FuseSetup> {
        self.fuse.clone()
    }
}

/// Strict `scheme://host[:port]` origin from the document URL; non-http(s) or credentials fail
/// closed (no bridge rung).
fn origin_of_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') || authority.contains('\0') {
        return None;
    }
    let origin = format!("{scheme}://{authority}");
    (origin.len() <= 256).then_some(origin)
}

fn valid_tag(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_class(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'-')
}

/// Build a bridge structural descriptor from allowed web facts; any fact the protocol cannot
/// carry faithfully fails closed (`None`), never guessed.
fn bridge_descriptor(
    live: &Live,
    node: SrcNodeId,
    bridge: &dyn ActivationBridge,
) -> Option<BridgeDescriptor> {
    let facts = live.ident.web_facts(node)?;
    let tag = facts.tag.as_deref().filter(|t| valid_tag(t))?;
    let mut classes: SmallVec<[Arc<str>; 4]> = SmallVec::new();
    for c in &facts.classes {
        if !valid_class(c) {
            return None;
        }
        if !classes.iter().any(|x| x == c) {
            classes.push(Arc::clone(c));
        }
    }
    classes.sort_unstable();
    let id = match facts.id.as_deref() {
        None => Arc::<str>::from(""),
        Some(i) if i.len() <= 256 && !i.contains('\0') => Arc::<str>::from(i),
        Some(_) => return None,
    };
    let role = match facts.role.as_deref() {
        None => Arc::<str>::from(""),
        Some(r) if r.len() <= 32 && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') => {
            Arc::<str>::from(r)
        }
        Some(_) => return None,
    };
    let mut ancestors: SmallVec<[BridgeAncestor; 4]> = SmallVec::new();
    let mut cur = live.ident.parent_of(node);
    while let Some(p) = cur {
        if ancestors.len() == 4 {
            break;
        }
        let Some(pf) = live.ident.web_facts(p) else {
            break;
        };
        let Some(ptag) = pf.tag.as_deref().filter(|t| valid_tag(t)) else {
            break;
        };
        let mut pclasses: SmallVec<[Arc<str>; 4]> = SmallVec::new();
        for c in &pf.classes {
            if !valid_class(c) {
                return None;
            }
            if !pclasses.iter().any(|x| x == c) {
                pclasses.push(Arc::clone(c));
            }
        }
        pclasses.sort_unstable();
        let pid = match pf.id.as_deref() {
            None => Arc::<str>::from(""),
            Some(i) if i.len() <= 256 && !i.contains('\0') => Arc::<str>::from(i),
            Some(_) => return None,
        };
        ancestors.push(BridgeAncestor {
            tag: Arc::<str>::from(ptag),
            id: pid,
            classes: pclasses,
        });
        cur = live.ident.parent_of(p);
    }
    let sibling_index = match live.ident.parent_of(node) {
        None => 0u32,
        Some(parent) => {
            let mut idx = 0u32;
            let mut found = false;
            for c in live.ident.children_of(parent).unwrap_or_default() {
                if *c == node {
                    found = true;
                    break;
                }
                if live
                    .ident
                    .web_facts(*c)
                    .and_then(|f| f.tag.as_deref())
                    .is_some_and(valid_tag)
                {
                    idx = idx.saturating_add(1);
                }
            }
            if !found {
                return None;
            }
            idx
        }
    };
    let name_hash = if facts.explicit_name {
        facts
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .and_then(|n| bridge.name_hash(n))
            .unwrap_or_else(|| Arc::<str>::from(""))
    } else {
        Arc::<str>::from("")
    };
    Some(BridgeDescriptor {
        tag: Arc::<str>::from(tag),
        id,
        classes,
        role,
        ancestors,
        sibling_index,
        name_hash,
    })
}

fn map_bridge_error(e: BridgeError) -> ActivationFailure {
    if e.allows_pointer_fallback() {
        return ActivationFailure::NoMechanism;
    }
    match (e.phase, e.code) {
        (_, BridgeErrorCode::Secret | BridgeErrorCode::Private) => ActivationFailure::Secret,
        (
            _,
            BridgeErrorCode::Changed
            | BridgeErrorCode::Stale
            | BridgeErrorCode::BadHandle
            | BridgeErrorCode::BadDescriptor
            | BridgeErrorCode::BadRecipe
            | BridgeErrorCode::BadIntent
            | BridgeErrorCode::OriginMismatch
            | BridgeErrorCode::Disabled
            | BridgeErrorCode::Inert
            | BridgeErrorCode::AriaHidden
            | BridgeErrorCode::NotVisible
            | BridgeErrorCode::NotFound
            | BridgeErrorCode::Ambiguous,
        ) => ActivationFailure::Changed,
        (_, BridgeErrorCode::Covered) => ActivationFailure::Covered,
        (_, BridgeErrorCode::Timeout) => ActivationFailure::Timeout,
        (_, BridgeErrorCode::Busy | BridgeErrorCode::RateLimited) => ActivationFailure::Busy,
        (BridgePhase::PreDispatch, _) => ActivationFailure::NoMechanism,
        (
            _,
            BridgeErrorCode::VersionMismatch
            | BridgeErrorCode::Malformed
            | BridgeErrorCode::FrameTooLarge
            | BridgeErrorCode::Internal,
        )
        | (BridgePhase::Dispatched, _) => ActivationFailure::Unavailable,
    }
}

fn map_dbus(e: &DbusError) -> SourceError {
    match e {
        DbusError::Timeout => SourceError::Timeout,
        DbusError::Zbus(z) => SourceError::Protocol(z.to_string()),
    }
}

/// Like [`map_dbus`] for a call that targets one object: a bus error that says the object does
/// not exist (the browser released it, the page replaced the node) is `Gone`, which the caller
/// may answer by re-resolving the node.
/// `ATSPI_SCROLL_ANYWHERE`: scroll the least that brings the object into view (a cursor that is
/// already visible does not move the page; `TOP_LEFT` would pin every line to the top edge).
const SCROLL_ANYWHERE: u32 = 6;

fn map_target_err(e: &DbusError) -> SourceError {
    if let DbusError::Zbus(z) = e {
        let text = z.to_string();
        if text.contains("UnknownObject")
            || text.contains("Defunct")
            || text.contains("NoSuchObject")
        {
            return SourceError::Gone;
        }
    }
    map_dbus(e)
}

fn map_fetch(e: &FetchError) -> SourceError {
    match e {
        FetchError::Dbus(d) => map_dbus(d),
        FetchError::Deadline(_) => SourceError::Timeout,
        FetchError::Wire(_) | FetchError::Shape(_) | FetchError::BadRoot => {
            SourceError::Protocol(e.to_string())
        }
    }
}

/// `(raw role, raw state bits, name, attributes)` of one object.
///
/// The last element is the `aria-errormessage` target the error text came from, if any.
type ReadTuple = (
    u32,
    u64,
    Option<Arc<str>>,
    Vec<(String, String)>,
    Option<String>,
);

/// How many children of `parent` have exactly this signature (role, tag, name).
fn twin_count(live: &Live, parent: SrcNodeId, sig: &crate::identity::Sig) -> usize {
    live.ident.children_of(parent).map_or(0, |kids| {
        kids.iter()
            .filter(|k| live.ident.info_of(**k).is_some_and(|i| i.sig == *sig))
            .count()
    })
}

/// How many ancestors an action whose target is gone refreshes at most.
const REFRESH_LEVELS: usize = 4;

/// Error texts one re-read batch fetches (a toggle storm over hundreds of invalid fields must
/// not turn into hundreds of relation round trips; a focused field reads its own on focus).
const MAX_REREAD_ERROR_TEXTS: usize = 16;

/// Re-read role, state, name, attributes and description of one object (five pipelined calls),
/// plus the error message of an invalid control (M8b).
async fn read_node_raw(
    app: &AppConn,
    path: &str,
    dl: Deadline,
    quirks: crate::extras::WebQuirks,
    actions: bool,
    error_budget: &std::sync::atomic::AtomicUsize,
) -> Option<ReadTuple> {
    let lane = app.next_lane();
    let role = app.call(lane, dl, path, ACCESSIBLE, "GetRole", &());
    let state = app.call(lane + 1, dl, path, ACCESSIBLE, "GetState", &());
    let name = app.call(lane + 2, dl, path, PROPERTIES, "Get", &(ACCESSIBLE, "Name"));
    let attrs = app.call(lane + 3, dl, path, ACCESSIBLE, "GetAttributes", &());
    let desc = crate::extras::description(app, path, dl);
    let (role, state, name, attrs, desc) = tokio::join!(role, state, name, attrs, desc);
    let role = wire::parse_u32(role.ok()?.body().data().bytes()).ok()?;
    let state = wire::parse_state(state.ok()?.body().data().bytes()).ok()?;
    let name = name
        .ok()
        .and_then(|m| {
            wire::parse_variant_string(m.body().data().bytes())
                .ok()
                .map(str::to_owned)
        })
        .filter(|s| !s.is_empty())
        .map(|s| Arc::<str>::from(s.as_str()));
    let mut attrs = attrs
        .ok()
        .and_then(|m| wire::parse_string_map(m.body().data().bytes()).ok())
        .unwrap_or_default();
    for (_, v) in &mut attrs {
        gorca_doc_source_api::limits::clip_text(
            v,
            gorca_doc_source_api::limits::MAX_ATTR_VALUE_BYTES,
        );
    }
    if let Some(d) = desc {
        attrs.push(("description".to_owned(), d.to_string()));
    }
    // The optional reads of the full fetch, for the roles that take part: the default action of
    // a node that can own a click handler (unknown when the call did not finish, which is not
    // "no action") and whether an editing host lies above an editable, focusable block.
    // A paragraph or a heading is read here too (a probe re-reads the ones ahead of the cursor):
    // its answer replaces the build's `lazy`, so "none" is written down, not left unknown.
    let lazy = roles::is_lazy_action(role);
    if actions && (roles::wants_action(role) || lazy) {
        let none = || {
            lazy.then(|| {
                (
                    "default-action".to_owned(),
                    web_attrs::ACTION_NONE.to_owned(),
                )
            })
        };
        match app
            .call(app.next_lane(), dl, path, ACTION, "GetName", &(0i32,))
            .await
        {
            Ok(m) => match wire::parse_string(m.body().data().bytes()) {
                Ok("") => attrs.extend(none()),
                Ok(a) => attrs.push(("default-action".to_owned(), a.to_owned())),
                Err(_) => attrs.push((
                    "default-action".to_owned(),
                    web_attrs::ACTION_UNREAD.to_owned(),
                )),
            },
            Err(e) if crate::fetch::is_unknown(&e) => attrs.push((
                "default-action".to_owned(),
                web_attrs::ACTION_UNREAD.to_owned(),
            )),
            Err(_) => attrs.extend(none()),
        }
    }
    let editable_focusable =
        (1u64 << roles::state_bit::EDITABLE) | (1u64 << roles::state_bit::FOCUSABLE);
    if actions
        && roles::is_host_candidate(role)
        && state & editable_focusable == editable_focusable
        && crate::fetch::parent_is_editable(app, app.next_lane(), path, dl).await
    {
        attrs.push(("editable-inside".to_owned(), "true".to_owned()));
    }
    let invalid = state & (1u64 << roles::state_bit::INVALID_ENTRY) != 0;
    let mut target = None;
    if invalid
        && crate::extras::takes_error_text(roles::map_role(role))
        && error_budget.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < MAX_REREAD_ERROR_TEXTS
    {
        crate::extras::warm_relations(app, path, quirks, dl).await;
        if let Some((tp, t)) = crate::extras::error_text(app, path, dl).await {
            attrs.push(("error-text".to_owned(), t.to_string()));
            target = Some(tp);
        }
    }
    Some((role, state, name, attrs, target))
}

/// [`read_node_raw`] of many objects with a window of in-flight reads. A free function of owned
/// arguments, so a refresh can run it on a task of its own.
async fn read_many(
    app: Arc<AppConn>,
    targets: Vec<(SrcNodeId, String)>,
    timeout: Duration,
    quirks: crate::extras::WebQuirks,
    actions: bool,
) -> Vec<(SrcNodeId, Option<ReadTuple>)> {
    let targets = Arc::new(targets);
    let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let error_budget = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let workers = (app.lanes() * 4).min(targets.len()).max(1);
    let mut tasks = Vec::with_capacity(workers);
    for _ in 0..workers {
        let app = Arc::clone(&app);
        let targets = Arc::clone(&targets);
        let cursor = Arc::clone(&cursor);
        let error_budget = Arc::clone(&error_budget);
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::new();
            loop {
                let k = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((id, path)) = targets.get(k) else {
                    break;
                };
                let dl = Deadline(Instant::now() + timeout);
                out.push((
                    *id,
                    read_node_raw(&app, path, dl, quirks, actions, &error_budget).await,
                ));
            }
            out
        }));
    }
    let mut all = Vec::with_capacity(targets.len());
    for t in tasks {
        if let Ok(v) = t.await {
            all.extend(v);
        }
    }
    all
}

/// What a retry task read: the node, its re-read (`None`: the call failed) and its text when the
/// text tier is on.
type RetryRead = (SrcNodeId, Option<ReadTuple>, Option<Arc<str>>);

/// The URL of the document: `Document.GetAttributes` carries `DocURL` (Gecko) or `URI` (Blink).
/// One call under a one-second deadline (the first block waits for it, so the scope can open
/// before any node is fed); `None` when the engine does not say (the page then matches no
/// site-scoped plugin).
async fn fetch_doc_url(app: &AppConn, root: &str) -> Option<Arc<str>> {
    let dl = Deadline(Instant::now() + Duration::from_millis(1000));
    let lane = app.next_lane();
    let msg = app
        .call(
            lane,
            dl,
            root,
            "org.a11y.atspi.Document",
            "GetAttributes",
            &(),
        )
        .await
        .ok()?;
    let attrs = wire::parse_string_map(msg.body().data().bytes()).ok()?;
    let url = attrs
        .iter()
        .find(|(k, _)| k == "DocURL")
        .or_else(|| attrs.iter().find(|(k, _)| k == "URI"))
        .map(|(_, v)| v.as_str())
        .filter(|u| !u.is_empty() && u.len() <= 2048)?;
    Some(Arc::from(url))
}

/// Mutable per-document state of the running source.
#[allow(clippy::struct_excessive_bools)]
/// X-10 privacy classification of the current document (ADR-0040 §2.5: an unknown/private
/// context never reaches the bridge, not merely after a call).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum PrivacyStatus {
    /// The document has no web facts and no recognised browser engine: privacy gating does not
    /// apply (native applications; L0/L3 activation works normally).
    NotApplicable,
    Unknown,
    Normal,
    Private,
}

#[allow(clippy::struct_excessive_bools)]
struct Live {
    /// The rectangle request in flight (label inference); a newer one aborts it.
    extents_task: Option<tokio::task::JoinHandle<()>>,
    ident: IdentityMap,
    paths: PathTable,
    dirty: DirtySet,
    batch: u64,
    /// Consecutive failures to list the document root's children. The root object is gone when
    /// the page navigated (a new document accessible replaces it): the source detaches (IR-7)
    /// and the doc actor attaches a new one.
    root_errors: u32,
    root_key: Option<PathKey>,
    out: Pusher,
    /// Transport key of every object the source has seen, by the hash the drain computes.
    locals: HashMap<LocalId, PathKey>,
    activity: Activity,
    /// Empty frames found by the build (`wake_offscreen_frames`) and the nodes the wake takes
    /// its scroll reference from.
    wake: wake::WakePlan,
    /// The burst was too big to refresh piecemeal: the loop starts a background resync (B-1).
    resync_wanted: bool,
    /// The URL must be read again (a navigation); taken by the main loop.
    url_refetch: bool,
    /// Frontier leaves whose `GetTree` was heavy (B-3), handed to the next fetch.
    heavy: std::collections::HashSet<String>,
    /// A background refetch runs: incremental updates keep being applied (review F-1) and the
    /// nodes they touched are re-marked when the refetch lands, so an older snapshot never
    /// leaves them reverted.
    flight_active: bool,
    touched: std::collections::HashSet<PathKey>,
    touched_overflow: bool,
    /// Attempts made so far to finish the optional reads of a node whose first read did not
    /// finish. A node that used them all is "none" until a real event on it (or a new document)
    /// clears the entry: a hung or hostile page cannot keep the source reading forever.
    unread: HashMap<PathKey, u8>,
    /// The retry of unfinished reads in flight. It reads on a task of its own and the loop applies
    /// the result, so a hung node never holds up a refresh, a request or an event.
    retry_task: Option<tokio::task::JoinHandle<Vec<RetryRead>>>,
    /// ADR-0002 X-10: the private window already reported (its top-level frame key), if any.
    private: Option<NodeKey>,
    /// Latest privacy probe answer; activation requires `Normal` (fail closed while unknown).
    privacy_status: PrivacyStatus,
    /// A navigation/resync asks for the window frame to be classified again.
    privacy_refetch: bool,
    /// When the next retry of an Unknown privacy probe is due, and how many ran.
    privacy_retry_at: Option<Instant>,
    privacy_attempts: u8,
    /// Connector path-table bridge for fetched node paths (M-1).
    path_bridge: Option<PathBridge>,
}

/// Budget of one privacy probe (walk to the window frame plus its chrome `GetTree`).
const PRIVACY_BUDGET: Duration = Duration::from_millis(80);
/// How long the first build waits for the privacy probe before publishing fail-open; the probe
/// keeps running and a later positive answer still marks the document and its window secret.
const PRIVACY_WAIT: Duration = Duration::from_millis(100);
/// Retries after the initial Unknown probe (300/600/1200 ms backoff; a hung or transiently
/// unavailable browser), so at most four probes run per document build.
const PRIVACY_RETRIES: u8 = 3;

/// The bounded privacy probe running beside the build and later refreshes.
type PrivacyJob = tokio::task::JoinHandle<Detection>;

/// Attempts after the first read before an unread node is left alone.
const MAX_UNREAD_RETRIES: u8 = 3;
/// First backoff before a retry; it doubles with every attempt.
const UNREAD_BACKOFF: Duration = Duration::from_millis(500);
/// Owners one probe re-reads at most.
const PROBE_OWNERS: usize = 16;
/// Retries one refresh takes (a page full of hung nodes is read a few at a time).
const MAX_RETRY_BATCH: usize = 16;

/// Schedule the next attempt for `key`, or stop when the attempts are used up.
fn schedule_unread(live: &mut Live, key: PathKey, now: Instant) {
    let tries = live.unread.entry(key).or_insert(0);
    if *tries >= MAX_UNREAD_RETRIES {
        return;
    }
    *tries += 1;
    let due = now + UNREAD_BACKOFF * (1u32 << (*tries - 1));
    live.dirty.note_retry(key, due);
}

/// Most nodes remembered as touched during one refetch; beyond it the refetch runs again.
const MAX_TOUCHED: usize = 4096;

/// A background refetch of the whole document (CHR-0 B-1). The fetch interns into a forked path
/// table and never touches the mirror, so the request loop keeps serving `Action`, `Text` and
/// `Revalidate` against the old mirror while it runs; the result is applied by the loop.
struct Flight {
    task: tokio::task::JoinHandle<Result<(FetchedDoc, PathTable), FetchError>>,
    started: Instant,
    waiters: Vec<gorca_doc_source_api::Reply<RepairReport>>,
    /// A plain rebuild arrived while this one ran: run once more after it.
    again: bool,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The one place deltas leave the source: run synthesis, then the sink, then `Settled` (AM-4).
struct Pusher {
    runs: Option<RunLayer>,
    batch: u64,
    /// The document's URL (`Document.GetAttributes`, `DocURL` or `URI`): reported to the doc actor
    /// right after every `Reset`, where plugins scoped to a site match it (ADR-0026 K2).
    url: Option<Arc<str>>,
    /// The navigation id of the last `Reset`. The URL belongs to one navigation: a `Reset` of
    /// another one drops it, and it is read again (ADR-0031 SC-2: a scope reopens only when the
    /// new document's URL is known).
    nav: Option<u64>,
}

impl Pusher {
    fn emit(&mut self, sink: &DeltaSink, deltas: Vec<DocDelta>) {
        let deltas = match &mut self.runs {
            Some(r) => r.process(deltas),
            None => deltas,
        };
        for d in deltas {
            let reset_nav = match &d {
                DocDelta::Reset { nav_id, .. } => {
                    if self.nav.is_some_and(|n| n != *nav_id) {
                        self.url = None;
                    }
                    self.nav = Some(*nav_id);
                    Some(*nav_id)
                }
                _ => None,
            };
            sink.push(d);
            if let Some(nav_id) = reset_nav
                && let Some(url) = &self.url
            {
                sink.push(DocDelta::Hint(DocHint::RouteChanged {
                    url: Arc::clone(url),
                    nav_id,
                }));
            }
        }
        self.batch += 1;
        sink.push(DocDelta::Settled { batch: self.batch });
    }
}

fn upserts_batch(nodes: Vec<SrcNode>) -> Vec<DocDelta> {
    vec![DocDelta::Upsert(nodes)]
}

/// Remember the transport keys of a fetched document for event routing.
fn register_locals(live: &mut Live, doc: &FetchedDoc) {
    let mut learned: Vec<(NodeKey, String)> = Vec::new();
    for (n, k) in doc.block.nodes.iter().zip(&doc.keys) {
        if let Some(l) = n.local {
            live.locals.insert(l, *k);
            if let Some(bridge) = &live.path_bridge
                && let Some(p) = live.paths.path_of(*k)
            {
                learned.push((
                    NodeKey {
                        app: bridge.app,
                        local: l,
                    },
                    p,
                ));
            }
        }
    }
    if let Some(bridge) = &live.path_bridge
        && !learned.is_empty()
    {
        bridge.resolver.remember_paths(bridge.app, &learned);
    }
    // A node whose optional reads did not finish is unknown, not "no action": it is re-read like
    // any node whose read failed (the dirty set drives the next refresh).
    let now = Instant::now();
    for k in &doc.unread {
        schedule_unread(live, *k, now);
    }
}

/// Map a routed core event to the source's own event type. Focus, caret and selection are not
/// the document source's business (SL-5).
fn to_atspi(live: &Live, e: &DocEvent) -> Option<AtspiEvent> {
    let key_of = |n: &gorca_model::NodeKey| live.locals.get(&n.local).copied();
    let (path, kind) = match &e.ev {
        NodeEvent::ChildrenChanged { node } => (
            key_of(node)?,
            EventKind::ChildAdded {
                index: -1,
                child: None,
            },
        ),
        NodeEvent::NodeRemoved { node } => (key_of(node)?, EventKind::Defunct),
        NodeEvent::PropertiesChanged { node, mask } => {
            let kind = if mask.contains(PropMask::NAME) {
                EventKind::NameChanged
            } else if mask.contains(PropMask::VALUE) {
                EventKind::ValueChanged
            } else if mask.contains(PropMask::DESCRIPTION) {
                EventKind::DescriptionChanged
            } else if mask.intersects(PropMask::STATES | PropMask::ROLE | PropMask::ATTRS) {
                EventKind::StateChanged {
                    state: Arc::from("props"),
                    on: true,
                }
            } else {
                return None;
            };
            (key_of(node)?, kind)
        }
        NodeEvent::TextChanged { node, .. } => {
            (key_of(node)?, EventKind::TextChanged { insert: true })
        }
        NodeEvent::FocusChanged { .. }
        | NodeEvent::ActiveDescendantChanged { .. }
        | NodeEvent::CaretMoved { .. }
        | NodeEvent::SelectionChanged { .. }
        | NodeEvent::Announcement { .. }
        | NodeEvent::WindowEvent { .. }
        | NodeEvent::DocumentEvent { .. } => return None,
    };
    Some(AtspiEvent {
        path,
        kind,
        at: e.at,
    })
}

/// Note one event in the dirty set; the document root going defunct detaches the source.
fn note(live: &mut Live, e: &AtspiEvent) {
    if matches!(e.kind, crate::events::EventKind::Defunct) && Some(e.path) == live.root_key {
        live.root_errors = ROOT_ERROR_LIMIT;
    }
    live.dirty.note(e);
    // A real event on the node ends the retry budget of an unfinished read: the page is alive.
    live.unread.remove(&e.path);
    live.dirty.cancel_retry(e.path);
    // The text an invalid field shows lives in another node (`aria-errormessage`): when that
    // node's text or name changes, the fields are re-read too.
    if matches!(
        e.kind,
        crate::events::EventKind::TextChanged { .. }
            | crate::events::EventKind::NameChanged
            | crate::events::EventKind::ChildAdded { .. }
            | crate::events::EventKind::ChildRemoved { .. }
    ) && !live.paths.error_fields(e.path).is_empty()
    {
        let fields: Vec<PathKey> = live.paths.error_fields(e.path).to_vec();
        for f in fields {
            live.dirty.note(&AtspiEvent {
                path: f,
                kind: crate::events::EventKind::DescriptionChanged,
                at: e.at,
            });
        }
    }
}

/// What the cheap look found.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Look {
    Same,
    /// A child list differs, or the look could not tell: refetch.
    Changed,
    /// A user request is waiting: the look stopped.
    Busy,
}

/// Nodes and time of the cheap look before a guessed repair ([`AtspiDocSource::top_unchanged`]).
const CHEAP_NODES: usize = 48;
const CHEAP_BUDGET: Duration = Duration::from_millis(150);

/// How long the pre-click read of the target may take before the click goes ahead unchecked.
const VERIFY_TIMEOUT: Duration = Duration::from_millis(150);

/// The net effect of a repair batch (a refetch's difference followed by the re-read of nodes the
/// page changed meanwhile): a node the old snapshot lacked is removed by the first part and
/// upserted again by the second, which must not reach the mirror as a removal (the cursor on it
/// would be lost); of several child lists of one parent the last one wins.
fn net_effect(deltas: Vec<DocDelta>) -> Vec<DocDelta> {
    let mut upserted: HashSet<SrcNodeId> = HashSet::new();
    for d in &deltas {
        if let DocDelta::Upsert(v) = d {
            upserted.extend(v.iter().map(|n| n.id));
        }
    }
    let mut last_list: HashMap<SrcNodeId, usize> = HashMap::new();
    for (i, d) in deltas.iter().enumerate() {
        if let DocDelta::Children { parent, .. } = d {
            last_list.insert(*parent, i);
        }
    }
    let mut out = Vec::with_capacity(deltas.len());
    for (i, d) in deltas.into_iter().enumerate() {
        match d {
            DocDelta::Removed(v) => {
                let kept: Vec<SrcNodeId> =
                    v.into_iter().filter(|id| !upserted.contains(id)).collect();
                if !kept.is_empty() {
                    out.push(DocDelta::Removed(kept));
                }
            }
            DocDelta::Children { parent, children } => {
                if last_list.get(&parent) == Some(&i) {
                    out.push(DocDelta::Children { parent, children });
                }
            }
            other @ (DocDelta::Reset { .. }
            | DocDelta::Upsert(_)
            | DocDelta::Text { .. }
            | DocDelta::Hint(_)
            | DocDelta::Settled { .. }) => out.push(other),
        }
    }
    out
}

/// Root list failures before the source gives up the document.
const ROOT_ERROR_LIMIT: u32 = 3;

/// The URL read job: the navigation id it was started for and its handle.
type UrlJob = (u64, tokio::task::JoinHandle<Option<Arc<str>>>);

impl AtspiDocSource {
    /// Start reading the document URL for the current navigation id.
    fn start_url_job(&self) -> Option<UrlJob> {
        self.config.report_url.then(|| {
            let (app, root) = (Arc::clone(&self.app), self.root_path.clone());
            let nav = self.config.nav_id;
            (
                nav,
                tokio::spawn(async move { fetch_doc_url(&app, &root).await }),
            )
        })
    }

    /// Start the bounded X-10 privacy probe for this document's window frame.
    fn start_privacy_job(&self) -> Option<PrivacyJob> {
        if self.config.privacy == WebEngine::None {
            return None;
        }
        let (app, root, engine) = (
            Arc::clone(&self.app),
            self.root_path.clone(),
            self.config.privacy,
        );
        Some(tokio::spawn(async move {
            privacy::detect_private_window(&app, &root, engine, PRIVACY_BUDGET).await
        }))
    }

    /// Give the privacy probe a bounded head start before the first content is published, so a
    /// private window's document is marked secret before anything of it can be spoken. A probe
    /// still running is not cancelled: its later positive answer still marks the doc and window.
    async fn settle_privacy_initial(
        live: &mut Live,
        ctx: &DocSourceCtx,
        job: &mut Option<PrivacyJob>,
    ) {
        let Some(h) = job.as_mut() else {
            return;
        };
        if let Ok(res) = tokio::time::timeout(PRIVACY_WAIT, &mut *h).await {
            *job = None;
            let d = match res {
                Ok(d) => d,
                Err(_) => Detection::Unknown,
            };
            Self::on_privacy_result(live, ctx, d);
        }
        // Otherwise the probe is still running after the head start: keep the handle so the main
        // loop awaits it and a late positive answer still marks the document and window secret.
    }

    /// Start a fresh probe after a navigation if one is wanted and none is running. The flag is
    /// only consumed when the probe actually starts, so a navigation during an in-flight probe
    /// (or an exhausted retry budget) is not lost (B20-S1/B20-N3).
    fn refetch_privacy_if_ready(&self, live: &mut Live, privacy_job: &mut Option<PrivacyJob>) {
        if live.private.is_some() {
            live.privacy_refetch = false;
            return;
        }
        if live.privacy_refetch && privacy_job.is_none() {
            live.privacy_refetch = false;
            live.privacy_attempts = 0;
            live.privacy_retry_at = None;
            if live.private.is_none() {
                live.privacy_status = if self.config.privacy == WebEngine::None {
                    PrivacyStatus::NotApplicable
                } else {
                    PrivacyStatus::Unknown
                };
            }
            *privacy_job = self.start_privacy_job();
        }
    }

    /// Apply one privacy probe outcome: a positive answer is reported once as a
    /// `DocHint::PrivateWindow` before any further delta; an Unknown answer schedules a bounded
    /// retry; a Normal answer ends the probes.
    fn on_privacy_result(live: &mut Live, ctx: &DocSourceCtx, d: Detection) {
        match d {
            Detection::Private(w) => {
                live.privacy_retry_at = None;
                live.privacy_attempts = 0;
                live.privacy_status = PrivacyStatus::Private;
                let key = NodeKey {
                    app: ctx.app,
                    local: gorca_dbus::drain::local_id(&w.path),
                };
                if live.private == Some(key) {
                    return;
                }
                live.private = Some(key);
                tracing::info!(
                    target: "gorca_phase",
                    phase = "private_window",
                    doc = ctx.doc.0,
                    mark = ?w.mark,
                    "browser private window detected"
                );
                live.out.emit(
                    &ctx.sink,
                    vec![DocDelta::Hint(DocHint::PrivateWindow { window: key })],
                );
            }
            Detection::Normal => {
                live.privacy_retry_at = None;
                live.privacy_attempts = 0;
                if live.private.is_none() {
                    live.privacy_status = PrivacyStatus::Normal;
                }
            }
            Detection::Unknown => {
                if live.private.is_none() {
                    live.privacy_status = PrivacyStatus::Unknown;
                }
                live.privacy_attempts = live.privacy_attempts.saturating_add(1);
                tracing::debug!(
                    doc = ctx.doc.0,
                    attempts = live.privacy_attempts,
                    "privacy probe unavailable"
                );
                if live.private.is_none() && live.privacy_attempts <= PRIVACY_RETRIES {
                    let back = Duration::from_millis(300) * (1u32 << (live.privacy_attempts - 1));
                    live.privacy_retry_at = Some(Instant::now() + back);
                } else {
                    live.privacy_retry_at = None;
                }
            }
        }
    }

    async fn run(mut self, mut ctx: DocSourceCtx) -> Result<(), SourceError> {
        let mut live = Live {
            extents_task: None,
            ident: IdentityMap::new(self.config.use_dom_id),
            paths: PathTable::default(),
            dirty: DirtySet::default(),
            batch: 0,
            root_errors: 0,
            root_key: None,
            out: Pusher {
                runs: (self.config.runs && self.config.fetch.text == TextPolicy::All).then(|| {
                    if self.config.quirks.static_leaves_repeat_text {
                        RunLayer::dropping_static_children()
                    } else {
                        RunLayer::new()
                    }
                }),
                batch: 0,
                url: None,
                nav: None,
            },
            locals: HashMap::new(),
            activity: Activity::Awake,
            wake: wake::WakePlan::default(),
            resync_wanted: false,
            url_refetch: false,
            heavy: std::collections::HashSet::new(),
            flight_active: false,
            touched: std::collections::HashSet::new(),
            touched_overflow: false,
            unread: HashMap::new(),
            retry_task: None,
            private: None,
            privacy_status: if self.config.privacy == WebEngine::None {
                PrivacyStatus::NotApplicable
            } else {
                PrivacyStatus::Unknown
            },
            privacy_refetch: false,
            privacy_retry_at: None,
            privacy_attempts: 0,
            path_bridge: self.path_bridge.take(),
        };
        let mut flight: Option<Flight> = None;
        // The URL is read beside the build; its answer is reported as a hint when it comes,
        // carrying the navigation id it was read for.
        let mut url_job: Option<UrlJob> = self.start_url_job();
        let mut privacy_job: Option<PrivacyJob> = self.start_privacy_job();

        // Build. A failed block fetch is the one hard error: nothing to mirror.
        let t_attach = Instant::now();
        let progressive = self.config.first_nodes > 0;
        let first = if progressive {
            match fetch_first_block(
                &self.app,
                &self.interner,
                &mut live.paths,
                &self.root_path,
                &self.config.fetch,
                self.config.first_nodes,
            )
            .await
            {
                Ok((a, plan, consumed)) if consumed < plan.leaves.len() => {
                    Some((a, plan, consumed))
                }
                Ok((a, _, _)) => {
                    // Everything fitted in the first block.
                    Self::settle_privacy_initial(&mut live, &ctx, &mut privacy_job).await;
                    self.finish_build(&mut live, &ctx, &[&a], t_attach, true);
                    None
                }
                Err(e) => return Err(map_fetch(&e)),
            }
        } else {
            let doc = fetch_document(
                &self.app,
                &self.interner,
                &mut live.paths,
                &self.root_path,
                &self.config.fetch,
            )
            .await
            .map_err(|e| map_fetch(&e))?;
            Self::settle_privacy_initial(&mut live, &ctx, &mut privacy_job).await;
            self.finish_build(&mut live, &ctx, &[&doc], t_attach, true);
            None
        };
        if let Some((a, plan, consumed)) = first {
            // Push the top of the document now; fetch the rest while the mirror is already usable.
            Self::settle_privacy_initial(&mut live, &ctx, &mut privacy_job).await;
            let n_a = a.block.node_count();
            register_locals(&mut live, &a);
            let deltas = a
                .block
                .clone()
                .into_deltas(Some(self.config.nav_id), self.config.chunk);
            live.out.emit(&ctx.sink, deltas);
            self.metrics.set_first_block(t_attach.elapsed(), n_a);
            tracing::info!(
                target: "gorca_phase",
                phase = "first_block",
                wall_ms = t_attach.elapsed().as_secs_f64() * 1000.0,
                nodes = n_a,
            );
            if let Ok(rest) = fetch_forest(
                &self.app,
                &self.interner,
                &mut live.paths,
                &plan.leaves[consumed..],
                &self.config.fetch,
            )
            .await
            {
                register_locals(&mut live, &rest);
                let deltas = rest.block.clone().into_deltas(None, self.config.chunk);
                live.out.emit(&ctx.sink, deltas);
                self.finish_build(&mut live, &ctx, &[&a, &rest], t_attach, false);
            } else {
                // The top of the page is already in the mirror but the rest did not come:
                // fetch everything once more as a single block that replaces it.
                let doc = fetch_document(
                    &self.app,
                    &self.interner,
                    &mut live.paths,
                    &self.root_path,
                    &self.config.fetch,
                )
                .await
                .map_err(|e| map_fetch(&e))?;
                self.config.nav_id += 1;
                if let Some((_, h)) = url_job.take() {
                    h.abort();
                }
                url_job = self.start_url_job();
                self.finish_build(&mut live, &ctx, &[&doc], t_attach, true);
            }
        }

        self.wake_frames(&mut live, &ctx.shutdown);
        let mut events_open = true;
        let mut ctx_events_open = true;
        loop {
            let due = live.dirty.deadline(&self.config.settle);
            let sleep = async {
                match due {
                    Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = ctx.shutdown.cancelled() => return Ok(()),
                url = async {
                    match url_job.as_mut() {
                        Some((nav, h)) => Some((*nav, h.await)),
                        None => std::future::pending().await,
                    }
                }, if url_job.is_some() => {
                    url_job = None;
                    if let Some((nav, Ok(Some(u)))) = url {
                        if nav == self.config.nav_id {
                            live.out.url = Some(Arc::clone(&u));
                            live.out.emit(
                                &ctx.sink,
                                vec![DocDelta::Hint(DocHint::RouteChanged {
                                    url: u,
                                    nav_id: nav,
                                })],
                            );
                        } else {
                            // The answer belongs to an older navigation: read it again for
                            // the current one.
                            url_job = self.start_url_job();
                        }
                    }
                }
                pr = async {
                    match privacy_job.as_mut() {
                        Some(h) => h.await,
                        None => std::future::pending().await,
                    }
                }, if privacy_job.is_some() => {
                    privacy_job = None;
                    let d = pr.unwrap_or(Detection::Unknown);
                    Self::on_privacy_result(&mut live, &ctx, d);
                    self.refetch_privacy_if_ready(&mut live, &mut privacy_job);
                }
                () = async {
                    match live.privacy_retry_at {
                        Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
                        None => std::future::pending().await,
                    }
                }, if live.privacy_retry_at.is_some() && privacy_job.is_none() => {
                    live.privacy_retry_at = None;
                    if live.private.is_none() {
                        privacy_job = self.start_privacy_job();
                    }
                }
                req = ctx.requests.recv() => {
                    let Some(req) = req else { return Ok(()) };
                    self.handle_request(&mut live, &ctx, &mut flight, req).await;
                }
                res = async {
                    match flight.as_mut() {
                        Some(f) => (&mut f.task).await,
                        None => std::future::pending().await,
                    }
                }, if flight.is_some() => {
                    if let Some(f) = flight.take() {
                        self.finish_flight(&mut live, &ctx, &mut flight, f, res).await;
                    }
                    if std::mem::take(&mut live.url_refetch) {
                        if let Some((_, h)) = url_job.take() {
                            h.abort();
                        }
                        url_job = self.start_url_job();
                    }
                    self.refetch_privacy_if_ready(&mut live, &mut privacy_job);
                    if live.root_errors >= ROOT_ERROR_LIMIT {
                        return Err(SourceError::Detached);
                    }
                }
                ev = ctx.events.recv(), if ctx_events_open => {
                    // Events routed by the core (EF-1): an unknown node is not ours.
                    let Some(ev) = ev else {
                        ctx_events_open = false;
                        continue;
                    };
                    if let Some(a) = to_atspi(&live, &ev) {
                        note(&mut live, &a);
                    }
                    while let Ok(ev) = ctx.events.try_recv() {
                        if let Some(a) = to_atspi(&live, &ev) {
                            note(&mut live, &a);
                        }
                    }
                    if live.root_errors >= ROOT_ERROR_LIMIT {
                        return Err(SourceError::Detached);
                    }
                }
                ev = self.events.recv(), if events_open => {
                    match ev {
                        Some(e) => {
                            note(&mut live, &e);
                            // Take everything already queued: bigger bursts, fewer passes.
                            while let Ok(e) = self.events.try_recv() {
                                note(&mut live, &e);
                            }
                            if live.root_errors >= ROOT_ERROR_LIMIT {
                                return Err(SourceError::Detached);
                            }
                        }
                        None => events_open = false,
                    }
                }
                reads = async {
                    match live.retry_task.as_mut() {
                        Some(t) => t.await,
                        None => std::future::pending().await,
                    }
                }, if live.retry_task.is_some() => {
                    live.retry_task = None;
                    if let Ok(reads) = reads {
                        self.apply_retries(&mut live, &ctx, reads);
                    }
                }
                () = sleep, if live.activity == Activity::Awake => {
                    self.process_dirty(&mut live, &ctx).await;
                    if live.resync_wanted {
                        live.resync_wanted = false;
                        self.start_flight(&mut live, &mut flight, None);
                    }
                    if live.root_errors >= ROOT_ERROR_LIMIT {
                        return Err(SourceError::Detached);
                    }
                }
            }
        }
    }

    /// Register the built blocks with the identity layer and record the build cost. With
    /// `push` the (single) block is also sent to the sink.
    fn finish_build(
        &self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        docs: &[&FetchedDoc],
        t_attach: Instant,
        push: bool,
    ) {
        live.ident.load_parts(docs);
        for d in docs {
            for r in &d.timings.heavy_roots {
                if live.heavy.len() < 64 {
                    live.heavy.insert(r.clone());
                }
            }
        }
        live.root_key = docs.first().and_then(|d| d.keys.first().copied());
        if self.config.quirks.wake_offscreen_frames {
            Self::note_sleeping_frames(live, docs);
        }
        let nodes: usize = docs.iter().map(|d| d.block.node_count()).sum();
        let mut timings = docs[0].timings.clone();
        timings.total = t_attach.elapsed();
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        tracing::info!(
            target: "gorca_phase",
            phase = "fetch",
            total_ms = ms(timings.total),
            warm_ms = ms(timings.warm),
            frontier_ms = ms(timings.frontier),
            get_tree_ms = ms(timings.get_tree),
            roles_ms = ms(timings.roles),
            states_ms = ms(timings.states),
            state_calls = timings.state_calls,
            optional_ms = ms(timings.optional),
            action_calls = timings.action_calls,
            host_state_calls = timings.host_state_calls,
            unread = timings.unread,
            text_ms = ms(timings.text),
            assemble_ms = ms(timings.assemble),
            heaviest_get_tree_ms = ms(timings.heaviest_get_tree),
            calls = timings.calls,
            tree_bytes = timings.tree_bytes,
            nodes,
        );
        self.metrics.set_build(timings, nodes);
        for d in docs {
            register_locals(live, d);
        }
        if push {
            for d in docs {
                let deltas = d
                    .block
                    .clone()
                    .into_deltas(Some(self.config.nav_id), self.config.chunk);
                live.out.emit(&ctx.sink, deltas);
            }
            self.metrics.set_first_block(t_attach.elapsed(), nodes);
        }
    }

    /// Remember the empty `internal frame`s of the blocks (at most [`WAKE_FRAMES_MAX`]) and the
    /// first nodes of the page, one of which the wake measures the scroll position with.
    fn note_sleeping_frames(live: &mut Live, docs: &[&FetchedDoc]) {
        /// ATSPI_ROLE_INTERNAL_FRAME.
        const INTERNAL_FRAME: u32 = 28;
        let mut ref_keys: Vec<PathKey> = Vec::new();
        for d in docs {
            for i in 0..d.block.nodes.len() {
                let (Some(&raw), Some(&count), Some(&key)) =
                    (d.raw_roles.get(i), d.child_counts.get(i), d.keys.get(i))
                else {
                    continue;
                };
                if raw != INTERNAL_FRAME {
                    // Any role will do (a heading or a paragraph measures a scroll as well as
                    // a link): the task asks the node's real state, the block holds only the
                    // plain default for roles that are not stateful.
                    if i > 0 && ref_keys.len() < wake::REFS_MAX {
                        ref_keys.push(key);
                    }
                    continue;
                }
                if count == 0
                    && live.wake.frames.len() < WAKE_FRAMES_MAX
                    && let Some(p) = live.paths.path_of(key)
                {
                    live.wake.frames.push(p);
                }
            }
        }
        if !live.wake.frames.is_empty() {
            live.wake.refs = ref_keys
                .into_iter()
                .filter_map(|k| live.paths.path_of(k))
                .collect();
        }
    }

    /// Start the one-off task that scrolls every sleeping frame into view and back. It ends
    /// with the document (`shutdown`).
    fn wake_frames(&self, live: &mut Live, shutdown: &gorca_rt::CancellationToken) {
        let plan = std::mem::take(&mut live.wake);
        if plan.frames.is_empty() {
            return;
        }
        tokio::spawn(wake::run(
            Arc::clone(&self.app),
            plan,
            self.config.call_timeout,
            shutdown.clone(),
        ));
    }

    fn call_deadline(&self) -> Deadline {
        Deadline(Instant::now() + self.config.call_timeout)
    }

    /// `GetChildren` of `path`, as path keys. A node over `ATSPI_MAX_CHILDREN` errors on the
    /// server; the caller treats an error as "cannot refresh this parent".
    async fn list_children(&self, live: &mut Live, path: &str) -> Result<Vec<PathKey>, DbusError> {
        let m = self
            .app
            .call(
                self.app.next_lane(),
                self.call_deadline(),
                path,
                ACCESSIBLE,
                "GetChildren",
                &(),
            )
            .await?;
        let kids = wire::parse_children(m.body().data().bytes())
            .map_err(|e| DbusError::Zbus(zbus::Error::Failure(e.to_string())))?;
        Ok(kids.iter().map(|(_, p)| live.paths.intern(p)).collect())
    }

    /// Re-read role, state, name and attributes of many objects with a window of in-flight reads.
    async fn read_nodes(
        &self,
        targets: Vec<(SrcNodeId, String)>,
    ) -> Vec<(SrcNodeId, Option<ReadTuple>)> {
        read_many(
            Arc::clone(&self.app),
            targets,
            self.config.call_timeout,
            self.config.fetch.quirks,
            self.config.fetch.optional_reads,
        )
        .await
    }

    async fn read_text(&self, path: &str) -> Option<Arc<str>> {
        let m = self
            .app
            .call(
                self.app.next_lane(),
                self.call_deadline(),
                path,
                TEXT,
                "GetText",
                &(0i32, -1i32),
            )
            .await
            .ok()?;
        wire::parse_string(m.body().data().bytes())
            .ok()
            .map(Arc::from)
    }

    fn node_from_read(
        &self,
        id: SrcNodeId,
        read: ReadTuple,
        text: Option<Arc<str>>,
        id_fresh: bool,
        local: Option<gorca_model::LocalId>,
    ) -> (SrcNode, SibInfo) {
        let (raw_role, state, name, attrs, _) = read;
        let role = roles::map_role(raw_role);
        let rec = {
            let pairs: SmallVec<[(&str, &str); 16]> = attrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            crate::norm::record(raw_role, Some(state), name.as_deref(), &pairs)
        };
        let authored = attrs
            .iter()
            .any(|(k, v)| k == "explicit-name" && v == "true");
        let name = self.config.fetch.quirks.name(role, authored, name);
        let mut amap: SmallVec<[(gorca_model::AttrKey, Arc<str>); 4]> = SmallVec::new();
        for (k, v) in attrs {
            amap.push((self.interner.key(&k), Arc::from(v.as_str())));
        }
        if role == Role::Unknown {
            amap.push((
                web_attrs::RAW_ROLE,
                Arc::from(raw_role.to_string().as_str()),
            ));
        }
        let tag = amap
            .iter()
            .find(|(k, _)| *k == web_attrs::TAG)
            .map(|(_, v)| Arc::clone(v));
        let dom_id = amap
            .iter()
            .find(|(k, _)| *k == web_attrs::DOM_ID)
            .map(|(_, v)| Arc::clone(v));
        let info = SibInfo {
            sig: Sig {
                role: raw_role,
                tag,
                name: name.clone(),
            },
            // Chromium leaves a stale `id` on an object whose attribute changed in place (WF-7): an id
            // re-read from an existing object is never trusted, only ids of new objects are.
            dom_id_fresh: id_fresh && dom_id.is_some() && self.config.use_dom_id,
            dom_id: dom_id.filter(|_| self.config.use_dom_id),
        };
        (
            SrcNode {
                id,
                role,
                states: self
                    .config
                    .fetch
                    .quirks
                    .states(role, roles::map_web_states(state)),
                name,
                text,
                attrs: amap,
                local,
                rec: Some(rec),
                synth_role: gorca_model::SemRole::Unknown,
            },
            info,
        )
    }

    /// Fetch the subtrees of `paths` and return them as one forest (empty forest for no paths).
    async fn fetch_added(
        &self,
        live: &mut Live,
        paths: &[PathKey],
    ) -> Result<FetchedDoc, FetchError> {
        if paths.is_empty() {
            return Ok(FetchedDoc::empty());
        }
        let strs: Vec<String> = paths
            .iter()
            .filter_map(|p| live.paths.path_of(*p))
            .collect();
        let mut opts = self.config.fetch.clone();
        opts.budget = Duration::from_secs(5);
        fetch_forest(&self.app, &self.interner, &mut live.paths, &strs, &opts).await
    }

    /// One settled burst: plan, refetch what changed, push deltas.
    async fn process_dirty(&mut self, live: &mut Live, ctx: &DocSourceCtx) {
        self.process_dirty_with(live, ctx, Vec::new(), false).await;
    }

    /// `process_dirty` that starts from `carry` (deltas already decided, a repair's difference)
    /// and pushes everything as one batch ending in one `Settled`; `force_emit` pushes even when
    /// the batch is empty (the repair's waiter needs its `Settled`).
    async fn process_dirty_with(
        &mut self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        carry: Vec<DocDelta>,
        force_emit: bool,
    ) {
        while let Ok(e) = self.events.try_recv() {
            note(live, &e);
        }
        let taken = live.dirty.take();
        // Unfinished optional reads come back a few at a time, at their backoff times; they are
        // not events and never count toward the resync threshold below.
        let retries = live.dirty.take_retry(Instant::now(), MAX_RETRY_BATCH);
        if live.flight_active {
            for path in taken.map.keys() {
                if live.touched.len() >= MAX_TOUCHED {
                    live.touched_overflow = true;
                    break;
                }
                live.touched.insert(*path);
            }
        }
        let planned_at = Instant::now();
        let mut rec = UpdateRecord {
            events: taken.events,
            dirty_nodes: taken.map.len(),
            first_event: taken.first_event,
            last_event: taken.last_event,
            planned_at,
            pushed_at: planned_at,
            parents_refreshed: 0,
            props_refreshed: 0,
            nodes_fetched: 0,
            deltas: 0,
            stats: MatchStats::default(),
            resync: false,
            rewrite: false,
            rewrite_note: None,
            errors: 0,
        };
        let mut deltas: Vec<DocDelta> = carry;

        if taken.map.len() > self.config.resync_threshold {
            rec.resync = true;
            live.resync_wanted = true;
        } else {
            // Resolve to logical ids; unknown paths are inside subtrees we have not seen yet.
            let mut child_targets: Vec<(usize, SrcNodeId)> = Vec::new();
            let mut prop_targets: Vec<SrcNodeId> = Vec::new();
            let mut text_targets: Vec<SrcNodeId> = Vec::new();
            for (path, bits) in &taken.map {
                let Some(id) = live.ident.id_of(*path) else {
                    continue;
                };
                if bits.contains(Dirty::CHILDREN) {
                    child_targets.push((live.ident.depth_of(id), id));
                }
                if bits.contains(Dirty::PROPS) {
                    prop_targets.push(id);
                }
                if bits.contains(Dirty::TEXT) {
                    text_targets.push(id);
                }
            }
            child_targets.sort_unstable();
            let mut fresh: HashSet<SrcNodeId> = HashSet::new();

            // Property refreshes first: they may reveal an in-place rewrite of a sibling list.
            let mut by_parent: HashMap<SrcNodeId, Vec<(SrcNodeId, SrcNode, SibInfo)>> =
                HashMap::new();
            let reads_in: Vec<(SrcNodeId, String)> = prop_targets
                .iter()
                .filter_map(|id| {
                    live.ident
                        .path_of(*id)
                        .and_then(|p| live.paths.path_of(p))
                        .map(|p| (*id, p))
                })
                .collect();
            for (id, read) in self.read_nodes(reads_in).await {
                let Some(read) = read else {
                    rec.errors += 1;
                    continue;
                };
                rec.props_refreshed += 1;
                if let Some(t) = &read.4 {
                    let tk = live.paths.intern(t);
                    if let Some(f) = live.ident.path_of(id) {
                        live.paths.note_error_target(tk, f);
                    }
                }
                let local = live
                    .ident
                    .path_of(id)
                    .and_then(|p| live.paths.path_of(p))
                    .map(|p| gorca_dbus::drain::local_id(&p));
                let (node, info) = self.node_from_read(id, read, None, false, local);
                // An unfinished action read stays unknown: try again, a bounded number of times
                // with backoff, never as an event (no resync, no quiet period).
                if let Some(k) = live.ident.path_of(id) {
                    if node
                        .rec
                        .as_ref()
                        .is_some_and(|r| r.notes.contains(gorca_model::sem::Notes::ACTION_UNREAD))
                    {
                        schedule_unread(live, k, Instant::now());
                    } else {
                        live.unread.remove(&k);
                    }
                }
                let parent = live.ident.parent_of(id).unwrap_or(id);
                by_parent.entry(parent).or_default().push((id, node, info));
            }
            let mut rewrite_parents: Vec<(SrcNodeId, HashSet<PathKey>)> = Vec::new();
            let mut plain_upserts: Vec<SrcNode> = Vec::new();
            for (parent, items) in by_parent {
                let changed: Vec<&(SrcNodeId, SrcNode, SibInfo)> = items
                    .iter()
                    .filter(|(id, _, info)| {
                        live.ident
                            .info_of(*id)
                            .is_none_or(|old| old.sig != info.sig)
                    })
                    .collect();
                // Rewrite = signatures moved between siblings (the new signature of at least two
                // changed siblings is the old signature of another sibling). Novel signatures are
                // plain edits: the logical item stays, only its content changed.
                let old_sigs: HashSet<Sig> = live
                    .ident
                    .child_infos(parent)
                    .into_iter()
                    .map(|(_, i)| i.sig)
                    .collect();
                let moved = changed
                    .iter()
                    .filter(|(_, _, i)| old_sigs.contains(&i.sig))
                    .count();
                if changed.len() >= 2 && moved >= 2 && parent != changed[0].0 {
                    // IL-1 signature check: two siblings changed signature in one burst.
                    let force: HashSet<PathKey> = live
                        .ident
                        .child_infos(parent)
                        .into_iter()
                        .map(|(p, _)| p)
                        .collect();
                    if rec.rewrite_note.is_none() {
                        let old = live.ident.info_of(changed[0].0).map(|i| i.sig.clone());
                        rec.rewrite_note = Some(format!(
                            "parent {:?}: {} of {} siblings changed; first {:?} -> {:?}",
                            parent,
                            changed.len(),
                            items.len(),
                            old,
                            changed[0].2.sig
                        ));
                    }
                    rewrite_parents.push((parent, force));
                } else {
                    for (id, node, info) in items {
                        live.ident.set_info(id, info);
                        live.ident.set_web(id, WebFacts::from_node(&node));
                        plain_upserts.push(node);
                    }
                }
            }
            if !plain_upserts.is_empty() {
                // Keep text: with the text tier on, re-read it so the Upsert does not clear it.
                if self.config.fetch.text == TextPolicy::All {
                    for n in &mut plain_upserts {
                        if let Some(p) =
                            live.ident.path_of(n.id).and_then(|p| live.paths.path_of(p))
                        {
                            n.text = self.read_text(&p).await;
                        }
                    }
                }
                deltas.push(DocDelta::Upsert(plain_upserts));
            }

            // Structural refreshes, top-down. A rewrite forces re-matching of the sibling list.
            let mut forced: HashMap<SrcNodeId, HashSet<PathKey>> =
                rewrite_parents.into_iter().collect();
            rec.rewrite = !forced.is_empty();
            for (_, id) in &child_targets {
                forced.entry(*id).or_default();
            }
            let mut order: Vec<(usize, SrcNodeId)> = forced
                .keys()
                .map(|id| (live.ident.depth_of(*id), *id))
                .collect();
            order.sort_unstable();
            for (_, id) in order {
                if fresh.contains(&id) || live.ident.path_of(id).is_none() {
                    continue;
                }
                let force = forced.remove(&id).unwrap_or_default();
                self.refresh_children(live, id, &force, &mut deltas, &mut rec, &mut fresh)
                    .await;
            }

            // Text.
            if self.config.fetch.text == TextPolicy::All {
                for id in text_targets {
                    if fresh.contains(&id) {
                        continue;
                    }
                    let Some(path) = live.ident.path_of(id).and_then(|p| live.paths.path_of(p))
                    else {
                        continue;
                    };
                    if let Some(t) = self.read_text(&path).await {
                        deltas.push(DocDelta::Text {
                            node: id,
                            edit: TextEdit::Replace(t),
                        });
                    }
                }
            }
        }

        if force_emit {
            deltas = net_effect(deltas);
        }
        rec.deltas = deltas.len();
        if force_emit || !deltas.is_empty() {
            live.out.emit(&ctx.sink, deltas);
        }
        rec.pushed_at = Instant::now();
        self.metrics.push(rec);
        live.batch += 1;
        // The real updates are out: only now do the unfinished reads get their turn.
        self.start_retries(live, retries);
    }

    /// Start the retry of unfinished reads on a task of its own (one at a time; what cannot start
    /// now waits for its next turn). The loop applies the answer in [`Self::apply_retries`].
    fn start_retries(&self, live: &mut Live, keys: Vec<PathKey>) {
        if keys.is_empty() {
            return;
        }
        if live.retry_task.is_some() {
            let later = Instant::now() + UNREAD_BACKOFF;
            for k in keys {
                live.dirty.note_retry(k, later);
            }
            return;
        }
        let targets: Vec<(SrcNodeId, String)> = keys
            .iter()
            .filter_map(|k| {
                let id = live.ident.id_of(*k)?;
                Some((id, live.paths.path_of(*k)?))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let app = Arc::clone(&self.app);
        let (timeout, quirks, actions) = (
            self.config.call_timeout,
            self.config.fetch.quirks,
            self.config.fetch.optional_reads,
        );
        let want_text = self.config.fetch.text == TextPolicy::All;
        live.retry_task = Some(tokio::spawn(async move {
            let paths: HashMap<SrcNodeId, String> = targets.iter().cloned().collect();
            let reads = read_many(Arc::clone(&app), targets, timeout, quirks, actions).await;
            let mut out = Vec::with_capacity(reads.len());
            for (id, read) in reads {
                let mut text = None;
                if want_text
                    && read.is_some()
                    && let Some(p) = paths.get(&id)
                    && let Ok(m) = app
                        .call(
                            app.next_lane(),
                            Deadline(Instant::now() + timeout),
                            p,
                            TEXT,
                            "GetText",
                            &(0i32, -1i32),
                        )
                        .await
                {
                    text = wire::parse_string(m.body().data().bytes())
                        .ok()
                        .map(Arc::<str>::from);
                }
                out.push((id, read, text));
            }
            out
        }));
    }

    /// Apply what the retry task read: nodes that answered now are pushed; one that is still
    /// unread uses up another attempt.
    fn apply_retries(&self, live: &mut Live, ctx: &DocSourceCtx, reads: Vec<RetryRead>) {
        let want_text = self.config.fetch.text == TextPolicy::All;
        let mut upserts: Vec<SrcNode> = Vec::new();
        for (id, read, text) in reads {
            let Some(read) = read else { continue };
            let Some(key) = live.ident.path_of(id) else {
                continue;
            };
            let local = live
                .paths
                .path_of(key)
                .map(|p| gorca_dbus::drain::local_id(&p));
            let (mut node, info) = self.node_from_read(id, read, None, false, local);
            if node
                .rec
                .as_ref()
                .is_some_and(|r| r.notes.contains(gorca_model::sem::Notes::ACTION_UNREAD))
            {
                schedule_unread(live, key, Instant::now());
            } else {
                live.unread.remove(&key);
            }
            live.ident.set_info(id, info);
            live.ident.set_web(id, WebFacts::from_node(&node));
            // An Upsert must not clear the text: with the text tier on, a node whose text did not
            // come is left as it is.
            if want_text {
                let Some(t) = text else { continue };
                node.text = Some(t);
            }
            upserts.push(node);
        }
        if !upserts.is_empty() {
            live.out.emit(&ctx.sink, upserts_batch(upserts));
        }
    }

    async fn refresh_children(
        &self,
        live: &mut Live,
        id: SrcNodeId,
        force: &HashSet<PathKey>,
        deltas: &mut Vec<DocDelta>,
        rec: &mut UpdateRecord,
        fresh: &mut HashSet<SrcNodeId>,
    ) {
        let Some(path) = live.ident.path_of(id).and_then(|p| live.paths.path_of(p)) else {
            return;
        };
        let is_root = live.ident.parent_of(id).is_none();
        let new_paths = if let Ok(v) = self.list_children(live, &path).await {
            if is_root {
                live.root_errors = 0;
            }
            v
        } else {
            rec.errors += 1;
            if is_root {
                live.root_errors += 1;
            }
            return;
        };
        rec.parents_refreshed += 1;
        let unknown = live.ident.unknown_paths(&new_paths, force);
        if unknown.is_empty() && force.is_empty() {
            let burst = live.ident.classify(id, &new_paths);
            if burst == crate::identity::Burst::Quiet {
                return;
            }
        }
        let Ok(added) = self.fetch_added(live, &unknown).await else {
            rec.errors += 1;
            return;
        };
        register_locals(live, &added);
        rec.nodes_fetched += added.block.node_count();
        let out = live.ident.apply_children(id, &new_paths, &added, force);
        rec.stats.add(&out.stats);
        for n in &out.upserts {
            fresh.insert(n.id);
        }
        if !out.upserts.is_empty() {
            deltas.push(DocDelta::Upsert(out.upserts));
        }
        for (parent, children) in out.children {
            deltas.push(DocDelta::Children { parent, children });
        }
        if !out.removed.is_empty() {
            deltas.push(DocDelta::Removed(out.removed));
        }
    }

    /// Match a refetched document against the mirror with the identity ladder, so logical ids
    /// survive. Only a changed document root (a navigation) resets.
    fn apply_resync(
        &mut self,
        live: &mut Live,
        doc: &FetchedDoc,
        deltas: &mut Vec<DocDelta>,
        rec: &mut UpdateRecord,
    ) {
        rec.nodes_fetched = doc.block.node_count();
        register_locals(live, doc);
        let root_path = doc.keys.first().copied();
        let root_id = root_path.and_then(|p| live.ident.id_of(p));
        if let Some(root) = root_id {
            let out = live.ident.resync_subtree(root, doc);
            rec.stats.add(&out.stats);
            if !out.upserts.is_empty() {
                deltas.push(DocDelta::Upsert(out.upserts));
            }
            for (parent, children) in out.children {
                deltas.push(DocDelta::Children { parent, children });
            }
            if !out.removed.is_empty() {
                deltas.push(DocDelta::Removed(out.removed));
            }
        } else {
            live.ident.load(doc);
            self.config.nav_id += 1;
            // A new document root is a navigation: the URL is read again before it is reported.
            live.out.url = None;
            live.url_refetch = true;
            live.privacy_refetch = true;
            deltas.extend(
                doc.block
                    .clone()
                    .into_deltas(Some(self.config.nav_id), self.config.chunk),
            );
        }
    }

    /// Start the background refetch of the whole document, or fold the request into the one that
    /// runs. `waiter` is answered with the report when the difference is in the sink.
    fn start_flight(
        &self,
        live: &mut Live,
        flight: &mut Option<Flight>,
        waiter: Option<gorca_doc_source_api::Reply<RepairReport>>,
    ) {
        if let Some(f) = flight.as_mut() {
            match waiter {
                Some(w) => f.waiters.push(w),
                None => f.again = true,
            }
            return;
        }
        live.flight_active = true;
        live.touched.clear();
        live.touched_overflow = false;
        let app = Arc::clone(&self.app);
        let interner = Arc::clone(&self.interner);
        let mut paths = live.paths.fork();
        let root_path = self.root_path.clone();
        let mut opts = self.config.fetch.clone();
        opts.budget = Duration::from_secs(10);
        opts.heavy = Arc::new(live.heavy.clone());
        let task = tokio::spawn(async move {
            let d = fetch_document(&app, &interner, &mut paths, &root_path, &opts).await?;
            Ok((d, paths))
        });
        *flight = Some(Flight {
            task,
            started: Instant::now(),
            waiters: waiter.into_iter().collect(),
            again: false,
        });
    }

    /// The background refetch ended: apply it, push the difference followed by `Settled` (also
    /// when nothing changed, so the waiter wakes), answer the waiters.
    async fn finish_flight(
        &mut self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        flight: &mut Option<Flight>,
        mut fl: Flight,
        res: Result<Result<(FetchedDoc, PathTable), FetchError>, tokio::task::JoinError>,
    ) {
        let mut rec = UpdateRecord {
            events: 0,
            dirty_nodes: 0,
            first_event: None,
            last_event: None,
            planned_at: fl.started,
            pushed_at: Instant::now(),
            parents_refreshed: 0,
            props_refreshed: 0,
            nodes_fetched: 0,
            deltas: 0,
            stats: MatchStats::default(),
            resync: true,
            rewrite: false,
            rewrite_note: None,
            errors: 0,
        };
        let mut deltas = Vec::new();
        let mut report = RepairReport::default();
        if let Ok(Ok((doc, paths))) = res {
            live.paths.absorb(paths);
            for r in &doc.timings.heavy_roots {
                if live.heavy.len() < 64 {
                    live.heavy.insert(r.clone());
                }
            }
            tracing::info!(
                target: "gorca_phase",
                phase = "repair_fetch",
                wall_ms = fl.started.elapsed().as_secs_f64() * 1000.0,
                nodes = doc.block.node_count(),
                heaviest_get_tree_ms = doc.timings.heaviest_get_tree.as_secs_f64() * 1000.0,
                heavy_roots = doc.timings.heavy_roots.len(),
            );
            report.nodes = doc.block.node_count();
            self.apply_resync(live, &doc, &mut deltas, &mut rec);
        } else {
            rec.errors += 1;
            report.failed = true;
        }
        rec.deltas = deltas.len();
        report.deltas = deltas.len();
        rec.pushed_at = Instant::now();
        report.took = fl.started.elapsed();
        self.metrics.push(rec);
        if live.root_errors >= ROOT_ERROR_LIMIT {
            // The document object is gone: the doc actor attaches a new source.
            live.root_errors = ROOT_ERROR_LIMIT;
        }
        // Updates applied while the snapshot was being fetched are newer than it: read those
        // nodes again so the older snapshot cannot leave them reverted.
        live.flight_active = false;
        let at = Instant::now();
        for path in std::mem::take(&mut live.touched) {
            for kind in [
                EventKind::ChildAdded {
                    index: -1,
                    child: None,
                },
                EventKind::StateChanged {
                    state: Arc::from("props"),
                    on: true,
                },
                EventKind::TextChanged { insert: true },
            ] {
                live.dirty.note(&AtspiEvent { path, kind, at });
            }
        }
        if std::mem::take(&mut live.touched_overflow) {
            fl.again = true;
        }
        // The repair's difference and the re-read of the touched nodes go out as one batch with
        // one `Settled`: the Reader never sees an update vanish and come back (review D-1).
        self.process_dirty_with(live, ctx, deltas, true).await;
        if live.resync_wanted {
            live.resync_wanted = false;
            fl.again = true;
        }
        for w in std::mem::take(&mut fl.waiters) {
            let _ = w.send(Ok(report));
        }
        if fl.again {
            self.start_flight(live, flight, None);
        }
    }

    async fn handle_request(
        &mut self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        flight: &mut Option<Flight>,
        req: DocRequest,
    ) {
        match req {
            DocRequest::Subtree {
                root,
                max_nodes,
                deadline,
                reply,
            } => {
                let r = self.subtree(live, root, max_nodes, deadline).await;
                let _ = reply.send(r);
            }
            DocRequest::Text {
                node,
                range,
                deadline,
                reply,
            } => {
                let r = self
                    .text(live, node, range.start, range.end, deadline)
                    .await;
                let _ = reply.send(r);
            }
            DocRequest::ProbeActions {
                nodes,
                deadline,
                reply,
            } => {
                let r = self.probe_actions(live, ctx, nodes, deadline).await;
                let _ = reply.send(r);
            }
            DocRequest::Action {
                node,
                act,
                deadline,
                reply,
            } => {
                if matches!(
                    act,
                    DocAction::Click
                        | DocAction::ClickAnnounced { .. }
                        | DocAction::Invoke(_)
                        | DocAction::Activate(_)
                ) && let Some(now) = self.displaced(live, node, &act).await
                {
                    let _ = reply.send(Err(SourceError::Displaced(now)));
                    return;
                }
                let mut r = self.action(live, node, &act, deadline).await;
                if matches!(r, Err(SourceError::Gone))
                    && matches!(
                        act,
                        DocAction::Click
                            | DocAction::ClickAnnounced { .. }
                            | DocAction::Invoke(_)
                            | DocAction::Activate(_)
                            | DocAction::Focus
                    )
                {
                    r = self
                        .reresolve_and_retry(live, ctx, node, &act, deadline)
                        .await;
                }
                let _ = reply.send(r);
            }
            DocRequest::Revalidate {
                parent,
                deadline,
                reply,
            } => {
                let r = self.revalidate(live, ctx, parent, deadline).await;
                let _ = reply.send(r);
            }
            DocRequest::Validate {
                nodes,
                deadline,
                reply,
            } => {
                let mut out = Vec::with_capacity(nodes.len());
                for n in &nodes {
                    out.push(self.validate(live, *n, deadline).await);
                }
                let _ = reply.send(Ok(out));
            }
            DocRequest::Extents {
                nodes,
                deadline,
                reply,
            } => {
                // Off the request loop (a Pull or an Act never waits behind it), one at a time
                // per document: a newer request supersedes the older, whose reply is dropped.
                let targets = Self::extent_targets(live, &nodes);
                let app = Arc::clone(&self.app);
                if let Some(old) = live.extents_task.take() {
                    old.abort();
                }
                live.extents_task = Some(tokio::spawn(async move {
                    let r = measure(&app, targets, deadline).await;
                    let _ = reply.send(Ok(r));
                }));
            }
            DocRequest::SetActivity(a) => {
                let was = live.activity;
                live.activity = a;
                // M7a: waking always rebuilds (AM-13); ids are kept, W0 was served from the
                // snapshot while the document slept.
                if was == Activity::Dormant && a == Activity::Awake {
                    // Whatever was marked while dormant is covered by the refetch.
                    let _ = live.dirty.take();
                    self.start_flight(live, flight, None);
                }
            }
            DocRequest::Rebuild => {
                let _ = live.dirty.take();
                self.start_flight(live, flight, None);
            }
            DocRequest::Repair { cheap_check, reply } => {
                if cheap_check && flight.is_none() {
                    let t = Instant::now();
                    // Same, or a user request is waiting (skipped: the next guess looks again).
                    if self.top_unchanged(live, ctx).await != Look::Changed {
                        let _ = reply.send(Ok(RepairReport {
                            took: t.elapsed(),
                            ..RepairReport::default()
                        }));
                        return;
                    }
                }
                self.start_flight(live, flight, Some(reply));
            }
            // M7b: urgent marks and the W3 drift check.
            DocRequest::Prioritize { .. } | DocRequest::DriftCheck => {}
        }
    }

    /// IL-R1: one `GetChildren`, refetch only the children the mirror does not know, push the
    /// deltas, answer with the current child ids.
    async fn revalidate(
        &mut self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        parent: SrcNodeId,
        deadline: Deadline,
    ) -> Result<SmallVec<[SrcNodeId; 16]>, SourceError> {
        let path = live
            .ident
            .path_of(parent)
            .and_then(|p| live.paths.path_of(p))
            .ok_or(SourceError::NotSupported)?;
        let m = self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                &path,
                ACCESSIBLE,
                "GetChildren",
                &(),
            )
            .await
            .map_err(|e| map_dbus(&e))?;
        let kids = wire::parse_children(m.body().data().bytes())
            .map_err(|e| SourceError::Protocol(e.to_string()))?;
        let new_paths: Vec<PathKey> = kids.iter().map(|(_, p)| live.paths.intern(p)).collect();
        let none = HashSet::new();
        if live.ident.classify(parent, &new_paths) != crate::identity::Burst::Quiet {
            let unknown = live.ident.unknown_paths(&new_paths, &none);
            let added = self
                .fetch_added(live, &unknown)
                .await
                .map_err(|e| map_fetch(&e))?;
            register_locals(live, &added);
            let out = live.ident.apply_children(parent, &new_paths, &added, &none);
            let mut deltas = Vec::new();
            if !out.upserts.is_empty() {
                deltas.push(DocDelta::Upsert(out.upserts));
            }
            for (p, children) in out.children {
                deltas.push(DocDelta::Children {
                    parent: p,
                    children,
                });
            }
            if !out.removed.is_empty() {
                deltas.push(DocDelta::Removed(out.removed));
            }
            if !deltas.is_empty() {
                live.out.emit(&ctx.sink, deltas);
            }
        }
        Ok(live
            .ident
            .children_of(parent)
            .unwrap_or_default()
            .iter()
            .copied()
            .collect())
    }

    async fn subtree(
        &mut self,
        live: &mut Live,
        root: SrcNodeId,
        _max_nodes: u32,
        deadline: Deadline,
    ) -> Result<Vec<DocDelta>, SourceError> {
        let path = live
            .ident
            .path_of(root)
            .and_then(|p| live.paths.path_of(p))
            .ok_or(SourceError::NotSupported)?;
        let mut opts = self.config.fetch.clone();
        opts.budget = deadline
            .remaining(Instant::now())
            .max(Duration::from_millis(1));
        let doc = fetch_document(&self.app, &self.interner, &mut live.paths, &path, &opts)
            .await
            .map_err(|e| map_fetch(&e))?;
        let out = live.ident.resync_subtree(root, &doc);
        let mut deltas = Vec::new();
        if !out.upserts.is_empty() {
            deltas.push(DocDelta::Upsert(out.upserts));
        }
        for (parent, children) in out.children {
            deltas.push(DocDelta::Children { parent, children });
        }
        if !out.removed.is_empty() {
            deltas.push(DocDelta::Removed(out.removed));
        }
        Ok(deltas)
    }

    async fn text(
        &self,
        live: &Live,
        node: SrcNodeId,
        start: u32,
        end: u32,
        deadline: Deadline,
    ) -> Result<String, SourceError> {
        let path = live
            .ident
            .path_of(node)
            .and_then(|p| live.paths.path_of(p))
            .ok_or(SourceError::NotSupported)?;
        let (s, e) = (
            i32::try_from(start).unwrap_or(i32::MAX),
            i32::try_from(end).unwrap_or(-1),
        );
        let m = self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                &path,
                TEXT,
                "GetText",
                &(s, e),
            )
            .await
            .map_err(|e| map_dbus(&e))?;
        wire::parse_string(m.body().data().bytes())
            .map(str::to_owned)
            .map_err(|e| SourceError::Protocol(e.to_string()))
    }

    /// Read the default action of `nodes` now: the paragraphs and headings the clickable quick
    /// navigation is about to look at (one `GetName` each, pipelined). A node that owns a click
    /// handler is re-read and pushed as a batch (few of them); the rest are named in the reply,
    /// so the mirror need not be rewritten for thousands of "none". The reply comes after the
    /// push, so the document actor can publish it before it tells the Reader.
    async fn probe_actions(
        &self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        nodes: Vec<SrcNodeId>,
        deadline: Deadline,
    ) -> Result<Vec<SrcNodeId>, SourceError> {
        let targets: Arc<Vec<(SrcNodeId, String)>> = Arc::new(
            nodes
                .iter()
                .filter_map(|id| {
                    live.ident
                        .path_of(*id)
                        .and_then(|p| live.paths.path_of(p))
                        .map(|p| (*id, p))
                })
                .collect(),
        );
        let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let call_timeout = self.config.call_timeout;
        let mut tasks = Vec::new();
        for _ in 0..(self.app.lanes() * 8).min(targets.len()).max(1) {
            let (app, targets, cursor) = (
                Arc::clone(&self.app),
                Arc::clone(&targets),
                Arc::clone(&cursor),
            );
            tasks.push(tokio::spawn(async move {
                let mut out: Vec<(SrcNodeId, bool)> = Vec::new();
                loop {
                    let k = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((id, path)) = targets.get(k) else {
                        break;
                    };
                    let now = Instant::now();
                    if deadline.expired(now) {
                        break;
                    }
                    let dl = Deadline((now + call_timeout).min(deadline.0));
                    let owner = match app
                        .call(app.next_lane(), dl, path, ACTION, "GetName", &(0i32,))
                        .await
                    {
                        Ok(m) => wire::parse_string(m.body().data().bytes()) == Ok("click"),
                        // No answer or "no action": it is not known to own a handler. The scan
                        // goes on; an owner the page shows later is found when it is re-read.
                        Err(_) => false,
                    };
                    out.push((*id, owner));
                }
                out
            }));
        }
        // Owners in the order asked (nearest first), at most [`PROBE_OWNERS`]: the press needs the
        // first one in its direction; the others stay unknown and are found by the next press.
        let mut owner_ids: HashSet<SrcNodeId> = HashSet::new();
        let mut none: Vec<SrcNodeId> = Vec::new();
        for t in tasks {
            for (id, owner) in t.await.unwrap_or_default() {
                if owner {
                    owner_ids.insert(id);
                } else {
                    none.push(id);
                }
            }
        }
        let owners: Vec<(SrcNodeId, String)> = targets
            .iter()
            .filter(|(id, _)| owner_ids.contains(id))
            .take(PROBE_OWNERS)
            .cloned()
            .collect();
        if !owners.is_empty() {
            // Everything below is bound by what is left of the deadline, text included: the
            // request loop is waiting, and so are the document's refreshes and Enter.
            let left = deadline.0.saturating_duration_since(Instant::now());
            let reads =
                tokio::time::timeout(left.max(Duration::from_millis(1)), self.read_nodes(owners))
                    .await
                    .map_err(|_| SourceError::Timeout)?;
            let mut upserts: Vec<SrcNode> = Vec::new();
            let mut staged: Vec<(SrcNode, Option<String>)> = Vec::new();
            for (id, read) in reads {
                let Some(read) = read else { continue };
                let path = live.ident.path_of(id).and_then(|p| live.paths.path_of(p));
                let local = path.as_ref().map(|p| gorca_dbus::drain::local_id(p));
                let (node, info) = self.node_from_read(id, read, None, false, local);
                live.ident.set_info(id, info);
                live.ident.set_web(id, WebFacts::from_node(&node));
                staged.push((node, path));
            }
            // With the text tier on an Upsert must not clear the text: read it again, pipelined,
            // each call bound by the remaining deadline. An owner whose text did not come in time
            // is not pushed (it stays unknown and the next press asks again).
            if self.config.fetch.text == TextPolicy::All {
                let dl = Deadline((Instant::now() + self.config.call_timeout).min(deadline.0));
                let mut jobs = Vec::new();
                for (_, path) in &staged {
                    let (app, path) = (Arc::clone(&self.app), path.clone());
                    jobs.push(tokio::spawn(async move {
                        let path = path?;
                        let m = app
                            .call(app.next_lane(), dl, &path, TEXT, "GetText", &(0i32, -1i32))
                            .await
                            .ok()?;
                        wire::parse_string(m.body().data().bytes())
                            .ok()
                            .map(Arc::<str>::from)
                    }));
                }
                for ((mut node, _), job) in staged.into_iter().zip(jobs) {
                    if let Ok(Some(t)) = job.await {
                        node.text = Some(t);
                        upserts.push(node);
                    }
                }
            } else {
                upserts.extend(staged.into_iter().map(|(n, _)| n));
            }
            if !upserts.is_empty() {
                live.out.emit(&ctx.sink, vec![DocDelta::Upsert(upserts)]);
            }
        }
        Ok(none)
    }

    /// The index of the object's action that fulfils `class`, from `Action.GetName(i)` (G-4,
    /// MO-5b): the class's names are tried in priority order against the object's action list,
    /// case-insensitively, and the matching index is run. At most 8 names are read; an empty
    /// name or an error after index 0 ends the list, as for `atspi_action_get_action_name`. An
    /// error at index 0 is the interface's answer (a missing `Action` interface is "no action");
    /// a read that did not finish (timeout, no answer) is unknown: a click then tries index 0,
    /// the old behavior, because a slow answer must never turn a working Enter into a silent
    /// one. For `Click` (Enter) the old fallback also holds when no listed name matched but
    /// action 0 is a real, non-default action (e.g. Qt's `toggle`/`check`/`select` names):
    /// otherwise Enter would refuse objects it used to activate. An object the engine says is
    /// gone is `Gone`, so the caller may re-resolve it.
    async fn action_index_for(
        &self,
        lane: usize,
        path: &str,
        class: ActionClass,
        deadline: Deadline,
    ) -> Result<Option<i32>, SourceError> {
        let wanted = class_action_names(class);
        if wanted.is_empty() {
            return Ok(None);
        }
        let mut names: SmallVec<[(i32, String); 8]> = SmallVec::new();
        let mut click_fallback = false;
        for i in 0..8_i32 {
            let m = match self
                .app
                .call(lane, deadline, path, ACTION, "GetName", &(i,))
                .await
            {
                Ok(m) => m,
                Err(e) if i == 0 => {
                    if matches!(map_target_err(&e), SourceError::Gone) {
                        return Err(SourceError::Gone);
                    }
                    return Ok(
                        (class == ActionClass::Click && crate::fetch::is_unknown(&e)).then_some(0),
                    );
                }
                Err(_) => break,
            };
            let body = m.body();
            let Ok(name) = wire::parse_string(body.data().bytes()) else {
                if i == 0 {
                    // The old `has_usable_action` treated an unparsable name as usable.
                    click_fallback = true;
                }
                break;
            };
            if name.is_empty() {
                break;
            }
            if i == 0 {
                click_fallback = !matches!(name, "doDefault" | "none");
            }
            names.push((i, name.to_owned()));
        }
        for w in wanted {
            if let Some((i, _)) = names.iter().find(|(_, n)| n.eq_ignore_ascii_case(w)) {
                return Ok(Some(*i));
            }
        }
        if class == ActionClass::Click && click_fallback {
            return Ok(Some(0));
        }
        Ok(None)
    }

    async fn invoke_action_index(
        &self,
        lane: usize,
        path: &str,
        class: ActionClass,
        deadline: Deadline,
    ) -> Result<u16, SourceError> {
        let Some(index) = self.action_index_for(lane, path, class, deadline).await? else {
            return Err(SourceError::Refused);
        };
        self.app
            .call(lane, deadline, path, ACTION, "DoAction", &(index,))
            .await
            .map_err(|e| map_target_err(&e))?;
        Ok(u16::try_from(index).unwrap_or(0))
    }

    async fn invoke_action(
        &self,
        lane: usize,
        path: &str,
        class: ActionClass,
        deadline: Deadline,
    ) -> Result<(), SourceError> {
        self.invoke_action_index(lane, path, class, deadline)
            .await
            .map(|_| ())
    }

    /// Run a source-owned activation through its fixed ladder (ADR-0040 §2.1): secret/private
    /// fail closed before any rung; L0 engine action; L1 Web Bridge fixed recipe; a pre-dispatch
    /// refusal returns `NoMechanism` so the core's exact-point/geometry pointer rung may run.
    /// Post-dispatch failures never retry or fall back.
    async fn activate(
        &self,
        live: &Live,
        node: SrcNodeId,
        act: &Activation,
        deadline: Deadline,
    ) -> Result<ActivationOutcome, SourceError> {
        // X-10 fail closed: private windows, secret targets and a recognised browser whose probe
        // is still Unknown are refused. A native application (no web facts, no browser engine)
        // is not privacy-gated; a web document in an unrecognised engine (web facts present)
        // stays Unknown and is refused.
        let privacy_ok = match live.privacy_status {
            PrivacyStatus::Normal => true,
            PrivacyStatus::Private => false,
            PrivacyStatus::Unknown | PrivacyStatus::NotApplicable => {
                self.config.privacy == WebEngine::None && !live.ident.has_web_facts()
            }
        };
        if live.private.is_some() || !privacy_ok || live.ident.web_secret_or_ancestor(node) {
            return Err(SourceError::Activation(ActivationFailure::Secret));
        }
        let path = live
            .ident
            .path_of(node)
            .and_then(|p| live.paths.path_of(p))
            .ok_or(SourceError::Gone)?;
        let lane = self.app.next_lane();
        let engine_class = match act.intent {
            ActivateIntent::Primary => Some(ActionClass::Click),
            ActivateIntent::ContextMenu => Some(ActionClass::ShowContextMenu),
            ActivateIntent::Toggle => Some(ActionClass::Toggle),
            ActivateIntent::Select => Some(ActionClass::Select),
            ActivateIntent::Expand => Some(ActionClass::Expand),
            // No engine-native double-click action exists; the bridge recipe is L1.
            ActivateIntent::DoubleClick => None,
        };
        if let Some(class) = engine_class {
            match self.invoke_action_index(lane, &path, class, deadline).await {
                Ok(index) => {
                    return Ok(ActivationOutcome::engine(index, class));
                }
                Err(SourceError::Refused) => {}
                Err(SourceError::Gone) => return Err(SourceError::Gone),
                Err(SourceError::Timeout) => {
                    return Err(SourceError::Activation(ActivationFailure::Timeout));
                }
                Err(e) => return Err(e),
            }
        }
        // L1: Web Bridge in-page dispatch requires the `web-events` grant (ADR-0040 §2.5).
        if !act.web_events {
            return Err(SourceError::Activation(ActivationFailure::NoMechanism));
        }
        let Some(bridge) = self.bridge.as_ref() else {
            return Err(SourceError::Activation(ActivationFailure::NoMechanism));
        };
        if !matches!(bridge.state(), BridgeState::Ready { proto } if proto == 1) {
            return Err(SourceError::Activation(ActivationFailure::NoMechanism));
        }
        let Some(origin) = live.out.url.as_deref().and_then(origin_of_url) else {
            return Err(SourceError::Activation(ActivationFailure::NoMechanism));
        };
        let Some(descriptor) = bridge_descriptor(live, node, bridge.as_ref()) else {
            return Err(SourceError::Activation(ActivationFailure::NoMechanism));
        };
        let now = Instant::now();
        if deadline.expired(now) {
            return Err(SourceError::Activation(ActivationFailure::Timeout));
        }
        let remaining = deadline.remaining(now).as_millis();
        let deadline_ms = u16::try_from(remaining.clamp(1, 150)).unwrap_or(150);
        let browser = match self.config.privacy {
            WebEngine::Gecko => Some(Arc::from("firefox")),
            WebEngine::Blink => Some(Arc::from("chromium")),
            WebEngine::None => None,
        };
        let req = BridgeActivate {
            origin: Arc::from(origin.as_str()),
            descriptor,
            intent: act.intent,
            browser,
            deadline_ms,
        };
        let result = gorca_rt::with_deadline(deadline, bridge.activate(req)).await;
        match result {
            Err(_) => Err(SourceError::Activation(ActivationFailure::Timeout)),
            Ok(Err(e)) => Err(SourceError::Activation(map_bridge_error(e))),
            Ok(Ok(reply)) => {
                if reply.delivered {
                    Ok(ActivationOutcome::dispatched(act.intent.recipe(), true))
                } else {
                    Err(SourceError::Activation(ActivationFailure::Unverified))
                }
            }
        }
    }

    async fn action(
        &self,
        live: &Live,
        node: SrcNodeId,
        act: &DocAction,
        deadline: Deadline,
    ) -> Result<ActivationOutcome, SourceError> {
        if let DocAction::Activate(a) = act {
            return self.activate(live, node, a, deadline).await;
        }
        self.action_legacy(live, node, act, deadline).await?;
        let class = match act {
            DocAction::Click | DocAction::ClickAnnounced { .. } => ActionClass::Click,
            DocAction::Invoke(c) => *c,
            DocAction::Focus => ActionClass::Focus,
            DocAction::Activate(_)
            | DocAction::ReleaseField
            | DocAction::ScrollIntoView
            | DocAction::ScrollToOffset(_)
            | DocAction::SetCaret(_)
            | DocAction::SetSelection(_)
            | DocAction::SetSourceSelection(_)
            | DocAction::ClearSelection => ActionClass::Unknown,
        };
        Ok(ActivationOutcome::engine(0, class))
    }

    async fn action_legacy(
        &self,
        live: &Live,
        node: SrcNodeId,
        act: &DocAction,
        deadline: Deadline,
    ) -> Result<(), SourceError> {
        let path = live
            .ident
            .path_of(node)
            .and_then(|p| live.paths.path_of(p))
            .ok_or(SourceError::Gone)?;
        let lane = self.app.next_lane();
        let r = match act {
            DocAction::Focus => {
                // GrabFocus answers a bool: false means the object did not take focus (R-6).
                let m = self
                    .app
                    .call(lane, deadline, &path, COMPONENT, "GrabFocus", &())
                    .await
                    .map_err(|e| map_target_err(&e))?;
                return match wire::parse_u32(m.body().data().bytes()) {
                    Ok(0) => Err(SourceError::Refused),
                    Ok(_) | Err(_) => Ok(()),
                };
            }
            DocAction::ReleaseField => return self.release_field(live, &path, deadline).await,
            // Enter acts on the innermost object at the cursor, which is often plain text under
            // a click owner (a descendant says `clickAncestor`, and the engine dispatches the
            // click on THAT element). An object the engine gives no action is not clicked:
            // Gecko would refuse anyway, Blink would click it for nothing. The action class
            // picks the action by name (`Action.GetName(i)`) and runs its real index (G-4).
            DocAction::Click | DocAction::ClickAnnounced { .. } => {
                return self
                    .invoke_action(lane, &path, ActionClass::Click, deadline)
                    .await;
            }
            DocAction::Invoke(class) => {
                return self.invoke_action(lane, &path, *class, deadline).await;
            }
            DocAction::ScrollIntoView => {
                self.app
                    .call(
                        lane,
                        deadline,
                        &path,
                        COMPONENT,
                        "ScrollTo",
                        &(SCROLL_ANYWHERE,),
                    )
                    .await
            }
            DocAction::ScrollToOffset(o) => {
                // The character range, not the whole owner: an owner taller than the viewport
                // would otherwise jump to an edge. An owner without a Text interface scrolls
                // as a whole.
                let o = i32::try_from(*o).unwrap_or(i32::MAX);
                let end = o.saturating_add(1);
                let ranged = self
                    .app
                    .call(
                        lane,
                        deadline,
                        &path,
                        TEXT,
                        "ScrollSubstringTo",
                        &(o, end, SCROLL_ANYWHERE),
                    )
                    .await;
                match ranged {
                    Ok(m) if !matches!(wire::parse_u32(m.body().data().bytes()), Ok(0)) => {
                        return Ok(());
                    }
                    Ok(_) | Err(_) => {
                        self.app
                            .call(
                                lane,
                                deadline,
                                &path,
                                COMPONENT,
                                "ScrollTo",
                                &(SCROLL_ANYWHERE,),
                            )
                            .await
                    }
                }
            }
            DocAction::SetCaret(o) => {
                let o = i32::try_from(*o).unwrap_or(i32::MAX);
                self.app
                    .call(lane, deadline, &path, TEXT, "SetCaretOffset", &(o,))
                    .await
            }
            DocAction::SetSourceSelection(spec) => {
                return self.select(live, spec, deadline).await;
            }
            DocAction::ClearSelection => {
                return self.clear_selection(&path, deadline).await;
            }
            DocAction::SetSelection(_) | DocAction::Activate(_) => {
                return Err(SourceError::NotSupported);
            }
        };
        r.map(|_| ()).map_err(|e| map_target_err(&e))
    }

    /// An action found its target gone: the page replaced the node and the events have not
    /// reached the mirror yet. Refresh the target's parents (the same `GetChildren` + identity
    /// pass an event would run), and repeat the action only if the logical node continues in a
    /// live object with the same role and name. Anything else is `Gone`: an action is never
    /// redirected to a different element.
    async fn reresolve_and_retry(
        &mut self,
        live: &mut Live,
        ctx: &DocSourceCtx,
        node: SrcNodeId,
        act: &DocAction,
        deadline: Deadline,
    ) -> Result<ActivationOutcome, SourceError> {
        let Some(before) = live.ident.info_of(node).cloned() else {
            return Err(SourceError::Gone);
        };
        let old_path = live.ident.path_of(node);
        let old_parent = live.ident.parent_of(node);
        // Siblings that look the same as the target before the refresh: with more than one, the
        // identity ladder pairs them in sibling order and a removal above the target shifts the
        // pairing by one, so the match proves nothing.
        let twins_before = old_parent.map_or(0, |p| twin_count(live, p, &before.sig));
        let mut parent = old_parent;
        for _ in 0..REFRESH_LEVELS {
            let Some(par) = parent else { break };
            if self.revalidate(live, ctx, par, deadline).await.is_ok() {
                break;
            }
            // The parent is gone too: go up.
            parent = live.ident.parent_of(par);
        }
        let Some(after) = live.ident.info_of(node).cloned() else {
            return Err(SourceError::Gone);
        };
        let moved = live
            .ident
            .path_of(node)
            .is_some_and(|p| Some(p) != old_path);
        let same_sig = after.sig.role == before.sig.role
            && after.sig.name.is_some()
            && after.sig.name == before.sig.name;
        // Unambiguous: the page's own DOM id says it is the same element, or the signature is
        // unique among the siblings both before and after.
        let same_dom_id = before.dom_id.is_some()
            && before.dom_id_fresh
            && after.dom_id == before.dom_id
            && after.dom_id_fresh;
        let unique = twins_before == 1
            && live
                .ident
                .parent_of(node)
                .is_some_and(|p| twin_count(live, p, &after.sig) == 1);
        if same_sig && moved && (same_dom_id || unique) {
            self.action(live, node, act, deadline).await
        } else {
            Err(SourceError::Gone)
        }
    }

    /// Act only on what was spoken (CHR-0): before a click, read the object's role and name again
    /// and compare them with what the mirror says (which is what the user heard). When the page
    /// re-used or re-ordered its rows since, nothing is clicked; the node is marked for a refresh
    /// and the caller says so. A read that fails or is slow lets the click go: this guard must
    /// never turn a working Enter into a silent one.
    async fn displaced(
        &self,
        live: &mut Live,
        node: SrcNodeId,
        act: &DocAction,
    ) -> Option<Option<Arc<str>>> {
        let path_key = live.ident.path_of(node)?;
        let path = live.paths.path_of(path_key)?;
        let mut old = live.ident.info_of(node).map(|i| i.sig.clone())?;
        // What the user heard replaces what the mirror last knew.
        match act {
            DocAction::ClickAnnounced { name } => old.name.clone_from(name),
            DocAction::Activate(a) => {
                if let Some(name) = &a.announced_name {
                    old.name = Some(name.clone());
                }
            }
            _ => {}
        }
        let read = tokio::time::timeout(VERIFY_TIMEOUT, self.read_nodes(vec![(node, path)])).await;
        let (_, Some(read)) = read.ok().and_then(|mut v| v.pop())? else {
            return None;
        };
        let (_, fresh) = self.node_from_read(node, read, None, false, None);
        let name_differs = match (&old.name, &fresh.sig.name) {
            (Some(a), Some(b)) => a.trim() != b.trim(),
            (Some(_) | None, None) | (None, Some(_)) => false,
        };
        let differs = old.role != fresh.sig.role || name_differs;
        if !differs {
            return None;
        }
        tracing::info!(
            target: "gorca_phase",
            phase = "click_displaced",
            role_changed = old.role != fresh.sig.role,
        );
        live.dirty.note(&AtspiEvent {
            path: path_key,
            kind: EventKind::StateChanged {
                state: Arc::from("props"),
                on: true,
            },
            at: Instant::now(),
        });
        // What the object says now: the caller speaks it, so the next Enter acts on a name the
        // user has heard.
        Some(fresh.sig.name.clone())
    }

    /// A cheap look before a guessed repair: do the child lists of the first nodes of the mirror
    /// (breadth first, [`CHEAP_NODES`] of them, [`CHEAP_BUDGET`] at most) still match the browser?
    /// A node that gained children, the empty `main` of a shell that rendered, shows here without
    /// a refetch of the whole document. Any doubt answers false (the repair runs).
    async fn top_unchanged(&self, live: &mut Live, ctx: &DocSourceCtx) -> Look {
        let Some(root) = live.root_key.and_then(|k| live.ident.id_of(k)) else {
            return Look::Changed;
        };
        let look = async {
            let mut queue = std::collections::VecDeque::from([root]);
            let mut seen = 0;
            while let Some(id) = queue.pop_front() {
                if seen >= CHEAP_NODES {
                    break;
                }
                // A click or selection is queued behind this look: give way (review D-3).
                if !ctx.requests.is_empty() {
                    return Some(Look::Busy);
                }
                seen += 1;
                let path = live.ident.path_of(id).and_then(|p| live.paths.path_of(p))?;
                let kids = self.list_children(live, &path).await.ok()?;
                let mine: Vec<SrcNodeId> = live.ident.children_of(id).unwrap_or_default().to_vec();
                if kids.len() != mine.len()
                    || kids
                        .iter()
                        .zip(&mine)
                        .any(|(k, c)| live.ident.path_of(*c) != Some(*k))
                {
                    return Some(Look::Changed);
                }
                queue.extend(mine);
            }
            Some(Look::Same)
        };
        tokio::time::timeout(CHEAP_BUDGET, look)
            .await
            .ok()
            .flatten()
            .unwrap_or(Look::Changed)
    }

    fn path_of(live: &Live, node: SrcNodeId) -> Option<String> {
        live.ident.path_of(node).and_then(|p| live.paths.path_of(p))
    }

    /// `Text.GetNSelections` and `RemoveSelection` of every range but the first: the browser
    /// keeps its ranges for the whole document, so stale extras of an earlier mirror go.
    async fn drop_extra_ranges(&self, path: &str, deadline: Deadline) -> Result<(), SourceError> {
        self.remove_ranges(path, 1, deadline).await
    }

    /// `RemoveSelection` of every range from the last down to index `keep` (0 removes all).
    async fn remove_ranges(
        &self,
        path: &str,
        keep: u32,
        deadline: Deadline,
    ) -> Result<(), SourceError> {
        let lane = self.app.next_lane();
        let m = self
            .app
            .call(lane, deadline, path, TEXT, "GetNSelections", &())
            .await
            .map_err(|e| map_dbus(&e))?;
        let n = wire::parse_u32(m.body().data().bytes())
            .unwrap_or(0)
            .min(64);
        for i in (keep..n).rev() {
            let i = i32::try_from(i).unwrap_or(1);
            self.app
                .call(
                    self.app.next_lane(),
                    deadline,
                    path,
                    TEXT,
                    "RemoveSelection",
                    &(i,),
                )
                .await
                .map_err(|e| map_dbus(&e))?;
        }
        Ok(())
    }

    /// One `Text.SetSelection(0, ..)` or `AddSelection`; the reply is the browser's yes or no.
    async fn range_call(
        &self,
        path: &str,
        first: bool,
        range: &std::ops::Range<u32>,
        deadline: Deadline,
    ) -> Result<bool, SourceError> {
        let (a, b) = (
            i32::try_from(range.start).unwrap_or(0),
            i32::try_from(range.end).unwrap_or(0),
        );
        let lane = self.app.next_lane();
        let m = if first {
            self.app
                .call(lane, deadline, path, TEXT, "SetSelection", &(0i32, a, b))
                .await
        } else {
            self.app
                .call(lane, deadline, path, TEXT, "AddSelection", &(a, b))
                .await
        }
        .map_err(|e| map_dbus(&e))?;
        Ok(wire::parse_u32(m.body().data().bytes()).unwrap_or(0) != 0)
    }

    /// Mirror a page selection.
    ///
    /// Blink takes the exact interval in one call (`Document.SetTextSelections`, ATK 2.52+,
    /// offsets in scalars) and keeps a single range with exclusive ends, so when the call
    /// answers false the rounded-out single range is the fallback. Gecko adds ranges, so it gets
    /// the exact legs (UTF-16 offsets, ends adapted by `gecko_range`), and the single range when
    /// it refuses a second. A plan that had to fall back, or that Gecko cannot take exactly, ends
    /// `Approximate`. Never leaves a half set.
    async fn select(
        &self,
        live: &Live,
        spec: &gorca_model::SelectionSpec<SrcNodeId>,
        deadline: Deadline,
    ) -> Result<(), SourceError> {
        let blink = self.config.quirks.selection_single_exclusive;
        let root = Self::path_of(live, spec.root);
        if let Some(root) = root.as_deref() {
            self.drop_extra_ranges(root, deadline).await?;
        }
        let mut approximate = false;
        if blink {
            if let (Some(root), Some(start), Some(end)) = (
                root.as_deref(),
                Self::path_of(live, spec.doc_range.start.0),
                Self::path_of(live, spec.doc_range.end.0),
            ) && self
                .set_text_selections(
                    root,
                    (&start, spec.doc_range.start.1),
                    (&end, spec.doc_range.end.1),
                    deadline,
                )
                .await?
            {
                return Ok(());
            }
            approximate = true;
        } else if let Some(root) = root.as_deref()
            && !spec.spans.is_empty()
        {
            let mut all = true;
            for (i, sp) in spec.spans.iter().enumerate() {
                let Some(p) = Self::path_of(live, sp.node) else {
                    all = false;
                    break;
                };
                let range = gecko_range(sp);
                if !self.range_call(&p, i == 0, &range, deadline).await? {
                    all = false;
                    break;
                }
            }
            if all {
                return if spec.gecko_lossy {
                    Err(SourceError::Approximate)
                } else {
                    Ok(())
                };
            }
            self.drop_extra_ranges(root, deadline).await?;
            approximate = true;
        }
        let sp = &spec.snap;
        let path = Self::path_of(live, sp.node).ok_or(SourceError::NotSupported)?;
        let range = if blink {
            sp.range_cp.clone()
        } else {
            gecko_range(sp)
        };
        if self.range_call(&path, true, &range, deadline).await? {
            if approximate || spec.gecko_lossy {
                Err(SourceError::Approximate)
            } else {
                Ok(())
            }
        } else {
            Err(SourceError::Refused)
        }
    }

    /// Ctrl+C copies the selection of the focused `input` or `textarea`, not the document's, so
    /// a page selection set while such a control has the focus would never reach the clipboard
    /// (measured on Firefox 153: "No selection owner available"). `field` is the node that holds
    /// the focus; when its `tag` is `input` or `textarea` the focus moves to the document. A
    /// contenteditable host copies the document selection and keeps its focus. The answer says
    /// whether the focus moved.
    async fn release_field(
        &self,
        live: &Live,
        field_path: &str,
        deadline: Deadline,
    ) -> Result<(), SourceError> {
        let attrs = self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                field_path,
                ACCESSIBLE,
                "GetAttributes",
                &(),
            )
            .await
            .map_err(|e| map_target_err(&e))
            .map(|m| wire::parse_string_map(m.body().data().bytes()).unwrap_or_default())?;
        let plain = attrs
            .iter()
            .any(|(k, v)| k == "tag" && matches!(v.as_str(), "input" | "textarea"));
        if !plain {
            return Ok(());
        }
        let root = live
            .root_key
            .and_then(|k| live.paths.path_of(k))
            .ok_or(SourceError::Gone)?;
        let m = self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                &root,
                COMPONENT,
                "GrabFocus",
                &(),
            )
            .await
            .map_err(|e| map_target_err(&e))?;
        tracing::info!(target: "gorca_phase", phase = "release_text_control");
        match wire::parse_u32(m.body().data().bytes()) {
            Ok(0) => Err(SourceError::Refused),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    /// `Document.SetTextSelections` with one range from `start` to `end` (object path and offset
    /// in scalars each). The bus name inside an object reference is ignored by Chromium
    /// (measured), the path is what counts.
    async fn set_text_selections(
        &self,
        document: &str,
        start: (&str, u32),
        end: (&str, u32),
        deadline: Deadline,
    ) -> Result<bool, SourceError> {
        use zbus::zvariant::ObjectPath;
        let name = self.app.bus_name();
        let (Ok(a), Ok(b)) = (ObjectPath::try_from(start.0), ObjectPath::try_from(end.0)) else {
            return Ok(false);
        };
        let range = vec![(
            (name.clone(), a),
            i32::try_from(start.1).unwrap_or(0),
            (name, b),
            i32::try_from(end.1).unwrap_or(0),
            true,
        )];
        let m = self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                document,
                "org.a11y.atspi.Document",
                "SetTextSelections",
                &(range,),
            )
            .await;
        match m {
            Ok(m) => Ok(wire::parse_u32(m.body().data().bytes()).unwrap_or(0) != 0),
            // An engine without the method (Gecko, ATK older than 2.52) answers an error: not a
            // failure of the request, the caller falls back.
            Err(e) => {
                tracing::debug!(error = %e, "SetTextSelections unavailable; using one range");
                Ok(false)
            }
        }
    }

    /// Remove every range of the document. Never `SetSelection(0, 0, 0)`: Firefox resolves
    /// offset 0 to the first text leaf and focuses its container when that is focusable (a skip
    /// link), `RemoveSelection` only edits the DOM selection.
    async fn clear_selection(&self, path: &str, deadline: Deadline) -> Result<(), SourceError> {
        self.remove_ranges(path, 0, deadline).await
    }

    /// The paths a rectangle request needs, resolved while the mirror's tables are at hand, so
    /// the calls themselves can run as a task off the request loop.
    fn extent_targets(live: &Live, probes: &[gorca_doc_source_api::ExtentProbe]) -> Vec<Target> {
        let path = |n: SrcNodeId| live.ident.path_of(n).and_then(|p| live.paths.path_of(p));
        probes
            .iter()
            .map(|p| Target {
                own: path(p.node).filter(|_| !crate::runs::is_run(p.node)),
                parent: path(p.parent),
                range: p.range.clone(),
            })
            .collect()
    }

    /// IR-4: a heuristic join is confirmed when the object still exists with the same role.
    async fn validate(&self, live: &Live, node: SrcNodeId, deadline: Deadline) -> bool {
        let Some(path) = live.ident.path_of(node).and_then(|p| live.paths.path_of(p)) else {
            return false;
        };
        let Some(old) = live.ident.info_of(node).map(|i| i.sig.role) else {
            return false;
        };
        match self
            .app
            .call(
                self.app.next_lane(),
                deadline,
                &path,
                ACCESSIBLE,
                "GetRole",
                &(),
            )
            .await
        {
            Ok(m) => wire::parse_u32(m.body().data().bytes()).ok() == Some(old),
            Err(_) => false,
        }
    }
}

/// Where one rectangle of a [`DocRequest::Extents`] is read.
struct Target {
    /// The object's own path (not for a text run).
    own: Option<String>,
    /// The container of a run, and the run's scalar range in it.
    parent: Option<String>,
    range: std::ops::Range<u32>,
}

async fn rect_call(
    app: &AppConn,
    deadline: Deadline,
    path: &str,
    iface: &str,
    member: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Option<gorca_model::Rect> {
    let m = app
        .call(app.next_lane(), deadline, path, iface, member, body)
        .await
        .ok()?;
    let (x, y, w, h): (i32, i32, i32, i32) = m.body().deserialize().ok()?;
    Some(gorca_model::Rect {
        x,
        y,
        w: u32::try_from(w).ok()?,
        h: u32::try_from(h).ok()?,
    })
}

/// The screen rectangles of `targets` (`Component.GetExtents` of the object, or
/// `Text.GetRangeExtents` of the run inside its container when the node is a text run with no
/// object, falling back to the container's box when the engine answers an empty one), one call
/// each, in order and never past `deadline`. A node that is unknown or whose call fails has
/// `None`.
async fn measure(
    app: &AppConn,
    targets: Vec<Target>,
    deadline: Deadline,
) -> SmallVec<[Option<gorca_model::Rect>; 6]> {
    let mut out = SmallVec::new();
    for t in targets {
        let r = if let Some(path) = &t.own {
            rect_call(app, deadline, path, COMPONENT, "GetExtents", &(0u32,)).await
        } else if let Some(parent) = &t.parent {
            let range = (
                i32::try_from(t.range.start).ok(),
                i32::try_from(t.range.end).ok(),
            );
            let run = match range {
                (Some(a), Some(b)) => {
                    rect_call(
                        app,
                        deadline,
                        parent,
                        TEXT,
                        "GetRangeExtents",
                        &(a, b, 0u32),
                    )
                    .await
                }
                _ => None,
            };
            match run {
                Some(r) if r.w > 0 && r.h > 0 => Some(r),
                // Gecko answers an empty box for a range it has not laid out for the reader:
                // the container's own box is the best that is left.
                _ => rect_call(app, deadline, parent, COMPONENT, "GetExtents", &(0u32,)).await,
            }
        } else {
            None
        };
        out.push(r);
    }
    out
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use gorca_model::SelSpan;

    fn sp(
        r: std::ops::Range<u32>,
        end_on_child: bool,
        child_follows: bool,
        trim_ws: bool,
    ) -> SelSpan<SrcNodeId> {
        SelSpan {
            node: SrcNodeId(1),
            range_cp: r.clone(),
            end_on_object: false,
            range: r,
            end_on_child,
            child_follows,
            trim_ws,
        }
    }

    #[test]
    fn gecko_names_the_last_child_and_leaves_out_a_space_before_one() {
        // Measured on Firefox 153 ESR: an end offset that is a child's character includes the child.
        assert_eq!(gecko_range(&sp(2..4, true, false, false)), 2..3);
        assert_eq!(gecko_range(&sp(1..2, true, false, false)), 1..1);
        assert_eq!(gecko_range(&sp(0..5, false, true, true)), 0..4);
        // A letter before the child stays, and the child comes along (nothing else is possible).
        assert_eq!(gecko_range(&sp(0..5, false, true, false)), 0..5);
        // An image is not hypertext: ending after it needs no adjustment.
        let mut img = sp(0..6, false, false, false);
        img.end_on_object = true;
        assert_eq!(gecko_range(&img), 0..6);
        assert_eq!(gecko_range(&sp(6..24, false, false, false)), 6..24);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod audit_12bc {
    use super::*;

    /// ADR-0031 SC-2 (reviewer probe): a scope reopens "only when the new URL is known". After
    /// a navigation reset (a new `nav_id`, `apply_resync`'s "changed document root" branch) the
    /// pusher repeats the URL it cached for the *previous* document right after the `Reset`, in
    /// the same batch as the new page's rows, and the URL is never re-read. The fuse stage then
    /// opens a third-party scope for the old origin over the new page.
    #[test]
    fn a_navigation_reset_does_not_repeat_the_old_url() {
        let (sink, mut rx) = gorca_doc_source_api::delta_channel(64);
        let mut p = Pusher {
            runs: None,
            batch: 0,
            url: Some(Arc::from("http://127.0.0.1:8080/old")),
            nav: Some(1),
        };
        p.emit(
            &sink,
            vec![DocDelta::Reset {
                root: SrcNodeId(7),
                nav_id: 2,
            }],
        );
        let mut urls = Vec::new();
        while let Ok(d) = rx.deltas.try_recv() {
            if let DocDelta::Hint(DocHint::RouteChanged { url, .. }) = d {
                urls.push(url.to_string());
            }
        }
        assert!(
            urls.is_empty(),
            "the old document's URL was reported for the new one: {urls:?}"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod privacy_settle_tests {
    use super::*;
    use gorca_rt::CancellationToken;

    fn live_for_test() -> Live {
        Live {
            extents_task: None,
            ident: IdentityMap::new(false),
            paths: PathTable::default(),
            dirty: DirtySet::default(),
            batch: 0,
            root_errors: 0,
            root_key: None,
            out: Pusher {
                runs: None,
                batch: 0,
                url: None,
                nav: None,
            },
            locals: HashMap::new(),
            activity: Activity::Awake,
            wake: wake::WakePlan::default(),
            resync_wanted: false,
            url_refetch: false,
            heavy: std::collections::HashSet::new(),
            flight_active: false,
            touched: std::collections::HashSet::new(),
            touched_overflow: false,
            unread: HashMap::new(),
            retry_task: None,
            private: None,
            privacy_status: PrivacyStatus::Unknown,
            privacy_refetch: false,
            privacy_retry_at: None,
            privacy_attempts: 0,
            path_bridge: None,
        }
    }

    fn ctx_for_test() -> (DocSourceCtx, gorca_doc_source_api::DeltaReceiver) {
        let (sink, rx) = gorca_doc_source_api::delta_channel(16);
        let (_req_tx, requests) = mpsc::channel(4);
        let (_ev_tx, events) = mpsc::channel(4);
        let (join, _j) = gorca_doc_source_api::join_channel(4);
        (
            DocSourceCtx {
                doc: gorca_model::DocId(1),
                app: gorca_model::AppId {
                    connector: gorca_model::ConnectorId(1),
                    serial: 7,
                },
                sink,
                requests,
                events,
                join,
                shutdown: CancellationToken::new(),
                clock: gorca_rt::Clock::System,
            },
            rx,
        )
    }

    #[derive(Default)]
    struct RecordingResolver {
        seen: Mutex<Vec<(NodeKey, String)>>,
    }

    impl PathResolver for RecordingResolver {
        fn bus_of(&self, _app: AppId) -> Option<Arc<str>> {
            None
        }

        fn path_of(&self, _key: NodeKey) -> Option<Arc<str>> {
            None
        }

        fn remember_paths(&self, _app: AppId, nodes: &[(NodeKey, String)]) {
            self.seen.lock().unwrap().extend(nodes.iter().cloned());
        }

        fn a11y_address(&self) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_fetched_document_node_path_is_handed_to_the_connector_bridge() {
        let mut live = live_for_test();
        let rec = Arc::new(RecordingResolver::default());
        let app = AppId {
            connector: gorca_model::ConnectorId(1),
            serial: 7,
        };
        live.path_bridge = Some(PathBridge {
            app,
            resolver: rec.clone() as Arc<dyn PathResolver>,
        });
        let path = "/org/a11y/atspi/accessible/42";
        let pk = live.paths.intern(path);
        let local = gorca_dbus::drain::local_id(path);
        let mut node = SrcNode::placeholder(SrcNodeId(pk.0));
        node.local = Some(local);
        let doc = FetchedDoc {
            block: gorca_doc_source_api::TreeBlock {
                root: node.id,
                completeness: gorca_doc_source_api::Completeness::Roles,
                nodes: vec![node],
                children: Vec::new(),
            },
            keys: vec![pk],
            raw_roles: vec![0],
            child_counts: vec![0],
            roots: vec![0],
            timings: FetchTimings::default(),
            incomplete: false,
            unread: Vec::new(),
        };
        register_locals(&mut live, &doc);
        let seen = rec.seen.lock().unwrap();
        assert_eq!(
            seen.as_slice(),
            &[(NodeKey { app, local }, path.to_owned())],
            "the source's fetched node is remembered under the same key Locate will receive"
        );
        assert_eq!(live.locals.get(&local).copied(), Some(pk));
    }

    /// B20-S1: a probe that outlives the first-content head start must not be detached; its
    /// late positive result still marks the document and emits `DocHint::PrivateWindow`.
    #[tokio::test]
    async fn a_late_positive_privacy_answer_is_kept_after_the_initial_wait() {
        let mut live = live_for_test();
        let (ctx, mut rx) = ctx_for_test();
        let path = "/org/a11y/atspi/accessible/4".to_owned();
        let expected_window = NodeKey {
            app: ctx.app,
            local: gorca_dbus::drain::local_id(&path),
        };
        let p = path.clone();
        let delay = PRIVACY_WAIT + Duration::from_millis(50);
        let mut job: Option<PrivacyJob> = Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            Detection::Private(privacy::PrivateWindow {
                path: p,
                mark: privacy::PrivateMark::ChromiumTitle,
            })
        }));
        let t0 = Instant::now();
        AtspiDocSource::settle_privacy_initial(&mut live, &ctx, &mut job).await;
        assert!(
            job.is_some(),
            "the still-running probe handle must be kept, not detached"
        );
        assert!(
            live.private.is_none(),
            "no verdict before the probe finishes"
        );
        assert!(
            rx.deltas.try_recv().is_err(),
            "no private hint before the probe answers"
        );
        assert!(
            t0.elapsed() >= PRIVACY_WAIT,
            "the build waited the bounded head start"
        );

        // The main loop awaits the kept handle and applies its late positive result.
        let d = job.take().unwrap().await.unwrap();
        AtspiDocSource::on_privacy_result(&mut live, &ctx, d);
        assert_eq!(live.private, Some(expected_window));
        let delta = rx.deltas.try_recv().unwrap();
        assert!(
            matches!(delta, DocDelta::Hint(DocHint::PrivateWindow { window }) if window == expected_window),
            "a late positive answer emits the private-window hint: {delta:?}"
        );
    }
}
