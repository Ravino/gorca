// SPDX-License-Identifier: GPL-3.0-or-later
//! Runtime tests against a real component built from `tests/guest` (behaviour by `cause` code).
//! See the guest source for the cause table.
#![allow(
    clippy::pedantic,
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gorca_plugin_host::actor::{ActorRunner, Config};
use gorca_plugin_host::cache::{CacheError, CwasmCache};
use gorca_plugin_host::call::{
    DeriveJob, Exec, PluginExec, PluginReply, ReplySink, Turn, WLaneRunner,
};
use gorca_plugin_host::host::{Effect, Value};
use gorca_plugin_host::instance::{DirtyNode, EngineOptions, Loaded, build_engine};
use gorca_plugin_host::limits::{B1_BACKGROUND, FuelGrant, KAPPA_PROVISIONAL};
use gorca_plugin_host::slot::{Action, Event, FaultKind, Slot, SlotState};
use gorca_plugin_host::trust::{Perms, SystemScope, TrustTier};
use gorca_plugin_host::view::ModelView;
use sha2::{Digest, Sha256};

// ---- fixtures ------------------------------------------------------------------------------

fn guest() -> &'static [u8] {
    static G: OnceLock<Vec<u8>> = OnceLock::new();
    G.get_or_init(|| {
        let tgt = std::env::var("CARGO_TARGET_DIR")
            .unwrap_or_else(|_| "/var/tmp/gorca-shared-target".into());
        let out = PathBuf::from(&tgt).join("plugin-test-guest-out");
        std::fs::create_dir_all(&out).unwrap();
        let out = out.join(format!("guest-{}.wasm", std::process::id()));
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/build-guest.sh");
        let st = Command::new(&script)
            .arg(&out)
            .status()
            .expect("run build-guest.sh");
        assert!(st.success(), "guest build failed");
        std::fs::read(&out).unwrap()
    })
}

fn sha(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

#[derive(Debug)]
struct TestView;

impl ModelView for TestView {
    fn generation(&self, i: u32) -> Option<u16> {
        (i < 10 || i == (1 << 24)).then_some(1)
    }
    fn role(&self, i: u32) -> Option<u16> {
        (i < 10).then_some(7)
    }
    fn states(&self, _i: u32) -> u64 {
        0
    }
    fn name(&self, i: u32) -> Option<String> {
        (i < 10).then(|| "name".to_string())
    }
    fn text(&self, _i: u32, _s: u32, _l: u32) -> Option<String> {
        None
    }
    fn attr(&self, _i: u32, _k: &str) -> Option<String> {
        None
    }
    fn parent(&self, _i: u32) -> Option<u32> {
        None
    }
    fn children(&self, _i: u32, m: u16) -> Vec<u32> {
        // 5 is a real node, 1<<24 would wrap to node 0 in a 24-bit handle.
        let mut v = vec![5, 1 << 24, 6];
        v.truncate(usize::from(m));
        v
    }
    fn system_scope(&self, i: u32) -> Option<SystemScope> {
        (i == 4).then_some(SystemScope::SecretNode)
    }
}

/// A view that really returns data, so host calls do real work (the review probe's view).
#[derive(Debug)]
struct Heavy;

impl ModelView for Heavy {
    fn generation(&self, i: u32) -> Option<u16> {
        (i < 1000).then_some(1)
    }
    fn role(&self, _i: u32) -> Option<u16> {
        Some(7)
    }
    fn states(&self, _i: u32) -> u64 {
        0
    }
    fn name(&self, _i: u32) -> Option<String> {
        None
    }
    fn text(&self, _i: u32, _s: u32, l: u32) -> Option<String> {
        Some("x".repeat(l as usize))
    }
    fn attr(&self, _i: u32, _k: &str) -> Option<String> {
        None
    }
    fn parent(&self, _i: u32) -> Option<u32> {
        None
    }
    fn children(&self, _i: u32, m: u16) -> Vec<u32> {
        (0..u32::from(m)).collect()
    }
}

struct Env {
    engine: wasmtime::Engine,
    loaded: Loaded,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let engine = build_engine(EngineOptions::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = CwasmCache::open(&dir.path().join("cwasm")).unwrap();
    let wasm = guest();
    let comp = cache.load(&engine, wasm, &sha(wasm)).unwrap();
    let loaded = Loaded::new(&engine, &comp).unwrap();
    Env {
        engine,
        loaded,
        _dir: dir,
    }
}

fn job(
    plugin: u32,
    jobid: u64,
    slot_epoch: u64,
    cause: u8,
    interactive: bool,
    t: Duration,
) -> DeriveJob {
    DeriveJob {
        plugin,
        job: jobid,
        slot_epoch,
        interactive,
        epoch: 1,
        nodes: vec![DirtyNode {
            index: 3,
            watch: 1,
            cause,
        }],
        view: Arc::new(TestView),
        grant: FuelGrant::for_time(t, KAPPA_PROVISIONAL),
        queued_at: Instant::now(),
    }
}

fn run(exec: &mut PluginExec, cause: u8) -> PluginReply {
    exec.run(&job(1, 1, 0, cause, false, B1_BACKGROUND))
}

fn fault_kind(r: &PluginReply) -> Option<FaultKind> {
    match r {
        PluginReply::Fault { kind, .. } => Some(*kind),
        PluginReply::Done { .. } | PluginReply::Cancelled { .. } => None,
    }
}

fn number_fact(r: &PluginReply) -> Option<u32> {
    match r {
        PluginReply::Done { effects, .. } => effects.iter().find_map(|e| match e {
            Effect::Assert {
                value: Value::Number(n),
                ..
            } => Some(*n),
            _ => None,
        }),
        PluginReply::Fault { .. } | PluginReply::Cancelled { .. } => None,
    }
}

#[derive(Default)]
struct Mailbox {
    q: Mutex<Vec<PluginReply>>,
    cv: Condvar,
}

impl ReplySink for Mailbox {
    fn send(&self, r: PluginReply) {
        self.q.lock().unwrap().push(r);
        self.cv.notify_all();
    }
}

impl Mailbox {
    fn wait_n(&self, n: usize, t: Duration) -> Vec<PluginReply> {
        let mut g = self.q.lock().unwrap();
        let end = Instant::now() + t;
        while g.len() < n {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self.cv.wait_timeout(g, left).unwrap().0;
        }
        std::mem::take(&mut *g)
    }
}

// ---- cache ---------------------------------------------------------------------------------

#[test]
fn cache_tamper_is_refused_and_never_deserialized() {
    let e = build_engine(EngineOptions::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cwasm");
    let cache = CwasmCache::open(&path).unwrap();
    let wasm = guest();
    let h = sha(wasm);
    cache.load(&e, wasm, &h).unwrap();
    assert_eq!(cache.stats.misses.load(Relaxed), 1);
    // Clean hit.
    cache.load(&e, wasm, &h).unwrap();
    assert_eq!(cache.stats.hits.load(Relaxed), 1);
    assert_eq!(cache.stats.deserializes.load(Relaxed), 1);

    let key = CwasmCache::key(&e, &h);
    let file = path.join(format!("{key}.cwasm"));
    for offset in [10usize, 4 + 32 + 100] {
        let mut b = std::fs::read(&file).unwrap();
        b[offset] ^= 0x40;
        std::fs::write(&file, &b).unwrap();
        assert!(matches!(
            cache.read_verified(&key),
            Err(CacheError::MacMismatch(_))
        ));
    }
    let before = cache.stats.deserializes.load(Relaxed);
    let t0 = cache.stats.tampered.load(Relaxed);
    // `load` recovers by recompiling; the tampered bytes are never handed to wasmtime.
    cache.load(&e, wasm, &h).unwrap();
    assert_eq!(cache.stats.deserializes.load(Relaxed), before);
    assert_eq!(cache.stats.tampered.load(Relaxed), t0 + 1);
    // And the recompiled entry is good again.
    assert!(cache.read_verified(&key).unwrap().is_some());
}

#[test]
fn artifact_swapped_between_installs_fails_the_mac() {
    // A valid artifact of another package copied under this key must not verify.
    let e = build_engine(EngineOptions::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cwasm");
    let cache = CwasmCache::open(&path).unwrap();
    let wasm = guest();
    let h = sha(wasm);
    cache.load(&e, wasm, &h).unwrap();
    let key = CwasmCache::key(&e, &h);
    let other = CwasmCache::key(&e, &[9u8; 32]);
    std::fs::copy(
        path.join(format!("{key}.cwasm")),
        path.join(format!("{other}.cwasm")),
    )
    .unwrap();
    assert!(matches!(
        cache.read_verified(&other),
        Err(CacheError::MacMismatch(_))
    ));
}

#[test]
fn cache_directory_with_wrong_permissions_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cwasm");
    let cache = CwasmCache::open(&path).unwrap();
    drop(cache);
    for mode in [0o755, 0o770, 0o750, 0o701, 0o1700] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(
            matches!(CwasmCache::open(&path), Err(CacheError::BadDirectory(_))),
            "mode {mode:o}"
        );
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(CwasmCache::open(&path).is_ok());

    // A symlink to a good directory is refused too.
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(matches!(
        CwasmCache::open(&link),
        Err(CacheError::BadDirectory(_))
    ));

    // A secret with loose permissions is refused.
    std::fs::set_permissions(path.join(".secret"), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        CwasmCache::open(&path),
        Err(CacheError::BadSecret(_))
    ));
}

#[test]
fn directory_loosened_after_open_is_refused_on_use() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cwasm");
    let cache = CwasmCache::open(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        cache.read_verified("00"),
        Err(CacheError::BadDirectory(_))
    ));
    assert!(matches!(
        cache.write("00", b"x"),
        Err(CacheError::BadDirectory(_))
    ));
}

// ---- capabilities, handles, faults ---------------------------------------------------------

#[test]
fn capability_is_denied_by_default() {
    let env = env();
    // Only fact contribution granted: `name` (needs read-names) reads none and is counted.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 4);
    assert_eq!(number_fact(&r), Some(0), "name() must read none: {r:?}");
    assert_eq!(x.counters().unwrap().denied, 1);

    // With the permission the same call reads the name.
    let mut y = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS | Perms::READ_NAMES,
        TrustTier::FirstParty,
        16,
    );
    assert_eq!(number_fact(&run(&mut y, 4)), Some(1));
    assert_eq!(y.counters().unwrap().denied, 0);

    // No grants at all: even the fact is dropped (and counted), the call is not a fault.
    let mut z = PluginExec::new(
        env.loaded.clone(),
        Perms::empty(),
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut z, 0);
    assert!(matches!(r, PluginReply::Done { .. }));
    assert_eq!(number_fact(&r), None);
    assert_eq!(z.counters().unwrap().denied, 1);

    // `speak` is gated the same way.
    let mut s = PluginExec::new(
        env.loaded.clone(),
        Perms::empty(),
        TrustTier::FirstParty,
        16,
    );
    assert!(matches!(run(&mut s, 11), PluginReply::Done { effects, .. } if effects.is_empty()));
    let mut s2 = PluginExec::new(env.loaded.clone(), Perms::SPEAK, TrustTier::FirstParty, 16);
    assert!(matches!(run(&mut s2, 11), PluginReply::Done { effects, .. } if effects.len() == 1));
}

#[test]
fn lp_c_position_is_kept_and_extent_is_built_only_with_the_grant() {
    let env = env();

    // A plugin's `setpos` value survives the host so the core can refuse it visibly.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 30);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::Assert {
                        value: Value::Position { index: 2, count: 5 },
                        ..
                    }
                ))
        ),
        "{r:?}"
    );

    // `structure.set-extent` without the grant is dropped and counted.
    let mut y = PluginExec::new(
        env.loaded.clone(),
        Perms::empty(),
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut y, 31);
    assert!(
        matches!(&r, PluginReply::Done { effects, .. } if effects.is_empty()),
        "{r:?}"
    );
    assert_eq!(y.counters().unwrap().denied, 1);

    // With the grant it is built as an `open-ended` extent effect on the target node.
    let mut z = PluginExec::new(
        env.loaded.clone(),
        Perms::STRUCTURE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut z, 31);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::Extent {
                        node: 3,
                        open_ended: true
                    }
                ))
        ),
        "{r:?}"
    );
}

#[test]
fn vaction_offer_is_decoded_and_needs_the_grant() {
    let env = env();
    // Without `offer-actions` the call is dropped and counted.
    let mut denied = PluginExec::new(
        env.loaded.clone(),
        Perms::NAVIGATE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut denied, 35);
    assert!(
        matches!(&r, PluginReply::Done { effects, .. } if effects.is_empty()),
        "{r:?}"
    );
    assert_eq!(denied.counters().unwrap().denied, 1);

    // With `offer-actions` and the cursor step's `navigate` grant it becomes an offer effect.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 35);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::VActionOffer {
                        node: 3,
                        action,
                    } if action.id == 7
                        && action.label_id == "act"
                        && action.kind == 2
                        && action.primary
                        && action.show_button
                        && action.steps == vec![gorca_plugin_host::host::VStep::Cursor(
                            gorca_plugin_host::host::VTarget::Host
                        )]
                ))
        ),
        "{r:?}"
    );

    // A third-party offer degrades primary and the virtual button to attached-only; pointer
    // steps stay refused for third parties.
    let mut t = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE | Perms::POINTER,
        TrustTier::TrustedThirdParty,
        16,
    );
    let r = run(&mut t, 35);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::VActionOffer { action, .. }
                        if !action.primary && !action.show_button
                ))
        ),
        "{r:?}"
    );
}

#[test]
fn vaction_offer_decodes_checkbox_and_activate_wit_0_12() {
    let env = env();
    // First-party: show = checkbox + activate step decoded with verify spec.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::ACT | Perms::WEB_EVENTS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 41);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::VActionOffer { node: 3, action }
                        if action.id == 13
                            && action.kind == 6
                            && action.primary
                            && action.show_checkbox
                            && !action.show_button
                            && matches!(
                                &action.steps[..],
                                [gorca_plugin_host::host::VStep::Activate(a)]
                                    if a.target == gorca_plugin_host::host::VTarget::Host
                                        && a.intent
                                            == gorca_plugin_host::host::ActivateIntent::Toggle
                                        && a.verify.is_some_and(|v| v.within_ms == 300)
                            )
                ))
        ),
        "{r:?}"
    );
    // Without the `web-events` grant the activate step is refused as malformed.
    let mut no_act = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::ACT,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut no_act, 41);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    // A first-party checkbox with a non-Toggle/Select kind is malformed.
    let mut bad = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut bad, 42);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    // T3 show = checkbox degrades to attached (no synthetic control).
    let mut third = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE,
        TrustTier::TrustedThirdParty,
        16,
    );
    let r = run(&mut third, 43);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::VActionOffer { action, .. }
                        if !action.show_checkbox && !action.show_button
                ))
        ),
        "{r:?}"
    );
}

#[test]
fn vaction_offer_enforces_unknown_kind_grants_and_chords() {
    let env = env();
    // MF-4: an unknown kind >= 64 cannot be primary (malformed).
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 36);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    // Accepted when not primary, and its raw code reaches the core (where 64+ is destructive).
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::NAVIGATE,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 37);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(
                    e,
                    Effect::VActionOffer { action, .. } if action.kind == 69 && !action.primary
                ))
        ),
        "{r:?}"
    );
    // SF-5: a keys step chord must be declared in [permissions.keys] chords.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::KEYS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 38);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::KEYS,
        TrustTier::FirstParty,
        16,
    )
    .with_key_chords(vec![(0x63, 2)]);
    let r = run(&mut x, 38);
    assert!(
        matches!(
            &r,
            PluginReply::Done { effects, .. }
                if effects.iter().any(|e| matches!(e, Effect::VActionOffer { action, .. }
                    if matches!(&action.steps[..], [gorca_plugin_host::host::VStep::Keys(cs)]
                        if cs.len() == 1 && cs[0].keysym == 0x63 && cs[0].mods == 2)))
        ),
        "{r:?}"
    );
    // T3 await-node first is malformed; first-party may await first.
    let mut t = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS,
        TrustTier::TrustedThirdParty,
        16,
    );
    let r = run(&mut t, 39);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 39);
    assert!(
        matches!(&r, PluginReply::Done { effects, .. } if !effects.is_empty()),
        "{r:?}"
    );
    // MF-1: a focus step needs its own `act` grant.
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 40);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::OFFER_ACTIONS | Perms::ACT,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 40);
    assert!(
        matches!(&r, PluginReply::Done { effects, .. } if !effects.is_empty()),
        "{r:?}"
    );
}

#[test]
fn forged_handle_is_rejected_and_counted() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    // The real handle reads the role; a one-bit-flipped handle reads none.
    assert_eq!(number_fact(&run(&mut x, 7)), Some(7));
    assert_eq!(number_fact(&run(&mut x, 3)), Some(0));
    assert_eq!(x.counters().unwrap().forged, 1);
    // 16 forged handles in one call reject the whole call.
    let r = run(&mut x, 8);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    assert!(!x.is_live(), "a malformed call drops the instance");
}

#[test]
fn trap_drops_the_instance_and_the_next_call_rebuilds_it() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    assert_eq!(number_fact(&run(&mut x, 6)), Some(1));
    assert_eq!(number_fact(&run(&mut x, 6)), Some(2));
    assert_eq!(x.serial(), 1);
    let r = run(&mut x, 2);
    assert_eq!(fault_kind(&r), Some(FaultKind::Trap), "{r:?}");
    assert!(!x.is_live());
    // Rebuilt: a new instance (new serial, new handle key) with fresh guest state.
    assert_eq!(number_fact(&run(&mut x, 6)), Some(1));
    assert_eq!(x.serial(), 2);
    assert!(x.is_live());
}

#[test]
fn fuel_exhaustion_is_a_fault_and_a_strike() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let t0 = Instant::now();
    let r = x.run(&job(1, 1, 0, 1, true, Duration::from_micros(200)));
    assert_eq!(fault_kind(&r), Some(FaultKind::OutOfFuel), "{r:?}");
    // The guest loops forever; fuel stopped it quickly (a 0.2 ms grant, generous wall bound).
    assert!(t0.elapsed() < Duration::from_millis(500));

    // The writer-side slot turns the fault into a strike and drops the instance.
    let mut slot = Slot::new();
    let now = Instant::now();
    slot.event(Event::PreloadDone, now);
    assert_eq!(slot.event(Event::CallNeeded(1), now), Action::Send);
    let ev = r.events();
    assert_eq!(ev, vec![Event::Fault(FaultKind::OutOfFuel)]);
    assert_eq!(
        slot.on_reply(r.slot_epoch(), ev[0], now),
        Action::DropInstance
    );
    assert_eq!(slot.strikes(), 1);
    assert_eq!(slot.state(), SlotState::Cold);
}

#[test]
fn memory_growth_past_the_cap_is_a_fault() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let r = x.run(&job(1, 1, 0, 5, false, Duration::from_millis(5)));
    assert_eq!(fault_kind(&r), Some(FaultKind::MemoryDenied), "{r:?}");
}

#[test]
fn oversize_arguments_are_rejected_before_they_are_copied() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    // 1 MiB log message: over the per-call lift cap, refused by wasmtime before the copy.
    let r = run(&mut x, 9);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
    // 1 KiB: lifted (under the hostcall cap), refused by the per-field cap, call rejected.
    let mut y = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut y, 10);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
}

// ---- B' actor runner -----------------------------------------------------------------------

fn runner(env: &Env, n: u32, grants: Perms) -> ActorRunner {
    runner_with(env, n, grants, Config::default())
}

fn runner_with(env: &Env, n: u32, grants: Perms, cfg: Config) -> ActorRunner {
    let execs: Vec<(u32, Box<dyn Exec>)> = (0..n)
        .map(|i| {
            (
                i,
                Box::new(PluginExec::new(
                    env.loaded.clone(),
                    grants,
                    TrustTier::FirstParty,
                    16,
                )) as Box<dyn Exec>,
            )
        })
        .collect();
    let loaded = env.loaded.clone();
    ActorRunner::new(
        execs,
        Box::new(move |_| {
            Some(Box::new(PluginExec::new(
                loaded.clone(),
                grants,
                TrustTier::FirstParty,
                16,
            )))
        }),
        cfg,
    )
    .unwrap()
}

#[test]
fn actor_round_trip_and_early_wake() {
    let env = env();
    let mut r = runner(&env, 3, Perms::CONTRIBUTE_FACTS);
    let mb = Arc::new(Mailbox::default());
    let sink: Arc<dyn ReplySink> = mb.clone();
    let jobs = (0..3)
        .map(|p| job(p, 10 + u64::from(p), 0, 0, true, Duration::from_micros(200)))
        .collect();
    // A generous deadline: the wait must end early because all three replied.
    let t0 = gorca_rt::process::monotonic_ns();
    let turn = Turn {
        deadline_ns: t0 + 200_000_000,
        wait: true,
        per_reply_ns: 0,
    };
    let out = r.interactive(&turn, jobs, &sink);
    assert_eq!(out.asked, 3);
    assert_eq!(out.arrived, 3, "{out:?}");
    assert!(out.waited < Duration::from_millis(150), "{out:?}");
    let replies = mb.wait_n(3, Duration::from_secs(2));
    assert_eq!(replies.len(), 3);
    assert!(replies.iter().all(|x| number_fact(x) == Some(1)));
    r.shutdown();
}

#[test]
fn bounded_wait_ends_at_the_deadline_with_a_runaway_plugin() {
    let env = env();
    // The runaway burns a 20 ms grant; keep the supervisor from calling it lost on a slow host.
    let mut r = runner_with(
        &env,
        2,
        Perms::CONTRIBUTE_FACTS,
        Config {
            lost_after: Duration::from_secs(5),
            ..Config::default()
        },
    );
    let mb = Arc::new(Mailbox::default());
    let sink: Arc<dyn ReplySink> = mb.clone();
    // Plugin 0 loops until its (large) grant runs out; plugin 1 answers at once.
    let jobs = vec![
        job(0, 1, 0, 1, true, Duration::from_millis(20)),
        job(1, 2, 0, 0, true, Duration::from_micros(200)),
    ];
    // Warm the guest code paths first (first-call page faults are the pre-warm of the ADR
    // reference arm; production pre-warm of derive is a later slice).
    r.background(
        vec![
            job(0, 90, 0, 0, false, B1_BACKGROUND),
            job(1, 91, 0, 0, false, B1_BACKGROUND),
        ],
        &sink,
    );
    assert_eq!(mb.wait_n(2, Duration::from_secs(5)).len(), 2);
    let start = gorca_rt::process::monotonic_ns();
    let turn = Turn::starting_at(start, true);
    let out = r.interactive(&turn, jobs, &sink);
    let total = Duration::from_nanos(gorca_rt::process::monotonic_ns() - start);
    assert_eq!(out.asked, 2);
    assert!(
        out.arrived < out.asked,
        "the runaway cannot have replied: {out:?}"
    );
    // D = 0.3 ms. Generous bound for a loaded CI host; the exact p99 is an M18a-0/PX-4 number.
    assert!(total < Duration::from_millis(20), "waited {total:?}");
    // The runaway is eventually stopped by fuel and its reply arrives through the mailbox.
    let replies = mb.wait_n(2, Duration::from_secs(5));
    assert_eq!(replies.len(), 2);
    let k = replies.iter().find_map(fault_kind);
    assert_eq!(k, Some(FaultKind::OutOfFuel));
    r.shutdown();
}

#[test]
fn a_wedged_actor_is_replaced_and_answers_actor_lost() {
    struct Wedge(Arc<std::sync::atomic::AtomicBool>);
    impl Exec for Wedge {
        fn run(&mut self, _j: &DeriveJob) -> PluginReply {
            while !self.0.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            PluginReply::Cancelled {
                plugin: 0,
                job: 0,
                slot_epoch: 0,
            }
        }
        fn reset(&mut self) {}
    }
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let env = env();
    let loaded = env.loaded.clone();
    let mut r = ActorRunner::new(
        vec![(0, Box::new(Wedge(Arc::clone(&release))) as Box<dyn Exec>)],
        Box::new(move |_| {
            Some(Box::new(PluginExec::new(
                loaded.clone(),
                Perms::CONTRIBUTE_FACTS,
                TrustTier::FirstParty,
                16,
            )))
        }),
        Config {
            lost_after: Duration::from_millis(100),
            ..Config::default()
        },
    )
    .unwrap();
    let mb = Arc::new(Mailbox::default());
    let sink: Arc<dyn ReplySink> = mb.clone();
    r.background(vec![job(0, 5, 3, 0, false, B1_BACKGROUND)], &sink);
    let replies = mb.wait_n(1, Duration::from_secs(5));
    assert_eq!(replies.len(), 1);
    assert_eq!(fault_kind(&replies[0]), Some(FaultKind::ActorLost));
    assert_eq!(replies[0].slot_epoch(), 3);
    assert!(r.replaced(0) >= 1);
    // The replacement serves jobs; the wedged thread's late result is discarded.
    r.background(vec![job(0, 6, 4, 0, false, B1_BACKGROUND)], &sink);
    release.store(true, Relaxed);
    let replies = mb.wait_n(1, Duration::from_secs(5));
    assert_eq!(replies.len(), 1);
    assert_eq!(number_fact(&replies[0]), Some(1));
    r.shutdown();
}

#[test]
fn engine_options_portable_has_a_distinct_cache_key() {
    let a = build_engine(EngineOptions::default()).unwrap();
    let b = build_engine(EngineOptions { portable: true }).unwrap();
    let h = [1u8; 32];
    assert_ne!(CwasmCache::key(&a, &h), CwasmCache::key(&b, &h));
    let _ = env().engine;
}

// ---- review fixes (m18a-1-review.md) ----------------------------------------------------

#[test]
fn host_call_loops_are_bounded_by_the_grant() {
    let env = env();
    for cause in [20u8, 21] {
        let mut x = PluginExec::new(
            env.loaded.clone(),
            Perms::READ_TEXT | Perms::CONTRIBUTE_FACTS,
            TrustTier::FirstParty,
            16,
        );
        let t0 = Instant::now();
        let mut j = job(1, 1, 0, cause, true, Duration::from_micros(200));
        j.view = Arc::new(Heavy);
        let r = x.run(&j);
        let wall = t0.elapsed();
        // Fuel normally stops it; in a slow debug build the 4 x grant-time watchdog may fire first.
        // Either way the call is cut at the grant, not after tens of milliseconds.
        assert!(
            matches!(
                fault_kind(&r),
                Some(FaultKind::OutOfFuel | FaultKind::Watchdog)
            ),
            "cause {cause}: {r:?}"
        );
        // The pre-fix runs took 28-68 ms in release; fixed, release measures ~120-200 us for the
        // 200 us grant (warm). A debug build is slower per host call, so this bound is loose.
        assert!(wall < Duration::from_millis(40), "cause {cause}: {wall:?}");
    }
}

#[test]
fn forgery_budget_is_per_instance_lifetime() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::empty(),
        TrustTier::FirstParty,
        16,
    );
    let mut calls = 0;
    // 15 forged handles per call stay under the per-call cap of 16 but not the lifetime budget.
    loop {
        calls += 1;
        assert!(calls < 40, "lifetime budget never tripped");
        let r = run(&mut x, 22);
        if let Some(k) = fault_kind(&r) {
            assert_eq!(k, FaultKind::Malformed);
            break;
        }
    }
    assert!(calls > 2, "tripped too early: {calls}");
    assert!(
        !x.is_live(),
        "the instance is dropped (fresh key on rebuild)"
    );
    assert_eq!(
        number_fact(&run(&mut x, 7)),
        None,
        "no CONTRIBUTE_FACTS grant"
    );
    assert_eq!(x.serial(), 2, "rebuilt with a new key");
    assert_eq!(
        x.counters().unwrap().forged,
        0,
        "fresh instance, fresh budget"
    );
}

#[test]
fn forged_anchors_are_capped() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let r = run(&mut x, 23);
    assert_eq!(fault_kind(&r), Some(FaultKind::Malformed), "{r:?}");
}

#[test]
fn handle_index_beyond_24_bits_is_not_minted() {
    let env = env();
    let mut x = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    // The view lists children [5, 1<<24, 6]; the wrapped one is dropped, not aliased to node 0.
    assert_eq!(number_fact(&run(&mut x, 24)), Some(2));
}

#[test]
fn third_party_never_reads_or_is_called_for_a_system_scope_node() {
    let env = env();
    for tier in [
        TrustTier::Untrusted,
        TrustTier::TrustedThirdParty,
        TrustTier::Dev,
    ] {
        let mut x = PluginExec::new(env.loaded.clone(), Perms::CONTRIBUTE_FACTS, tier, 16);
        // Node 3 is a normal node: the role is readable.
        assert_eq!(number_fact(&run(&mut x, 7)), Some(7));
        // Node 4 is SS-3: the node is not handed to the plugin at all (match path).
        let mut j = job(1, 1, 0, 7, false, B1_BACKGROUND);
        j.nodes[0].index = 4;
        let r = x.run(&j);
        assert!(
            matches!(r, PluginReply::Done { ref effects, .. } if effects.is_empty()),
            "{r:?}"
        );
        assert_eq!(x.counters().unwrap().scope_denied, 1);
    }
    // First party may.
    let mut f = PluginExec::new(
        env.loaded.clone(),
        Perms::CONTRIBUTE_FACTS,
        TrustTier::FirstParty,
        16,
    );
    let mut j = job(1, 1, 0, 7, false, B1_BACKGROUND);
    j.nodes[0].index = 4;
    assert_eq!(number_fact(&f.run(&j)), Some(7));
}

#[test]
fn cancelled_reply_frees_the_slot_and_later_calls_run() {
    let env = env();
    let mut slot = Slot::new();
    let now = Instant::now();
    slot.event(Event::PreloadDone, now);
    assert_eq!(slot.event(Event::CallNeeded(1), now), Action::Send);
    let r = PluginReply::Cancelled {
        plugin: 1,
        job: 1,
        slot_epoch: slot.slot_epoch(),
    };
    for ev in r.events() {
        slot.on_reply(r.slot_epoch(), ev, now);
    }
    assert_eq!(slot.event(Event::CallNeeded(2), now), Action::Send);
    // And through the real runner: a displaced job is answered Cancelled and the next job runs.
    let mut runner = runner(&env, 1, Perms::CONTRIBUTE_FACTS);
    let mb = Arc::new(Mailbox::default());
    let sink: Arc<dyn ReplySink> = mb.clone();
    runner.background(
        vec![job(0, 7, 0, 1, false, Duration::from_millis(5))],
        &sink,
    );
    runner.background(vec![job(0, 8, 0, 0, false, B1_BACKGROUND)], &sink);
    runner.background(vec![job(0, 9, 0, 0, false, B1_BACKGROUND)], &sink);
    let replies = mb.wait_n(3, Duration::from_secs(5));
    assert_eq!(replies.len(), 3);
    assert!(
        replies.iter().any(|x| number_fact(x) == Some(1)),
        "a later call ran"
    );
    runner.shutdown();
}

#[test]
fn an_actor_that_cannot_be_respawned_fails_closed() {
    struct Wedge(Arc<std::sync::atomic::AtomicBool>);
    impl Exec for Wedge {
        fn run(&mut self, j: &DeriveJob) -> PluginReply {
            while !self.0.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            PluginReply::Cancelled {
                plugin: j.plugin,
                job: j.job,
                slot_epoch: j.slot_epoch,
            }
        }
        fn reset(&mut self) {}
    }
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut r = ActorRunner::new(
        vec![(0, Box::new(Wedge(Arc::clone(&release))) as Box<dyn Exec>)],
        Box::new(|_| None),
        Config {
            lost_after: Duration::from_millis(20),
            ..Config::default()
        },
    )
    .unwrap();
    let mb = Arc::new(Mailbox::default());
    let sink: Arc<dyn ReplySink> = mb.clone();
    r.background(vec![job(0, 1, 0, 0, false, B1_BACKGROUND)], &sink);
    assert_eq!(
        fault_kind(&mb.wait_n(1, Duration::from_secs(5))[0]),
        Some(FaultKind::ActorLost)
    );
    // Later jobs are answered at once, not queued forever.
    r.background(vec![job(0, 2, 0, 0, false, B1_BACKGROUND)], &sink);
    let again = mb.wait_n(1, Duration::from_secs(5));
    assert_eq!(fault_kind(&again[0]), Some(FaultKind::ActorLost));
    release.store(true, Relaxed);
    r.shutdown();
}

#[test]
fn a_short_corrupt_secret_is_regenerated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cwasm");
    drop(CwasmCache::open(&path).unwrap());
    std::fs::write(path.join(".secret"), b"short").unwrap();
    std::fs::set_permissions(path.join(".secret"), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(CwasmCache::open(&path).is_ok());
}
