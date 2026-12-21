// SPDX-License-Identifier: GPL-3.0-or-later
//! Lock-free directory of per-app mirrors for the Reader (PC-1).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use arc_swap::ArcSwap;
use gorca_mirror::{MirrorHandle, MirrorRead};
use gorca_model::{
    AppId, ConnectorKind, EditQuirks, IdentityEvidence, Lookup, NodeKey, NodeSnapshot, NodeView,
    TextUnit,
};

/// Who is behind an application connection, for budgets that a misbehaving local app must not
/// escape by reconnecting, taking a new bus name or opening more connections: the process id the
/// connector read from the bus credentials. A pid-less connection (credentials unavailable)
/// shares one owner with every other. Budgets are token buckets that refill within a second and
/// stay in the table until idle, so a reconnect carries the spent budget over, and a reused pid
/// at worst meets a bucket that has refilled.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Owner {
    Pid(u32),
    Unknown,
}

/// Maps an `AppId` to its mirror read handle. Readers load the current map without a lock;
/// the supervisor replaces it (copy-on-write) when an app appears or goes away, which is rare.
#[derive(Debug, Default)]
pub struct MirrorDirectory {
    apps: ArcSwap<HashMap<AppId, MirrorHandle>>,
    /// Applications whose text offsets the native text window cannot follow (UTF-8 byte
    /// offsets, as the connector reported): the native text layer leaves them alone.
    /// Gecko's UTF-16 offsets are followed as they are (`TextUnit::window_follows`).
    unfollowed_text: ArcSwap<HashSet<AppId>>,
    /// The text unit each app counts offsets in (unknown apps are scalars). The review text
    /// model needs the unit to measure line widths against wire ranges (R9-S2).
    text_units: ArcSwap<HashMap<AppId, TextUnit>>,
    /// Per-app insert-offset slack (connector quirk data); apps without the quirk are absent.
    insert_slack: ArcSwap<HashMap<AppId, u32>>,
    /// Per-app editing-presenter facts (connector quirk data); apps without a row are absent.
    edit_quirks: ArcSwap<HashMap<AppId, EditQuirks>>,
    /// Per-app end of the "tree creation" window (connector quirk `page_events_settle_ms`):
    /// a document that appears before it was built for the reader's wake-up call, not loaded by
    /// the user's navigation.
    settle_until: ArcSwap<HashMap<AppId, std::time::Instant>>,
    /// Process id of each application connection, as the connector reported it (M4b budgets).
    pids: ArcSwap<HashMap<AppId, u32>>,
    /// Applications whose presentation goes through the installed `AppPolicy`.
    policy: ArcSwap<HashSet<AppId>>,
    /// The application name each connection reported (profile triggers, ADR-0016 TR-1).
    names: ArcSwap<HashMap<AppId, Arc<str>>>,
    /// The verified application identity the connector reported: `exe` file name, `snap:<name>`
    /// or `flatpak:<id>` (ADR-0032 UP-1).
    exes: ArcSwap<HashMap<AppId, Arc<str>>>,
    /// The application root node each connection reported (AppInfo.root), for moving to an
    /// application/window (chooser notification actions).
    roots: ArcSwap<HashMap<AppId, NodeKey>>,
    /// Application roots in the deterministic order they appeared (the desktop root's surface
    /// stacking order, ADR-0035 2.1).
    surface_order: ArcSwap<Vec<AppId>>,
    /// Verified identity evidence of each application peer (ADR-0031 §2.11.1); absent means
    /// `Unknown` (fail closed).
    evidence: ArcSwap<HashMap<AppId, IdentityEvidence>>,
    /// Applications whose peer shares gorca's uid (SS-0).
    same_uid: ArcSwap<HashSet<AppId>>,
    /// Applications whose tree contains a terminal node (AP-3: third parties stay off).
    terminal: ArcSwap<HashSet<AppId>>,
    /// The connector that owns each application (explain labels, ADR-0014 section 7.2).
    connector_kinds: ArcSwap<HashMap<AppId, ConnectorKind>>,
    /// X-5 sensitive applications (matched against the denylist, sticky for the app lifetime).
    sensitive: ArcSwap<HashSet<AppId>>,
    /// ADR-0002 X-10 private/incognito browser window frames, for fail-closed announcement and
    /// fetch checks even before the mirror subtree mark lands.
    private_windows: ArcSwap<HashSet<NodeKey>>,
    /// Applications verified as the GNOME Shell (X-6 prompt-root recognition, ADR-0002).
    verified_shells: ArcSwap<HashSet<AppId>>,
}

impl MirrorDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, app: AppId, handle: &MirrorHandle) {
        self.apps.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.insert(app, handle.clone());
            next
        });
    }

    /// Record the unit the app counts text in. Unknown apps count as scalars.
    pub fn set_text_unit(&self, app: AppId, unit: TextUnit) {
        let follows = unit.window_follows();
        self.unfollowed_text.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            if follows {
                next.remove(&app);
            } else {
                next.insert(app);
            }
            next
        });
        self.text_units.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            if unit == TextUnit::Scalar {
                next.remove(&app);
            } else {
                next.insert(app, unit);
            }
            next
        });
    }

    /// The unit `app` counts text offsets in (scalars when unknown).
    pub fn text_unit(&self, app: AppId) -> TextUnit {
        self.text_units
            .load()
            .get(&app)
            .copied()
            .unwrap_or(TextUnit::Scalar)
    }

    /// Record the app's editing-presenter facts (connector quirk table, ADR-0008).
    pub fn set_edit_quirks(&self, app: AppId, q: EditQuirks) {
        self.edit_quirks.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            if q == EditQuirks::default() {
                next.remove(&app);
            } else {
                next.insert(app, q);
            }
            next
        });
    }

    /// The app's editing-presenter facts: the defaults unless its connector declared a row.
    pub fn edit_quirks(&self, app: AppId) -> EditQuirks {
        self.edit_quirks
            .load()
            .get(&app)
            .copied()
            .unwrap_or_default()
    }

    /// Record the app's insert-offset slack (connector quirk `gecko-insert-offset`).
    pub fn set_text_insert_slack(&self, app: AppId, slack: u32) {
        self.insert_slack.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            if slack == 0 {
                next.remove(&app);
            } else {
                next.insert(app, slack);
            }
            next
        });
    }

    /// Open the app's tree-creation window for `ms` milliseconds from now (0: no window).
    pub fn set_page_events_settle(&self, app: AppId, ms: u32) {
        if ms == 0 {
            return;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(ms));
        self.settle_until.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.entry(app).or_insert(until);
            next
        });
    }

    /// Is `app` still inside its tree-creation window at `now`?
    pub fn is_settling(&self, app: AppId, now: std::time::Instant) -> bool {
        self.settle_until.load().get(&app).is_some_and(|t| now < *t)
    }

    /// The app's insert-offset slack: 0 unless its connector declared the quirk.
    pub fn text_insert_slack(&self, app: AppId) -> u32 {
        self.insert_slack.load().get(&app).copied().unwrap_or(0)
    }

    /// May the native text layer track this app's text fields? True for scalars (GTK, St) and
    /// for Gecko's UTF-16 offsets; false for byte offsets.
    pub fn text_window_follows(&self, app: AppId) -> bool {
        !self.unfollowed_text.load().contains(&app)
    }

    /// Record the connector that announced `app`.
    pub fn set_connector_kind(&self, app: AppId, kind: ConnectorKind) {
        self.connector_kinds.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.insert(app, kind);
            next
        });
    }

    /// The connector that announced `app`, when known.
    pub fn connector_kind(&self, app: AppId) -> Option<ConnectorKind> {
        self.connector_kinds.load().get(&app).copied()
    }

    /// Record the process behind `app` (`None` when the connector could not tell).
    pub fn set_pid(&self, app: AppId, pid: Option<u32>) {
        self.pids.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            match pid {
                Some(p) => next.insert(app, p),
                None => next.remove(&app),
            };
            next
        });
    }

    /// Record the name `app` reported at registration (`None` clears it).
    pub fn set_app_name(&self, app: AppId, name: Option<&Arc<str>>) {
        self.names.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            match name {
                Some(n) => next.insert(app, Arc::clone(n)),
                None => next.remove(&app),
            };
            next
        });
    }

    /// The name `app` reported, wait-free.
    pub fn app_name(&self, app: AppId) -> Option<Arc<str>> {
        self.names.load().get(&app).cloned()
    }

    /// Record the application root node (`None` clears it).
    pub fn set_root(&self, app: AppId, root: Option<NodeKey>) {
        self.roots.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            match root {
                Some(k) => next.insert(app, k),
                None => next.remove(&app),
            };
            next
        });
        self.surface_order.rcu(|cur| {
            let mut next = Vec::clone(cur);
            match root {
                Some(_) => {
                    if !next.contains(&app) {
                        next.push(app);
                    }
                }
                None => next.retain(|a| *a != app),
            }
            next
        });
    }

    /// The application root node, if the connection reported one.
    pub fn app_root(&self, app: AppId) -> Option<NodeKey> {
        self.roots.load().get(&app).copied()
    }

    /// Every application root in deterministic appearance order (the desktop root's surfaces).
    pub fn app_roots_ordered(&self) -> Vec<NodeKey> {
        let order = self.surface_order.load();
        let roots = self.roots.load();
        let mut out = Vec::with_capacity(order.len());
        for app in order.iter() {
            if let Some(k) = roots.get(app)
                && !out.contains(k)
            {
                out.push(*k);
            }
        }
        for (app, k) in roots.iter() {
            if !order.contains(app) && !out.contains(k) {
                out.push(*k);
            }
        }
        out
    }

    /// Find a live application by name or executable file name (case-insensitive) and return
    /// its root node. Used by chooser notification move actions; a gone application is `None`.
    pub fn find_app_root(&self, name: &str) -> Option<NodeKey> {
        let needle = name.trim();
        if needle.is_empty() {
            return None;
        }
        let needle_lower = needle.to_lowercase();
        let roots = self.roots.load();
        let names = self.names.load();
        let exes = self.exes.load();
        for (app, root) in roots.iter() {
            let name_hit = names
                .get(app)
                .is_some_and(|n| n.to_lowercase() == needle_lower);
            let exe_hit = exes.get(app).is_some_and(|e| {
                let e = e.rsplit('/').next().unwrap_or(e);
                e.to_lowercase() == needle_lower || e.to_lowercase().starts_with(&needle_lower)
            });
            if name_hit || exe_hit {
                return Some(*root);
            }
        }
        None
    }

    /// Record the verified identity `app` reported (`None` clears it).
    pub fn set_app_exe(&self, app: AppId, exe: Option<&Arc<str>>) {
        self.exes.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            match exe {
                Some(n) if !n.is_empty() => next.insert(app, Arc::clone(n)),
                Some(_) | None => next.remove(&app),
            };
            next
        });
    }

    /// The verified identity `app` reported (ADR-0032 UP-1), wait-free.
    pub fn app_exe(&self, app: AppId) -> Option<Arc<str>> {
        self.exes.load().get(&app).cloned()
    }

    /// Record the verified identity evidence of `app` (`Unknown` clears it).
    pub fn set_app_evidence(&self, app: AppId, evidence: &IdentityEvidence) {
        self.evidence.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            if *evidence == IdentityEvidence::Unknown {
                next.remove(&app);
            } else {
                next.insert(app, evidence.clone());
            }
            next
        });
    }

    /// The verified identity evidence of `app` (Unknown when absent, fail closed).
    pub fn app_evidence(&self, app: AppId) -> IdentityEvidence {
        self.evidence
            .load()
            .get(&app)
            .cloned()
            .unwrap_or(IdentityEvidence::Unknown)
    }

    /// Record whether `app`'s peer shares gorca's uid.
    pub fn set_app_same_uid(&self, app: AppId, same: bool) {
        self.same_uid.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            if same {
                next.insert(app);
            } else {
                next.remove(&app);
            }
            next
        });
    }

    /// Whether `app`'s peer shares gorca's uid (false when unknown, fail closed).
    pub fn app_same_uid(&self, app: AppId) -> bool {
        self.same_uid.load().contains(&app)
    }

    /// Record that `app`'s tree contains a terminal node (AP-3).
    pub fn set_app_has_terminal(&self, app: AppId, on: bool) {
        self.terminal.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            if on {
                next.insert(app);
            } else {
                next.remove(&app);
            }
            next
        });
    }

    /// Whether `app`'s tree contains a terminal node (false when unknown).
    pub fn app_has_terminal(&self, app: AppId) -> bool {
        self.terminal.load().contains(&app)
    }

    /// Mark `app` X-5 sensitive (sticky until the app leaves the directory).
    pub fn mark_app_sensitive(&self, app: AppId) {
        self.sensitive.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            next.insert(app);
            next
        });
    }

    /// Whether `app` matched the X-5 sensitive-app denylist.
    pub fn app_sensitive(&self, app: AppId) -> bool {
        self.sensitive.load().contains(&app)
    }

    /// Record an X-10 private/incognito browser window frame.
    pub fn mark_private_window(&self, window: NodeKey) {
        self.private_windows.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            next.insert(window);
            next
        });
    }

    /// Whether `app` has any known X-10 private window frame.
    pub fn has_private_window(&self, app: AppId) -> bool {
        self.private_windows.load().iter().any(|k| k.app == app)
    }

    /// The known X-10 private window frames of `app`.
    pub fn private_roots(&self, app: AppId) -> Vec<NodeKey> {
        self.private_windows
            .load()
            .iter()
            .copied()
            .filter(|k| k.app == app)
            .collect()
    }

    /// Record whether `app` is the verified Shell (X-6 prompt-root rules).
    pub fn set_verified_shell(&self, app: AppId, on: bool) {
        self.verified_shells.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            if on {
                next.insert(app);
            } else {
                next.remove(&app);
            }
            next
        });
    }

    /// Whether `app` was verified as the Shell.
    pub fn verified_shell(&self, app: AppId) -> bool {
        self.verified_shells.load().contains(&app)
    }

    /// Whether `key` is inside an X-10 private window frame of its application. Fail closed when
    /// the application has a private window and the chain cannot prove the node is outside it
    /// (unknown node or ancestor, cross-application link, or the depth bound).
    pub fn in_private_window(&self, key: NodeKey) -> bool {
        let windows = self.private_windows.load();
        if windows.is_empty() {
            return false;
        }
        let roots: Vec<NodeKey> = windows
            .iter()
            .copied()
            .filter(|k| k.app == key.app)
            .collect();
        if roots.is_empty() {
            return false;
        }
        if roots.contains(&key) {
            return true;
        }
        let Lookup::Hit(snap) = self.lookup(key) else {
            return true;
        };
        let max_hops =
            usize::try_from(gorca_doc_source_api::limits::MAX_DEPTH).unwrap_or(usize::MAX);
        let mut cur = snap.parent();
        for _ in 0..max_hops {
            let Some(k) = cur else { return false };
            if k.app != key.app {
                return true;
            }
            if roots.contains(&k) {
                return true;
            }
            match self.lookup(k) {
                Lookup::Hit(s) => cur = s.parent(),
                Lookup::Miss | Lookup::Gone => return true,
            }
        }
        true
    }

    /// Mark whether `app` is presented through the installed policy.
    pub fn set_policy(&self, app: AppId, on: bool) {
        self.policy.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            if on {
                next.insert(app);
            } else {
                next.remove(&app);
            }
            next
        });
    }

    pub fn has_policy(&self, app: AppId) -> bool {
        self.policy.load().contains(&app)
    }

    /// The owner whose budgets `app` spends.
    pub fn owner(&self, app: AppId) -> Owner {
        self.pids
            .load()
            .get(&app)
            .map_or(Owner::Unknown, |p| Owner::Pid(*p))
    }

    /// Every application currently in the directory, in deterministic order (probe/tests).
    pub fn app_ids(&self) -> Vec<AppId> {
        let mut ids: Vec<AppId> = self.apps.load().keys().copied().collect();
        ids.sort_by_key(|a| (a.connector.0, a.serial));
        ids
    }

    pub fn remove(&self, app: AppId) {
        self.set_pid(app, None);
        self.set_app_name(app, None);
        self.set_app_exe(app, None);
        self.set_app_evidence(app, &IdentityEvidence::Unknown);
        self.set_app_same_uid(app, false);
        self.set_app_has_terminal(app, false);
        self.connector_kinds.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.remove(&app);
            next
        });
        self.set_root(app, None);
        self.set_policy(app, false);
        self.sensitive.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            next.remove(&app);
            next
        });
        self.private_windows.rcu(|cur| {
            let mut next = HashSet::clone(cur);
            next.retain(|k| k.app != app);
            next
        });
        self.set_verified_shell(app, false);
        self.set_text_unit(app, TextUnit::Scalar);
        self.set_text_insert_slack(app, 0);
        self.set_edit_quirks(app, EditQuirks::default());
        self.settle_until.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.remove(&app);
            next
        });
        self.apps.rcu(|cur| {
            let mut next = HashMap::clone(cur);
            next.remove(&app);
            next
        });
    }

    /// Visit up to `limit` live snapshots of `app`, stopping early when `f` returns true. False
    /// for an unknown app. Bounded by the caller's limit (X-6 fetch ancestry gap fallback).
    pub fn any_live(
        &self,
        app: AppId,
        limit: usize,
        f: impl FnMut(NodeKey, &Arc<NodeSnapshot>) -> bool,
    ) -> bool {
        match self.apps.load().get(&app) {
            Some(m) => m.any_live(limit, f),
            None => false,
        }
    }

    /// Wait-free. An unknown app is `Gone`: its keys must never resolve to something else (I-3).
    pub fn lookup(&self, k: NodeKey) -> Lookup<Arc<NodeSnapshot>> {
        match self.apps.load().get(&k.app) {
            Some(m) => m.get(k),
            None => Lookup::Gone,
        }
    }

    /// Like [`MirrorDirectory::lookup`] with the stale mask and aging applied (B-1 5.2).
    pub fn view(&self, k: NodeKey) -> Lookup<NodeView> {
        match self.apps.load().get(&k.app) {
            Some(m) => m.view(k),
            None => Lookup::Gone,
        }
    }

    /// The app's mirror read handle (one directory lookup, then lock-free reads).
    pub fn handle(&self, app: AppId) -> Option<MirrorHandle> {
        self.apps.load().get(&app).cloned()
    }

    /// The app's mirror write sequence (what a request issued now records as `issued_at`); 0 for
    /// an unknown app.
    pub fn seq(&self, app: AppId) -> u64 {
        self.apps.load().get(&app).map_or(0, MirrorRead::seq)
    }

    /// A fresh sequence point of the app's mirror: for a trigger (a focus change) or a request
    /// about to be issued. 0 for an unknown app.
    pub fn bump_seq(&self, app: AppId) -> u64 {
        self.apps.load().get(&app).map_or(0, MirrorRead::bump_seq)
    }

    /// Counters of an app's mirror; `None` once the app is gone and its mirror released.
    pub fn stats(&self, app: AppId) -> Option<gorca_mirror::MirrorStats> {
        self.apps.load().get(&app).map(MirrorRead::stats)
    }

    pub fn len(&self) -> usize {
        self.apps.load().len()
    }

    pub fn is_empty(&self) -> bool {
        self.apps.load().is_empty()
    }
}

impl crate::review::NavSource for MirrorDirectory {
    fn view(&self, k: NodeKey) -> Lookup<NodeView> {
        MirrorDirectory::view(self, k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_mirror::mirror;
    use gorca_model::{ConnectorId, Freshness, LocalId, Role, SnapshotBatch, StateSet};
    use std::time::Instant;

    fn app(n: u32) -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: n,
        }
    }

    fn snap(a: u32, n: u64) -> Arc<NodeSnapshot> {
        Arc::new(
            NodeSnapshot::new(
                NodeKey {
                    app: app(a),
                    local: LocalId(n),
                },
                Freshness::Fresh { at: Instant::now() },
            )
            .with_name(Some(Arc::from("ok")))
            .with_have(gorca_model::PropMask::PRESENT)
            .with_source(Role::Button, StateSet::empty()),
        )
    }

    #[test]
    fn lookup_routes_by_app_and_unknown_apps_are_gone() {
        let dir = MirrorDirectory::new();
        let (mut w, h) = mirror();
        w.apply(
            SnapshotBatch {
                nodes: vec![snap(1, 5)],
                ..Default::default()
            },
            gorca_mirror::ApplyOrigin::Push,
        );
        dir.insert(app(1), &h);
        let k = NodeKey {
            app: app(1),
            local: LocalId(5),
        };
        assert!(dir.lookup(k).hit().is_some());
        assert_eq!(
            dir.lookup(NodeKey {
                app: app(1),
                local: LocalId(6)
            }),
            Lookup::Miss
        );
        assert_eq!(
            dir.lookup(NodeKey {
                app: app(2),
                local: LocalId(5)
            }),
            Lookup::Gone
        );
        dir.remove(app(1));
        assert_eq!(dir.lookup(k), Lookup::Gone);
        assert!(dir.is_empty());
    }

    #[test]
    fn find_app_root_matches_name_or_exe_and_clears_when_the_app_is_gone() {
        let dir = MirrorDirectory::new();
        let root = NodeKey {
            app: app(1),
            local: LocalId(1),
        };
        let name: Arc<str> = Arc::from("GNOME Shell");
        dir.set_app_name(app(1), Some(&name));
        dir.set_root(app(1), Some(root));
        assert_eq!(dir.find_app_root("gnome shell"), Some(root));
        assert_eq!(dir.find_app_root("  "), None);
        assert_eq!(dir.find_app_root("other"), None);
        dir.set_app_name(app(1), None);
        let exe: Arc<str> = Arc::from("/usr/bin/firefox-esr");
        dir.set_app_exe(app(1), Some(&exe));
        assert_eq!(dir.find_app_root("firefox"), Some(root));
        assert_eq!(dir.find_app_root("firefox-esr"), Some(root));
        dir.remove(app(1));
        assert_eq!(dir.find_app_root("firefox-esr"), None);
        assert_eq!(dir.app_root(app(1)), None);
    }

    #[test]
    fn owners_are_processes_stable_across_reconnects_and_never_per_connection() {
        let dir = MirrorDirectory::new();
        dir.set_pid(app(1), Some(100));
        dir.set_pid(app(2), Some(100));
        dir.set_pid(app(3), Some(200));
        assert_eq!(
            dir.owner(app(1)),
            dir.owner(app(2)),
            "two names, one process"
        );
        assert_ne!(dir.owner(app(1)), dir.owner(app(3)));
        // The process disconnects and comes back under a new connection: the same owner, so the
        // budget it had spent is still its own.
        let before = dir.owner(app(1));
        dir.remove(app(1));
        dir.remove(app(2));
        dir.set_pid(app(4), Some(100));
        assert_eq!(dir.owner(app(4)), before);
        // No credentials: one shared owner, so a new connection is no fresh budget.
        dir.set_pid(app(5), None);
        dir.set_pid(app(6), None);
        assert_eq!(dir.owner(app(5)), Owner::Unknown);
        assert_eq!(dir.owner(app(5)), dir.owner(app(6)));
    }
}
