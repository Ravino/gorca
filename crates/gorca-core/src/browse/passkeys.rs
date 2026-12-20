// SPDX-License-Identifier: GPL-3.0-or-later
//! Add-on pass-through keys in the Reader (ADR-0032 section 3, PK-5..PK-9).
//!
//! A plugin attaches a chord list to a container (or to the page). While the set is **active**
//! the Reader leaves those chords out of the browse grab set, so they reach the application
//! natively: nothing is re-injected (ADR-0001 K-1) and the plugin never sees a key. The set is
//! active exactly when the base mode is browse, the focus is a plain node inside the container
//! and the browse cursor is inside it too; moving the cursor out with quick navigation gives the
//! keys back at once.
//!
//! The Reader builds the grab set in one place, [`Reader::current_grabs`], which subtracts the
//! active set; it publishes a new set only when the active set changes (PK-6), at most once per
//! input or focus event. A chord that arrives grabbed while its set is active (Mutter had not
//! applied the new set yet) runs its browse binding as without the plugin and is counted (PK-7).

use std::cell::RefCell;
use std::sync::Arc;

use gorca_doc::web::{Cat, WebDoc};
use gorca_input_api::KeyEvent;
use gorca_model::sem::SemRole;
use gorca_model::{DocId, DocNodeId, PassSet};

use super::commands::{is_doc_boundary, native_role, node_facts};
use super::{BrowseState, WebMode};
use crate::commands::PassGrabs;
use crate::mode::Mode;
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// An active pass set: where it applies and what it removes from the grab set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivePass {
    pub doc: DocId,
    /// The container that declared the set (the document root for a page-wide set).
    pub container: DocNodeId,
    pub set: Arc<PassSet>,
    pub grabs: Arc<PassGrabs>,
}

impl ActivePass {
    /// The same owner and set as `other`, wherever it applies (a move between two lists of the
    /// same add-on is not worth a cue).
    fn same_set(&self, other: &ActivePass) -> bool {
        self.set.owner == other.set.owner && self.set.id == other.set.id
    }
}

/// What the Reader keeps for pass sets.
#[derive(Debug, Default)]
pub struct PassState {
    /// The active set the last built grab set subtracted.
    pub built: RefCell<Option<ActivePass>>,
    /// The active set last announced.
    pub told: Option<ActivePass>,
    /// Compiled sets: `(set, collection, index, grabs)`; at most [`CACHE`] entries.
    cache: RefCell<Vec<CacheEntry>>,
    /// Times the active set changed (cue or word or silent), for tests and the bench.
    pub changes: u64,
    /// Grab sets published because the active set changed (G-2b).
    pub grab_sets: u64,
    /// PK-7: keys of the active set that still reached a command (Mutter held the old grab set
    /// and the lane had already seen the new one committed): they ran their browse binding.
    pub race: u64,
    /// PK-7: keys of the active set that arrived while the new grab set was in flight. The lane
    /// cannot tell whether Mutter swallowed them, runs nothing and the reader says "press
    /// again": the key is lost (the page never saw it, gorca did not run it).
    pub lost: u64,
}

#[derive(Debug)]
struct CacheEntry {
    set: Arc<PassSet>,
    collection: bool,
    index: Arc<crate::commands::PassIndex>,
    grabs: Arc<PassGrabs>,
}

const CACHE: usize = 8;

/// PK-4: the fused roles whose container may release unmodified keys (arrows, letters, digits).
/// Everything else, and the document root, only releases Ctrl/Alt chords and F-keys. Exhaustive
/// on purpose: a new role must be classified here.
pub(super) fn collection_role(role: SemRole) -> bool {
    match role {
        SemRole::List
        | SemRole::Listbox
        | SemRole::Feed
        | SemRole::Log
        | SemRole::Grid
        | SemRole::TreeGrid
        | SemRole::Tree
        | SemRole::Table
        | SemRole::Toolbar => true,
        SemRole::Unknown
        | SemRole::Generic
        | SemRole::Alert
        | SemRole::AlertDialog
        | SemRole::Application
        | SemRole::Article
        | SemRole::Banner
        | SemRole::Blockquote
        | SemRole::Button
        | SemRole::Caption
        | SemRole::Cell
        | SemRole::Checkbox
        | SemRole::Code
        | SemRole::ColumnHeader
        | SemRole::Combobox
        | SemRole::Comment
        | SemRole::Complementary
        | SemRole::ContentInfo
        | SemRole::Definition
        | SemRole::Deletion
        | SemRole::DescriptionList
        | SemRole::Details
        | SemRole::Dialog
        | SemRole::Document
        | SemRole::DocumentWeb
        | SemRole::Emphasis
        | SemRole::Figure
        | SemRole::Form
        | SemRole::GridCell
        | SemRole::Group
        | SemRole::Heading
        | SemRole::Iframe
        | SemRole::Img
        | SemRole::Insertion
        | SemRole::Link
        | SemRole::ListItem
        | SemRole::Main
        | SemRole::Mark
        | SemRole::Marquee
        | SemRole::Math
        | SemRole::Menu
        | SemRole::Menubar
        | SemRole::MenuItem
        | SemRole::MenuItemCheckbox
        | SemRole::MenuItemRadio
        | SemRole::Meter
        | SemRole::Navigation
        | SemRole::Note
        | SemRole::Option
        | SemRole::Paragraph
        | SemRole::PasswordBox
        | SemRole::Popover
        | SemRole::Presentation
        | SemRole::ProgressBar
        | SemRole::Radio
        | SemRole::RadioGroup
        | SemRole::Region
        | SemRole::Row
        | SemRole::RowGroup
        | SemRole::RowHeader
        | SemRole::Scrollbar
        | SemRole::Search
        | SemRole::SearchBox
        | SemRole::Separator
        | SemRole::Slider
        | SemRole::SpinButton
        | SemRole::StaticText
        | SemRole::Status
        | SemRole::Strong
        | SemRole::Subscript
        | SemRole::Suggestion
        | SemRole::Summary
        | SemRole::Superscript
        | SemRole::Switch
        | SemRole::Tab
        | SemRole::TabList
        | SemRole::TabPanel
        | SemRole::Term
        | SemRole::Terminal
        | SemRole::TextBox
        | SemRole::Time
        | SemRole::Timer
        | SemRole::Tooltip
        | SemRole::TreeItem
        | SemRole::Window => false,
    }
}

/// Landmarks looked at when asking whether a container holds the main content.
const MAIN_PROBE: usize = 64;

/// PK-4: may the container release unmodified keys? Decided from what the **source** reported
/// (`SrcBasis::native`), never from the fused role: an add-on may re-role a big wrapper as a list
/// (a plugin fact), and that must not hand it the arrows of a whole page. Also refused: the
/// document root, a container that holds the main content (an ancestor of a `main` landmark, or
/// one itself), and one that owns no focusable item (nothing in it could use the keys).
pub(super) fn is_collection(d: &WebDoc, container: DocNodeId) -> bool {
    if d.root() == Some(container) || !collection_role(native_role(d, container)) {
        return false;
    }
    if d.next_in(container, Cat::FOCUSABLE, container).is_none() {
        return false;
    }
    // A `main` landmark inside the container (or the container being one) makes it the page.
    let mut at = container;
    for _ in 0..MAIN_PROBE {
        match d.next_in(at, Cat::LANDMARK, container) {
            Some(l) if native_role(d, l) == SemRole::Main => return false,
            Some(l) => at = l,
            None => break,
        }
    }
    true
}

/// PK-8: the nearest ancestor-or-self of `id` that declares a pass set, with the set. The walk
/// never crosses a nested document and is bounded like every ancestor walk here.
pub(super) fn nearest_pass(d: &WebDoc, id: DocNodeId) -> Option<(DocNodeId, Arc<PassSet>)> {
    let mut cur = Some(id);
    for _ in 0..super::commands::WALK_HOPS {
        let n = cur?;
        if let Some(set) = d
            .node(n)
            .and_then(|v| v.data)
            .and_then(|m| m.policy.as_ref())
            .and_then(|p| p.pass.as_ref())
        {
            return Some((n, Arc::clone(set)));
        }
        if is_doc_boundary(d, n) {
            return None;
        }
        cur = d.parent(n);
    }
    None
}

/// The newest grab set of this message goes out before the first utterance or cue of it, and the
/// ones it replaces are dropped: the page must hold its keys by the time the user hears the item
/// that was just focused, so the window in which a key still meets the old set starts at the
/// focus event and not after the speech has been queued.
pub(crate) fn grab_set_before_speech(fx: &mut ReaderEffects) {
    let Some(last) = fx
        .iter()
        .rposition(|e| matches!(e, ReaderEffect::SetGrabSet(_)))
    else {
        return;
    };
    let newest = fx.remove(last);
    fx.retain(|e| !matches!(e, ReaderEffect::SetGrabSet(_)));
    let at = fx
        .iter()
        .position(|e| matches!(e, ReaderEffect::Speak(_) | ReaderEffect::Cue(_)))
        .unwrap_or(fx.len());
    fx.insert(at, newest);
}

impl BrowseState {
    /// The compiled grabs of `set` against the keymap in force, cached.
    fn pass_grabs(
        &self,
        set: &Arc<PassSet>,
        collection: bool,
        index: &Arc<crate::commands::PassIndex>,
    ) -> Arc<PassGrabs> {
        let mut cache = self.pass.cache.borrow_mut();
        if let Some(e) = cache.iter().find(|e| {
            Arc::ptr_eq(&e.set, set) && e.collection == collection && Arc::ptr_eq(&e.index, index)
        }) {
            return Arc::clone(&e.grabs);
        }
        let compiled = index.compile(&set.chords, collection);
        if !compiled.dropped.is_empty() {
            // Counts only: no chord text in a log (a third party chose the strings).
            tracing::info!(
                target: "gorca_core::browse",
                what = "pass_set_dropped",
                dropped = compiled.dropped.len(),
                kept = set.chords.len() - compiled.dropped.len().min(set.chords.len()),
            );
        }
        let grabs = Arc::new(compiled.grabs);
        if cache.len() >= CACHE {
            cache.remove(0);
        }
        cache.push(CacheEntry {
            set: Arc::clone(set),
            collection,
            index: Arc::clone(index),
            grabs: Arc::clone(&grabs),
        });
        grabs
    }
}

impl Reader {
    /// PK-5: the pass set that is active now, if any. Reads the mirror (O(depth) and one
    /// interval test), allocates only when a set is active.
    pub(crate) fn web_pass_now(&self) -> Option<ActivePass> {
        self.web_pass_probe().ok()
    }

    /// [`Reader::web_pass_now`] with the reason there is no active set (a short code for the log:
    /// no content, nothing to leak).
    pub(crate) fn web_pass_probe(&self) -> Result<ActivePass, &'static str> {
        let b = self.web.as_ref().ok_or("no-web")?;
        if !self.cmd.effective.browse.addon_input {
            return Err("addon-input-off");
        }
        // ADR-0032 UP-2: an `addon-keys-off` profile makes every add-on pass set of this scope
        // inactive; `pin-focus` docs are in focus mode and browse never probes them.
        if self.input_addon_off() {
            return Err("profile-addon-off");
        }
        if self.input_pin_active() {
            return Err("profile-pin");
        }
        let WebMode::Browse { doc, cur, .. } = b.mode else {
            return Err("not-browse");
        };
        let (fdoc, fid) = b.focus_node.ok_or("no-focus-node")?;
        if fdoc != doc {
            return Err("focus-in-other-doc");
        }
        let h = b.docs.get(doc).ok_or("no-doc")?;
        let (container, set, collection) = h.read.with(|d| {
            if d.policy_nodes() == 0 {
                return Err("no-policy");
            }
            // The focus is a plain node: not a field, not secret (PK-5).
            if crate::speakable::secret(d, fid) || node_facts(d, fid).1.editable {
                return Err("focus-is-field");
            }
            let (container, set) = nearest_pass(d, fid).ok_or("no-container")?;
            // The browse cursor is inside the container too.
            let (lo, hi) = d.subtree_range(container).ok_or("container-gone")?;
            let at = d.position(cur.node).ok_or("cursor-gone")?;
            if !(lo..hi).contains(&at) {
                return Err("cursor-outside");
            }
            let collection = is_collection(d, container);
            Ok((container, set, collection))
        })?;
        let grabs = b.pass_grabs(&set, collection, &self.keys.pass);
        Ok(ActivePass {
            doc,
            container,
            set,
            grabs,
        })
    }

    /// Publish a new grab set when the active pass set changed since the last one (PK-6), and
    /// announce a change of who has the keys (`report.addon_keys`). Called after every browse
    /// command, focus move and mirror change, so the keys come back at once when the cursor
    /// leaves the container.
    pub(crate) fn web_sync_pass_grabs(&mut self, fx: &mut ReaderEffects) {
        self.web_sync_pass(fx, true);
    }

    pub(crate) fn web_sync_pass(&mut self, fx: &mut ReaderEffects, announce: bool) {
        if self.web.is_none() {
            return;
        }
        let profile_off = self.input_addon_off();
        let browsing = matches!(self.mode, Mode::Browse { .. });
        let probe = if browsing {
            self.web_pass_probe()
        } else {
            Err("not-browsing")
        };
        let why = probe.as_ref().err().copied().unwrap_or("active");
        let now = probe.ok();
        let Some(b) = self.web.as_ref() else { return };
        let built_differs = browsing && *b.pass.built.borrow() != now;
        if built_differs {
            fx.push(ReaderEffect::SetGrabSet(self.current_grabs()));
            grab_set_before_speech(fx);
            if let Some(b) = self.web.as_mut() {
                b.pass.grab_sets += 1;
            }
        }
        let Some(b) = self.web.as_mut() else { return };
        let told = b.pass.told.take();
        let changed = match (&told, &now) {
            (None, None) => false,
            (Some(a), Some(c)) => !a.same_set(c),
            (None, Some(_)) | (Some(_), None) => true,
        };
        b.pass.told.clone_from(&now);
        if !changed {
            return;
        }
        b.pass.changes += 1;
        // Counts and a flag only: no chord, selector or content (ADR-0032 LG rules).
        tracing::info!(
            target: "gorca_core::browse",
            what = "pass_active",
            active = now.is_some(),
            why = why,
            changes = b.pass.changes,
            grab_sets = b.pass.grab_sets,
            race = b.pass.race,
        );
        // Leaving browse mode is the mode's own announcement: nothing more to say. An
        // `addon-keys-off` profile scope is silent (UP-8): no pass set becomes active there.
        if !announce || !browsing || profile_off {
            return;
        }
        self.announce_addon_keys(now.is_some(), fx);
    }

    /// `report.addon_keys`: the earcon, the words, or nothing. Silencing never changes the keys.
    fn announce_addon_keys(&mut self, page_has_keys: bool, fx: &mut ReaderEffects) {
        use gorca_config::AddonKeysReport;
        use gorca_i18n::{MsgId as M, t};
        match self.cmd.effective.report.addon_keys {
            AddonKeysReport::Cue => fx.push(ReaderEffect::Cue(if page_has_keys {
                gorca_output_api::CueId::AddonKeysOn
            } else {
                gorca_output_api::CueId::AddonKeysOff
            })),
            AddonKeysReport::Word => {
                let w = if page_has_keys {
                    t(M::AddonKeysPage)
                } else {
                    t(M::AddonKeysReader)
                };
                self.say_queued(w, fx);
            }
            AddonKeysReport::Off => {}
        }
    }

    /// PK-7: a chord of the active set arrived grabbed. Counted, never re-injected: it runs its
    /// browse binding as it would without the plugin.
    pub(crate) fn note_pass_race(&mut self, ev: &KeyEvent) {
        let Some(b) = self.web.as_mut() else { return };
        let hit = b
            .pass
            .built
            .borrow()
            .as_ref()
            .is_some_and(|a| a.grabs.matches(ev.keysym, ev.modifiers));
        if hit && ev.pressed {
            b.pass.race += 1;
            tracing::info!(target: "gorca_core::browse", what = "pass_race", total = b.pass.race);
        }
    }

    /// PK-7: a key of the active set arrived while the new grab set was in flight (the lane's
    /// `Ambiguous`). It is lost; counted exactly once, here, and the reader asks for it again.
    pub(crate) fn note_pass_lost(&mut self, ev: &KeyEvent) {
        let Some(b) = self.web.as_mut() else { return };
        let hit = b
            .pass
            .built
            .borrow()
            .as_ref()
            .is_some_and(|a| a.grabs.matches(ev.keysym, ev.modifiers));
        if hit && ev.pressed {
            b.pass.lost += 1;
            tracing::info!(target: "gorca_core::browse", what = "pass_lost", total = b.pass.lost);
        }
    }

    /// Learn mode: would an add-on's active set hand this key to the page? Gorca says so in its
    /// own words; the add-on's self-chosen name is never spoken (a third party picks it).
    pub(crate) fn pass_releases(&self, ev: &KeyEvent) -> bool {
        let resumes_browse = matches!(
            self.mode,
            Mode::InputHelp {
                resume: crate::mode::BaseMode::Browse { .. }
            }
        );
        resumes_browse
            && self
                .web_pass_now()
                .is_some_and(|a| a.grabs.matches(ev.keysym, ev.modifiers))
    }
}
