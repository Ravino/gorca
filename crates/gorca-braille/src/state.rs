// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure state machines for the helper link, frame flash scheduling and reconnect (ADR-0009
//! sections 4.6 and 8.5). Every transition is an exhaustive match with no wildcard arms.

use std::sync::Arc;

use smallvec::SmallVec;

use crate::layout::DisplayInfo;
use crate::present::PresentId;

/// Connect deadline after opening a connection (ADR-0009 section 8.5).
pub const CONNECT_DEADLINE_MS: u64 = 250;
/// Fixed flash duration (ADR-0009 section 4.6, Q-B7).
pub const FLASH_MS: u64 = 2000;

/// Reconnect backoff for attempt numbers 1.. (50, 100, 200, 400, 500, 500... ms).
#[must_use]
pub const fn backoff_ms(attempt: u8) -> u64 {
    match attempt {
        0 | 1 => 50,
        2 => 100,
        3 => 200,
        4 => 400,
        _ => 500,
    }
}

/// Why braille is unavailable.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum UnavailableReason {
    /// `libbrlapi` or `liblouis` is missing.
    MissingLib,
    /// The loaded ABI is unsupported.
    AbiUnsupported,
    /// The display reported invalid dimensions or cell size.
    InvalidDisplay,
}

impl UnavailableReason {
    /// Stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            UnavailableReason::MissingLib => 0,
            UnavailableReason::AbiUnsupported => 1,
            UnavailableReason::InvalidDisplay => 2,
        }
    }

    /// Decode a wire code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<UnavailableReason> {
        match code {
            0 => Some(UnavailableReason::MissingLib),
            1 => Some(UnavailableReason::AbiUnsupported),
            2 => Some(UnavailableReason::InvalidDisplay),
            _ => None,
        }
    }
}

/// Information reported by a Ready helper.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadyInfo {
    /// Display dimensions and reported cell size.
    pub display: DisplayInfo,
    /// Short driver code (for example `vr`).
    pub driver: Arc<str>,
    /// Device model string.
    pub model: Arc<str>,
}

impl ReadyInfo {
    /// Build Ready info.
    #[must_use]
    pub fn new(
        cols: u16,
        rows: u16,
        cell_dots: u8,
        driver: impl Into<Arc<str>>,
        model: impl Into<Arc<str>>,
    ) -> ReadyInfo {
        ReadyInfo {
            display: DisplayInfo::new(cols, rows, cell_dots),
            driver: driver.into(),
            model: model.into(),
        }
    }
}

/// Helper link state (ADR-0009 section 8.5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkState {
    /// Braille disabled; no helper connection.
    Disabled,
    /// Libraries missing or ABI unsupported; no automatic retry.
    Unavailable(UnavailableReason),
    /// Waiting for a reconnect timer.
    Disconnected {
        /// Next connect attempt number.
        attempt: u8,
        /// Monotonic time at which to retry.
        next_ms: u64,
    },
    /// Opening the connection with a deadline.
    Connecting {
        /// Deadline for the connection attempt.
        deadline_ms: u64,
        /// Attempt number (1-based).
        attempt: u8,
    },
    /// Display ready.
    Ready(ReadyInfo),
    /// Display lost; transitions to `Disconnected` on the immediate timer.
    Lost {
        /// Monotonic loss time.
        since_ms: u64,
    },
}

/// Wire form of the link state sent to the daemon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkWire {
    /// Disabled.
    Disabled,
    /// Unavailable.
    Unavailable(UnavailableReason),
    /// Waiting to reconnect.
    Disconnected {
        /// Next connect attempt number.
        attempt: u8,
        /// Monotonic retry time.
        next_ms: u64,
    },
    /// Connecting.
    Connecting,
    /// Ready.
    Ready(ReadyInfo),
    /// Lost.
    Lost {
        /// Monotonic loss time.
        since_ms: u64,
    },
}

impl LinkState {
    /// The wire form of this state.
    #[must_use]
    pub fn wire(&self) -> LinkWire {
        match self {
            LinkState::Disabled => LinkWire::Disabled,
            LinkState::Unavailable(reason) => LinkWire::Unavailable(*reason),
            LinkState::Disconnected { attempt, next_ms } => LinkWire::Disconnected {
                attempt: *attempt,
                next_ms: *next_ms,
            },
            LinkState::Connecting { .. } => LinkWire::Connecting,
            LinkState::Ready(info) => LinkWire::Ready(info.clone()),
            LinkState::Lost { since_ms } => LinkWire::Lost {
                since_ms: *since_ms,
            },
        }
    }
}

/// Input event for the link state machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkEvent {
    /// Enable/disable requests; `libs_ok` is the helper's dlopen result.
    Enable {
        /// Desired enabled state.
        on: bool,
        /// True when libbrlapi and liblouis loaded with a supported ABI.
        libs_ok: bool,
        /// Monotonic time.
        now_ms: u64,
    },
    /// Refresh/Configure while enabled: retry a missing library or lost connection.
    Refresh {
        /// Monotonic time.
        now_ms: u64,
    },
    /// Timer expiry.
    Timer {
        /// Monotonic time.
        now_ms: u64,
    },
    /// Connection established.
    Connected {
        /// Ready display information.
        info: ReadyInfo,
    },
    /// Connection attempt failed, or timeout.
    Failed {
        /// Monotonic time.
        now_ms: u64,
    },
    /// I/O error, EOF or `DEVICE_ONLINE(false)` while Ready.
    IoLost {
        /// Monotonic time.
        now_ms: u64,
    },
    /// Display resized/reconfigured while Ready.
    Resized {
        /// New Ready information.
        info: ReadyInfo,
    },
    /// Helper shutdown.
    Shutdown,
}

/// Side effects emitted by the link state machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkAction {
    /// Send the wire state to the client.
    Emit(LinkWire),
    /// Open the BrlAPI connection before `deadline_ms`.
    OpenConnection {
        /// Absolute deadline.
        deadline_ms: u64,
    },
    /// Close the current handle.
    CloseHandle,
    /// Leave TTY mode and close the handle.
    LeaveTtyAndClose,
    /// Reset the attempt counter after a successful connect.
    ResetBackoff,
    /// Enter TTY mode, apply key filters and read parameters.
    EnterTtyAndApplyKeys,
    /// Re-layout and write the cached presentation.
    Redraw,
    /// Arm the reconnect/Lost timer at `at_ms`.
    ScheduleTimer {
        /// Absolute monotonic time.
        at_ms: u64,
    },
    /// Exit the helper process.
    ExitProcess,
}

type Actions = SmallVec<[LinkAction; 4]>;

/// Advance the link state machine (ADR-0009 section 8.5).
#[must_use]
pub fn link_step(state: LinkState, event: LinkEvent) -> (LinkState, SmallVec<[LinkAction; 4]>) {
    match state {
        LinkState::Disabled => match event {
            LinkEvent::Enable {
                on: true,
                libs_ok: true,
                now_ms,
            } => {
                let deadline_ms = now_ms.saturating_add(CONNECT_DEADLINE_MS);
                let next = LinkState::Connecting {
                    deadline_ms,
                    attempt: 1,
                };
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::OpenConnection { deadline_ms });
                (next, actions)
            }
            LinkEvent::Enable {
                on: true,
                libs_ok: false,
                now_ms: _,
            } => {
                let next = LinkState::Unavailable(UnavailableReason::MissingLib);
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                (next, actions)
            }
            LinkEvent::Enable { on: false, .. }
            | LinkEvent::Refresh { .. }
            | LinkEvent::Timer { .. }
            | LinkEvent::Connected { .. }
            | LinkEvent::Failed { .. }
            | LinkEvent::IoLost { .. }
            | LinkEvent::Resized { .. } => (LinkState::Disabled, Actions::new()),
            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
        LinkState::Unavailable(reason) => match event {
            LinkEvent::Enable {
                on: false,
                libs_ok: _,
                now_ms: _,
            } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(LinkWire::Disabled));
                (LinkState::Disabled, actions)
            }
            LinkEvent::Enable {
                on: true,
                libs_ok: false,
                ..
            }
            | LinkEvent::Timer { .. }
            | LinkEvent::Connected { .. }
            | LinkEvent::Failed { .. }
            | LinkEvent::IoLost { .. }
            | LinkEvent::Resized { .. } => (LinkState::Unavailable(reason), Actions::new()),
            LinkEvent::Enable {
                on: true,
                libs_ok: true,
                now_ms,
            }
            | LinkEvent::Refresh { now_ms } => {
                let deadline_ms = now_ms.saturating_add(CONNECT_DEADLINE_MS);
                let next = LinkState::Connecting {
                    deadline_ms,
                    attempt: 1,
                };
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::OpenConnection { deadline_ms });
                (next, actions)
            }

            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
        LinkState::Disconnected { attempt, next_ms } => match event {
            LinkEvent::Timer { now_ms } => {
                if now_ms >= next_ms {
                    let deadline_ms = now_ms.saturating_add(CONNECT_DEADLINE_MS);
                    let next = LinkState::Connecting {
                        deadline_ms,
                        attempt,
                    };
                    let mut actions = Actions::new();
                    actions.push(LinkAction::Emit(next.wire()));
                    actions.push(LinkAction::OpenConnection { deadline_ms });
                    (next, actions)
                } else {
                    (LinkState::Disconnected { attempt, next_ms }, Actions::new())
                }
            }
            LinkEvent::Enable {
                on: false,
                libs_ok: _,
                now_ms: _,
            } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(LinkWire::Disabled));
                actions.push(LinkAction::CloseHandle);
                (LinkState::Disabled, actions)
            }
            LinkEvent::Enable { on: true, .. }
            | LinkEvent::Connected { .. }
            | LinkEvent::Failed { .. }
            | LinkEvent::IoLost { .. }
            | LinkEvent::Resized { .. } => {
                (LinkState::Disconnected { attempt, next_ms }, Actions::new())
            }
            LinkEvent::Refresh { now_ms } => {
                let deadline_ms = now_ms.saturating_add(CONNECT_DEADLINE_MS);
                let next = LinkState::Connecting {
                    deadline_ms,
                    attempt: attempt.max(1),
                };
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::OpenConnection { deadline_ms });
                (next, actions)
            }

            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
        LinkState::Connecting {
            deadline_ms,
            attempt,
        } => match event {
            LinkEvent::Connected { info } => {
                let next = LinkState::Ready(info);
                let mut actions = Actions::new();
                actions.push(LinkAction::ResetBackoff);
                actions.push(LinkAction::EnterTtyAndApplyKeys);
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::Redraw);
                (next, actions)
            }
            LinkEvent::Failed { now_ms } => {
                let next_attempt = attempt.saturating_add(1);
                let next_ms = now_ms.saturating_add(backoff_ms(next_attempt));
                let next = LinkState::Disconnected {
                    attempt: next_attempt,
                    next_ms,
                };
                let mut actions = Actions::new();
                actions.push(LinkAction::CloseHandle);
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::ScheduleTimer { at_ms: next_ms });
                (next, actions)
            }
            LinkEvent::Timer { now_ms } => {
                if now_ms >= deadline_ms {
                    let next_attempt = attempt.saturating_add(1);
                    let next_ms = now_ms.saturating_add(backoff_ms(next_attempt));
                    let next = LinkState::Disconnected {
                        attempt: next_attempt,
                        next_ms,
                    };
                    let mut actions = Actions::new();
                    actions.push(LinkAction::CloseHandle);
                    actions.push(LinkAction::Emit(next.wire()));
                    actions.push(LinkAction::ScheduleTimer { at_ms: next_ms });
                    (next, actions)
                } else {
                    (
                        LinkState::Connecting {
                            deadline_ms,
                            attempt,
                        },
                        Actions::new(),
                    )
                }
            }
            LinkEvent::Enable {
                on: false,
                libs_ok: _,
                now_ms: _,
            } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::CloseHandle);
                actions.push(LinkAction::Emit(LinkWire::Disabled));
                (LinkState::Disabled, actions)
            }
            LinkEvent::Enable { on: true, .. }
            | LinkEvent::Refresh { .. }
            | LinkEvent::IoLost { .. }
            | LinkEvent::Resized { .. } => (
                LinkState::Connecting {
                    deadline_ms,
                    attempt,
                },
                Actions::new(),
            ),
            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::CloseHandle);
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
        LinkState::Ready(info) => match event {
            LinkEvent::IoLost { now_ms } => {
                let next = LinkState::Lost { since_ms: now_ms };
                let mut actions = Actions::new();
                actions.push(LinkAction::CloseHandle);
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::ScheduleTimer { at_ms: now_ms });
                (next, actions)
            }
            LinkEvent::Resized { info: new_info } => {
                let next = LinkState::Ready(new_info);
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::Redraw);
                (next, actions)
            }
            LinkEvent::Enable {
                on: false,
                libs_ok: _,
                now_ms: _,
            } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::LeaveTtyAndClose);
                actions.push(LinkAction::Emit(LinkWire::Disabled));
                (LinkState::Disabled, actions)
            }
            LinkEvent::Enable { on: true, .. }
            | LinkEvent::Timer { .. }
            | LinkEvent::Connected { .. }
            | LinkEvent::Failed { .. } => (LinkState::Ready(info), Actions::new()),
            LinkEvent::Refresh { now_ms: _ } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::Redraw);
                (LinkState::Ready(info), actions)
            }

            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::LeaveTtyAndClose);
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
        LinkState::Lost { since_ms } => match event {
            LinkEvent::Timer { now_ms } => {
                if now_ms >= since_ms {
                    let next_ms = now_ms.saturating_add(backoff_ms(1));
                    let next = LinkState::Disconnected {
                        attempt: 1,
                        next_ms,
                    };
                    let mut actions = Actions::new();
                    actions.push(LinkAction::Emit(next.wire()));
                    actions.push(LinkAction::ScheduleTimer { at_ms: next_ms });
                    (next, actions)
                } else {
                    (LinkState::Lost { since_ms }, Actions::new())
                }
            }
            LinkEvent::Refresh { now_ms } => {
                let deadline_ms = now_ms.saturating_add(CONNECT_DEADLINE_MS);
                let next = LinkState::Connecting {
                    deadline_ms,
                    attempt: 1,
                };
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(next.wire()));
                actions.push(LinkAction::OpenConnection { deadline_ms });
                (next, actions)
            }
            LinkEvent::Enable {
                on: false,
                libs_ok: _,
                now_ms: _,
            } => {
                let mut actions = Actions::new();
                actions.push(LinkAction::Emit(LinkWire::Disabled));
                (LinkState::Disabled, actions)
            }
            LinkEvent::Enable { on: true, .. }
            | LinkEvent::Connected { .. }
            | LinkEvent::Failed { .. }
            | LinkEvent::IoLost { .. }
            | LinkEvent::Resized { .. } => (LinkState::Lost { since_ms }, Actions::new()),
            LinkEvent::Shutdown => {
                let mut actions = Actions::new();
                actions.push(LinkAction::ExitProcess);
                (LinkState::Disabled, actions)
            }
        },
    }
}

/// Frame/flash scheduling state (ADR-0009 section 4.6).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum FrameState {
    /// No presentation has been shown yet.
    #[default]
    Empty,
    /// A presentation is displayed; `flash_deadline_ms` is set while a flash is active and
    /// `restore` is the previous non-flash presentation to return to.
    Showing {
        /// Currently displayed presentation.
        current: PresentId,
        /// Presentation restored when the flash expires.
        restore: Option<PresentId>,
        /// Flash expiry deadline, `Some` while flashing.
        flash_deadline_ms: Option<u64>,
    },
}

impl FrameState {
    /// The currently displayed presentation id, if any.
    #[must_use]
    pub const fn current(self) -> Option<PresentId> {
        match self {
            FrameState::Empty => None,
            FrameState::Showing { current, .. } => Some(current),
        }
    }

    /// True while a flash presentation is active.
    #[must_use]
    pub const fn is_flashing(self) -> bool {
        match self {
            FrameState::Empty => false,
            FrameState::Showing {
                flash_deadline_ms, ..
            } => flash_deadline_ms.is_some(),
        }
    }

    /// The flash deadline, if flashing.
    #[must_use]
    pub const fn flash_deadline(self) -> Option<u64> {
        match self {
            FrameState::Empty => None,
            FrameState::Showing {
                flash_deadline_ms, ..
            } => flash_deadline_ms,
        }
    }
}

/// Event for the frame/flash scheduler.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FrameEvent {
    /// A new presentation arrived.
    Show {
        /// Presentation id.
        id: PresentId,
        /// Whether it is a flash presentation.
        flash: bool,
        /// Monotonic time.
        now_ms: u64,
    },
    /// Flash timer fired.
    Timer {
        /// Monotonic time.
        now_ms: u64,
    },
    /// Display became Ready again; redraw the current or restored frame.
    Ready {
        /// Monotonic time.
        now_ms: u64,
    },
}

/// Side effects of a frame/flash transition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FrameAction {
    /// Display the given presentation (cache lookup).
    Display(PresentId),
    /// Clear the display (flash expired with no previous frame).
    Clear,
    /// Arm the flash timer at `at_ms`.
    ArmTimer {
        /// Absolute monotonic deadline.
        at_ms: u64,
    },
    /// Cancel the flash timer.
    CancelTimer,
}

fn restore_flash(restore: Option<PresentId>) -> (FrameState, SmallVec<[FrameAction; 3]>) {
    let mut actions = SmallVec::new();
    actions.push(FrameAction::CancelTimer);
    if let Some(prev) = restore {
        actions.insert(0, FrameAction::Display(prev));
        (
            FrameState::Showing {
                current: prev,
                restore: None,
                flash_deadline_ms: None,
            },
            actions,
        )
    } else {
        actions.insert(0, FrameAction::Clear);
        (FrameState::Empty, actions)
    }
}

/// Advance the frame/flash scheduler (ADR-0009 section 4.6).
#[must_use]
pub fn frame_step(
    state: FrameState,
    event: FrameEvent,
) -> (FrameState, SmallVec<[FrameAction; 3]>) {
    match state {
        FrameState::Empty => match event {
            FrameEvent::Show { id, flash, now_ms } => {
                let mut actions = SmallVec::new();
                actions.push(FrameAction::Display(id));
                if flash {
                    let deadline = now_ms.saturating_add(FLASH_MS);
                    actions.push(FrameAction::ArmTimer { at_ms: deadline });
                    (
                        FrameState::Showing {
                            current: id,
                            restore: None,
                            flash_deadline_ms: Some(deadline),
                        },
                        actions,
                    )
                } else {
                    actions.push(FrameAction::CancelTimer);
                    (
                        FrameState::Showing {
                            current: id,
                            restore: None,
                            flash_deadline_ms: None,
                        },
                        actions,
                    )
                }
            }
            FrameEvent::Timer { .. } | FrameEvent::Ready { .. } => {
                (FrameState::Empty, SmallVec::new())
            }
        },
        FrameState::Showing {
            current,
            restore,
            flash_deadline_ms,
        } => match event {
            FrameEvent::Show { id, flash, now_ms } => {
                let mut actions = SmallVec::new();
                actions.push(FrameAction::Display(id));
                if flash {
                    let deadline = now_ms.saturating_add(FLASH_MS);
                    let previous = if flash_deadline_ms.is_some() {
                        restore
                    } else {
                        Some(current)
                    };
                    actions.push(FrameAction::ArmTimer { at_ms: deadline });
                    (
                        FrameState::Showing {
                            current: id,
                            restore: previous,
                            flash_deadline_ms: Some(deadline),
                        },
                        actions,
                    )
                } else {
                    actions.push(FrameAction::CancelTimer);
                    (
                        FrameState::Showing {
                            current: id,
                            restore: None,
                            flash_deadline_ms: None,
                        },
                        actions,
                    )
                }
            }
            FrameEvent::Timer { now_ms } => match flash_deadline_ms {
                Some(deadline) if now_ms >= deadline => restore_flash(restore),
                Some(_) | None => (
                    FrameState::Showing {
                        current,
                        restore,
                        flash_deadline_ms,
                    },
                    SmallVec::new(),
                ),
            },
            FrameEvent::Ready { now_ms } => match flash_deadline_ms {
                Some(deadline) if now_ms >= deadline => restore_flash(restore),
                Some(deadline) => {
                    let mut actions = SmallVec::new();
                    actions.push(FrameAction::Display(current));
                    actions.push(FrameAction::ArmTimer { at_ms: deadline });
                    (
                        FrameState::Showing {
                            current,
                            restore,
                            flash_deadline_ms: Some(deadline),
                        },
                        actions,
                    )
                }
                None => {
                    let mut actions = SmallVec::new();
                    actions.push(FrameAction::Display(current));
                    (
                        FrameState::Showing {
                            current,
                            restore,
                            flash_deadline_ms: None,
                        },
                        actions,
                    )
                }
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(cols: u16) -> ReadyInfo {
        ReadyInfo::new(cols, 1, 8, "vr", "virtual")
    }

    fn sample_states() -> Vec<LinkState> {
        vec![
            LinkState::Disabled,
            LinkState::Unavailable(UnavailableReason::MissingLib),
            LinkState::Disconnected {
                attempt: 2,
                next_ms: 100,
            },
            LinkState::Connecting {
                deadline_ms: 250,
                attempt: 1,
            },
            LinkState::Ready(info(40)),
            LinkState::Lost { since_ms: 500 },
        ]
    }

    fn sample_events() -> Vec<LinkEvent> {
        vec![
            LinkEvent::Enable {
                on: true,
                libs_ok: true,
                now_ms: 1000,
            },
            LinkEvent::Enable {
                on: true,
                libs_ok: false,
                now_ms: 1000,
            },
            LinkEvent::Enable {
                on: false,
                libs_ok: true,
                now_ms: 1000,
            },
            LinkEvent::Refresh { now_ms: 1000 },
            LinkEvent::Timer { now_ms: 0 },
            LinkEvent::Timer { now_ms: 100 },
            LinkEvent::Timer { now_ms: 1000 },
            LinkEvent::Connected { info: info(40) },
            LinkEvent::Failed { now_ms: 1000 },
            LinkEvent::IoLost { now_ms: 1000 },
            LinkEvent::Resized { info: info(80) },
            LinkEvent::Shutdown,
        ]
    }

    #[test]
    fn every_state_event_pair_is_total() {
        for state in sample_states() {
            for event in sample_events() {
                let (next, _) = link_step(state.clone(), event);
                // The resulting state's wire form must be representable.
                let _ = next.wire();
            }
        }
    }

    #[test]
    fn disabled_enable_path() {
        let (state, actions) = link_step(
            LinkState::Disabled,
            LinkEvent::Enable {
                on: true,
                libs_ok: true,
                now_ms: 100,
            },
        );
        assert_eq!(
            state,
            LinkState::Connecting {
                deadline_ms: 350,
                attempt: 1
            }
        );
        assert_eq!(
            actions.as_slice(),
            &[
                LinkAction::Emit(LinkWire::Connecting),
                LinkAction::OpenConnection { deadline_ms: 350 }
            ]
        );

        let (state, actions) = link_step(
            LinkState::Disabled,
            LinkEvent::Enable {
                on: true,
                libs_ok: false,
                now_ms: 100,
            },
        );
        assert_eq!(state, LinkState::Unavailable(UnavailableReason::MissingLib));
        assert_eq!(
            actions.as_slice(),
            &[LinkAction::Emit(LinkWire::Unavailable(
                UnavailableReason::MissingLib
            ))]
        );
    }

    #[test]
    fn connecting_success_resets_backoff_and_redraws() {
        let (state, actions) = link_step(
            LinkState::Connecting {
                deadline_ms: 250,
                attempt: 2,
            },
            LinkEvent::Connected { info: info(40) },
        );
        assert_eq!(state, LinkState::Ready(info(40)));
        assert_eq!(
            actions.as_slice(),
            &[
                LinkAction::ResetBackoff,
                LinkAction::EnterTtyAndApplyKeys,
                LinkAction::Emit(LinkWire::Ready(info(40))),
                LinkAction::Redraw,
            ]
        );
    }

    #[test]
    fn backoff_schedule_and_timeout() {
        assert_eq!(backoff_ms(1), 50);
        assert_eq!(backoff_ms(2), 100);
        assert_eq!(backoff_ms(3), 200);
        assert_eq!(backoff_ms(4), 400);
        assert_eq!(backoff_ms(5), 500);
        assert_eq!(backoff_ms(50), 500);

        // Failure of attempt 1 schedules attempt 2 with 100 ms backoff.
        let (state, actions) = link_step(
            LinkState::Connecting {
                deadline_ms: 250,
                attempt: 1,
            },
            LinkEvent::Failed { now_ms: 1000 },
        );
        assert_eq!(
            state,
            LinkState::Disconnected {
                attempt: 2,
                next_ms: 1100
            }
        );
        assert!(actions.contains(&LinkAction::CloseHandle));
        assert!(actions.contains(&LinkAction::ScheduleTimer { at_ms: 1100 }));

        // Timer before next_ms does nothing.
        let (state2, actions2) = link_step(state.clone(), LinkEvent::Timer { now_ms: 1099 });
        assert_eq!(state2, state);
        assert!(actions2.is_empty());
        // Timer at next_ms opens attempt 2.
        let (state3, actions3) = link_step(state, LinkEvent::Timer { now_ms: 1100 });
        assert_eq!(
            state3,
            LinkState::Connecting {
                deadline_ms: 1350,
                attempt: 2
            }
        );
        assert!(actions3.contains(&LinkAction::OpenConnection { deadline_ms: 1350 }));

        // Connecting timeout behaves like failure.
        let (state, _) = link_step(
            LinkState::Connecting {
                deadline_ms: 1350,
                attempt: 2,
            },
            LinkEvent::Timer { now_ms: 1351 },
        );
        assert_eq!(
            state,
            LinkState::Disconnected {
                attempt: 3,
                next_ms: 1551
            }
        );
        // Timer before the connect deadline keeps Connecting.
        let (state, actions) = link_step(
            LinkState::Connecting {
                deadline_ms: 1350,
                attempt: 2,
            },
            LinkEvent::Timer { now_ms: 1349 },
        );
        assert_eq!(
            state,
            LinkState::Connecting {
                deadline_ms: 1350,
                attempt: 2
            }
        );
        assert!(actions.is_empty());
    }

    #[test]
    fn ready_loss_reconnect_chain() {
        let (state, actions) = link_step(
            LinkState::Ready(info(40)),
            LinkEvent::IoLost { now_ms: 500 },
        );
        assert_eq!(state, LinkState::Lost { since_ms: 500 });
        assert!(actions.contains(&LinkAction::CloseHandle));
        assert!(actions.contains(&LinkAction::Emit(LinkWire::Lost { since_ms: 500 })));
        assert!(actions.contains(&LinkAction::ScheduleTimer { at_ms: 500 }));

        let (state, actions) = link_step(state, LinkEvent::Timer { now_ms: 500 });
        assert_eq!(
            state,
            LinkState::Disconnected {
                attempt: 1,
                next_ms: 550
            }
        );
        assert!(actions.contains(&LinkAction::ScheduleTimer { at_ms: 550 }));

        let (state, _) = link_step(state, LinkEvent::Timer { now_ms: 550 });
        assert_eq!(
            state,
            LinkState::Connecting {
                deadline_ms: 800,
                attempt: 1
            }
        );
    }

    #[test]
    fn unavailable_refresh_retries_and_disable_reaches_disabled() {
        let (state, actions) = link_step(
            LinkState::Unavailable(UnavailableReason::AbiUnsupported),
            LinkEvent::Refresh { now_ms: 10 },
        );
        assert_eq!(
            state,
            LinkState::Connecting {
                deadline_ms: 260,
                attempt: 1
            }
        );
        assert!(actions.contains(&LinkAction::OpenConnection { deadline_ms: 260 }));

        let (state, _) = link_step(
            state,
            LinkEvent::Enable {
                on: false,
                libs_ok: true,
                now_ms: 20,
            },
        );
        assert_eq!(state, LinkState::Disabled);
    }

    #[test]
    fn resize_updates_ready_and_redraws() {
        let (state, actions) = link_step(
            LinkState::Ready(info(40)),
            LinkEvent::Resized { info: info(80) },
        );
        assert_eq!(state, LinkState::Ready(info(80)));
        assert_eq!(
            actions.as_slice(),
            &[
                LinkAction::Emit(LinkWire::Ready(info(80))),
                LinkAction::Redraw
            ]
        );
    }

    #[test]
    fn shutdown_exits_from_every_live_state() {
        for state in sample_states() {
            let (next, actions) = link_step(state, LinkEvent::Shutdown);
            assert_eq!(next, LinkState::Disabled);
            assert!(actions.contains(&LinkAction::ExitProcess));
        }
    }

    fn sample_frame_states() -> Vec<FrameState> {
        vec![
            FrameState::Empty,
            FrameState::Showing {
                current: PresentId(1),
                restore: None,
                flash_deadline_ms: None,
            },
            FrameState::Showing {
                current: PresentId(2),
                restore: Some(PresentId(1)),
                flash_deadline_ms: Some(2000),
            },
        ]
    }

    fn sample_frame_events() -> Vec<FrameEvent> {
        vec![
            FrameEvent::Show {
                id: PresentId(3),
                flash: false,
                now_ms: 100,
            },
            FrameEvent::Show {
                id: PresentId(3),
                flash: true,
                now_ms: 100,
            },
            FrameEvent::Timer { now_ms: 100 },
            FrameEvent::Timer { now_ms: 2000 },
            FrameEvent::Ready { now_ms: 100 },
            FrameEvent::Ready { now_ms: 2500 },
        ]
    }

    #[test]
    fn every_frame_state_event_pair_is_total() {
        for state in sample_frame_states() {
            for event in sample_frame_events() {
                let (next, actions) = frame_step(state, event);
                let _ = next.current();
                let _ = next.is_flashing();
                let _ = next.flash_deadline();
                let _ = actions.len();
            }
        }
    }

    #[test]
    fn flash_schedule_and_restore() {
        let (state, actions) = frame_step(
            FrameState::Empty,
            FrameEvent::Show {
                id: PresentId(1),
                flash: false,
                now_ms: 10,
            },
        );
        assert_eq!(
            state,
            FrameState::Showing {
                current: PresentId(1),
                restore: None,
                flash_deadline_ms: None
            }
        );
        assert_eq!(
            actions.as_slice(),
            &[FrameAction::Display(PresentId(1)), FrameAction::CancelTimer]
        );

        let (state, actions) = frame_step(
            state,
            FrameEvent::Show {
                id: PresentId(2),
                flash: true,
                now_ms: 100,
            },
        );
        assert_eq!(
            state,
            FrameState::Showing {
                current: PresentId(2),
                restore: Some(PresentId(1)),
                flash_deadline_ms: Some(2100)
            }
        );
        assert_eq!(
            actions.as_slice(),
            &[
                FrameAction::Display(PresentId(2)),
                FrameAction::ArmTimer { at_ms: 2100 }
            ]
        );

        // A newer flash replaces the flash and restarts the timer, restoring the original frame.
        let (state, actions) = frame_step(
            state,
            FrameEvent::Show {
                id: PresentId(3),
                flash: true,
                now_ms: 500,
            },
        );
        assert_eq!(
            state,
            FrameState::Showing {
                current: PresentId(3),
                restore: Some(PresentId(1)),
                flash_deadline_ms: Some(2500)
            }
        );
        assert!(actions.contains(&FrameAction::ArmTimer { at_ms: 2500 }));

        // Before expiry nothing happens.
        let (same, actions) = frame_step(state, FrameEvent::Timer { now_ms: 2499 });
        assert_eq!(same, state);
        assert!(actions.is_empty());

        // Expiry restores the previous frame.
        let (state, actions) = frame_step(state, FrameEvent::Timer { now_ms: 2500 });
        assert_eq!(
            state,
            FrameState::Showing {
                current: PresentId(1),
                restore: None,
                flash_deadline_ms: None
            }
        );
        assert_eq!(
            actions.as_slice(),
            &[FrameAction::Display(PresentId(1)), FrameAction::CancelTimer]
        );
    }

    #[test]
    fn newer_non_flash_cancels_flash() {
        let state = FrameState::Showing {
            current: PresentId(2),
            restore: Some(PresentId(1)),
            flash_deadline_ms: Some(2000),
        };
        let (state, actions) = frame_step(
            state,
            FrameEvent::Show {
                id: PresentId(3),
                flash: false,
                now_ms: 500,
            },
        );
        assert_eq!(
            state,
            FrameState::Showing {
                current: PresentId(3),
                restore: None,
                flash_deadline_ms: None
            }
        );
        assert_eq!(
            actions.as_slice(),
            &[FrameAction::Display(PresentId(3)), FrameAction::CancelTimer]
        );
        // Timer after cancellation is ignored.
        let (same, actions) = frame_step(state, FrameEvent::Timer { now_ms: 3000 });
        assert_eq!(same, state);
        assert!(actions.is_empty());
    }

    #[test]
    fn flash_without_previous_clears_on_expiry() {
        let (state, _) = frame_step(
            FrameState::Empty,
            FrameEvent::Show {
                id: PresentId(4),
                flash: true,
                now_ms: 0,
            },
        );
        let (state, actions) = frame_step(state, FrameEvent::Timer { now_ms: 2000 });
        assert_eq!(state, FrameState::Empty);
        assert_eq!(
            actions.as_slice(),
            &[FrameAction::Clear, FrameAction::CancelTimer]
        );
    }

    #[test]
    fn ready_redraws_flash_or_expired_previous() {
        let state = FrameState::Showing {
            current: PresentId(2),
            restore: Some(PresentId(1)),
            flash_deadline_ms: Some(2000),
        };
        // Redraw while flash is still valid.
        let (next, actions) = frame_step(state, FrameEvent::Ready { now_ms: 500 });
        assert_eq!(next, state);
        assert!(actions.contains(&FrameAction::Display(PresentId(2))));
        assert!(actions.contains(&FrameAction::ArmTimer { at_ms: 2000 }));
        // Ready after expiry restores the previous frame.
        let (next, actions) = frame_step(state, FrameEvent::Ready { now_ms: 3000 });
        assert_eq!(
            next,
            FrameState::Showing {
                current: PresentId(1),
                restore: None,
                flash_deadline_ms: None
            }
        );
        assert!(actions.contains(&FrameAction::Display(PresentId(1))));
        assert!(actions.contains(&FrameAction::CancelTimer));
        // Ready without flash redraws current.
        let (next, actions) = frame_step(
            FrameState::Showing {
                current: PresentId(5),
                restore: None,
                flash_deadline_ms: None,
            },
            FrameEvent::Ready { now_ms: 10 },
        );
        assert_eq!(next.current(), Some(PresentId(5)));
        assert!(actions.contains(&FrameAction::Display(PresentId(5))));
    }
}
