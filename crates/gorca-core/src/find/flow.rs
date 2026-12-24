// SPDX-License-Identifier: GPL-3.0-or-later
//! The find flow: prompt submission, F3 repeat, background results, pending validation and
//! speech for matches (ADR-0034 §2.5, §2.8, §2.10).
//!
//! A find result is applied only if the surface, document revision and cursor are still the ones
//! the search started from. Any key press, mode change, focus change or document revision change
//! cancels the pending find and bumps the generation, so an in-flight job is dropped.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use gorca_doc::web::DocRead;
use gorca_i18n::{MsgId as M, msg, t};
use gorca_model::{DocId, NodeKey};
use gorca_text::fold::fold_search;

use super::{
    FindDir, FindDone, FindJob, FindJobSource, FindListenerHandle, FindOutcome, FindSurface,
    PendingFind, PendingFindState, PendingSurface, build_doc_index, build_review_index,
};
use crate::browse::{WebMode, cursor};
use crate::mode::{Mode, ModeMsg, PromptKind, ReviewCursor, ReviewFrom, ReviewOrigin};
use crate::reader::{Reader, ReaderEffects};
use crate::review::flat::{FlatMove, line_text, pos_at};
use crate::review::model::LineModel;
use crate::review::{ReviewNode, ReviewPos};

/// What [`Reader::find_pick_review_model`] found for a find.
#[derive(Debug)]
pub enum FindModelPick {
    /// A current line model ready to search.
    Ready(Arc<LineModel>),
    /// No usable model yet; a review build was started. The search runs when it finishes.
    Building(crate::review::BuildId),
    /// No focus, a gone surface or a terminal without a ready model.
    Silent,
}

impl Reader {
    /// Where background find results are delivered (the runtime's channel).
    #[must_use]
    pub fn with_find_listener(mut self, listener: Arc<dyn super::FindListener>) -> Self {
        self.find.listener = Some(FindListenerHandle::new(listener));
        self
    }

    /// `browse.find`: open the find prompt with the current base mode as resume mode.
    pub(crate) fn open_find_prompt(&mut self, fx: &mut ReaderEffects) {
        self.open_prompt_kind(PromptKind::Find, fx);
    }

    /// `browse.find_next` / `browse.find_prev`: repeat the last query from the current position.
    pub(crate) fn find_repeat(&mut self, dir: FindDir, fx: &mut ReaderEffects) {
        let Some(query) = self
            .last_find_query
            .clone()
            .filter(|q| !q.trim().is_empty())
        else {
            self.say(t(M::FindNoQuery), fx);
            return;
        };
        self.find_start(query, dir, true, fx);
    }

    /// Submit a query (prompt submit or a find-history choice).
    pub(crate) fn find_submit(&mut self, query: String, fx: &mut ReaderEffects) {
        self.last_find_query = Some(query.clone());
        self.find_start(query, FindDir::Forward, false, fx);
    }

    /// Cancel a pending find: clear it and invalidate any in-flight job.
    pub(crate) fn find_cancel_pending(&mut self) {
        if self.find.pending.take().is_some() {
            self.find.counters.cancelled += 1;
        }
        self.find.bump_generation();
    }

    /// A document changed or went away: drop its cached index and any pending find on it.
    pub(crate) fn find_invalidate_doc(&mut self, doc: DocId) {
        self.find.invalidate_doc(doc);
    }

    /// Start a find from the current surface (or build what it needs first).
    pub(crate) fn find_start(
        &mut self,
        query: String,
        dir: FindDir,
        skip_origin: bool,
        fx: &mut ReaderEffects,
    ) {
        self.find.pending = None;
        let gen_id = self.find.bump_generation();
        let folded_query = fold_search(&query);
        let want_count = self.cmd.effective.report.find_count;
        if folded_query.is_empty() || folded_query.contains('\0') {
            self.say(t(M::FindNoMatches), fx);
            return;
        }
        match self.mode {
            Mode::Browse { doc, .. } => self.find_start_doc(
                doc,
                query,
                folded_query,
                gen_id,
                dir,
                skip_origin,
                want_count,
                fx,
            ),
            Mode::Focus | Mode::Review { .. } => self.find_start_review(
                query,
                folded_query,
                gen_id,
                dir,
                skip_origin,
                want_count,
                fx,
            ),
            Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Map { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn find_start_doc(
        &mut self,
        doc: DocId,
        query: String,
        folded_query: String,
        gen_id: u64,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        fx: &mut ReaderEffects,
    ) {
        let Some(b) = self.web.as_ref() else { return };
        let WebMode::Browse { doc: md, cur, .. } = b.mode else {
            return;
        };
        if md != doc {
            return;
        }
        let Some(h) = b.docs.get(doc) else { return };
        let read = h.read.clone();
        let (rev, cursor_off) =
            read.with(|d| (d.revision(), cursor::offset_of(d, cur).unwrap_or(0)));
        self.find_run_doc(
            doc,
            read,
            rev,
            cursor_off,
            cursor_off,
            query,
            folded_query,
            gen_id,
            dir,
            skip_origin,
            want_count,
            fx,
        );
    }

    /// Run a document-surface find over `read` at `rev` (browse or Document review): the
    /// origin is the document flat offset; a match lands in the cursor of whichever mode is
    /// active when the answer arrives.
    #[allow(clippy::too_many_arguments)]
    fn find_run_doc(
        &mut self,
        doc: DocId,
        read: DocRead,
        rev: u64,
        origin: u32,
        cursor_off: u32,
        query: String,
        folded_query: String,
        gen_id: u64,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        fx: &mut ReaderEffects,
    ) {
        let surface = FindSurface::doc(doc, rev);
        let pending_surface = PendingSurface::Doc {
            doc,
            rev,
            cursor_off,
        };
        let listener = self.find.listener.as_ref().map(FindListenerHandle::arc);
        if let Some(index) = self.find.cached_doc(doc, rev) {
            if index.inline_window() || listener.is_none() {
                self.find.counters.searches += 1;
                self.find.counters.inline_searches += 1;
                let cancel = &self.find.generation;
                let Some(outcome) = index.search_folded(
                    &folded_query,
                    origin,
                    dir,
                    skip_origin,
                    want_count,
                    cancel,
                    gen_id,
                ) else {
                    return;
                };
                self.find_apply_doc(doc, rev, cursor_off, outcome, fx);
            } else {
                let Some(listener) = listener else { return };
                self.find.counters.searches += 1;
                self.find.counters.pool_searches += 1;
                self.find.pending = Some(PendingFindState {
                    find: PendingFind {
                        generation: gen_id,
                        query,
                        folded_query: folded_query.clone(),
                        dir,
                        skip_origin,
                        want_count,
                        origin: super::FindOrigin::Offset(origin),
                        surface: pending_surface,
                    },
                    surface: Some(surface),
                });
                Arc::clone(&self.find.worker).submit(FindJob {
                    generation: gen_id,
                    surface,
                    cancel: Arc::clone(&self.find.generation),
                    folded_query,
                    dir,
                    origin,
                    skip_origin,
                    want_count,
                    source: FindJobSource::Index { index },
                    listener,
                });
            }
            return;
        }
        self.find.counters.searches += 1;
        if let Some(listener) = listener {
            self.find.counters.pool_searches += 1;
            self.find.pending = Some(PendingFindState {
                find: PendingFind {
                    generation: gen_id,
                    query,
                    folded_query: folded_query.clone(),
                    dir,
                    skip_origin,
                    want_count,
                    origin: super::FindOrigin::Offset(origin),
                    surface: pending_surface,
                },
                surface: Some(surface),
            });
            Arc::clone(&self.find.worker).submit(FindJob {
                generation: gen_id,
                surface,
                cancel: Arc::clone(&self.find.generation),
                folded_query,
                dir,
                origin,
                skip_origin,
                want_count,
                source: FindJobSource::Doc {
                    read,
                    expected_rev: rev,
                },
                listener,
            });
        } else {
            self.find.counters.inline_searches += 1;
            let snap = read.snapshot();
            if snap.revision() != rev {
                return;
            }
            let Some(index) = build_doc_index(&snap, &self.find.generation, gen_id) else {
                return;
            };
            drop(snap);
            let index = Arc::new(index);
            self.find.counters.builds += 1;
            if index.is_truncated() {
                self.find.counters.index_truncated += 1;
            }
            self.find.store_doc(doc, rev, Arc::clone(&index));
            let cancel = &self.find.generation;
            let Some(outcome) = index.search_folded(
                &folded_query,
                origin,
                dir,
                skip_origin,
                want_count,
                cancel,
                gen_id,
            ) else {
                return;
            };
            self.find_apply_doc(doc, rev, cursor_off, outcome, fx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn find_start_review(
        &mut self,
        query: String,
        folded_query: String,
        gen_id: u64,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        fx: &mut ReaderEffects,
    ) {
        // Document review (ADR-0035 2.2, 2.3): the lazy document is the search surface; the
        // document index is reused and a match maps back to a Document review line.
        if matches!(self.mode, Mode::Review { .. })
            && let Some((doc, read, rev, origin)) = self.review_doc_find_surface()
        {
            self.find_run_doc(
                doc,
                read,
                rev,
                origin,
                origin,
                query,
                folded_query,
                gen_id,
                dir,
                skip_origin,
                want_count,
                fx,
            );
            return;
        }
        let nav = match self.mode {
            Mode::Review { cursor, .. } => cursor.nav.node(),
            Mode::Focus => self.current_node(),
            Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        };
        match self.find_pick_review_model(fx) {
            FindModelPick::Ready(model) => {
                let (origin, cursor_flat) = match self.mode {
                    Mode::Review { cursor, .. } => match cursor.pos {
                        ReviewPos::Screen(Some(p)) if p.model == model.id => {
                            match super::review::review_flat_at(&model, &p) {
                                Some(flat) => (flat, Some(flat)),
                                None => (0, None),
                            }
                        }
                        ReviewPos::Screen(_)
                        | ReviewPos::Object { .. }
                        | ReviewPos::Document(_) => (
                            match dir {
                                FindDir::Forward => 0,
                                FindDir::Backward => u32::MAX,
                            },
                            None,
                        ),
                    },
                    Mode::Focus => (
                        match dir {
                            FindDir::Forward => 0,
                            FindDir::Backward => u32::MAX,
                        },
                        None,
                    ),
                    Mode::Browse { .. }
                    | Mode::PassThrough { .. }
                    | Mode::InputHelp { .. }
                    | Mode::Chooser { .. }
                    | Mode::Prompt { .. }
                    | Mode::Map { .. } => (0, None),
                };
                self.find_run_review(
                    &model,
                    query,
                    folded_query,
                    gen_id,
                    dir,
                    // The origin is a real cursor position only when the model had one; a
                    // synthetic start/end must not skip a match sitting at offset 0.
                    skip_origin && cursor_flat.is_some(),
                    want_count,
                    origin,
                    cursor_flat,
                    nav,
                    fx,
                );
            }
            FindModelPick::Building(build) => {
                let Some(nav) = nav else { return };
                self.find.pending = Some(PendingFindState {
                    find: PendingFind {
                        generation: gen_id,
                        query,
                        folded_query,
                        dir,
                        skip_origin,
                        want_count,
                        origin: super::FindOrigin::Start,
                        surface: PendingSurface::ReviewBuild { nav, build },
                    },
                    surface: None,
                });
            }
            FindModelPick::Silent => {}
        }
    }

    /// Search a review model: a cold index is built on the worker with generation cancellation
    /// when a listener is installed (synchronous only for listener-less test fixtures), then the
    /// scan runs inline up to [`super::MAX_WINDOW_CHARS`] or on the cpu pool.
    #[allow(clippy::too_many_arguments)]
    fn find_run_review(
        &mut self,
        model: &Arc<LineModel>,
        query: String,
        folded_query: String,
        gen_id: u64,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        origin: u32,
        cursor_flat: Option<u32>,
        nav: Option<NodeKey>,
        fx: &mut ReaderEffects,
    ) {
        let secret_held = self.term_secret_held();
        let surface = FindSurface::review(model.id);
        let pending_surface = PendingSurface::Review {
            model: model.id,
            origin,
            cursor: cursor_flat,
            nav,
            secret_held,
        };
        let listener = self.find.listener.as_ref().map(FindListenerHandle::arc);
        let index = if let Some(index) = self.find.cached_review(model.id, secret_held) {
            index
        } else if let Some(listener) = listener.clone() {
            // Cold review index: built on the cpu worker like a cold document build, so a large
            // line model never folds on the Reader.
            self.find.counters.searches += 1;
            self.find.counters.pool_searches += 1;
            self.find.pending = Some(PendingFindState {
                find: PendingFind {
                    generation: gen_id,
                    query,
                    folded_query: folded_query.clone(),
                    dir,
                    skip_origin,
                    want_count,
                    origin: super::FindOrigin::Offset(origin),
                    surface: pending_surface,
                },
                surface: Some(surface),
            });
            Arc::clone(&self.find.worker).submit(FindJob {
                generation: gen_id,
                surface,
                cancel: Arc::clone(&self.find.generation),
                folded_query,
                dir,
                origin,
                skip_origin,
                want_count,
                source: FindJobSource::Review {
                    model: Arc::clone(model),
                    secret_held,
                },
                listener,
            });
            return;
        } else {
            let Some(index) = build_review_index(model, secret_held, &self.find.generation, gen_id)
            else {
                return;
            };
            let index = Arc::new(index);
            self.find.counters.builds += 1;
            if index.is_truncated() {
                self.find.counters.index_truncated += 1;
            }
            self.find
                .store_review(model.id, secret_held, Arc::clone(&index));
            index
        };
        self.find.counters.searches += 1;
        if index.inline_window() || listener.is_none() {
            self.find.counters.inline_searches += 1;
            let Some(outcome) = index.search_folded(
                &folded_query,
                origin,
                dir,
                skip_origin,
                want_count,
                &self.find.generation,
                gen_id,
            ) else {
                return;
            };
            self.find_apply_review(model, &pending_surface, outcome, fx);
        } else if let Some(listener) = listener {
            self.find.counters.pool_searches += 1;
            self.find.pending = Some(PendingFindState {
                find: PendingFind {
                    generation: gen_id,
                    query,
                    folded_query: folded_query.clone(),
                    dir,
                    skip_origin,
                    want_count,
                    origin: super::FindOrigin::Offset(origin),
                    surface: pending_surface,
                },
                surface: Some(surface),
            });
            Arc::clone(&self.find.worker).submit(FindJob {
                generation: gen_id,
                surface,
                cancel: Arc::clone(&self.find.generation),
                folded_query,
                dir,
                origin,
                skip_origin,
                want_count,
                source: FindJobSource::Index { index },
                listener,
            });
        }
    }

    /// The review build started for find finished: continue the pending find on the new model.
    pub(crate) fn find_on_review_built(
        &mut self,
        build: crate::review::BuildId,
        fx: &mut ReaderEffects,
    ) {
        let Some(p) = self.find.pending.as_ref() else {
            return;
        };
        if !matches!(
            &p.find.surface,
            PendingSurface::ReviewBuild { build: b, .. } if *b == build
        ) {
            return;
        }
        if self.find.generation.load(Ordering::Relaxed) != p.find.generation {
            self.find.pending = None;
            return;
        }
        let Some(state) = self.find.pending.take() else {
            return;
        };
        let PendingSurface::ReviewBuild { nav, .. } = state.find.surface.clone() else {
            return;
        };
        let mode_ok = match self.mode {
            Mode::Focus => self.current_node() == Some(nav),
            Mode::Review { cursor, .. } => cursor.nav == ReviewNode::Node(nav),
            Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => false,
        };
        let Some(model) = self.review.cur.clone() else {
            self.find.counters.cancelled += 1;
            return;
        };
        if !mode_ok || !(model.surface == nav || model.contains_node(nav) || model.app == nav.app) {
            self.find.counters.cancelled += 1;
            return;
        }
        let origin = match state.find.dir {
            FindDir::Forward => 0,
            FindDir::Backward => u32::MAX,
        };
        self.find_run_review(
            &model,
            state.find.query,
            state.find.folded_query,
            state.find.generation,
            state.find.dir,
            // The build started without a model cursor: the synthetic start/end is not a match
            // to skip.
            false,
            state.find.want_count,
            origin,
            None,
            Some(nav),
            fx,
        );
    }

    /// The review build started for find failed: drop the pending find and say unavailable.
    pub(crate) fn find_on_review_build_failed(
        &mut self,
        build: crate::review::BuildId,
        fx: &mut ReaderEffects,
    ) {
        let mine = self.find.pending.as_ref().is_some_and(|p| {
            matches!(&p.find.surface, PendingSurface::ReviewBuild { build: b, .. } if *b == build)
        });
        if mine {
            self.find.pending = None;
            self.find.counters.cancelled += 1;
            self.find.bump_generation();
            self.say(t(M::ReviewUnavailable), fx);
        }
    }

    /// A background find result arrived.
    pub(crate) fn find_on_done(&mut self, done: FindDone, fx: &mut ReaderEffects) {
        if self.find.generation.load(Ordering::Relaxed) != done.generation {
            self.find.counters.stale_dropped += 1;
            return;
        }
        let Some(state) = self.find.pending.take() else {
            self.find.counters.stale_dropped += 1;
            return;
        };
        if state.find.generation != done.generation {
            self.find.counters.stale_dropped += 1;
            return;
        }
        let Some(surface) = state.surface else {
            self.find.counters.stale_dropped += 1;
            return;
        };
        if surface != done.surface {
            self.find.counters.stale_dropped += 1;
            return;
        }
        if let Some(index) = done.index {
            self.find.counters.builds += 1;
            if index.is_truncated() {
                self.find.counters.index_truncated += 1;
            }
            // Cold builds (document or review) bring a new index back from the worker; a warm
            // index job carries none.
            match (&surface, &state.find.surface) {
                (FindSurface::Doc { doc, rev }, PendingSurface::Doc { doc: d, rev: r, .. })
                    if doc == d && rev == r =>
                {
                    self.find.store_doc(*doc, *rev, index);
                }
                (
                    FindSurface::Review { model },
                    PendingSurface::Review {
                        model: m,
                        secret_held,
                        ..
                    },
                ) if model == m && *secret_held == self.term_secret_held() => {
                    self.find.store_review(*model, *secret_held, index);
                }
                _ => {}
            }
        }
        let Some(outcome) = done.outcome else {
            self.find.counters.cancelled += 1;
            return;
        };
        match state.find.surface.clone() {
            PendingSurface::Doc {
                doc,
                rev,
                cursor_off,
            } => self.find_apply_doc(doc, rev, cursor_off, outcome, fx),
            pending @ PendingSurface::Review { model, .. } => {
                let Some(model_arc) = self.review.cur.as_ref().filter(|m| m.id == model).cloned()
                else {
                    self.find.counters.cancelled += 1;
                    return;
                };
                self.find_apply_review(&model_arc, &pending, outcome, fx);
            }
            PendingSurface::ReviewBuild { .. } => {}
        }
    }

    fn find_apply_doc(
        &mut self,
        doc: DocId,
        rev: u64,
        cursor_off: u32,
        outcome: FindOutcome,
        fx: &mut ReaderEffects,
    ) {
        if matches!(self.mode, Mode::Review { .. }) {
            self.find_apply_doc_review(doc, rev, cursor_off, outcome, fx);
            return;
        }
        let Some(b) = self.web.as_ref() else {
            self.find.counters.cancelled += 1;
            return;
        };
        let WebMode::Browse { doc: md, cur, .. } = b.mode else {
            self.find.counters.cancelled += 1;
            return;
        };
        let Some(h) = b.docs.get(doc) else {
            self.find.counters.cancelled += 1;
            return;
        };
        if md != doc {
            self.find.counters.cancelled += 1;
            return;
        }
        let (now_rev, now_off) = h
            .read
            .with(|d| (d.revision(), cursor::offset_of(d, cur).unwrap_or(0)));
        if now_rev != rev || now_off != cursor_off {
            self.find.counters.cancelled += 1;
            return;
        }
        match outcome {
            FindOutcome::NoMatches => self.say(t(M::FindNoMatches), fx),
            FindOutcome::Found {
                orig,
                wrapped,
                ordinal,
                total,
            } => self.browse_find_apply(doc, orig, wrapped, ordinal, total, fx),
        }
    }

    /// Apply a document-surface match while Document review is active: the match offset maps
    /// through the lazy `DocModel` to its line and zone, and the cursor moves there.
    fn find_apply_doc_review(
        &mut self,
        doc: DocId,
        rev: u64,
        cursor_off: u32,
        outcome: FindOutcome,
        fx: &mut ReaderEffects,
    ) {
        let Some((cdoc, crev, coff)) = self.review_doc_cursor_flat() else {
            self.find.counters.cancelled += 1;
            return;
        };
        if cdoc != doc || crev != rev || coff != cursor_off {
            self.find.counters.cancelled += 1;
            return;
        }
        let FindOutcome::Found {
            orig,
            wrapped,
            ordinal,
            total,
        } = outcome
        else {
            self.say(t(M::FindNoMatches), fx);
            return;
        };
        let Some(model) = self.review_doc_model(doc) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let Some(pos) = model.pos_for_flat(orig) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let cursor = ReviewCursor {
            nav: ReviewNode::from(pos.anchor.node),
            pos: ReviewPos::Document(Some(pos)),
        };
        if let Mode::Review { origin, .. } = self.mode {
            self.mode = Mode::Review { origin, cursor };
        } else {
            self.find.counters.cancelled += 1;
            return;
        }
        let line_said = model
            .line_data(pos.line)
            .map(|l| l.text.to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| t(M::WordBlank).to_owned());
        let said = self.review_voice(FlatMove::CurLine, false, 1, &line_said);
        let mut parts: Vec<String> = Vec::new();
        if wrapped && self.cmd.effective.report.find_wrap {
            parts.push(t(M::FindWrapped).to_owned());
        }
        parts.push(said);
        if self.cmd.effective.report.find_count
            && let Some(total) = total
            && ordinal > 0
            && total > 0
        {
            parts.push(msg!(FindMatchCount, n = ordinal, total = total));
        }
        self.say(&parts.join(", "), fx);
    }

    fn find_apply_review(
        &mut self,
        model: &Arc<LineModel>,
        pending: &PendingSurface,
        outcome: FindOutcome,
        fx: &mut ReaderEffects,
    ) {
        let PendingSurface::Review {
            origin: _,
            cursor: cursor_flat,
            nav,
            ..
        } = pending
        else {
            return;
        };
        let cursor_flat = *cursor_flat;
        let nav = *nav;
        // Validate the surface and cursor before applying.
        match self.mode {
            Mode::Review { cursor, .. } => {
                if cursor.nav.node().is_none_or(|n| n.app != model.app) {
                    self.find.counters.cancelled += 1;
                    return;
                }
                if let Some(cf) = cursor_flat {
                    let now_flat = match cursor.pos {
                        ReviewPos::Screen(Some(p)) if p.model == model.id => {
                            super::review::review_flat_at(model, &p)
                        }
                        ReviewPos::Screen(_)
                        | ReviewPos::Object { .. }
                        | ReviewPos::Document(_) => None,
                    };
                    if now_flat != Some(cf) {
                        self.find.counters.cancelled += 1;
                        return;
                    }
                }
            }
            Mode::Focus => {
                if nav.is_none() || self.current_node() != nav {
                    self.find.counters.cancelled += 1;
                    return;
                }
            }
            Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => {
                self.find.counters.cancelled += 1;
                return;
            }
        }
        let FindOutcome::Found {
            orig,
            wrapped,
            ordinal,
            total,
        } = outcome
        else {
            self.say(t(M::FindNoMatches), fx);
            return;
        };
        let Some(index) = self.find.cached_review(model.id, self.term_secret_held()) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let Some((line, in_line)) = index.review_line_at(orig) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let Some((zone, off)) = super::review::review_pos_in_line(model, line, in_line) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let Some(pos) = pos_at(model, line, zone, off) else {
            self.find.counters.cancelled += 1;
            return;
        };
        let cursor = ReviewCursor {
            nav: ReviewNode::from(pos.anchor.node),
            pos: ReviewPos::Screen(Some(pos)),
        };
        match self.mode {
            Mode::Review { origin, .. } => {
                self.mode = Mode::Review { origin, cursor };
            }
            Mode::Focus => {
                let Some(node) = self.current_node().or_else(|| cursor.nav.node()) else {
                    return;
                };
                self.on_mode(
                    ModeMsg::EnterReview {
                        origin: ReviewOrigin {
                            node: node.into(),
                            from: ReviewFrom::Focus,
                        },
                        cursor,
                    },
                    fx,
                );
            }
            Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => return,
        }
        let line_said = line_text(model, line);
        let said = self.review_voice(FlatMove::CurLine, false, 1, &line_said);
        let mut parts: Vec<String> = Vec::new();
        if wrapped && self.cmd.effective.report.find_wrap {
            parts.push(t(M::FindWrapped).to_owned());
        }
        parts.push(said);
        if self.cmd.effective.report.find_count
            && let Some(total) = total
            && ordinal > 0
            && total > 0
        {
            parts.push(msg!(FindMatchCount, n = ordinal, total = total));
        }
        self.say(&parts.join(", "), fx);
    }
}
