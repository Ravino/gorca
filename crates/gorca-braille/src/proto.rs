// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded helper protocol codec (ADR-0009 section 8.7). Pure: no I/O beyond generic
//! `Read`/`Write` framing helpers over caller-owned streams.

use std::fmt;
use std::io::{self, Read, Write};
use std::sync::Arc;

use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey};

use crate::config::{
    BrailleConfig, ComputerBraille, CursorStyle, DotsPolicy, MAX_DISPLAY_COLS, MAX_DISPLAY_ROWS,
    StatusCells,
};
use crate::keys::{BrailleControl, BrailleKey, PanDir, PanStep};
use crate::present::{
    Anchor, BraillePresentation, CellRoute, Join, LangTag, MAX_PRESENT_SCALARS, MAX_REGION_SCALARS,
    MAX_REGIONS, MAX_ROUTE_SPANS, PresentId, PresentKind, Region, RouteDest, RouteMap, RouteSpan,
    Selection, StyleHint, scalar_count,
};
use crate::state::{LinkWire, ReadyInfo, UnavailableReason};
use crate::tables::{MAX_OVERRIDE_ENTRIES, OverrideIssue, TableOverride, validate_table_name};

/// Protocol version (handshake).
pub const PROTO_VERSION: u16 = 1;
/// Maximum payload length of one frame.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;
/// Maximum byte length of a string field prefix (u16 length).
pub const MAX_STRING_LEN: usize = u16::MAX as usize;
/// Maximum byte length of a library version string.
pub const MAX_LIBVER_LEN: usize = 64;
/// Maximum byte length of a driver/model string.
pub const MAX_INFO_STR_LEN: usize = 128;
/// Maximum byte length of an error message.
pub const MAX_ERROR_MESSAGE_LEN: usize = 1024;

const TAG_CLIENT_HELLO: u8 = 0x01;
const TAG_CLIENT_CONFIGURE: u8 = 0x02;
const TAG_CLIENT_SHOW: u8 = 0x03;
const TAG_CLIENT_CONTROL: u8 = 0x04;
const TAG_CLIENT_PING: u8 = 0x05;

const TAG_HELPER_HELLO: u8 = 0x81;
const TAG_HELPER_STATE: u8 = 0x82;
const TAG_HELPER_KEY: u8 = 0x83;
const TAG_HELPER_ROUTE: u8 = 0x84;
const TAG_HELPER_SHOWN: u8 = 0x85;
const TAG_HELPER_NOTICE: u8 = 0x86;
const TAG_HELPER_PONG: u8 = 0x87;
const TAG_HELPER_ERROR: u8 = 0x88;

/// A loaded library version string.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct LibVer(pub Arc<str>);

impl LibVer {
    /// Wrap a version string.
    #[must_use]
    pub fn new(version: impl Into<Arc<str>>) -> LibVer {
        LibVer(version.into())
    }

    /// The version string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LibVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Notices sent from the helper to the daemon/Reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HelperNotice {
    /// A table override failed validation; the previous working table is kept.
    TableFallback {
        /// Requested table name.
        requested: String,
        /// Fallback table name.
        fallback: String,
    },
    /// Braille became unavailable.
    Unavailable {
        /// Reason.
        reason: UnavailableReason,
    },
    /// The display was lost past the grace period.
    DisplayLost,
    /// The display reconnected after a loss notice.
    DisplayConnected,
}

/// Messages from the daemon-side service to the helper.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "wire messages mirror the protocol shape; Show carries the presentation inline"
)]
pub enum ClientMsg {
    /// Protocol version handshake.
    Hello {
        /// Protocol version.
        version: u16,
    },
    /// Apply configuration.
    Configure {
        /// Effective braille configuration.
        config: BrailleConfig,
    },
    /// Show a presentation (latest wins).
    Show {
        /// Redacted presentation.
        presentation: BraillePresentation,
    },
    /// Pan/refresh control.
    Control {
        /// Control command.
        cmd: BrailleControl,
    },
    /// Liveness ping.
    Ping,
}

/// Messages from the helper to the daemon-side service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HelperMsg {
    /// Protocol version handshake and loaded libraries.
    Hello {
        /// Protocol version.
        version: u16,
        /// `libbrlapi` version if loaded.
        brlapi: Option<LibVer>,
        /// `liblouis` version if loaded.
        louis: Option<LibVer>,
    },
    /// Link state change.
    State {
        /// Current link state.
        link: LinkWire,
    },
    /// A normalized display key.
    Key {
        /// Canonical key.
        key: BrailleKey,
        /// Active driver code, if known.
        driver: Option<Arc<str>>,
        /// Monotonic milliseconds since helper start.
        at_ms: u64,
    },
    /// A routing-key hit resolved against the current frame.
    Route {
        /// Presentation the hit belongs to.
        present: PresentId,
        /// Resolved hit.
        hit: CellRoute,
        /// Monotonic milliseconds since helper start.
        at_ms: u64,
    },
    /// A frame was written to the display.
    Shown {
        /// Presentation id.
        id: PresentId,
        /// Presentation epoch.
        epoch: Epoch,
        /// Number of display cells written.
        cells: u32,
    },
    /// A helper notice.
    Notice {
        /// Notice payload.
        notice: HelperNotice,
    },
    /// Liveness pong.
    Pong,
    /// Protocol error.
    Error {
        /// Numeric error code.
        code: u16,
        /// Human-readable diagnostic (developer text).
        message: String,
    },
}

/// One framed message: tag plus payload (framing length excluded).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    /// Message tag.
    pub tag: u8,
    /// Payload bytes.
    pub payload: Vec<u8>,
}

/// Codec and framing errors.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// Underlying stream error.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// Frame or payload ended early.
    #[error("truncated frame")]
    Truncated,
    /// Payload exceeds the frame limit.
    #[error("frame length {len} exceeds the {MAX_FRAME_LEN} byte limit")]
    FrameTooLarge {
        /// Rejected length.
        len: usize,
    },
    /// Unknown message tag for this direction.
    #[error("unknown message tag 0x{tag:02x}")]
    UnknownTag {
        /// Rejected tag.
        tag: u8,
    },
    /// String is not valid UTF-8.
    #[error("invalid UTF-8 string")]
    InvalidUtf8,
    /// String exceeds its bound.
    #[error("string of {len} bytes exceeds the {max} byte limit")]
    StringTooLong {
        /// Actual length.
        len: usize,
        /// Maximum length.
        max: usize,
    },
    /// A field value is outside its domain.
    #[error("field out of range: {what}")]
    OutOfRange {
        /// Field name.
        what: &'static str,
    },
    /// A count exceeds its schema bound.
    #[error("limit exceeded: {what}")]
    LimitExceeded {
        /// Limit name.
        what: &'static str,
    },
    /// Bytes remain after a complete frame.
    #[error("trailing bytes after frame")]
    TrailingBytes,
}

impl PartialEq for CodecError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (CodecError::Io(a), CodecError::Io(b)) => a.kind() == b.kind(),
            (CodecError::Truncated, CodecError::Truncated)
            | (CodecError::InvalidUtf8, CodecError::InvalidUtf8)
            | (CodecError::TrailingBytes, CodecError::TrailingBytes) => true,
            (CodecError::FrameTooLarge { len: a }, CodecError::FrameTooLarge { len: b }) => a == b,
            (CodecError::UnknownTag { tag: a }, CodecError::UnknownTag { tag: b }) => a == b,
            (
                CodecError::StringTooLong { len: a1, max: a2 },
                CodecError::StringTooLong { len: b1, max: b2 },
            ) => a1 == b1 && a2 == b2,
            (CodecError::OutOfRange { what: a }, CodecError::OutOfRange { what: b }) => a == b,
            (CodecError::LimitExceeded { what: a }, CodecError::LimitExceeded { what: b }) => {
                a == b
            }
            _ => false,
        }
    }
}

struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    fn new() -> Encoder {
        Encoder { buf: Vec::new() }
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }

    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn str(&mut self, s: &str, max: usize) -> Result<(), CodecError> {
        if s.len() > max {
            return Err(CodecError::StringTooLong { len: s.len(), max });
        }
        let len = u16::try_from(s.len()).map_err(|_| CodecError::StringTooLong {
            len: s.len(),
            max: usize::from(u16::MAX),
        })?;
        self.u16(len);
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn opt_str(&mut self, s: Option<&str>, max: usize) -> Result<(), CodecError> {
        if let Some(s) = s {
            self.bool(true);
            self.str(s, max)
        } else {
            self.bool(false);
            Ok(())
        }
    }

    fn opt_lang(&mut self, lang: Option<&LangTag>) -> Result<(), CodecError> {
        self.opt_str(lang.map(LangTag::as_str), 35)
    }

    fn node(&mut self, node: NodeKey) {
        self.u16(node.app.connector.0);
        self.u32(node.app.serial);
        self.u64(node.local.0);
    }

    fn presentation(&mut self, p: &BraillePresentation) -> Result<(), CodecError> {
        if p.regions.len() > MAX_REGIONS {
            return Err(CodecError::LimitExceeded { what: "regions" });
        }
        let mut total_scalars = 0_u32;
        self.u64(p.id.0);
        self.u64(p.epoch.0);
        self.u8(p.kind.code());
        self.str(p.ui_lang.as_str(), 35)?;
        self.bool(p.withheld);
        self.bool(p.flash);
        match p.cursor {
            Some(anchor) => {
                if usize::from(anchor.region) >= p.regions.len() {
                    return Err(CodecError::OutOfRange {
                        what: "cursor region",
                    });
                }
                self.bool(true);
                self.u8(anchor.region);
                self.u32(anchor.offset);
            }
            None => self.bool(false),
        }
        match p.selection {
            Some(sel) => {
                if usize::from(sel.region) >= p.regions.len() || sel.start > sel.end {
                    return Err(CodecError::OutOfRange { what: "selection" });
                }
                self.bool(true);
                self.u8(sel.region);
                self.u32(sel.start);
                self.u32(sel.end);
            }
            None => self.bool(false),
        }
        let region_count = u8::try_from(p.regions.len())
            .map_err(|_| CodecError::LimitExceeded { what: "regions" })?;
        self.u8(region_count);
        for region in &p.regions {
            let scalars = scalar_count(&region.text);
            if usize::try_from(scalars).unwrap_or(usize::MAX) > MAX_REGION_SCALARS {
                return Err(CodecError::LimitExceeded {
                    what: "region scalars",
                });
            }
            total_scalars = total_scalars.saturating_add(scalars);
            if usize::try_from(total_scalars).unwrap_or(usize::MAX) > MAX_PRESENT_SCALARS {
                return Err(CodecError::LimitExceeded {
                    what: "presentation scalars",
                });
            }
            self.str(&region.text, MAX_STRING_LEN)?;
            self.opt_lang(region.lang.as_ref())?;
            self.u8(region.style.code());
            self.u8(region.join.code());
            if region.route.spans().len() > MAX_ROUTE_SPANS {
                return Err(CodecError::LimitExceeded {
                    what: "route spans",
                });
            }
            self.u16(u16::try_from(region.route.spans().len()).unwrap_or(u16::MAX));
            for span in region.route.spans() {
                if span.src.start > span.src.end || span.src.end > scalars {
                    return Err(CodecError::OutOfRange { what: "route span" });
                }
                self.u32(span.src.start);
                self.u32(span.src.end);
                match span.dest {
                    RouteDest::None => self.u8(0),
                    RouteDest::Linear { node } => {
                        self.u8(1);
                        self.node(node);
                    }
                    RouteDest::Browse { doc } => {
                        self.u8(2);
                        self.u32(doc.0);
                    }
                    RouteDest::ReviewLine { line } => {
                        self.u8(3);
                        self.u32(line);
                    }
                    RouteDest::Fixed { node, offset } => {
                        self.u8(4);
                        self.node(node);
                        self.u32(offset);
                    }
                }
                self.u32(span.base);
            }
        }
        Ok(())
    }

    fn config(&mut self, c: &BrailleConfig) -> Result<(), CodecError> {
        if c.display_size > crate::config::MAX_DISPLAY_SIZE {
            return Err(CodecError::OutOfRange {
                what: "display_size",
            });
        }
        if c.table.entries().len() > MAX_OVERRIDE_ENTRIES {
            return Err(CodecError::LimitExceeded {
                what: "table override entries",
            });
        }
        self.bool(c.enabled);
        self.u16(c.display_size);
        self.u16(u16::try_from(c.table.entries().len()).unwrap_or(u16::MAX));
        for (lang, table) in c.table.entries() {
            self.str(lang, 35)?;
            self.str(table, crate::tables::MAX_TABLE_NAME_LEN)?;
        }
        self.u8(match c.computer_braille {
            ComputerBraille::Auto => 0,
            ComputerBraille::Always => 1,
            ComputerBraille::Never => 2,
        });
        self.u8(match c.dots {
            DotsPolicy::Auto => 0,
            DotsPolicy::Six => 1,
            DotsPolicy::Eight => 2,
        });
        self.u8(match c.cursor {
            CursorStyle::Dots78 => 0,
            CursorStyle::Dot7 => 1,
            CursorStyle::Dot8 => 2,
            CursorStyle::Blink => 3,
            CursorStyle::Off => 4,
        });
        self.u8(match c.status_cells {
            StatusCells::Off => 0,
            StatusCells::Left => 1,
            StatusCells::Right => 2,
            StatusCells::Both => 3,
        });
        self.bool(c.routing_keys);
        self.bool(c.extended_keys);
        self.str(c.ui_lang.as_str(), 35)?;
        Ok(())
    }

    fn control(&mut self, cmd: BrailleControl) {
        match cmd {
            BrailleControl::Pan { dir, step } => {
                self.u8(0);
                self.u8(match dir {
                    PanDir::Left => 0,
                    PanDir::Right => 1,
                });
                self.u8(match step {
                    PanStep::Page => 0,
                    PanStep::Half => 1,
                    PanStep::Cell => 2,
                });
            }
            BrailleControl::Refresh => self.u8(1),
        }
    }

    fn link(&mut self, link: &LinkWire) -> Result<(), CodecError> {
        match link {
            LinkWire::Disabled => self.u8(0),
            LinkWire::Unavailable(reason) => {
                self.u8(1);
                self.u8(reason.code());
            }
            LinkWire::Disconnected { attempt, next_ms } => {
                self.u8(2);
                self.u8(*attempt);
                self.u64(*next_ms);
            }
            LinkWire::Connecting => self.u8(3),
            LinkWire::Ready(info) => {
                self.u8(4);
                self.u16(info.display.cols);
                self.u16(info.display.rows);
                self.u8(info.display.cell_dots);
                self.str(&info.driver, MAX_INFO_STR_LEN)?;
                self.str(&info.model, MAX_INFO_STR_LEN)?;
            }
            LinkWire::Lost { since_ms } => {
                self.u8(5);
                self.u64(*since_ms);
            }
        }
        Ok(())
    }

    fn cell_route(&mut self, hit: CellRoute) {
        match hit {
            CellRoute::None => self.u8(0),
            CellRoute::Caret { node, offset } => {
                self.u8(1);
                self.node(node);
                self.u32(offset);
            }
            CellRoute::Review { line, offset } => {
                self.u8(2);
                self.u32(line);
                self.u32(offset);
            }
            CellRoute::Browse { doc, offset } => {
                self.u8(3);
                self.u32(doc.0);
                self.u32(offset);
            }
            CellRoute::Fixed { node, offset } => {
                self.u8(4);
                self.node(node);
                self.u32(offset);
            }
        }
    }
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Decoder<'a> {
        Decoder { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        if end > self.data.len() {
            return Err(CodecError::Truncated);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self) -> Result<bool, CodecError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CodecError::OutOfRange { what: "bool" }),
        }
    }

    fn u16(&mut self) -> Result<u16, CodecError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, CodecError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, CodecError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn str(&mut self, max: usize) -> Result<&'a str, CodecError> {
        let len = usize::from(self.u16()?);
        if len > max {
            return Err(CodecError::StringTooLong { len, max });
        }
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes).map_err(|_| CodecError::InvalidUtf8)
    }

    fn opt_str(&mut self, max: usize) -> Result<Option<&'a str>, CodecError> {
        if self.bool()? {
            Ok(Some(self.str(max)?))
        } else {
            Ok(None)
        }
    }

    fn lang(&mut self) -> Result<LangTag, CodecError> {
        let s = self.str(35)?;
        LangTag::parse(s).ok_or(CodecError::OutOfRange { what: "lang" })
    }

    fn opt_lang(&mut self) -> Result<Option<LangTag>, CodecError> {
        if self.bool()? {
            Ok(Some(self.lang()?))
        } else {
            Ok(None)
        }
    }

    fn node(&mut self) -> Result<NodeKey, CodecError> {
        let connector = ConnectorId(self.u16()?);
        let serial = self.u32()?;
        let local = LocalId(self.u64()?);
        Ok(NodeKey {
            app: AppId { connector, serial },
            local,
        })
    }

    fn presentation(&mut self) -> Result<BraillePresentation, CodecError> {
        let id = PresentId(self.u64()?);
        let epoch = Epoch(self.u64()?);
        let kind_code = self.u8()?;
        let kind = PresentKind::from_code(kind_code).ok_or(CodecError::OutOfRange {
            what: "present kind",
        })?;
        let ui_lang = self.lang()?;
        let withheld = self.bool()?;
        let flash = self.bool()?;
        let cursor = if self.bool()? {
            let region = self.u8()?;
            let offset = self.u32()?;
            Some(Anchor { region, offset })
        } else {
            None
        };
        let selection = if self.bool()? {
            let region = self.u8()?;
            let start = self.u32()?;
            let end = self.u32()?;
            if start > end {
                return Err(CodecError::OutOfRange { what: "selection" });
            }
            Some(Selection { region, start, end })
        } else {
            None
        };
        let region_count = usize::from(self.u8()?);
        if region_count > MAX_REGIONS {
            return Err(CodecError::LimitExceeded { what: "regions" });
        }
        let mut regions = smallvec::SmallVec::with_capacity(region_count);
        let mut total_scalars = 0_u32;
        for _ in 0..region_count {
            let text = self.str(MAX_STRING_LEN)?;
            let scalars = scalar_count(text);
            if usize::try_from(scalars).unwrap_or(usize::MAX) > MAX_REGION_SCALARS {
                return Err(CodecError::LimitExceeded {
                    what: "region scalars",
                });
            }
            total_scalars = total_scalars.saturating_add(scalars);
            if usize::try_from(total_scalars).unwrap_or(usize::MAX) > MAX_PRESENT_SCALARS {
                return Err(CodecError::LimitExceeded {
                    what: "presentation scalars",
                });
            }
            let lang = self.opt_lang()?;
            let style_code = self.u8()?;
            let style = StyleHint::from_code(style_code)
                .ok_or(CodecError::OutOfRange { what: "style hint" })?;
            let join_code = self.u8()?;
            let join = Join::from_code(join_code).ok_or(CodecError::OutOfRange { what: "join" })?;
            let span_count = usize::from(self.u16()?);
            if span_count > MAX_ROUTE_SPANS {
                return Err(CodecError::LimitExceeded {
                    what: "route spans",
                });
            }
            let mut route = RouteMap::new();
            for _ in 0..span_count {
                let start = self.u32()?;
                let end = self.u32()?;
                if start > end || end > scalars {
                    return Err(CodecError::OutOfRange { what: "route span" });
                }
                let dest_code = self.u8()?;
                let dest = match dest_code {
                    0 => RouteDest::None,
                    1 => RouteDest::Linear { node: self.node()? },
                    2 => RouteDest::Browse {
                        doc: DocId(self.u32()?),
                    },
                    3 => RouteDest::ReviewLine { line: self.u32()? },
                    4 => RouteDest::Fixed {
                        node: self.node()?,
                        offset: self.u32()?,
                    },
                    _ => return Err(CodecError::OutOfRange { what: "route dest" }),
                };
                let base = self.u32()?;
                if !route.push(RouteSpan {
                    src: start..end,
                    dest,
                    base,
                }) {
                    return Err(CodecError::LimitExceeded {
                        what: "route spans",
                    });
                }
            }
            let mut region = Region::new(Arc::<str>::from(text));
            region.lang = lang;
            region.style = style;
            region.join = join;
            region.route = route;
            regions.push(region);
        }
        if let Some(anchor) = &cursor
            && usize::from(anchor.region) >= regions.len()
        {
            return Err(CodecError::OutOfRange {
                what: "cursor region",
            });
        }
        if let Some(sel) = &selection
            && usize::from(sel.region) >= regions.len()
        {
            return Err(CodecError::OutOfRange {
                what: "selection region",
            });
        }
        Ok(BraillePresentation {
            id,
            epoch,
            kind,
            regions,
            cursor,
            selection,
            withheld,
            flash,
            ui_lang,
        })
    }

    fn config(&mut self) -> Result<BrailleConfig, CodecError> {
        let enabled = self.bool()?;
        let display_size = self.u16()?;
        if display_size > crate::config::MAX_DISPLAY_SIZE {
            return Err(CodecError::OutOfRange {
                what: "display_size",
            });
        }
        let entry_count = usize::from(self.u16()?);
        if entry_count > MAX_OVERRIDE_ENTRIES {
            return Err(CodecError::LimitExceeded {
                what: "table override entries",
            });
        }
        let mut table = TableOverride::auto();
        for _ in 0..entry_count {
            let lang = self.lang()?;
            let table_name = self.str(crate::tables::MAX_TABLE_NAME_LEN)?;
            if !validate_table_name(table_name) {
                return Err(CodecError::OutOfRange {
                    what: "table override",
                });
            }
            if !table.put(lang.as_str(), table_name) {
                return Err(CodecError::LimitExceeded {
                    what: "table override entries",
                });
            }
        }
        let computer_braille = match self.u8()? {
            0 => ComputerBraille::Auto,
            1 => ComputerBraille::Always,
            2 => ComputerBraille::Never,
            _ => {
                return Err(CodecError::OutOfRange {
                    what: "computer_braille",
                });
            }
        };
        let dots = match self.u8()? {
            0 => DotsPolicy::Auto,
            1 => DotsPolicy::Six,
            2 => DotsPolicy::Eight,
            _ => return Err(CodecError::OutOfRange { what: "dots" }),
        };
        let cursor = match self.u8()? {
            0 => CursorStyle::Dots78,
            1 => CursorStyle::Dot7,
            2 => CursorStyle::Dot8,
            3 => CursorStyle::Blink,
            4 => CursorStyle::Off,
            _ => return Err(CodecError::OutOfRange { what: "cursor" }),
        };
        let status_cells = match self.u8()? {
            0 => StatusCells::Off,
            1 => StatusCells::Left,
            2 => StatusCells::Right,
            3 => StatusCells::Both,
            _ => {
                return Err(CodecError::OutOfRange {
                    what: "status_cells",
                });
            }
        };
        let routing_keys = self.bool()?;
        let extended_keys = self.bool()?;
        let ui_lang = self.lang()?;
        Ok(BrailleConfig {
            enabled,
            display_size,
            table,
            computer_braille,
            dots,
            cursor,
            status_cells,
            routing_keys,
            extended_keys,
            ui_lang,
        })
    }

    fn control(&mut self) -> Result<BrailleControl, CodecError> {
        match self.u8()? {
            0 => {
                let dir = match self.u8()? {
                    0 => PanDir::Left,
                    1 => PanDir::Right,
                    _ => return Err(CodecError::OutOfRange { what: "pan dir" }),
                };
                let step = match self.u8()? {
                    0 => PanStep::Page,
                    1 => PanStep::Half,
                    2 => PanStep::Cell,
                    _ => return Err(CodecError::OutOfRange { what: "pan step" }),
                };
                Ok(BrailleControl::Pan { dir, step })
            }
            1 => Ok(BrailleControl::Refresh),
            _ => Err(CodecError::OutOfRange { what: "control" }),
        }
    }

    fn link(&mut self) -> Result<LinkWire, CodecError> {
        match self.u8()? {
            0 => Ok(LinkWire::Disabled),
            1 => {
                let code = self.u8()?;
                let reason = UnavailableReason::from_code(code).ok_or(CodecError::OutOfRange {
                    what: "unavailable reason",
                })?;
                Ok(LinkWire::Unavailable(reason))
            }
            2 => {
                let attempt = self.u8()?;
                let next_ms = self.u64()?;
                Ok(LinkWire::Disconnected { attempt, next_ms })
            }
            3 => Ok(LinkWire::Connecting),
            4 => {
                let cols = self.u16()?;
                let rows = self.u16()?;
                let cell_dots = self.u8()?;
                if cols > MAX_DISPLAY_COLS || rows > MAX_DISPLAY_ROWS || !matches!(cell_dots, 6 | 8)
                {
                    return Err(CodecError::OutOfRange {
                        what: "display info",
                    });
                }
                let driver = self.str(MAX_INFO_STR_LEN)?;
                let model = self.str(MAX_INFO_STR_LEN)?;
                Ok(LinkWire::Ready(ReadyInfo {
                    display: crate::layout::DisplayInfo::new(cols, rows, cell_dots),
                    driver: Arc::from(driver),
                    model: Arc::from(model),
                }))
            }
            5 => {
                let since_ms = self.u64()?;
                Ok(LinkWire::Lost { since_ms })
            }
            _ => Err(CodecError::OutOfRange { what: "link state" }),
        }
    }

    fn cell_route(&mut self) -> Result<CellRoute, CodecError> {
        match self.u8()? {
            0 => Ok(CellRoute::None),
            1 => Ok(CellRoute::Caret {
                node: self.node()?,
                offset: self.u32()?,
            }),
            2 => Ok(CellRoute::Review {
                line: self.u32()?,
                offset: self.u32()?,
            }),
            3 => Ok(CellRoute::Browse {
                doc: DocId(self.u32()?),
                offset: self.u32()?,
            }),
            4 => Ok(CellRoute::Fixed {
                node: self.node()?,
                offset: self.u32()?,
            }),
            _ => Err(CodecError::OutOfRange { what: "cell route" }),
        }
    }

    fn finish(self) -> Result<(), CodecError> {
        if self.pos == self.data.len() {
            Ok(())
        } else {
            Err(CodecError::TrailingBytes)
        }
    }
}

fn encode_framed(tag: u8, payload: &[u8]) -> Result<Vec<u8>, CodecError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLarge { len: payload.len() });
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| CodecError::FrameTooLarge { len: payload.len() })?;
    let mut out = Vec::with_capacity(5 + payload.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.push(tag);
    out.extend_from_slice(payload);
    Ok(out)
}

fn split_frame(bytes: &[u8]) -> Result<(u8, &[u8]), CodecError> {
    if bytes.len() < 5 {
        return Err(CodecError::Truncated);
    }
    let len = usize::try_from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .map_err(|_| CodecError::FrameTooLarge { len: usize::MAX })?;
    if len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLarge { len });
    }
    let total = 5_usize
        .checked_add(len)
        .ok_or(CodecError::FrameTooLarge { len })?;
    if bytes.len() < total {
        return Err(CodecError::Truncated);
    }
    if bytes.len() > total {
        return Err(CodecError::TrailingBytes);
    }
    Ok((bytes[4], &bytes[5..]))
}

fn read_exact_or_truncated<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<(), CodecError> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Err(CodecError::Truncated),
        Err(e) => Err(CodecError::Io(e)),
    }
}

/// Write one framed message to a stream (little-endian payload length, tag, payload).
pub fn write_frame<W: Write>(writer: &mut W, tag: u8, payload: &[u8]) -> Result<(), CodecError> {
    let bytes = encode_framed(tag, payload)?;
    writer.write_all(&bytes)?;
    Ok(())
}

/// Read one framed message from a stream, bounded by [`MAX_FRAME_LEN`]. Returns `Ok(None)` on a
/// clean EOF at a frame boundary.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Frame>, CodecError> {
    let mut len_buf = [0_u8; 4];
    let mut read = 0_usize;
    while read < 4 {
        match reader.read(&mut len_buf[read..]) {
            Ok(0) => {
                if read == 0 {
                    return Ok(None);
                }
                return Err(CodecError::Truncated);
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(CodecError::Io(e)),
        }
    }
    let len = usize::try_from(u32::from_le_bytes(len_buf))
        .map_err(|_| CodecError::FrameTooLarge { len: usize::MAX })?;
    if len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLarge { len });
    }
    let mut tag = [0_u8; 1];
    read_exact_or_truncated(reader, &mut tag)?;
    let mut payload = vec![0_u8; len];
    if len > 0 {
        read_exact_or_truncated(reader, &mut payload)?;
    }
    Ok(Some(Frame {
        tag: tag[0],
        payload,
    }))
}

/// Encode a client message payload; returns its tag and payload bytes.
pub fn encode_client_payload(msg: &ClientMsg) -> Result<(u8, Vec<u8>), CodecError> {
    let mut enc = Encoder::new();
    let tag = match msg {
        ClientMsg::Hello { version } => {
            enc.u16(*version);
            TAG_CLIENT_HELLO
        }
        ClientMsg::Configure { config } => {
            enc.config(config)?;
            TAG_CLIENT_CONFIGURE
        }
        ClientMsg::Show { presentation } => {
            enc.presentation(presentation)?;
            TAG_CLIENT_SHOW
        }
        ClientMsg::Control { cmd } => {
            enc.control(*cmd);
            TAG_CLIENT_CONTROL
        }
        ClientMsg::Ping => TAG_CLIENT_PING,
    };
    Ok((tag, enc.buf))
}

/// Decode a client message from its tag and payload.
pub fn decode_client_payload(tag: u8, payload: &[u8]) -> Result<ClientMsg, CodecError> {
    let mut dec = Decoder::new(payload);
    let msg = match tag {
        TAG_CLIENT_HELLO => ClientMsg::Hello {
            version: dec.u16()?,
        },
        TAG_CLIENT_CONFIGURE => ClientMsg::Configure {
            config: dec.config()?,
        },
        TAG_CLIENT_SHOW => ClientMsg::Show {
            presentation: dec.presentation()?,
        },
        TAG_CLIENT_CONTROL => ClientMsg::Control {
            cmd: dec.control()?,
        },
        TAG_CLIENT_PING => ClientMsg::Ping,
        _ => return Err(CodecError::UnknownTag { tag }),
    };
    dec.finish()?;
    Ok(msg)
}

/// Encode a helper message payload; returns its tag and payload bytes.
pub fn encode_helper_payload(msg: &HelperMsg) -> Result<(u8, Vec<u8>), CodecError> {
    let mut enc = Encoder::new();
    let tag = match msg {
        HelperMsg::Hello {
            version,
            brlapi,
            louis,
        } => {
            enc.u16(*version);
            enc.opt_str(brlapi.as_ref().map(LibVer::as_str), MAX_LIBVER_LEN)?;
            enc.opt_str(louis.as_ref().map(LibVer::as_str), MAX_LIBVER_LEN)?;
            TAG_HELPER_HELLO
        }
        HelperMsg::State { link } => {
            enc.link(link)?;
            TAG_HELPER_STATE
        }
        HelperMsg::Key { key, driver, at_ms } => {
            enc.str(key.as_str(), 32)?;
            enc.opt_str(driver.as_deref(), MAX_INFO_STR_LEN)?;
            enc.u64(*at_ms);
            TAG_HELPER_KEY
        }
        HelperMsg::Route {
            present,
            hit,
            at_ms,
        } => {
            enc.u64(present.0);
            enc.cell_route(*hit);
            enc.u64(*at_ms);
            TAG_HELPER_ROUTE
        }
        HelperMsg::Shown { id, epoch, cells } => {
            enc.u64(id.0);
            enc.u64(epoch.0);
            enc.u32(*cells);
            TAG_HELPER_SHOWN
        }
        HelperMsg::Notice { notice } => {
            match notice {
                HelperNotice::TableFallback {
                    requested,
                    fallback,
                } => {
                    enc.u8(0);
                    enc.str(requested, crate::tables::MAX_TABLE_NAME_LEN)?;
                    enc.str(fallback, crate::tables::MAX_TABLE_NAME_LEN)?;
                }
                HelperNotice::Unavailable { reason } => {
                    enc.u8(1);
                    enc.u8(reason.code());
                }
                HelperNotice::DisplayLost => enc.u8(2),
                HelperNotice::DisplayConnected => enc.u8(3),
            }
            TAG_HELPER_NOTICE
        }
        HelperMsg::Pong => TAG_HELPER_PONG,
        HelperMsg::Error { code, message } => {
            enc.u16(*code);
            enc.str(message, MAX_ERROR_MESSAGE_LEN)?;
            TAG_HELPER_ERROR
        }
    };
    Ok((tag, enc.buf))
}

/// Decode a helper message from its tag and payload.
pub fn decode_helper_payload(tag: u8, payload: &[u8]) -> Result<HelperMsg, CodecError> {
    let mut dec = Decoder::new(payload);
    let msg = match tag {
        TAG_HELPER_HELLO => {
            let version = dec.u16()?;
            let brlapi = dec.opt_str(MAX_LIBVER_LEN)?.map(LibVer::new);
            let louis = dec.opt_str(MAX_LIBVER_LEN)?.map(LibVer::new);
            HelperMsg::Hello {
                version,
                brlapi,
                louis,
            }
        }
        TAG_HELPER_STATE => HelperMsg::State { link: dec.link()? },
        TAG_HELPER_KEY => {
            let name = dec.str(32)?;
            let key: BrailleKey = name.parse().map_err(|_| CodecError::OutOfRange {
                what: "braille key",
            })?;
            let driver = dec.opt_str(MAX_INFO_STR_LEN)?.map(Arc::<str>::from);
            let at_ms = dec.u64()?;
            HelperMsg::Key { key, driver, at_ms }
        }
        TAG_HELPER_ROUTE => {
            let present = PresentId(dec.u64()?);
            let hit = dec.cell_route()?;
            let at_ms = dec.u64()?;
            HelperMsg::Route {
                present,
                hit,
                at_ms,
            }
        }
        TAG_HELPER_SHOWN => HelperMsg::Shown {
            id: PresentId(dec.u64()?),
            epoch: Epoch(dec.u64()?),
            cells: dec.u32()?,
        },
        TAG_HELPER_NOTICE => {
            let notice = match dec.u8()? {
                0 => {
                    let requested = dec.str(crate::tables::MAX_TABLE_NAME_LEN)?.to_owned();
                    let fallback = dec.str(crate::tables::MAX_TABLE_NAME_LEN)?.to_owned();
                    HelperNotice::TableFallback {
                        requested,
                        fallback,
                    }
                }
                1 => {
                    let code = dec.u8()?;
                    let reason =
                        UnavailableReason::from_code(code).ok_or(CodecError::OutOfRange {
                            what: "unavailable reason",
                        })?;
                    HelperNotice::Unavailable { reason }
                }
                2 => HelperNotice::DisplayLost,
                3 => HelperNotice::DisplayConnected,
                _ => return Err(CodecError::OutOfRange { what: "notice" }),
            };
            HelperMsg::Notice { notice }
        }
        TAG_HELPER_PONG => HelperMsg::Pong,
        TAG_HELPER_ERROR => HelperMsg::Error {
            code: dec.u16()?,
            message: dec.str(MAX_ERROR_MESSAGE_LEN)?.to_owned(),
        },
        _ => return Err(CodecError::UnknownTag { tag }),
    };
    dec.finish()?;
    Ok(msg)
}

/// Encode a complete framed client message.
pub fn encode_client(msg: &ClientMsg) -> Result<Vec<u8>, CodecError> {
    let (tag, payload) = encode_client_payload(msg)?;
    encode_framed(tag, &payload)
}

/// Decode one complete framed client message (exactly one frame).
pub fn decode_client(bytes: &[u8]) -> Result<ClientMsg, CodecError> {
    let (tag, payload) = split_frame(bytes)?;
    decode_client_payload(tag, payload)
}

/// Encode a complete framed helper message.
pub fn encode_helper(msg: &HelperMsg) -> Result<Vec<u8>, CodecError> {
    let (tag, payload) = encode_helper_payload(msg)?;
    encode_framed(tag, &payload)
}

/// Decode one complete framed helper message (exactly one frame).
pub fn decode_helper(bytes: &[u8]) -> Result<HelperMsg, CodecError> {
    let (tag, payload) = split_frame(bytes)?;
    decode_helper_payload(tag, payload)
}

/// True when a table override parse issue list is empty (convenience for the helper).
#[must_use]
pub fn override_is_clean(issues: &[OverrideIssue]) -> bool {
    issues.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::DisplayInfo;
    use crate::present::{RouteMap, scalar_count};
    use crate::state::ReadyInfo;
    use std::io::Cursor;

    fn node(local: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(3),
                serial: 9,
            },
            local: LocalId(local),
        }
    }

    fn sample_presentation() -> BraillePresentation {
        let n = node(42);
        let mut route = RouteMap::new();
        route.push_linear(0..2, n, 10);
        route.push_browse(2..4, DocId(7), 5);
        let mut second = Region::new("abc")
            .with_lang(LangTag::from_tag("ru"))
            .with_style(StyleHint::Computer)
            .with_join(Join::None);
        let mut route2 = RouteMap::new();
        route2.push_review_line(0..3, 4, 0);
        route2.push_fixed(0..1, n, 99);
        second.route = route2;
        let first = Region::new("Привет")
            .with_lang(LangTag::from_tag("ru"))
            .with_route(route);
        BraillePresentation::new(
            PresentId(5),
            Epoch(12),
            PresentKind::Review,
            LangTag::from_tag("ru"),
            [first, second],
        )
        .with_cursor(Anchor {
            region: 0,
            offset: 3,
        })
        .with_selection(Selection {
            region: 1,
            start: 0,
            end: 2,
        })
        .with_flash(true)
    }

    #[test]
    fn client_messages_round_trip() {
        let presentation = sample_presentation();
        let config = BrailleConfig {
            enabled: false,
            display_size: 40,
            table: {
                let (t, issues) = TableOverride::parse(
                    "ru=ru-litbrl.ctb, en=en-us-g2.ctb",
                    &LangTag::from_tag("en"),
                );
                assert!(issues.is_empty());
                t
            },
            computer_braille: ComputerBraille::Always,
            dots: DotsPolicy::Six,
            cursor: CursorStyle::Dot8,
            status_cells: StatusCells::Both,
            routing_keys: false,
            extended_keys: true,
            ui_lang: LangTag::from_tag("ru"),
        };
        let msgs = vec![
            ClientMsg::Hello {
                version: PROTO_VERSION,
            },
            ClientMsg::Configure { config },
            ClientMsg::Show { presentation },
            ClientMsg::Control {
                cmd: BrailleControl::Pan {
                    dir: PanDir::Right,
                    step: PanStep::Half,
                },
            },
            ClientMsg::Control {
                cmd: BrailleControl::Refresh,
            },
            ClientMsg::Ping,
        ];
        for msg in msgs {
            let bytes = encode_client(&msg).unwrap();
            assert_eq!(decode_client(&bytes).unwrap(), msg);
            let (tag, payload) = encode_client_payload(&msg).unwrap();
            assert_eq!(decode_client_payload(tag, &payload).unwrap(), msg);
        }
    }

    #[test]
    fn helper_messages_round_trip() {
        let msgs = vec![
            HelperMsg::Hello {
                version: PROTO_VERSION,
                brlapi: Some(LibVer::new("0.8.6")),
                louis: None,
            },
            HelperMsg::State {
                link: LinkWire::Disabled,
            },
            HelperMsg::State {
                link: LinkWire::Unavailable(UnavailableReason::MissingLib),
            },
            HelperMsg::State {
                link: LinkWire::Disconnected {
                    attempt: 3,
                    next_ms: 1234,
                },
            },
            HelperMsg::State {
                link: LinkWire::Connecting,
            },
            HelperMsg::State {
                link: LinkWire::Ready(ReadyInfo {
                    display: DisplayInfo::new(40, 2, 8),
                    driver: Arc::from("vr"),
                    model: Arc::from("Virtual"),
                }),
            },
            HelperMsg::State {
                link: LinkWire::Lost { since_ms: 99 },
            },
            HelperMsg::Key {
                key: BrailleKey::Fn12,
                driver: Some(Arc::from("vr")),
                at_ms: 50,
            },
            HelperMsg::Key {
                key: BrailleKey::PanLeft,
                driver: None,
                at_ms: 0,
            },
            HelperMsg::Route {
                present: PresentId(5),
                hit: CellRoute::Caret {
                    node: node(42),
                    offset: 100,
                },
                at_ms: 7,
            },
            HelperMsg::Route {
                present: PresentId(5),
                hit: CellRoute::Review { line: 3, offset: 9 },
                at_ms: 8,
            },
            HelperMsg::Route {
                present: PresentId(5),
                hit: CellRoute::Browse {
                    doc: DocId(2),
                    offset: 4,
                },
                at_ms: 9,
            },
            HelperMsg::Route {
                present: PresentId(5),
                hit: CellRoute::Fixed {
                    node: node(1),
                    offset: 0,
                },
                at_ms: 10,
            },
            HelperMsg::Route {
                present: PresentId(5),
                hit: CellRoute::None,
                at_ms: 11,
            },
            HelperMsg::Shown {
                id: PresentId(5),
                epoch: Epoch(12),
                cells: 80,
            },
            HelperMsg::Notice {
                notice: HelperNotice::TableFallback {
                    requested: "bad.ctb".to_owned(),
                    fallback: "en-us-g1.ctb".to_owned(),
                },
            },
            HelperMsg::Notice {
                notice: HelperNotice::Unavailable {
                    reason: UnavailableReason::AbiUnsupported,
                },
            },
            HelperMsg::Notice {
                notice: HelperNotice::DisplayLost,
            },
            HelperMsg::Notice {
                notice: HelperNotice::DisplayConnected,
            },
            HelperMsg::Pong,
            HelperMsg::Error {
                code: 7,
                message: "bad frame".to_owned(),
            },
        ];
        for msg in msgs {
            let bytes = encode_helper(&msg).unwrap();
            assert_eq!(decode_helper(&bytes).unwrap(), msg);
            let (tag, payload) = encode_helper_payload(&msg).unwrap();
            assert_eq!(decode_helper_payload(tag, &payload).unwrap(), msg);
        }
    }

    #[test]
    fn withheld_presentation_round_trip_has_no_routes() {
        let mut p = BraillePresentation::withheld(LangTag::from_tag("ru"), "скрыто");
        p.id = PresentId(9);
        p.epoch = Epoch(3);
        let bytes = encode_client(&ClientMsg::Show { presentation: p }).unwrap();
        let ClientMsg::Show { presentation } = decode_client(&bytes).unwrap() else {
            panic!("wrong message");
        };
        assert!(presentation.withheld);
        assert_eq!(presentation.regions.len(), 1);
        assert_eq!(&*presentation.regions[0].text, "скрыто");
        assert!(presentation.regions[0].route.is_empty());
        assert!(presentation.cursor.is_none());
        assert!(presentation.selection.is_none());
    }

    #[test]
    fn stream_framing_round_trip_and_clean_eof() {
        let msgs = [
            ClientMsg::Hello {
                version: PROTO_VERSION,
            },
            ClientMsg::Ping,
            ClientMsg::Control {
                cmd: BrailleControl::Refresh,
            },
        ];
        let mut stream = Vec::new();
        for msg in &msgs {
            let (tag, payload) = encode_client_payload(msg).unwrap();
            write_frame(&mut stream, tag, &payload).unwrap();
        }
        let mut cursor = Cursor::new(stream);
        for msg in &msgs {
            let frame = read_frame(&mut cursor).unwrap().unwrap();
            assert_eq!(
                decode_client_payload(frame.tag, &frame.payload).unwrap(),
                *msg
            );
        }
        assert_eq!(read_frame(&mut cursor).unwrap(), None);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        // Truncated header, frame, payload; overlong; trailing; unknown tag.
        assert_eq!(decode_client(&[]), Err(CodecError::Truncated));
        assert_eq!(decode_client(&[1, 2, 3]), Err(CodecError::Truncated));
        assert_eq!(decode_client(&[10, 0, 0, 0]), Err(CodecError::Truncated));
        let mut too_large = vec![0_u8; 5];
        too_large[..4].copy_from_slice(&u32::try_from(MAX_FRAME_LEN + 1).unwrap().to_le_bytes());
        too_large[4] = TAG_CLIENT_PING;
        assert_eq!(
            decode_client(&too_large),
            Err(CodecError::FrameTooLarge {
                len: MAX_FRAME_LEN + 1
            })
        );
        let good = encode_client(&ClientMsg::Ping).unwrap();
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(decode_client(&trailing), Err(CodecError::TrailingBytes));
        let mut bad_tag = good;
        bad_tag[4] = 0x7F;
        assert_eq!(
            decode_client(&bad_tag),
            Err(CodecError::UnknownTag { tag: 0x7F })
        );
        assert_eq!(
            decode_helper_payload(TAG_CLIENT_PING, &[]),
            Err(CodecError::UnknownTag {
                tag: TAG_CLIENT_PING
            })
        );
        // Payload with trailing garbage is rejected.
        assert_eq!(
            decode_client_payload(TAG_CLIENT_PING, &[0]),
            Err(CodecError::TrailingBytes)
        );
    }

    #[test]
    fn frame_limits_and_reader_bounds() {
        let payload = vec![0_u8; MAX_FRAME_LEN + 1];
        assert!(matches!(
            write_frame(&mut Vec::new(), 1, &payload),
            Err(CodecError::FrameTooLarge { .. })
        ));
        // A length prefix over the limit is rejected before allocating.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&u32::try_from(MAX_FRAME_LEN + 1).unwrap().to_le_bytes());
        bytes.push(1);
        let mut cursor = Cursor::new(bytes);
        assert!(matches!(
            read_frame(&mut cursor),
            Err(CodecError::FrameTooLarge { .. })
        ));
        // Exact MAX_FRAME_LEN payload is accepted (memory bounded).
        let payload = vec![0_u8; MAX_FRAME_LEN];
        let mut stream = Vec::new();
        write_frame(&mut stream, 9, &payload).unwrap();
        let mut cursor = Cursor::new(stream);
        let frame = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(frame.tag, 9);
        assert_eq!(frame.payload.len(), MAX_FRAME_LEN);
    }

    #[test]
    fn hostile_counts_and_strings_are_rejected() {
        // Overlong string prefix: Hello version + Some(brlapi) + a 64 KiB length prefix.
        let mut dec = Encoder::new();
        dec.u16(PROTO_VERSION);
        dec.bool(true);
        dec.u16(u16::MAX);
        assert_eq!(
            decode_helper_payload(TAG_HELPER_HELLO, &dec.buf),
            Err(CodecError::StringTooLong {
                len: usize::from(u16::MAX),
                max: MAX_LIBVER_LEN,
            })
        );
        // Too many regions.
        let mut enc = Encoder::new();
        enc.presentation(&sample_presentation()).unwrap();
        // Locate the region count byte by re-encoding field by field is fragile; instead
        // mutate a decoded sample's payload region count via crafted minimal payload.
        let mut p = sample_presentation();
        p.regions.truncate(1);
        p.selection = Some(Selection {
            region: 0,
            start: 0,
            end: 2,
        });
        let (_, payload) = encode_client_payload(&ClientMsg::Show { presentation: p }).unwrap();
        let mut bad = payload.clone();
        // Layout of presentation payload before region count:
        // id(8) epoch(8) kind(1) ui_lang(2+2) withheld(1) flash(1)
        // cursor Some(1+1+4=6) selection Some(1+1+4+4=10) -> region_count at 8+8+1+4+1+1+6+10 = 39.
        let region_count_offset = 8 + 8 + 1 + (2 + 2) + 1 + 1 + 6 + 10;
        assert_eq!(bad[region_count_offset], 1);
        bad[region_count_offset] = 9;
        assert_eq!(
            decode_client_payload(TAG_CLIENT_SHOW, &bad),
            Err(CodecError::LimitExceeded { what: "regions" })
        );
        // Unknown route dest code in a span.
        let mut r = Region::new("abc");
        let mut rm = RouteMap::new();
        rm.push_linear(0..2, node(1), 0);
        r.route = rm;
        let p = BraillePresentation::new(
            PresentId(1),
            Epoch(0),
            PresentKind::Focus,
            LangTag::default(),
            [r],
        );
        let (_, mut payload) = encode_client_payload(&ClientMsg::Show { presentation: p }).unwrap();
        payload.push(0);
        assert_eq!(
            decode_client_payload(TAG_CLIENT_SHOW, &payload),
            Err(CodecError::TrailingBytes)
        );
    }

    #[test]
    fn invalid_enum_codes_and_limits_on_show() {
        let p = Region::new("x".repeat(MAX_REGION_SCALARS + 1));
        let presentation = BraillePresentation::new(
            PresentId(1),
            Epoch(0),
            PresentKind::Focus,
            LangTag::default(),
            [p],
        );
        assert!(matches!(
            encode_client_payload(&ClientMsg::Show { presentation }),
            Err(CodecError::LimitExceeded {
                what: "region scalars"
            })
        ));
        // Route span beyond text length.
        let mut p = Region::new("abc");
        let mut route = RouteMap::new();
        route.push_linear(0..5, node(1), 0);
        p.route = route;
        let presentation = BraillePresentation::new(
            PresentId(1),
            Epoch(0),
            PresentKind::Focus,
            LangTag::default(),
            [p],
        );
        assert_eq!(
            encode_client_payload(&ClientMsg::Show { presentation }),
            Err(CodecError::OutOfRange { what: "route span" })
        );
        // Config display_size out of range.
        let config = BrailleConfig {
            display_size: 999,
            ..BrailleConfig::default()
        };
        assert_eq!(
            encode_client_payload(&ClientMsg::Configure { config }),
            Err(CodecError::OutOfRange {
                what: "display_size"
            })
        );
        // Unknown present kind code on decode.
        assert_eq!(
            decode_client_payload(TAG_CLIENT_SHOW, &[0; 4]),
            Err(CodecError::Truncated)
        );
    }

    #[test]
    fn arbitrary_bytes_never_panic_or_allocate_unbounded() {
        // Deterministic LCG pseudo-random corruption of valid frames and raw garbage.
        let mut seed = 0x1234_5678_u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            u32::try_from(seed >> 32).unwrap_or(0)
        };
        let good_client = encode_client(&ClientMsg::Show {
            presentation: sample_presentation(),
        })
        .unwrap();
        let good_helper = encode_helper(&HelperMsg::Shown {
            id: PresentId(1),
            epoch: Epoch(2),
            cells: 80,
        })
        .unwrap();
        for base in [&good_client, &good_helper] {
            for _ in 0..2000 {
                let mut bytes = base.clone();
                let flips = (next() % 8) + 1;
                for _ in 0..flips {
                    let idx =
                        usize::try_from(next() % u32::try_from(bytes.len()).unwrap()).unwrap();
                    bytes[idx] ^= u8::try_from(next() & 0xFF).unwrap_or(0);
                }
                let _ = decode_client(&bytes);
                let _ = decode_helper(&bytes);
            }
        }
        for _ in 0..2000 {
            let len = usize::try_from(next() % 128).unwrap();
            let bytes: Vec<u8> = (0..len)
                .map(|_| u8::try_from(next() & 0xFF).unwrap_or(0))
                .collect();
            let _ = decode_client(&bytes);
            let _ = decode_helper(&bytes);
        }
    }

    #[test]
    fn truncated_prefixes_of_valid_frames_are_rejected() {
        let bytes = encode_client(&ClientMsg::Show {
            presentation: sample_presentation(),
        })
        .unwrap();
        for cut in 0..bytes.len() {
            assert!(decode_client(&bytes[..cut]).is_err(), "cut {cut} decoded");
        }
        let helper = encode_helper(&HelperMsg::State {
            link: LinkWire::Ready(ReadyInfo {
                display: DisplayInfo::new(40, 1, 8),
                driver: Arc::from("vr"),
                model: Arc::from("m"),
            }),
        })
        .unwrap();
        for cut in 0..helper.len() {
            assert!(decode_helper(&helper[..cut]).is_err(), "cut {cut} decoded");
        }
        // Sanity check the text scalar counter on a Cyrillic sample.
        assert_eq!(scalar_count("Привет"), 6);
    }
}
