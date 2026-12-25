// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed, data-only Web Bridge protocol v1 (ADR-0040 §2.3, prototype
//! `contrib/webbridge/host/gorca_webbridge_protocol.py`).
//!
//! Every frame is a 4-byte little-endian length + UTF-8 JSON object. No frame carries HTML,
//! text, selectors or coordinates as input. This module only defines validation, framing and
//! pure helpers; no I/O beyond the generic frame readers.

use std::collections::BTreeSet;

use gorca_doc_source_api::{BridgeAncestor, BridgeDescriptor, BridgeErrorCode};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTO: u16 = 1;
pub const HOST_NAME: &str = "com.gorca.webbridge";
pub const FIREFOX_EXT_ID: &str = "gorca-web@gorca.local";
pub const CHROMIUM_EXT_ID: &str = "kegjemngccbbnpafcjalhainckbniakg";
pub const EXTENSION_VERSION: &str = "0.2.0";

/// Frames are tiny; reject anything above 64 KiB before parsing JSON.
pub const MAX_FRAME: usize = 65_536;
/// Browser native-messaging limit host → browser.
pub const MAX_NATIVE_OUT_FRAME: usize = 1024 * 1024;

const FORBIDDEN_REPLY_KEYS: &[&str] = &[
    "text",
    "html",
    "name",
    "label",
    "content",
    "title",
    "value",
    "attributes",
    "innerText",
    "textContent",
];
const ALLOWED_DESCRIPTOR_KEYS: &[&str] = &[
    "tag",
    "id",
    "classes",
    "role",
    "ancestors",
    "sibling_index",
    "name_hash",
];
const ALLOWED_ANCESTOR_KEYS: &[&str] = &["tag", "id", "classes"];
const FLAG_KEYS: &[&str] = &[
    "visible",
    "onScreen",
    "hitTest",
    "disabled",
    "inert",
    "ariaHidden",
    "password",
    "secret",
    "focusable",
    "covered",
];
const STATE_KEYS: &[&str] = &[
    "checked",
    "ariaChecked",
    "ariaExpanded",
    "ariaSelected",
    "ariaPressed",
    "activeElement",
];

/// A validated `hello` frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hello {
    pub proto: u32,
    pub extension_id: String,
    pub browser: String,
    pub version: String,
    pub private: bool,
    pub origins: Vec<String>,
}

/// A validated dispatch reply's outcome fields (the actor only needs the outcome).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Dispatched {
    pub delivered: bool,
    pub cancelled: bool,
    pub focused: bool,
}

fn is_int(v: &Value) -> bool {
    v.is_i64() || v.is_u64()
}

fn str_field<'a>(msg: &'a Value, key: &str) -> Option<&'a str> {
    msg.get(key).and_then(Value::as_str)
}

fn has_forbidden_reply_key(msg: &Value) -> bool {
    msg.as_object()
        .is_some_and(|o| o.keys().any(|k| FORBIDDEN_REPLY_KEYS.contains(&k.as_str())))
}

/// Serialize one protocol object as a length-prefixed frame.
pub fn encode_frame(msg: &Value) -> Result<Vec<u8>, BridgeErrorCode> {
    if !msg.is_object() {
        return Err(BridgeErrorCode::Malformed);
    }
    let raw = serde_json::to_vec(msg).map_err(|_| BridgeErrorCode::Malformed)?;
    if raw.len() > MAX_FRAME {
        return Err(BridgeErrorCode::FrameTooLarge);
    }
    let mut out = Vec::with_capacity(4 + raw.len());
    let n = u32::try_from(raw.len()).map_err(|_| BridgeErrorCode::FrameTooLarge)?;
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&raw);
    Ok(out)
}

/// Decode a frame body (without its 4-byte length) into a JSON object.
pub fn decode_body(body: &[u8]) -> Result<Value, BridgeErrorCode> {
    let v: Value = serde_json::from_slice(body).map_err(|_| BridgeErrorCode::Malformed)?;
    if !v.is_object() {
        return Err(BridgeErrorCode::Malformed);
    }
    Ok(v)
}

/// Parse one frame already read from a byte buffer; returns the object and bytes consumed.
pub fn parse_frame(buf: &[u8], max_frame: usize) -> Result<(Value, usize), BridgeErrorCode> {
    if buf.len() < 4 {
        return Err(BridgeErrorCode::Malformed);
    }
    let n = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if n == 0 {
        return Err(BridgeErrorCode::Malformed);
    }
    if n > max_frame {
        return Err(BridgeErrorCode::FrameTooLarge);
    }
    if buf.len() < 4 + n {
        return Err(BridgeErrorCode::Malformed);
    }
    Ok((decode_body(&buf[4..4 + n])?, 4 + n))
}

/// Read one length-prefixed frame from an async stream; `Ok(None)` on clean EOF before a byte.
pub async fn read_frame_async<R: AsyncRead + Unpin + ?Sized>(
    r: &mut R,
    max_frame: usize,
) -> Result<Option<Value>, BridgeErrorCode> {
    let mut header = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        let n = r
            .read(&mut header[got..])
            .await
            .map_err(|_| BridgeErrorCode::Disconnected)?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            return Err(BridgeErrorCode::Malformed);
        }
        got += n;
    }
    let n = u32::from_le_bytes(header) as usize;
    if n == 0 {
        return Err(BridgeErrorCode::Malformed);
    }
    if n > max_frame {
        return Err(BridgeErrorCode::FrameTooLarge);
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)
        .await
        .map_err(|_| BridgeErrorCode::Malformed)?;
    decode_body(&body).map(Some)
}

/// Write one frame to an async stream.
pub async fn write_frame_async<W: AsyncWrite + Unpin + ?Sized>(
    w: &mut W,
    msg: &Value,
) -> Result<(), BridgeErrorCode> {
    let data = encode_frame(msg)?;
    w.write_all(&data)
        .await
        .map_err(|_| BridgeErrorCode::Disconnected)?;
    w.flush().await.map_err(|_| BridgeErrorCode::Disconnected)
}

/// Read one frame from a blocking stream (`Read`), the host relay's path.
pub fn read_frame_sync<R: std::io::Read + ?Sized>(
    r: &mut R,
    max_frame: usize,
) -> Result<Option<Value>, BridgeErrorCode> {
    let mut header = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        let n = r
            .read(&mut header[got..])
            .map_err(|_| BridgeErrorCode::Disconnected)?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            return Err(BridgeErrorCode::Malformed);
        }
        got += n;
    }
    let n = u32::from_le_bytes(header) as usize;
    if n == 0 {
        return Err(BridgeErrorCode::Malformed);
    }
    if n > max_frame {
        return Err(BridgeErrorCode::FrameTooLarge);
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)
        .map_err(|_| BridgeErrorCode::Malformed)?;
    decode_body(&body).map(Some)
}

/// Write one frame to a blocking stream (`Write`), the host relay's path.
pub fn write_frame_sync<W: std::io::Write + ?Sized>(
    w: &mut W,
    msg: &Value,
    max_frame: usize,
) -> Result<(), BridgeErrorCode> {
    let data = encode_frame(msg)?;
    if data.len().saturating_sub(4) > max_frame {
        return Err(BridgeErrorCode::FrameTooLarge);
    }
    w.write_all(&data)
        .map_err(|_| BridgeErrorCode::Disconnected)?;
    w.flush().map_err(|_| BridgeErrorCode::Disconnected)
}

/// Validate a `hello` frame (structural validation only; policy is checked by the actor).
pub fn validate_hello(msg: &Value) -> Result<Hello, BridgeErrorCode> {
    let obj = msg.as_object().ok_or(BridgeErrorCode::Malformed)?;
    if obj.get("v").and_then(Value::as_i64) != Some(i64::from(PROTO)) {
        return Err(BridgeErrorCode::Malformed);
    }
    if obj.get("type").and_then(Value::as_str) != Some("hello") {
        return Err(BridgeErrorCode::Malformed);
    }
    let proto = obj
        .get("proto")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .ok_or(BridgeErrorCode::Malformed)?;
    let extension_id = obj
        .get("extension_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(BridgeErrorCode::Malformed)?
        .to_owned();
    let browser = obj
        .get("browser")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 32)
        .ok_or(BridgeErrorCode::Malformed)?
        .to_owned();
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 32)
        .ok_or(BridgeErrorCode::Malformed)?
        .to_owned();
    let private = obj
        .get("private")
        .and_then(Value::as_bool)
        .ok_or(BridgeErrorCode::Malformed)?;
    let origins_in: Vec<Value> = match obj.get("origins") {
        None => Vec::new(),
        Some(Value::Array(a)) if a.len() <= 64 => a.clone(),
        _ => return Err(BridgeErrorCode::Malformed),
    };
    let mut origins = Vec::with_capacity(origins_in.len());
    for o in &origins_in {
        let s = o
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or(BridgeErrorCode::Malformed)?;
        origins.push(s.to_owned());
    }
    let proto = u16::try_from(proto).map_err(|_| BridgeErrorCode::VersionMismatch)?;
    Ok(Hello {
        proto: u32::from(proto),
        extension_id,
        browser,
        version,
        private,
        origins,
    })
}

/// Validate an origin string (`http(s)://host[:port]`, no path/query/fragment).
pub fn validate_origin(origin: &str) -> Result<&str, BridgeErrorCode> {
    if origin.is_empty() || origin.len() > 256 {
        return Err(BridgeErrorCode::Malformed);
    }
    if origin.contains(['\r', '\n', '\0']) {
        return Err(BridgeErrorCode::Malformed);
    }
    let (scheme, rest) = origin.split_once("://").ok_or(BridgeErrorCode::Malformed)?;
    if scheme != "http" && scheme != "https" {
        return Err(BridgeErrorCode::Malformed);
    }
    if rest.contains(['/', '?', '#', '@']) {
        return Err(BridgeErrorCode::Malformed);
    }
    let (host, port) = if rest.starts_with('[') {
        let end = rest.find(']').ok_or(BridgeErrorCode::Malformed)?;
        let host = &rest[..=end];
        let tail = &rest[end + 1..];
        if tail.is_empty() {
            (host, None)
        } else {
            let p = tail.strip_prefix(':').ok_or(BridgeErrorCode::Malformed)?;
            (host, Some(p))
        }
    } else if let Some((h, p)) = rest.rsplit_once(':') {
        (h, Some(p))
    } else {
        (rest, None)
    };
    if host.is_empty() || host.len() > 255 {
        return Err(BridgeErrorCode::Malformed);
    }
    let host_ok = host.strip_prefix('[').is_some_and(|h| {
        !h.is_empty()
            && h.strip_suffix(']').is_some_and(|inner| {
                inner
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
            })
    }) || (!host.starts_with('[')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'));
    if !host_ok {
        return Err(BridgeErrorCode::Malformed);
    }
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.chars().all(|c| c.is_ascii_digit()) {
            return Err(BridgeErrorCode::Malformed);
        }
        let n: u32 = p.parse().map_err(|_| BridgeErrorCode::Malformed)?;
        if !(1..=65535).contains(&n) {
            return Err(BridgeErrorCode::Malformed);
        }
    }
    Ok(origin)
}

/// A WebExtension match pattern covering an origin (ports omitted), as reported by
/// `permissions.getAll()`.
pub fn origin_pattern(origin: &str) -> Result<String, BridgeErrorCode> {
    let origin = validate_origin(origin)?;
    let (scheme, rest) = origin.split_once("://").ok_or(BridgeErrorCode::Malformed)?;
    let host = if rest.starts_with('[') {
        let end = rest.find(']').ok_or(BridgeErrorCode::Malformed)?;
        &rest[..=end]
    } else {
        rest.split(':').next().unwrap_or(rest)
    };
    Ok(format!("{scheme}://{host}/*"))
}

/// Whether a granted match pattern covers `origin`.
pub fn origin_matches_pattern(pattern: &str, origin: &str) -> bool {
    let Ok(want) = origin_pattern(origin) else {
        return false;
    };
    if pattern == want {
        return true;
    }
    let Some((p_scheme, rest)) = pattern.split_once("://") else {
        return false;
    };
    let Some((o_scheme, o_rest)) = origin.split_once("://") else {
        return false;
    };
    if p_scheme != o_scheme {
        return false;
    }
    let o_host = if o_rest.starts_with('[') {
        o_rest.find(']').map_or(o_rest, |e| &o_rest[..=e])
    } else {
        o_rest.split(':').next().unwrap_or(o_rest)
    };
    let p_host = rest.split('/').next().unwrap_or(rest);
    p_host == o_host || p_host == "*"
}

/// Extract a strict `scheme://host[:port]` origin from a document URL; path/query/fragment and
/// credentials are dropped. Non-http(s) URLs have no bridge origin.
pub fn origin_of_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let origin = format!("{scheme}://{authority}");
    match validate_origin(&origin) {
        Ok(_) => Some(origin),
        Err(_) => None,
    }
}

fn valid_tag(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_class(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'-')
}

fn valid_role(s: &str) -> bool {
    s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

fn valid_id(s: &str) -> bool {
    s.len() <= 256 && !s.contains('\0')
}

fn valid_name_hash(s: &str) -> bool {
    s.is_empty()
        || (s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Validate a structural descriptor object (reject unknown keys and raw selectors).
pub fn validate_descriptor(desc: &Value) -> Result<(), BridgeErrorCode> {
    let obj = desc.as_object().ok_or(BridgeErrorCode::BadDescriptor)?;
    if obj
        .keys()
        .any(|k| !ALLOWED_DESCRIPTOR_KEYS.contains(&k.as_str()))
    {
        return Err(BridgeErrorCode::BadDescriptor);
    }
    let tag = str_field(desc, "tag").ok_or(BridgeErrorCode::BadDescriptor)?;
    if !valid_tag(tag) {
        return Err(BridgeErrorCode::BadDescriptor);
    }
    if let Some(id) = obj.get("id") {
        let id = id.as_str().ok_or(BridgeErrorCode::BadDescriptor)?;
        if !valid_id(id) {
            return Err(BridgeErrorCode::BadDescriptor);
        }
    }
    validate_class_list(obj.get("classes"))?;
    if let Some(role) = obj.get("role") {
        let role = role.as_str().ok_or(BridgeErrorCode::BadDescriptor)?;
        if !valid_role(role) {
            return Err(BridgeErrorCode::BadDescriptor);
        }
    }
    let ancestors = match obj.get("ancestors") {
        None => None,
        Some(Value::Array(a)) if a.len() <= 4 => Some(a),
        Some(_) => return Err(BridgeErrorCode::BadDescriptor),
    };
    if let Some(ancestors) = ancestors {
        for anc in ancestors {
            let a = anc.as_object().ok_or(BridgeErrorCode::BadDescriptor)?;
            if a.keys()
                .any(|k| !ALLOWED_ANCESTOR_KEYS.contains(&k.as_str()))
            {
                return Err(BridgeErrorCode::BadDescriptor);
            }
            let tag = a
                .get("tag")
                .and_then(Value::as_str)
                .ok_or(BridgeErrorCode::BadDescriptor)?;
            if !valid_tag(tag) {
                return Err(BridgeErrorCode::BadDescriptor);
            }
            if let Some(id) = a.get("id") {
                let id = id.as_str().ok_or(BridgeErrorCode::BadDescriptor)?;
                if !valid_id(id) {
                    return Err(BridgeErrorCode::BadDescriptor);
                }
            }
            validate_class_list(a.get("classes"))?;
        }
    }
    if let Some(sib) = obj.get("sibling_index") {
        let n = sib.as_u64().ok_or(BridgeErrorCode::BadDescriptor)?;
        if n > 100_000 {
            return Err(BridgeErrorCode::BadDescriptor);
        }
    }
    if let Some(nh) = obj.get("name_hash") {
        let nh = nh.as_str().ok_or(BridgeErrorCode::BadDescriptor)?;
        if !valid_name_hash(nh) {
            return Err(BridgeErrorCode::BadDescriptor);
        }
    }
    Ok(())
}

fn validate_class_list(v: Option<&Value>) -> Result<(), BridgeErrorCode> {
    let Some(v) = v else { return Ok(()) };
    let list = v.as_array().ok_or(BridgeErrorCode::BadDescriptor)?;
    if list.len() > 16 {
        return Err(BridgeErrorCode::BadDescriptor);
    }
    for tok in list {
        let s = tok.as_str().ok_or(BridgeErrorCode::BadDescriptor)?;
        if !valid_class(s) {
            return Err(BridgeErrorCode::BadDescriptor);
        }
    }
    Ok(())
}

/// Convert the source's descriptor into protocol JSON after validation.
pub fn descriptor_json(desc: &BridgeDescriptor) -> Result<Value, BridgeErrorCode> {
    let mut obj = Map::new();
    obj.insert("tag".into(), json!(desc.tag.as_ref()));
    obj.insert("id".into(), json!(desc.id.as_ref()));
    let classes: Vec<&str> = desc.classes.iter().map(AsRef::as_ref).collect();
    obj.insert("classes".into(), json!(classes));
    obj.insert("role".into(), json!(desc.role.as_ref()));
    let ancestors: Vec<Value> = desc
        .ancestors
        .iter()
        .map(|a: &BridgeAncestor| {
            let classes: Vec<&str> = a.classes.iter().map(AsRef::as_ref).collect();
            json!({"tag": a.tag.as_ref(), "id": a.id.as_ref(), "classes": classes})
        })
        .collect();
    obj.insert("ancestors".into(), json!(ancestors));
    obj.insert("sibling_index".into(), json!(desc.sibling_index));
    obj.insert("name_hash".into(), json!(desc.name_hash.as_ref()));
    let v = Value::Object(obj);
    validate_descriptor(&v)?;
    Ok(v)
}

/// Serialize a descriptor into a value the extension accepts (same shape as the prototype).
#[must_use]
pub fn descriptor_parts(desc: &BridgeDescriptor) -> Value {
    let mut ancestors: Vec<Value> = Vec::with_capacity(desc.ancestors.len());
    for a in &desc.ancestors {
        let classes: BTreeSet<&str> = a.classes.iter().map(AsRef::as_ref).collect();
        ancestors.push(json!({
            "tag": a.tag.as_ref(),
            "id": a.id.as_ref(),
            "classes": classes.into_iter().collect::<Vec<_>>(),
        }));
    }
    json!({
        "tag": desc.tag.as_ref(),
        "id": desc.id.as_ref(),
        "classes": desc.classes.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        "role": desc.role.as_ref(),
        "ancestors": ancestors,
        "sibling_index": desc.sibling_index,
        "name_hash": desc.name_hash.as_ref(),
    })
}

/// Normalize an accessible name for hashing (same rule as the extension).
#[must_use]
pub fn normalize_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `sha256(salt + NUL + normalize(name))` as lower-case hex.
#[must_use]
pub fn name_hash(salt: &str, name: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update([0u8]);
    h.update(normalize_name(name).as_bytes());
    let out = h.finalize();
    let mut s = String::with_capacity(64);
    for b in out {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn validate_rect(rect: &Value) -> Result<(), BridgeErrorCode> {
    let obj = rect.as_object().ok_or(BridgeErrorCode::Malformed)?;
    if obj.len() != 4
        || !["x", "y", "width", "height"]
            .iter()
            .all(|k| obj.contains_key(*k))
    {
        return Err(BridgeErrorCode::Malformed);
    }
    for k in ["x", "y", "width", "height"] {
        let v = obj.get(k).ok_or(BridgeErrorCode::Malformed)?;
        if !(v.is_number()) {
            return Err(BridgeErrorCode::Malformed);
        }
    }
    let w = obj.get("width").and_then(Value::as_f64).unwrap_or(-1.0);
    let h = obj.get("height").and_then(Value::as_f64).unwrap_or(-1.0);
    if w < 0.0 || h < 0.0 {
        return Err(BridgeErrorCode::Malformed);
    }
    Ok(())
}

fn validate_flags(flags: &Value) -> Result<(), BridgeErrorCode> {
    let obj = flags.as_object().ok_or(BridgeErrorCode::Malformed)?;
    if obj.keys().any(|k| !FLAG_KEYS.contains(&k.as_str())) {
        return Err(BridgeErrorCode::Malformed);
    }
    for v in obj.values() {
        if !v.is_boolean() {
            return Err(BridgeErrorCode::Malformed);
        }
    }
    Ok(())
}

fn validate_state(state: &Value) -> Result<(), BridgeErrorCode> {
    let obj = state.as_object().ok_or(BridgeErrorCode::Malformed)?;
    if obj.keys().any(|k| !STATE_KEYS.contains(&k.as_str())) {
        return Err(BridgeErrorCode::Malformed);
    }
    if let Some(v) = obj.get("checked")
        && !(v.is_null() || v.is_boolean())
    {
        return Err(BridgeErrorCode::Malformed);
    }
    for k in ["ariaChecked", "ariaExpanded", "ariaSelected", "ariaPressed"] {
        if let Some(v) = obj.get(k)
            && !(v.is_null() || matches!(v.as_str(), Some("true" | "false" | "mixed")))
        {
            return Err(BridgeErrorCode::Malformed);
        }
    }
    if let Some(v) = obj.get("activeElement")
        && !matches!(v.as_str(), Some("self" | "descendant" | "other" | "none"))
    {
        return Err(BridgeErrorCode::Malformed);
    }
    Ok(())
}

fn validate_error_value(msg: &Value) -> Result<(), BridgeErrorCode> {
    let e = msg
        .get("error")
        .and_then(Value::as_str)
        .ok_or(BridgeErrorCode::Malformed)?;
    BridgeErrorCode::parse(e)
        .map(|_| ())
        .ok_or(BridgeErrorCode::Malformed)
}

/// A validated `resolved` reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolvedReply {
    Handle(String),
    Error(BridgeErrorCode),
}

/// A validated `dispatched` reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchReply {
    Dispatched(Dispatched),
    Error(BridgeErrorCode),
}

/// Validate a `resolved` reply and return the opaque handle or the closed error.
pub fn validate_resolve_reply(msg: &Value) -> Result<ResolvedReply, BridgeErrorCode> {
    if str_field(msg, "type") != Some("resolved") || msg.get("v").and_then(Value::as_i64) != Some(1)
    {
        return Err(BridgeErrorCode::Malformed);
    }
    if !msg.get("id").is_some_and(is_int) {
        return Err(BridgeErrorCode::Malformed);
    }
    if has_forbidden_reply_key(msg) {
        return Err(BridgeErrorCode::Malformed);
    }
    match msg.get("ok") {
        Some(Value::Bool(true)) => {
            let handle = str_field(msg, "handle").ok_or(BridgeErrorCode::Malformed)?;
            if !valid_handle(handle) {
                return Err(BridgeErrorCode::Malformed);
            }
            validate_rect(msg.get("rect").ok_or(BridgeErrorCode::Malformed)?)?;
            if let Some(flags) = msg.get("flags") {
                validate_flags(flags)?;
            }
            if let Some(state) = msg.get("state") {
                validate_state(state)?;
            }
            Ok(ResolvedReply::Handle(handle.to_owned()))
        }
        Some(Value::Bool(false)) => {
            validate_error_value(msg)?;
            let code = BridgeErrorCode::parse(
                msg.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Internal"),
            )
            .unwrap_or(BridgeErrorCode::Internal);
            Ok(ResolvedReply::Error(code))
        }
        _ => Err(BridgeErrorCode::Malformed),
    }
}

/// Validate a `dispatched` reply and return its closed outcome fields or error.
pub fn validate_dispatch_reply(msg: &Value) -> Result<DispatchReply, BridgeErrorCode> {
    if str_field(msg, "type") != Some("dispatched")
        || msg.get("v").and_then(Value::as_i64) != Some(1)
    {
        return Err(BridgeErrorCode::Malformed);
    }
    if !msg.get("id").is_some_and(is_int) {
        return Err(BridgeErrorCode::Malformed);
    }
    if has_forbidden_reply_key(msg) {
        return Err(BridgeErrorCode::Malformed);
    }
    match msg.get("ok") {
        Some(Value::Bool(true)) => {
            let delivered = msg
                .get("delivered")
                .and_then(Value::as_bool)
                .ok_or(BridgeErrorCode::Malformed)?;
            let cancelled = msg
                .get("cancelled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let focused = msg.get("focused").and_then(Value::as_bool).unwrap_or(false);
            if let Some(state) = msg.get("state") {
                validate_state(state)?;
            }
            if let Some(rect) = msg.get("rect")
                && !rect.is_null()
            {
                validate_rect(rect)?;
            }
            Ok(DispatchReply::Dispatched(Dispatched {
                delivered,
                cancelled,
                focused,
            }))
        }
        Some(Value::Bool(false)) => {
            validate_error_value(msg)?;
            let code = BridgeErrorCode::parse(
                msg.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Internal"),
            )
            .unwrap_or(BridgeErrorCode::Internal);
            Ok(DispatchReply::Error(code))
        }
        _ => Err(BridgeErrorCode::Malformed),
    }
}

/// Validate a generic reply of `reply_type` and return any `ok`/`error` fields.
pub fn validate_generic_reply(
    msg: &Value,
    reply_type: &str,
) -> Result<Result<(), BridgeErrorCode>, BridgeErrorCode> {
    if str_field(msg, "type") != Some(reply_type)
        || msg.get("v").and_then(Value::as_i64) != Some(1)
        || !msg.get("id").is_some_and(is_int)
    {
        return Err(BridgeErrorCode::Malformed);
    }
    if msg.get("ok").and_then(Value::as_bool) == Some(false) {
        let code = msg
            .get("error")
            .and_then(Value::as_str)
            .and_then(BridgeErrorCode::parse)
            .unwrap_or(BridgeErrorCode::Internal);
        return Ok(Err(code));
    }
    Ok(Ok(()))
}

/// Whether a string is a valid opaque handle (`h_` + 128 bits hex).
#[must_use]
pub fn valid_handle(s: &str) -> bool {
    s.len() == 34
        && s.starts_with("h_")
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validate an `id` field from an incoming reply.
#[must_use]
pub fn reply_id(msg: &Value) -> Option<u64> {
    msg.get("id").and_then(Value::as_u64)
}

/// Closed error code of an `error` frame, if present.
#[must_use]
pub fn error_frame_code(msg: &Value) -> Option<BridgeErrorCode> {
    if str_field(msg, "type") != Some("error") {
        return None;
    }
    msg.get("error")
        .and_then(Value::as_str)
        .and_then(BridgeErrorCode::parse)
}

/// Token bucket matching ADR-0040 §2.5 (20 requests/s, burst 40).
#[derive(Clone, Debug)]
pub struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: std::time::Instant,
}

impl TokenBucket {
    #[must_use]
    pub fn new(rate: f64, burst: u32, now: std::time::Instant) -> Self {
        Self {
            rate: rate.max(0.0),
            burst: f64::from(burst),
            tokens: f64::from(burst),
            last: now,
        }
    }

    pub fn allow(&mut self, now: std::time::Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Build a `hello_ack` frame.
#[must_use]
pub fn hello_ack_error(code: BridgeErrorCode) -> Value {
    json!({"v": 1, "type": "hello_ack", "proto": PROTO, "ok": false, "error": code.name()})
}

#[must_use]
pub fn hello_ack_ok(name_salt: &str, enabled: bool) -> Value {
    json!({"v": 1, "type": "hello_ack", "proto": PROTO, "ok": true,
           "name_salt": name_salt, "enabled": enabled})
}

/// Build an `error` frame with `id` 0 (malformed input).
#[must_use]
pub fn error_frame(id: u64, code: BridgeErrorCode) -> Value {
    json!({"v": 1, "type": "error", "id": id, "error": code.name()})
}

/// Build a `resolve` frame.
#[must_use]
pub fn resolve_frame(
    id: u64,
    origin: &str,
    descriptor: &Value,
    intent: &str,
    deadline_ms: u16,
) -> Value {
    json!({"v": 1, "type": "resolve", "id": id, "origin": origin,
           "descriptor": descriptor, "intent": intent, "deadline_ms": deadline_ms})
}

/// Build a `dispatch` frame.
#[must_use]
pub fn dispatch_frame(id: u64, handle: &str, recipe: &str, deadline_ms: u16) -> Value {
    json!({"v": 1, "type": "dispatch", "id": id, "handle": handle,
           "recipe": recipe, "deadline_ms": deadline_ms})
}

/// Build a `release` frame.
#[must_use]
pub fn release_frame(id: u64, handle: &str, deadline_ms: u16) -> Value {
    json!({"v": 1, "type": "release", "id": id, "handle": handle, "deadline_ms": deadline_ms})
}

/// Build an `invalidate` frame.
#[must_use]
pub fn invalidate_frame(id: u64, deadline_ms: u16) -> Value {
    json!({"v": 1, "type": "invalidate", "id": id, "deadline_ms": deadline_ms})
}

/// Build a `ping` frame.
#[must_use]
pub fn ping_frame(id: u64, deadline_ms: u16) -> Value {
    json!({"v": 1, "type": "ping", "id": id, "deadline_ms": deadline_ms})
}

/// Build a `status` frame.
#[must_use]
pub fn status_frame(id: u64, deadline_ms: u16) -> Value {
    json!({"v": 1, "type": "status", "id": id, "deadline_ms": deadline_ms})
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn hello() -> Value {
        json!({
            "v": 1, "type": "hello", "proto": 1,
            "extension_id": FIREFOX_EXT_ID, "browser": "firefox", "version": "0.2.0",
            "private": false, "origins": ["https://example.com/*"]
        })
    }

    #[test]
    fn frames_are_length_prefixed_and_roundtrip_both_sync_and_async() {
        let msg = json!({"v": 1, "type": "ping", "id": 7});
        let bytes = encode_frame(&msg).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
            bytes.len() - 4
        );
        let (back, used) = parse_frame(&bytes, MAX_FRAME).unwrap();
        assert_eq!(back, msg);
        assert_eq!(used, bytes.len());
        let mut cur = Cursor::new(bytes.clone());
        assert_eq!(
            read_frame_sync(&mut cur, MAX_FRAME).unwrap(),
            Some(msg.clone())
        );
        assert_eq!(read_frame_sync(&mut cur, MAX_FRAME).unwrap(), None);
        let mut out = Vec::new();
        write_frame_sync(&mut out, &msg, MAX_NATIVE_OUT_FRAME).unwrap();
        assert_eq!(out, bytes);
        // Non-objects and oversized frames are rejected.
        assert_eq!(
            encode_frame(&json!([1, 2])),
            Err(BridgeErrorCode::Malformed)
        );
        let big = vec![b'x'; MAX_FRAME + 1];
        assert_eq!(
            parse_frame(&big, MAX_FRAME),
            Err(BridgeErrorCode::FrameTooLarge)
        );
        assert_eq!(
            parse_frame(&[0, 0, 0, 0], MAX_FRAME),
            Err(BridgeErrorCode::Malformed)
        );
        assert_eq!(
            parse_frame(&[1, 0, 0], MAX_FRAME),
            Err(BridgeErrorCode::Malformed)
        );
        assert_eq!(
            parse_frame(&[1, 0, 0, 0, b'{'], MAX_FRAME),
            Err(BridgeErrorCode::Malformed)
        );
        let huge = u32::try_from(MAX_FRAME + 1).unwrap().to_le_bytes().to_vec();
        assert_eq!(
            read_frame_sync(&mut Cursor::new(huge), MAX_FRAME),
            Err(BridgeErrorCode::FrameTooLarge)
        );
    }

    #[tokio::test]
    async fn async_frame_io_handles_fragmented_and_closed_streams() {
        use tokio::io::AsyncWriteExt;
        let msg = json!({"v": 1, "type": "pong", "id": 1, "ok": true});
        let bytes = encode_frame(&msg).unwrap();
        let (mut a, mut b) = tokio::io::duplex(4);
        let writer = tokio::spawn(async move {
            for chunk in bytes.chunks(2) {
                a.write_all(chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        let got = read_frame_async(&mut b, MAX_FRAME).await.unwrap();
        assert_eq!(got, Some(msg));
        writer.await.unwrap();
        let mut out = Vec::new();
        write_frame_async(&mut out, &json!({"v": 1, "type": "ping"}))
            .await
            .unwrap();
        let msg2 = json!({"v": 1, "type": "ping"});
        let bytes2 = encode_frame(&msg2).unwrap();
        let (mut wr, mut rd) = tokio::io::duplex(64);
        let t = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            wr.write_all(&bytes2).await.unwrap();
        });
        t.await.unwrap();
        let got = read_frame_async(&mut rd, MAX_FRAME).await.unwrap();
        assert_eq!(got, Some(msg2));
        let (mut empty_r, empty_w) = tokio::io::duplex(1);
        drop(empty_w);
        assert_eq!(
            read_frame_async(&mut empty_r, MAX_FRAME).await.unwrap(),
            None
        );
        let (mut bad_r, mut bad_w) = tokio::io::duplex(64);
        bad_w.write_all(&[2, 0, 0, 0, b'[', b']']).await.unwrap();
        drop(bad_w);
        assert_eq!(
            read_frame_async(&mut bad_r, MAX_FRAME).await,
            Err(BridgeErrorCode::Malformed)
        );
    }

    #[test]
    fn hello_validation_and_origin_credentials() {
        let h = validate_hello(&hello()).unwrap();
        assert_eq!(h.extension_id, FIREFOX_EXT_ID);
        assert_eq!(h.origins, vec!["https://example.com/*"]);
        let mut bad = hello();
        bad["proto"] = json!(70000);
        assert_eq!(validate_hello(&bad), Err(BridgeErrorCode::VersionMismatch));
        let mut bad = hello();
        bad["v"] = json!(2);
        assert_eq!(validate_hello(&bad), Err(BridgeErrorCode::Malformed));
        let mut bad = hello();
        bad["private"] = json!("no");
        assert_eq!(validate_hello(&bad), Err(BridgeErrorCode::Malformed));
        let mut bad = hello();
        bad["origins"] = json!(vec!["https://a.test/*"; 65]);
        assert_eq!(validate_hello(&bad), Err(BridgeErrorCode::Malformed));
        let mut bad = hello();
        bad["extension_id"] = json!("");
        assert_eq!(validate_hello(&bad), Err(BridgeErrorCode::Malformed));
        assert_eq!(
            validate_hello(&json!({"v": 1})),
            Err(BridgeErrorCode::Malformed)
        );
    }

    #[test]
    fn origins_patterns_and_urls_fail_closed() {
        assert_eq!(
            validate_origin("https://example.com:8443"),
            Ok("https://example.com:8443")
        );
        assert_eq!(
            validate_origin("http://[::1]:8080"),
            Ok("http://[::1]:8080")
        );
        for bad in [
            "",
            "ftp://example.com",
            "https://example.com/path",
            "https://user@example.com",
            "https://example.com?q=1",
            "https://example.com#frag",
            "https://example.com:0",
            "https://example.com:99999",
            "https://example.com:abc",
            "https://",
            "https://exa mple.com",
            "https://example.com\n",
        ] {
            assert!(validate_origin(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            origin_pattern("https://example.com:8443").unwrap(),
            "https://example.com/*"
        );
        assert!(origin_matches_pattern(
            "https://example.com/*",
            "https://example.com"
        ));
        assert!(!origin_matches_pattern(
            "https://*.example.com/*",
            "https://a.example.com"
        ));
        assert!(origin_matches_pattern(
            "https://example.com/*",
            "https://example.com:8443"
        ));
        assert!(!origin_matches_pattern(
            "https://example.com/*",
            "http://example.com"
        ));
        assert!(!origin_matches_pattern(
            "https://example.com/*",
            "https://other.com"
        ));
        assert!(!origin_matches_pattern("garbage", "https://example.com"));
        assert_eq!(
            origin_of_url("https://web.telegram.org/a/chat?x=1#f").as_deref(),
            Some("https://web.telegram.org")
        );
        assert_eq!(
            origin_of_url("http://localhost:8080/p"),
            Some("http://localhost:8080".to_owned())
        );
        assert_eq!(origin_of_url("about:blank"), None);
        assert_eq!(origin_of_url("file:///etc/passwd"), None);
        assert_eq!(origin_of_url("https://user:pw@example.com/"), None);
        assert_eq!(origin_of_url("https://example.com:99999/"), None);
    }

    #[test]
    fn descriptors_accept_only_bounded_structural_facts() {
        let good = json!({
            "tag": "button", "id": "send", "classes": ["btn", "primary"],
            "role": "button", "ancestors": [{"tag": "div", "id": "compose", "classes": ["input"]}],
            "sibling_index": 3, "name_hash": "a".repeat(64)
        });
        assert_eq!(validate_descriptor(&good), Ok(()));
        for bad in [
            json!({"tag": "button", "selector": ".x"}),
            json!({"tag": "BUTTON"}),
            json!({"tag": "button", "classes": ["bad class"]}),
            json!({"tag": "button", "classes": vec!["a"; 17]}),
            json!({"tag": "button", "ancestors": vec![json!({"tag": "div"}); 5]}),
            json!({"tag": "button", "ancestors": [{"tag": "div", "text": "secret"}]}),
            json!({"tag": "button", "sibling_index": 100_001}),
            json!({"tag": "button", "name_hash": "Z".repeat(64)}),
            json!({"tag": "button", "id": 7}),
            json!([]),
        ] {
            assert_eq!(
                validate_descriptor(&bad),
                Err(BridgeErrorCode::BadDescriptor),
                "{bad}"
            );
        }
        let mut desc = BridgeDescriptor {
            tag: Arc::from("button"),
            id: Arc::from("send"),
            classes: vec![Arc::from("btn")].into_iter().collect(),
            role: Arc::from("button"),
            ancestors: vec![BridgeAncestor {
                tag: Arc::from("div"),
                id: Arc::from("compose"),
                classes: vec![Arc::from("input")].into_iter().collect(),
            }]
            .into_iter()
            .collect(),
            sibling_index: 2,
            name_hash: Arc::from("b".repeat(64)),
        };
        let v = descriptor_json(&desc).unwrap();
        assert_eq!(validate_descriptor(&v), Ok(()));
        assert_eq!(descriptor_parts(&desc)["tag"], "button");
        desc.tag = Arc::from("BAD");
        assert_eq!(descriptor_json(&desc), Err(BridgeErrorCode::BadDescriptor));
    }

    #[test]
    fn name_hash_normalises_whitespace_and_matches_the_extension() {
        assert_eq!(
            name_hash("s", "  hello   world\t"),
            "55f74ba4773e68140ec768768be70e667a8893b7a011a70c9cd5897bd58147be"
        );
        assert_eq!(normalize_name(" a\n b "), "a b");
        assert_eq!(normalize_name(""), "");
    }

    #[test]
    fn resolve_dispatch_and_generic_replies_validate_closed_fields() {
        let rect = json!({"x": 1.0, "y": 2.0, "width": 3.0, "height": 4.0});
        let ok = json!({
            "v": 1, "type": "resolved", "id": 1, "ok": true,
            "handle": "h_0123456789abcdef0123456789abcdef", "rect": rect.clone(),
            "flags": {"visible": true, "hitTest": true}, "state": {"checked": true, "activeElement": "self"}
        });
        assert_eq!(
            validate_resolve_reply(&ok),
            Ok(ResolvedReply::Handle(
                "h_0123456789abcdef0123456789abcdef".to_owned()
            ))
        );
        for bad in [
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_bad","rect":rect}),
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_0123456789abcdef0123456789abcdef"}),
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_0123456789abcdef0123456789abcdef","rect":rect,"text":"secret"}),
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_0123456789abcdef0123456789abcdef","rect":json!({"x":0,"y":0,"width":-1,"height":1})}),
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_0123456789abcdef0123456789abcdef","rect":rect,"flags":{"selector":true}}),
            json!({"v":1,"type":"resolved","id":1,"ok":true,"handle":"h_0123456789abcdef0123456789abcdef","rect":rect,"state":{"ariaChecked":"maybe"}}),
            json!({"v":1,"type":"resolved","id":"1","ok":false,"error":"NotFound"}),
            json!({"v":1,"type":"resolved","id":1,"ok":false,"error":"Nope"}),
        ] {
            assert_eq!(
                validate_resolve_reply(&bad),
                Err(BridgeErrorCode::Malformed),
                "{bad}"
            );
        }
        let err = json!({"v":1,"type":"resolved","id":1,"ok":false,"error":"NotFound"});
        assert_eq!(
            validate_resolve_reply(&err),
            Ok(ResolvedReply::Error(BridgeErrorCode::NotFound))
        );

        let disp = json!({
            "v": 1, "type": "dispatched", "id": 2, "ok": true,
            "delivered": true, "cancelled": false, "focused": true,
            "state": {"ariaExpanded": "true"}, "rect": rect
        });
        assert_eq!(
            validate_dispatch_reply(&disp),
            Ok(DispatchReply::Dispatched(Dispatched {
                delivered: true,
                cancelled: false,
                focused: true
            }))
        );
        let mut bad = disp.clone();
        bad["name"] = json!("secret");
        assert_eq!(
            validate_dispatch_reply(&bad),
            Err(BridgeErrorCode::Malformed)
        );
        let mut bad = disp.clone();
        bad["delivered"] = json!("yes");
        assert_eq!(
            validate_dispatch_reply(&bad),
            Err(BridgeErrorCode::Malformed)
        );
        let err = json!({"v":1,"type":"dispatched","id":2,"ok":false,"error":"Covered"});
        assert_eq!(
            validate_dispatch_reply(&err),
            Ok(DispatchReply::Error(BridgeErrorCode::Covered))
        );
        assert_eq!(
            validate_generic_reply(
                &json!({"v":1,"type":"released","id":3,"ok":true}),
                "released"
            ),
            Ok(Ok(()))
        );
        assert_eq!(
            validate_generic_reply(
                &json!({"v":1,"type":"released","id":3,"ok":false,"error":"BadHandle"}),
                "released"
            ),
            Ok(Err(BridgeErrorCode::BadHandle))
        );
        assert_eq!(
            validate_generic_reply(&json!({"v":1,"type":"pong","id":3}), "released"),
            Err(BridgeErrorCode::Malformed)
        );
        assert_eq!(
            error_frame_code(&json!({"v":1,"type":"error","id":0,"error":"BadRecipe"})),
            Some(BridgeErrorCode::BadRecipe)
        );
        assert_eq!(reply_id(&json!({"id": 9})), Some(9));
        assert!(valid_handle("h_0123456789abcdef0123456789abcdef"));
        assert!(!valid_handle("h_0123456789ABCDEF0123456789abcdef"));
        assert_eq!(hello_ack_ok("salt", true)["enabled"], true);
        assert_eq!(
            hello_ack_error(BridgeErrorCode::Private)["error"],
            "Private"
        );
        assert_eq!(error_frame(4, BridgeErrorCode::Busy)["id"], 4);
    }

    #[test]
    fn token_bucket_enforces_burst_and_refill() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(2.0, 2, t0);
        assert!(b.allow(t0));
        assert!(b.allow(t0));
        assert!(!b.allow(t0));
        assert!(b.allow(t0 + Duration::from_millis(500)));
        assert!(!b.allow(t0 + Duration::from_millis(500)));
        assert!(b.allow(t0 + Duration::from_millis(1000)));
        // Refill caps at burst: a long idle does not bank more than the burst.
        assert!(b.allow(t0 + Duration::from_secs(10)));
        assert!(b.allow(t0 + Duration::from_secs(10)));
        assert!(!b.allow(t0 + Duration::from_secs(10)));
    }

    #[test]
    fn frame_builders_carry_only_closed_fields() {
        let r = resolve_frame(
            1,
            "https://example.com",
            &json!({"tag": "a"}),
            "primary",
            150,
        );
        assert_eq!(r["type"], "resolve");
        assert_eq!(r["deadline_ms"], 150);
        assert_eq!(
            dispatch_frame(2, "h_0123456789abcdef0123456789abcdef", "click", 50)["recipe"],
            "click"
        );
        assert_eq!(
            release_frame(3, "h_0123456789abcdef0123456789abcdef", 50)["type"],
            "release"
        );
        assert_eq!(invalidate_frame(4, 50)["type"], "invalidate");
        assert_eq!(ping_frame(5, 50)["type"], "ping");
        assert_eq!(status_frame(6, 50)["type"], "status");
    }
}
