// SPDX-License-Identifier: GPL-3.0-or-later
//! Preview commands and Reader-side field cache glue (ADR-0036 §4.1–4.2, §5.2–5.3).

use std::sync::Arc;
use std::time::Instant;

use gorca_doc::web::DocRead;
use gorca_graph::{GraphMeta, GraphScope};
use gorca_i18n::{MsgId as M, t};
use gorca_model::sem::SemRole;
use gorca_model::{DocId, Lookup, NodeKey, PropMask};
use gorca_present::{Arg, Content};
use gorca_represent::tables::ReqClass;
use gorca_represent::units::{Availability, Milli};
use gorca_represent::{CoverageStatus, FieldSnapshot};

use super::{
    CacheLookup, DEFAULT_CONTEXT, ReprReply, ScopeField, ScopeSource, SemanticAlt, SemanticAltKind,
    SemanticAltLookup,
};
use crate::browse::WebMode;
use crate::browse::present::element_label;
use crate::chooser::ChooserSource;
use crate::chooser::sources::coverage::{CoverageSource, class_title, relation_title};
use crate::chooser::sources::related::RelatedSource;
use crate::mode::Mode;
use crate::present::entry_of;
use crate::present::node::is_secret;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};
use crate::review::JumpReason;
use crate::review::cursor::ReviewNode;
use crate::review::desktop;
use crate::speakable;

/// Deterministic summary of one field used by `info.coverage` and tests.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CoverageReport {
    /// Counted content nodes: Covered + Partial + Uncovered + Unknown (redacted and structural
    /// nodes are excluded, ADR-0036 §3.4).
    pub total: u32,
    pub covered: u32,
    pub partial: u32,
    pub uncovered: u32,
    pub unknown: u32,
    pub excluded_structural: u32,
    pub redacted: u32,
    pub truncated: bool,
}

/// Report of the nearest covered alternative to a node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CoverageAlternativeReport {
    pub index: u32,
    pub distance: u32,
}

impl CoverageReport {
    #[must_use]
    pub fn from_snapshot(field: &FieldSnapshot) -> Self {
        let c = field.summary.counts_by_status;
        Self {
            total: c[0]
                .saturating_add(c[1])
                .saturating_add(c[2])
                .saturating_add(c[5]),
            covered: c[0],
            partial: c[1],
            uncovered: c[2],
            excluded_structural: c[3],
            redacted: c[4],
            unknown: c[5],
            truncated: field.truncated(),
        }
    }
}

#[must_use]
pub fn coverage_alternative_report(
    field: &FieldSnapshot,
    index: u32,
) -> Option<CoverageAlternativeReport> {
    field.alternative(index).map(|a| CoverageAlternativeReport {
        index: a.target,
        distance: u32::from(a.hops),
    })
}

/// Resolved live context of a preview command: the cheap source the worker may read, the
/// document handle when the scope is a document, and the current review node when one exists.
pub(crate) struct CoverageContext {
    pub source: ScopeSource,
    pub doc: Option<(DocId, DocRead)>,
    pub current: Option<ReviewNode>,
}

impl Reader {
    /// Availability vector for the field key: speech is active when on and not paused; braille
    /// when enabled and its sink link is Ready; layout is never active in 0.6.0.
    pub(crate) fn representation_availability(&self) -> Availability {
        let speech = if self.cmd.speech_on && !self.cmd.paused {
            Milli::ONE
        } else {
            Milli::ZERO
        };
        let braille = if self.braille_ready() {
            Milli::ONE
        } else {
            Milli::ZERO
        };
        [speech, braille, Milli::ZERO]
    }

    /// Real application metadata for a document scope (X-5 latch, stable app id and toolkit),
    /// mirroring `review/graph.rs` and including the directory's immediate sensitive latch.
    fn document_graph_meta(&self, app: gorca_model::AppId) -> GraphMeta {
        let mut meta = self
            .dir
            .handle(app)
            .map(|h| h.graph_meta())
            .unwrap_or_default();
        if self.dir.app_sensitive(app) {
            meta.app_sensitive = true;
        }
        meta
    }

    /// Desktop-scope coverage context over the current surfaces (no focus surface fallback).
    fn desktop_coverage_context(&self, current: Option<ReviewNode>) -> Option<CoverageContext> {
        let parts = crate::review::graph::desktop_parts(&self.dir);
        if parts.is_empty() {
            return None;
        }
        Some(CoverageContext {
            source: ScopeSource::Desktop(parts),
            doc: None,
            current,
        })
    }

    /// Resolve the scope selected by the current mode (ADR-0036 §4.1). `None` means no scope is
    /// available and the command says "no coverage available".
    pub(crate) fn coverage_context(&self) -> Option<CoverageContext> {
        match self.mode {
            Mode::Review { cursor, .. } => match cursor.nav {
                ReviewNode::Doc { doc, node } => {
                    let web = self.web.as_ref()?;
                    let h = web.docs.get(doc)?;
                    let meta = self.document_graph_meta(h.app);
                    Some(CoverageContext {
                        source: ScopeSource::Document(doc, h.read.clone(), meta),
                        doc: Some((doc, h.read.clone())),
                        current: Some(ReviewNode::Doc { doc, node }),
                    })
                }
                ReviewNode::Node(k) => {
                    if let Some(surface) = desktop::surface_containing(&self.dir, k)
                        && let Some(handle) = self.dir.handle(surface.app)
                    {
                        return Some(CoverageContext {
                            source: ScopeSource::Surface(surface, handle),
                            doc: None,
                            current: Some(ReviewNode::Node(k)),
                        });
                    }
                    self.desktop_coverage_context(Some(ReviewNode::Node(k)))
                }
                ReviewNode::Desktop => self.desktop_coverage_context(Some(ReviewNode::Desktop)),
            },
            Mode::Browse { .. } => {
                let (doc, current) = match self.web_mode() {
                    WebMode::Browse { doc, cur, .. } => (
                        doc,
                        Some(ReviewNode::Doc {
                            doc,
                            node: cur.node,
                        }),
                    ),
                    WebMode::Focus { doc, node, .. } => (doc, Some(ReviewNode::Doc { doc, node })),
                    WebMode::Loading { doc: Some(doc), .. } => (doc, None),
                    WebMode::Loading { doc: None, .. } | WebMode::Inactive => return None,
                };
                let web = self.web.as_ref()?;
                let h = web.docs.get(doc)?;
                let meta = self.document_graph_meta(h.app);
                Some(CoverageContext {
                    source: ScopeSource::Document(doc, h.read.clone(), meta),
                    doc: Some((doc, h.read.clone())),
                    current,
                })
            }
            Mode::Focus => {
                let current = self.current_node();
                if let Some(k) = current
                    && let Some(surface) = desktop::surface_containing(&self.dir, k)
                    && let Some(handle) = self.dir.handle(surface.app)
                {
                    return Some(CoverageContext {
                        source: ScopeSource::Surface(surface, handle),
                        doc: None,
                        current: Some(ReviewNode::Node(k)),
                    });
                }
                self.desktop_coverage_context(current.map(ReviewNode::Node))
            }
            Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        }
    }

    /// Counted content nodes of a field: Covered + Partial + Uncovered + Unknown (redacted and
    /// structural nodes are excluded, ADR-0036 §3.4).
    fn field_content_nodes(field: &ScopeField) -> u32 {
        CoverageReport::from_snapshot(&field.snapshot).total
    }

    /// Whether the field contains redacted terminal content (X-7 default off, ADR-0036 §3.4/R-3).
    fn field_has_redacted_terminal(field: &ScopeField) -> bool {
        field
            .snapshot
            .identities
            .iter()
            .any(|id| id.redacted && id.role == SemRole::Terminal.code())
    }

    /// Privacy boundary when a field has no counted content because every content node was
    /// redacted. Terminal content (X-7 off) gets its own explanation instead of misleading
    /// zero counts.
    fn field_privacy_boundary(field: &ScopeField) -> Option<M> {
        if Self::field_content_nodes(field) != 0 {
            return None;
        }
        let redacted = field
            .snapshot
            .summary
            .counts_by_status
            .get(CoverageStatus::Redacted.code() as usize)
            .copied()
            .unwrap_or(0);
        if redacted == 0 {
            return None;
        }
        Some(if Self::field_has_redacted_terminal(field) {
            M::CoverageTerminalExcluded
        } else {
            M::CoveragePrivacyExcluded
        })
    }

    /// Whether `k` is a terminal widget or belongs to its subtree.
    pub(crate) fn node_in_terminal(&self, mut k: NodeKey) -> bool {
        let app = k.app;
        for _ in 0..64 {
            let Lookup::Hit(v) = self.dir.view(k) else {
                return false;
            };
            if crate::nodekind::role_of(&v.snap) == SemRole::Terminal {
                return true;
            }
            if !v.snap.have().contains(PropMask::PARENT) {
                return false;
            }
            let Some(parent) = v.snap.parent() else {
                return false;
            };
            if parent.app != app {
                return false;
            }
            k = parent;
        }
        false
    }

    fn context_current_in_terminal(&self, ctx: &CoverageContext) -> bool {
        matches!(ctx.current, Some(ReviewNode::Node(k)) if self.node_in_terminal(k))
    }

    /// Privacy boundary for coverage commands: a redacted-only field, or an empty-content field
    /// whose live current node is terminal content.
    fn coverage_privacy_boundary(&self, ctx: &CoverageContext, field: &ScopeField) -> Option<M> {
        if let Some(boundary) = Self::field_privacy_boundary(field) {
            return Some(boundary);
        }
        let report = CoverageReport::from_snapshot(&field.snapshot);
        let current_terminal = self.context_current_in_terminal(ctx);
        if current_terminal && report.covered.saturating_add(report.partial) == 0 {
            return Some(M::CoverageTerminalExcluded);
        }
        None
    }

    /// Whether the current scope has no content map/related query because its content is
    /// redacted terminal scope (X-7 off).
    pub(crate) fn terminal_scope_excluded(&self, ctx: &CoverageContext) -> bool {
        if self.context_current_in_terminal(ctx) {
            return true;
        }
        let availability = self.representation_availability();
        let epoch = self.representation.epoch();
        if let CacheLookup::Ready(field) =
            self.representation
                .peek(&ctx.source, epoch, &availability, &DEFAULT_CONTEXT)
        {
            return Self::field_content_nodes(&field) == 0
                && Self::field_has_redacted_terminal(&field);
        }
        false
    }

    /// Speak one preview boundary sentence (primary command outcome, exempt from report.*).
    pub(crate) fn say_preview_boundary(&mut self, id: M, fx: &mut ReaderEffects) {
        self.preview_word(id, fx);
    }

    fn preview_word(&mut self, id: M, fx: &mut ReaderEffects) {
        self.say_preview_words(&[id], fx);
    }

    /// Speak several preview boundary sentences as one presentation (no cancel storm).
    fn say_preview_words(&mut self, ids: &[M], fx: &mut ReaderEffects) {
        if ids.is_empty() {
            return;
        }
        let contents: Vec<Content> = ids.iter().map(|id| Content::word(*id)).collect();
        let ir = Self::preview_ir(contents);
        self.say_preview_ir(&ir, fx);
    }

    /// The Preview gate is open exactly when the effective representation flag is on.
    pub(crate) fn preview_gate_open(&self) -> bool {
        self.representation.is_enabled()
    }

    /// Why a preview command cannot run (for learn-mode notes): closed, or planned.
    pub(crate) fn preview_gate_note(&self, gate: crate::commands::RuntimeGate) -> bool {
        match gate {
            crate::commands::RuntimeGate::Preview => self.representation.is_enabled(),
            crate::commands::RuntimeGate::Related => self.representation.related_enabled(),
            crate::commands::RuntimeGate::Summaries => self.representation.summaries_enabled(),
            crate::commands::RuntimeGate::ExperienceMap => self.experience.experience_map_enabled(),
            crate::commands::RuntimeGate::Map => self.representation.map_surface_enabled(),
            crate::commands::RuntimeGate::Pointer | crate::commands::RuntimeGate::VirtualCopy => {
                true
            }
        }
    }

    /// `info.coverage` (ADR-0036 §4.1): compact orientation summary; ×2 adds role classes and
    /// the current node's nearest covered alternative. Cold cache warms and returns at once.
    pub(crate) fn cmd_info_coverage(&mut self, repeat: u8, fx: &mut ReaderEffects) {
        if !self.preview_gate_open() {
            self.preview_word(M::PreviewDisabled, fx);
            return;
        }
        let Some(ctx) = self.coverage_context() else {
            self.preview_word(M::CoverageNoScope, fx);
            return;
        };
        let availability = self.representation_availability();
        let context = DEFAULT_CONTEXT;
        let epoch = self.representation.epoch();
        let field = match self
            .representation
            .lookup(&ctx.source, epoch, &availability, &context)
        {
            CacheLookup::Ready(field) => field,
            CacheLookup::Pending => {
                self.preview_word(M::CoverageNotReady, fx);
                return;
            }
            CacheLookup::Failed(_) => {
                // Boundary first; the next explicit command retries the expired/failed state.
                let _ = self.representation.lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                );
                self.preview_word(M::CoverageUnavailable, fx);
                return;
            }
            CacheLookup::Disabled => {
                self.preview_word(M::PreviewDisabled, fx);
                return;
            }
            CacheLookup::Missing => {
                match self.representation.lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                ) {
                    CacheLookup::Failed(_) => self.preview_word(M::CoverageUnavailable, fx),
                    CacheLookup::Ready(_)
                    | CacheLookup::Pending
                    | CacheLookup::Missing
                    | CacheLookup::Disabled => self.preview_word(M::CoverageNotReady, fx),
                }
                return;
            }
        };
        if field.snapshot.node_count() == 0 {
            self.preview_word(M::CoverageNoScope, fx);
            return;
        }
        if let Some(boundary) = self.coverage_privacy_boundary(&ctx, &field) {
            self.preview_word(boundary, fx);
            return;
        }
        let contents = self.coverage_summary_contents(&field, &ctx, repeat >= 2);
        let ir = Self::preview_ir(contents);
        self.say_preview_ir(&ir, fx);
    }

    fn coverage_summary_contents(
        &self,
        field: &ScopeField,
        ctx: &CoverageContext,
        detailed: bool,
    ) -> Vec<Content> {
        let snapshot = &field.snapshot;
        let summary = &snapshot.summary;
        let scope = match ctx.source.scope() {
            GraphScope::Document(_) => t(M::CoverageScopeDocument),
            GraphScope::Surface(_) => t(M::CoverageScopeWindow),
            GraphScope::Desktop => t(M::CoverageScopeDesktop),
        };
        let count = |status: CoverageStatus| -> i64 {
            i64::from(
                summary
                    .counts_by_status
                    .get(status.code() as usize)
                    .copied()
                    .unwrap_or(0),
            )
        };
        let content_nodes = count(CoverageStatus::Covered)
            .saturating_add(count(CoverageStatus::Partial))
            .saturating_add(count(CoverageStatus::Uncovered))
            .saturating_add(count(CoverageStatus::Unknown));
        let mut out = vec![Content::msg(
            M::CoverageSummary,
            vec![
                Arg::text("scope", scope),
                Arg::num("nodes", content_nodes),
                Arg::num("covered", count(CoverageStatus::Covered)),
                Arg::num("partial", count(CoverageStatus::Partial)),
                Arg::num("uncovered", count(CoverageStatus::Uncovered)),
                Arg::num("unknown", count(CoverageStatus::Unknown)),
            ],
        )];
        if snapshot.truncated() {
            out.push(Content::word(M::CoverageTruncated));
        }
        if snapshot.channels_mask() == 0 {
            out.push(Content::word(M::CoverageNoChannel));
        }
        if detailed {
            for class in ReqClass::ALL {
                let n = summary
                    .counts_by_class
                    .get(class.code() as usize)
                    .copied()
                    .unwrap_or(0);
                if n == 0 {
                    continue;
                }
                out.push(Content::msg(
                    M::CoverageClassCount,
                    vec![
                        Arg::text("class", t(class_title(class))),
                        Arg::num("n", i64::from(n)),
                    ],
                ));
            }
            let current = ctx.current.and_then(|node| {
                let index = field.index_of(node)?;
                let nf = snapshot.node(index)?;
                let status = nf.status_enum()?;
                Some((index, nf, status))
            });
            let alt = current.and_then(|(index, nf, status)| {
                if status != CoverageStatus::Partial {
                    return None;
                }
                let _ = index;
                let alt = nf.alternative()?;
                self.alternative_contents(ctx, field, alt.target, alt.kind)
            });
            match alt {
                Some(content) => out.push(content),
                None => out.push(Content::word(M::CoverageNoAlternative)),
            }
            if self.representation.semantic_graph_enabled() {
                out.push(self.content_views_content(ctx));
            }
        }
        out
    }

    /// `info.coverage` ×2 content-view count line (ADR-0037 §4.1): warm index shows one
    /// localized counts line; cold requests a build (800 ms) and says not ready yet; failed
    /// builds say unavailable. Never speaks on its own.
    fn content_views_content(&self, ctx: &CoverageContext) -> Content {
        let availability = self.representation_availability();
        let context = DEFAULT_CONTEXT;
        let epoch = self.representation.epoch();
        let counts = |index: &super::RelatedIndex| {
            let c = index.view_counts();
            Content::msg(
                M::CoverageContentViews,
                vec![
                    Arg::num("text", i64::from(c.text)),
                    Arg::num("structure", i64::from(c.structure)),
                    Arg::num("layout", i64::from(c.layout)),
                    Arg::num("code", i64::from(c.code)),
                ],
            )
        };
        match self
            .representation
            .related_lookup(&ctx.source, epoch, &availability, &context)
        {
            super::RelatedLookup::Ready(index) => counts(&index),
            super::RelatedLookup::Pending => Content::word(M::CoverageContentNotReady),
            super::RelatedLookup::Failed(_) => {
                let _ = self.representation.related_lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                    None,
                );
                Content::word(M::CoverageContentUnavailable)
            }
            super::RelatedLookup::Missing => {
                match self.representation.related_lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                    None,
                ) {
                    super::RelatedLookup::Failed(_) | super::RelatedLookup::Disabled => {
                        Content::word(M::CoverageContentUnavailable)
                    }
                    super::RelatedLookup::Ready(_)
                    | super::RelatedLookup::Pending
                    | super::RelatedLookup::Missing => Content::word(M::CoverageContentNotReady),
                }
            }
            super::RelatedLookup::Disabled => Content::word(M::CoverageContentUnavailable),
        }
    }

    fn live_target_label(
        &self,
        ctx: &CoverageContext,
        field: &ScopeField,
        index: u32,
    ) -> Option<(String, String)> {
        let target = field.target(index)?;
        match target.node {
            ReviewNode::Doc { doc, node } => {
                let (source_doc, read) = ctx.doc.as_ref()?;
                if *source_doc != doc {
                    return None;
                }
                read.with(|d| {
                    let view = d.node(node)?;
                    if speakable::secret(d, node) || speakable::node_is_secret(&view) {
                        return None;
                    }
                    let label = element_label(d, node);
                    let label = if label.trim().is_empty() {
                        t(M::WordObject).to_owned()
                    } else {
                        label.to_string()
                    };
                    let role = view
                        .sem_ref()
                        .and_then(|e| gorca_present::role_word_of(e, true))
                        .map_or_else(|| t(M::WordObject), t)
                        .to_owned();
                    Some((label, role))
                })
            }
            ReviewNode::Node(k) => {
                let Lookup::Hit(v) = self.dir.view(k) else {
                    return None;
                };
                let entry = entry_of(&v.snap);
                if is_secret(&entry, &v.snap) {
                    return None;
                }
                let role = crate::review::zone::role_word(&v.snap, false).to_owned();
                let name = entry.name.as_deref().unwrap_or("").trim();
                let label = if name.is_empty() {
                    role.clone()
                } else {
                    name.to_owned()
                };
                Some((label, role))
            }
            ReviewNode::Desktop => None,
        }
    }

    fn alternative_contents(
        &self,
        ctx: &CoverageContext,
        field: &ScopeField,
        target: u32,
        kind: gorca_graph::EdgeKind,
    ) -> Option<Content> {
        let (label, role) = self.live_target_label(ctx, field, target)?;
        Some(Content::msg(
            M::CoverageAlternativeFound,
            vec![
                Arg::text("relation", t(relation_title(kind))),
                Arg::text("label", &label),
                Arg::text("role", &role),
            ],
        ))
    }

    fn alternative_for_current(
        &self,
        ctx: &CoverageContext,
        field: &ScopeField,
    ) -> Option<(u32, gorca_graph::EdgeKind)> {
        let current = ctx.current?;
        let index = field.index_of(current)?;
        let nf = field.snapshot.node(index)?;
        if nf.status_enum() != Some(CoverageStatus::Partial) {
            return None;
        }
        let alt = nf.alternative()?;
        self.live_target_label(ctx, field, alt.target)?;
        Some((alt.target, alt.kind))
    }

    /// `browse.coverage_alternative` (ADR-0036 §4.1): jump to the precomputed nearest covered
    /// alternative and speak it through the normal review presentation.
    pub(crate) fn cmd_browse_coverage_alternative(&mut self, fx: &mut ReaderEffects) {
        if !self.preview_gate_open() {
            self.preview_word(M::PreviewDisabled, fx);
            return;
        }
        let Some(ctx) = self.coverage_context() else {
            self.preview_word(M::CoverageNoScope, fx);
            return;
        };
        let availability = self.representation_availability();
        let context = DEFAULT_CONTEXT;
        let epoch = self.representation.epoch();
        let field = match self
            .representation
            .lookup(&ctx.source, epoch, &availability, &context)
        {
            CacheLookup::Ready(field) => field,
            CacheLookup::Pending => {
                self.preview_word(M::CoverageNotReady, fx);
                return;
            }
            CacheLookup::Failed(_) => {
                let _ = self.representation.lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                );
                self.preview_word(M::CoverageUnavailable, fx);
                return;
            }
            CacheLookup::Disabled => {
                self.preview_word(M::PreviewDisabled, fx);
                return;
            }
            CacheLookup::Missing => {
                match self.representation.lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                ) {
                    CacheLookup::Failed(_) => self.preview_word(M::CoverageUnavailable, fx),
                    CacheLookup::Ready(_)
                    | CacheLookup::Pending
                    | CacheLookup::Missing
                    | CacheLookup::Disabled => self.preview_word(M::CoverageNotReady, fx),
                }
                return;
            }
        };
        if let Some(boundary) = self.coverage_privacy_boundary(&ctx, &field) {
            self.preview_word(boundary, fx);
            return;
        }
        if let Some(ReviewNode::Node(k)) = ctx.current
            && self.node_in_terminal(k)
        {
            self.preview_word(M::CoverageTerminalExcluded, fx);
            return;
        }
        let current_status = ctx.current.and_then(|node| {
            let index = field.index_of(node)?;
            let status = field.snapshot.node(index)?.status_enum()?;
            Some((index, status))
        });
        if let Some((field_node, CoverageStatus::Uncovered)) = current_status
            && self.representation.semantic_alternative_enabled()
        {
            self.browse_semantic_alternative(&ctx, &field, field_node, availability, epoch, fx);
            return;
        }
        let Some((target, kind)) = self.alternative_for_current(&ctx, &field) else {
            self.preview_word(M::CoverageNoAlternative, fx);
            return;
        };
        let Some(target_ref) = field.target(target) else {
            self.preview_word(M::CoverageNoAlternative, fx);
            return;
        };
        let relation_content = self.alternative_contents(&ctx, &field, target, kind);
        if self.review_jump_to(target_ref.jump_target(), JumpReason::Graph, fx) {
            if let Some(content) = relation_content {
                let ir = Self::preview_ir(vec![content]);
                self.say_preview_ir(&ir, fx);
            } else {
                self.speak_jump_destination(target_ref.node, fx);
            }
        } else {
            self.preview_word(M::CoverageUnavailable, fx);
        }
    }

    /// `browse.coverage_alternative` for an `Uncovered` source with `semantic_alternative`
    /// active (ADR-0037 §3.7): lazy worker job with 250 ms deadline, side-cache lookup,
    /// distinct wording, fail-closed target validation, and no late speech.
    fn browse_semantic_alternative(
        &mut self,
        ctx: &CoverageContext,
        field: &Arc<ScopeField>,
        field_node: u32,
        availability: Availability,
        epoch: gorca_model::Epoch,
        fx: &mut ReaderEffects,
    ) {
        let context = DEFAULT_CONTEXT;
        let current = ctx.current;
        // The semantic-alt job is independent of the Related index: use a warm content index
        // when present, otherwise queue the semantic-alt job directly with `index: None` so
        // StructuralRelated is still available on a cold/pending/failed/disabled Related cache.
        let (index, related_node) =
            match self
                .representation
                .related_lookup(&ctx.source, epoch, &availability, &context)
            {
                super::RelatedLookup::Ready(index) => {
                    let related_node = current.and_then(|node| index.index_of(node));
                    (Some(index), related_node)
                }
                super::RelatedLookup::Pending
                | super::RelatedLookup::Missing
                | super::RelatedLookup::Failed(_)
                | super::RelatedLookup::Disabled => (None, None),
            };
        match self.representation.semantic_alt_lookup(
            &ctx.source,
            epoch,
            &availability,
            &context,
            field_node,
        ) {
            SemanticAltLookup::Ready(alt) => {
                self.activate_semantic_alternative(ctx, field, alt, fx);
            }
            SemanticAltLookup::Pending => {
                self.preview_word(M::CoverageSemanticNotReady, fx);
            }
            SemanticAltLookup::Missing | SemanticAltLookup::Failed(_) => {
                match self.representation.semantic_alt_or_request(
                    &ctx.source,
                    epoch,
                    &availability,
                    &context,
                    Arc::clone(field),
                    index,
                    field_node,
                    related_node,
                ) {
                    SemanticAltLookup::Ready(alt) => {
                        self.activate_semantic_alternative(ctx, field, alt, fx);
                    }
                    SemanticAltLookup::Pending | SemanticAltLookup::Missing => {
                        self.preview_word(M::CoverageSemanticNotReady, fx);
                    }
                    SemanticAltLookup::Failed(_) | SemanticAltLookup::Disabled => {
                        self.preview_word(M::CoverageUnavailable, fx);
                    }
                }
            }
            SemanticAltLookup::Disabled => {
                self.preview_word(M::CoverageNoAlternative, fx);
            }
        }
    }

    fn activate_semantic_alternative(
        &mut self,
        ctx: &CoverageContext,
        field: &ScopeField,
        alt: Option<SemanticAlt>,
        fx: &mut ReaderEffects,
    ) {
        let Some(alt) = alt else {
            self.preview_word(M::CoverageNoAlternative, fx);
            return;
        };
        // Fail closed if the target disappeared, stopped being Covered/non-redacted, or became
        // secret before activation.
        let target_ok = field
            .snapshot
            .node(alt.target)
            .and_then(gorca_represent::NodeField::status_enum)
            == Some(CoverageStatus::Covered)
            && !field.identity(alt.target).is_some_and(|id| id.redacted);
        let Some((label, role)) = target_ok
            .then(|| self.live_target_label(ctx, field, alt.target))
            .flatten()
        else {
            self.preview_word(M::CoverageNoAlternative, fx);
            return;
        };
        let Some(target_ref) = field.target(alt.target) else {
            self.preview_word(M::CoverageNoAlternative, fx);
            return;
        };
        let message = match alt.kind {
            SemanticAltKind::ContentSimilar if alt.inferred_mask != 0 => {
                M::CoverageSemanticSimilarInferred
            }
            SemanticAltKind::ContentSimilar => M::CoverageSemanticSimilar,
            SemanticAltKind::StructuralRelated => M::CoverageSemanticNearby,
        };
        let content = Content::msg(
            message,
            vec![Arg::text("label", &label), Arg::text("role", &role)],
        );
        if self.review_jump_to(target_ref.jump_target(), JumpReason::Graph, fx) {
            let ir = Self::preview_ir(vec![content]);
            self.say_preview_ir(&ir, fx);
        } else {
            self.preview_word(M::CoverageUnavailable, fx);
        }
    }

    /// `browse.coverage_list` (ADR-0036 §4.1): open the "Scope coverage" chooser; cold cache
    /// opens pending and the worker reply retries the first page.
    pub(crate) fn cmd_browse_coverage_list(&mut self, fx: &mut ReaderEffects) {
        if !self.preview_gate_open() {
            self.preview_word(M::PreviewDisabled, fx);
            return;
        }
        let Some(ctx) = self.coverage_context() else {
            self.preview_word(M::CoverageNoScope, fx);
            return;
        };
        let availability = self.representation_availability();
        let context = DEFAULT_CONTEXT;
        let epoch = self.representation.epoch();
        if let CacheLookup::Ready(field) =
            self.representation
                .peek(&ctx.source, epoch, &availability, &context)
        {
            if field.snapshot.node_count() == 0 {
                self.preview_word(M::CoverageNoItems, fx);
                return;
            }
            if let Some(boundary) = self.coverage_privacy_boundary(&ctx, &field) {
                self.preview_word(boundary, fx);
                return;
            }
        }
        let source = CoverageSource::new(
            self.representation.clone(),
            ctx.source.clone(),
            epoch,
            availability,
            context,
            Arc::clone(&self.dir),
            ctx.doc.clone(),
            ctx.current,
        );
        if source.categories().is_empty() {
            self.preview_word(M::CoverageNoItems, fx);
            return;
        }
        self.open_coverage_chooser(Box::new(source), fx);
    }

    /// `browse.related` (ADR-0036 §4.1, §5.2): open the "Related here" chooser for the current
    /// node/block. Cold builds/queries open pending and the worker reply retries the first page.
    /// A partial index is disclosed before the list; no eligible/current vector says
    /// "no related content"; a failed worker shows "related unavailable".
    pub(crate) fn cmd_browse_related(&mut self, fx: &mut ReaderEffects) {
        if !self.preview_gate_open() || !self.representation.related_enabled() {
            self.preview_word(M::PreviewDisabled, fx);
            return;
        }
        if !self.representation.related_available() {
            self.preview_word(M::RelatedUnavailable, fx);
            return;
        }
        let Some(ctx) = self.coverage_context() else {
            self.preview_word(M::RelatedUnavailable, fx);
            return;
        };
        let current = ctx.current;
        if let Some(ReviewNode::Node(k)) = current
            && self.node_in_terminal(k)
        {
            self.preview_word(M::RelatedTerminalExcluded, fx);
            return;
        }
        if self.terminal_scope_excluded(&ctx) {
            self.preview_word(M::RelatedTerminalExcluded, fx);
            return;
        }
        if matches!(current, None | Some(ReviewNode::Desktop)) {
            self.preview_word(M::RelatedNoContent, fx);
            return;
        }
        let availability = self.representation_availability();
        let context = DEFAULT_CONTEXT;
        let epoch = self.representation.epoch();
        match self
            .representation
            .related_lookup(&ctx.source, epoch, &availability, &context)
        {
            super::RelatedLookup::Ready(index) => {
                let Some(current) = current else {
                    self.preview_word(M::RelatedNoContent, fx);
                    return;
                };
                let Some(node_index) = index.index_of(current) else {
                    self.preview_word(M::RelatedNoContent, fx);
                    return;
                };
                if !index.has_query(node_index) {
                    self.preview_word(M::RelatedNoContent, fx);
                    return;
                }
                let mut boundaries: Vec<M> = Vec::new();
                if index.is_partial() {
                    boundaries.push(M::RelatedIndexPartial);
                }
                if index.is_content()
                    && matches!(
                        self.representation.related_query(
                            &ctx.source,
                            epoch,
                            &availability,
                            &context,
                            node_index,
                        ),
                        super::RelatedQueryLookup::Ready(ranking) if ranking.inferred_mask != 0
                    )
                {
                    boundaries.push(M::RelatedInferred);
                }
                self.say_preview_words(&boundaries, fx);
            }
            super::RelatedLookup::Failed(_) => {
                let _ = self.representation.related_lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                    current,
                );
                self.preview_word(M::RelatedUnavailable, fx);
                return;
            }
            super::RelatedLookup::Disabled => {
                self.preview_word(M::RelatedUnavailable, fx);
                return;
            }
            super::RelatedLookup::Pending | super::RelatedLookup::Missing => {
                match self.representation.related_lookup_or_request(
                    ctx.source.clone(),
                    epoch,
                    &availability,
                    &context,
                    current,
                ) {
                    super::RelatedLookup::Pending | super::RelatedLookup::Ready(_) => {}
                    super::RelatedLookup::Failed(_)
                    | super::RelatedLookup::Disabled
                    | super::RelatedLookup::Missing => {
                        self.preview_word(M::RelatedUnavailable, fx);
                        return;
                    }
                }
            }
        }
        let source = RelatedSource::new(
            self.representation.clone(),
            ctx.source.clone(),
            epoch,
            availability,
            context,
            Arc::clone(&self.dir),
            ctx.doc.clone(),
            current,
        );
        self.open_related_chooser(Box::new(source), fx);
    }

    /// `browse.gist` (ADR-0036 §3.9, 0.9c): deterministic extractive MMR over the current
    /// document. Always discloses scope and length, drops secret/redacted blocks fail-closed,
    /// never summarizes a non-document scope, and expands on the second press.
    pub(crate) fn cmd_browse_gist(&mut self, repeat: u8, fx: &mut ReaderEffects) {
        if !self.representation.summaries_enabled() {
            self.preview_word(M::PreviewDisabled, fx);
            return;
        }
        let Some(ctx) = self.coverage_context() else {
            self.preview_word(M::GistUnavailable, fx);
            return;
        };
        let Some((_, read)) = ctx.doc.clone() else {
            self.preview_word(M::GistUnavailable, fx);
            return;
        };
        let params = gorca_content::GistParams::v1();
        let expanded = repeat >= 2;
        // Bounded synchronous extraction: never silently summarize a prefix. Overflow is
        // reported explicitly with the limit rather than looking like an empty document.
        let (candidates, too_large): (Vec<gorca_content::GistCandidate>, bool) = read.with(|d| {
            let mut out: Vec<gorca_content::GistCandidate> = Vec::new();
            for id in d.preorder() {
                let Some(v) = d.node(id) else {
                    continue;
                };
                if v.flags.contains(gorca_doc::web::NodeFlags::HIDDEN) {
                    continue;
                }
                let has_text = v
                    .text
                    .or_else(|| {
                        v.cats
                            .intersects(gorca_doc::web::Cat::HEADING)
                            .then_some(v.name)
                            .flatten()
                    })
                    .is_some_and(|t| !t.trim().is_empty());
                if !has_text {
                    continue;
                }
                if out.len() >= params.max_candidates {
                    out.clear();
                    return (out, true);
                }
                let idx = u32::try_from(out.len()).unwrap_or(u32::MAX);
                if speakable::secret(d, id) {
                    out.push(gorca_content::GistCandidate {
                        source_index: idx,
                        text: String::new(),
                        secret: true,
                        redacted: false,
                    });
                    continue;
                }
                let text = v
                    .text
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| {
                        v.cats
                            .intersects(gorca_doc::web::Cat::HEADING)
                            .then_some(v.name)
                            .flatten()
                            .filter(|t| !t.trim().is_empty())
                    })
                    .unwrap_or("");
                out.push(gorca_content::GistCandidate {
                    source_index: idx,
                    text: text.to_owned(),
                    secret: false,
                    redacted: false,
                });
            }
            (out, false)
        });
        if too_large {
            let max = i64::try_from(params.max_candidates).unwrap_or(i64::MAX);
            let ir = Self::preview_ir(vec![Content::msg(
                M::GistTooLarge,
                vec![Arg::num("max", max)],
            )]);
            self.say_preview_ir(&ir, fx);
            return;
        }
        let Ok(gist) = gorca_content::extractive_gist(
            &candidates,
            gorca_content::GistScopeKind::Document,
            expanded,
            &params,
        ) else {
            self.preview_word(M::GistUnavailable, fx);
            return;
        };
        if gist.sentences.is_empty() {
            self.preview_word(M::GistNoContent, fx);
            return;
        }
        let scope = t(M::GistScopeDocument);
        let disclosure = gist.disclosure;
        let mut contents = vec![Content::msg(
            if expanded {
                M::GistDisclosureExpanded
            } else {
                M::GistDisclosure
            },
            vec![
                Arg::text("scope", scope),
                Arg::num("included", i64::from(disclosure.included_sentences)),
                Arg::num("available", i64::from(disclosure.available_sentences)),
            ],
        )];
        if !expanded && disclosure.truncated {
            contents.push(Content::word(M::GistExpandHint));
        }
        let filtered = disclosure
            .filtered_secret
            .saturating_add(disclosure.filtered_redacted);
        if filtered > 0 {
            contents.push(Content::msg(
                M::GistFiltered,
                vec![Arg::num("n", i64::from(filtered))],
            ));
        }
        for sentence in &gist.sentences {
            contents.push(Content::Text(Arc::from(sentence.text.as_str())));
        }
        let ir = Self::preview_ir(contents);
        self.say_preview_ir(&ir, fx);
    }

    fn retry_chooser_page(&mut self, id: crate::mode::ChooserId, fx: &mut ReaderEffects) {
        let events = self
            .chooser
            .as_mut()
            .filter(|c| c.id() == id)
            .map(crate::chooser::Chooser::retry_pending)
            .unwrap_or_default();
        if !events.is_empty() {
            self.after_chooser_events(events, fx);
        }
    }

    /// Apply a completed worker reply to the cache; if a preview chooser is waiting, retry its
    /// pending page. Never speaks on its own except the explicit related partial disclosure or
    /// failure boundary for an open related chooser.
    pub(crate) fn on_repr_reply(&mut self, reply: &ReprReply, fx: &mut ReaderEffects) {
        let accepted = self.representation.complete(reply);
        if !accepted {
            return;
        }
        if self.map.is_enabled()
            && let ReprReply::RelatedBuilt { index, .. } = reply
            && index.is_content()
        {
            let _ = self.map.request(index.key, Arc::clone(index));
        }
        let related_id = self
            .related_chooser
            .filter(|id| self.chooser.as_ref().is_some_and(|c| c.id() == *id));
        if let Some(id) = related_id {
            match reply {
                ReprReply::RelatedBuilt { index, query, .. } => {
                    let mut boundaries: Vec<M> = Vec::new();
                    if index.is_partial() {
                        boundaries.push(M::RelatedIndexPartial);
                    }
                    if index.is_content()
                        && query
                            .as_ref()
                            .is_some_and(|(_, ranking)| ranking.inferred_mask != 0)
                    {
                        boundaries.push(M::RelatedInferred);
                    }
                    self.say_preview_words(&boundaries, fx);
                }
                ReprReply::RelatedQueried { ranking, .. } => {
                    if ranking.inferred_mask != 0 {
                        self.say_preview_words(&[M::RelatedInferred], fx);
                    }
                }
                ReprReply::RelatedBuildFailed { .. } | ReprReply::RelatedQueryFailed { .. } => {
                    self.say_preview_boundary(M::RelatedUnavailable, fx);
                    self.close_related_chooser(fx);
                    return;
                }
                ReprReply::Built { .. }
                | ReprReply::Failed { .. }
                | ReprReply::SemanticAltDone { .. }
                | ReprReply::SemanticAltFailed { .. } => return,
            }
            self.retry_chooser_page(id, fx);
            self.arm_preview_deadline(fx);
            return;
        }
        let Some(coverage_id) = self.coverage_chooser else {
            return;
        };
        self.retry_chooser_page(coverage_id, fx);
        self.arm_preview_deadline(fx);
    }

    /// Drop every cached field (privacy epoch bump, masking or config load).
    pub(crate) fn clear_representation_cache(&mut self) {
        let _ = self.representation.bump_epoch();
        self.map.clear();
    }

    /// Arm the Reader timer for the earliest pending preview deadline (+5 ms), so a dead or
    /// stalled worker resolves an open chooser with a boundary instead of hanging in Pending.
    pub(crate) fn arm_preview_deadline(&mut self, fx: &mut ReaderEffects) {
        if matches!(self.mode, Mode::Chooser { .. })
            && let Some(deadline) = self.representation.next_deadline()
        {
            fx.push(ReaderEffect::ArmTimer(
                deadline + crate::representation::READER_DEADLINE_GRACE,
            ));
        }
    }

    /// Reader timer hook for pending preview builds/queries (R-7): expire due states and either
    /// close the open preview chooser with its failure boundary or retry a page that became ready.
    pub(crate) fn preview_timer(&mut self, now: Instant, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Chooser { .. }) {
            return;
        }
        let Some(id) = self.coverage_chooser.or(self.related_chooser) else {
            return;
        };
        if self.chooser.as_ref().is_none_or(|c| c.id() != id) {
            return;
        }
        let expired = self.representation.expire_deadlines(now);
        if expired.fatal > 0 {
            if self.related_chooser == Some(id) {
                self.say_preview_boundary(M::RelatedUnavailable, fx);
                self.close_related_chooser(fx);
            } else {
                self.say_preview_boundary(M::CoverageUnavailable, fx);
                self.close_coverage_chooser(fx);
            }
            return;
        }
        // A pending stale-while-rebuild refresh that merely expired (`expired.pending > 0`)
        // leaves the Ready field served: do not retry the page or re-arm for it. Only a real
        // Building/query deadline still pending justifies another page retry and timer.
        if self.representation.next_deadline().is_some() {
            self.retry_chooser_page(id, fx);
            self.arm_preview_deadline(fx);
        }
    }

    /// Privacy revocation (X-5 latch/X-10 window): drop every derived field/index and close an
    /// open preview chooser whose source still points at the revoked scope.
    pub(crate) fn on_privacy_revoked(&mut self, fx: &mut ReaderEffects) {
        self.clear_representation_cache();
        self.experience_on_privacy_revoked();
        self.map.revoked();
        self.map_on_privacy_revoked(fx);
        let open_preview = self
            .coverage_chooser
            .or(self.related_chooser)
            .or(self.map_chooser)
            .filter(|id| matches!(self.mode, Mode::Chooser { id: current, .. } if current == *id));
        if open_preview.is_some() {
            self.coverage_chooser = None;
            self.related_chooser = None;
            self.map_chooser = None;
            self.on_mode(crate::mode::ModeMsg::ChooserClose, fx);
        }
    }

    /// Drop the cached field of one document (document close) or every surface of an app.
    pub(crate) fn drop_representation_document(&mut self, doc: DocId, fx: &mut ReaderEffects) {
        self.representation.drop_scope(GraphScope::Document(doc));
        self.map.drop_scope(GraphScope::Document(doc));
        // A desktop join may include surfaces of the same browser; drop it conservatively.
        self.representation.drop_scope(GraphScope::Desktop);
        self.map.drop_scope(GraphScope::Desktop);
        self.map_on_scope_dropped(GraphScope::Document(doc), fx);
    }

    pub(crate) fn drop_representation_app(
        &mut self,
        app: gorca_model::AppId,
        fx: &mut ReaderEffects,
    ) {
        self.representation.drop_app(app);
        self.representation.drop_scope(GraphScope::Desktop);
        // Surfaces of the gone app cannot be mapped to scopes cheaply; drop conservatively.
        self.map.clear();
        self.map_on_content_cleared(fx);
    }

    pub(crate) fn drop_representation_surface(
        &mut self,
        surface: gorca_model::NodeKey,
        fx: &mut ReaderEffects,
    ) {
        self.representation.drop_scope(GraphScope::Surface(surface));
        self.map.drop_scope(GraphScope::Surface(surface));
        self.representation.drop_scope(GraphScope::Desktop);
        self.map.drop_scope(GraphScope::Desktop);
        self.map_on_scope_dropped(GraphScope::Surface(surface), fx);
    }
}
