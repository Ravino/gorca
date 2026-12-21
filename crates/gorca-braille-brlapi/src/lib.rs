// SPDX-License-Identifier: GPL-3.0-or-later
//! BrlAPI braille backend (ADR-0009 section 3.2).
//!
//! * [`service`] - the daemon-side `BrailleService` implementing
//!   `gorca_output_api::BrailleOut`: latest-wins mailbox, helper supervision, protocol deadlines,
//!   grace timers and key/route/state/notice forwarding.
//! * [`client`] - spawning the helper child and reading/writing protocol frames.
//! * [`watchdog`] - the client-side deadline and backoff timing state.
//!
//! The helper binary (`gorca-braille-helper`) lives in `src/bin` with its implementation in
//! `src/helper/`; this library and `gorca-braille` contain no `unsafe`.

pub mod client;
pub mod service;
pub mod watchdog;

pub use gorca_output_api::BrailleNotice;
pub use service::{
    BrailleDriver, BrailleEventSink, BrailleService, MAILBOX_CAP, NullBrailleSink, ServiceCounters,
    ServiceStats, default_link, loss_grace, ping_interval, shown_deadline, unavailable_reason_code,
    wire_to_link,
};
