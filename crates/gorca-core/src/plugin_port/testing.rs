// SPDX-License-Identifier: GPL-3.0-or-later
//! Test doubles of the plugin port: a plugin that answers at once with the text of its
//! children (shared by the document stage and app writer tests).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use gorca_model::sem::Group;

use super::{
    FactEffect, FactValue, Governor, Handoff, HideEffect, InputDecl, Job, PluginMeta,
    PluginService, PluginTier, Reply, ReplyBody, Row, ScopeRunner, ScopeSpec,
};

/// A plugin that answers at once: the name of a watched row is "<text of its children>!".
pub(crate) struct Echo {
    metas: Vec<PluginMeta>,
    queue: Arc<Mutex<Vec<Reply>>>,
    jobs: Arc<Mutex<u32>>,
    probe: Arc<Probe>,
    inputs: Vec<InputDecl>,
    /// When set, the plugin watches rows whose `dom_id` equals this id (AP-8) instead of
    /// class `watch`.
    watch_dom_id: Option<Arc<str>>,
    /// When set, every answer hides (or explicitly unhides) its target row.
    hide: Option<Arc<Mutex<Option<bool>>>>,
}

/// What the scopes of a test service saw (ADR-0031 G-8, G-9).
#[derive(Debug, Default)]
pub(crate) struct Probe {
    /// Every scope the service was asked to open and agreed to.
    pub opened: Mutex<Vec<ScopeSpec>>,
    /// Per job: the scope generation of its snapshot and the node indices it carried.
    pub rows: Mutex<Vec<(u64, Vec<u32>)>>,
}

impl Echo {
    fn answer(&self, jobs: &[Job]) {
        for j in jobs {
            *self.jobs.lock().unwrap() += 1;
            let mut seen: Vec<u32> = j.rows.rows.keys().copied().collect();
            seen.sort_unstable();
            self.probe
                .rows
                .lock()
                .unwrap()
                .push((j.rows.scope.generation, seen));
            for d in &j.nodes {
                let Some(r) = j.rows.rows.get(&d.node) else {
                    continue;
                };
                let mut reads = vec![d.node];
                let mut text = String::new();
                for c in &r.children {
                    if let Some(cr) = j.rows.rows.get(c) {
                        reads.push(*c);
                        if let Some(n) = &cr.row.name {
                            text.push_str(n);
                        }
                    }
                }
                let hides = match &self.hide {
                    Some(state) => match *state.lock().unwrap() {
                        Some(hide) => vec![HideEffect { node: d.node, hide }],
                        None => Vec::new(),
                    },
                    None => Vec::new(),
                };
                self.queue.lock().unwrap().push(Reply {
                    plugin: j.plugin,
                    t: j.t,
                    targets: vec![d.node],
                    body: ReplyBody::Done {
                        effects: vec![FactEffect {
                            node: d.node,
                            group: Group::Name.group_code().0,
                            value: Some(FactValue::Text(Arc::from(format!("{text}!")))),
                            patch: true,
                        }],
                        hides,
                        hides_unsupported: 0,
                        extents: Vec::new(),
                        vacts: Vec::new(),
                        groups: Vec::new(),
                        reads,
                        overflow: false,
                        exec_us: 0,
                    },
                });
            }
        }
    }
}

impl ScopeRunner for Echo {
    fn plugins(&self) -> &[PluginMeta] {
        &self.metas
    }
    fn inputs(&self) -> Vec<Vec<InputDecl>> {
        vec![self.inputs.clone()]
    }
    fn watches(&self, row: &Row) -> Vec<(usize, u16)> {
        if let Some(id) = &self.watch_dom_id {
            if row.dom_id.as_deref() == Some(&**id) {
                vec![(0, 1)]
            } else {
                Vec::new()
            }
        } else if row.class.as_deref() == Some("watch") {
            vec![(0, 1)]
        } else {
            Vec::new()
        }
    }
    fn interactive(&mut self, _t0: u64, _wait: bool, jobs: Vec<Job>) -> Handoff {
        self.answer(&jobs);
        Handoff::default()
    }
    fn background(&mut self, jobs: Vec<Job>) {
        self.answer(&jobs);
    }
    fn poll(&mut self, out: &mut Vec<Reply>) {
        out.append(&mut self.queue.lock().unwrap());
    }
    fn outstanding(&self) -> bool {
        false
    }
}

#[derive(Debug)]
pub(crate) struct Svc {
    jobs: Arc<Mutex<u32>>,
    gov: Arc<Governor>,
    wants_url: bool,
    /// Refuse an unverified scope (what the daemon's service does for URL-scoped plugins).
    require_verified: bool,
    /// The tier of the plugin the service opens.
    tier: PluginTier,
    /// Open only for URLs that start with this (what a URL-scoped manifest does).
    url_prefix: Option<String>,
    probe: Arc<Probe>,
    /// The `[[input]]` rows of the plugin the service opens (ADR-0032).
    inputs: Vec<InputDecl>,
    watch_dom_id: Option<Arc<str>>,
    hide: Option<Arc<Mutex<Option<bool>>>>,
}

/// `scheme://authority` of a URL, the stand-in for an origin in these tests.
fn origin_of(url: &str) -> &str {
    let start = url.find("://").map_or(0, |i| i + 3);
    let end = url[start..].find('/').map_or(url.len(), |i| start + i);
    &url[..end]
}

impl PluginService for Svc {
    fn wants_url(&self) -> bool {
        self.wants_url
    }
    fn open(
        &self,
        scope: &ScopeSpec,
        _wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn ScopeRunner>> {
        if self.require_verified && !scope.verified {
            return None;
        }
        if let Some(prefix) = &self.url_prefix
            && !scope.url.as_deref().is_some_and(|u| u.starts_with(prefix))
        {
            return None;
        }
        self.probe.opened.lock().unwrap().push(scope.clone());
        Some(Box::new(Echo {
            metas: vec![PluginMeta {
                name: Arc::from("gorca.echo"),
                tier: self.tier,
            }],
            queue: Arc::new(Mutex::new(Vec::new())),
            jobs: Arc::clone(&self.jobs),
            probe: Arc::clone(&self.probe),
            inputs: self.inputs.clone(),
            watch_dom_id: self.watch_dom_id.clone(),
            hide: self.hide.clone(),
        }))
    }
    fn scope_holds(&self, open: &ScopeSpec, url: &str) -> bool {
        open.url.as_deref().map(origin_of) == Some(origin_of(url))
    }
    fn governor(&self) -> Arc<Governor> {
        Arc::clone(&self.gov)
    }
}

pub(crate) fn svc(wants_url: bool) -> (Arc<dyn PluginService>, Arc<Mutex<u32>>) {
    svc_with(wants_url, false)
}

pub(crate) fn svc_with(
    wants_url: bool,
    require_verified: bool,
) -> (Arc<dyn PluginService>, Arc<Mutex<u32>>) {
    let (s, jobs, _) = svc_full(wants_url, require_verified, PluginTier::FirstParty, None);
    (s, jobs)
}

/// A service with a chosen plugin tier and URL prefix, and a probe of what its scopes saw.
pub(crate) fn svc_full(
    wants_url: bool,
    require_verified: bool,
    tier: PluginTier,
    url_prefix: Option<&str>,
) -> (Arc<dyn PluginService>, Arc<Mutex<u32>>, Arc<Probe>) {
    let jobs = Arc::new(Mutex::new(0));
    let probe = Arc::new(Probe::default());
    (
        Arc::new(Svc {
            jobs: Arc::clone(&jobs),
            gov: Arc::new(Governor::default()),
            wants_url,
            require_verified,
            tier,
            url_prefix: url_prefix.map(str::to_owned),
            probe: Arc::clone(&probe),
            inputs: Vec::new(),
            watch_dom_id: None,
            hide: None,
        }),
        jobs,
        probe,
    )
}

/// A service whose plugin (class `watch` is selector 1) declares `inputs` (ADR-0032).
pub(crate) fn svc_inputs(tier: PluginTier, inputs: Vec<InputDecl>) -> Arc<dyn PluginService> {
    Arc::new(Svc {
        jobs: Arc::new(Mutex::new(0)),
        gov: Arc::new(Governor::default()),
        wants_url: false,
        require_verified: false,
        tier,
        url_prefix: None,
        probe: Arc::new(Probe::default()),
        inputs,
        watch_dom_id: None,
        hide: None,
    })
}

/// A service whose T3 plugin watches rows by `dom_id` (AP-8 `accessible-id` selector).
pub(crate) fn svc_accessible_id(
    id: &str,
    tier: PluginTier,
) -> (Arc<dyn PluginService>, Arc<Mutex<u32>>, Arc<Probe>) {
    let jobs = Arc::new(Mutex::new(0));
    let probe = Arc::new(Probe::default());
    (
        Arc::new(Svc {
            jobs: Arc::clone(&jobs),
            gov: Arc::new(Governor::default()),
            wants_url: false,
            require_verified: false,
            tier,
            url_prefix: None,
            probe: Arc::clone(&probe),
            inputs: Vec::new(),
            watch_dom_id: Some(Arc::from(id)),
            hide: None,
        }),
        jobs,
        probe,
    )
}

/// A service whose plugin hides (`Some(true)`) or explicitly unhides (`Some(false)`) every
/// watched target row; `None` leaves existence untouched (the ordinary echo).
pub(crate) fn svc_hide(
    tier: PluginTier,
    hide: Arc<Mutex<Option<bool>>>,
) -> (Arc<dyn PluginService>, Arc<Mutex<u32>>, Arc<Probe>) {
    let jobs = Arc::new(Mutex::new(0));
    let probe = Arc::new(Probe::default());
    (
        Arc::new(Svc {
            jobs: Arc::clone(&jobs),
            gov: Arc::new(Governor::default()),
            wants_url: false,
            require_verified: false,
            tier,
            url_prefix: None,
            probe: Arc::clone(&probe),
            inputs: Vec::new(),
            watch_dom_id: None,
            hide: Some(hide),
        }),
        jobs,
        probe,
    )
}
