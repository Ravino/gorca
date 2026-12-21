// SPDX-License-Identifier: GPL-3.0-or-later
//! The user's packages at run time (ADR-0031 §2.3): scan `$XDG_DATA_HOME/gorca/plugins`, read the
//! trust file, derive each package's [`LocalState`], activate the trusted site packages and stop
//! what is no longer trusted. All of it runs off the key path: at start, and on the watcher's
//! thread when a file changes.
//!
//! Fail closed:
//! * nothing is compiled unless the manifest matches the user's record and the full package digest
//!   read now equals the record's (LS-1);
//! * a file that changes under a running package stops it at once (the watcher reports the event
//!   before anything is re-read) and it is activated again only if the bytes still match the
//!   record;
//! * an unusable trust file stops every third-party package (TR-2).

use std::sync::atomic::AtomicU64;

use gorca_plugin_host::local::Found;
use gorca_plugin_host::package::PackageError;
use gorca_plugin_host::package::digest_dir;
use gorca_plugin_host::trust::parse_perm;
use gorca_plugin_host::trust_store;
use gorca_plugin_host::watch::{Change, WatchSpec, Watcher};

use super::{
    Activation, Arc, AtomicBool, AtomicOrdering, Entry, Inputs, LocalReport, LocalState, Mutex,
    Notice, Perms, PluginRuntime, Registry, Source, TrustFile, TrustRecord, World,
    load_dir_traced_scoped, lock, register_catalogs,
};

/// The manifest world of a package inspection, `None` when it was refused.
fn insp_world(
    insp: &Result<gorca_plugin_host::package::Inspection, PackageError>,
) -> Option<World> {
    insp.as_ref().ok().map(|i| i.manifest.world)
}

/// The user-facing notice a local package's state produces, at most once per `(id, kind,
/// digest)` per session (ADR-0031 §2.3.2). No notice while the trust file is unusable: the one
/// trust-file notice covers that state.
fn addon_notice(
    f: &Found,
    trust: &TrustFile,
    state: &LocalState,
    record: Option<&TrustRecord>,
    seen: &mut std::collections::BTreeSet<(String, u8, [u8; 32])>,
) -> Option<Notice> {
    if matches!(trust, TrustFile::Unusable(_)) {
        return None;
    }
    let Ok(insp) = &f.inspection else {
        return None;
    };
    let (kind, digest, name) = match state {
        LocalState::Found => {
            let digest = digest_dir(&f.dir)
                .ok()
                .map_or(insp.manifest_sha256, |d| d.0);
            (0u8, digest, insp.manifest.name.clone())
        }
        LocalState::Changed { .. } => {
            let digest = digest_dir(&f.dir)
                .ok()
                .map_or(insp.manifest_sha256, |d| d.0);
            (1u8, digest, insp.manifest.name.clone())
        }
        LocalState::Incompatible => {
            let digest = record.map_or([0u8; 32], |r| r.digest.0);
            (2u8, digest, insp.manifest.name.clone())
        }
        _ => return None,
    };
    if !seen.insert((f.name.clone(), kind, digest)) {
        return None;
    }
    let name = if name.is_empty() {
        f.name.clone()
    } else {
        name
    };
    Some(match kind {
        0 => Notice::AddonFound {
            id: f.name.clone(),
            name,
        },
        1 => Notice::AddonChanged {
            id: f.name.clone(),
            name,
        },
        _ => Notice::AddonIncompatible {
            id: f.name.clone(),
            name,
        },
    })
}

impl PluginRuntime {
    /// Re-read the trust file and the user's packages and bring the running set in line with
    /// them. Serialised; blocking (it may compile a newly trusted component): never call it on
    /// the key path or from an async task.
    pub fn reload_now(&self) {
        let Some(l) = &self.local else { return };
        let _serial = lock(&l.reload_lock);
        let trust = l
            .trust_path
            .as_deref()
            .map_or(TrustFile::Absent, trust_store::read);
        let found = gorca_plugin_host::local::scan_with(&l.user_dir, l.scopes.as_deref());
        let old = self.registry();
        let mut table = lock(&l.table);
        let mut new_notices: Vec<Notice> = Vec::new();
        match &trust {
            TrustFile::Unusable(u) => {
                if table.trust_unusable != Some(*u) {
                    tracing::warn!(
                        code = u.code(),
                        "trust file unusable: third-party plugins are off"
                    );
                    new_notices.push(Notice::TrustFileUnusable(u.code()));
                    table.trust_unusable = Some(*u);
                }
            }
            TrustFile::Absent | TrustFile::Usable(_) => table.trust_unusable = None,
        }
        // A plugin that was quarantined while it ran stays so until its record changes.
        for e in old
            .entries
            .iter()
            .filter(|e| e.third_party() && e.quarantined.load(AtomicOrdering::Relaxed))
        {
            table.quarantine.insert(e.manifest.id.clone(), e.digest);
        }
        let mut third: Vec<Arc<Entry>> = Vec::new();
        let mut reports: Vec<LocalReport> = Vec::new();
        for f in &found {
            let record = trust.record(&f.name);
            if let Some(q) = table.quarantine.get(&f.name)
                && record.is_none_or(|r| r.digest != *q || !r.enabled)
            {
                table.quarantine.remove(&f.name);
            }
            let quarantined = table.quarantine.contains_key(&f.name);
            let mut activation = Activation::NotTried;
            let world_ok = match insp_world(&f.inspection) {
                Some(World::Site) => true,
                // 12g: an application plugin runs on Ordinary application scopes; a missing
                // system scopes package (l.scopes None) keeps it off (fail closed).
                Some(World::AppModule) => l.scopes.is_some(),
                Some(World::Data) | None => false,
            };
            if let (Ok(insp), Some(rec)) = (&f.inspection, record)
                && rec.enabled
                && !quarantined
                && insp.manifest_sha256 == rec.manifest
                && world_ok
            {
                match self.activate(f, rec, &old) {
                    Ok(e) => {
                        activation = Activation::Verified;
                        third.push(e);
                    }
                    Err(a) => activation = a,
                }
            }
            let state = gorca_plugin_host::local::derive(&Inputs {
                inspection: f.inspection.as_ref().map_err(PackageError::code),
                trust: &trust,
                record,
                activation,
                quarantined,
            });
            if let Some(n) = addon_notice(f, &trust, &state, record, &mut table.notified) {
                new_notices.push(n);
            }
            let before = table
                .reports
                .iter()
                .find(|r| r.id == f.name)
                .map(|r| &r.state);
            if before != Some(&state) {
                // Ids, states and digest prefixes only (LG-1).
                let digest = match &state {
                    LocalState::Trusted { digest, .. } | LocalState::Active { digest } => {
                        Some(digest.to_hex()[..12].to_owned())
                    }
                    _ => None,
                };
                let code = match &state {
                    LocalState::Invalid { code } => Some(code.as_str()),
                    _ => None,
                };
                tracing::info!(id = %f.name, state = state.name(), digest = ?digest, code, "local plugin package");
            }
            reports.push(LocalReport {
                id: f.name.clone(),
                state,
            });
        }
        // Whatever ran and is not in the new set stops now; its catalog goes with it.
        for e in old.entries.iter().filter(|e| e.third_party()) {
            if !third.iter().any(|n| Arc::ptr_eq(n, e)) {
                e.stop.store(true, AtomicOrdering::Relaxed);
                if !third.iter().any(|n| n.manifest.id == e.manifest.id) {
                    gorca_i18n::ext::unregister_extension(&e.manifest.id);
                }
            }
        }
        third.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        let mut all = self.first.clone();
        all.extend(third);
        *self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(Registry::new(all));
        table.reports = reports;
        drop(table);
        self.emit_notices(new_notices);
    }

    /// Verify the whole package against the record (PK-5: the bytes read here are the bytes
    /// compiled) and link it. `Err` says why not.
    fn activate(
        &self,
        f: &Found,
        rec: &TrustRecord,
        old: &Registry,
    ) -> Result<Arc<Entry>, Activation> {
        let Some(l) = &self.local else {
            return Err(Activation::NotTried);
        };
        let consent = rec
            .consent
            .iter()
            .filter_map(|c| parse_perm(c).ok())
            .fold(Perms::empty(), |a, p| a | p);
        let (res, _) = load_dir_traced_scoped(
            &f.dir,
            Source::User,
            true,
            consent,
            &l.pins,
            l.scopes.as_deref(),
        );
        // The files changed between the scan and now, or no longer validate: not what was trusted.
        let Ok(pkg) = res else {
            return Err(Activation::DigestDiffers);
        };
        if pkg.digest != rec.digest {
            return Err(Activation::DigestDiffers);
        }
        if let Some(e) = old.entries.iter().find(|e| {
            e.third_party()
                && !e.stopped()
                && e.manifest.id == pkg.manifest.id
                && e.digest == pkg.digest
        }) {
            return Ok(Arc::clone(e));
        }
        // Only now does the code generator see the component.
        let Ok(loaded) = l.compiler.link(&pkg.wasm, &pkg.digest) else {
            return Err(Activation::LinkFailed);
        };
        gorca_i18n::ext::unregister_extension(&pkg.manifest.id);
        register_catalogs(&pkg.manifest.id, &pkg.catalogs);
        Ok(Arc::new(Entry {
            manifest: pkg.manifest,
            tier: pkg.tier,
            grants: pkg.grants,
            loaded,
            extra_urls: Vec::new(),
            digest: pkg.digest,
            stop: Arc::new(AtomicBool::new(false)),
            masked_at: Mutex::new(Vec::new()),
            quarantined: AtomicBool::new(false),
            activations: AtomicU64::new(0),
        }))
    }

    /// What the runtime knows about each local package, by directory name.
    pub fn local_reports(&self) -> Vec<LocalReport> {
        self.local
            .as_ref()
            .map(|l| lock(&l.table).reports.clone())
            .unwrap_or_default()
    }

    /// The state of one local package.
    pub fn local_state(&self, id: &str) -> Option<LocalState> {
        self.local_reports()
            .into_iter()
            .find(|r| r.id == id)
            .map(|r| r.state)
    }

    /// Notices the user should hear once (the trust file is unusable); drained.
    pub fn take_notices(&self) -> Vec<Notice> {
        self.local
            .as_ref()
            .map(|l| std::mem::take(&mut lock(&l.table).notices))
            .unwrap_or_default()
    }

    /// Stop every running third-party plugin with this id (a file of its package changed).
    fn stop_package(&self, id: &str) {
        for e in &self.registry().entries {
            if e.third_party() && e.manifest.id == id {
                e.stop.store(true, AtomicOrdering::Relaxed);
            }
        }
    }

    /// Watch the trust file and the packages (inotify) and keep the running set in line with
    /// them. A modified package is stopped as soon as the event is read; everything is
    /// re-evaluated 250 ms after the last event, a trust file change at once. The
    /// runtime keeps the watcher until it is dropped.
    pub fn start_watch(self: &Arc<Self>) -> bool {
        let Some(l) = self.local.as_ref() else {
            return false;
        };
        let spec = (|| {
            let trust = l.trust_path.clone()?;
            Some(WatchSpec {
                config_dir: trust.parent()?.to_path_buf(),
                trust_file: trust.file_name()?.to_str()?.to_owned(),
                user_dir: l.user_dir.clone(),
            })
        })();
        let Some(spec) = spec else {
            return false;
        };
        let a = Arc::downgrade(self);
        let b = Arc::downgrade(self);
        match Watcher::start(
            spec,
            move |c: &Change| {
                if let (Change::Package(id), Some(rt)) = (c, a.upgrade()) {
                    rt.stop_package(id);
                }
            },
            move || {
                if let Some(rt) = b.upgrade() {
                    rt.reload_now();
                }
            },
        ) {
            Ok(w) => {
                *lock(&self.watcher) = Some(w);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "plugin watcher did not start: changes apply at the next start");
                false
            }
        }
    }
}
