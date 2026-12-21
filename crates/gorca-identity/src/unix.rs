// SPDX-License-Identifier: GPL-3.0-or-later
//! Unix socket peer credentials and deadline-bounded connect helpers for the identity helper.
//!
//! The only `unsafe` in this crate (ADR-0001 section 11, rule 6): `getsockopt(SO_PEERCRED)`,
//! `socket` and non-blocking `connect`. Every block carries a `// SAFETY:` comment.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd};

/// The credentials the kernel recorded when a Unix stream connection was made. In the caller's
/// pid namespace, as the kernel gives them (`SO_PEERCRED`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PeerCred {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

/// The effective uid of this process (never fails; `geteuid` is a simple syscall).
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Peer credentials of a connected Unix socket (`SO_PEERCRED`).
pub fn peer_cred(sock: impl AsFd) -> io::Result<PeerCred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::ucred>()).unwrap_or(12);
    // SAFETY: `sock` is an open descriptor for the call; `cred` and `len` are live locals and
    // `len` holds the size of the `ucred` the kernel writes.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerCred {
        pid: u32::try_from(cred.pid).map_err(|_| io::Error::other("no peer pid"))?,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// The pid of the process at the other end of a connected Unix socket (`SO_PEERCRED`).
pub fn peer_pid(sock: impl AsFd) -> io::Result<u32> {
    peer_cred(sock).map(|c| c.pid)
}

/// Connect to a Unix stream socket by path under a deadline. `std` offers only a blocking
/// `connect(2)`, which waits for ever once the server's backlog is full (a frozen server); this
/// connects non-blocking and retries `EAGAIN` until `timeout` has passed (`ErrorKind::TimedOut`).
/// The stream is returned in blocking mode.
pub fn connect_unix_timeout(
    path: &std::path::Path,
    timeout: std::time::Duration,
) -> io::Result<std::os::unix::net::UnixStream> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: an all-zero `sockaddr_un` is a valid value; it is filled in below.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bad socket path",
        ));
    }
    addr.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).unwrap_or(1);
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = libc::c_char::from_ne_bytes([*src]);
    }
    // SAFETY: plain `socket(2)`; the result is checked.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor nobody else owns; the stream takes ownership.
    let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    let len = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_un>()).unwrap_or(110);
    let end = std::time::Instant::now() + timeout;
    loop {
        // SAFETY: `fd` is open for the call and `addr` is a live `sockaddr_un` of `len` bytes.
        let rc = unsafe { libc::connect(fd, (&raw const addr).cast(), len) };
        if rc == 0 {
            stream.set_nonblocking(false)?;
            return Ok(stream);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EAGAIN) {
            return Err(err);
        }
        if std::time::Instant::now() >= end {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connect timed out"));
        }
        // Blocking pool thread (never an async worker): wait a moment for a backlog slot.
        #[allow(clippy::disallowed_methods)]
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_peer_of_a_socketpair_is_this_process_and_same_uid() {
        use std::os::unix::fs::MetadataExt as _;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let cred = peer_cred(&a).unwrap();
        assert_eq!(cred.pid, std::process::id());
        assert_eq!(cred.uid, std::fs::metadata("/proc/self").unwrap().uid());
        assert_eq!(peer_pid(&a).unwrap(), std::process::id());
    }
}
