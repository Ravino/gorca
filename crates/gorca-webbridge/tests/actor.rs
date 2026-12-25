// SPDX-License-Identifier: GPL-3.0-or-later
//! Fake-extension tests of the daemon bridge actor: protocol handshake, consent, deadlines,
//! queue bounds, single-in-flight dispatch, rate limits, disconnect/reconnect and counters.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::time::Duration;

use gorca_doc_source_api::{
    ActivateIntent, ActivationBridge, BridgeActivate, BridgeAncestor, BridgeDescriptor,
    BridgeError, BridgeErrorCode, BridgePhase, BridgeReply, BridgeState,
};
use gorca_rt::CancellationToken;
use gorca_webbridge::protocol::{
    CHROMIUM_EXT_ID, FIREFOX_EXT_ID, MAX_FRAME, read_frame_async, write_frame_async,
};
use gorca_webbridge::{Bridge, BridgeConfig, BridgeHandle};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::task::JoinHandle;

const HANDLE: &str = "h_0123456789abcdef0123456789abcdef";
const ORIGIN: &str = "https://web.telegram.org";

fn config(dir: &std::path::Path) -> BridgeConfig {
    let mut c = BridgeConfig::new(dir.join("gorca/webbridge.sock"));
    c.enabled = true;
    c.allow_same_uid = true;
    c.name_salt = Some("test-salt".to_owned());
    c
}

struct Rig {
    handle: BridgeHandle,
    token: CancellationToken,
    task: JoinHandle<Result<(), BridgeErrorCode>>,
    path: PathBuf,
}

impl Rig {
    fn start(cfg: BridgeConfig) -> Self {
        let path = cfg.socket_path.clone();
        let (handle, actor) = Bridge::bind(cfg).unwrap();
        let token = CancellationToken::new();
        let child = token.child_token();
        let task = tokio::spawn(actor.run(child));
        Self {
            handle,
            token,
            task,
            path,
        }
    }
    async fn stop(self) {
        self.token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

fn hello_msg(proto: u32, origin: &str) -> Value {
    json!({
        "v": 1, "type": "hello", "proto": proto,
        "extension_id": FIREFOX_EXT_ID, "browser": "firefox", "version": "0.2.0",
        "private": false, "origins": [format!("{origin}/*")]
    })
}

async fn read_msg(s: &mut UnixStream, secs: u64) -> Option<Value> {
    match tokio::time::timeout(Duration::from_secs(secs), read_frame_async(s, MAX_FRAME)).await {
        Ok(Ok(v)) => v,
        Ok(Err(_)) => None,
        Err(e) => panic!("timed out waiting for a bridge frame: {e:?}"),
    }
}

async fn read_expect(s: &mut UnixStream, ty: &str) -> Value {
    let v = read_msg(s, 2).await.expect("frame");
    assert_eq!(v.get("type").and_then(Value::as_str), Some(ty), "{v}");
    v
}

async fn no_frame(s: &mut UnixStream) {
    match tokio::time::timeout(Duration::from_millis(60), read_frame_async(s, MAX_FRAME)).await {
        Err(_) | Ok(Ok(None)) => {}
        Ok(Ok(Some(v))) => panic!("unexpected frame: {v}"),
        Ok(Err(e)) => panic!("unexpected read error: {e:?}"),
    }
}

async fn send(s: &mut UnixStream, msg: &Value) {
    write_frame_async(s, msg).await.unwrap();
}

async fn connect(path: &PathBuf) -> UnixStream {
    let end = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match UnixStream::connect(path).await {
            Ok(s) => return s,
            Err(e) if tokio::time::Instant::now() < end => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(e) => panic!("connect: {e}"),
        }
    }
}

async fn hello_ok(s: &mut UnixStream, origin: &str) -> Value {
    send(s, &hello_msg(1, origin)).await;
    let ack = read_expect(s, "hello_ack").await;
    assert_eq!(ack["ok"], true, "{ack}");
    assert_eq!(ack["name_salt"], "test-salt");
    ack
}

async fn hello_as(s: &mut UnixStream, ext: &str, browser: &str, origin: &str) -> Value {
    let mut msg = hello_msg(1, origin);
    msg["extension_id"] = json!(ext);
    msg["browser"] = json!(browser);
    send(s, &msg).await;
    let ack = read_expect(s, "hello_ack").await;
    assert_eq!(ack["ok"], true, "{ack}");
    ack
}

async fn wait_origins(handle: &BridgeHandle, want: &[String]) {
    let end = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if handle.snapshot().await.is_some_and(|s| s.origins == want) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < end,
            "permissions update not applied: {:?}",
            handle.snapshot().await
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_state(handle: &BridgeHandle, want: BridgeState) {
    let end = tokio::time::Instant::now() + Duration::from_secs(1);
    while handle.bridge_state() != want && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(handle.bridge_state(), want);
}

fn req_for(
    intent: ActivateIntent,
    origin: &str,
    deadline_ms: u16,
    browser: Option<&str>,
) -> BridgeActivate {
    BridgeActivate {
        origin: origin.into(),
        browser: browser.map(Into::into),
        descriptor: BridgeDescriptor {
            tag: "button".into(),
            id: "send".into(),
            classes: vec!["btn".into()].into_iter().collect(),
            role: "button".into(),
            ancestors: vec![BridgeAncestor {
                tag: "div".into(),
                id: "compose".into(),
                classes: vec!["input".into()].into_iter().collect(),
            }]
            .into_iter()
            .collect(),
            sibling_index: 1,
            name_hash: "a".repeat(64).into(),
        },
        intent,
        deadline_ms,
    }
}

fn spawn_activate(
    handle: &BridgeHandle,
    intent: ActivateIntent,
    origin: &str,
    deadline_ms: u16,
) -> JoinHandle<Result<BridgeReply, BridgeError>> {
    spawn_activate_for(handle, intent, origin, deadline_ms, None)
}

fn spawn_activate_for(
    handle: &BridgeHandle,
    intent: ActivateIntent,
    origin: &str,
    deadline_ms: u16,
    browser: Option<&str>,
) -> JoinHandle<Result<BridgeReply, BridgeError>> {
    let h = handle.clone();
    let req = req_for(intent, origin, deadline_ms, browser);
    tokio::spawn(async move { ActivationBridge::activate(&h, req).await })
}

async fn reply_resolve(s: &mut UnixStream, id: u64, handle: &str) {
    send(
        s,
        &json!({
            "v": 1, "type": "resolved", "id": id, "ok": true, "handle": handle,
            "rect": {"x": 10.0, "y": 20.0, "width": 30.0, "height": 18.0},
            "flags": {"visible": true, "onScreen": true, "hitTest": true},
            "state": {"checked": null, "ariaExpanded": "false", "activeElement": "none"}
        }),
    )
    .await;
}

async fn reply_resolve_err(s: &mut UnixStream, id: u64, code: &str) {
    send(
        s,
        &json!({"v": 1, "type": "resolved", "id": id, "ok": false, "error": code}),
    )
    .await;
}

async fn reply_dispatch(s: &mut UnixStream, id: u64, delivered: bool, cancelled: bool) {
    send(
        s,
        &json!({
            "v": 1, "type": "dispatched", "id": id, "ok": true,
            "delivered": delivered, "cancelled": cancelled, "focused": false,
            "state": {"activeElement": "self"}
        }),
    )
    .await;
}

async fn reply_dispatch_err(s: &mut UnixStream, id: u64, code: &str) {
    send(
        s,
        &json!({"v": 1, "type": "dispatched", "id": id, "ok": false, "error": code}),
    )
    .await;
}

async fn complete_one(s: &mut UnixStream, handle: &str, want_recipe: &str) -> (u64, u64) {
    let resolve = read_expect(s, "resolve").await;
    let rid = resolve["id"].as_u64().unwrap();
    assert_eq!(resolve["origin"], ORIGIN);
    assert_eq!(resolve["descriptor"]["tag"], "button");
    assert_eq!(resolve["descriptor"]["id"], "send");
    assert!(resolve["descriptor"].get("text").is_none());
    reply_resolve(s, rid, handle).await;
    let dispatch = read_expect(s, "dispatch").await;
    let did = dispatch["id"].as_u64().unwrap();
    assert_eq!(dispatch["handle"], handle);
    assert_eq!(dispatch["recipe"], want_recipe);
    assert_ne!(did, rid);
    reply_dispatch(s, did, true, false).await;
    let release = read_expect(s, "release").await;
    assert_eq!(release["handle"], handle);
    let lid = release["id"].as_u64().unwrap();
    send(
        s,
        &json!({"v": 1, "type": "released", "id": lid, "ok": true}),
    )
    .await;
    (rid, did)
}

#[tokio::test]
async fn disabled_bridge_accepts_hello_but_dispatches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.enabled = false;
    let rig = Rig::start(cfg);
    let meta = std::fs::metadata(&rig.path).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777,
        0o600
    );
    let mut s = connect(&rig.path).await;
    let ack = hello_ok(&mut s, ORIGIN).await;
    assert_eq!(ack["enabled"], false);
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(e.code, BridgeErrorCode::NotEnabled);
    assert_eq!(e.phase, BridgePhase::PreDispatch);
    assert!(e.allows_pointer_fallback());
    no_frame(&mut s).await;
    let snap = rig.handle.snapshot().await.unwrap();
    assert!(!snap.enabled);
    assert_eq!(snap.state, BridgeState::Ready { proto: 1 });
    assert_eq!(snap.origins, vec![format!("{ORIGIN}/*")]);
    assert_eq!(rig.handle.counters().refused.get("NotEnabled"), Some(&1));
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn handshake_rejects_wrong_version_identity_and_private_context() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let cases: [(&str, Value, &str); 4] = [
        ("version", hello_msg(2, ORIGIN), "VersionMismatch"),
        (
            "extension",
            json!({"v":1,"type":"hello","proto":1,"extension_id":"evil@ext","browser":"firefox",
                   "version":"1","private":false,"origins":[]}),
            "Forbidden",
        ),
        (
            "browser",
            json!({"v":1,"type":"hello","proto":1,"extension_id":CHROMIUM_EXT_ID,"browser":"epiphany",
                   "version":"1","private":false,"origins":[]}),
            "Forbidden",
        ),
        (
            "private",
            json!({"v":1,"type":"hello","proto":1,"extension_id":CHROMIUM_EXT_ID,"browser":"chromium",
                   "version":"1","private":true,"origins":[]}),
            "Private",
        ),
    ];
    for (name, msg, want) in cases {
        let mut s = connect(&rig.path).await;
        send(&mut s, &msg).await;
        let ack = read_expect(&mut s, "hello_ack").await;
        assert_eq!(ack["ok"], false, "{name}: {ack}");
        assert_eq!(ack["error"], want, "{name}");
        let end = read_msg(&mut s, 2).await;
        assert!(end.is_none(), "{name}: stream should close, got {end:?}");
        let snap = rig.handle.snapshot().await.unwrap();
        assert_eq!(snap.state, BridgeState::Denied, "{name}");
    }
    let c = rig.handle.counters();
    assert_eq!(c.refused.get("VersionMismatch"), Some(&1));
    assert_eq!(c.refused.get("Forbidden"), Some(&2));
    assert_eq!(c.refused.get("Private"), Some(&1));
    assert_eq!(c.hello_ok, 0);
    rig.stop().await;
}

#[tokio::test]
async fn activation_runs_resolve_dispatch_release_with_the_intent_recipe() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let handle = rig.handle.clone();
    let task = spawn_activate(&handle, ActivateIntent::ContextMenu, ORIGIN, 150);
    let (rid, did) = complete_one(&mut s, HANDLE, "context_menu").await;
    let reply = task.await.unwrap().unwrap();
    assert_eq!(
        reply,
        BridgeReply {
            delivered: true,
            cancelled: false,
            focused: false
        }
    );
    let task = spawn_activate(&handle, ActivateIntent::Toggle, ORIGIN, 150);
    let (rid2, did2) = complete_one(&mut s, HANDLE, "toggle").await;
    assert!(rid2 > did && did2 > rid2, "{rid} {did} {rid2} {did2}");
    assert!(task.await.unwrap().unwrap().delivered);
    let snap = rig.handle.snapshot().await.unwrap();
    assert_eq!(snap.extension_id.as_deref(), Some(FIREFOX_EXT_ID));
    assert_eq!(snap.browser.as_deref(), Some("firefox"));
    assert_eq!(snap.version.as_deref(), Some("0.2.0"));
    assert_eq!(snap.origins, vec![format!("{ORIGIN}/*")]);
    let c = rig.handle.counters();
    assert_eq!(c.hello_ok, 1);
    assert_eq!(c.activations.get("dispatch"), Some(&2));
    assert!(c.frames_in >= 5, "{c:?}");
    assert!(c.frames_out >= 7, "{c:?}");
    assert_eq!(
        ActivationBridge::name_hash(&handle, "Hello"),
        Some(gorca_webbridge::protocol::name_hash("test-salt", "Hello").into())
    );
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn origin_consent_and_permission_updates_are_checked_before_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, "https://other.test").await;
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Denied, BridgePhase::PreDispatch)
    );
    assert!(e.allows_pointer_fallback());
    no_frame(&mut s).await;
    assert_eq!(rig.handle.counters().refused.get("Denied"), Some(&1));
    send(
        &mut s,
        &json!({"v": 1, "type": "permissions", "origins": [format!("{ORIGIN}/*")]}),
    )
    .await;
    wait_origins(&rig.handle, &[format!("{ORIGIN}/*")]).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let _ = complete_one(&mut s, HANDLE, "click").await;
    assert!(task.await.unwrap().unwrap().delivered);
    send(
        &mut s,
        &json!({"v": 1, "type": "permissions", "origins": []}),
    )
    .await;
    wait_origins(&rig.handle, &[]).await;
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(e.code, BridgeErrorCode::Denied);
    no_frame(&mut s).await;
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn pre_dispatch_errors_allow_fallback_but_post_dispatch_and_secret_never_do() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let resolve = read_expect(&mut s, "resolve").await;
    reply_resolve_err(&mut s, resolve["id"].as_u64().unwrap(), "NotFound").await;
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::NotFound, BridgePhase::PreDispatch)
    );
    assert!(e.allows_pointer_fallback());
    no_frame(&mut s).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let resolve = read_expect(&mut s, "resolve").await;
    reply_resolve_err(&mut s, resolve["id"].as_u64().unwrap(), "Secret").await;
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Secret, BridgePhase::PreDispatch)
    );
    assert!(!e.allows_pointer_fallback());
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let resolve = read_expect(&mut s, "resolve").await;
    reply_resolve(&mut s, resolve["id"].as_u64().unwrap(), HANDLE).await;
    let dispatch = read_expect(&mut s, "dispatch").await;
    reply_dispatch_err(&mut s, dispatch["id"].as_u64().unwrap(), "Covered").await;
    let release = read_expect(&mut s, "release").await;
    assert_eq!(release["handle"], HANDLE);
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Covered, BridgePhase::Dispatched)
    );
    assert!(!e.allows_pointer_fallback());
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn dispatcher_reports_delivered_false_without_claiming_success() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Toggle, ORIGIN, 150);
    let resolve = read_expect(&mut s, "resolve").await;
    reply_resolve(&mut s, resolve["id"].as_u64().unwrap(), HANDLE).await;
    let dispatch = read_expect(&mut s, "dispatch").await;
    reply_dispatch(&mut s, dispatch["id"].as_u64().unwrap(), false, true).await;
    let release = read_expect(&mut s, "release").await;
    assert_eq!(release["handle"], HANDLE);
    let reply = task.await.unwrap().unwrap();
    assert!(!reply.delivered);
    assert!(reply.cancelled);
    assert_eq!(rig.handle.counters().activations.get("no_effect"), Some(&1));
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn resolve_and_dispatch_timeouts_have_distinct_phases_and_late_replies_are_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 20);
    let resolve = read_expect(&mut s, "resolve").await;
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Timeout, BridgePhase::PreDispatch)
    );
    assert!(e.allows_pointer_fallback());
    reply_resolve(&mut s, resolve["id"].as_u64().unwrap(), HANDLE).await;
    no_frame(&mut s).await;
    assert_eq!(rig.handle.counters().late_replies, 1);
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 25);
    let resolve = read_expect(&mut s, "resolve").await;
    reply_resolve(&mut s, resolve["id"].as_u64().unwrap(), HANDLE).await;
    let dispatch = read_expect(&mut s, "dispatch").await;
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Timeout, BridgePhase::Dispatched)
    );
    assert!(!e.allows_pointer_fallback());
    let release = read_expect(&mut s, "release").await;
    assert_eq!(release["handle"], HANDLE);
    reply_dispatch(&mut s, dispatch["id"].as_u64().unwrap(), true, false).await;
    let c = rig.handle.counters();
    assert!(c.timeouts >= 2, "{c:?}");
    assert_eq!(c.late_replies, 1);
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn pending_queue_bound_and_rate_limit_return_busy_and_rate_limited() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.max_pending = 1;
    cfg.rate = 0.0;
    cfg.burst = 1;
    let rig = Rig::start(cfg);
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 1000);
    let resolve = read_expect(&mut s, "resolve").await;
    let rid = resolve["id"].as_u64().unwrap();
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 1000)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::Busy, BridgePhase::PreDispatch)
    );
    assert!(e.allows_pointer_fallback());
    no_frame(&mut s).await;
    reply_resolve(&mut s, rid, HANDLE).await;
    let dispatch = read_expect(&mut s, "dispatch").await;
    reply_dispatch(&mut s, dispatch["id"].as_u64().unwrap(), true, false).await;
    let release = read_expect(&mut s, "release").await;
    send(
        &mut s,
        &json!({"v":1,"type":"released","id":release["id"].as_u64().unwrap(),"ok":true}),
    )
    .await;
    assert!(task.await.unwrap().unwrap().delivered);
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::RateLimited, BridgePhase::PreDispatch)
    );
    assert!(e.allows_pointer_fallback());
    no_frame(&mut s).await;
    let c = rig.handle.counters();
    assert_eq!(c.rate_limited, 1);
    assert_eq!(c.refused.get("Busy"), Some(&1));
    assert_eq!(c.refused.get("RateLimited"), Some(&1));
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn only_one_dispatch_is_in_flight_and_the_second_resolve_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let a = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 1000);
    let b = spawn_activate(&rig.handle, ActivateIntent::Toggle, ORIGIN, 1000);
    let r1 = read_expect(&mut s, "resolve").await;
    let r2 = read_expect(&mut s, "resolve").await;
    let (ra, rb) = (r1["id"].as_u64().unwrap(), r2["id"].as_u64().unwrap());
    reply_resolve(&mut s, ra, HANDLE).await;
    let dispatch = read_expect(&mut s, "dispatch").await;
    assert_ne!(dispatch["id"].as_u64().unwrap(), ra);
    reply_resolve(&mut s, rb, HANDLE).await;
    let release = read_expect(&mut s, "release").await;
    assert_eq!(release["handle"], HANDLE);
    let mut busy = false;
    let end = tokio::time::Instant::now() + Duration::from_secs(2);
    while !busy && tokio::time::Instant::now() < end {
        if b.is_finished() {
            busy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(busy, "second resolve must finish as Busy");
    assert!(!a.is_finished(), "first dispatch is still in flight");
    reply_dispatch(&mut s, dispatch["id"].as_u64().unwrap(), true, false).await;
    let release_a = read_expect(&mut s, "release").await;
    send(
        &mut s,
        &json!({"v":1,"type":"released","id":release_a["id"].as_u64().unwrap(),"ok":true}),
    )
    .await;
    let rb_res = b.await.unwrap().unwrap_err();
    assert_eq!(rb_res.code, BridgeErrorCode::Busy);
    assert_eq!(rb_res.phase, BridgePhase::PreDispatch);
    assert!(a.await.unwrap().unwrap().delivered);
    drop(s);
    rig.stop().await;
}

#[tokio::test]
async fn disconnect_fails_pending_marks_stale_and_a_new_connection_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 1000);
    let _resolve = read_expect(&mut s, "resolve").await;
    drop(s);
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(e.code, BridgeErrorCode::Disconnected);
    assert_eq!(e.phase, BridgePhase::PreDispatch);
    assert!(e.allows_pointer_fallback());
    wait_state(&rig.handle, BridgeState::Stale).await;
    let snap = rig.handle.snapshot().await.unwrap();
    assert_eq!(snap.state, BridgeState::Stale);
    assert!(snap.extension_id.is_none());
    assert_eq!(rig.handle.counters().disconnects, 1);
    let r = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150)
        .await
        .unwrap();
    let e = r.unwrap_err();
    assert_eq!(
        (e.code, e.phase),
        (BridgeErrorCode::NotReady, BridgePhase::PreDispatch)
    );
    let mut s2 = connect(&rig.path).await;
    hello_ok(&mut s2, ORIGIN).await;
    assert_eq!(rig.handle.bridge_state(), BridgeState::Ready { proto: 1 });
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let _ = complete_one(&mut s2, HANDLE, "click").await;
    assert!(task.await.unwrap().unwrap().delivered);
    drop(s2);
    rig.stop().await;
}

#[tokio::test]
async fn coexisting_browsers_route_by_hint_and_keep_pending_requests() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut ff = connect(&rig.path).await;
    hello_as(&mut ff, FIREFOX_EXT_ID, "firefox", ORIGIN).await;
    // A Firefox request in flight must survive a Chromium connection; nothing is evicted.
    let pending_ff = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Primary,
        ORIGIN,
        1000,
        Some("firefox"),
    );
    let resolve_ff = read_expect(&mut ff, "resolve").await;
    let mut chromium = connect(&rig.path).await;
    hello_as(&mut chromium, CHROMIUM_EXT_ID, "chromium", ORIGIN).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !pending_ff.is_finished(),
        "accepted client must not fail existing work"
    );
    // A Chromium-hinted request routes only to the Chromium connection.
    let task_chromium = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Toggle,
        ORIGIN,
        150,
        Some("chromium"),
    );
    let _ = complete_one(&mut chromium, HANDLE, "toggle").await;
    assert!(task_chromium.await.unwrap().unwrap().delivered);
    no_frame(&mut ff).await;
    // The pending Firefox request is still completable on the Firefox connection.
    reply_resolve(&mut ff, resolve_ff["id"].as_u64().unwrap(), HANDLE).await;
    let dispatch = read_expect(&mut ff, "dispatch").await;
    reply_dispatch(&mut ff, dispatch["id"].as_u64().unwrap(), true, false).await;
    let release = read_expect(&mut ff, "release").await;
    send(
        &mut ff,
        &json!({"v":1,"type":"released","id":release["id"].as_u64().unwrap(),"ok":true}),
    )
    .await;
    assert!(pending_ff.await.unwrap().unwrap().delivered);
    // Another Firefox request alternates back to the Firefox client.
    let task_ff = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Primary,
        ORIGIN,
        150,
        Some("firefox"),
    );
    let _ = complete_one(&mut ff, HANDLE, "click").await;
    assert!(task_ff.await.unwrap().unwrap().delivered);
    no_frame(&mut chromium).await;
    let snap = rig.handle.snapshot().await.unwrap();
    assert_eq!(snap.browser.as_deref(), Some("chromium"));
    let c = rig.handle.counters();
    assert_eq!(c.connections, 2);
    assert_eq!(c.hello_ok, 2);
    drop(ff);
    drop(chromium);
    rig.stop().await;
}

#[tokio::test]
async fn disconnect_fails_only_its_own_pending_and_reconnect_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut ff = connect(&rig.path).await;
    hello_as(&mut ff, FIREFOX_EXT_ID, "firefox", ORIGIN).await;
    let mut chromium = connect(&rig.path).await;
    hello_as(&mut chromium, CHROMIUM_EXT_ID, "chromium", ORIGIN).await;
    let task_ff = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Primary,
        ORIGIN,
        1000,
        Some("firefox"),
    );
    let resolve_ff = read_expect(&mut ff, "resolve").await;
    let task_chromium = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Primary,
        ORIGIN,
        1000,
        Some("chromium"),
    );
    let _resolve_chromium = read_expect(&mut chromium, "resolve").await;
    drop(chromium);
    let e = task_chromium.await.unwrap().unwrap_err();
    assert_eq!(e.code, BridgeErrorCode::Disconnected);
    assert_eq!(e.phase, BridgePhase::PreDispatch);
    assert!(
        !task_ff.is_finished(),
        "other client's pending work stays alive"
    );
    assert_eq!(rig.handle.bridge_state(), BridgeState::Ready { proto: 1 });
    assert_eq!(
        rig.handle.snapshot().await.unwrap().browser.as_deref(),
        Some("firefox")
    );
    // The Firefox pending request completes even after Chromium dropped.
    reply_resolve(&mut ff, resolve_ff["id"].as_u64().unwrap(), HANDLE).await;
    let dispatch = read_expect(&mut ff, "dispatch").await;
    reply_dispatch(&mut ff, dispatch["id"].as_u64().unwrap(), true, false).await;
    let release = read_expect(&mut ff, "release").await;
    send(
        &mut ff,
        &json!({"v":1,"type":"released","id":release["id"].as_u64().unwrap(),"ok":true}),
    )
    .await;
    assert!(task_ff.await.unwrap().unwrap().delivered);
    // A Chromium reconnect takes over Chromium-hinted traffic without disturbing Firefox.
    let mut chromium2 = connect(&rig.path).await;
    hello_as(&mut chromium2, CHROMIUM_EXT_ID, "chromium", ORIGIN).await;
    let task = spawn_activate_for(
        &rig.handle,
        ActivateIntent::Primary,
        ORIGIN,
        150,
        Some("chromium"),
    );
    let _ = complete_one(&mut chromium2, HANDLE, "click").await;
    assert!(task.await.unwrap().unwrap().delivered);
    drop(ff);
    drop(chromium2);
    rig.stop().await;
}

#[tokio::test]
async fn connection_bound_refuses_excess_clients_without_disturbing_ready_ones() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.max_connections = 1;
    let rig = Rig::start(cfg);
    let mut first = connect(&rig.path).await;
    hello_ok(&mut first, ORIGIN).await;
    let mut second = connect(&rig.path).await;
    let end = read_msg(&mut second, 2).await;
    assert!(
        end.is_none(),
        "excess connection is closed before handshake"
    );
    assert_eq!(rig.handle.counters().refused.get("Forbidden"), Some(&1));
    assert_eq!(rig.handle.bridge_state(), BridgeState::Ready { proto: 1 });
    let task = spawn_activate(&rig.handle, ActivateIntent::Primary, ORIGIN, 150);
    let _ = complete_one(&mut first, HANDLE, "click").await;
    assert!(task.await.unwrap().unwrap().delivered);
    drop(first);
    rig.stop().await;
}

#[tokio::test]
async fn malformed_frames_get_an_error_frame_and_close_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    s.write_all(&u32::try_from(MAX_FRAME + 1).unwrap().to_le_bytes())
        .await
        .unwrap();
    let err = read_expect(&mut s, "error").await;
    assert_eq!(err["error"], "FrameTooLarge");
    let end = read_msg(&mut s, 2).await;
    assert!(end.is_none());
    wait_state(&rig.handle, BridgeState::Stale).await;
    assert_eq!(rig.handle.counters().malformed, 1);
    let mut s2 = connect(&rig.path).await;
    send(&mut s2, &json!({"v":1,"type":"ping","id":1})).await;
    let err = read_expect(&mut s2, "error").await;
    assert_eq!(err["error"], "Malformed");
    wait_state(&rig.handle, BridgeState::Stale).await;
    rig.stop().await;
}

#[tokio::test]
async fn ping_and_snapshot_are_bounded_and_carry_no_content() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::start(config(dir.path()));
    let mut s = connect(&rig.path).await;
    hello_ok(&mut s, ORIGIN).await;
    let h = rig.handle.clone();
    let ping = tokio::spawn(async move { h.ping(100).await });
    let frame = read_expect(&mut s, "ping").await;
    send(
        &mut s,
        &json!({"v": 1, "type": "pong", "id": frame["id"].as_u64().unwrap(), "ok": true}),
    )
    .await;
    ping.await.unwrap().unwrap();
    assert!(rig.handle.ping(0).await.is_err());
    assert!(rig.handle.ping(2000).await.is_err());
    let snap = rig.handle.snapshot().await.unwrap();
    assert_eq!(snap.proto, 1);
    assert_eq!(snap.socket, rig.path);
    let json = snap.counters.to_json();
    assert!(json.get("frames_in").is_some());
    assert!(json.get("hostnames").is_none());
    drop(s);
    let path = rig.path.clone();
    rig.stop().await;
    assert!(!path.exists(), "socket is removed on shutdown");
}
