// SPDX-License-Identifier: GPL-3.0-or-later
//! Helper-side implementation of `gorca-braille-helper` (ADR-0009 sections 3.2, 8 and 14.2).
//!
//! The binary is the only place in the workspace with `unsafe`: `ffi.rs`, `louis.rs` and
//! `brlapi.rs` dlopen `liblouis`/`libbrlapi`, and every `unsafe` block carries a `// SAFETY:`
//! comment. The translation worker owns all `lou_*` calls and the BrlAPI thread owns the
//! handle; the IPC thread is the single writer of protocol frames.

pub mod brlapi;
pub mod ffi;
pub mod louis;
pub mod server;
pub mod translate;

use std::sync::Arc;

use gorca_braille::keys::BrailleKey;
use gorca_braille::present::PresentId;
use gorca_braille::proto::{ClientMsg, HelperNotice, LibVer};
use gorca_braille::state::{ReadyInfo, UnavailableReason};
use gorca_braille::tables::TableOverride;
use gorca_braille::translate::TranslatedPresentation;
use gorca_model::Epoch;

/// Key acceptance configuration sent to the BrlAPI thread.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyConfig {
    /// Accept routing keys (`ROUTE` and `ROUTE_LINE` blocks).
    pub routing_keys: bool,
    /// Accept extended keys (function keys, help/info/preferences menu).
    pub extended_keys: bool,
}

/// Event from the stdin reader / IPC side.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "one client message in flight; boxing would add an allocation per Show"
)]
pub enum ClientEvent {
    /// A decoded client message.
    Msg(ClientMsg),
    /// Non-fatal payload decode error (the server emits `Error` and keeps reading).
    Error(String),
    /// Fatal framing/stream error (the server emits `Error` and exits).
    Fatal(String),
    /// Clean end of input.
    Eof,
}

/// Event from the BrlAPI thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrlEvent {
    /// Initial or retried library load result.
    Libs {
        /// Library version string when loaded.
        libver: Option<LibVer>,
        /// Load/ABI status.
        status: Result<(), UnavailableReason>,
    },
    /// Connection established and parameters read (before TTY entry).
    Connected {
        /// Session generation.
        generation: u64,
        /// Validated display information.
        info: ReadyInfo,
    },
    /// Connected, but the display parameters are invalid.
    InvalidDisplay {
        /// Session generation.
        generation: u64,
    },
    /// Entering TTY mode or applying keys failed.
    EnterFailed {
        /// Session generation.
        generation: u64,
    },
    /// Connection lost or display went offline/invalid while ready.
    IoLost {
        /// Session generation.
        generation: u64,
    },
    /// Display size or cell dots changed while ready.
    Resized {
        /// Session generation.
        generation: u64,
        /// New validated display information.
        info: ReadyInfo,
    },
    /// A normalized canonical key.
    Key {
        /// Canonical key.
        key: BrailleKey,
        /// Monotonic milliseconds since helper start.
        at_ms: u64,
    },
    /// A routing cell hit (0-based display cell).
    Route {
        /// Display cell.
        cell: u32,
        /// Monotonic milliseconds since helper start.
        at_ms: u64,
    },
    /// A `ROUTE_LINE` key (accepted but unmapped in M10, counted by the server).
    RouteLine {
        /// Cell argument.
        cell: u32,
    },
    /// A frame was written successfully.
    Written {
        /// Session generation.
        generation: u64,
        /// Presentation id.
        id: PresentId,
        /// Presentation epoch.
        epoch: Epoch,
        /// Cells written.
        cells: u32,
    },
    /// Reply to a `BrlCommand::Ping`: proves the BrlAPI thread is not blocked.
    Pong,
}

/// Event from the translation worker.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "worker replies carry one translated presentation at a time"
)]
pub enum WorkerEvent {
    /// Initial or retried library load result.
    Libs {
        /// Library version string when loaded.
        libver: Option<LibVer>,
        /// Load/ABI status.
        status: Result<(), UnavailableReason>,
    },
    /// Table override validation finished.
    Validated {
        /// Configuration generation.
        generation: u64,
        /// Accepted override entries (invalid ones dropped).
        accepted: TableOverride,
        /// `TableFallback` notices for newly seen bad values.
        notices: Vec<HelperNotice>,
        /// Cache generation used for this config.
        cache_generation: u64,
    },
    /// A presentation was translated.
    Translated {
        /// Request sequence number.
        seq: u64,
        /// Translated presentation.
        translated: TranslatedPresentation,
    },
}

/// Unified event delivered to the IPC/server thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    /// Client input side.
    Client(ClientEvent),
    /// BrlAPI thread side.
    Brl(BrlEvent),
    /// Translation worker side.
    Worker(WorkerEvent),
}

/// Shared monotonic start time reference (milliseconds since helper start).
#[derive(Clone, Debug)]
pub struct Clock {
    start: std::time::Instant,
}

impl Clock {
    /// Start a clock at the current instant.
    #[must_use]
    pub fn start() -> Clock {
        Clock {
            start: std::time::Instant::now(),
        }
    }

    /// Milliseconds since the clock start.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Make an `Arc<str>` from a bounded byte slice, truncating on a char boundary (ADR limit).
#[must_use]
pub fn bounded_str(bytes: &[u8], max: usize) -> Arc<str> {
    let end = bytes.len().min(max);
    let mut text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    while text.len() > max {
        text.pop();
    }
    Arc::from(text)
}

/// Table override validation request sent to the translation worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidateRequest {
    /// Configuration generation.
    pub generation: u64,
    /// Requested override entries.
    pub requested: TableOverride,
    /// UI language (fallback resolution).
    pub ui_lang: gorca_braille::present::LangTag,
    /// Cache generation to apply.
    pub cache_generation: u64,
    /// Whether table/computer/dots changed (cache clear).
    pub clear_cache: bool,
}

/// Translation request sent to the translation worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranslateRequest {
    /// Request sequence number.
    pub seq: u64,
    /// Redacted presentation to translate.
    pub presentation: gorca_braille::BraillePresentation,
    /// Effective table policy.
    pub policy: gorca_braille::tables::TablePolicy,
    /// Cache generation (clears the LRU when it changes).
    pub cache_generation: u64,
}
