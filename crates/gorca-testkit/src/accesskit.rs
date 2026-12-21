// SPDX-License-Identifier: GPL-3.0-or-later
//! Fake AccessKit-tree producer for tests (ADR-0014 section 13.2, M19 slice 0.5d).
//!
//! This module owns the sanitized contract-v1 fixtures and the producer side of the AF_UNIX
//! transport:
//!
//! * [`form_update`] / [`form_focus_update`]: the synthetic form exposed by the AT-SPI fake app
//!   and the AccessKit producer (same node ids and labels), so a private-session test can put
//!   the same application on both connectors and check that it is read once;
//! * [`password_update`] / [`sensitive_update`] / [`web_update`]: privacy fixtures whose text
//!   carries a clearly synthetic canary token (never real data);
//! * [`encode_hello`], [`encode_update`], [`encode_close`]: contract-v1 wire framing
//!   (`GAK1` magic, little-endian header, strict JSON payload);
//! * [`SocketProducer`]: an async producer that connects to the daemon/connector socket and
//!   sends frames, and decodes action frames coming back.
//!
//! In-process tests use the same fixtures through
//! `gorca-connector-accesskit`'s `ChannelSource`: they decode [`form_update`] JSON with the
//! connector's public `protocol::decode_update` (test-only dev dependency, so this crate's
//! production dependency graph still obeys `xtask deps` rules 3 and 14) and send it as a
//! `ChannelFrame`. The fixture JSON is also the wire payload of the socket producer, so both
//! transports exercise the same bytes.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Contract framing magic.
pub const MAGIC: &[u8; 4] = b"GAK1";
/// Contract framing version.
pub const WIRE_VERSION: u16 = 1;
/// Header length: magic(4) + version(2) + kind(1) + flags(1) + length(4).
pub const HEADER_LEN: usize = 12;

/// Clearly synthetic canary tokens of the sanitized privacy fixtures. None is a real secret.
pub const CANARY_PASSWORD: &str = "AK-CANARY-PASSWORD-7c1f";
/// A password field's accessible label canary.
pub const CANARY_PASSWORD_LABEL: &str = "AK-CANARY-PASSWORD-LABEL-3d92";
/// A sensitive application's label canary.
pub const CANARY_SENSITIVE_LABEL: &str = "AK-CANARY-SENSITIVE-LABEL-9b04";
/// A web application's claim canary.
pub const CANARY_WEB_APP: &str = "AK-CANARY-WEB-APP-5e17";

/// A contract-v1 frame kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FrameKind {
    Hello = 1,
    Update = 2,
    Action = 10,
    Close = 11,
}

impl FrameKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<FrameKind> {
        match v {
            1 => Some(FrameKind::Hello),
            2 => Some(FrameKind::Update),
            10 => Some(FrameKind::Action),
            11 => Some(FrameKind::Close),
            _ => None,
        }
    }
}

/// Encode one complete v1 frame.
#[must_use]
pub fn encode_frame(kind: FrameKind, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
    out.push(kind.as_u8());
    out.push(0);
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Encode a Hello frame.
#[must_use]
pub fn encode_hello(app_name: Option<&str>, toolkit: Option<&str>) -> Vec<u8> {
    let mut obj = Map::new();
    obj.insert("protocol".into(), json!(1));
    if let Some(name) = app_name {
        obj.insert("app_name".into(), json!(name));
    }
    if let Some(tk) = toolkit {
        obj.insert("toolkit".into(), json!(tk));
    }
    let payload = serde_json::to_vec(&Value::Object(obj)).unwrap_or_else(|_| b"{}".to_vec());
    encode_frame(FrameKind::Hello, &payload)
}

/// Encode an Update frame from a sanitized fixture JSON value.
#[must_use]
pub fn encode_update(update: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(update).unwrap_or_else(|_| b"{}".to_vec());
    encode_frame(FrameKind::Update, &payload)
}

/// Encode a Close frame.
#[must_use]
pub fn encode_close(reason: Option<&str>) -> Vec<u8> {
    let mut obj = Map::new();
    if let Some(reason) = reason {
        obj.insert("reason".into(), json!(reason));
    }
    let payload = serde_json::to_vec(&Value::Object(obj)).unwrap_or_else(|_| b"{}".to_vec());
    encode_frame(FrameKind::Close, &payload)
}

/// A decoded frame from the connector.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedFrame {
    pub kind: FrameKind,
    pub payload: Value,
}

/// Decode a single frame from `bytes`; returns the frame and how many bytes it used.
pub fn decode_frame(bytes: &[u8]) -> Option<(DecodedFrame, usize)> {
    if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC {
        return None;
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != WIRE_VERSION {
        return None;
    }
    let kind = FrameKind::from_u8(bytes[6])?;
    let len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let end = HEADER_LEN.checked_add(len)?;
    if bytes.len() < end {
        return None;
    }
    let payload = serde_json::from_slice(&bytes[HEADER_LEN..end]).ok()?;
    Some((DecodedFrame { kind, payload }, end))
}

/// The sanitized form fixture: the same ten nodes as `tests/harness/fakeapp.py --scenario form`
/// (ids 1..=10: window, panel, two labels, two entries, check box `Subscribe`, buttons `Submit`
/// and `Cancel`, multi-line text `notes`). `focus` names the focused node (states carry
/// `FOCUSED`), and `focus` of the update is `None` when omitted.
#[must_use]
pub fn form_update(focus: Option<u64>) -> Value {
    let mut nodes = Vec::new();
    for id in 1..=10u64 {
        if let Some(node) = form_node(id, focus) {
            nodes.push(node);
        }
    }
    let mut obj = Map::new();
    obj.insert(
        "tree".into(),
        json!({
            "id": 1,
            "root": 1,
            "app_name": "Demo",
            "toolkit": "gtk4",
            "scale": 1.0,
            "full": true,
        }),
    );
    obj.insert("nodes".into(), Value::Array(nodes));
    if let Some(focus) = focus {
        obj.insert("focus".into(), json!(focus));
    }
    obj.insert("removed".into(), json!([]));
    Value::Object(obj)
}

/// One complete form node record with the focused state applied to `focus`.
#[must_use]
pub fn form_node(id: u64, focus: Option<u64>) -> Option<Value> {
    let base_states = |focusable: bool| {
        let mut states = Vec::new();
        if focusable {
            states.push("FOCUSABLE");
        }
        if focus == Some(id) {
            states.push("FOCUSED");
        }
        states
    };
    let node = match id {
        1 => json!({
            "id": 1, "role": "window", "label": "Form", "children": [2],
        }),
        2 => json!({
            "id": 2, "role": "panel", "label": "panel",
            "children": [3, 4, 5, 6, 7, 8, 9, 10],
        }),
        3 => json!({"id": 3, "role": "label", "label": "Name:", "children": []}),
        4 => json!({
            "id": 4, "role": "text_input", "label": "name",
            "states": base_states(true), "children": [],
        }),
        5 => json!({"id": 5, "role": "label", "label": "Email:", "children": []}),
        6 => json!({
            "id": 6, "role": "text_input", "label": "email",
            "states": base_states(true), "children": [],
        }),
        7 => json!({
            "id": 7, "role": "check_box", "label": "Subscribe",
            "states": base_states(true), "props": {"toggled": "off"}, "children": [],
        }),
        8 => json!({
            "id": 8, "role": "button", "label": "Submit",
            "states": base_states(true), "actions": ["click", "focus"], "children": [],
        }),
        9 => json!({
            "id": 9, "role": "button", "label": "Cancel",
            "states": base_states(true), "actions": ["click", "focus"], "children": [],
        }),
        10 => json!({
            "id": 10, "role": "multiline_text_input", "label": "notes",
            "states": base_states(true),
            "text": {"value": "line one\nline two\n", "caret": 0, "selections": []},
            "children": [],
        }),
        _ => return None,
    };
    Some(node)
}

/// An incremental form update that moves focus from `old` to `new` (complete records for both
/// changed nodes, `tree` omitted, `focus` set to `new`).
#[must_use]
pub fn form_focus_update(old: Option<u64>, new: u64) -> Value {
    let mut nodes = Vec::new();
    if let Some(old) = old
        && old != new
        && let Some(node) = form_node(old, Some(new))
    {
        nodes.push(node);
    }
    if let Some(node) = form_node(new, Some(new)) {
        nodes.push(node);
    }
    json!({
        "nodes": nodes,
        "focus": new,
        "removed": [],
    })
}

/// An incremental form update changing the label of the root window (for churn/storms).
#[must_use]
pub fn form_label_update(label: &str, focus: Option<u64>) -> Value {
    let root = json!({
        "id": 1, "role": "window", "label": label, "children": [2],
    });
    let mut obj = Map::new();
    obj.insert("nodes".into(), json!([root]));
    if let Some(focus) = focus {
        obj.insert("focus".into(), json!(focus));
    }
    obj.insert("removed".into(), json!([]));
    Value::Object(obj)
}

/// Sanitized X-1/X-6 fixture: a modal dialog holding a password field with a canary value and
/// label, and an `Unlock` button. `focus` defaults to the password field (id 2).
#[must_use]
pub fn password_update(label_canary: &str, value_canary: &str, focus: Option<u64>) -> Value {
    let chars = value_canary.chars().count();
    let caret = u32::try_from(chars).unwrap_or(u32::MAX);
    let focus = focus.or(Some(2));
    let focused = |id: u64| {
        let mut states = vec!["FOCUSABLE"];
        if focus == Some(id) {
            states.push("FOCUSED");
        }
        states
    };
    let mut obj = Map::new();
    obj.insert(
        "tree".into(),
        json!({
            "id": 1, "root": 1, "app_name": "Login", "toolkit": "gtk4",
            "scale": 1.0, "full": true,
        }),
    );
    obj.insert(
        "nodes".into(),
        json!([
            {
                "id": 1, "role": "dialog", "label": "Sign in",
                "states": ["MODAL"], "children": [2, 3],
            },
            {
                "id": 2, "role": "password_input", "label": label_canary,
                "states": focused(2), "value": {"text": value_canary},
                "text": {"value": value_canary, "caret": caret, "selections": []},
                "children": [],
            },
            {
                "id": 3, "role": "button", "label": "Unlock",
                "states": focused(3), "actions": ["click"], "children": [],
            },
        ]),
    );
    if let Some(focus) = focus {
        obj.insert("focus".into(), json!(focus));
    }
    obj.insert("removed".into(), json!([]));
    Value::Object(obj)
}

/// Sanitized X-5 fixture: an application whose label is a canary (pair it with the `seahorse`
/// app-name claim in Hello, or put the canary in `app_name`).
#[must_use]
pub fn sensitive_update(label_canary: &str) -> Value {
    json!({
        "tree": {
            "id": 1, "root": 1, "app_name": "Seahorse", "toolkit": "gtk4",
            "scale": 1.0, "full": true,
        },
        "nodes": [
            {
                "id": 1, "role": "window", "label": "Seahorse", "children": [2],
            },
            {
                "id": 2, "role": "button", "label": label_canary,
                "states": ["FOCUSABLE", "FOCUSED"], "actions": ["click"], "children": [],
            },
        ],
        "focus": 2,
        "removed": [],
    })
}

/// Sanitized X-10 fixture: a browser-engine toolkit claim (`gecko`) that must be refused by the
/// core because the AccessKit connector declares no private-window detection.
#[must_use]
pub fn web_update(app_name: &str) -> Value {
    json!({
        "tree": {
            "id": 1, "root": 1, "app_name": app_name, "toolkit": "gecko",
            "scale": 1.0, "full": true,
        },
        "nodes": [
            {
                "id": 1, "role": "window", "label": "Browser", "children": [2],
            },
            {
                "id": 2, "role": "text_input", "label": "Address",
                "states": ["FOCUSABLE", "FOCUSED"], "children": [],
            },
        ],
        "focus": 2,
        "removed": [],
    })
}

/// Raw malformed wire payloads for negative tests (each is a complete frame header or body
/// that the connector must count and close without affecting another session).
#[derive(Debug)]
pub struct MalformedFrames;

impl MalformedFrames {
    /// Wrong magic (`XXXX` instead of `GAK1`).
    #[must_use]
    pub fn bad_magic() -> Vec<u8> {
        let mut frame = encode_hello(Some("Bad"), Some("gtk4"));
        frame[0..4].copy_from_slice(b"XXXX");
        frame
    }

    /// Framing version 2.
    #[must_use]
    pub fn bad_version() -> Vec<u8> {
        let mut frame = encode_hello(Some("Bad"), Some("gtk4"));
        frame[4..6].copy_from_slice(&2u16.to_le_bytes());
        frame
    }

    /// Unknown frame kind 99.
    #[must_use]
    pub fn unknown_kind() -> Vec<u8> {
        let mut frame = encode_hello(Some("Bad"), Some("gtk4"));
        frame[6] = 99;
        frame
    }

    /// Non-zero flags.
    #[must_use]
    pub fn bad_flags() -> Vec<u8> {
        let mut frame = encode_hello(Some("Bad"), Some("gtk4"));
        frame[7] = 1;
        frame
    }

    /// Oversize length header with no payload.
    #[must_use]
    pub fn oversize() -> Vec<u8> {
        let mut frame = Vec::with_capacity(HEADER_LEN);
        frame.extend_from_slice(MAGIC);
        frame.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        frame.push(FrameKind::Update.as_u8());
        frame.push(0);
        frame.extend_from_slice(&u32::MAX.to_le_bytes());
        frame
    }

    /// A valid header followed by a truncated payload.
    #[must_use]
    pub fn truncated() -> Vec<u8> {
        let frame = encode_hello(Some("Bad"), Some("gtk4"));
        frame[..HEADER_LEN + 3].to_vec()
    }

    /// Hello with a wrong contract protocol version.
    #[must_use]
    pub fn unsupported_protocol() -> Vec<u8> {
        let payload = serde_json::to_vec(&json!({"protocol": 2, "app_name": "Bad"}))
            .unwrap_or_else(|_| b"{}".to_vec());
        encode_frame(FrameKind::Hello, &payload)
    }

    /// An Update whose JSON contains an unknown field (strict decode rejects it).
    #[must_use]
    pub fn unknown_update_field() -> Vec<u8> {
        let payload = serde_json::to_vec(&json!({
            "nodes": [],
            "bogus_field": true,
        }))
        .unwrap_or_else(|_| b"{}".to_vec());
        encode_frame(FrameKind::Update, &payload)
    }
}

/// A socket producer speaking the contract-v1 framing on an AF_UNIX stream.
#[derive(Debug)]
pub struct SocketProducer {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl SocketProducer {
    /// Connect to `path` (single attempt).
    pub async fn connect(path: &Path) -> std::io::Result<SocketProducer> {
        let stream = UnixStream::connect(path).await?;
        Ok(SocketProducer {
            stream,
            buf: Vec::new(),
        })
    }

    /// Connect, retrying every 10 ms until `timeout` (the connector binds asynchronously).
    pub async fn connect_retry(path: &Path, timeout: Duration) -> std::io::Result<SocketProducer> {
        let start = std::time::Instant::now();
        loop {
            match Self::connect(path).await {
                Ok(p) => return Ok(p),
                Err(e) if start.elapsed() < timeout => {
                    let _ = e;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Send raw bytes (malformed-frame tests).
    pub async fn send_raw(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes).await?;
        self.stream.flush().await
    }

    /// Send a Hello frame.
    pub async fn send_hello(
        &mut self,
        app_name: Option<&str>,
        toolkit: Option<&str>,
    ) -> std::io::Result<()> {
        self.send_raw(&encode_hello(app_name, toolkit)).await
    }

    /// Send an Update frame.
    pub async fn send_update(&mut self, update: &Value) -> std::io::Result<()> {
        self.send_raw(&encode_update(update)).await
    }

    /// Send a Close frame.
    pub async fn send_close(&mut self, reason: Option<&str>) -> std::io::Result<()> {
        self.send_raw(&encode_close(reason)).await
    }

    /// Read one frame within `timeout` (None on timeout or clean EOF; `Err` on protocol/io).
    pub async fn recv_frame(&mut self, timeout: Duration) -> std::io::Result<Option<DecodedFrame>> {
        let start = std::time::Instant::now();
        loop {
            if let Some((frame, used)) = decode_frame(&self.buf) {
                self.buf.drain(..used);
                return Ok(Some(frame));
            }
            let left = timeout
                .checked_sub(start.elapsed())
                .unwrap_or(Duration::ZERO);
            if left.is_zero() {
                return Ok(None);
            }
            let mut chunk = [0u8; 4096];
            let n = match tokio::time::timeout(left, self.stream.read(&mut chunk)).await {
                Ok(Ok(0)) | Err(_) => return Ok(None),
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(e),
            };
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// True when the peer closed the connection within `timeout` (a session close).
    pub async fn closed_within(&mut self, timeout: Duration) -> bool {
        let start = std::time::Instant::now();
        loop {
            let left = timeout
                .checked_sub(start.elapsed())
                .unwrap_or(Duration::ZERO);
            if left.is_zero() {
                return false;
            }
            let mut chunk = [0u8; 256];
            match tokio::time::timeout(left, self.stream.read(&mut chunk)).await {
                Ok(Ok(0) | Err(_)) => return true,
                Ok(Ok(_)) => {}
                Err(_) => return false,
            }
        }
    }
}
