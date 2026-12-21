// SPDX-License-Identifier: GPL-3.0-or-later
//! BrlAPI connection thread: `dlopen`, parameter watching, key normalization, `writeDots` /
//! `writeWText`, reconnect-side operations and the internal call watchdog (ADR-0009 section 8).
//!
//! This file is allowed `unsafe` by ADR-0009 section 3.2. Ownership/threading: the [`BrlapiLib`]
//! and the aligned handle buffer are owned by the single BrlAPI thread; every `brlapi__*` call
//! runs on that thread. The watchdog thread only calls `shutdown(2)` on the recorded socket fd
//! under a small state mutex. The server owns the wake pipe and closes it after the thread joins.

#![allow(unsafe_code)]

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gorca_braille::keys::BrailleKey;
use gorca_braille::present::PresentId;
use gorca_braille::proto::LibVer;
use gorca_braille::state::{ReadyInfo, UnavailableReason};
use gorca_model::Epoch;

use super::ffi::{Dlopen, LibError, WakePipe, drain_fd, poll_fds, shutdown_fd, wake_fd};
use super::{BrlEvent, Clock, Event, KeyConfig, bounded_str};

/// `brlapi_keyCode_t` flags/type/block layout (brlapi_keycodes.h, P-5).
const KEY_TYPE_MASK: u64 = 0xE000_0000;
const KEY_TYPE_CMD: u64 = 0x2000_0000;
const KEY_CODE_MASK: u64 = 0x1FFF_FFFF;
const KEY_FLAGS_SHIFT: u32 = 32;
/// `BRLAPI_KEY_FLG_MOTION_ROUTE` in the upper flag word.
const FLG_MOTION_ROUTE: u64 = 0x0400;
/// `BRLAPI_KEY_SYM_FUNCTION` is XK_F1; fn1..=fn12 are X11 keysyms F1..=F12
/// (0xFFBE..=0xFFC9). brltty 6.7 vr maps `KEY_FUNCTION n` to `SYM_FUNCTION + n`, so the
/// virtual driver reachable keys are fn2..=fn12.
const SYM_FUNCTION: u64 = 0xFFBE;
const SYM_FUNCTION_LAST: u64 = SYM_FUNCTION + 11;
/// Driver code whose virtual display protocol numbers routing cells from 1.
const DRIVER_VR: &str = "vr";
/// `BRLAPI_TTY_DEFAULT` and the headless fallback TTY number.
const TTY_DEFAULT: c_int = -1;
const TTY_FALLBACK: c_int = 0;
/// `BRLAPI_PARAMF_GLOBAL`.
const PARAMF_GLOBAL: u32 = 1;
/// `brlapi_error` codes used on the hot path.
const ERROR_LIBCERR: c_int = 11;
/// Parameter ids from `brlapi_param.h`.
const PARAM_DRIVER_CODE: c_int = 3;
const PARAM_DEVICE_MODEL: c_int = 5;
const PARAM_DISPLAY_SIZE: c_int = 6;
const PARAM_DEVICE_ONLINE: c_int = 9;
const PARAM_DEVICE_CELL_SIZE: c_int = 31;
/// Range types from `brlapi_rangeType_t`.
const RANGE_ALL: c_int = 0;
const RANGE_COMMAND: c_int = 2;
const RANGE_KEY: c_int = 3;
/// BRLTTY command arguments in command block 0 (brlapi_constants.h, P-5).
const CMD_LNUP: u32 = 1;
const CMD_LNDN: u32 = 2;
const CMD_WINUP: u32 = 3;
const CMD_WINDN: u32 = 4;
const CMD_TOP: u32 = 9;
const CMD_BOT: u32 = 10;
const CMD_CHRLT: u32 = 19;
const CMD_CHRRT: u32 = 20;
const CMD_HWINLT: u32 = 21;
const CMD_HWINRT: u32 = 22;
const CMD_FWINLT: u32 = 23;
const CMD_FWINRT: u32 = 24;
const CMD_LNBEG: u32 = 27;
const CMD_LNEND: u32 = 28;
const CMD_HOME: u32 = 29;
const CMD_BACK: u32 = 30;
const CMD_HELP: u32 = 49;
const CMD_INFO: u32 = 50;
const CMD_PREFMENU: u32 = 52;
const CMD_REFRESH: u32 = 127;
const BLK_ROUTE: u32 = 1;
const BLK_ROUTE_LINE: u32 = 24;
/// Internal watchdog threshold (ADR-0009 section 8.2).
pub const WATCHDOG_TIMEOUT_MS: u64 = 200;
/// Hard bound for a single BrlAPI call. If `shutdown(fd)` (or a pre-fd
/// `openConnection`) does not unblock the call by then, the helper exits so the client
/// observes the stall and restarts it (ADR-0009 section 8.2).
pub const WATCHDOG_HARD_TIMEOUT_MS: u64 = 1500;
/// Process exit status when the hard watchdog fires.
pub const WATCHDOG_EXIT_CODE: c_int = 75;

/// Extended command arguments accepted with `extended_keys = true`.
const EXTENDED_COMMANDS: [u32; 3] = [CMD_HELP, CMD_INFO, CMD_PREFMENU];

/// Basic command arguments accepted with `extended_keys = false`.
const BASIC_COMMANDS: [u32; 17] = [
    CMD_FWINLT,
    CMD_FWINRT,
    CMD_HWINLT,
    CMD_HWINRT,
    CMD_CHRLT,
    CMD_CHRRT,
    CMD_LNUP,
    CMD_LNDN,
    CMD_TOP,
    CMD_BOT,
    CMD_LNBEG,
    CMD_LNEND,
    CMD_WINUP,
    CMD_WINDN,
    CMD_HOME,
    CMD_BACK,
    CMD_REFRESH,
];

/// Decoded effect of one BrlAPI key code.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum KeyOutcome {
    /// A canonical display key to forward.
    Key(BrailleKey),
    /// A positional route hit on a 0-based display cell.
    Route {
        /// Display cell.
        cell: u32,
    },
    /// A `ROUTE_LINE` key (accepted but not mapped in M10).
    RouteLine {
        /// Cell argument.
        cell: u32,
    },
    /// A known key rejected because of unsupported flags.
    IgnoredFlags,
    /// An unknown or currently unaccepted key (counted and dropped).
    Unknown,
}

fn decode_command(arg_or_block: u32, block: u32, cfg: KeyConfig) -> KeyOutcome {
    if block == 0 {
        let basic = match arg_or_block {
            CMD_FWINLT => Some(BrailleKey::PanLeft),
            CMD_FWINRT => Some(BrailleKey::PanRight),
            CMD_HWINLT => Some(BrailleKey::PanLeftHalf),
            CMD_HWINRT => Some(BrailleKey::PanRightHalf),
            CMD_CHRLT => Some(BrailleKey::CellLeft),
            CMD_CHRRT => Some(BrailleKey::CellRight),
            CMD_LNUP => Some(BrailleKey::LineUp),
            CMD_LNDN => Some(BrailleKey::LineDown),
            CMD_TOP => Some(BrailleKey::Top),
            CMD_BOT => Some(BrailleKey::Bottom),
            CMD_LNBEG => Some(BrailleKey::LineStart),
            CMD_LNEND => Some(BrailleKey::LineEnd),
            CMD_WINUP => Some(BrailleKey::WinUp),
            CMD_WINDN => Some(BrailleKey::WinDown),
            CMD_HOME => Some(BrailleKey::Home),
            CMD_BACK => Some(BrailleKey::Back),
            CMD_REFRESH => Some(BrailleKey::Refresh),
            _ => None,
        };
        if let Some(key) = basic {
            return KeyOutcome::Key(key);
        }
        let extended = match arg_or_block {
            CMD_PREFMENU => Some(BrailleKey::PrefMenu),
            CMD_INFO => Some(BrailleKey::Info),
            CMD_HELP => Some(BrailleKey::Help),
            _ => None,
        };
        if let Some(key) = extended
            && cfg.extended_keys
        {
            return KeyOutcome::Key(key);
        }
        return KeyOutcome::Unknown;
    }
    if block == BLK_ROUTE {
        if !cfg.routing_keys {
            return KeyOutcome::Unknown;
        }
        return KeyOutcome::Route { cell: arg_or_block };
    }
    if block == BLK_ROUTE_LINE {
        if !cfg.routing_keys {
            return KeyOutcome::Unknown;
        }
        return KeyOutcome::RouteLine { cell: arg_or_block };
    }
    KeyOutcome::Unknown
}

/// Convert a BrlAPI routing argument into a 0-based display cell.
///
/// BrlAPI defines the `ROUTE` argument as a 0-based cell, but brltty 6.7's `vr` virtual
/// display passes its 1-based wire cell number through unchanged (P-10: `Route 1` reaches a
/// client as block 1 arg 1). Compensate for that driver quirk; real drivers keep the BrlAPI
/// 0-based convention.
#[must_use]
fn route_cell_from_brlapi(arg: u32, driver: Option<&str>) -> u32 {
    if driver == Some(DRIVER_VR) {
        arg.saturating_sub(1)
    } else {
        arg
    }
}

/// Decode and normalize one raw BrlAPI key code against the current key configuration.
#[must_use]
pub fn decode_key(code: u64, cfg: KeyConfig) -> KeyOutcome {
    let key_type = code & KEY_TYPE_MASK;
    let flags = code >> KEY_FLAGS_SHIFT;
    if key_type == KEY_TYPE_CMD {
        let block = u32::try_from((code >> 16) & 0x1FFF).unwrap_or(0);
        let arg = u32::try_from(code & 0xFFFF).unwrap_or(0);
        let outcome = decode_command(arg, block, cfg);
        match outcome {
            KeyOutcome::Route { .. } | KeyOutcome::RouteLine { .. } => {
                if flags != 0 && flags != FLG_MOTION_ROUTE {
                    KeyOutcome::IgnoredFlags
                } else {
                    outcome
                }
            }
            other => other,
        }
    } else if key_type == 0 {
        let keysym = code & KEY_CODE_MASK;
        if (SYM_FUNCTION..=SYM_FUNCTION_LAST).contains(&keysym) {
            if !cfg.extended_keys {
                return KeyOutcome::Unknown;
            }
            let n = keysym - SYM_FUNCTION + 1;
            let key = match n {
                1 => Some(BrailleKey::Fn1),
                2 => Some(BrailleKey::Fn2),
                3 => Some(BrailleKey::Fn3),
                4 => Some(BrailleKey::Fn4),
                5 => Some(BrailleKey::Fn5),
                6 => Some(BrailleKey::Fn6),
                7 => Some(BrailleKey::Fn7),
                8 => Some(BrailleKey::Fn8),
                9 => Some(BrailleKey::Fn9),
                10 => Some(BrailleKey::Fn10),
                11 => Some(BrailleKey::Fn11),
                12 => Some(BrailleKey::Fn12),
                _ => None,
            };
            match key {
                Some(key) => KeyOutcome::Key(key),
                None => KeyOutcome::Unknown,
            }
        } else {
            KeyOutcome::Unknown
        }
    } else {
        KeyOutcome::Unknown
    }
}

/// Key codes for the basic command set accepted with `extended_keys = false`.
#[must_use]
pub fn basic_key_codes() -> Vec<u64> {
    BASIC_COMMANDS
        .iter()
        .map(|arg| KEY_TYPE_CMD | u64::from(*arg))
        .collect()
}

/// Extended command/function key codes accepted with `extended_keys = true`.
#[must_use]
pub fn extended_key_codes() -> Vec<u64> {
    let mut codes: Vec<u64> = EXTENDED_COMMANDS
        .iter()
        .map(|arg| KEY_TYPE_CMD | u64::from(*arg))
        .collect();
    codes.extend(SYM_FUNCTION..=SYM_FUNCTION_LAST);
    codes
}

/// Exact key codes accepted by the client for a configuration.
///
/// The helper never accepts `RANGE_ALL`: brltty 6.7 defers the braille driver restart on
/// display unplug while a client accepts `RESTARTBRL` (0x2000004a), which stretches unplug
/// reconnect past the 2 s budget. Accept only the basic set, routing blocks (separately),
/// and, when enabled, the extended commands plus function keys.
#[must_use]
pub fn accepted_key_codes(cfg: KeyConfig) -> Vec<u64> {
    let mut codes = basic_key_codes();
    if cfg.extended_keys {
        codes.extend(extended_key_codes());
    }
    codes
}

/// Command-block key values accepted for routing when `routing_keys = true`.
#[must_use]
pub fn route_block_codes() -> [u64; 2] {
    [
        KEY_TYPE_CMD | (u64::from(BLK_ROUTE) << 16),
        KEY_TYPE_CMD | (u64::from(BLK_ROUTE_LINE) << 16),
    ]
}

type BrlapiVersionFn = unsafe extern "C" fn(*mut c_int, *mut c_int, *mut c_int);
type GetHandleSizeFn = unsafe extern "C" fn() -> usize;
type OpenConnectionFn = unsafe extern "C" fn(
    handle: *mut c_void,
    desired: *const ConnectionSettings,
    actual: *mut ConnectionSettings,
) -> c_int;
type CloseConnectionFn = unsafe extern "C" fn(handle: *mut c_void);
type GetFdFn = unsafe extern "C" fn(handle: *mut c_void) -> c_int;
type EnterTtyFn =
    unsafe extern "C" fn(handle: *mut c_void, tty: c_int, driver: *const c_char) -> c_int;
type LeaveTtyFn = unsafe extern "C" fn(handle: *mut c_void) -> c_int;
type WriteDotsFn = unsafe extern "C" fn(handle: *mut c_void, dots: *const u8) -> c_int;
type WriteWTextFn =
    unsafe extern "C" fn(handle: *mut c_void, cursor: c_int, text: *const i32) -> c_int;
type ReadKeyFn = unsafe extern "C" fn(handle: *mut c_void, wait: c_int, code: *mut u64) -> c_int;
type KeysFn = unsafe extern "C" fn(
    handle: *mut c_void,
    range_type: c_int,
    keys: *const u64,
    count: c_uint,
) -> c_int;
type GetParameterFn = unsafe extern "C" fn(
    handle: *mut c_void,
    parameter: c_int,
    subparam: u64,
    flags: u32,
    data: *mut c_void,
    len: usize,
) -> isize;
type ParamCallback = unsafe extern "C" fn(
    parameter: c_int,
    subparam: u64,
    flags: u32,
    priv_data: *mut c_void,
    data: *const c_void,
    len: usize,
);
type WatchParameterFn = unsafe extern "C" fn(
    handle: *mut c_void,
    parameter: c_int,
    subparam: u64,
    flags: u32,
    func: ParamCallback,
    priv_data: *mut c_void,
    data: *mut c_void,
    len: usize,
) -> *mut c_void;
type UnwatchParameterFn =
    unsafe extern "C" fn(handle: *mut c_void, descriptor: *mut c_void) -> c_int;
type ErrorLocationFn = unsafe extern "C" fn() -> *mut BrlapiError;
type ExceptionHandlerFn = unsafe extern "C" fn(*mut c_void, c_int, u32, *const c_void, usize);
type SetExceptionHandlerFn = unsafe extern "C" fn(*mut c_void, ExceptionHandlerFn) -> *const c_void;

/// Non-aborting BrlAPI protocol exception handler.
///
/// libbrlapi's default handler aborts the process. Returning lets the failing BrlAPI call
/// report EOF; the helper then treats it as link loss (`IoLost`) and reconnects.
unsafe extern "C" fn brl_exception_handler(
    _handle: *mut c_void,
    _error: c_int,
    _typ: u32,
    _packet: *const c_void,
    _size: usize,
) {
}

#[repr(C)]
struct ConnectionSettings {
    auth: *const c_char,
    host: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct BrlapiError {
    brlerrno: c_int,
    libcerrno: c_int,
    gaierrno: c_int,
    errfun: *const c_char,
}

/// Library load failure (maps to `UnavailableReason`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadError {
    /// `libbrlapi` could not be loaded.
    MissingLib,
    /// The library exists but its ABI/version is unsupported or a symbol is missing.
    AbiUnsupported(String),
}

impl LoadError {
    /// Map to the wire `UnavailableReason`.
    #[must_use]
    pub fn reason(&self) -> UnavailableReason {
        match self {
            LoadError::MissingLib => UnavailableReason::MissingLib,
            LoadError::AbiUnsupported(_) => UnavailableReason::AbiUnsupported,
        }
    }
}

struct BrlapiLib {
    get_handle_size_fn: GetHandleSizeFn,
    open_fn: OpenConnectionFn,
    close_fn: CloseConnectionFn,
    get_fd_fn: GetFdFn,
    enter_tty_fn: EnterTtyFn,
    leave_tty_fn: LeaveTtyFn,
    write_dots_fn: WriteDotsFn,
    write_wtext_fn: WriteWTextFn,
    read_key_fn: ReadKeyFn,
    ignore_keys_fn: KeysFn,
    accept_keys_fn: KeysFn,
    get_param_fn: GetParameterFn,
    watch_param_fn: WatchParameterFn,
    unwatch_param_fn: UnwatchParameterFn,
    error_location_fn: ErrorLocationFn,
    set_exception_fn: SetExceptionHandlerFn,
    version: String,
    _dl: Dlopen,
}

impl std::fmt::Debug for BrlapiLib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrlapiLib")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

fn sym<T: Copy>(lib: &Dlopen, name: &str) -> Result<T, LoadError> {
    lib.symbol(name).map_err(|e| match e {
        LibError::MissingLib => LoadError::MissingLib,
        LibError::MissingSymbol(s) => LoadError::AbiUnsupported(format!("missing {s}")),
    })
}

impl BrlapiLib {
    fn load() -> Result<BrlapiLib, LoadError> {
        let lib =
            Dlopen::open_first(&["libbrlapi.so.0.8", "libbrlapi.so.0"]).map_err(|e| match e {
                LibError::MissingLib => LoadError::MissingLib,
                LibError::MissingSymbol(s) => LoadError::AbiUnsupported(format!("missing {s}")),
            })?;
        let version_fn: BrlapiVersionFn = sym(&lib, "brlapi_getLibraryVersion")?;
        let mut major: c_int = 0;
        let mut minor: c_int = 0;
        let mut revision: c_int = 0;
        // SAFETY: `brlapi_getLibraryVersion` writes three ints through the provided pointers.
        unsafe {
            version_fn(&raw mut major, &raw mut minor, &raw mut revision);
        }
        if major != 0 || minor != 8 {
            return Err(LoadError::AbiUnsupported(format!(
                "libbrlapi {major}.{minor}.{revision}"
            )));
        }
        let version = format!("{major}.{minor}.{revision}");
        Ok(BrlapiLib {
            get_handle_size_fn: sym(&lib, "brlapi_getHandleSize")?,
            open_fn: sym(&lib, "brlapi__openConnection")?,
            close_fn: sym(&lib, "brlapi__closeConnection")?,
            get_fd_fn: sym(&lib, "brlapi__getFileDescriptor")?,
            enter_tty_fn: sym(&lib, "brlapi__enterTtyMode")?,
            leave_tty_fn: sym(&lib, "brlapi__leaveTtyMode")?,
            write_dots_fn: sym(&lib, "brlapi__writeDots")?,
            write_wtext_fn: sym(&lib, "brlapi__writeWText")?,
            read_key_fn: sym(&lib, "brlapi__readKey")?,
            ignore_keys_fn: sym(&lib, "brlapi__ignoreKeys")?,
            accept_keys_fn: sym(&lib, "brlapi__acceptKeys")?,
            get_param_fn: sym(&lib, "brlapi__getParameter")?,
            watch_param_fn: sym(&lib, "brlapi__watchParameter")?,
            unwatch_param_fn: sym(&lib, "brlapi__unwatchParameter")?,
            error_location_fn: sym(&lib, "brlapi_error_location")?,
            set_exception_fn: sym(&lib, "brlapi__setExceptionHandler")?,
            version,
            _dl: lib,
        })
    }

    fn last_error(&self) -> (c_int, c_int) {
        // SAFETY: `brlapi_error_location` returns a thread-local pointer valid until the next
        // libbrlapi call on this thread; we read only the two leading int fields.
        let ptr = unsafe { (self.error_location_fn)() };
        if ptr.is_null() {
            (0, 0)
        } else {
            // SAFETY: non-null pointer to the thread-local error struct documented by libbrlapi.
            let err = unsafe { *ptr };
            (err.brlerrno, err.libcerrno)
        }
    }

    fn handle_size(&self) -> Result<usize, LoadError> {
        // SAFETY: `brlapi_getHandleSize` takes no arguments.
        let size = unsafe { (self.get_handle_size_fn)() };
        if size == 0 || size > 1 << 20 {
            return Err(LoadError::AbiUnsupported(format!("handle size {size}")));
        }
        Ok(size)
    }
}

/// A zeroed, 16-byte-aligned `brlapi_handle_t` buffer.
struct HandleBuf {
    ptr: NonNull<u8>,
    layout: Layout,
}

impl std::fmt::Debug for HandleBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandleBuf")
            .field("size", &self.layout.size())
            .finish_non_exhaustive()
    }
}

impl HandleBuf {
    fn new(size: usize) -> Option<HandleBuf> {
        let layout = Layout::from_size_align(size.max(16), 16).ok()?;
        // SAFETY: `layout` has non-zero size; `alloc_zeroed` returns a valid pointer or null.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw)?;
        Some(HandleBuf { ptr, layout })
    }

    fn as_mut(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }
}

impl Drop for HandleBuf {
    fn drop(&mut self) {
        // SAFETY: released once with the same layout used for `alloc_zeroed`.
        unsafe {
            dealloc(self.ptr.as_ptr(), self.layout);
        }
    }
}

/// State shared with the call watchdog thread.
struct WatchdogInner {
    fd: c_int,
    busy_since: Option<Instant>,
    shutdown_sent: bool,
    fired: bool,
}

struct WatchdogShared {
    inner: Mutex<WatchdogInner>,
}

/// Action selected by the watchdog for a blocked BrlAPI call.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum WatchdogAction {
    /// Call still within budget, or already interrupted and waiting for it to return.
    Wait,
    /// Call exceeded [`WATCHDOG_TIMEOUT_MS`] and the socket fd is known: shut it down.
    ShutdownFd,
    /// Call stayed blocked through [`WATCHDOG_HARD_TIMEOUT_MS`]; exit the helper so the
    /// client can observe the stall and restart it.
    ForceExit,
}

fn watchdog_action(fd: c_int, elapsed_ms: u64, shutdown_sent: bool) -> WatchdogAction {
    if elapsed_ms < WATCHDOG_TIMEOUT_MS {
        return WatchdogAction::Wait;
    }
    if fd >= 0 && !shutdown_sent {
        return WatchdogAction::ShutdownFd;
    }
    if elapsed_ms >= WATCHDOG_HARD_TIMEOUT_MS {
        return WatchdogAction::ForceExit;
    }
    WatchdogAction::Wait
}

/// Last-resort exit from the watchdog thread. The helper is disposable; closing stdout lets
/// the client observe EOF/exit and restart with backoff.
fn watchdog_force_exit() -> ! {
    const MESSAGE: &[u8] = b"gorca-braille-helper: BrlAPI call stalled; exiting\n";
    // SAFETY: `write` to fd 2 is best-effort and `_exit` terminates the process immediately
    // without running destructors or flushing locks held by the stalled BrlAPI thread.
    unsafe {
        let _ = libc::write(2, MESSAGE.as_ptr().cast(), MESSAGE.len());
        libc::_exit(WATCHDOG_EXIT_CODE);
    }
}

/// Internal soft watchdog: after `WATCHDOG_TIMEOUT_MS` inside one BrlAPI call it calls
/// `shutdown(fd)` to interrupt the blocked socket operation. If the call stays blocked
/// (including `openConnection` before an fd exists), it exits the helper at
/// `WATCHDOG_HARD_TIMEOUT_MS`.
struct Watchdog {
    shared: Arc<WatchdogShared>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Watchdog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watchdog").finish_non_exhaustive()
    }
}

impl Watchdog {
    fn spawn() -> Watchdog {
        let shared = Arc::new(WatchdogShared {
            inner: Mutex::new(WatchdogInner {
                fd: -1,
                busy_since: None,
                shutdown_sent: false,
                fired: false,
            }),
        });
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_shared = Arc::clone(&shared);
        let thread_stop = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("gorca-brl-watchdog".to_owned())
            .spawn(move || watchdog_loop(&thread_shared, &thread_stop))
            .ok();
        Watchdog { shared, stop, join }
    }

    fn set_fd(&self, fd: c_int) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.fd = fd;
        }
    }

    fn clear_fd(&self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.fd = -1;
            inner.busy_since = None;
            inner.shutdown_sent = false;
            inner.fired = false;
        }
    }

    fn begin(&self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.busy_since = Some(Instant::now());
            inner.shutdown_sent = false;
            inner.fired = false;
        }
    }

    fn end(&self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.busy_since = None;
            inner.shutdown_sent = false;
        }
    }

    /// True when the watchdog interrupted the current guarded call.
    fn fired(&self) -> bool {
        self.shared.inner.lock().is_ok_and(|inner| inner.fired)
    }

    /// Run one blocking FFI call under the watchdog; never holds the state mutex during `f`.
    fn guard<T>(&self, f: impl FnOnce() -> T) -> T {
        self.begin();
        let out = f();
        self.end();
        out
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Ok(mut stopped) = self.stop.0.lock() {
            *stopped = true;
            self.stop.1.notify_all();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn watchdog_loop(shared: &WatchdogShared, stop: &(Mutex<bool>, Condvar)) {
    let Ok(mut stopped) = stop.0.lock() else {
        return;
    };
    loop {
        if *stopped {
            return;
        }
        let Ok((guard, _)) = stop.1.wait_timeout(stopped, Duration::from_millis(20)) else {
            return;
        };
        stopped = guard;
        if *stopped {
            return;
        }
        if let Ok(mut inner) = shared.inner.lock() {
            let Some(since) = inner.busy_since else {
                continue;
            };
            let elapsed_ms = u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX);
            match watchdog_action(inner.fd, elapsed_ms, inner.shutdown_sent) {
                WatchdogAction::Wait => {}
                WatchdogAction::ShutdownFd => {
                    inner.shutdown_sent = true;
                    inner.fired = true;
                    // Keep the state lock while shutting down so `end()` from the BrlAPI
                    // thread cannot complete and start a new call before the fd is closed.
                    shutdown_fd(inner.fd);
                }
                WatchdogAction::ForceExit => {
                    inner.fired = true;
                    watchdog_force_exit();
                }
            }
        }
    }
}

/// Parameter callback private data: sets a dirty flag and wakes the BrlAPI thread.
struct ParamsSignal {
    dirty: AtomicBool,
    wake_fd: c_int,
}

unsafe extern "C" fn param_callback(
    _parameter: c_int,
    _subparam: u64,
    _flags: u32,
    priv_data: *mut c_void,
    _data: *const c_void,
    _len: usize,
) {
    if priv_data.is_null() {
        return;
    }
    // SAFETY: `priv_data` is the `Box<ParamsSignal>` kept alive by the BrlAPI thread while the
    // watch descriptors are registered; the callback runs on that same thread inside libbrlapi
    // calls or from the server wake path.
    let signal = unsafe { &*priv_data.cast::<ParamsSignal>() };
    signal.dirty.store(true, Ordering::Release);
    wake_fd(signal.wake_fd);
}

/// Outcome of reading the watched parameters.
enum ParamState {
    Online(ReadyInfo),
    Offline,
    Invalid,
}

/// Commands from the server to the BrlAPI thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrlCommand {
    /// (Re)load libbrlapi if it is not loaded yet.
    Load,
    /// Open a connection; the thread reads parameters and reports `Connected`/`InvalidDisplay`/
    /// `IoLost`.
    Open {
        /// Session generation.
        generation: u64,
        /// Absolute monotonic connect deadline (informational; enforced by the server).
        deadline_ms: u64,
    },
    /// Enter TTY mode and apply the key filters.
    EnterTty {
        /// Session generation.
        generation: u64,
        /// Key acceptance configuration.
        keys: KeyConfig,
    },
    /// Update key acceptance while connected.
    SetKeys {
        /// Session generation.
        generation: u64,
        /// Key acceptance configuration.
        keys: KeyConfig,
    },
    /// Write one frame (latest wins when several are queued).
    Write {
        /// Session generation.
        generation: u64,
        /// Presentation id.
        id: PresentId,
        /// Presentation epoch.
        epoch: Epoch,
        /// Final ISO cells (`cols * rows`, row-major).
        cells: Vec<u8>,
        /// Server cursor cell (0-based full-display cell) when `writeWText` is required.
        cursor: Option<u16>,
        /// OR mask used on the cursor cell when `writeWText` fails and 8-dot fallback applies.
        fallback_cursor_mask: Option<u8>,
    },
    /// Close the connection.
    Close {
        /// Session generation to close.
        generation: u64,
    },
    /// Leave TTY mode and close the connection.
    LeaveAndClose {
        /// Session generation to close.
        generation: u64,
    },
    /// Liveness probe: reply `BrlEvent::Pong` from this thread.
    Ping,
    /// Stop the thread.
    Shutdown,
}

/// Handle to the BrlAPI thread and its wake pipe.
pub struct BrlapiWorker {
    tx: Sender<BrlCommand>,
    wake: WakePipe,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for BrlapiWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrlapiWorker")
            .field("running", &self.join.is_some())
            .finish_non_exhaustive()
    }
}

impl BrlapiWorker {
    /// Spawn the BrlAPI thread; it loads libbrlapi immediately and reports `BrlEvent::Libs`.
    pub fn spawn(events: Sender<Event>, clock: Clock) -> Option<BrlapiWorker> {
        let Ok(wake) = WakePipe::new() else {
            return None;
        };
        let (tx, rx) = channel();
        let read_fd = wake.read_fd();
        let write_fd = wake.write_fd();
        let join = thread::Builder::new()
            .name("gorca-brlapi".to_owned())
            .spawn(move || run_brlapi_thread(&events, &clock, &rx, read_fd, write_fd))
            .ok()?;
        Some(BrlapiWorker {
            tx,
            wake,
            join: Some(join),
        })
    }

    fn send(&self, cmd: BrlCommand) {
        let _ = self.tx.send(cmd);
        self.wake.wake();
    }

    /// Request a (re)load of libbrlapi.
    pub fn request_load(&self) {
        self.send(BrlCommand::Load);
    }

    /// Open a connection.
    pub fn open(&self, generation: u64, deadline_ms: u64) {
        self.send(BrlCommand::Open {
            generation,
            deadline_ms,
        });
    }

    /// Enter TTY mode and apply key filters.
    pub fn enter_tty(&self, generation: u64, keys: KeyConfig) {
        self.send(BrlCommand::EnterTty { generation, keys });
    }

    /// Update key filters while connected.
    pub fn set_keys(&self, generation: u64, keys: KeyConfig) {
        self.send(BrlCommand::SetKeys { generation, keys });
    }

    /// Queue a frame write; a newer write replaces an older pending one.
    #[allow(clippy::too_many_arguments)]
    pub fn write(
        &self,
        generation: u64,
        id: PresentId,
        epoch: Epoch,
        cells: Vec<u8>,
        cursor: Option<u16>,
        fallback_cursor_mask: Option<u8>,
    ) {
        self.send(BrlCommand::Write {
            generation,
            id,
            epoch,
            cells,
            cursor,
            fallback_cursor_mask,
        });
    }

    /// Close the connection (leave TTY if entered).
    pub fn close(&self, generation: u64) {
        self.send(BrlCommand::Close { generation });
    }

    /// Leave TTY mode and close the connection.
    pub fn leave_and_close(&self, generation: u64) {
        self.send(BrlCommand::LeaveAndClose { generation });
    }

    /// Queue a liveness probe; the reply is only sent once this thread is responsive.
    pub fn ping(&self) {
        self.send(BrlCommand::Ping);
    }

    /// Stop the thread and join it.
    pub fn shutdown(&mut self) {
        self.send(BrlCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for BrlapiWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn get_param_string(
    lib: &BrlapiLib,
    handle: *mut c_void,
    watchdog: &Watchdog,
    param: c_int,
    max: usize,
) -> Arc<str> {
    let mut buf = [0_u8; 256];
    // SAFETY: `buf` is 256 writable bytes; getParameter writes at most its length and retains
    // no pointer.
    let n = watchdog.guard(|| unsafe {
        (lib.get_param_fn)(
            handle,
            param,
            0,
            PARAMF_GLOBAL,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    });
    if n <= 0 {
        return bounded_str(&[], max.min(64));
    }
    let len = usize::try_from(n).unwrap_or(buf.len()).min(buf.len());
    bounded_str(&buf[..len], max)
}

/// Result of opening a BrlAPI connection on an already loaded library.
enum OpenOutcome {
    Ready(ReadyInfo),
    IoLost,
    InvalidDisplay,
}

struct ThreadState {
    lib: Option<BrlapiLib>,
    watchdog: Watchdog,
    handle: Option<HandleBuf>,
    handle_generation: u64,
    connected: bool,
    entered: bool,
    info: Option<ReadyInfo>,
    keys: KeyConfig,
    watches: Vec<*mut c_void>,
    signal: Box<ParamsSignal>,
    wtext_fallback_logged: bool,
}

struct PendingWrite {
    generation: u64,
    id: PresentId,
    epoch: Epoch,
    cells: Vec<u8>,
    cursor: Option<u16>,
    fallback_cursor_mask: Option<u8>,
}

impl ThreadState {
    fn close_handle(&mut self) {
        self.watchdog.clear_fd();
        if let Some(lib) = self.lib.as_ref()
            && let Some(handle) = self.handle.as_ref()
        {
            for desc in self.watches.drain(..) {
                // SAFETY: descriptors came from `watchParameter` on this handle; unwatch
                // before closing. The call is non-blocking and args are valid.
                let _ = self
                    .watchdog
                    .guard(|| unsafe { (lib.unwatch_param_fn)(handle.as_mut(), desc) });
            }
            if self.entered {
                // SAFETY: handle is a valid allocated handle; `leaveTtyMode` takes only
                // the handle pointer. Errors during close are intentionally ignored.
                let _ = self
                    .watchdog
                    .guard(|| unsafe { (lib.leave_tty_fn)(handle.as_mut()) });
            }
            // SAFETY: handle was opened by `brlapi__openConnection` on this thread and is
            // still valid; close releases the socket.
            self.watchdog.guard(|| unsafe {
                (lib.close_fn)(handle.as_mut());
            });
        }
        self.watches.clear();
        self.handle = None;
        self.connected = false;
        self.entered = false;
        self.info = None;
    }

    fn open_connection(&mut self, generation: u64) -> OpenOutcome {
        let Some(lib) = self.lib.as_ref() else {
            return OpenOutcome::IoLost;
        };
        let Ok(size) = lib.handle_size() else {
            return OpenOutcome::IoLost;
        };
        let Some(buf) = HandleBuf::new(size) else {
            return OpenOutcome::IoLost;
        };
        let settings = ConnectionSettings {
            auth: std::ptr::null(),
            host: std::ptr::null(),
        };
        let handle_ptr = buf.as_mut();
        self.watchdog.begin();
        // SAFETY: `buf` is a zeroed aligned handle buffer of the required size; `settings`
        // uses null auth/host to get libbrlapi defaults (environment overrides). `actual`
        // may be null. The call is guarded by the watchdog.
        let fd = unsafe { (lib.open_fn)(handle_ptr, &raw const settings, std::ptr::null_mut()) };
        self.watchdog.end();
        if fd < 0 {
            return OpenOutcome::IoLost;
        }
        self.watchdog.set_fd(fd);
        self.handle = Some(buf);
        self.handle_generation = generation;
        self.connected = true;
        self.entered = false;
        self.info = None;
        if let Some(handle) = self.handle.as_ref() {
            // SAFETY: handle is open; install a non-aborting exception handler so a server
            // protocol error turns into an ordinary EOF/`IoLost` instead of aborting the helper.
            unsafe {
                (lib.set_exception_fn)(handle.as_mut(), brl_exception_handler);
            }
        }
        match self.read_params() {
            ParamState::Online(info) => {
                if u32::from(info.display.cols) == 0 || u32::from(info.display.rows) == 0 {
                    self.close_handle();
                    OpenOutcome::InvalidDisplay
                } else {
                    self.info = Some(info.clone());
                    OpenOutcome::Ready(info)
                }
            }
            ParamState::Offline => {
                self.close_handle();
                OpenOutcome::IoLost
            }
            ParamState::Invalid => {
                self.close_handle();
                OpenOutcome::InvalidDisplay
            }
        }
    }

    fn enter_tty_and_apply(&mut self) -> bool {
        let Some(lib) = self.lib.as_ref() else {
            return false;
        };
        let Some(handle) = self.handle.as_ref() else {
            return false;
        };
        let handle_ptr = handle.as_mut();
        // SAFETY: handle is valid; `enterTtyMode` takes the handle, TTY number and optional
        // driver name. NULL selects brltty's driver-independent commands.
        let mut rc = self
            .watchdog
            .guard(|| unsafe { (lib.enter_tty_fn)(handle_ptr, TTY_DEFAULT, std::ptr::null()) });
        if self.watchdog.fired() {
            return false;
        }
        if rc < 0 {
            // Headless sessions have no controlling TTY; brltty returns UNKNOWNTTY. Retry
            // with TTY 0 so the virtual-display harness works.
            rc = self.watchdog.guard(|| unsafe {
                (lib.enter_tty_fn)(handle_ptr, TTY_FALLBACK, std::ptr::null())
            });
            if self.watchdog.fired() {
                return false;
            }
        }
        if rc < 0 {
            return false;
        }
        self.entered = true;
        self.apply_keys();
        self.install_watches();
        // Re-read parameters once after TTY entry in case the display changed.
        self.signal.dirty.store(true, Ordering::Release);
        true
    }

    fn read_params(&mut self) -> ParamState {
        let Some(lib) = self.lib.as_ref() else {
            return ParamState::Offline;
        };
        let Some(handle) = self.handle.as_ref() else {
            return ParamState::Offline;
        };
        let handle_ptr = handle.as_mut();
        let mut online = 0_u8;
        // SAFETY: `online` is one writable byte for a boolean parameter.
        let n = self.watchdog.guard(|| unsafe {
            (lib.get_param_fn)(
                handle_ptr,
                PARAM_DEVICE_ONLINE,
                0,
                PARAMF_GLOBAL,
                (&raw mut online).cast(),
                1,
            )
        });
        // Check liveness before dimensions: an offline display reports DISPLAY_SIZE [0,0],
        // which is a transient reconnect state, not an invalid display.
        if n >= 1 && online == 0 {
            return ParamState::Offline;
        }
        let driver_code = get_param_string(lib, handle_ptr, &self.watchdog, PARAM_DRIVER_CODE, 128);
        let model = get_param_string(lib, handle_ptr, &self.watchdog, PARAM_DEVICE_MODEL, 128);
        let mut size_buf = [0_u8; 8];
        // SAFETY: `size_buf` is 8 writable bytes; libbrlapi writes `{u32 cols, u32 rows}`.
        let n = self.watchdog.guard(|| unsafe {
            (lib.get_param_fn)(
                handle_ptr,
                PARAM_DISPLAY_SIZE,
                0,
                PARAMF_GLOBAL,
                size_buf.as_mut_ptr().cast(),
                size_buf.len(),
            )
        });
        if n < 8 {
            return ParamState::Invalid;
        }
        let cols = u32::from_ne_bytes([size_buf[0], size_buf[1], size_buf[2], size_buf[3]]);
        let rows = u32::from_ne_bytes([size_buf[4], size_buf[5], size_buf[6], size_buf[7]]);
        if !(1..=1024).contains(&cols) || !(1..=256).contains(&rows) {
            return ParamState::Invalid;
        }
        let mut cell = 8_u8;
        // SAFETY: `cell` is one writable byte for a uint8_t parameter.
        let n = self.watchdog.guard(|| unsafe {
            (lib.get_param_fn)(
                handle_ptr,
                PARAM_DEVICE_CELL_SIZE,
                0,
                PARAMF_GLOBAL,
                (&raw mut cell).cast(),
                1,
            )
        });
        if n < 1 {
            cell = 8;
        }
        let cell_dots = if cell == 6 { 6 } else { 8 };
        ParamState::Online(ReadyInfo::new(
            u16::try_from(cols).unwrap_or(1024),
            u16::try_from(rows).unwrap_or(256),
            cell_dots,
            driver_code,
            model,
        ))
    }

    fn apply_keys(&mut self) -> bool {
        let Some(lib) = self.lib.as_ref() else {
            return false;
        };
        let Some(handle) = self.handle.as_ref() else {
            return false;
        };
        let handle_ptr = handle.as_mut();
        // Ignore everything, then accept only the configured key codes (and routing blocks
        // when enabled). Never call `acceptAllKeys`: it accepts RESTARTBRL, and brltty 6.7
        // defers its driver restart on unplug until such a client disconnects (2.5-2.8 s).
        // Verified against brltty 6.7's virtual driver: explicit accept overrides ignoreAll.
        // SAFETY: null key array with count 0 is required for `rangeType_all`.
        let rc = self
            .watchdog
            .guard(|| unsafe { (lib.ignore_keys_fn)(handle_ptr, RANGE_ALL, std::ptr::null(), 0) });
        if rc != 0 {
            return false;
        }
        let accepted = accepted_key_codes(self.keys);
        let count = c_uint::try_from(accepted.len()).unwrap_or(0);
        // SAFETY: `accepted` is valid for `count` u64 key codes; `rangeType_key` matches any
        // flags for each code.
        let rc = self.watchdog.guard(|| unsafe {
            (lib.accept_keys_fn)(handle_ptr, RANGE_KEY, accepted.as_ptr(), count)
        });
        if rc != 0 {
            return false;
        }
        if self.keys.routing_keys {
            let blocks = route_block_codes();
            // SAFETY: two valid u64 command-block codes for `rangeType_command`.
            let rc = self.watchdog.guard(|| unsafe {
                (lib.accept_keys_fn)(handle_ptr, RANGE_COMMAND, blocks.as_ptr(), 2)
            });
            if rc != 0 {
                return false;
            }
        }
        true
    }

    fn install_watches(&mut self) {
        let Some(lib) = self.lib.as_ref() else {
            return;
        };
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        let handle_ptr = handle.as_mut();
        let signal_ptr: *mut c_void = (&raw const *self.signal).cast_mut().cast();
        let params = [
            PARAM_DEVICE_ONLINE,
            PARAM_DISPLAY_SIZE,
            PARAM_DEVICE_CELL_SIZE,
        ];
        let mut descs: Vec<*mut c_void> = Vec::new();
        for param in params {
            // SAFETY: handle is valid; `signal_ptr` points to the boxed `ParamsSignal` kept in
            // `ThreadState` for as long as the watch is registered. `data = NULL` requests the
            // immediate initial callback described in brlapi.h.
            let desc = self.watchdog.guard(|| unsafe {
                (lib.watch_param_fn)(
                    handle_ptr,
                    param,
                    0,
                    PARAMF_GLOBAL,
                    param_callback,
                    signal_ptr,
                    std::ptr::null_mut(),
                    0,
                )
            });
            if !desc.is_null() {
                descs.push(desc);
            }
        }
        self.watches = descs;
    }

    fn drain_keys(&mut self, events: &Sender<Event>, clock: &Clock) {
        let Some(lib) = self.lib.as_ref() else {
            return;
        };
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        let handle_ptr = handle.as_mut();
        let mut lost = false;
        let mut interrupted = false;
        loop {
            let mut code = 0_u64;
            // SAFETY: handle is valid; `wait = 0` drains buffered keys without blocking.
            let rc = self
                .watchdog
                .guard(|| unsafe { (lib.read_key_fn)(handle_ptr, 0, &raw mut code) });
            if rc == 1 {
                match decode_key(code, self.keys) {
                    KeyOutcome::Key(key) => {
                        let _ = events.send(Event::Brl(BrlEvent::Key {
                            key,
                            at_ms: clock.now_ms(),
                        }));
                    }
                    KeyOutcome::Route { cell } => {
                        let driver = self.info.as_ref().map(|info| info.driver.as_ref());
                        let cell = route_cell_from_brlapi(cell, driver);
                        let _ = events.send(Event::Brl(BrlEvent::Route {
                            cell,
                            at_ms: clock.now_ms(),
                        }));
                    }
                    KeyOutcome::RouteLine { cell } => {
                        let driver = self.info.as_ref().map(|info| info.driver.as_ref());
                        let cell = route_cell_from_brlapi(cell, driver);
                        let _ = events.send(Event::Brl(BrlEvent::RouteLine { cell }));
                    }
                    KeyOutcome::IgnoredFlags | KeyOutcome::Unknown => {}
                }
                continue;
            }
            if rc == 0 {
                break;
            }
            let (brlerrno, libcerrno) = lib.last_error();
            if brlerrno == ERROR_LIBCERR && libcerrno == libc::EINTR {
                interrupted = true;
                break;
            }
            if brlerrno == ERROR_LIBCERR
                && (libcerrno == libc::EAGAIN || libcerrno == libc::EWOULDBLOCK)
            {
                break;
            }
            lost = true;
            break;
        }
        if interrupted {
            self.signal.dirty.store(true, Ordering::Release);
        }
        if lost {
            let generation = self.handle_generation;
            self.close_handle();
            let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
        }
    }

    fn requery_params(&mut self, events: &Sender<Event>) {
        if !self.connected || self.handle.is_none() {
            return;
        }
        let outcome = self.read_params();
        let generation = self.handle_generation;
        match outcome {
            ParamState::Online(info) => {
                if self.info.as_ref() == Some(&info) {
                    return;
                }
                // libbrlapi caches the display dimensions in the handle at open time and
                // sizes writeDots from that cache, so a grow would truncate and a shrink
                // would fail at the server. Reopen the connection with the same generation
                // so the new dimensions take effect without leaving Ready.
                self.close_handle();
                match self.open_connection(generation) {
                    OpenOutcome::Ready(new_info) => {
                        if self.enter_tty_and_apply() {
                            let _ = events.send(Event::Brl(BrlEvent::Resized {
                                generation,
                                info: new_info,
                            }));
                        } else {
                            self.close_handle();
                            let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
                        }
                    }
                    OpenOutcome::IoLost | OpenOutcome::InvalidDisplay => {
                        self.close_handle();
                        let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
                    }
                }
            }
            ParamState::Offline | ParamState::Invalid => {
                self.close_handle();
                let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
            }
        }
    }

    fn write_frame(&mut self, events: &Sender<Event>, write: &PendingWrite) {
        let Some(lib) = self.lib.as_ref() else {
            return;
        };
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        if !self.entered || write.generation != self.handle_generation {
            return;
        }
        let handle_ptr = handle.as_mut();
        let mut written = false;
        if let Some(cell) = write.cursor {
            let cell_index = usize::from(cell);
            let cells_count = write.cells.len();
            if cell_index < cells_count {
                let mut wide: Vec<i32> = Vec::with_capacity(cells_count + 1);
                wide.extend(
                    write
                        .cells
                        .iter()
                        .map(|byte| i32::try_from(0x2800_u32 | u32::from(*byte)).unwrap_or(0x2800)),
                );
                wide.push(0);
                let cursor_arg = c_int::try_from(cell_index + 1).unwrap_or(c_int::MAX);
                // SAFETY: `wide` is a NUL-terminated UTF-32 (wchar_t) buffer of cells_count
                // cells; handle is valid. writeWText does not retain the pointer.
                let rc = self.watchdog.guard(|| unsafe {
                    (lib.write_wtext_fn)(handle_ptr, cursor_arg, wide.as_ptr())
                });
                if rc == 0 {
                    written = true;
                } else if !self.wtext_fallback_logged {
                    self.wtext_fallback_logged = true;
                    eprintln!("gorca-braille-helper: writeWText failed; using writeDots fallback");
                }
            }
        }
        if !written {
            let mut fallback_cells: Vec<u8>;
            let dots_ptr: *const u8 =
                if let (Some(cell), Some(mask)) = (write.cursor, write.fallback_cursor_mask) {
                    let idx = usize::from(cell);
                    if idx < write.cells.len() {
                        fallback_cells = write.cells.clone();
                        fallback_cells[idx] |= mask;
                        fallback_cells.as_ptr()
                    } else {
                        write.cells.as_ptr()
                    }
                } else {
                    write.cells.as_ptr()
                };
            // SAFETY: `dots_ptr` points to `cols * rows` bytes (the frame cells) owned by
            // `write`, valid for the call; handle is valid and already in TTY mode.
            let rc = self
                .watchdog
                .guard(|| unsafe { (lib.write_dots_fn)(handle_ptr, dots_ptr) });
            if rc == 0 {
                written = true;
            }
        }
        if written {
            let _ = events.send(Event::Brl(BrlEvent::Written {
                generation: write.generation,
                id: write.id,
                epoch: write.epoch,
                cells: u32::try_from(write.cells.len()).unwrap_or(u32::MAX),
            }));
        } else {
            let generation = self.handle_generation;
            self.close_handle();
            let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
        }
    }
}

fn run_brlapi_thread(
    events: &Sender<Event>,
    clock: &Clock,
    rx: &Receiver<BrlCommand>,
    read_fd: c_int,
    write_fd: c_int,
) {
    // Load at startup and report the result immediately.
    let load = BrlapiLib::load();
    let mut lib_error = None;
    let lib = match load {
        Ok(lib) => {
            if let Err(err) = lib.handle_size() {
                lib_error = Some(err);
                None
            } else {
                Some(lib)
            }
        }
        Err(err) => {
            lib_error = Some(err);
            None
        }
    };
    let ev = match (&lib, &lib_error) {
        (Some(lib), _) => BrlEvent::Libs {
            libver: Some(LibVer::new(bounded_str(lib.version.as_bytes(), 64))),
            status: Ok(()),
        },
        (None, Some(err)) => BrlEvent::Libs {
            libver: None,
            status: Err(err.reason()),
        },
        (None, None) => BrlEvent::Libs {
            libver: None,
            status: Err(UnavailableReason::MissingLib),
        },
    };
    let _ = events.send(Event::Brl(ev));

    let mut state = ThreadState {
        lib,
        watchdog: Watchdog::spawn(),
        handle: None,
        handle_generation: 0,
        connected: false,
        entered: false,
        info: None,
        keys: KeyConfig::default(),
        watches: Vec::new(),
        signal: Box::new(ParamsSignal {
            dirty: AtomicBool::new(false),
            wake_fd: write_fd,
        }),
        wtext_fallback_logged: false,
    };

    loop {
        let mut fds = Vec::with_capacity(2);
        fds.push(libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let mut brl_fd = -1;
        if state.handle.is_some()
            && let Some(lib) = state.lib.as_ref()
        {
            let fd = state.handle.as_ref().map_or(-1, |h| {
                // SAFETY: handle is valid; getFileDescriptor returns the socket fd or -1.
                unsafe { (lib.get_fd_fn)(h.as_mut()) }
            });
            if fd >= 0 {
                brl_fd = fd;
                fds.push(libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
        }
        let rc = poll_fds(&mut fds, 250);
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
        }
        // Drain the wake pipe and pending commands.
        drain_fd(read_fd);
        let mut commands: Vec<BrlCommand> = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            commands.push(cmd);
        }
        let mut pending: Option<PendingWrite> = None;
        let mut shutdown = false;
        for cmd in commands {
            match cmd {
                BrlCommand::Load => {
                    if state.lib.is_none() {
                        match BrlapiLib::load() {
                            Ok(lib) => {
                                if let Err(err) = lib.handle_size() {
                                    let _ = events.send(Event::Brl(BrlEvent::Libs {
                                        libver: None,
                                        status: Err(err.reason()),
                                    }));
                                } else {
                                    let ver = bounded_str(lib.version.as_bytes(), 64);
                                    state.lib = Some(lib);
                                    let _ = events.send(Event::Brl(BrlEvent::Libs {
                                        libver: Some(LibVer::new(ver)),
                                        status: Ok(()),
                                    }));
                                }
                            }
                            Err(err) => {
                                let _ = events.send(Event::Brl(BrlEvent::Libs {
                                    libver: None,
                                    status: Err(err.reason()),
                                }));
                            }
                        }
                    } else if let Some(lib) = state.lib.as_ref() {
                        let _ = events.send(Event::Brl(BrlEvent::Libs {
                            libver: Some(LibVer::new(bounded_str(lib.version.as_bytes(), 64))),
                            status: Ok(()),
                        }));
                    }
                }
                BrlCommand::Open {
                    generation,
                    deadline_ms: _,
                } => {
                    state.close_handle();
                    if state.lib.is_none() {
                        match BrlapiLib::load() {
                            Ok(lib) => {
                                if let Err(err) = lib.handle_size() {
                                    let _ =
                                        events.send(Event::Brl(BrlEvent::IoLost { generation }));
                                    let _ = err;
                                    continue;
                                }
                                let ver = bounded_str(lib.version.as_bytes(), 64);
                                let _ = events.send(Event::Brl(BrlEvent::Libs {
                                    libver: Some(LibVer::new(ver)),
                                    status: Ok(()),
                                }));
                                state.lib = Some(lib);
                            }
                            Err(err) => {
                                let _ = events.send(Event::Brl(BrlEvent::Libs {
                                    libver: None,
                                    status: Err(err.reason()),
                                }));
                                let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
                                continue;
                            }
                        }
                    }
                    match state.open_connection(generation) {
                        OpenOutcome::Ready(info) => {
                            let _ =
                                events.send(Event::Brl(BrlEvent::Connected { generation, info }));
                        }
                        OpenOutcome::IoLost => {
                            let _ = events.send(Event::Brl(BrlEvent::IoLost { generation }));
                        }
                        OpenOutcome::InvalidDisplay => {
                            let _ =
                                events.send(Event::Brl(BrlEvent::InvalidDisplay { generation }));
                        }
                    }
                }
                BrlCommand::EnterTty { generation, keys } => {
                    if state.handle.is_none() || state.handle_generation != generation {
                        continue;
                    }
                    state.keys = keys;
                    if !state.enter_tty_and_apply() {
                        let generation = state.handle_generation;
                        state.close_handle();
                        let _ = events.send(Event::Brl(BrlEvent::EnterFailed { generation }));
                    }
                }
                BrlCommand::SetKeys { generation, keys } => {
                    if state.handle_generation == generation && state.entered {
                        state.keys = keys;
                        state.apply_keys();
                    }
                }
                BrlCommand::Write {
                    generation,
                    id,
                    epoch,
                    cells,
                    cursor,
                    fallback_cursor_mask,
                } => {
                    if state.handle.is_some()
                        && state.entered
                        && state.handle_generation == generation
                    {
                        pending = Some(PendingWrite {
                            generation,
                            id,
                            epoch,
                            cells,
                            cursor,
                            fallback_cursor_mask,
                        });
                    }
                }
                BrlCommand::Close { generation } | BrlCommand::LeaveAndClose { generation } => {
                    if state.handle_generation <= generation {
                        state.close_handle();
                    }
                }
                BrlCommand::Ping => {
                    let _ = events.send(Event::Brl(BrlEvent::Pong));
                }
                BrlCommand::Shutdown => {
                    shutdown = true;
                }
            }
        }
        if shutdown {
            state.close_handle();
            break;
        }
        // Process inbound BrlAPI traffic (or the wake after its fd closed).
        if brl_fd >= 0 {
            let fd_events = fds.get(1).map_or(0, |p| p.revents);
            if fd_events != 0 {
                state.drain_keys(events, clock);
            }
        }
        if state.signal.dirty.swap(false, Ordering::AcqRel) {
            state.requery_params(events);
        }
        if let Some(write) = pending {
            state.write_frame(events, &write);
        }
    }
    state.close_handle();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_basic_and_extended_commands() {
        let cfg = KeyConfig {
            routing_keys: true,
            extended_keys: false,
        };
        let cmd = |arg: u32| KEY_TYPE_CMD | u64::from(arg);
        assert_eq!(
            decode_key(cmd(CMD_FWINLT), cfg),
            KeyOutcome::Key(BrailleKey::PanLeft)
        );
        assert_eq!(
            decode_key(cmd(CMD_FWINRT), cfg),
            KeyOutcome::Key(BrailleKey::PanRight)
        );
        assert_eq!(
            decode_key(cmd(CMD_HWINLT), cfg),
            KeyOutcome::Key(BrailleKey::PanLeftHalf)
        );
        assert_eq!(
            decode_key(cmd(CMD_HWINRT), cfg),
            KeyOutcome::Key(BrailleKey::PanRightHalf)
        );
        assert_eq!(
            decode_key(cmd(CMD_CHRLT), cfg),
            KeyOutcome::Key(BrailleKey::CellLeft)
        );
        assert_eq!(
            decode_key(cmd(CMD_CHRRT), cfg),
            KeyOutcome::Key(BrailleKey::CellRight)
        );
        assert_eq!(
            decode_key(cmd(CMD_LNUP), cfg),
            KeyOutcome::Key(BrailleKey::LineUp)
        );
        assert_eq!(
            decode_key(cmd(CMD_LNDN), cfg),
            KeyOutcome::Key(BrailleKey::LineDown)
        );
        assert_eq!(
            decode_key(cmd(CMD_TOP), cfg),
            KeyOutcome::Key(BrailleKey::Top)
        );
        assert_eq!(
            decode_key(cmd(CMD_BOT), cfg),
            KeyOutcome::Key(BrailleKey::Bottom)
        );
        assert_eq!(
            decode_key(cmd(CMD_LNBEG), cfg),
            KeyOutcome::Key(BrailleKey::LineStart)
        );
        assert_eq!(
            decode_key(cmd(CMD_LNEND), cfg),
            KeyOutcome::Key(BrailleKey::LineEnd)
        );
        assert_eq!(
            decode_key(cmd(CMD_WINUP), cfg),
            KeyOutcome::Key(BrailleKey::WinUp)
        );
        assert_eq!(
            decode_key(cmd(CMD_WINDN), cfg),
            KeyOutcome::Key(BrailleKey::WinDown)
        );
        assert_eq!(
            decode_key(cmd(CMD_HOME), cfg),
            KeyOutcome::Key(BrailleKey::Home)
        );
        assert_eq!(
            decode_key(cmd(CMD_BACK), cfg),
            KeyOutcome::Key(BrailleKey::Back)
        );
        assert_eq!(
            decode_key(cmd(CMD_REFRESH), cfg),
            KeyOutcome::Key(BrailleKey::Refresh)
        );
        assert_eq!(decode_key(cmd(CMD_HELP), cfg), KeyOutcome::Unknown);
        let ext = KeyConfig {
            routing_keys: true,
            extended_keys: true,
        };
        assert_eq!(
            decode_key(cmd(CMD_HELP), ext),
            KeyOutcome::Key(BrailleKey::Help)
        );
        assert_eq!(
            decode_key(cmd(CMD_INFO), ext),
            KeyOutcome::Key(BrailleKey::Info)
        );
        assert_eq!(
            decode_key(cmd(CMD_PREFMENU), ext),
            KeyOutcome::Key(BrailleKey::PrefMenu)
        );
        assert_eq!(decode_key(cmd(0), cfg), KeyOutcome::Unknown);
    }

    #[test]
    fn decode_route_and_route_line_flags() {
        let cfg = KeyConfig {
            routing_keys: true,
            extended_keys: false,
        };
        let route = KEY_TYPE_CMD | (1 << 16) | 5;
        assert_eq!(decode_key(route, cfg), KeyOutcome::Route { cell: 5 });
        assert_eq!(
            decode_key(route | (FLG_MOTION_ROUTE << KEY_FLAGS_SHIFT), cfg),
            KeyOutcome::Route { cell: 5 }
        );
        assert_eq!(
            decode_key(route | (0x1 << KEY_FLAGS_SHIFT), cfg),
            KeyOutcome::IgnoredFlags
        );
        let line = KEY_TYPE_CMD | (24 << 16) | 7;
        assert_eq!(decode_key(line, cfg), KeyOutcome::RouteLine { cell: 7 });
        let no_routing = KeyConfig {
            routing_keys: false,
            extended_keys: false,
        };
        assert_eq!(decode_key(route, no_routing), KeyOutcome::Unknown);
        assert_eq!(decode_key(line, no_routing), KeyOutcome::Unknown);
    }

    #[test]
    fn decode_function_keys() {
        let ext = KeyConfig {
            routing_keys: true,
            extended_keys: true,
        };
        assert_eq!(decode_key(0xFFBE, ext), KeyOutcome::Key(BrailleKey::Fn1));
        assert_eq!(decode_key(0xFFBF, ext), KeyOutcome::Key(BrailleKey::Fn2));
        assert_eq!(decode_key(0xFFC1, ext), KeyOutcome::Key(BrailleKey::Fn4));
        assert_eq!(decode_key(0xFFC9, ext), KeyOutcome::Key(BrailleKey::Fn12));
        assert_eq!(decode_key(0xFFCA, ext), KeyOutcome::Unknown);
        let basic = KeyConfig {
            routing_keys: true,
            extended_keys: false,
        };
        assert_eq!(decode_key(0xFFBE, basic), KeyOutcome::Unknown);
    }

    #[test]
    fn vr_route_cells_are_shifted_to_zero_based() {
        assert_eq!(route_cell_from_brlapi(1, Some("vr")), 0);
        assert_eq!(route_cell_from_brlapi(3, Some("vr")), 2);
        assert_eq!(route_cell_from_brlapi(0, Some("vr")), 0);
        assert_eq!(route_cell_from_brlapi(2, Some("bm")), 2);
        assert_eq!(route_cell_from_brlapi(2, None), 2);
    }

    #[test]
    fn accepted_key_codes_exclude_restartbrl_and_keep_extended_keys() {
        let restart_brl = KEY_TYPE_CMD | 0x4a;
        let basic = accepted_key_codes(KeyConfig {
            routing_keys: false,
            extended_keys: false,
        });
        assert_eq!(basic.len(), BASIC_COMMANDS.len());
        assert!(!basic.contains(&restart_brl));
        assert!(!basic.contains(&(KEY_TYPE_CMD | u64::from(CMD_HELP))));

        let extended = accepted_key_codes(KeyConfig {
            routing_keys: true,
            extended_keys: true,
        });
        assert!(!extended.contains(&restart_brl));
        for arg in [CMD_HELP, CMD_INFO, CMD_PREFMENU] {
            assert!(extended.contains(&(KEY_TYPE_CMD | u64::from(arg))));
        }
        assert!(extended.contains(&SYM_FUNCTION));
        assert!(extended.contains(&SYM_FUNCTION_LAST));
        assert_eq!(
            decode_key(
                restart_brl,
                KeyConfig {
                    routing_keys: true,
                    extended_keys: true,
                }
            ),
            KeyOutcome::Unknown
        );
    }

    #[test]
    fn watchdog_actions_cover_pre_fd_and_persistent_stalls() {
        assert_eq!(watchdog_action(-1, 199, false), WatchdogAction::Wait);
        assert_eq!(
            watchdog_action(-1, WATCHDOG_TIMEOUT_MS, false),
            WatchdogAction::Wait
        );
        assert_eq!(
            watchdog_action(5, WATCHDOG_TIMEOUT_MS, false),
            WatchdogAction::ShutdownFd
        );
        assert_eq!(watchdog_action(5, 500, true), WatchdogAction::Wait);
        assert_eq!(
            watchdog_action(-1, WATCHDOG_HARD_TIMEOUT_MS, false),
            WatchdogAction::ForceExit
        );
        assert_eq!(
            watchdog_action(5, WATCHDOG_HARD_TIMEOUT_MS, true),
            WatchdogAction::ForceExit
        );
    }
}
