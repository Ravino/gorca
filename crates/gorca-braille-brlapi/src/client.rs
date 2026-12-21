// SPDX-License-Identifier: GPL-3.0-or-later
//! Protocol client for the daemon-side braille service (ADR-0009 sections 8.2, 8.7).
//!
//! Spawns the recorded helper child, reads framed `HelperMsg`s on an owned task into a bounded
//! channel, and writes client frames with a deadline enforced by the caller. Every shutdown path
//! closes the child's stdin first and kills only the recorded child after [`crate::watchdog::KILL_GRACE`].

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gorca_braille::proto::{
    ClientMsg, HelperMsg, MAX_FRAME_LEN, decode_helper_payload, encode_client,
};
use gorca_rt::mpsc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::JoinHandle;

use crate::service::ServiceStats;
use crate::watchdog::KILL_GRACE;

/// Capacity of the helper-to-service event channel: keys and routes drop newest when full.
pub const EVENT_QUEUE: usize = 64;

/// What the reader task delivers to the service.
#[derive(Clone, Debug)]
pub enum ClientEvent {
    /// One decoded helper message.
    Msg(HelperMsg),
    /// The child closed its stdout at a frame boundary or exited.
    Closed,
    /// Framing or payload decode failure (the helper is restarted).
    Protocol(String),
}

/// One running helper process and its reader task.
pub struct HelperConnection {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: JoinHandle<()>,
    generation: u64,
}

impl std::fmt::Debug for HelperConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperConnection")
            .field("pid", &self.child.id())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl HelperConnection {
    /// Spawn `path` with piped stdio and start its stdout reader task. Events are tagged with
    /// `generation` so messages from a stopped helper are never applied to its successor.
    ///
    /// # Errors
    /// Returns the spawn error for a missing or non-executable helper path.
    pub fn spawn(
        path: &Path,
        generation: u64,
        events: mpsc::Sender<(u64, ClientEvent)>,
        stats: Arc<ServiceStats>,
    ) -> io::Result<HelperConnection> {
        let mut child = Command::new(path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (Some(stdin), Some(mut stdout)) = (stdin, stdout) else {
            let _ = child.start_kill();
            return Err(io::Error::other("helper stdio pipes unavailable"));
        };
        let reader = tokio::spawn(async move {
            loop {
                match read_async_frame(&mut stdout).await {
                    Ok(None) => {
                        let _ = events.try_send((generation, ClientEvent::Closed));
                        break;
                    }
                    Ok(Some((tag, payload))) => match decode_helper_payload(tag, &payload) {
                        Ok(msg) => {
                            if !deliver(&events, generation, ClientEvent::Msg(msg), &stats) {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = events.try_send((
                                generation,
                                ClientEvent::Protocol(format!("helper frame: {e}")),
                            ));
                            break;
                        }
                    },
                    Err(e) => {
                        let _ = events.try_send((generation, ClientEvent::Protocol(e.to_string())));
                        break;
                    }
                }
            }
        });
        Ok(HelperConnection {
            child,
            stdin: Some(stdin),
            reader,
            generation,
        })
    }

    /// The protocol generation of this connection.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The recorded child process id.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Write one framed client message to the helper's stdin.
    ///
    /// # Errors
    /// Returns an I/O error when the stdin pipe is gone or closed.
    pub async fn send(&mut self, msg: &ClientMsg) -> io::Result<()> {
        let bytes =
            encode_client(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "helper stdin closed",
            ));
        };
        stdin.write_all(&bytes).await?;
        stdin.flush().await
    }

    /// Graceful stop: close stdin, wait up to [`KILL_GRACE`], then kill the recorded child.
    pub async fn stop(mut self) {
        self.reader.abort();
        self.stdin.take();
        match tokio::time::timeout(KILL_GRACE, self.child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = self.child.kill().await;
            }
        }
    }
}

impl Drop for HelperConnection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn deliver(
    events: &mpsc::Sender<(u64, ClientEvent)>,
    generation: u64,
    event: ClientEvent,
    stats: &ServiceStats,
) -> bool {
    match events.try_send((generation, event)) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full((_, ClientEvent::Msg(HelperMsg::Key { .. })))) => {
            stats.key_dropped.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(mpsc::error::TrySendError::Full((_, ClientEvent::Msg(HelperMsg::Route { .. })))) => {
            stats.route_dropped.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(mpsc::error::TrySendError::Full(_)) => {
            stats.msg_dropped.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

/// Read one framed helper message without blocking the runtime. `Ok(None)` on clean EOF at a
/// frame boundary.
async fn read_async_frame<R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut len_buf = [0_u8; 4];
    let mut got = 0;
    while got < len_buf.len() {
        match reader.read(&mut len_buf[got..]).await {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated helper frame length",
                ));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("helper frame length {len} exceeds limit"),
        ));
    }
    let mut tag = [0_u8; 1];
    reader.read_exact(&mut tag).await?;
    let mut payload = vec![0_u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Some((tag[0], payload)))
}

/// Stop a connection with a deadline (the service holds the shutdown token).
pub async fn stop_with_grace(conn: HelperConnection) {
    let _ = tokio::time::timeout(KILL_GRACE + Duration::from_millis(100), conn.stop()).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[tokio::test]
    async fn frame_reader_distinguishes_clean_eof_from_truncation_and_decodes() {
        let mut empty: &[u8] = &[];
        assert!(read_async_frame(&mut empty).await.unwrap().is_none());

        let mut partial: &[u8] = &[1, 0];
        assert!(read_async_frame(&mut partial).await.is_err());

        let bytes = gorca_braille::proto::encode_helper(&HelperMsg::Pong).unwrap();
        let mut frame: &[u8] = &bytes;
        let (tag, payload) = read_async_frame(&mut frame).await.unwrap().unwrap();
        assert_eq!(tag, 0x87);
        assert!(payload.is_empty());

        let mut cut: &[u8] = &[1, 0, 0, 0, 0x87];
        assert!(read_async_frame(&mut cut).await.is_err());
    }

    #[test]
    fn event_queue_is_bounded_at_sixty_four() {
        let (tx, rx) = mpsc::channel::<(u64, ClientEvent)>(EVENT_QUEUE);
        for _ in 0..EVENT_QUEUE {
            assert!(tx.try_send((1, ClientEvent::Closed)).is_ok());
        }
        assert!(tx.try_send((1, ClientEvent::Closed)).is_err());
        drop(rx);
        let _ = Instant::now();
    }
}
