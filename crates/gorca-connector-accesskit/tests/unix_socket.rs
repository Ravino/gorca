// SPDX-License-Identifier: GPL-3.0-or-later
//! AF_UNIX transport behavior against a private temporary socket (same-uid peers only).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::assertions_on_constants,
    clippy::single_range_in_vec_init,
    clippy::cast_possible_truncation,
    clippy::manual_let_else,
    clippy::items_after_statements,
    clippy::unused_async
)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use gorca_connector_accesskit::protocol::{
    FrameKind, HEADER_LEN, MAGIC, WIRE_VERSION, encode_close_frame, encode_frame,
    encode_hello_frame, encode_update,
};
use gorca_connector_accesskit::{ActionFrame, Close, Hello};
use gorca_connector_api::{ActionReq, BackendOp, BackendReply};
use gorca_model::{LocalId, NodeKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A tiny test producer that connects itself so SO_PEERCRED sees the child pid.
const CHILD_PRODUCER: &str = r#"
import json, socket, struct, sys
path, out = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
def send(kind, obj):
    body = json.dumps(obj, separators=(',', ':')).encode()
    s.sendall(b'GAK1' + struct.pack('<HBBI', 1, kind, 0, len(body)) + body)
send(1, {"protocol": 1, "app_name": "Kid", "toolkit": "gtk4"})
send(2, {"tree": {"id": 1, "root": 1, "app_name": "Kid", "toolkit": "gtk4", "full": True},
         "nodes": [{"id": 1, "role": "window", "label": "Kid", "children": [2]},
                   {"id": 2, "role": "button", "label": "Go", "actions": ["click"]}],
         "focus": 2})
hdr = b''
while len(hdr) < 12:
    c = s.recv(12 - len(hdr))
    if not c: sys.exit(2)
    hdr += c
magic, ver, kind, flags, n = struct.unpack('<4sHBBI', hdr)
body = b''
while len(body) < n:
    c = s.recv(n - len(body))
    if not c: sys.exit(3)
    body += c
with open(out, 'w') as f:
    json.dump({"magic": magic.decode(), "version": ver, "kind": kind, "flags": flags,
               "action": json.loads(body)}, f)
s.close()
"#;

struct ChildProc {
    child: Child,
}

impl ChildProc {
    fn spawn(socket: &std::path::Path, out: &std::path::Path) -> ChildProc {
        let child = Command::new("/usr/bin/python3")
            .arg("-I")
            .arg("-c")
            .arg(CHILD_PRODUCER)
            .arg(socket)
            .arg(out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child producer");
        ChildProc { child }
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    async fn wait_exit(&mut self, timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.child.try_wait().expect("try_wait").is_some() {
                return true;
            }
            if start.elapsed() >= timeout {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for ChildProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn sample_update() -> gorca_sem_accesskit::TreeUpdate {
    use gorca_sem_accesskit::{NodeId, NodeUpdate, TreeId, TreeInfo, TreeUpdate};
    let mut root = NodeUpdate::new(NodeId(1), "window");
    root.label = Some("Demo".into());
    root.children = vec![NodeId(2)];
    let mut button = NodeUpdate::new(NodeId(2), "button");
    button.label = Some("Close".into());
    button.actions = vec!["click".into(), "focus".into()];
    let mut u = TreeUpdate::new(
        Some(TreeInfo {
            id: TreeId(1),
            root: NodeId(1),
            app_name: Some("Demo".into()),
            toolkit: Some("gtk4".into()),
            window: None,
            scale: Some(1.0),
            full: true,
        }),
        vec![root, button],
    );
    u.focus = Some(NodeId(2));
    u
}

fn hello_payload() -> Vec<u8> {
    encode_hello_frame(&Hello::new(Some("Demo"), Some("gtk4"))).unwrap()
}

fn update_frame(update: &gorca_sem_accesskit::TreeUpdate) -> Vec<u8> {
    let payload = encode_update(update).unwrap();
    encode_frame(FrameKind::Update, &payload).unwrap()
}

async fn connect_retry(path: &std::path::Path) -> tokio::net::UnixStream {
    let start = Instant::now();
    loop {
        if let Ok(s) = tokio::net::UnixStream::connect(path).await {
            return s;
        }
        assert!(start.elapsed() < Duration::from_secs(2), "socket not ready");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn read_action(stream: &mut tokio::net::UnixStream) -> ActionFrame {
    let mut header = [0u8; HEADER_LEN];
    tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut header))
        .await
        .expect("action header deadline")
        .expect("action header");
    assert_eq!(&header[0..4], MAGIC);
    assert_eq!(u16::from_le_bytes([header[4], header[5]]), WIRE_VERSION);
    assert_eq!(header[6], FrameKind::Action as u8);
    assert_eq!(header[7], 0);
    let len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    let mut body = vec![0u8; len];
    tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut body))
        .await
        .expect("action body deadline")
        .expect("action body");
    let v: serde_json::Value = serde_json::from_slice(&body).expect("action json");
    ActionFrame {
        tree: v["tree"].as_u64().expect("tree"),
        node: v["node"].as_u64().expect("node"),
        action: v["action"].as_str().expect("action").to_owned(),
        text: v
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        range: v
            .get("range")
            .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32)),
    }
}

async fn wait_counter<F>(h: &Harness, timeout: Duration, mut done: F)
where
    F: FnMut(&gorca_connector_accesskit::AccessKitCountersSnapshot) -> bool,
{
    let start = Instant::now();
    loop {
        if done(&h.state.counters()) {
            return;
        }
        assert!(
            start.elapsed() < timeout,
            "counter not reached: {:?}",
            h.state.counters()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn unix_accepts_same_uid_producer_verifies_peer_pid_and_round_trips_actions() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("run");
    let socket = run_dir.join("ak.sock");
    let out = dir.path().join("action.json");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    // Parent directory 0700, socket 0600 (same-uid-only access).
    let dir_mode = std::fs::metadata(&run_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let sock_mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600);

    let mut child = ChildProc::spawn(&socket, &out);
    let child_pid = child.id();
    let app = {
        let start = Instant::now();
        loop {
            let ids = h.app_ids();
            if let Some(app) = ids.first() {
                break *app;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "child app not announced"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let (info, _) = h.wait_appeared(app, Duration::from_secs(2)).await;
    assert_eq!(info.pid, Some(child_pid));
    assert!(info.same_uid);
    assert_eq!(info.toolkit.as_ref(), "gtk4");
    assert_eq!(info.app_name.as_ref(), "Kid");
    // Same-uid `/proc` verification finds the child's executable evidence class.
    assert!(
        matches!(
            info.evidence.as_ref(),
            gorca_model::IdentityEvidence::Exe { .. }
        ),
        "evidence: {:?}",
        info.evidence
    );
    assert!(info.exe.is_some());
    assert_eq!(info.connector_kind, gorca_model::ConnectorKind::AccessKit);
    let info_pid = child_pid;
    let start = gorca_identity::proc::read_proc_info(info_pid)
        .start
        .expect("child starttime");
    assert!(
        gorca_identity::proc::process_identity(info_pid, start).is_some(),
        "verified (pid, start)"
    );
    assert!(
        gorca_identity::proc::process_identity(info_pid, start + 1).is_none(),
        "wrong start is unverified"
    );

    // The child's update produced the button; clicking sends an Action frame to the child.
    let button = NodeKey {
        app,
        local: LocalId(2),
    };
    let start_t = Instant::now();
    loop {
        if matches!(
            h.request(
                app,
                BackendOp::Fetch {
                    node: button,
                    want: gorca_model::PropMask::NAME,
                },
                100,
            )
            .await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start_t.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::Click { node: button }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    // Wait for the child to receive and record the action frame.
    let start = Instant::now();
    let action_json = loop {
        if let Ok(text) = std::fs::read_to_string(&out)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            break v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "child did not record action"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(action_json["magic"], "GAK1");
    assert_eq!(action_json["version"], 1);
    assert_eq!(action_json["kind"], 10);
    assert_eq!(action_json["flags"], 0);
    assert_eq!(action_json["action"]["tree"], 1);
    assert_eq!(action_json["action"]["node"], 2);
    assert_eq!(action_json["action"]["action"], "click");
    assert!(action_json["action"].get("text").is_none());
    assert!(
        child.wait_exit(Duration::from_secs(2)).await,
        "child did not exit"
    );
    // Closing the connection retires the app scope; reconnect creates a new AppId.
    h.wait_gone(app, Duration::from_secs(2)).await;
    assert_eq!(
        h.state
            .counters()
            .close_counts
            .get("eof")
            .copied()
            .unwrap_or(0),
        1
    );

    let mut s = connect_retry(&socket).await;
    s.write_all(&hello_payload()).await.unwrap();
    let app2 = h.wait_app(Duration::from_secs(2)).await;
    assert_ne!(app2, app);
    let _ = h.wait_appeared(app2, Duration::from_secs(2)).await;
    s.write_all(&encode_close_frame(&Close { reason: None }).unwrap())
        .await
        .unwrap();
    h.wait_gone(app2, Duration::from_secs(2)).await;
    h.stop().await;
    assert!(
        !socket.exists(),
        "socket must be unlinked on connector shutdown"
    );
}

#[tokio::test]
async fn unix_actions_and_close_over_parent_connection() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ak.sock");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    let mut s = connect_retry(&socket).await;
    s.write_all(&hello_payload()).await.unwrap();
    s.write_all(&update_frame(&sample_update())).await.unwrap();
    let app = h.wait_app(Duration::from_secs(2)).await;
    let (info, _) = h.wait_appeared(app, Duration::from_secs(2)).await;
    assert_eq!(info.pid, Some(std::process::id()));
    assert!(info.same_uid);
    let button = NodeKey {
        app,
        local: LocalId(2),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(
                app,
                BackendOp::Fetch {
                    node: button,
                    want: gorca_model::PropMask::NAME,
                },
                100,
            )
            .await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::Focus { node: button }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    let action = read_action(&mut s).await;
    assert_eq!(
        action,
        ActionFrame {
            tree: 1,
            node: 2,
            action: "focus".into(),
            text: None,
            range: None,
        }
    );
    // Action frames sent with payload from set_value are strict JSON from the writer task.
    let mut root = sample_update();
    let node = &mut root.nodes[1];
    node.actions = vec!["set_value".into(), "set_text_selection".into()];
    node.text = Some(gorca_sem_accesskit::TextData {
        value: "Ada".into(),
        word_starts: Some(vec![0]),
        caret: Some(1),
        selections: vec![],
        lines: None,
    });
    s.write_all(&update_frame(&root)).await.unwrap();
    wait_counter(&h, Duration::from_secs(2), |c| c.updates_applied >= 2).await;
    let r = h
        .request(
            app,
            BackendOp::Fetch {
                node: button,
                want: gorca_model::PropMask::ALL,
            },
            100,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::Node(_)));
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::SetValue {
                node: button,
                value: gorca_model::Value::Text("Grace".into()),
            }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    let action = read_action(&mut s).await;
    assert_eq!(action.action, "set_value");
    assert_eq!(action.text.as_deref(), Some("Grace"));
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::SetCaret {
                node: button,
                offset: 99,
            }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    let action = read_action(&mut s).await;
    assert_eq!(action.action, "set_text_selection");
    assert_eq!(action.range, Some((3, 3)));
    s.write_all(
        &encode_close_frame(&Close {
            reason: Some("bye".into()),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    h.wait_gone(app, Duration::from_secs(2)).await;
    assert_eq!(
        h.state
            .counters()
            .close_counts
            .get("peer_close")
            .copied()
            .unwrap_or(0),
        1
    );
    h.stop().await;
}

#[tokio::test]
async fn bind_refuses_regular_file_and_long_path_and_replaces_own_stale_socket() {
    // Existing regular file is refused and left untouched; startup is counted as refused.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-socket");
    std::fs::write(&file, b"keep").unwrap();
    let h = Harness::unix(file.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |c| c.socket_refused >= 1).await;
    assert_eq!(std::fs::read(&file).unwrap(), b"keep");
    h.stop().await;

    // A socket path longer than sun_path is refused before creating anything.
    let long = dir.path().join("x".repeat(120));
    let h = Harness::unix(long.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |c| c.socket_refused >= 1).await;
    assert!(!long.exists());
    h.stop().await;

    // A stale socket owned by this uid is replaced by a live one.
    let socket = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    let mut s = connect_retry(&socket).await;
    s.write_all(&hello_payload()).await.unwrap();
    let app = h.wait_app(Duration::from_secs(2)).await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    h.stop().await;
    assert!(!socket.exists());
}

#[tokio::test]
async fn malformed_truncated_and_oversize_frames_close_only_their_session() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ak.sock");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;

    async fn counts(h: &Harness) -> std::collections::BTreeMap<&'static str, u64> {
        h.state.counters().close_counts
    }

    // 1. Bad magic.
    {
        let mut s = connect_retry(&socket).await;
        s.write_all(&[b'X'; HEADER_LEN]).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("protocol_error").copied().unwrap_or(0) == 1
        })
        .await;
    }
    // 2. Unsupported wire version.
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&2u16.to_le_bytes());
        hdr[6] = FrameKind::Hello as u8;
        s.write_all(&hdr).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts
                .get("unsupported_version")
                .copied()
                .unwrap_or(0)
                == 1
        })
        .await;
    }
    // 3. Unknown kind.
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        hdr[6] = 99;
        s.write_all(&hdr).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("unknown_kind").copied().unwrap_or(0) == 1
        })
        .await;
    }
    // 4. Bad flags.
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        hdr[6] = FrameKind::Hello as u8;
        hdr[7] = 1;
        s.write_all(&hdr).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("bad_flags").copied().unwrap_or(0) == 1
        })
        .await;
    }
    // 5. Oversize frame header (len > 64 MiB) is refused before allocating its payload.
    let before_errors = h.state.counters().protocol_errors;
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        hdr[6] = FrameKind::Update as u8;
        hdr[8..12].copy_from_slice(&(64u32 * 1024 * 1024 + 1).to_le_bytes());
        s.write_all(&hdr).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("oversize").copied().unwrap_or(0) == 1
        })
        .await;
    }
    // 6. Oversize Hello (> 64 KiB) uses the same bounded path.
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        hdr[6] = FrameKind::Hello as u8;
        hdr[8..12].copy_from_slice(&(64u32 * 1024 + 1).to_le_bytes());
        s.write_all(&hdr).await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("oversize").copied().unwrap_or(0) >= 2
        })
        .await;
    }
    // 7. Truncated header, then truncated payload: both close with `truncated`.
    {
        let mut s = connect_retry(&socket).await;
        s.write_all(b"GAK1").await.unwrap();
        s.shutdown().await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("truncated").copied().unwrap_or(0) == 1
        })
        .await;
    }
    {
        let mut s = connect_retry(&socket).await;
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        hdr[6] = FrameKind::Hello as u8;
        hdr[8..12].copy_from_slice(&10u32.to_le_bytes());
        s.write_all(&hdr).await.unwrap();
        s.write_all(b"{").await.unwrap();
        s.shutdown().await.unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("truncated").copied().unwrap_or(0) == 2
        })
        .await;
    }
    // 8. Valid Hello then malformed JSON updates: counted and closed after three consecutive.
    {
        let mut s = connect_retry(&socket).await;
        s.write_all(&hello_payload()).await.unwrap();
        let app = h.wait_app(Duration::from_secs(2)).await;
        let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
        let bad = encode_frame(
            FrameKind::Update,
            br#"{"nodes":[{"id":1,"role":"button","bogus":1}]}"#,
        )
        .unwrap();
        for _ in 0..3 {
            s.write_all(&bad).await.unwrap();
        }
        h.wait_gone(app, Duration::from_secs(2)).await;
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("invalid_updates").copied().unwrap_or(0) == 1
        })
        .await;
        assert!(h.state.counters().updates_invalid >= 3);
    }
    // 9. The listener survived every malformed peer and still accepts a good session.
    {
        let mut s = connect_retry(&socket).await;
        s.write_all(&hello_payload()).await.unwrap();
        let app = h.wait_app(Duration::from_secs(2)).await;
        let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
        s.write_all(&encode_close_frame(&Close { reason: None }).unwrap())
            .await
            .unwrap();
        h.wait_gone(app, Duration::from_secs(2)).await;
    }
    let c = counts(&h).await;
    assert_eq!(c.get("protocol_error").copied().unwrap_or(0), 1);
    assert_eq!(c.get("unsupported_version").copied().unwrap_or(0), 1);
    assert_eq!(c.get("unknown_kind").copied().unwrap_or(0), 1);
    assert_eq!(c.get("bad_flags").copied().unwrap_or(0), 1);
    assert_eq!(c.get("oversize").copied().unwrap_or(0), 2);
    assert_eq!(c.get("truncated").copied().unwrap_or(0), 2);
    assert_eq!(c.get("invalid_updates").copied().unwrap_or(0), 1);
    assert_eq!(c.get("peer_close").copied().unwrap_or(0), 1);
    assert!(h.state.counters().protocol_errors >= before_errors + 6);
    assert_eq!(h.state.counters().foreign_uid_peers, 0);
    // No connection leaked its app scope.
    assert!(h.app_ids().is_empty());
    h.stop().await;
}

#[tokio::test]
async fn hello_protocol_mismatch_and_unknown_hello_field_close_before_announce() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ak.sock");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    // Wrong contract protocol number.
    {
        let mut s = connect_retry(&socket).await;
        let body = br#"{"protocol":2,"app_name":"X","toolkit":"gtk4"}"#;
        s.write_all(&encode_frame(FrameKind::Hello, body).unwrap())
            .await
            .unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts
                .get("unsupported_version")
                .copied()
                .unwrap_or(0)
                == 1
        })
        .await;
    }
    // Unknown Hello field (strict decode).
    {
        let mut s = connect_retry(&socket).await;
        let body = br#"{"protocol":1,"app_name":"X","future":true}"#;
        s.write_all(&encode_frame(FrameKind::Hello, body).unwrap())
            .await
            .unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("protocol_error").copied().unwrap_or(0) == 1
        })
        .await;
    }
    // Malformed JSON Hello.
    {
        let mut s = connect_retry(&socket).await;
        s.write_all(&encode_frame(FrameKind::Hello, b"not json").unwrap())
            .await
            .unwrap();
        wait_counter(&h, Duration::from_secs(2), |c| {
            c.close_counts.get("protocol_error").copied().unwrap_or(0) == 2
        })
        .await;
    }
    assert!(
        h.app_ids().is_empty(),
        "no app may be announced before a valid Hello"
    );
    h.stop().await;
}

#[tokio::test]
async fn update_before_hello_is_buffered_and_close_without_hello_retires_peer() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ak.sock");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    let mut s = connect_retry(&socket).await;
    s.write_all(&update_frame(&sample_update())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h.app_ids().is_empty(), "update applied before Hello");
    s.write_all(&hello_payload()).await.unwrap();
    let app = h.wait_app(Duration::from_secs(2)).await;
    let (_, _) = h.wait_appeared(app, Duration::from_secs(2)).await;
    let button = NodeKey {
        app,
        local: LocalId(2),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(
                app,
                BackendOp::Fetch {
                    node: button,
                    want: gorca_model::PropMask::ALL,
                },
                100,
            )
            .await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "pre-Hello update not applied"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Closing before Hello is a peer close, not an error.
    drop(s);
    h.wait_gone(app, Duration::from_secs(2)).await;
    assert_eq!(
        h.state
            .counters()
            .close_counts
            .get("eof")
            .copied()
            .unwrap_or(0),
        1
    );
    h.stop().await;
}

#[tokio::test]
async fn pre_hello_oversized_update_is_refused_before_decode() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ak.sock");
    let h = Harness::unix(socket.clone()).await;
    wait_counter(&h, Duration::from_secs(2), |_| socket.exists()).await;
    let mut s = connect_retry(&socket).await;
    let mut payload = br#"{"nodes":[]}"#.to_vec();
    payload.resize(1024 * 1024 + 1, b' ');
    let frame = encode_frame(FrameKind::Update, &payload).unwrap();
    s.write_all(&frame).await.unwrap();
    wait_counter(&h, Duration::from_secs(2), |c| {
        c.close_counts.get("overflow").copied().unwrap_or(0) == 1
    })
    .await;
    assert_eq!(h.state.counters().updates_applied, 0);
    h.stop().await;
}
