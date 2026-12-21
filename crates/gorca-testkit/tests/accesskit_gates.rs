// SPDX-License-Identifier: GPL-3.0-or-later
//! M19-4..M19-12 gate measurements for Block 0.5.0 (ADR-0014 section 12).
//!
//! Each `gate_m19_*` test is ignored in normal `cargo test` and run by
//! `tests/harness/accesskit/run_gates.sh`; it emits one `GATE_M19_<id> {json}` line (and the
//! runner keeps the log plus a composed JSON artifact). The measurements are in-process and
//! need no live session or hardware; the disabled-mode focus-latency A/B is reported by the
//! runner as partial (it needs an interleaved release perf run).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::items_after_statements
)]

mod accesskit_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_support::{InProcessProducer, RegistrarHarness, wait_until};
use gorca_connector_accesskit::PeerIdentity;
use gorca_connector_accesskit::protocol::{decode_update, encode_update};
use gorca_connector_api::{BackendOp, SourcePreference, app_channel, request};
use gorca_ingress::IngressConfig;
use gorca_model::{AppId, ChildList, ConnectorId, Freshness, LocalId, NodeKey, PropMask, ReqId};
use gorca_rt::{BudgetClass, Clock, Deadline};
use gorca_sem_accesskit::{
    Limits, NodeId, NodeUpdate, STATE_FOCUSABLE, TreeId, TreeInfo, TreeState, TreeUpdate,
    node_snapshot,
};
use gorca_testkit::accesskit;
use gorca_testkit::conformance::{
    c1_push_cost, c1_push_cost_p99, c2_p99, c2_requests_are_answered, percentile,
};
use gorca_testkit::storm;
use serde_json::{Value, json};

fn verified_peer() -> PeerIdentity {
    PeerIdentity::verified_process(5151, 77)
}

fn emit(id: &str, value: &Value) {
    eprintln!("GATE_M19_{id} {value}");
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn p99_ms(mut samples: Vec<Duration>) -> f64 {
    ms(percentile(&mut samples, 0.99))
}

fn max_ms(samples: &[Duration]) -> f64 {
    ms(samples.iter().copied().max().unwrap_or(Duration::ZERO))
}

fn tree_info(full: bool) -> TreeInfo {
    TreeInfo {
        id: TreeId(1),
        root: NodeId(1),
        app_name: Some("Gate".to_owned()),
        toolkit: Some("gtk4".to_owned()),
        window: None,
        scale: Some(1.0),
        full,
    }
}

fn big_tree(n: u64) -> TreeUpdate {
    let children: Vec<NodeId> = (2..=n).map(NodeId).collect();
    let mut root = NodeUpdate::new(NodeId(1), "window");
    root.label = Some("Gate root".to_owned());
    root.children = children;
    let mut nodes = Vec::with_capacity(n as usize);
    nodes.push(root);
    for id in 2..=n {
        let mut b = NodeUpdate::new(NodeId(id), "button");
        b.label = Some(format!("B{id}"));
        b.states = STATE_FOCUSABLE;
        nodes.push(b);
    }
    TreeUpdate::new(Some(tree_info(true)), nodes)
}

fn incremental_update(ids: &[u64], tag: u64, focus: Option<u64>) -> TreeUpdate {
    let nodes: Vec<NodeUpdate> = ids
        .iter()
        .map(|&id| {
            let mut n = NodeUpdate::new(NodeId(id), "button");
            n.label = Some(format!("U{tag}-{id}"));
            n.states = STATE_FOCUSABLE;
            n
        })
        .collect();
    let mut u = TreeUpdate::new(None, nodes);
    u.focus = focus.map(NodeId);
    u
}

fn rss_kb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    None
}

fn hwm_kb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    None
}

#[ignore = "M19-4 gate measurement; run tests/harness/accesskit/run_gates.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_m19_4_c1_c2_local_query() {
    let harness = RegistrarHarness::channel(SourcePreference::Atspi);
    let ingress = harness.ingress.as_ref().expect("channel ingress");
    let producer = InProcessProducer::connect(ingress, verified_peer()).await;
    producer.hello(Some("Gate4"), Some("gtk4")).await;
    producer.update(&accesskit::form_update(Some(8))).await;
    let app = harness.wait_app(Duration::from_secs(5)).await;
    wait_until(Duration::from_secs(5), || {
        harness.state.counters().updates_applied >= 1 && harness.state.counters().nodes_live == 10
    })
    .await;

    let fetch_root = BackendOp::Fetch {
        node: NodeKey {
            app,
            local: LocalId(0),
        },
        want: PropMask::ALL,
    };
    let outcomes =
        c2_requests_are_answered(&harness.request_tx(app), || fetch_root.clone(), 200, 50).await;
    let errors = outcomes.iter().filter(|o| o.result.is_err()).count();
    let c2_p99_d = c2_p99(&outcomes);
    let times: Vec<Duration> = outcomes.iter().map(|o| o.elapsed).collect();
    let c2_max_d = times.iter().copied().max().unwrap_or(Duration::ZERO);
    let within_deadline_plus_5ms = times
        .iter()
        .all(|d| *d <= Duration::from_millis(50) + Duration::from_millis(5));

    let ch = app_channel(
        AppId {
            connector: ConnectorId(2),
            serial: 99,
        },
        IngressConfig::default(),
    );
    let events = storm(1, ch.port.app, 1000, 20_000);
    let push_p99 = c1_push_cost_p99(&ch.port, events.clone());
    let push_mean = c1_push_cost(&ch.port, events);
    emit(
        "4",
        &json!({
            "c1_push_p99_us": ms(push_p99) * 1000.0,
            "c1_push_mean_min_chunk_us": ms(push_mean) * 1000.0,
            "c2_requests": outcomes.len(),
            "c2_errors": errors,
            "c2_deadline_ms": 50,
            "c2_p99_ms": ms(c2_p99_d),
            "c2_max_ms": ms(c2_max_d),
            "c2_within_deadline_plus_5ms": within_deadline_plus_5ms,
            "local_query_p99_ms": ms(c2_p99_d),
            "counters": {
                "updates_applied": harness.state.counters().updates_applied,
                "nodes_live": harness.state.counters().nodes_live,
                "session_panics": harness.state.counters().session_panics,
            }
        }),
    );
    harness.stop().await;
}

#[ignore = "M19-5 gate measurement; run tests/harness/accesskit/run_gates.sh"]
#[test]
fn gate_m19_5_update_apply() {
    let limits = Limits::default();
    let full10k = big_tree(10_000);
    let json10k = encode_update(&full10k).expect("encode 10k");
    let decoded10k = decode_update(&json10k, &limits).expect("decode 10k");
    let mut apply10k = Vec::new();
    let mut total10k = Vec::new();
    for _ in 0..5 {
        let mut st = TreeState::new();
        let t = Instant::now();
        st.apply(&decoded10k, &limits).expect("apply 10k");
        apply10k.push(t.elapsed());
        let mut st2 = TreeState::new();
        let t = Instant::now();
        let d = decode_update(&json10k, &limits).expect("decode 10k");
        st2.apply(&d, &limits).expect("apply decoded 10k");
        total10k.push(t.elapsed());
    }

    let mut st = TreeState::new();
    st.apply(&decoded10k, &limits).expect("base tree");
    let changed: Vec<u64> = (2..202).collect();
    let inc = incremental_update(&changed, 1, None);
    let inc_json = encode_update(&inc).expect("encode incremental");
    let inc_decoded = decode_update(&inc_json, &limits).expect("decode incremental");
    let mut inc_apply = Vec::new();
    let mut inc_total = Vec::new();
    for _ in 0..100 {
        let t = Instant::now();
        st.apply(&inc_decoded, &limits).expect("incremental apply");
        inc_apply.push(t.elapsed());
        let t = Instant::now();
        let d = decode_update(&inc_json, &limits).expect("incremental decode");
        st.apply(&d, &limits).expect("incremental apply decoded");
        inc_total.push(t.elapsed());
    }

    let full20k = big_tree(20_000);
    let json20k = encode_update(&full20k).expect("encode 20k");
    let decoded20k = decode_update(&json20k, &limits).expect("decode 20k");
    let mut apply20k = Vec::new();
    let mut total20k = Vec::new();
    for _ in 0..3 {
        let mut st = TreeState::new();
        let t = Instant::now();
        st.apply(&decoded20k, &limits).expect("apply 20k");
        apply20k.push(t.elapsed());
        let mut st2 = TreeState::new();
        let t = Instant::now();
        let d = decode_update(&json20k, &limits).expect("decode 20k");
        st2.apply(&d, &limits).expect("apply decoded 20k");
        total20k.push(t.elapsed());
    }

    emit(
        "5",
        &json!({
            "reference_nodes": 10000,
            "full_20k_nodes": 20000,
            "json_bytes_10k": json10k.len(),
            "json_bytes_20k": json20k.len(),
            "incremental_changed": changed.len(),
            "full_10k_apply_ms_p99": p99_ms(apply10k.clone()),
            "full_10k_total_ms_p99": p99_ms(total10k.clone()),
            "full_10k_apply_ms_max": max_ms(&apply10k),
            "full_10k_total_ms_max": max_ms(&total10k),
            "incremental_apply_ms_p99": p99_ms(inc_apply.clone()),
            "incremental_total_ms_p99": p99_ms(inc_total.clone()),
            "incremental_apply_ms_max": max_ms(&inc_apply),
            "incremental_total_ms_max": max_ms(&inc_total),
            "full_20k_apply_ms_max": max_ms(&apply20k),
            "full_20k_total_ms_max": max_ms(&total20k),
            "full_20k_apply_ms_min": ms(apply20k.iter().copied().min().unwrap_or(Duration::ZERO)),
            "full_20k_total_ms_min": ms(total20k.iter().copied().min().unwrap_or(Duration::ZERO)),
        }),
    );
}

#[ignore = "M19-6 gate measurement; run tests/harness/accesskit/run_gates.sh"]
#[test]
fn gate_m19_6_memory() {
    let churn_secs: u64 = std::env::var("GORCA_AK_CHURN_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let limits = Limits::default();
    let before = rss_kb().unwrap_or(0);
    let u = big_tree(10_000);
    let mut state = TreeState::new();
    state.apply(&u, &limits).expect("10k tree");
    let app = AppId {
        connector: ConnectorId(2),
        serial: 1,
    };
    let root_key = NodeKey {
        app,
        local: state.local_of(TreeId(1), NodeId(1)).expect("root local"),
    };
    let child_keys: Vec<NodeKey> = (2..=10_000u64)
        .filter_map(|id| {
            state
                .local_of(TreeId(1), NodeId(id))
                .map(|local| NodeKey { app, local })
        })
        .collect();
    let children = ChildList::Known(child_keys.into_iter().collect());
    let mut snaps: Vec<Arc<gorca_model::NodeSnapshot>> = Vec::with_capacity(10_000);
    for id in 1..=10_000u64 {
        let local = state.local_of(TreeId(1), NodeId(id)).expect("local");
        let view = state.node(TreeId(1), NodeId(id)).expect("view");
        let key = NodeKey { app, local };
        let parent = if id == 1 { None } else { Some(root_key) };
        let child_list = if id == 1 {
            children.clone()
        } else {
            ChildList::Known(smallvec::SmallVec::new())
        };
        snaps.push(Arc::new(node_snapshot(
            key,
            parent,
            child_list,
            &view,
            Freshness::Fresh { at: Instant::now() },
        )));
    }
    let after = rss_kb().unwrap_or(0);
    let hwm = hwm_kb().unwrap_or(0);
    let delta_mib = (after.saturating_sub(before)) as f64 / 1024.0;

    let mut samples: Vec<u64> = Vec::new();
    let mut churn_iters = 0u64;
    let mut warmup_rss = after;
    let mut warmed = false;
    let churn_start = Instant::now();
    let changed: Vec<u64> = (2..202).collect();
    let mut tag = 0u64;
    if churn_secs > 0 {
        loop {
            let elapsed = churn_start.elapsed();
            if elapsed >= Duration::from_secs(churn_secs) {
                break;
            }
            tag += 1;
            let inc = incremental_update(&changed, tag, None);
            state.apply(&inc, &limits).expect("churn apply");
            for &id in &changed {
                let local = state.local_of(TreeId(1), NodeId(id)).expect("local");
                let view = state.node(TreeId(1), NodeId(id)).expect("view");
                let key = NodeKey { app, local };
                snaps[(id - 1) as usize] = Arc::new(node_snapshot(
                    key,
                    Some(root_key),
                    ChildList::Known(smallvec::SmallVec::new()),
                    &view,
                    Freshness::Fresh { at: Instant::now() },
                ));
            }
            if elapsed >= Duration::from_secs(1) && !warmed {
                warmup_rss = rss_kb().unwrap_or(after);
                warmed = true;
            }
            samples.push(rss_kb().unwrap_or(after));
            churn_iters += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let churn_elapsed_s = churn_start.elapsed().as_secs_f64();
    let end_rss = rss_kb().unwrap_or(after);
    let max_sample = samples.iter().copied().max().unwrap_or(end_rss);
    let min_sample = samples.iter().copied().min().unwrap_or(warmup_rss);
    let growth_mib = (max_sample.saturating_sub(warmup_rss)) as f64 / 1024.0;
    let drift_mib = (end_rss.saturating_sub(warmup_rss)) as f64 / 1024.0;
    emit(
        "6",
        &json!({
            "nodes": 10000,
            "snapshots": snaps.len(),
            "rss_before_kb": before,
            "rss_after_kb": after,
            "rss_delta_mib": delta_mib,
            "vmhwm_kb": hwm,
            "churn_secs": churn_secs,
            "churn_elapsed_s": churn_elapsed_s,
            "churn_iters": churn_iters,
            "churn_warmup_rss_kb": warmup_rss,
            "churn_end_rss_kb": end_rss,
            "churn_min_rss_kb": min_sample,
            "churn_max_rss_kb": max_sample,
            "churn_growth_mib": growth_mib,
            "churn_end_drift_mib": drift_mib,
            "nodes_live": state.node_count_total(),
        }),
    );
}

#[ignore = "M19-7 gate measurement; run tests/harness/accesskit/run_gates.sh"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_m19_7_storm() {
    let secs: u64 = std::env::var("GORCA_AK_STORM_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let harness = RegistrarHarness::channel(SourcePreference::Atspi);
    let ingress = harness.ingress.as_ref().expect("channel ingress").clone();
    let producer = InProcessProducer::connect(&ingress, verified_peer()).await;
    producer.hello(Some("Storm"), Some("gtk4")).await;
    let big_json: Value =
        serde_json::from_slice(&encode_update(&big_tree(10_000)).expect("encode big tree"))
            .expect("json big tree");
    producer.update(&big_json).await;
    let app1 = harness.wait_app(Duration::from_secs(10)).await;

    let producer2 =
        InProcessProducer::connect(&ingress, PeerIdentity::verified_process(5252, 88)).await;
    producer2.hello(Some("Other"), Some("gtk4")).await;
    producer2.update(&accesskit::form_update(None)).await;
    wait_until(Duration::from_secs(10), || harness.app_ids().len() == 2).await;
    let ids = harness.app_ids();
    let app2 = *ids.iter().find(|&&a| a != app1).expect("second app");
    assert_ne!(app1, app2);
    let app2_tx = harness.request_tx(app2);

    let total = 10_000 * secs;
    let fetch2 = BackendOp::Fetch {
        node: NodeKey {
            app: app2,
            local: LocalId(0),
        },
        want: PropMask::NAME,
    };
    // Idle baseline for the second app before the storm starts.
    let mut idle_times: Vec<Duration> = Vec::new();
    let mut idle_errors = 0u64;
    for n in 0..20u64 {
        let t = Instant::now();
        match request(
            &app2_tx,
            ReqId(1_000_000 + n),
            BudgetClass::Interactive,
            fetch2.clone(),
            Deadline::after(&Clock::System, Duration::from_millis(100)),
        )
        .await
        {
            Ok(_) => {}
            Err(_) => idle_errors += 1,
        }
        idle_times.push(t.elapsed());
    }
    let start = Instant::now();
    let mut max_send = Duration::ZERO;
    let mut focus_sent = 0u64;
    let mut other_times: Vec<Duration> = Vec::new();
    let mut other_errors = 0u64;
    for i in 0..total {
        if i % 1000 == 0 {
            let focus_node = if (i / 1000) % 2 == 0 { 2 } else { 3 };
            let (s2, s3) = if focus_node == 2 {
                (json!(["FOCUSABLE", "FOCUSED"]), json!(["FOCUSABLE"]))
            } else {
                (json!(["FOCUSABLE"]), json!(["FOCUSABLE", "FOCUSED"]))
            };
            let focus_update = json!({
                "nodes": [
                    {"id": 2, "role": "button", "label": "Focus A",
                     "states": s2, "children": []},
                    {"id": 3, "role": "button", "label": "Focus B",
                     "states": s3, "children": []}
                ],
                "focus": focus_node,
                "removed": []
            });
            let t = Instant::now();
            producer.update(&focus_update).await;
            max_send = max_send.max(t.elapsed());
            focus_sent += 1;

            let t = Instant::now();
            match request(
                &app2_tx,
                ReqId(i),
                BudgetClass::Interactive,
                fetch2.clone(),
                Deadline::after(&Clock::System, Duration::from_millis(100)),
            )
            .await
            {
                Ok(_) => {}
                Err(_) => other_errors += 1,
            }
            other_times.push(t.elapsed());
        }
        let update = json!({
            "nodes": [{"id": 10, "role": "button", "label": format!("Storm {}", i % 7),
                       "states": ["FOCUSABLE"], "children": []}],
            "removed": []
        });
        let t = Instant::now();
        producer.update(&update).await;
        max_send = max_send.max(t.elapsed());
        let due = start + Duration::from_micros(i * 100);
        let now = Instant::now();
        if due > now {
            tokio::time::sleep(due - now).await;
        }
    }
    let elapsed = start.elapsed();
    let expected = total + 2 + focus_sent;
    wait_until(Duration::from_secs(120), || {
        harness.state.counters().updates_applied >= expected
    })
    .await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let counters = harness.state.counters();
    let events = harness
        .apps
        .lock()
        .unwrap()
        .get(&app1)
        .map(accesskit_support::AppEntry::events)
        .unwrap_or_default();
    let ingress_stats = harness
        .apps
        .lock()
        .unwrap()
        .get(&app1)
        .map(accesskit_support::AppEntry::ingress_stats)
        .unwrap_or_default();
    let focus_events = events
        .iter()
        .filter(|e| matches!(e, gorca_model::NodeEvent::FocusChanged { .. }))
        .count() as u64;
    let prop_bits: u32 = events
        .iter()
        .filter_map(|e| match e {
            gorca_model::NodeEvent::PropertiesChanged { mask, .. } => {
                Some(mask.bits().count_ones())
            }
            _ => None,
        })
        .sum();
    let rate = total as f64 / elapsed.as_secs_f64();
    emit(
        "7",
        &json!({
            "producer_updates": total,
            "elapsed_s": elapsed.as_secs_f64(),
            "rate_updates_per_s": rate,
            "tree_nodes": 10000,
            "focus_sent": focus_sent,
            "focus_events_received": focus_events,
            "focus_lost": focus_sent.saturating_sub(focus_events),
            "events_total": events.len(),
            "property_mask_bits": prop_bits,
            "max_send_ms": ms(max_send),
            "other_app_requests": other_times.len(),
            "other_app_errors": other_errors,
            "other_app_p99_ms": p99_ms(other_times.clone()),
            "other_app_max_ms": max_ms(&other_times),
            "other_app_idle_requests": idle_times.len(),
            "other_app_idle_errors": idle_errors,
            "other_app_idle_p99_ms": p99_ms(idle_times.clone()),
            "other_app_idle_max_ms": max_ms(&idle_times),
            "other_app_p99_delta_ms": p99_ms(other_times.clone()) - p99_ms(idle_times),
            "ingress_pushed": ingress_stats.pushed,
            "ingress_coalesced": ingress_stats.coalesced,
            "ingress_dirtied": ingress_stats.dirtied,
            "ingress_announcements_dropped": ingress_stats.announcements_dropped,
            "ingress_focus_sequence": ingress_stats.focus_sequence,
            "ingress_flooded": ingress_stats.flooded,
            "updates_applied": counters.updates_applied,
            "updates_invalid": counters.updates_invalid,
            "protocol_errors": counters.protocol_errors,
            "updates_dropped_stale": counters.updates_dropped_stale,
            "stale_reads": counters.stale_reads,
            "snapshot_retries": counters.snapshot_retries,
            "session_panics": counters.session_panics,
            "nodes_live": counters.nodes_live,
        }),
    );
    let _ = app1;
    harness.stop().await;
}
