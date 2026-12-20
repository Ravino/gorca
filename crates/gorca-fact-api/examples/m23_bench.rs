// SPDX-License-Identifier: GPL-3.0-or-later
//! M23-0 runtime benches for ADR-0024 gates M-14, M-15 and M-16.
//!
//! * `admit`  (M-14): per-fact admission latency (`offer` + a one-fact slice) and pump slice
//!   wall time with the production 50 us cap, over a fake Secondary source.
//! * `flood`  (M-15): one source paced at 100k facts/s for `M23_FLOOD_SECS` seconds (default
//!   60), port/register caps, time to `Throttled`, another scope untouched, and probe latency
//!   during the flood versus baseline as a stand-in for the K2 event-loop delta.
//! * `revoke` (M-16): a source holding 100k registers: synchronous `user_revoke` duration and
//!   time for background maintenance to finish the purge.
//! * `tombstone` (SF-R2-1): T2-cap registers with mass expiry; per-fact admission and health
//!   call latency while tombstones are at the bounded cap (including the trim path).
//!
//! Run in release: `M23_ONLY=admit,flood,revoke,tombstone cargo run --release -p gorca-fact-api
//! --example m23_bench`. Extra knobs: `M23_FLOOD_SECS`, `M23_ADMIT_FACTS`, `M23_REVOKE_TRIALS`,
//! `M23_TOMBSTONE_CAP`, `M23_TOMBSTONE_HEALTH_CALLS`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::print_stdout
)]

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_fact_api::{
    AnchorKinds, BindInfo, EvidenceMask, MaintenanceBudget, OfferOutcome, PrivacyClass,
    RuntimeConfig, RuntimeEvent, Scope, ScopeLookup, SliceBudget, SourceGrant, SourceRuntime,
    SourceState, TokenBucket, WriterKey, first_party_descriptor, first_party_identity,
};
use gorca_model::fact::{
    Basis, BindGen, Confidence, Fact, FactValue, PropValue, SourceId, SrcSeq, Subject,
};
use gorca_model::ids::{AppId, ConnectorId, LocalId, NodeKey};
use gorca_model::sem::{BindQuality, Group, SourceClass, TrustTier};

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn only(what: &str) -> bool {
    match std::env::var("M23_ONLY") {
        Ok(v) => v.split(',').any(|s| s.trim() == what),
        Err(_) => true,
    }
}

fn host_note() -> String {
    let load = std::fs::read_to_string("/proc/loadavg")
        .unwrap_or_default()
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let gov = std::fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
        .unwrap_or_else(|_| "n/a\n".to_owned());
    format!("loadavg [{load}] governor [{}]", gov.trim())
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

struct Dist {
    sorted: Vec<u64>,
    sum: u128,
}

impl Dist {
    fn new(mut v: Vec<u64>) -> Dist {
        let sum = v.iter().map(|&x| u128::from(x)).sum();
        v.sort_unstable();
        Dist { sorted: v, sum }
    }

    fn report(&self, label: &str, unit: &str) -> String {
        if self.sorted.is_empty() {
            return format!("{label}: no samples\n");
        }
        let n = self.sorted.len() as f64;
        format!(
            "{label}: n={} p50={:.2} p95={:.2} p99={:.2} max={:.2} mean={:.2} {unit}\n",
            self.sorted.len(),
            pct(&self.sorted, 0.5) as f64,
            pct(&self.sorted, 0.95) as f64,
            pct(&self.sorted, 0.99) as f64,
            self.sorted[self.sorted.len() - 1] as f64,
            self.sum as f64 / n,
        )
    }
}

fn app(serial: u32) -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial,
    }
}

fn scope(serial: u32) -> Scope {
    Scope {
        app: app(serial),
        doc: None,
        site: None,
        tab: None,
    }
}

fn node(app: AppId, local: u64) -> NodeKey {
    NodeKey {
        app,
        local: LocalId(local),
    }
}

fn name_fact(app: AppId, local: u64, seq: u64, name: &str) -> Fact {
    Fact {
        subject: Subject::Node(node(app, local)),
        group: Group::Name.group_code(),
        value: FactValue::Value(PropValue::Name(Arc::from(name))),
        seq: SrcSeq(seq),
        conf: Confidence::from_p_milli(950),
        basis: Basis::None,
        ttl_ms: None,
    }
}

/// Zero-allocation writer lookup over `0..nodes` bound `Unique` in one scope.
struct World {
    scope: Scope,
    nodes: u64,
    generation: u32,
}

impl ScopeLookup for World {
    fn node_scope(&self, node: NodeKey) -> Option<Scope> {
        (node.app == self.scope.app && node.local.0 < self.nodes).then_some(self.scope)
    }

    fn was_recent_doc(&self, _doc: Option<u64>, _pinned: Scope) -> bool {
        false
    }

    fn bind(&self, subject: &Subject, _pinned: Scope) -> BindInfo {
        match subject {
            Subject::Node(node) if node.app == self.scope.app && node.local.0 < self.nodes => {
                BindInfo {
                    quality: BindQuality::Unique,
                    generation: BindGen(self.generation),
                }
            }
            _ => BindInfo::UNBOUND,
        }
    }

    fn privacy(&self, _subject: &Subject) -> PrivacyClass {
        PrivacyClass::Normal
    }

    fn has_register(&self, _subject: &Subject, _group: gorca_model::sem::GroupCode) -> bool {
        false
    }
}

fn grant(class: SourceClass, tier: TrustTier, rate: u32, cap: u32) -> SourceGrant {
    let mut g = SourceGrant::new(class, tier);
    g.anchors = AnchorKinds::ALL;
    g.semantic_groups = gorca_fact_api::all_semantic_groups();
    g.evidence_groups = EvidenceMask::ALL;
    g.conf_floor = [gorca_fact_api::MIN_CONF_FLOOR; 3];
    g.rate = TokenBucket::new(rate, rate);
    g.max_registers = cap;
    g.max_port_entries = gorca_fact_api::derive_port_cap(cap);
    g
}

fn setup(
    class: SourceClass,
    tier: TrustTier,
    cfg: RuntimeConfig,
    rate: u32,
    cap: u32,
) -> (SourceRuntime, SourceId, Scope) {
    let mut rt = SourceRuntime::new(cfg);
    let d = first_party_descriptor("m23-bench", class, AnchorKinds::ALL);
    let sid = rt
        .register_source(
            d,
            first_party_identity("m23-bench", "bench-peer").with_tier(tier),
        )
        .unwrap();
    let sc = scope(1);
    let mut out = Vec::new();
    rt.attach(sid, sc, grant(class, tier, rate, cap), 0, &mut out)
        .unwrap();
    (rt, sid, sc)
}

fn bench_admit() {
    let facts = env_usize("M23_ADMIT_FACTS", 20_000).max(1);
    let nodes = 4096u64;
    let (mut rt, sid, sc) = setup(
        SourceClass::Secondary,
        TrustTier::T2FirstParty,
        RuntimeConfig::default(),
        1_000_000,
        4096,
    );
    let world = World {
        scope: sc,
        nodes,
        generation: 1,
    };
    let w = WriterKey::of(sc);
    let mut out = Vec::with_capacity(64);
    // Pre-build the facts outside the timed region; construction is transport work.
    let batch: Vec<Fact> = (0..facts)
        .map(|i| name_fact(sc.app, (i as u64) % nodes, i as u64 + 1, "name"))
        .collect();

    // 1. Per-fact admission: offer plus a one-fact slice (the slice overhead included).
    let mut per_fact = Vec::with_capacity(facts);
    let mut offer_ns = Vec::with_capacity(facts);
    let mut pump_ns = Vec::with_capacity(facts);
    let budget_one = SliceBudget::new(50, 1);
    let mut admitted = 0usize;
    for f in batch {
        out.clear();
        let t = Instant::now();
        let outcome = rt.offer(sid, sc, f, 0, &mut out);
        black_box(outcome);
        let t1 = Instant::now();
        offer_ns.push(u64::try_from((t1 - t).as_nanos()).unwrap_or(u64::MAX));
        let rep = rt.pump(w, &world, budget_one, 0, &mut out);
        admitted += usize::try_from(rep.admitted).unwrap_or(0);
        black_box(rep);
        pump_ns.push(u64::try_from(t1.elapsed().as_nanos()).unwrap_or(u64::MAX));
        per_fact.push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
    let h = rt.health();
    println!("M-14 admission (release, Secondary {facts} facts, 50 us slice cap)");
    print!(
        "{}",
        Dist::new(per_fact).report("  per-fact offer+admit", "ns")
    );
    print!("{}", Dist::new(offer_ns).report("  offer only", "ns"));
    print!("{}", Dist::new(pump_ns).report("  one-fact pump", "ns"));
    println!(
        "  registers={} (cap 4096) admitted={admitted}",
        h[0].registers
    );

    // 2. Slice wall time: many one-slice pumps over a port backlog.
    let mut slice_ns = Vec::new();
    let mut reported_us = Vec::new();
    let mut seq = u64::try_from(facts).unwrap_or(0) + 1;
    let mut sample = 0usize;
    while sample < 2_000 {
        out.clear();
        for _ in 0..200 {
            let f = name_fact(sc.app, seq % nodes, seq, "slice");
            seq += 1;
            let _ = rt.offer(sid, sc, f, 0, &mut out);
        }
        let t = Instant::now();
        let rep = rt.pump(w, &world, SliceBudget::default(), 0, &mut out);
        let wall = t.elapsed();
        black_box(rep);
        slice_ns.push(u64::try_from(wall.as_nanos()).unwrap_or(u64::MAX));
        reported_us.push(rep.elapsed_micros);
        sample += 1;
        // Keep the port from filling across samples without counting that pump.
        out.clear();
        while rt.pump(w, &world, SliceBudget::default(), 0, &mut out).more {
            out.clear();
        }
    }
    print!("{}", Dist::new(slice_ns).report("  pump slice wall", "ns"));
    print!(
        "{}",
        Dist::new(reported_us).report("  pump slice reported", "us")
    );
    println!("  {}", host_note());
}

#[allow(clippy::too_many_arguments)]
fn probe_latency(
    rt: &mut SourceRuntime,
    probe_sid: SourceId,
    probe_scope: Scope,
    probe_writer: &World,
    probe_w: WriterKey,
    seq: &mut u64,
    samples: &mut Vec<u64>,
    count: usize,
    out: &mut Vec<RuntimeEvent>,
) {
    for _ in 0..count {
        let f = name_fact(probe_scope.app, 0, *seq, "probe");
        *seq += 1;
        out.clear();
        let t = Instant::now();
        let _ = rt.offer(probe_sid, probe_scope, f, 0, out);
        let _ = rt.pump(probe_w, probe_writer, SliceBudget::new(50, 1), 0, out);
        samples.push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
}

#[allow(clippy::disallowed_methods)]
fn bench_flood() {
    let secs = env_usize("M23_FLOOD_SECS", 60).max(1);
    let duration = Duration::from_secs(secs as u64);
    let (mut rt, flood_sid, flood_scope) = setup(
        SourceClass::Secondary,
        TrustTier::T2FirstParty,
        RuntimeConfig::default(),
        200,
        1024,
    );
    // A second source on its own scope stands in for other work on the same writer.
    let probe_sid = rt
        .register_source(
            first_party_descriptor("probe", SourceClass::Inferred, AnchorKinds::ALL),
            first_party_identity("probe", "probe-peer"),
        )
        .unwrap();
    let probe_scope = scope(2);
    let mut out = Vec::new();
    rt.attach(
        probe_sid,
        probe_scope,
        grant(
            SourceClass::Inferred,
            TrustTier::T2FirstParty,
            1_000_000,
            4096,
        ),
        0,
        &mut out,
    )
    .unwrap();
    let flood_world = World {
        scope: flood_scope,
        nodes: 64,
        generation: 1,
    };
    let probe_world = World {
        scope: probe_scope,
        nodes: 1,
        generation: 1,
    };
    let flood_w = WriterKey::of(flood_scope);
    let probe_w = WriterKey::of(probe_scope);

    // Baseline probe latency before the flood.
    let mut baseline = Vec::with_capacity(2_000);
    let mut probe_out = Vec::with_capacity(8);
    let mut seq = 1u64;
    probe_latency(
        &mut rt,
        probe_sid,
        probe_scope,
        &probe_world,
        probe_w,
        &mut seq,
        &mut baseline,
        2_000,
        &mut probe_out,
    );

    let start = Instant::now();
    let mut next_id = 1u64;
    let mut offered = 0u64;
    let mut outcomes = [0u64; 4]; // accepted, coalesced, throttled, rejected
    let mut time_to_throttled = None;
    let mut probe_during = Vec::with_capacity(4_000);
    let mut next_probe = Duration::ZERO;
    let mut next_pump = Duration::ZERO;
    let mut out = Vec::with_capacity(4096);
    let mut max_registers = 0u32;
    let mut max_port_entries = 0u32;
    let mut last_cap_check = Duration::ZERO;
    while start.elapsed() < duration {
        let elapsed = start.elapsed();
        // 100k offers/s: one offer per 10 us, generated in bursts but not artificially delayed
        // beyond the pace.
        let target = (elapsed.as_nanos() * 100_000 / 1_000_000_000) as u64;
        while offered < target {
            let f = name_fact(flood_scope.app, next_id % 64, next_id, "flood");
            next_id += 1;
            offered += 1;
            match rt.offer(flood_sid, flood_scope, f, 0, &mut out) {
                OfferOutcome::Accepted => outcomes[0] += 1,
                OfferOutcome::Coalesced => outcomes[1] += 1,
                OfferOutcome::Throttled => outcomes[2] += 1,
                OfferOutcome::Rejected(_) => outcomes[3] += 1,
            }
            if time_to_throttled.is_none()
                && matches!(
                    rt.state_of(flood_sid, flood_scope),
                    Some(SourceState::Throttled(_))
                )
            {
                time_to_throttled = Some(start.elapsed());
            }
        }
        if elapsed >= next_pump {
            let pending = rt
                .port(flood_sid, flood_scope)
                .map_or(0, |p| u32::try_from(p.pending_total()).unwrap_or(u32::MAX));
            max_port_entries = max_port_entries.max(pending);
            out.clear();
            let rep = rt.pump(flood_w, &flood_world, SliceBudget::default(), 0, &mut out);
            black_box(rep);
            next_pump = elapsed + Duration::from_millis(1);
        }
        if elapsed >= next_probe {
            probe_latency(
                &mut rt,
                probe_sid,
                probe_scope,
                &probe_world,
                probe_w,
                &mut seq,
                &mut probe_during,
                1,
                &mut probe_out,
            );
            next_probe = elapsed + Duration::from_millis(2);
        }
        if elapsed >= last_cap_check {
            let h = rt.health();
            if let Some(x) = h.iter().find(|x| x.source == flood_sid) {
                max_registers = max_registers.max(x.registers);
            }
            last_cap_check = elapsed + Duration::from_millis(50);
        }
        std::thread::sleep(Duration::from_micros(50));
    }
    let flood_state = rt.state_of(flood_sid, flood_scope);
    let probe_state = rt.state_of(probe_sid, probe_scope);
    let health = rt.health();
    let flood_health = health.iter().find(|h| h.source == flood_sid).unwrap();
    let probe_health = health.iter().find(|h| h.source == probe_sid).unwrap();
    let baseline_d = Dist::new(baseline);
    let during_d = Dist::new(probe_during);
    let base_p99 = pct(&baseline_d.sorted, 0.99) as f64 / 1_000.0;
    let flood_p99 = pct(&during_d.sorted, 0.99) as f64 / 1_000.0;
    println!("M-15 flood: one source at 100k facts/s for {secs}s");
    println!(
        "  offered={offered} accepted={} coalesced={} throttled={} rejected={}",
        outcomes[0], outcomes[1], outcomes[2], outcomes[3]
    );
    println!(
        "  time_to_throttled={:.2} ms state={:?}",
        time_to_throttled.map_or(-1.0, |d| d.as_secs_f64() * 1000.0),
        flood_state
    );
    let port_cap = gorca_fact_api::derive_port_cap(1024);
    println!(
        "  max registers={max_registers} (cap 1024) max port pending={max_port_entries} (cap {port_cap}) final registers={} port pending={}",
        flood_health.registers,
        rt.port(flood_sid, flood_scope)
            .map_or(0, |p| p.pending_total())
    );
    println!(
        "  other scope: state={:?} admitted={} registers={}",
        probe_state, probe_health.metrics.admitted, probe_health.registers
    );
    print!("{}", baseline_d.report("  probe baseline", "ns"));
    print!("{}", during_d.report("  probe during flood", "ns"));
    println!(
        "  probe p99 delta = {:.3} ms (gate <= 0.200 ms; proxy for K2 loop delta)",
        (flood_p99 - base_p99) / 1_000.0
    );
    println!("  {}", host_note());
}

fn build_registers(registers: usize) -> (SourceRuntime, SourceId, Scope) {
    let cap = u32::try_from(registers).unwrap_or(u32::MAX);
    let cfg = RuntimeConfig {
        max_sources: 8,
        max_scopes: 8,
        ..RuntimeConfig::default()
    };
    let (mut rt, sid, sc) = setup(
        SourceClass::Secondary,
        TrustTier::T2FirstParty,
        cfg,
        1_000_000,
        cap,
    );
    let world = World {
        scope: sc,
        nodes: registers as u64,
        generation: 1,
    };
    let w = WriterKey::of(sc);
    let mut out = Vec::new();
    let mut seq = 1u64;
    let mut done = 0usize;
    while done < registers {
        out.clear();
        let want = (registers - done).min(1024);
        for i in 0..want {
            let local = (done + i) as u64;
            let _ = rt.offer(sid, sc, name_fact(sc.app, local, seq, "reg"), 0, &mut out);
            seq += 1;
        }
        loop {
            out.clear();
            let rep = rt.pump(w, &world, SliceBudget::default(), 0, &mut out);
            done += usize::try_from(rep.admitted).unwrap_or(0);
            if !rep.more {
                break;
            }
        }
    }
    (rt, sid, sc)
}

fn bench_revoke() {
    let registers = 100_000usize;
    let trials = env_usize("M23_REVOKE_TRIALS", 5).max(1);
    let mut sync_ns = Vec::with_capacity(trials);
    let mut full_ns = Vec::with_capacity(trials);
    let mut final_registers = 0u32;
    let mut refocus_ok = true;
    let mut port_rejected = 0usize;
    for trial in 0..trials {
        let (mut rt, sid, sc) = build_registers(registers);
        let h = rt.health();
        if h[0].registers as usize != registers {
            println!(
                "  trial {trial}: unexpected register count {} != {registers}",
                h[0].registers
            );
        }
        let mut out = Vec::new();
        out.clear();
        let t = Instant::now();
        rt.user_revoke(sid, sc, 1_000, &mut out).unwrap();
        sync_ns.push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
        let has_epoch = out.iter().any(|e| {
            matches!(
                e,
                RuntimeEvent::Epoch {
                    state: SourceState::Revoked,
                    refocus: true,
                    purge: true,
                    ..
                }
            )
        });
        refocus_ok &= has_epoch;
        let port = rt.port(sid, sc);
        if port.is_some() {
            let mut o = Vec::new();
            let f = name_fact(sc.app, 0, 1, "after-revoke");
            if matches!(
                rt.offer(sid, sc, f, 1_001, &mut o),
                OfferOutcome::Rejected(_)
            ) {
                port_rejected += 1;
            }
        }
        let t2 = Instant::now();
        loop {
            let rep = rt.maintenance(MaintenanceBudget { max_entries: 4096 });
            if rep.purged_entries == 0 && rep.port_entries == 0 {
                break;
            }
        }
        full_ns.push(u64::try_from(t2.elapsed().as_nanos()).unwrap_or(u64::MAX));
        let d = rt.diagnostics();
        final_registers = rt.health().first().map_or(0, |h| h.registers);
        if d.pending_purges != 0 || final_registers != 0 {
            println!(
                "  trial {trial}: leftover pending_purges={} registers={final_registers}",
                d.pending_purges
            );
        }
    }
    println!("M-16 revocation: source holding {registers} registers, {trials} trial(s)");
    print!(
        "{}",
        Dist::new(sync_ns).report("  synchronous user_revoke", "ns")
    );
    print!(
        "{}",
        Dist::new(full_ns).report("  background purge to empty", "ns")
    );
    println!(
        "  epoch refocus+purge on every trial={refocus_ok} port rejected after revoke={port_rejected}/{trials} final registers={final_registers}"
    );
    println!("  {}", host_note());
}

#[allow(clippy::too_many_arguments)]
fn fill_ttl_wave(
    rt: &mut SourceRuntime,
    sid: SourceId,
    sc: Scope,
    world: &World,
    w: WriterKey,
    base: u64,
    count: usize,
    now: u64,
    ttl_ms: u32,
    mut samples: Option<&mut Vec<u64>>,
) -> usize {
    let mut out = Vec::with_capacity(64);
    let budget_one = SliceBudget::new(50, 1);
    let mut admitted = 0usize;
    for i in 0..count {
        let local = base + i as u64;
        let mut f = name_fact(sc.app, local, i as u64 + 1, "tomb");
        f.ttl_ms = Some(ttl_ms);
        out.clear();
        let t = Instant::now();
        let outcome = rt.offer(sid, sc, f, now, &mut out);
        let rep = rt.pump(w, world, budget_one, now, &mut out);
        black_box((outcome, rep));
        if let Some(buf) = samples.as_mut() {
            buf.push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
        }
        admitted += usize::try_from(rep.admitted).unwrap_or(0);
    }
    admitted
}

fn bench_tombstones() {
    let cap = env_usize("M23_TOMBSTONE_CAP", 16_384).clamp(16, 16_384);
    let health_calls = env_usize("M23_TOMBSTONE_HEALTH_CALLS", 200).max(1);
    let cfg = RuntimeConfig {
        max_sources: 8,
        max_scopes: 8,
        ..RuntimeConfig::default()
    };
    let (mut rt, sid, sc) = setup(
        SourceClass::Secondary,
        TrustTier::T2FirstParty,
        cfg,
        1_000_000,
        u32::try_from(cap).unwrap_or(u32::MAX),
    );
    let world = World {
        scope: sc,
        nodes: 3 * cap as u64,
        generation: 1,
    };
    let w = WriterKey::of(sc);
    let mut tick_out = Vec::new();
    let mut health_ns = Vec::new();

    // Wave 1 fills the cap, then mass expiry turns every register into a tombstone.
    let w1 = fill_ttl_wave(&mut rt, sid, sc, &world, w, 0, cap, 0, 1_000, None);
    let t1 = rt.tick(1_000, &mut tick_out);
    black_box(t1);

    // Wave 2 fills the cap again: map holds cap tombstones + cap live entries.
    let mut wave2 = Vec::with_capacity(cap);
    let w2 = fill_ttl_wave(
        &mut rt,
        sid,
        sc,
        &world,
        w,
        cap as u64,
        cap,
        1_500,
        1_000,
        Some(&mut wave2),
    );
    for _ in 0..health_calls {
        let t = Instant::now();
        let h = rt.health();
        black_box(h);
        health_ns.push(u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX));
    }
    let t2 = rt.tick(2_500, &mut tick_out);
    black_box(t2);

    // Wave 3 fills the cap while tombstones sit at the bound: every new insert trims one.
    let mut wave3 = Vec::with_capacity(cap);
    let w3 = fill_ttl_wave(
        &mut rt,
        sid,
        sc,
        &world,
        w,
        2 * cap as u64,
        cap,
        3_000,
        1_000,
        Some(&mut wave3),
    );
    let health = rt.health();
    println!(
        "SF-R2-1 tombstones: T2 ceiling cap={cap} waves admitted={w1}/{w2}/{w3} final registers={}",
        health.first().map_or(0, |h| h.registers)
    );
    print!("{}", Dist::new(wave2).report("  wave2 offer+admit", "ns"));
    print!(
        "{}",
        Dist::new(health_ns).report("  health at 2x entries", "ns")
    );
    print!(
        "{}",
        Dist::new(wave3).report("  wave3 trim offer+admit", "ns")
    );
    println!("  {}", host_note());
}

fn main() {
    let run_admit = only("admit");
    let run_flood = only("flood");
    let run_revoke = only("revoke");
    let run_tombstone = only("tombstone");
    if run_admit {
        bench_admit();
    }
    if run_flood {
        bench_flood();
    }
    if run_revoke {
        bench_revoke();
    }
    if run_tombstone {
        bench_tombstones();
    }
}
