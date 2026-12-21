// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal `dlopen`/`dlsym` and file-descriptor helpers (ADR-0009 section 3.2).
//!
//! This file is allowed `unsafe` by ADR-0009 section 3.2 (amending ADR-0001 section 11 rule 6).
//! Ownership: a [`Dlopen`] handle is kept mapped for the lifetime of the helper process. It is
//! intentionally never passed to `dlclose`: `libbrlapi` registers thread-local destructors, and
//! unloading it before its worker thread exits makes glibc's TSD teardown jump into unmapped
//! code. Function pointers resolved from a `Dlopen` stay valid as long as the process lives; a
//! `Dlopen` is moved to one worker thread and its symbols are then used from that thread only.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// Library loading or symbol resolution error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibError {
    /// None of the candidate sonames could be loaded.
    MissingLib,
    /// A loaded library lacks a required symbol.
    MissingSymbol(String),
}

/// One loaded shared library.
pub struct Dlopen {
    handle: *mut c_void,
}

impl std::fmt::Debug for Dlopen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dlopen")
            .field("handle", &self.handle)
            .finish()
    }
}

impl Dlopen {
    /// Open the first loadable candidate name with `RTLD_NOW | RTLD_LOCAL`.
    pub fn open_first(candidates: &[&str]) -> Result<Dlopen, LibError> {
        for name in candidates {
            let Ok(cname) = CString::new(*name) else {
                continue;
            };
            // SAFETY: `cname` is a valid NUL-terminated C string for the duration of the call;
            // `dlopen` returns either a valid handle or null. `RTLD_NOW | RTLD_LOCAL` is a
            // valid flag combination on Linux.
            let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                return Ok(Dlopen { handle });
            }
        }
        Err(LibError::MissingLib)
    }

    /// Resolve one symbol to an `unsafe extern "C"` function pointer type `T`.
    ///
    /// `T` must be a function pointer type (same size as a pointer); the caller must check the
    /// ABI/signature against the library headers before calling it.
    pub fn symbol<T: Copy>(&self, name: &str) -> Result<T, LibError> {
        let cname = CString::new(name).map_err(|_| LibError::MissingSymbol(name.to_owned()))?;
        // SAFETY: `self.handle` came from a successful `dlopen`; `cname` is NUL-terminated
        // and lives for the call. `dlsym` may return null on error; the returned pointer is
        // only interpreted as `T` when non-null.
        let ptr = unsafe { libc::dlsym(self.handle, cname.as_ptr()) };
        if ptr.is_null() {
            return Err(LibError::MissingSymbol(name.to_owned()));
        }
        // SAFETY: `dlsym` returned a non-null function symbol; `T` is a function pointer of
        // pointer size (enforced by the callers and by `transmute_copy`'s size check below).
        let sym = unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) };
        Ok(sym)
    }
}

/// Read a NUL-terminated version string returned by a library.
pub fn version_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: libraries return a static NUL-terminated string; it is copied immediately.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    String::from_utf8_lossy(bytes).into_owned()
}

/// A wake pipe (read end, write end), non-blocking and close-on-exec.
#[derive(Debug)]
pub struct WakePipe {
    read_fd: c_int,
    write_fd: c_int,
}

impl WakePipe {
    /// Create the pipe; returns `Err(std::io::Error)` on failure.
    pub fn new() -> std::io::Result<WakePipe> {
        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` is a valid pointer to two integers; `pipe2` initializes both on success.
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(WakePipe {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    /// The read end (owned by the BrlAPI thread).
    #[must_use]
    pub fn read_fd(&self) -> c_int {
        self.read_fd
    }

    /// The write end (shared for command wakeups and parameter callbacks).
    #[must_use]
    pub fn write_fd(&self) -> c_int {
        self.write_fd
    }

    /// Wake the reader; safe from a libbrlapi callback or another thread.
    pub fn wake(&self) {
        wake_fd(self.write_fd);
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: both descriptors were created by `pipe2` and are closed exactly once here.
        // The owning worker joins its thread (including any parameter callbacks) before the
        // `WakePipe` is dropped, so no callback can write to `write_fd` after this.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

/// Write one byte to a non-blocking pipe; ignores `EAGAIN` and errors.
pub fn wake_fd(fd: c_int) {
    if fd < 0 {
        return;
    }
    let byte = [1_u8; 1];
    // SAFETY: `fd` is a valid pipe descriptor owned by the helper; writing one byte is
    // async-signal-safe and we intentionally ignore the result (`EAGAIN` means a wake is
    // already pending).
    unsafe {
        let _ = libc::write(fd, byte.as_ptr().cast(), 1);
    }
}

/// Drain bytes from a non-blocking pipe.
pub fn drain_fd(fd: c_int) {
    if fd < 0 {
        return;
    }
    let mut buf = [0_u8; 64];
    loop {
        // SAFETY: `buf` is writable for its length and `fd` is a valid non-blocking pipe.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        if n < isize::try_from(buf.len()).unwrap_or(64) {
            break;
        }
    }
}

/// Ask the kernel to shut down both directions of a socket descriptor, interrupting a blocked
/// call in libbrlapi (watchdog). Ignores errors.
pub fn shutdown_fd(fd: c_int) {
    if fd < 0 {
        return;
    }
    // SAFETY: `fd` is an open socket descriptor guarded by the handle-state mutex; `shutdown`
    // only interrupts pending I/O and does not close or free the descriptor.
    unsafe {
        let _ = libc::shutdown(fd, libc::SHUT_RDWR);
    }
}

/// `poll(2)` wrapper.
pub fn poll_fds(fds: &mut [libc::pollfd], timeout_ms: c_int) -> i32 {
    let nfds = u64::try_from(fds.len()).unwrap_or(u64::MAX);
    // SAFETY: `fds` points to `fds.len()` initialized `pollfd` values owned by the caller.
    unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) }
}
