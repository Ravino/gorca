// SPDX-License-Identifier: GPL-3.0-or-later
//! Contract v1 wire codec for the AF_UNIX transport (ADR-0014 section 4.5).
//!
//! Framing: `magic[4]="GAK1" | version u16 LE (=1) | kind u8 | flags u8 | len u32 LE |
//! payload[len]`. Payloads are strict JSON (`deny_unknown_fields`): a typo or wrong contract
//! version is a protocol error, not silent garbage. Header and payload lengths are checked before
//! allocation (`check_frame_len`), UTF-8 is validated by `serde_json`, and every decoded string
//! stays untrusted. Diagnostics never include payload text.

use std::fmt;
use std::ops::Range;

use gorca_sem_accesskit::{
    CONTRACT_VERSION, Current, Expanded, InvalidKind, Limits, LivePoliteness, LiveProps,
    LiveRelevant, NameFromKind, NodeId, NodeProps, NodeUpdate, Orientation, PopupKind, RectF,
    STATE_ACTIVE, STATE_BUSY, STATE_COLLAPSED, STATE_DISABLED, STATE_EXPANDED, STATE_FOCUSABLE,
    STATE_FOCUSED, STATE_HAS_POPUP, STATE_HIDDEN, STATE_INVALID, STATE_MANAGES_DESCENDANTS,
    STATE_MIXED, STATE_MODAL, STATE_MULTILINE, STATE_OFFSCREEN, STATE_READ_ONLY, STATE_REQUIRED,
    STATE_SELECTABLE, STATE_SELECTED, STATE_TOGGLED, STATE_TRANSIENT, STATE_VISITED, Sort,
    TextData, TextLine, Toggled, TreeId, TreeInfo, TreeUpdate, ValueData, WindowInfo,
    check_frame_len,
};
use serde::{Deserialize, Serialize};

/// Frame magic of contract v1.
pub const MAGIC: &[u8; 4] = b"GAK1";
/// Header length in bytes (`magic + version + kind + flags + len`).
pub const HEADER_LEN: usize = 12;
/// Framing version spoken by this codec.
pub const WIRE_VERSION: u16 = 1;
/// Maximum Hello payload (ADR-0014 section 4.5).
pub const HELLO_MAX: usize = 64 * 1024;

/// Kind byte of a v1 frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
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

/// A framing or strict-decoding refusal. Carries no payload text.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProtocolError {
    #[error("bad frame magic")]
    BadMagic,
    #[error("unsupported framing version")]
    UnsupportedVersion,
    #[error("unknown frame kind")]
    UnknownKind,
    #[error("unknown frame flags")]
    BadFlags,
    #[error("frame payload exceeds the limit")]
    FrameTooLarge,
    #[error("hello payload exceeds 64 KiB")]
    HelloTooLarge,
    #[error("malformed JSON payload")]
    MalformedJson,
    #[error("unsupported contract protocol version")]
    UnsupportedProtocol,
    #[error("invalid field value")]
    InvalidField,
    #[error("truncated frame")]
    Truncated,
    #[error("update carries too many nodes")]
    TooManyNodes,
}

/// The Hello payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hello {
    pub protocol: u32,
    pub app_name: Option<String>,
    pub toolkit: Option<String>,
    pub producer: Option<String>,
}

impl Hello {
    /// A hello for the current contract version.
    pub fn new(app_name: Option<&str>, toolkit: Option<&str>) -> Hello {
        Hello {
            protocol: u32::from(CONTRACT_VERSION),
            app_name: app_name.map(str::to_owned),
            toolkit: toolkit.map(str::to_owned),
            producer: None,
        }
    }
}

/// The Close payload.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Close {
    pub reason: Option<String>,
}

/// One action frame connector -> producer (fire-and-forget, no reply frame in v1).
#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActionFrame {
    pub tree: u64,
    pub node: u64,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<(u32, u32)>,
}

impl fmt::Debug for ActionFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for ActionFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionFrame")
            .field("tree", &self.tree)
            .field("node", &self.node)
            .field("action_bytes", &self.action.len())
            .field("has_text", &self.text.is_some())
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

/// A decoded header: kind and payload length (checked against the limits first).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Header {
    pub kind: FrameKind,
    pub len: usize,
}

/// Decode a v1 header, checking magic/version/kind/flags and the length limits before any
/// payload allocation.
pub fn decode_header(header: &[u8; HEADER_LEN], limits: &Limits) -> Result<Header, ProtocolError> {
    if &header[0..4] != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != WIRE_VERSION {
        return Err(ProtocolError::UnsupportedVersion);
    }
    let kind = FrameKind::from_u8(header[6]).ok_or(ProtocolError::UnknownKind)?;
    if header[7] != 0 {
        return Err(ProtocolError::BadFlags);
    }
    let len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let len = usize::try_from(len).map_err(|_| ProtocolError::FrameTooLarge)?;
    check_frame_len(len, limits).map_err(|_| ProtocolError::FrameTooLarge)?;
    if kind == FrameKind::Hello && len > HELLO_MAX {
        return Err(ProtocolError::HelloTooLarge);
    }
    Ok(Header { kind, len })
}

/// Encode a header for `kind` and `payload`.
pub fn encode_header(kind: FrameKind, payload: &[u8]) -> Result<[u8; HEADER_LEN], ProtocolError> {
    let len = u32::try_from(payload.len()).map_err(|_| ProtocolError::FrameTooLarge)?;
    let mut out = [0u8; HEADER_LEN];
    out[0..4].copy_from_slice(MAGIC);
    out[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
    out[6] = kind.as_u8();
    out[7] = 0;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

/// Encode one complete frame.
pub fn encode_frame(kind: FrameKind, payload: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    let header = encode_header(kind, payload)?;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(payload);
    Ok(out)
}

#[derive(Serialize)]
struct WireHelloRef<'a> {
    protocol: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    toolkit: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    producer: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireHello {
    protocol: u32,
    #[serde(default)]
    app_name: Option<String>,
    #[serde(default)]
    toolkit: Option<String>,
    #[serde(default)]
    producer: Option<String>,
}

/// Encode a Hello frame.
pub fn encode_hello_frame(hello: &Hello) -> Result<Vec<u8>, ProtocolError> {
    let body = serde_json::to_vec(&WireHelloRef {
        protocol: hello.protocol,
        app_name: hello.app_name.as_deref(),
        toolkit: hello.toolkit.as_deref(),
        producer: hello.producer.as_deref(),
    })
    .map_err(|_| ProtocolError::MalformedJson)?;
    if body.len() > HELLO_MAX {
        return Err(ProtocolError::HelloTooLarge);
    }
    encode_frame(FrameKind::Hello, &body)
}

/// Decode a Hello JSON payload.
pub fn decode_hello(payload: &[u8]) -> Result<Hello, ProtocolError> {
    if payload.len() > HELLO_MAX {
        return Err(ProtocolError::HelloTooLarge);
    }
    let wire: WireHello =
        serde_json::from_slice(payload).map_err(|_| ProtocolError::MalformedJson)?;
    if wire.protocol != u32::from(CONTRACT_VERSION) {
        return Err(ProtocolError::UnsupportedProtocol);
    }
    Ok(Hello {
        protocol: wire.protocol,
        app_name: wire.app_name,
        toolkit: wire.toolkit,
        producer: wire.producer,
    })
}

#[derive(Serialize)]
struct WireCloseRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireClose {
    #[serde(default)]
    reason: Option<String>,
}

/// Encode a Close frame.
pub fn encode_close_frame(close: &Close) -> Result<Vec<u8>, ProtocolError> {
    let body = serde_json::to_vec(&WireCloseRef {
        reason: close.reason.as_deref(),
    })
    .map_err(|_| ProtocolError::MalformedJson)?;
    encode_frame(FrameKind::Close, &body)
}

/// Decode a Close JSON payload.
pub fn decode_close(payload: &[u8]) -> Result<Close, ProtocolError> {
    let wire: WireClose =
        serde_json::from_slice(payload).map_err(|_| ProtocolError::MalformedJson)?;
    Ok(Close {
        reason: wire.reason,
    })
}

/// Encode an Action JSON payload (without header; the writer adds the frame header).
pub fn encode_action_payload(action: &ActionFrame) -> Result<Vec<u8>, ProtocolError> {
    serde_json::to_vec(action).map_err(|_| ProtocolError::MalformedJson)
}

/// Encode a complete Action frame.
pub fn encode_action_frame(action: &ActionFrame) -> Result<Vec<u8>, ProtocolError> {
    let body = encode_action_payload(action)?;
    encode_frame(FrameKind::Action, &body)
}

// ---------------------------------------------------------------------------------------------
// TreeUpdate JSON DTOs (strict; wire representation mirrors the golden fixtures)
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
enum WireStates {
    Mask(u64),
    Names(Vec<String>),
}

fn state_bits(name: &str) -> u64 {
    match name {
        "FOCUSED" => STATE_FOCUSED,
        "FOCUSABLE" => STATE_FOCUSABLE,
        "DISABLED" => STATE_DISABLED,
        "HIDDEN" => STATE_HIDDEN,
        "SELECTED" => STATE_SELECTED,
        "TOGGLED" => STATE_TOGGLED,
        "EXPANDED" => STATE_EXPANDED,
        "COLLAPSED" => STATE_COLLAPSED,
        "READ_ONLY" => STATE_READ_ONLY,
        "REQUIRED" => STATE_REQUIRED,
        "INVALID" => STATE_INVALID,
        "BUSY" => STATE_BUSY,
        "MODAL" => STATE_MODAL,
        "MULTILINE" => STATE_MULTILINE,
        "HAS_POPUP" => STATE_HAS_POPUP,
        "ACTIVE" => STATE_ACTIVE,
        "VISITED" => STATE_VISITED,
        "OFFSCREEN" => STATE_OFFSCREEN,
        "MIXED" => STATE_MIXED,
        "SELECTABLE" => STATE_SELECTABLE,
        "TRANSIENT" => STATE_TRANSIENT,
        "MANAGES_DESCENDANTS" => STATE_MANAGES_DESCENDANTS,
        _ => 0,
    }
}

impl WireStates {
    fn bits_and_unknown(&self) -> (u64, u32) {
        match self {
            WireStates::Mask(m) => (*m, 0),
            WireStates::Names(names) => {
                let mut bits = 0u64;
                let mut unknown = 0u32;
                for name in names {
                    let bit = state_bits(name);
                    if bit == 0 {
                        unknown = unknown.saturating_add(1);
                    } else {
                        bits |= bit;
                    }
                }
                (bits, unknown)
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireValueObj {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    current: Option<f64>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    step: Option<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireValue {
    Text(String),
    Obj(WireValueObj),
}

fn convert_value(v: WireValue) -> Result<ValueData, ProtocolError> {
    match v {
        WireValue::Text(s) => Ok(ValueData::Text(s)),
        WireValue::Obj(o) => {
            if let Some(text) = o.text {
                if o.current.is_some() || o.min.is_some() || o.max.is_some() || o.step.is_some() {
                    return Err(ProtocolError::InvalidField);
                }
                return Ok(ValueData::Text(text));
            }
            let current = o.current.ok_or(ProtocolError::InvalidField)?;
            let min = o.min.ok_or(ProtocolError::InvalidField)?;
            let max = o.max.ok_or(ProtocolError::InvalidField)?;
            Ok(ValueData::Range {
                current,
                min,
                max,
                step: o.step,
            })
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RangeObj {
    start: u32,
    end: u32,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireRange {
    Obj(RangeObj),
    Arr([u32; 2]),
}

fn convert_range(r: WireRange) -> Range<u32> {
    match r {
        WireRange::Obj(o) => o.start..o.end,
        WireRange::Arr([a, b]) => a..b,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireText {
    value: String,
    #[serde(default)]
    word_starts: Option<Vec<u32>>,
    #[serde(default)]
    caret: Option<u32>,
    #[serde(default)]
    selections: Vec<WireRange>,
    #[serde(default)]
    lines: Option<Vec<WireLine>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireLine {
    #[serde(default)]
    range: Option<WireRange>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    bounds: Option<RectFWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RectFWire {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl RectFWire {
    fn into_rect(self) -> RectF {
        RectF {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }
}

fn convert_text(t: WireText) -> TextData {
    TextData {
        value: t.value,
        word_starts: t.word_starts,
        caret: t.caret,
        selections: t.selections.into_iter().map(convert_range).collect(),
        lines: t.lines.map(|lines| {
            lines
                .into_iter()
                .map(|l| TextLine {
                    range: l.range.map_or(0..0, convert_range),
                    text: l.text,
                    bounds: l.bounds.map(RectFWire::into_rect),
                })
                .collect()
        }),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum OrientationWire {
    Horizontal,
    Vertical,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SortWire {
    None,
    Ascending,
    Descending,
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CurrentWire {
    No,
    True,
    Page,
    Step,
    Location,
    Date,
    Time,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum InvalidWire {
    True,
    Grammar,
    Spelling,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PopupWire {
    Menu,
    Listbox,
    Tree,
    Grid,
    Dialog,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToggledWire {
    Off,
    On,
    Mixed,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExpandedWire {
    Collapsed,
    Expanded,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum NameFromWire {
    None,
    Content,
    Author,
    Placeholder,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PolitenessWire {
    Off,
    Polite,
    Assertive,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireLive {
    #[serde(default)]
    politeness: Option<PolitenessWire>,
    #[serde(default)]
    atomic: bool,
    #[serde(default)]
    relevant: Vec<String>,
    #[serde(default)]
    root: bool,
}

fn convert_live(l: WireLive) -> Result<LiveProps, ProtocolError> {
    let politeness = match l.politeness.unwrap_or(PolitenessWire::Off) {
        PolitenessWire::Off => LivePoliteness::Off,
        PolitenessWire::Polite => LivePoliteness::Polite,
        PolitenessWire::Assertive => LivePoliteness::Assertive,
    };
    let mut relevant = LiveRelevant::default();
    for item in &l.relevant {
        match item.as_str() {
            "additions" => relevant.additions = true,
            "removals" => relevant.removals = true,
            "text" => relevant.text = true,
            _ => return Err(ProtocolError::InvalidField),
        }
    }
    Ok(LiveProps {
        politeness,
        atomic: l.atomic,
        relevant,
        root: l.root,
    })
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct WireProps {
    #[serde(default)]
    orientation: Option<OrientationWire>,
    #[serde(default)]
    level: Option<u32>,
    #[serde(default)]
    pos_in_set: Option<u32>,
    #[serde(default)]
    set_size: Option<u32>,
    #[serde(default)]
    row: Option<u32>,
    #[serde(default)]
    column: Option<u32>,
    #[serde(default)]
    row_span: Option<u32>,
    #[serde(default)]
    column_span: Option<u32>,
    #[serde(default)]
    sort: Option<SortWire>,
    #[serde(default)]
    live: Option<WireLive>,
    #[serde(default)]
    current: Option<CurrentWire>,
    #[serde(default)]
    invalid: Option<InvalidWire>,
    #[serde(default)]
    has_popup: Option<PopupWire>,
    #[serde(default)]
    toggled: Option<ToggledWire>,
    #[serde(default)]
    expanded: Option<ExpandedWire>,
    #[serde(default)]
    keyshortcuts: Option<String>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    role_description: Option<String>,
    #[serde(default)]
    value_text: Option<String>,
    #[serde(default)]
    name_from: Option<NameFromWire>,
    #[serde(default)]
    multiselectable: Option<bool>,
    #[serde(default)]
    secret: Option<bool>,
}

fn convert_props(p: WireProps) -> Result<NodeProps, ProtocolError> {
    Ok(NodeProps {
        orientation: p.orientation.map(|o| match o {
            OrientationWire::Horizontal => Orientation::Horizontal,
            OrientationWire::Vertical => Orientation::Vertical,
        }),
        level: p.level,
        pos_in_set: p.pos_in_set,
        set_size: p.set_size,
        row: p.row,
        column: p.column,
        row_span: p.row_span,
        column_span: p.column_span,
        sort: p.sort.map(|s| match s {
            SortWire::None => Sort::None,
            SortWire::Ascending => Sort::Ascending,
            SortWire::Descending => Sort::Descending,
            SortWire::Other => Sort::Other,
        }),
        live: p.live.map(convert_live).transpose()?,
        current: p.current.map(|c| match c {
            CurrentWire::No => Current::No,
            CurrentWire::True => Current::True,
            CurrentWire::Page => Current::Page,
            CurrentWire::Step => Current::Step,
            CurrentWire::Location => Current::Location,
            CurrentWire::Date => Current::Date,
            CurrentWire::Time => Current::Time,
        }),
        invalid: p.invalid.map(|i| match i {
            InvalidWire::True => InvalidKind::True,
            InvalidWire::Grammar => InvalidKind::Grammar,
            InvalidWire::Spelling => InvalidKind::Spelling,
        }),
        has_popup: p.has_popup.map(|h| match h {
            PopupWire::Menu => PopupKind::Menu,
            PopupWire::Listbox => PopupKind::Listbox,
            PopupWire::Tree => PopupKind::Tree,
            PopupWire::Grid => PopupKind::Grid,
            PopupWire::Dialog => PopupKind::Dialog,
        }),
        toggled: p.toggled.map(|t| match t {
            ToggledWire::Off => Toggled::Off,
            ToggledWire::On => Toggled::On,
            ToggledWire::Mixed => Toggled::Mixed,
        }),
        expanded: p.expanded.map(|e| match e {
            ExpandedWire::Collapsed => Expanded::Collapsed,
            ExpandedWire::Expanded => Expanded::Expanded,
        }),
        keyshortcuts: p.keyshortcuts,
        placeholder: p.placeholder,
        role_description: p.role_description,
        value_text: p.value_text,
        name_from: p.name_from.map(|n| match n {
            NameFromWire::None => NameFromKind::None,
            NameFromWire::Content => NameFromKind::Content,
            NameFromWire::Author => NameFromKind::Author,
            NameFromWire::Placeholder => NameFromKind::Placeholder,
        }),
        multiselectable: p.multiselectable,
        secret: p.secret,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireNode {
    id: u64,
    role: String,
    #[serde(default)]
    states: Option<WireStates>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    value: Option<WireValue>,
    #[serde(default)]
    bounds: Option<RectFWire>,
    #[serde(default)]
    children: Vec<u64>,
    #[serde(default)]
    actions: Vec<String>,
    #[serde(default)]
    text: Option<WireText>,
    #[serde(default)]
    props: WireProps,
    #[serde(default)]
    accessible_id: Option<String>,
}

impl WireNode {
    fn into_update(self) -> Result<NodeUpdate, ProtocolError> {
        let (states, unknown_state_names) = self.states.map_or((0, 0), |s| s.bits_and_unknown());
        Ok(NodeUpdate {
            id: NodeId(self.id),
            role: self.role,
            states,
            unknown_state_names,
            label: self.label,
            description: self.description,
            value: self.value.map(convert_value).transpose()?,
            bounds: self.bounds.map(RectFWire::into_rect),
            children: self.children.into_iter().map(NodeId).collect(),
            actions: self.actions,
            text: self.text.map(convert_text),
            props: convert_props(self.props)?,
            accessible_id: self.accessible_id,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireWindow {
    #[serde(default)]
    title: String,
    origin: (f64, f64),
    size: (f64, f64),
    #[serde(default)]
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTreeInfo {
    id: u64,
    root: u64,
    #[serde(default)]
    app_name: Option<String>,
    #[serde(default)]
    toolkit: Option<String>,
    #[serde(default)]
    window: Option<WireWindow>,
    #[serde(default)]
    scale: Option<f64>,
    #[serde(default)]
    full: bool,
}

impl WireTreeInfo {
    fn into_info(self) -> TreeInfo {
        TreeInfo {
            id: TreeId(self.id),
            root: NodeId(self.root),
            app_name: self.app_name,
            toolkit: self.toolkit,
            window: self.window.map(|w| WindowInfo {
                title: w.title,
                origin: w.origin,
                size: w.size,
                active: w.active,
            }),
            scale: self.scale,
            full: self.full,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTreeUpdate {
    #[serde(default)]
    tree: Option<WireTreeInfo>,
    nodes: Vec<WireNode>,
    #[serde(default)]
    focus: Option<u64>,
    #[serde(default)]
    removed: Vec<u64>,
}

const MAX_WIRE_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;

/// A streaming JSON precheck that counts the top-level `nodes` array and bounds every string
/// and array before `serde_json` materialises the full tree (M-2). It validates enough JSON
/// syntax to count accurately; `serde_json` remains the strict schema decoder afterwards.
struct JsonPrecheck<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_nodes: usize,
    max_array: usize,
}

impl<'a> JsonPrecheck<'a> {
    fn new(payload: &'a [u8], limits: &Limits) -> JsonPrecheck<'a> {
        JsonPrecheck {
            bytes: payload,
            pos: 0,
            max_nodes: limits.max_update_nodes,
            max_array: limits.max_tree_nodes.max(limits.max_update_nodes).max(1024),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn take(&mut self) -> Result<u8, ProtocolError> {
        let b = self.peek().ok_or(ProtocolError::MalformedJson)?;
        self.pos += 1;
        Ok(b)
    }

    fn expect(&mut self, want: u8) -> Result<(), ProtocolError> {
        if self.take()? == want {
            Ok(())
        } else {
            Err(ProtocolError::MalformedJson)
        }
    }

    fn hex4(&mut self) -> Result<u16, ProtocolError> {
        let mut v = 0u16;
        for _ in 0..4 {
            let b = self.take()?;
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a') + 10,
                b'A'..=b'F' => u16::from(b - b'A') + 10,
                _ => return Err(ProtocolError::MalformedJson),
            };
            v = (v << 4) | digit;
        }
        Ok(v)
    }

    fn escape_into(out: &mut Vec<u8>, esc: u8) -> Result<bool, ProtocolError> {
        match esc {
            b'"' | b'\\' | b'/' => {
                out.push(esc);
                Ok(false)
            }
            b'b' => {
                out.push(0x08);
                Ok(false)
            }
            b'f' => {
                out.push(0x0c);
                Ok(false)
            }
            b'n' => {
                out.push(b'\n');
                Ok(false)
            }
            b'r' => {
                out.push(b'\r');
                Ok(false)
            }
            b't' => {
                out.push(b'\t');
                Ok(false)
            }
            b'u' => Ok(true),
            _ => Err(ProtocolError::MalformedJson),
        }
    }

    /// Scan one JSON string. `decode` returns its unescaped UTF-8 bytes (used for top-level
    /// keys); otherwise only length and syntax are checked.
    fn scan_string(&mut self, decode: bool) -> Result<Vec<u8>, ProtocolError> {
        self.expect(b'"')?;
        let start = self.pos;
        let mut out = Vec::new();
        loop {
            if self.pos.saturating_sub(start) > MAX_WIRE_STRING_BYTES {
                return Err(ProtocolError::InvalidField);
            }
            let b = self.take()?;
            match b {
                b'"' => {
                    if decode {
                        return Ok(out);
                    }
                    return Ok(Vec::new());
                }
                0..=0x1f => return Err(ProtocolError::MalformedJson),
                b'\\' => {
                    let esc = self.take()?;
                    let needs_hex = Self::escape_into(&mut out, esc)?;
                    if needs_hex {
                        let cu = self.hex4()?;
                        let scalar = if (0xD800..=0xDBFF).contains(&cu) {
                            if self.take()? != b'\\' || self.take()? != b'u' {
                                return Err(ProtocolError::MalformedJson);
                            }
                            let low = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(ProtocolError::MalformedJson);
                            }
                            0x10000 + ((u32::from(cu - 0xD800) << 10) | u32::from(low - 0xDC00))
                        } else if (0xDC00..=0xDFFF).contains(&cu) {
                            return Err(ProtocolError::MalformedJson);
                        } else {
                            u32::from(cu)
                        };
                        let ch = char::from_u32(scalar).ok_or(ProtocolError::MalformedJson)?;
                        if decode {
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                    }
                }
                _ => {
                    if decode {
                        out.push(b);
                    }
                }
            }
        }
    }

    fn scan_key(&mut self) -> Result<String, ProtocolError> {
        let bytes = self.scan_string(true)?;
        String::from_utf8(bytes).map_err(|_| ProtocolError::MalformedJson)
    }

    fn skip_literal(&mut self, lit: &[u8]) -> Result<(), ProtocolError> {
        for &want in lit {
            self.expect(want)?;
        }
        Ok(())
    }

    fn skip_number(&mut self) -> Result<(), ProtocolError> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut digits = 0usize;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
            digits += 1;
        }
        if digits == 0 {
            return Err(ProtocolError::MalformedJson);
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let mut frac = 0usize;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
                frac += 1;
            }
            if frac == 0 {
                return Err(ProtocolError::MalformedJson);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut exp = 0usize;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
                exp += 1;
            }
            if exp == 0 {
                return Err(ProtocolError::MalformedJson);
            }
        }
        Ok(())
    }

    fn skip_array(&mut self, depth: usize) -> Result<(), ProtocolError> {
        if depth > MAX_JSON_DEPTH {
            return Err(ProtocolError::InvalidField);
        }
        self.expect(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        let mut count = 0usize;
        loop {
            count += 1;
            if count > self.max_array {
                return Err(ProtocolError::InvalidField);
            }
            self.skip_value(depth)?;
            self.skip_ws();
            match self.take()? {
                b',' => self.skip_ws(),
                b']' => return Ok(()),
                _ => return Err(ProtocolError::MalformedJson),
            }
        }
    }

    fn skip_object(&mut self, depth: usize) -> Result<(), ProtocolError> {
        if depth > MAX_JSON_DEPTH {
            return Err(ProtocolError::InvalidField);
        }
        self.expect(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let _ = self.scan_string(false)?;
            self.skip_ws();
            self.expect(b':')?;
            self.skip_value(depth)?;
            self.skip_ws();
            match self.take()? {
                b',' => self.skip_ws(),
                b'}' => return Ok(()),
                _ => return Err(ProtocolError::MalformedJson),
            }
        }
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), ProtocolError> {
        self.skip_ws();
        let b = self.peek().ok_or(ProtocolError::MalformedJson)?;
        match b {
            b'"' => {
                let _ = self.scan_string(false)?;
                Ok(())
            }
            b'{' => self.skip_object(depth.saturating_add(1)),
            b'[' => self.skip_array(depth.saturating_add(1)),
            b't' => self.skip_literal(b"true"),
            b'f' => self.skip_literal(b"false"),
            b'n' => self.skip_literal(b"null"),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _ => Err(ProtocolError::MalformedJson),
        }
    }

    fn scan_counted_array(&mut self, max: usize, depth: usize) -> Result<usize, ProtocolError> {
        if depth > MAX_JSON_DEPTH {
            return Err(ProtocolError::InvalidField);
        }
        self.expect(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            if count >= max {
                return Err(ProtocolError::TooManyNodes);
            }
            count += 1;
            self.skip_value(depth)?;
            self.skip_ws();
            match self.take()? {
                b',' => self.skip_ws(),
                b']' => return Ok(count),
                _ => return Err(ProtocolError::MalformedJson),
            }
        }
    }

    fn check(&mut self) -> Result<(), ProtocolError> {
        self.skip_ws();
        self.expect(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
        } else {
            loop {
                let key = self.scan_key()?;
                self.skip_ws();
                self.expect(b':')?;
                self.skip_ws();
                match key.as_str() {
                    "nodes" => {
                        let _ = self.scan_counted_array(self.max_nodes, 1)?;
                    }
                    "removed" => {
                        let _ = self.scan_counted_array(self.max_array, 1)?;
                    }
                    _ => self.skip_value(1)?,
                }
                self.skip_ws();
                match self.take()? {
                    b',' => self.skip_ws(),
                    b'}' => break,
                    _ => return Err(ProtocolError::MalformedJson),
                }
            }
        }
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(ProtocolError::MalformedJson);
        }
        Ok(())
    }
}

/// Decode a strict Update JSON payload into a contract update. Length and node/string bounds
/// are checked before the full JSON is materialised; `serde_json` then applies strict schema
/// validation.
pub fn decode_update(payload: &[u8], limits: &Limits) -> Result<TreeUpdate, ProtocolError> {
    check_frame_len(payload.len(), limits).map_err(|_| ProtocolError::FrameTooLarge)?;
    JsonPrecheck::new(payload, limits).check()?;
    let wire: WireTreeUpdate =
        serde_json::from_slice(payload).map_err(|_| ProtocolError::MalformedJson)?;
    if wire.nodes.len() > limits.max_update_nodes {
        return Err(ProtocolError::TooManyNodes);
    }
    let nodes = wire
        .nodes
        .into_iter()
        .map(WireNode::into_update)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TreeUpdate {
        tree: wire.tree.map(WireTreeInfo::into_info),
        nodes,
        focus: wire.focus.map(NodeId),
        removed: wire.removed.into_iter().map(NodeId).collect(),
    })
}

/// Encode a contract update as strict JSON (for test producers and diagnostics; no text logs).
pub fn encode_update(update: &TreeUpdate) -> Result<Vec<u8>, ProtocolError> {
    // Serialize through a compact JSON value-free path: `serde_json` cannot derive on the pure
    // contract types by design, so build the wire value explicitly.
    use serde_json::{Value, json};
    let nodes: Vec<Value> = update
        .nodes
        .iter()
        .map(|n| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), json!(n.id.0));
            obj.insert("role".into(), json!(n.role));
            obj.insert("states".into(), json!(n.states));
            if let Some(v) = &n.label {
                obj.insert("label".into(), json!(v));
            }
            if let Some(v) = &n.description {
                obj.insert("description".into(), json!(v));
            }
            if let Some(v) = &n.value {
                match v {
                    ValueData::Text(s) => {
                        obj.insert("value".into(), json!({"text": s}));
                    }
                    ValueData::Range {
                        current,
                        min,
                        max,
                        step,
                    } => {
                        let mut val = serde_json::Map::new();
                        val.insert("current".into(), json!(current));
                        val.insert("min".into(), json!(min));
                        val.insert("max".into(), json!(max));
                        if let Some(step) = step {
                            val.insert("step".into(), json!(step));
                        }
                        obj.insert("value".into(), Value::Object(val));
                    }
                }
            }
            if let Some(r) = n.bounds {
                obj.insert("bounds".into(), json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h}));
            }
            obj.insert(
                "children".into(),
                Value::Array(n.children.iter().map(|c| json!(c.0)).collect()),
            );
            obj.insert(
                "actions".into(),
                Value::Array(n.actions.iter().map(|a| json!(a)).collect()),
            );
            if let Some(t) = &n.text {
                obj.insert(
                    "text".into(),
                    json!({
                        "value": t.value,
                        "word_starts": t.word_starts,
                        "caret": t.caret,
                        "selections": t.selections.iter().map(|r| json!({"start": r.start, "end": r.end})).collect::<Vec<_>>(),
                        "lines": t.lines.as_ref().map(|ls| ls.iter().map(|l| json!({"range": {"start": l.range.start, "end": l.range.end}, "text": l.text, "bounds": l.bounds.map(|b| json!({"x": b.x, "y": b.y, "w": b.w, "h": b.h}))})).collect::<Vec<_>>()),
                    }),
                );
            }
            obj.insert("props".into(), quick_props(&n.props));
            if let Some(id) = &n.accessible_id {
                obj.insert("accessible_id".into(), json!(id));
            }
            Value::Object(obj)
        })
        .collect();
    let tree = update.tree.as_ref().map(|t| {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(t.id.0));
        obj.insert("root".into(), json!(t.root.0));
        if let Some(v) = &t.app_name {
            obj.insert("app_name".into(), json!(v));
        }
        if let Some(v) = &t.toolkit {
            obj.insert("toolkit".into(), json!(v));
        }
        if let Some(w) = &t.window {
            obj.insert(
                "window".into(),
                json!({"title": w.title, "origin": [w.origin.0, w.origin.1], "size": [w.size.0, w.size.1], "active": w.active}),
            );
        }
        if let Some(s) = t.scale {
            obj.insert("scale".into(), json!(s));
        }
        obj.insert("full".into(), json!(t.full));
        Value::Object(obj)
    });
    let mut root = serde_json::Map::new();
    if let Some(tree) = tree {
        root.insert("tree".into(), tree);
    }
    root.insert("nodes".into(), Value::Array(nodes));
    if let Some(f) = update.focus {
        root.insert("focus".into(), json!(f.0));
    }
    root.insert(
        "removed".into(),
        Value::Array(update.removed.iter().map(|r| json!(r.0)).collect()),
    );
    serde_json::to_vec(&Value::Object(root)).map_err(|_| ProtocolError::MalformedJson)
}

fn quick_props(p: &NodeProps) -> serde_json::Value {
    use serde_json::{Map, Value, json};
    let mut m = Map::new();
    if let Some(v) = p.orientation {
        m.insert(
            "orientation".into(),
            json!(match v {
                Orientation::Horizontal => "horizontal",
                Orientation::Vertical => "vertical",
            }),
        );
    }
    if let Some(v) = p.level {
        m.insert("level".into(), json!(v));
    }
    if let Some(v) = p.pos_in_set {
        m.insert("pos_in_set".into(), json!(v));
    }
    if let Some(v) = p.set_size {
        m.insert("set_size".into(), json!(v));
    }
    if let Some(v) = p.row {
        m.insert("row".into(), json!(v));
    }
    if let Some(v) = p.column {
        m.insert("column".into(), json!(v));
    }
    if let Some(v) = p.row_span {
        m.insert("row_span".into(), json!(v));
    }
    if let Some(v) = p.column_span {
        m.insert("column_span".into(), json!(v));
    }
    if let Some(v) = p.sort {
        m.insert(
            "sort".into(),
            json!(match v {
                Sort::None => "none",
                Sort::Ascending => "ascending",
                Sort::Descending => "descending",
                Sort::Other => "other",
            }),
        );
    }
    if let Some(l) = p.live {
        let mut relevant: Vec<&str> = Vec::new();
        if l.relevant.additions {
            relevant.push("additions");
        }
        if l.relevant.removals {
            relevant.push("removals");
        }
        if l.relevant.text {
            relevant.push("text");
        }
        let politeness = match l.politeness {
            LivePoliteness::Off => "off",
            LivePoliteness::Polite => "polite",
            LivePoliteness::Assertive => "assertive",
        };
        m.insert(
            "live".into(),
            json!({
                "politeness": politeness,
                "atomic": l.atomic,
                "relevant": relevant,
                "root": l.root,
            }),
        );
    }
    if let Some(v) = p.current {
        m.insert(
            "current".into(),
            json!(match v {
                Current::No => "no",
                Current::True => "true",
                Current::Page => "page",
                Current::Step => "step",
                Current::Location => "location",
                Current::Date => "date",
                Current::Time => "time",
            }),
        );
    }
    if let Some(v) = p.invalid {
        m.insert(
            "invalid".into(),
            json!(match v {
                InvalidKind::True => "true",
                InvalidKind::Grammar => "grammar",
                InvalidKind::Spelling => "spelling",
            }),
        );
    }
    if let Some(v) = p.has_popup {
        m.insert(
            "has_popup".into(),
            json!(match v {
                PopupKind::Menu => "menu",
                PopupKind::Listbox => "listbox",
                PopupKind::Tree => "tree",
                PopupKind::Grid => "grid",
                PopupKind::Dialog => "dialog",
            }),
        );
    }
    if let Some(v) = p.toggled {
        m.insert(
            "toggled".into(),
            json!(match v {
                Toggled::Off => "off",
                Toggled::On => "on",
                Toggled::Mixed => "mixed",
            }),
        );
    }
    if let Some(v) = p.expanded {
        m.insert(
            "expanded".into(),
            json!(match v {
                Expanded::Collapsed => "collapsed",
                Expanded::Expanded => "expanded",
            }),
        );
    }
    if let Some(v) = &p.keyshortcuts {
        m.insert("keyshortcuts".into(), json!(v));
    }
    if let Some(v) = &p.placeholder {
        m.insert("placeholder".into(), json!(v));
    }
    if let Some(v) = &p.role_description {
        m.insert("role_description".into(), json!(v));
    }
    if let Some(v) = &p.value_text {
        m.insert("value_text".into(), json!(v));
    }
    if let Some(v) = p.name_from {
        m.insert(
            "name_from".into(),
            json!(match v {
                NameFromKind::None => "none",
                NameFromKind::Content => "content",
                NameFromKind::Author => "author",
                NameFromKind::Placeholder => "placeholder",
            }),
        );
    }
    if let Some(v) = p.multiselectable {
        m.insert("multiselectable".into(), json!(v));
    }
    if let Some(v) = p.secret {
        m.insert("secret".into(), json!(v));
    }
    Value::Object(m)
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn header_decode_enforces_magic_version_kind_flags_and_len() {
        let lim = Limits::default();
        let mut h = [0u8; HEADER_LEN];
        h[0..4].copy_from_slice(MAGIC);
        h[4..6].copy_from_slice(&1u16.to_le_bytes());
        h[6] = FrameKind::Hello.as_u8();
        h[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            decode_header(&h, &lim),
            Ok(Header {
                kind: FrameKind::Hello,
                len: 2
            })
        );
        h[0] = b'X';
        assert_eq!(decode_header(&h, &lim), Err(ProtocolError::BadMagic));
        h[0] = b'G';
        h[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(
            decode_header(&h, &lim),
            Err(ProtocolError::UnsupportedVersion)
        );
        h[4..6].copy_from_slice(&1u16.to_le_bytes());
        h[6] = 99;
        assert_eq!(decode_header(&h, &lim), Err(ProtocolError::UnknownKind));
        h[6] = FrameKind::Update.as_u8();
        h[7] = 1;
        assert_eq!(decode_header(&h, &lim), Err(ProtocolError::BadFlags));
        h[7] = 0;
        h[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode_header(&h, &lim), Err(ProtocolError::FrameTooLarge));
    }

    #[test]
    fn hello_payload_is_strict_bounded_and_versioned() {
        let hello = Hello::new(Some("Ada"), Some("gtk4"));
        let frame = encode_hello_frame(&hello).expect("encode");
        assert_eq!(&frame[..4], MAGIC);
        let body = &frame[HEADER_LEN..];
        assert_eq!(decode_hello(body).expect("decode"), hello);
        let bad = br#"{"protocol":1,"typ":2}"#;
        assert_eq!(decode_hello(bad), Err(ProtocolError::MalformedJson));
        let old = br#"{"protocol":2}"#;
        assert_eq!(decode_hello(old), Err(ProtocolError::UnsupportedProtocol));
        let big = vec![b' '; HELLO_MAX + 1];
        assert_eq!(decode_hello(&big), Err(ProtocolError::HelloTooLarge));
    }

    #[test]
    fn update_json_round_trips_and_rejects_unknown_fields_and_bad_utf8() {
        let lim = Limits::default();
        let mut root = NodeUpdate::new(NodeId(1), "window");
        root.children = vec![NodeId(2)];
        let mut button = NodeUpdate::new(NodeId(2), "button");
        button.label = Some("Close".into());
        button.states = STATE_FOCUSABLE;
        button.actions = vec!["click".into()];
        let mut text = NodeUpdate::new(NodeId(3), "text_input");
        text.text = Some(TextData {
            value: "Hi 😀".into(),
            word_starts: Some(vec![0]),
            caret: Some(1),
            selections: vec![0..2],
            lines: Some(vec![TextLine {
                range: 0..5,
                text: "Hi 😀".into(),
                bounds: Some(RectF {
                    x: 0.0,
                    y: 0.0,
                    w: 10.0,
                    h: 10.0,
                }),
            }]),
        });
        text.value = Some(ValueData::Range {
            current: 1.0,
            min: 0.0,
            max: 2.0,
            step: Some(0.5),
        });
        text.props.toggled = Some(Toggled::Mixed);
        root.children.push(NodeId(3));
        let update = TreeUpdate {
            tree: Some(TreeInfo {
                id: TreeId(1),
                root: NodeId(1),
                app_name: Some("Demo".into()),
                toolkit: Some("gtk4".into()),
                window: Some(WindowInfo {
                    title: "W".into(),
                    origin: (1.0, 2.0),
                    size: (300.0, 200.0),
                    active: true,
                }),
                scale: Some(2.0),
                full: true,
            }),
            nodes: vec![root, button, text],
            focus: Some(NodeId(2)),
            removed: vec![],
        };
        let bytes = encode_update(&update).expect("encode update");
        assert_eq!(decode_update(&bytes, &lim).expect("decode"), update);
        let unknown = br#"{"nodes":[],"bogus":1}"#;
        assert_eq!(
            decode_update(unknown, &lim),
            Err(ProtocolError::MalformedJson)
        );
        let bad_utf8 = [b'{', 0xff, b'}'];
        assert_eq!(
            decode_update(&bad_utf8, &lim),
            Err(ProtocolError::MalformedJson)
        );
        let too_big = vec![b' '; lim.max_frame_bytes + 1];
        assert_eq!(
            decode_update(&too_big, &lim),
            Err(ProtocolError::FrameTooLarge)
        );
    }

    #[test]
    fn json_precheck_rejects_node_bomb_before_materialising() {
        use std::fmt::Write as _;
        use std::time::Instant;

        let lim = Limits::default();
        let mut json = String::with_capacity(10 * 1024 * 1024);
        json.push_str(r#"{"nodes":["#);
        for i in 0..(lim.max_update_nodes + 100_000) {
            if i > 0 {
                json.push(',');
            }
            write!(json, r#"{{"id":{i},"role":"button"}}"#).expect("write");
        }
        json.push_str(r#"],"removed":[]}"#);
        assert!(
            json.len() > 8 * 1024 * 1024,
            "probe JSON {} bytes",
            json.len()
        );
        let start = Instant::now();
        let err = decode_update(json.as_bytes(), &lim).expect_err("node bomb");
        assert_eq!(err, ProtocolError::TooManyNodes);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "precheck took {elapsed:?} for {} bytes",
            json.len()
        );
    }

    #[test]
    fn unknown_state_names_are_counted_into_apply_stats() {
        use gorca_sem_accesskit::TreeState;

        let lim = Limits::default();
        let json = br#"{
            "tree": {"id":1,"root":1,"app_name":"Demo","toolkit":"gtk4","full":true},
            "nodes":[{"id":1,"role":"button","states":["FOCUSED","FOCUZED","BOGUS"]}],
            "removed":[]
        }"#;
        let update = decode_update(json, &lim).expect("decode");
        assert_eq!(update.nodes[0].states, STATE_FOCUSED);
        assert_eq!(update.nodes[0].unknown_state_names, 2);
        let mut st = TreeState::new();
        let applied = st.apply(&update, &lim).expect("apply");
        assert_eq!(applied.stats.unknown_state_bits, 2);
    }

    #[test]
    fn action_frame_round_trip_and_debug_redacts_text() {
        let a = ActionFrame {
            tree: 1,
            node: 2,
            action: "set_value".into(),
            text: Some("secret".into()),
            range: None,
        };
        let frame = encode_action_frame(&a).expect("frame");
        let mut h = [0u8; HEADER_LEN];
        h.copy_from_slice(&frame[..HEADER_LEN]);
        let hdr = decode_header(&h, &Limits::default()).expect("header");
        assert_eq!(hdr.kind, FrameKind::Action);
        assert!(!format!("{a:?}").contains("secret"));
        assert!(!format!("{a}").contains("secret"));
    }
}
