// SPDX-License-Identifier: GPL-3.0-or-later
//! App announcement (`AppRegistrar`), the scope table that enforces C-5 and the cross-connector
//! arbitration of C-5b (ADR-0014 section 8).

use std::collections::HashMap;
use std::sync::Arc;

use bitflags::bitflags;
use gorca_ingress::{IngressConfig, SlotBudget};
use gorca_model::{AppId, AppInfo, ConnectorId, ConnectorKind, WebEngine};
use gorca_rt::{Deadline, DeadlineExceeded, mpsc, oneshot, with_deadline};

use crate::port::{AppChannel, AppPort, app_channel, app_channel_with_budget};

/// Connector-local scope identity (AT-SPI: the bus unique name, for example `:1.42`).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ScopeKey(pub Arc<str>);

/// A same-uid verified process identity (pid and `/proc/<pid>/stat` start time). Two
/// announcements with an equal identity are the same application (ADR-0014 N-4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start: u64,
}

bitflags! {
    /// Capabilities a connector declares for the apps it announces (ADR-0014 section 3.5).
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct ConnectorCaps: u8 {
        /// The owning connector (or a doc source attached to it) detects private/incognito
        /// windows (X-10) for apps with `web_engine != None`.
        const PRIVATE_WINDOW_DETECTION = 1 << 0;
    }
}

/// Identity and capabilities travelling beside [`AppInfo`] in an announcement.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct AppIdentity {
    /// Same-uid verified process identity; `None` when unverified (no dedupe possible).
    pub process: Option<ProcessIdentity>,
    pub caps: ConnectorCaps,
}

/// Which connector owns an identified application when both report it (ADR-0014 section 8.1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum SourcePreference {
    #[default]
    Atspi,
    AccessKit,
}

impl SourcePreference {
    pub const NAMES: &'static str = "\"atspi\" or \"accesskit\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "atspi" => Some(SourcePreference::Atspi),
            "accesskit" => Some(SourcePreference::AccessKit),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            SourcePreference::Atspi => "atspi",
            SourcePreference::AccessKit => "accesskit",
        }
    }

    pub const fn preferred_kind(self) -> ConnectorKind {
        match self {
            SourcePreference::Atspi => ConnectorKind::Atspi,
            SourcePreference::AccessKit => ConnectorKind::AccessKit,
        }
    }
}

/// Why a policy guard refused an announcement (fail closed).
#[derive(Copy, Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RefusalReason {
    /// An unidentified app may be owned only by the preferred source while both connectors are
    /// enabled (ADR-0014 section 8.1).
    #[error("unverified app is not from the preferred source")]
    UnverifiedNonPreferred,
    /// The app has a web engine and the connector does not declare private-window detection
    /// (X-10 fail closed, ADR-0014 section 9.5).
    #[error("web app refused: connector lacks private-window detection")]
    WebAppWithoutPrivateDetection,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // the Announce fields keep the public contract types unboxed
pub enum RegistrarRequest {
    Announce {
        scope: ScopeKey,
        info: AppInfo,
        identity: AppIdentity,
        reply: oneshot::Sender<Result<AppPort, RegistrarError>>,
    },
    Retire {
        app: AppId,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RegistrarError {
    /// C-5: the scope is already owned (by this or another connector); views are never merged.
    #[error("scope is already registered")]
    Duplicate,
    /// C-5b: another connector (the preferred one) owns the same verified process identity. The
    /// caller backs off and retries; this is never a permanent refusal.
    #[error("application is owned by the preferred connector {preferred:?}")]
    Deduplicated { preferred: ConnectorKind },
    /// A policy guard refused the announcement (fail closed).
    #[error("application refused: {reason}")]
    Refused { reason: RefusalReason },
    #[error("registrar is closed")]
    Closed,
    #[error("registrar did not answer in time")]
    Timeout,
    #[error("registrar queue is full")]
    Full,
}

impl From<DeadlineExceeded> for RegistrarError {
    fn from(_: DeadlineExceeded) -> Self {
        RegistrarError::Timeout
    }
}

#[derive(Clone, Debug)]
pub struct AppRegistrar {
    connector: ConnectorId,
    tx: mpsc::Sender<RegistrarRequest>,
}

pub fn registrar_channel(
    connector: ConnectorId,
    capacity: usize,
) -> (AppRegistrar, mpsc::Receiver<RegistrarRequest>) {
    let (tx, rx) = mpsc::channel(capacity);
    (AppRegistrar { connector, tx }, rx)
}

impl AppRegistrar {
    pub fn connector(&self) -> ConnectorId {
        self.connector
    }

    /// Announce an app and receive its port. Bounded by `deadline`. `identity` travels beside
    /// `info` for the C-5b arbitration and the privacy guards.
    pub async fn announce(
        &self,
        scope: ScopeKey,
        info: AppInfo,
        identity: AppIdentity,
        deadline: Deadline,
    ) -> Result<AppPort, RegistrarError> {
        let (reply, rx) = oneshot::channel();
        let send = self.tx.send(RegistrarRequest::Announce {
            scope,
            info,
            identity,
            reply,
        });
        with_deadline(deadline, send)
            .await?
            .map_err(|_| RegistrarError::Closed)?;
        with_deadline(deadline, rx)
            .await?
            .map_err(|_| RegistrarError::Closed)?
    }

    /// Retire an app. Never blocks.
    pub fn retire(&self, app: AppId) -> Result<(), RegistrarError> {
        self.tx
            .try_send(RegistrarRequest::Retire { app })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => RegistrarError::Full,
                mpsc::error::TrySendError::Closed(_) => RegistrarError::Closed,
            })
    }
}

/// A registered scope: its channel and any lower-preference owners it preempted.
#[derive(Debug)]
pub struct Registered {
    pub channel: AppChannel,
    pub preempted: Vec<AppId>,
}

/// Alias used in the ADR for the return of [`ScopeRegistry::register`].
pub type RegisterOutcome = Registered;

#[derive(Clone, Debug)]
struct OwnerMeta {
    scope: ScopeKey,
    kind: ConnectorKind,
    process: Option<ProcessIdentity>,
    /// Process evidence even when the identity is unverified (AppInfo.pid), so an unverified
    /// owner and a verified registration for the same process cannot both own an app (S-2).
    pid: Option<u32>,
}

/// Core-side table: assigns `AppId`s, enforces C-5 (one owner per scope, never reused serials)
/// and arbitrates C-5b across connectors on the verified `ProcessIdentity`.
#[derive(Debug)]
pub struct ScopeRegistry {
    next_serial: u32,
    by_scope: HashMap<ScopeKey, AppId>,
    owners: HashMap<ProcessIdentity, AppId>,
    apps: HashMap<AppId, OwnerMeta>,
    preference: SourcePreference,
    budget: Option<Arc<SlotBudget>>,
}

impl ScopeRegistry {
    /// A registry whose apps all charge their ingress to `budget`, with the process-wide
    /// source preference.
    pub fn new(budget: Arc<SlotBudget>, preference: SourcePreference) -> Self {
        Self {
            next_serial: 0,
            by_scope: HashMap::new(),
            owners: HashMap::new(),
            apps: HashMap::new(),
            preference,
            budget: Some(budget),
        }
    }

    /// A registry without a budget, for tests and tools. Never use it for a real desktop.
    pub fn unbounded() -> Self {
        Self {
            next_serial: 0,
            by_scope: HashMap::new(),
            owners: HashMap::new(),
            apps: HashMap::new(),
            preference: SourcePreference::default(),
            budget: None,
        }
    }

    /// A budgetless registry with an explicit preference (tests).
    pub fn unbounded_with(preference: SourcePreference) -> Self {
        Self {
            next_serial: 0,
            by_scope: HashMap::new(),
            owners: HashMap::new(),
            apps: HashMap::new(),
            preference,
            budget: None,
        }
    }

    /// The process-wide preference this table arbitrates with.
    pub fn preference(&self) -> SourcePreference {
        self.preference
    }

    /// Register a scope and create its channel. `info.connector_kind` names the source and
    /// `identity` carries the verified process identity and declared capabilities.
    pub fn register(
        &mut self,
        connector: ConnectorId,
        scope: ScopeKey,
        info: &AppInfo,
        identity: &AppIdentity,
        cfg: IngressConfig,
    ) -> Result<RegisterOutcome, RegistrarError> {
        let kind = info.connector_kind;
        // X-10 fail closed: a web app may be owned only by a connector that declares private
        // window detection. Checked before any ownership decision.
        if info.web_engine != WebEngine::None
            && !identity
                .caps
                .contains(ConnectorCaps::PRIVATE_WINDOW_DETECTION)
        {
            return Err(RegistrarError::Refused {
                reason: RefusalReason::WebAppWithoutPrivateDetection,
            });
        }
        let preferred_kind = self.preference.preferred_kind();
        // S-2: the preference policy is restricted to the two policy source kinds by explicit
        // matching. A future/test connector kind (Fake, Newton) is never preferred over a policy
        // owner; it only obeys single ownership, C-5 and web fail-closed.
        let policy_kind = matches!(kind, ConnectorKind::Atspi | ConnectorKind::AccessKit);
        let is_preferred = policy_kind && kind == preferred_kind;
        let process = identity.process;
        // Unverified apps of a non-preferred policy source are refused before ownership.
        if process.is_none() && policy_kind && !is_preferred {
            return Err(RegistrarError::Refused {
                reason: RefusalReason::UnverifiedNonPreferred,
            });
        }
        // Process evidence: a verified identity contributes its pid+start key; an unverified one
        // contributes the connector-reported pid when present. A verified registration may claim
        // an unverified owner with the same pid, and an unverified preferred source may claim an
        // owner with the same pid (single ownership, order independent).
        let pid_evidence = process.map_or(info.pid, |p| Some(p.pid));
        let existing: Vec<AppId> = if let Some(p) = process {
            if let Some(&owner) = self.owners.get(&p) {
                vec![owner]
            } else {
                // A verified identity matches unverified owners of the same process only across
                // connectors: one connector may own several scopes of one process (for example
                // several AT-SPI bus names), while two connectors must not both own it.
                self.apps
                    .iter()
                    .filter_map(|(&app, meta)| {
                        (app.connector != connector
                            && meta.process.is_none()
                            && meta.pid == Some(p.pid))
                        .then_some(app)
                    })
                    .collect()
            }
        } else {
            pid_evidence.map_or_else(Vec::new, |pid| {
                self.apps
                    .iter()
                    .filter_map(|(&app, meta)| {
                        let hit =
                            meta.pid == Some(pid) || meta.process.is_some_and(|p| p.pid == pid);
                        (app.connector != connector && hit).then_some(app)
                    })
                    .collect()
            })
        };

        let mut preempted = Vec::new();
        if let Some(&owner) = existing.first() {
            let meta = self
                .apps
                .get(&owner)
                .cloned()
                .ok_or(RegistrarError::Duplicate)?;
            if meta.kind == kind {
                if meta.scope == scope {
                    return Err(RegistrarError::Duplicate);
                }
                return Err(RegistrarError::Deduplicated {
                    preferred: meta.kind,
                });
            }
            if is_preferred {
                // Deterministic preemption: the preferred policy source always wins, regardless
                // of arrival order and verified/unverified mix. The same scope is reused after
                // retiring every old owner of the process.
                if existing
                    .iter()
                    .any(|&o| self.by_scope.get(&scope).is_some_and(|&a| a != o))
                {
                    return Err(RegistrarError::Duplicate);
                }
                let next_serial = self
                    .next_serial
                    .checked_add(1)
                    .ok_or(RegistrarError::Full)?;
                for &old in &existing {
                    self.remove_owner(old);
                    preempted.push(old);
                }
                let channel = self.insert_with_serial(
                    next_serial,
                    connector,
                    scope,
                    kind,
                    process,
                    pid_evidence,
                    cfg,
                );
                return Ok(Registered { channel, preempted });
            }
            if meta.scope == scope {
                return Err(RegistrarError::Duplicate);
            }
            return Err(RegistrarError::Deduplicated {
                preferred: if matches!(meta.kind, ConnectorKind::Atspi | ConnectorKind::AccessKit) {
                    meta.kind
                } else {
                    kind
                },
            });
        } else if self.by_scope.contains_key(&scope) {
            // Scope owned by a different identity (or unverified app): C-5.
            return Err(RegistrarError::Duplicate);
        }

        let channel = self.insert(connector, scope, kind, process, pid_evidence, cfg)?;
        Ok(Registered { channel, preempted })
    }

    fn insert(
        &mut self,
        connector: ConnectorId,
        scope: ScopeKey,
        kind: ConnectorKind,
        process: Option<ProcessIdentity>,
        pid: Option<u32>,
        cfg: IngressConfig,
    ) -> Result<AppChannel, RegistrarError> {
        let next_serial = self
            .next_serial
            .checked_add(1)
            .ok_or(RegistrarError::Full)?;
        Ok(self.insert_with_serial(next_serial, connector, scope, kind, process, pid, cfg))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_with_serial(
        &mut self,
        serial: u32,
        connector: ConnectorId,
        scope: ScopeKey,
        kind: ConnectorKind,
        process: Option<ProcessIdentity>,
        pid: Option<u32>,
        cfg: IngressConfig,
    ) -> AppChannel {
        self.next_serial = serial;
        let app = AppId { connector, serial };
        self.by_scope.insert(scope.clone(), app);
        if let Some(p) = process {
            self.owners.insert(p, app);
        }
        self.apps.insert(
            app,
            OwnerMeta {
                scope,
                kind,
                process,
                pid,
            },
        );
        match &self.budget {
            Some(b) => app_channel_with_budget(app, cfg, b),
            None => app_channel(app, cfg),
        }
    }

    fn remove_owner(&mut self, app: AppId) -> Option<OwnerMeta> {
        let meta = self.apps.remove(&app)?;
        self.by_scope.retain(|_, a| *a != app);
        if let Some(p) = meta.process
            && self.owners.get(&p) == Some(&app)
        {
            self.owners.remove(&p);
        }
        Some(meta)
    }

    /// Forget an app. The serial is not reused; its scope and identity key are released.
    pub fn retire(&mut self, app: AppId) {
        let _ = self.remove_owner(app);
    }

    pub fn len(&self) -> usize {
        self.apps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{ConnectorKind, TextUnit};
    use gorca_rt::Clock;
    use std::time::Duration;

    fn scope(s: &str) -> ScopeKey {
        ScopeKey(Arc::from(s))
    }

    fn info_kind(kind: ConnectorKind, web: WebEngine) -> AppInfo {
        AppInfo {
            toolkit: Arc::from("gtk4"),
            app_name: Arc::from("test"),
            pid: None,
            connector_kind: kind,
            verified_shell: false,
            dump_complete: false,
            exe: None,
            evidence: Box::default(),
            same_uid: true,
            text_unit: TextUnit::Scalar,
            text_insert_slack: 0,
            edit_quirks: gorca_model::EditQuirks::default(),
            page_events_settle_ms: 0,
            web_engine: web,
            root: None,
            sem_tables: None,
        }
    }

    fn info() -> AppInfo {
        info_kind(ConnectorKind::Fake, WebEngine::None)
    }

    fn ident(pid: u32, start: u64) -> AppIdentity {
        AppIdentity {
            process: Some(ProcessIdentity { pid, start }),
            caps: ConnectorCaps::empty(),
        }
    }

    #[test]
    fn scope_registry_never_merges_or_reuses() {
        let mut r = ScopeRegistry::unbounded();
        let a = r
            .register(
                ConnectorId(1),
                scope(":1.1"),
                &info(),
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap();
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope(":1.1"),
                &info(),
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Duplicate
        );
        let first = a.channel.port.app;
        r.retire(first);
        assert!(r.is_empty());
        let b = r
            .register(
                ConnectorId(1),
                scope(":1.1"),
                &info(),
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap();
        assert_ne!(b.channel.port.app, first, "serials are never reused");
    }

    #[test]
    fn registered_apps_charge_the_explicit_budget() {
        let budget = SlotBudget::new(1_000);
        let mut r = ScopeRegistry::new(Arc::clone(&budget), SourcePreference::Atspi);
        let ch = r
            .register(
                ConnectorId(1),
                scope(":1.7"),
                &info(),
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap()
            .channel;
        ch.port.push(gorca_model::NodeEvent::NodeRemoved {
            node: gorca_model::NodeKey {
                app: ch.port.app,
                local: gorca_model::LocalId(1),
            },
        });
        assert!(
            (1..=16).contains(&budget.used()),
            "ring credit: {}",
            budget.used()
        );
        drop(ch);
        assert_eq!(budget.used(), 0);
    }

    #[tokio::test]
    async fn announce_round_trip() {
        let (reg, mut rx) = registrar_channel(ConnectorId(1), 4);
        let core = tokio::spawn(async move {
            let mut table = ScopeRegistry::unbounded();
            while let Some(req) = rx.recv().await {
                match req {
                    RegistrarRequest::Announce {
                        scope,
                        info,
                        identity,
                        reply,
                    } => {
                        let r = table
                            .register(
                                ConnectorId(1),
                                scope,
                                &info,
                                &identity,
                                IngressConfig::default(),
                            )
                            .map(|r| r.channel.port);
                        let _ = reply.send(r);
                    }
                    RegistrarRequest::Retire { app } => table.retire(app),
                }
            }
        });
        let d = Deadline::after(&Clock::System, Duration::from_secs(1));
        let port = reg
            .announce(scope(":1.9"), info(), AppIdentity::default(), d)
            .await
            .unwrap();
        assert_eq!(port.app.connector, ConnectorId(1));
        assert_eq!(
            reg.announce(scope(":1.9"), info(), AppIdentity::default(), d)
                .await
                .unwrap_err(),
            RegistrarError::Duplicate
        );
        drop(reg);
        core.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn announce_to_a_silent_core_times_out() {
        let (reg, _rx) = registrar_channel(ConnectorId(1), 4);
        let d = Deadline(std::time::Instant::now() + Duration::from_millis(100));
        let r = reg
            .announce(scope(":1.1"), info(), AppIdentity::default(), d)
            .await;
        assert_eq!(r.unwrap_err(), RegistrarError::Timeout);
    }

    #[test]
    fn verified_identity_side_by_side_is_deduplicated() {
        let mut r = ScopeRegistry::unbounded();
        let atspi = info_kind(ConnectorKind::Atspi, WebEngine::None);
        let a = r
            .register(
                ConnectorId(1),
                scope(":1.5"),
                &atspi,
                &ident(4242, 99),
                IngressConfig::default(),
            )
            .unwrap();
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:1"),
                &info_kind(ConnectorKind::AccessKit, WebEngine::None),
                &ident(4242, 99),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::Atspi
            }
        );
        assert_eq!(r.len(), 1);
        assert_eq!(a.channel.port.app.connector, ConnectorId(1));
    }

    #[test]
    fn preferring_accesskit_preempts_atspi_in_either_order() {
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::AccessKit);
        let atspi = info_kind(ConnectorKind::Atspi, WebEngine::None);
        let ak = info_kind(ConnectorKind::AccessKit, WebEngine::None);
        let old = r
            .register(
                ConnectorId(1),
                scope(":1.5"),
                &atspi,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap();
        let old_app = old.channel.port.app;
        let new = r
            .register(
                ConnectorId(2),
                scope("ak:1"),
                &ak,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap();
        assert_eq!(new.preempted, vec![old_app]);
        assert_eq!(new.channel.port.app.connector, ConnectorId(2));
        assert_eq!(r.len(), 1);
        // The old owner's key was released; the new owner wins on both scopes.
        assert_eq!(
            r.register(
                ConnectorId(1),
                scope(":1.5"),
                &atspi,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::AccessKit
            }
        );
    }

    #[test]
    fn preferred_source_announcing_first_stays_owner() {
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::AccessKit);
        let atspi = info_kind(ConnectorKind::Atspi, WebEngine::None);
        let ak = info_kind(ConnectorKind::AccessKit, WebEngine::None);
        let owner = r
            .register(
                ConnectorId(2),
                scope("ak:1"),
                &ak,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap();
        assert!(owner.preempted.is_empty());
        assert_eq!(
            r.register(
                ConnectorId(1),
                scope(":1.5"),
                &atspi,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::AccessKit
            }
        );
        // Same connector, another scope for the same identity is deduplicated, not duplicated.
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:2"),
                &ak,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::AccessKit
            }
        );
    }

    #[test]
    fn same_preferred_source_same_scope_is_duplicate() {
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::Atspi);
        let atspi = info_kind(ConnectorKind::Atspi, WebEngine::None);
        r.register(
            ConnectorId(1),
            scope(":1.5"),
            &atspi,
            &ident(77, 5),
            IngressConfig::default(),
        )
        .unwrap();
        assert_eq!(
            r.register(
                ConnectorId(1),
                scope(":1.5"),
                &atspi,
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Duplicate
        );
    }

    #[test]
    fn unverified_apps_only_from_the_preferred_source() {
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::Atspi);
        let unverified = AppIdentity::default();
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:1"),
                &info_kind(ConnectorKind::AccessKit, WebEngine::None),
                &unverified,
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Refused {
                reason: RefusalReason::UnverifiedNonPreferred
            }
        );
        // The preferred source may announce an unverified app.
        r.register(
            ConnectorId(1),
            scope(":1.1"),
            &info_kind(ConnectorKind::Atspi, WebEngine::None),
            &unverified,
            IngressConfig::default(),
        )
        .unwrap();
        // Unverified apps have no identity key: different scopes stay separate.
        r.register(
            ConnectorId(1),
            scope(":1.2"),
            &info_kind(ConnectorKind::Atspi, WebEngine::None),
            &unverified,
            IngressConfig::default(),
        )
        .unwrap();
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn unverified_and_verified_owners_of_one_process_never_double_own() {
        // Default preference: AT-SPI unverified first, AccessKit verified second.
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::Atspi);
        let mut unverified_info = info_kind(ConnectorKind::Atspi, WebEngine::None);
        unverified_info.pid = Some(4242);
        let first = r
            .register(
                ConnectorId(1),
                scope(":1.7"),
                &unverified_info,
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .expect("preferred source may be unverified");
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:1"),
                &info_kind(ConnectorKind::AccessKit, WebEngine::None),
                &ident(4242, 99),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::Atspi
            },
            "verified AccessKit must not double-own the unverified AT-SPI process"
        );
        assert_eq!(r.len(), 1);
        assert!(r.owners.is_empty());
        assert_eq!(first.channel.port.app.connector, ConnectorId(1));

        // Several unverified scopes of one process stay with the preferred AT-SPI source; a
        // verified AccessKit announcement for that process does not double-own it.
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::Atspi);
        let mut atspi_info = info_kind(ConnectorKind::Atspi, WebEngine::None);
        atspi_info.pid = Some(88);
        for s in [":1.1", ":1.2"] {
            r.register(
                ConnectorId(1),
                scope(s),
                &atspi_info,
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap();
        }
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:1"),
                &info_kind(ConnectorKind::AccessKit, WebEngine::None),
                &ident(88, 3),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::Atspi
            }
        );
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn preferred_unverified_accesskit_dedupes_verified_atspi_in_either_order() {
        // Preferred AccessKit unverified first, AT-SPI verified second: deduplicated.
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::AccessKit);
        let mut ak_info = info_kind(ConnectorKind::AccessKit, WebEngine::None);
        ak_info.pid = Some(77);
        r.register(
            ConnectorId(2),
            scope("ak:1"),
            &ak_info,
            &AppIdentity::default(),
            IngressConfig::default(),
        )
        .unwrap();
        assert_eq!(
            r.register(
                ConnectorId(1),
                scope(":1.5"),
                &info_kind(ConnectorKind::Atspi, WebEngine::None),
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Deduplicated {
                preferred: ConnectorKind::AccessKit
            }
        );
        assert_eq!(r.len(), 1);

        // The reverse order: AT-SPI verified first, preferred AccessKit unverified later
        // preempts it, leaving one owner as well.
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::AccessKit);
        let atspi = r
            .register(
                ConnectorId(1),
                scope(":1.5"),
                &info_kind(ConnectorKind::Atspi, WebEngine::None),
                &ident(77, 5),
                IngressConfig::default(),
            )
            .unwrap();
        let old = atspi.channel.port.app;
        let mut ak_info = info_kind(ConnectorKind::AccessKit, WebEngine::None);
        ak_info.pid = Some(77);
        let ak = r
            .register(
                ConnectorId(2),
                scope("ak:1"),
                &ak_info,
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .unwrap();
        assert_eq!(ak.preempted, vec![old]);
        assert_eq!(r.len(), 1);
        assert_eq!(ak.channel.port.app.connector, ConnectorId(2));
        assert!(r.owners.is_empty(), "the old verified key was released");
    }

    #[test]
    fn one_connector_may_own_several_scopes_of_one_process() {
        let mut r = ScopeRegistry::unbounded_with(SourcePreference::Atspi);
        let mut first = info_kind(ConnectorKind::Atspi, WebEngine::None);
        first.pid = Some(31337);
        for i in 0..4u32 {
            let mut info = first.clone();
            info.pid = Some(31337);
            r.register(
                ConnectorId(1),
                scope(&format!(":1.{i}")),
                &info,
                &AppIdentity::default(),
                IngressConfig::default(),
            )
            .expect("same connector, one process, several bus names");
        }
        assert_eq!(r.len(), 4);
    }

    #[test]
    fn non_policy_connectors_never_preempt_a_policy_owner() {
        for preference in [SourcePreference::Atspi, SourcePreference::AccessKit] {
            let mut r = ScopeRegistry::unbounded_with(preference);
            let owner_kind = match preference {
                SourcePreference::Atspi => ConnectorKind::Atspi,
                SourcePreference::AccessKit => ConnectorKind::AccessKit,
            };
            let owner = r
                .register(
                    ConnectorId(1),
                    scope("policy:1"),
                    &info_kind(owner_kind, WebEngine::None),
                    &ident(500, 1),
                    IngressConfig::default(),
                )
                .unwrap();
            let owner_app = owner.channel.port.app;
            for kind in [ConnectorKind::Fake, ConnectorKind::Newton] {
                let before = r.len();
                let err = r
                    .register(
                        ConnectorId(9),
                        scope("other:1"),
                        &info_kind(kind, WebEngine::None),
                        &ident(500, 1),
                        IngressConfig::default(),
                    )
                    .unwrap_err();
                assert!(
                    matches!(err, RegistrarError::Deduplicated { .. }),
                    "{kind:?} must not preempt {owner_kind:?}: {err:?}"
                );
                assert_eq!(r.len(), before, "no second owner for {kind:?}");
            }
            assert_eq!(r.len(), 1);
            assert_eq!(r.apps.get(&owner_app).map(|m| m.kind), Some(owner_kind));
        }
    }

    #[test]
    fn web_apps_require_private_window_detection() {
        let mut r = ScopeRegistry::unbounded();
        let web = info_kind(ConnectorKind::AccessKit, WebEngine::Gecko);
        assert_eq!(
            r.register(
                ConnectorId(2),
                scope("ak:web"),
                &web,
                &ident(9, 1),
                IngressConfig::default(),
            )
            .unwrap_err(),
            RegistrarError::Refused {
                reason: RefusalReason::WebAppWithoutPrivateDetection
            }
        );
        let mut caps = ident(9, 1);
        caps.caps = ConnectorCaps::PRIVATE_WINDOW_DETECTION;
        r.register(
            ConnectorId(1),
            scope(":1.web"),
            &info_kind(ConnectorKind::Atspi, WebEngine::Gecko),
            &caps,
            IngressConfig::default(),
        )
        .unwrap();
    }
}
