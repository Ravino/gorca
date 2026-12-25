// SPDX-License-Identifier: GPL-3.0-or-later
//! `Mode::Map` commands (ADR-0002 §8.2, ADR-0039 §5.3): full navigation over content and
//! experience maps with live labels, O(1) cell steps, zoom submaps, member lists, lens, where-am-I
//! and scope-gone exits. Never writes `phi`/`psi`/fields/status/facts.

use gorca_graph::GraphScope;
use gorca_i18n::{MsgId, MsgId as M, msg, t};
use gorca_input_api::CmdId;
use gorca_map::MapDir;
use gorca_output_api::CueId;

use crate::chooser::ChooserEffect;
use crate::chooser::sources::map::target_is_valid;
use crate::map::{
    MAP_ZOOM_THRESHOLD, MapChoice, MapLevel, MapLookup, MapMember, MapNav, MapSession, MapSource,
    MapSourceChooser, build_content_submap, cell_visible_at, content_cell_label,
    content_cell_members, experience_cell_label, find_visible_cell, map_cell_member_list,
    step_visible,
};
use crate::mode::{Mode, ModeMsg};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};
use crate::representation::{DEFAULT_CONTEXT, RelatedKey, RelatedLookup};
use crate::review::JumpReason;

/// Poll interval while `Mode::Map` is open to adopt newer ready generations.
const MAP_REFRESH_POLL: std::time::Duration = std::time::Duration::from_millis(500);

enum MapRefresh {
    Content(RelatedKey, u64),
    Experience(u64),
}

impl Reader {
    /// A ready content-map session for the current scope, with a privacy-visible starting cell.
    fn ready_content_session(&self) -> Option<MapSession> {
        if !(self.representation.map_surface_enabled() && self.map.is_enabled()) {
            return None;
        }
        let ctx = self.coverage_context()?;
        if self.terminal_scope_excluded(&ctx) {
            return None;
        }
        let availability = self.representation_availability();
        let epoch = self.representation.epoch();
        let context = DEFAULT_CONTEXT;
        let key = self
            .representation
            .content_key(&ctx.source, epoch, availability, context);
        let MapLookup::Ready(snapshot) = self.map.lookup(&key) else {
            return None;
        };
        let index =
            match self
                .representation
                .related_lookup(&ctx.source, epoch, &availability, &context)
            {
                RelatedLookup::Ready(index) if index.is_content() => Some(index),
                RelatedLookup::Ready(_)
                | RelatedLookup::Pending
                | RelatedLookup::Missing
                | RelatedLookup::Failed(_)
                | RelatedLookup::Disabled => None,
            };
        let mut session = MapSession::content(key, &snapshot, index, ctx.current, ctx.doc.clone())?;
        let cell = {
            let preferred = session.current_cell();
            let level = session.level()?;
            find_visible_cell(level, preferred, &self.dir, session.doc.as_ref())?
        };
        session.nav = MapNav::Overview { cell };
        Some(session)
    }

    /// A ready experience-map session, when enabled and non-empty.
    fn ready_experience_session(&self) -> Option<MapSession> {
        if !self.experience.experience_map_enabled() {
            return None;
        }
        let snapshot = self.experience.map_snapshot()?;
        MapSession::experience(&snapshot)
    }

    /// `map.source` (0.9d0 QF-3): explicit map-source selection. With both maps ready, opens a
    /// chooser; with one ready, opens it directly; with neither, delegates to `map.open` so its
    /// content-first build request and explicit fallbacks are unchanged. No default binding.
    pub(crate) fn cmd_map_source(&mut self, fx: &mut ReaderEffects) {
        if !matches!(
            self.mode,
            Mode::Focus | Mode::Browse { .. } | Mode::Review { .. }
        ) {
            return;
        }
        let content = self.ready_content_session();
        let experience = self.ready_experience_session();
        match (content, experience) {
            (Some(session), None) | (None, Some(session)) => self.map_enter(session, fx),
            (Some(_), Some(_)) => {
                if let Some(source) =
                    MapSourceChooser::new(vec![MapChoice::Content, MapChoice::Experience])
                {
                    self.open_chooser_source(Box::new(source), fx);
                }
            }
            (None, None) => self.cmd_map_open(fx),
        }
    }

    /// Explicit map fallback: a web browse document falls back to its elements list; native,
    /// desktop and terminal scopes have no elements list, so they say the map status without
    /// opening a web-only chooser (previously the generic "not in a web page").
    pub(crate) fn map_fallback(
        &mut self,
        message: MsgId,
        fx: &mut ReaderEffects,
        note_failure: bool,
    ) {
        if note_failure {
            self.experience.note_map_failure();
        }
        let web_browse = self
            .web
            .as_ref()
            .is_some_and(|b| matches!(b.mode, crate::browse::WebMode::Browse { .. }));
        if !web_browse {
            if self.cmd.effective.report.map_fallback {
                let native = if message == M::MapNotUseful {
                    M::MapNotUsefulNative
                } else if message == M::MapExperienceFallback {
                    M::MapExperienceFallbackNative
                } else {
                    M::MapFallbackNative
                };
                self.say(t(native), fx);
            }
            return;
        }
        if self.cmd.effective.report.map_fallback {
            self.say(t(message), fx);
        }
        self.elements_list(fx);
    }

    /// Open `Mode::Map` for the source explicitly chosen in `map.source`. When it disappeared
    /// between the chooser and activation, fall back explicitly to the elements list.
    pub(crate) fn cmd_map_open_source(&mut self, choice: MapChoice, fx: &mut ReaderEffects) {
        if !matches!(
            self.mode,
            Mode::Focus | Mode::Browse { .. } | Mode::Review { .. }
        ) {
            return;
        }
        let session = match choice {
            MapChoice::Content => self.ready_content_session(),
            MapChoice::Experience => self.ready_experience_session(),
        };
        if let Some(session) = session {
            self.map_enter(session, fx);
            return;
        }
        let message = match choice {
            MapChoice::Content => M::MapFallback,
            MapChoice::Experience => M::MapExperienceFallback,
        };
        self.map_fallback(message, fx, false);
    }

    /// `map.open`: open `Mode::Map` over the content map when ready, else the experience map;
    /// cold/unavailable maps fall back explicitly to the elements list.
    pub(crate) fn cmd_map_open(&mut self, fx: &mut ReaderEffects) {
        if !matches!(
            self.mode,
            Mode::Focus | Mode::Browse { .. } | Mode::Review { .. }
        ) {
            return;
        }
        let mut terminal_excluded = false;
        let content = if self.representation.map_surface_enabled() && self.map.is_enabled() {
            match self.coverage_context() {
                Some(ctx) if self.terminal_scope_excluded(&ctx) => {
                    terminal_excluded = true;
                    None
                }
                Some(ctx) => {
                    let availability = self.representation_availability();
                    let epoch = self.representation.epoch();
                    let key = self.representation.content_key(
                        &ctx.source,
                        epoch,
                        availability,
                        DEFAULT_CONTEXT,
                    );
                    Some((ctx, key, availability, epoch))
                }
                None => None,
            }
        } else {
            None
        };
        let mut fallback: Option<MsgId> = terminal_excluded.then_some(M::MapTerminalExcluded);
        let mut note_failure = false;
        if let Some((ctx, key, availability, epoch)) = content {
            let context = DEFAULT_CONTEXT;
            match self.map.lookup(&key) {
                MapLookup::Ready(snapshot) => {
                    let index = match self.representation.related_lookup(
                        &ctx.source,
                        epoch,
                        &availability,
                        &context,
                    ) {
                        RelatedLookup::Ready(index) if index.is_content() => Some(index),
                        RelatedLookup::Ready(_)
                        | RelatedLookup::Pending
                        | RelatedLookup::Missing
                        | RelatedLookup::Failed(_)
                        | RelatedLookup::Disabled => None,
                    };
                    if let Some(mut session) =
                        MapSession::content(key, &snapshot, index, ctx.current, ctx.doc.clone())
                    {
                        let preferred = session.current_cell();
                        let visible = session.level().and_then(|level| {
                            find_visible_cell(level, preferred, &self.dir, session.doc.as_ref())
                        });
                        if let Some(cell) = visible {
                            session.nav = MapNav::Overview { cell };
                            self.map_enter(session, fx);
                            return;
                        }
                    }
                    fallback = Some(M::MapNotUseful);
                }
                MapLookup::Fallback(_) => fallback = Some(M::MapNotUseful),
                MapLookup::Pending => fallback = Some(M::MapFallback),
                MapLookup::Failed => {
                    note_failure = true;
                    fallback = Some(M::MapFallback);
                }
                MapLookup::Missing => {
                    match self.representation.related_lookup(
                        &ctx.source,
                        epoch,
                        &availability,
                        &context,
                    ) {
                        RelatedLookup::Ready(index) if index.is_content() => {
                            let _ = self.map.request(key, index);
                        }
                        RelatedLookup::Ready(_)
                        | RelatedLookup::Pending
                        | RelatedLookup::Missing
                        | RelatedLookup::Failed(_)
                        | RelatedLookup::Disabled => {
                            let _ = self.representation.related_lookup_or_request(
                                ctx.source.clone(),
                                epoch,
                                &availability,
                                &context,
                                ctx.current,
                            );
                        }
                    }
                    fallback = Some(M::MapFallback);
                }
                MapLookup::Disabled => {}
            }
        }
        if self.experience.experience_map_enabled() {
            if let Some(snapshot) = self.experience.map_snapshot() {
                if let Some(session) = MapSession::experience(&snapshot) {
                    self.map_enter(session, fx);
                    return;
                }
                if fallback.is_none() {
                    fallback = Some(M::MapNotUseful);
                }
            } else if fallback.is_none() {
                fallback = Some(M::MapExperienceFallback);
            }
        }
        if let Some(message) = fallback {
            if terminal_excluded {
                if self.cmd.effective.report.map_fallback {
                    self.say(t(message), fx);
                }
            } else {
                self.map_fallback(message, fx, note_failure);
            }
            return;
        }
        if self.representation.map_surface_enabled() {
            self.map_fallback(M::MapFallback, fx, false);
        } else if self.experience.experience_map_enabled() {
            if self.cmd.effective.report.experience_unavailable {
                self.say(t(M::ExperienceMapUnavailable), fx);
            }
        } else {
            self.say(t(M::MapDisabled), fx);
        }
    }

    fn map_enter(&mut self, session: MapSession, fx: &mut ReaderEffects) {
        self.map_mode = Some(session);
        self.on_mode(ModeMsg::EnterMap, fx);
        if let Some(label) = self.map_overview_label() {
            self.say(&label, fx);
        }
        fx.push(ReaderEffect::ArmTimer(self.now + MAP_REFRESH_POLL));
    }

    /// Leave `Mode::Map`, restoring the previous base mode and falling back to Focus when that
    /// base is no longer live.
    fn map_exit_mode(&mut self, fx: &mut ReaderEffects) {
        self.on_mode(ModeMsg::ExitMap, fx);
        for _ in 0..3 {
            if matches!(self.mode, Mode::Focus) || self.resume_is_live(self.mode.resume_base()) {
                break;
            }
            match self.mode {
                Mode::Browse { .. } => self.on_mode(ModeMsg::ExitBrowse, fx),
                Mode::Review { .. } => self.on_mode(ModeMsg::ExitReview, fx),
                Mode::Focus
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => break,
            }
        }
    }

    fn map_exit_announce(&mut self, message: MsgId, fx: &mut ReaderEffects) {
        self.map_exit_mode(fx);
        self.announce(t(message), fx);
    }

    fn map_overview_label(&self) -> Option<String> {
        let session = self.map_mode.as_ref()?;
        let level = session.level()?;
        let cell = session.current_cell();
        match level {
            MapLevel::Content { .. } => {
                let members = content_cell_members(level, cell, &self.dir, session.doc.as_ref());
                if members.is_empty() {
                    None
                } else {
                    Some(content_cell_label(&members, session.lens))
                }
            }
            MapLevel::Experience { map, .. } => {
                if map.is_non_empty(cell) {
                    Some(experience_cell_label(map, cell, session.lens))
                } else {
                    None
                }
            }
        }
    }

    fn map_emit_edge(&mut self, fx: &mut ReaderEffects) {
        if self.cues_available() {
            fx.push(ReaderEffect::Cue(CueId::Boundary));
        } else {
            self.say(t(M::MapEdge), fx);
        }
    }

    /// Refresh the open session to the latest ready generation or exit when it disappeared.
    fn map_sync(&mut self, fx: &mut ReaderEffects) -> bool {
        if !matches!(self.mode, Mode::Map { .. }) {
            return false;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return false;
        };
        let refresh = match &session.source {
            MapSource::Content {
                key, generation, ..
            } => MapRefresh::Content(*key, *generation),
            MapSource::Experience { generation } => MapRefresh::Experience(*generation),
        };
        match refresh {
            MapRefresh::Content(key, generation) => match self.map.lookup(&key) {
                MapLookup::Ready(snapshot) => {
                    if snapshot.generation() != generation
                        && let Some(session) = self.map_mode.as_mut()
                    {
                        session.refresh_content(&snapshot);
                    }
                    let preferred = self
                        .map_mode
                        .as_ref()
                        .map(MapSession::current_cell)
                        .unwrap_or_default();
                    let doc = self
                        .map_mode
                        .as_ref()
                        .and_then(|session| session.doc.clone());
                    let visible = self.map_mode.as_ref().and_then(|session| {
                        session.level().and_then(|level| {
                            find_visible_cell(level, preferred, &self.dir, doc.as_ref())
                        })
                    });
                    let Some(cell) = visible else {
                        // A refreshed generation with no live visible cell must not leave an
                        // empty map open (e.g. every target became secret or was removed).
                        self.map_exit_announce(M::MapUnavailable, fx);
                        return false;
                    };
                    if let Some(session) = self.map_mode.as_mut()
                        && cell != preferred
                    {
                        session.nav = MapNav::Overview { cell };
                    }
                    true
                }
                MapLookup::Pending => true,
                MapLookup::Missing | MapLookup::Disabled | MapLookup::Failed => {
                    self.map_exit_announce(M::MapScopeGone, fx);
                    false
                }
                MapLookup::Fallback(_) => {
                    self.map_exit_announce(M::MapUnavailable, fx);
                    false
                }
            },
            MapRefresh::Experience(generation) => {
                if let Some(snapshot) = self.experience.map_snapshot() {
                    if snapshot.generation != generation
                        && let Some(session) = self.map_mode.as_mut()
                    {
                        session.refresh_experience(&snapshot);
                    }
                    true
                } else {
                    self.map_exit_announce(M::MapUnavailable, fx);
                    false
                }
            }
        }
    }

    /// `map.move_*`: O(1) table step to the nearest non-empty visible cell; edge cue/speech.
    pub(crate) fn cmd_map_move(&mut self, dir: MapDir, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        if self.map_mode.as_ref().is_some_and(MapSession::in_members) {
            match dir {
                MapDir::Up => self.cmd_map_members(false, fx),
                MapDir::Down => self.cmd_map_members(true, fx),
                MapDir::Left | MapDir::Right => {}
            }
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        let Some(level) = session.level().cloned() else {
            return;
        };
        let doc = session.doc.clone();
        let from = session.current_cell();
        if let Some((cell, _skipped)) = step_visible(&level, from, dir, &self.dir, doc.as_ref()) {
            if let Some(session) = self.map_mode.as_mut() {
                session.nav = MapNav::Overview { cell };
            }
            if let Some(label) = self.map_overview_label() {
                self.say(&label, fx);
            }
        } else {
            self.map_emit_edge(fx);
        }
    }

    /// `map.zoom_in`: open a zoom sub-map for large content cells, else the member list.
    pub(crate) fn cmd_map_zoom_in(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        if session.in_members() {
            // Enter in the member list activates the current member (ADR-0002 §8.2 treats
            // Enter as the primary action of the focused member once a zoom is open).
            self.cmd_map_activate(fx);
            return;
        }
        let Some(level) = session.level().cloned() else {
            return;
        };
        let cell = session.current_cell();
        let doc = session.doc.clone();
        let index = session.index();
        match &level {
            MapLevel::Experience { .. } => {
                let members = map_cell_member_list(session, &self.dir);
                let Some(first) = members.first() else {
                    return;
                };
                let label = first.label().to_owned();
                if let Some(session) = self.map_mode.as_mut() {
                    session.nav = MapNav::Members { cell, idx: 0 };
                }
                self.say(&label, fx);
            }
            MapLevel::Content { .. } => {
                let members = content_cell_members(&level, cell, &self.dir, doc.as_ref());
                if members.len() > MAP_ZOOM_THRESHOLD
                    && let Some(index) = index
                    && let Some(sub) =
                        build_content_submap(&level, cell, &index, &self.dir, doc.as_ref())
                    && self
                        .map_mode
                        .as_mut()
                        .is_some_and(|session| session.push_submap(cell, sub))
                {
                    if let Some(label) = self.map_overview_label() {
                        self.say(&label, fx);
                    }
                    return;
                }
                let Some(first) = members.first() else {
                    return;
                };
                let label = first.label.clone();
                if let Some(session) = self.map_mode.as_mut() {
                    session.nav = MapNav::Members { cell, idx: 0 };
                }
                self.say(&label, fx);
            }
        }
    }

    /// `map.zoom_out`: Members -> Overview, nested -> parent level, top -> leave the map.
    pub(crate) fn cmd_map_zoom_out(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        if session.in_members() {
            let cell = session.current_cell();
            if let Some(session) = self.map_mode.as_mut() {
                session.nav = MapNav::Overview { cell };
            }
            if let Some(label) = self.map_overview_label() {
                self.say(&label, fx);
            }
            return;
        }
        if session.levels.len() > 1 {
            if let Some(session) = self.map_mode.as_mut() {
                let _ = session.pop_level();
            }
            if let Some(label) = self.map_overview_label() {
                self.say(&label, fx);
            }
            return;
        }
        self.map_exit_mode(fx);
    }

    /// `map.members_next` / `map.members_prev`: move through the current cell's live members.
    pub(crate) fn cmd_map_members(&mut self, next: bool, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        if !session.in_members() {
            return;
        }
        let cell = session.current_cell();
        let current = match session.nav {
            MapNav::Members { idx, .. } => idx,
            MapNav::Overview { .. } => 0,
        };
        let members = map_cell_member_list(session, &self.dir);
        if members.is_empty() {
            if let Some(session) = self.map_mode.as_mut() {
                session.nav = MapNav::Overview { cell };
            }
            return;
        }
        let len = members.len();
        let current = usize::try_from(current).unwrap_or(0);
        let step = if next {
            current.saturating_add(1) % len
        } else {
            current.saturating_add(len).saturating_sub(1) % len
        };
        let idx = u32::try_from(step).unwrap_or(0);
        let label = members
            .get(step)
            .map_or_else(String::new, |m| m.label().to_owned());
        if let Some(session) = self.map_mode.as_mut() {
            session.nav = MapNav::Members { cell, idx };
        }
        if !label.is_empty() {
            self.say(&label, fx);
        }
    }

    /// `map.activate`: jump to the current (or first) content member, or run an experience
    /// command habit; exits the map first.
    pub(crate) fn cmd_map_activate(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        let doc = session.doc.clone();
        let members = map_cell_member_list(session, &self.dir);
        if members.is_empty() {
            return;
        }
        let idx = match session.nav {
            MapNav::Members { idx, .. } => usize::try_from(idx).unwrap_or(0),
            MapNav::Overview { .. } => 0,
        };
        let Some(member) = members
            .get(idx.min(members.len().saturating_sub(1)))
            .cloned()
        else {
            return;
        };
        match member {
            MapMember::Content { target, .. } => {
                if !target_is_valid(target, &self.dir, doc.as_ref()) {
                    self.say(t(M::MapMemberUnavailable), fx);
                    return;
                }
                self.map_exit_mode(fx);
                if self.review_jump_to(target.jump_target(), JumpReason::Graph, fx) {
                    self.speak_jump_destination(target.node, fx);
                } else {
                    self.say(t(M::MapMemberUnavailable), fx);
                }
            }
            MapMember::Experience { command, .. } => {
                if command == 0
                    || crate::commands::CoreCmd::from_id(CmdId(u32::from(command))).is_none()
                {
                    self.map_exit_mode(fx);
                    self.say(t(M::MapMemberUnavailable), fx);
                    return;
                }
                self.map_exit_mode(fx);
                self.apply_chooser_effects(
                    vec![ChooserEffect::RunCommand {
                        command: CmdId(u32::from(command)),
                    }],
                    fx,
                );
            }
        }
    }

    /// `map.where`: row/column, zoom path, label and count (scores never shown).
    pub(crate) fn cmd_map_where(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        let Some(level) = session.level() else {
            return;
        };
        let grid = level.grid();
        let cell = session.current_cell();
        let path = if session.path.is_empty() {
            None
        } else {
            let mut parts = Vec::with_capacity(session.path.len());
            for (depth, &path_cell) in session.path.iter().enumerate() {
                let Some(level_grid) = session.levels.get(depth).map(MapLevel::grid) else {
                    continue;
                };
                let (row, col) = level_grid.row_col(path_cell);
                parts.push(format!("{},{}", u64::from(row) + 1, u64::from(col) + 1));
            }
            (!parts.is_empty()).then(|| parts.join(" > "))
        };
        let label = self
            .map_overview_label()
            .unwrap_or_else(|| t(M::MapUnavailable).to_owned());
        let (row, col) = grid.row_col(cell);
        let row = u64::from(row) + 1;
        let col = u64::from(col) + 1;
        let text = match path {
            Some(path) => msg!(
                MapWherePath,
                row = row,
                col = col,
                path = path.as_str(),
                label = label.as_str()
            ),
            None => msg!(MapWhere, row = row, col = col, label = label.as_str()),
        };
        self.say(&text, fx);
    }

    /// `map.lens`: Topic -> Kind -> Mixed; the current cell is re-labelled immediately.
    pub(crate) fn cmd_map_lens(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        if let Some(session) = self.map_mode.as_mut() {
            session.lens = session.lens.next();
        }
        if let Some(label) = self.map_overview_label() {
            self.say(&label, fx);
        }
    }

    /// `map.focus`: jump to the cell of the item that had focus before the map opened.
    pub(crate) fn cmd_map_focus(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if !self.map_sync(fx) {
            return;
        }
        let Some(session) = self.map_mode.as_ref() else {
            return;
        };
        let Some(anchor) = session.anchor else {
            self.say(t(M::MapAnchorUnavailable), fx);
            return;
        };
        let doc = session.doc.clone();
        let Some(top) = session.levels.first().cloned() else {
            return;
        };
        let cell = match &top {
            MapLevel::Content { map, targets } => targets
                .iter()
                .position(|target| target.node == anchor)
                .and_then(|item| map.cell_of(item))
                .filter(|cell| cell_visible_at(&top, *cell, &self.dir, doc.as_ref())),
            MapLevel::Experience { .. } => None,
        };
        match cell {
            Some(cell) => {
                if let Some(session) = self.map_mode.as_mut() {
                    session.levels.truncate(1);
                    session.path.clear();
                    session.nav = MapNav::Overview { cell };
                }
                if let Some(label) = self.map_overview_label() {
                    self.say(&label, fx);
                }
            }
            None => self.say(t(M::MapAnchorUnavailable), fx),
        }
    }

    /// `map.exit`: leave the map from any level.
    pub(crate) fn cmd_map_exit(&mut self, fx: &mut ReaderEffects) {
        if !matches!(self.mode, Mode::Map { .. }) {
            self.say_error(t(M::CommandNotAvailable), fx);
            return;
        }
        if matches!(self.mode, Mode::Map { .. }) {
            self.map_exit_mode(fx);
        }
    }

    /// Reader timer: pick up last-ready map generations and exit when the source disappeared.
    pub(crate) fn map_timer(&mut self, fx: &mut ReaderEffects) {
        if matches!(self.mode, Mode::Map { .. }) {
            let _ = self.map_sync(fx);
            if matches!(self.mode, Mode::Map { .. }) {
                fx.push(ReaderEffect::ArmTimer(self.now + MAP_REFRESH_POLL));
            }
        }
    }

    /// One graph scope went away: exit the map when it was its scope.
    pub(crate) fn map_on_scope_dropped(&mut self, scope: GraphScope, fx: &mut ReaderEffects) {
        let active = matches!(self.mode, Mode::Map { .. })
            && self
                .map_mode
                .as_ref()
                .is_some_and(|session| session.scope == Some(scope));
        if active {
            self.map_exit_announce(M::MapScopeGone, fx);
        }
    }

    /// All content map cache entries were dropped (app gone).
    pub(crate) fn map_on_content_cleared(&mut self, fx: &mut ReaderEffects) {
        let active = matches!(self.mode, Mode::Map { .. })
            && self
                .map_mode
                .as_ref()
                .is_some_and(|session| matches!(session.source, MapSource::Content { .. }));
        if active {
            self.map_exit_announce(M::MapScopeGone, fx);
        }
    }

    /// Privacy revocation: never keep a map open over revoked data.
    pub(crate) fn map_on_privacy_revoked(&mut self, fx: &mut ReaderEffects) {
        if matches!(self.mode, Mode::Map { .. }) && self.map_mode.is_some() {
            self.map_exit_announce(M::MapScopeGone, fx);
        }
    }

    /// Experience reset cleared the published experience map snapshot.
    pub(crate) fn map_on_experience_reset(&mut self, fx: &mut ReaderEffects) {
        let active = matches!(self.mode, Mode::Map { .. })
            && self
                .map_mode
                .as_ref()
                .is_some_and(|session| matches!(session.source, MapSource::Experience { .. }));
        if active {
            self.map_exit_announce(M::MapUnavailable, fx);
        }
    }
}
