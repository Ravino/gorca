// SPDX-License-Identifier: GPL-3.0-or-later
//! The two transports of ADR-0014 section 4.5: the in-process [`ChannelSource`] and the
//! same-uid AF_UNIX [`UnixSource`] carrying v1 frames.
//!
//! Both yield one bounded `mpsc` pair per connection: decoded/raw frames to the session and
//! action frames back to the producer. The Unix reader and writer run on their own tokio tasks
//! owned by the session's [`TaskSet`], so a slow or hung producer blocks only its own session.

use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gorca_identity::PeerCred;
use gorca_identity::unix::{effective_uid, peer_cred};
use gorca_rt::{CancellationToken, TaskSet, mpsc};
use gorca_sem_accesskit::{Limits, TreeUpdate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::protocol::{
    ActionFrame, Close, FrameKind, HEADER_LEN, Hello, ProtocolError, decode_header, decode_update,
    encode_action_payload, encode_frame,
};

/// Frames a producer sends over the in-process channel.
#[derive(Debug)]
pub enum ChannelFrame {
    Hello(Hello),
    Update(Box<TreeUpdate>),
    Close(Close),
}

/// One decoded or raw inbound item of a session.
#[derive(Debug)]
pub(crate) enum Inbound {
    Frame(ChannelFrame),
    /// A decoded Update from the raw transport, with the raw payload size and the byte-budget
    /// permit that stays held until the session finishes with it.
    Update {
        update: Box<TreeUpdate>,
        raw_len: usize,
        permit: Option<OwnedSemaphorePermit>,
    },
    Raw(RawPacket),
    ProtocolError(ProtocolError),
    /// A raw Update payload failed to decode; post-Hello this counts as an invalid update
    /// rather than a fatal framing error, matching the V-10 guard expectations.
    InvalidUpdate(ProtocolError),
    Closed,
}

/// A framed payload whose header was validated and whose length is bounded. The optional
/// semaphore permit keeps its bytes charged against the per-session raw queue budget until the
/// session finishes with the packet.
pub(crate) struct RawPacket {
    pub kind: FrameKind,
    pub payload: Vec<u8>,
    pub permit: Option<OwnedSemaphorePermit>,
}

impl std::fmt::Debug for RawPacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawPacket")
            .field("kind", &self.kind)
            .field("bytes", &self.payload.len())
            .finish_non_exhaustive()
    }
}

const CHANNEL_ACCEPT_QUEUE: usize = 64;
const CHANNEL_FRAME_QUEUE: usize = 256;
const CHANNEL_ACTION_QUEUE: usize = 64;
const UNIX_FRAME_QUEUE: usize = 4;
const UNIX_ACTION_QUEUE: usize = 32;
/// Payloads above this size are decoded on a blocking-safe worker instead of the reader task.
const LARGE_DECODE_BYTES: usize = 16 * 1024;
/// Unix socket path bytes including the trailing NUL must fit `sun_path` (108 bytes).
const UNIX_PATH_MAX: usize = 107;

/// Why a channel connect failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConnectError {
    #[error("the connector is not accepting connections")]
    Closed,
    #[error("the accept queue is full")]
    Full,
}

/// The in-process transport source (tests and the testkit producer). Production never uses it.
#[derive(Debug)]
pub struct ChannelSource {
    rx: mpsc::Receiver<ChannelSession>,
}

/// The test harness side of a [`ChannelSource`]; clone-free, bounded.
#[derive(Debug, Clone)]
pub struct ChannelIngress {
    tx: mpsc::Sender<ChannelSession>,
}

/// A connected in-process producer.
#[derive(Debug)]
pub struct ChannelProducer {
    frames: mpsc::Sender<Inbound>,
    actions: mpsc::Receiver<ActionFrame>,
}

impl ChannelProducer {
    /// Send one frame; waits for queue space.
    pub async fn send(&self, frame: ChannelFrame) -> Result<(), ConnectError> {
        self.frames
            .send(Inbound::Frame(frame))
            .await
            .map_err(|_| ConnectError::Closed)
    }

    /// Send one frame without waiting.
    pub fn try_send(&self, frame: ChannelFrame) -> Result<(), ConnectError> {
        self.frames
            .try_send(Inbound::Frame(frame))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => ConnectError::Full,
                mpsc::error::TrySendError::Closed(_) => ConnectError::Closed,
            })
    }

    /// Receive the next action frame from the connector.
    pub async fn recv_action(&mut self) -> Option<ActionFrame> {
        self.actions.recv().await
    }

    /// Try to receive an action frame without waiting.
    pub fn try_recv_action(&mut self) -> Option<ActionFrame> {
        self.actions.try_recv().ok()
    }
}

/// Create an in-process transport pair. The test calls [`ChannelIngress::connect`] for every
/// simulated producer connection (one connection = one app scope).
pub fn channel_source() -> (ChannelSource, ChannelIngress) {
    let (tx, rx) = mpsc::channel(CHANNEL_ACCEPT_QUEUE);
    (ChannelSource { rx }, ChannelIngress { tx })
}

impl ChannelIngress {
    /// Connect a new producer session with an explicitly supplied peer identity.
    pub async fn connect(
        &self,
        peer: crate::identity::PeerIdentity,
    ) -> Result<ChannelProducer, ConnectError> {
        let (frames_tx, frames_rx) = mpsc::channel(CHANNEL_FRAME_QUEUE);
        let (actions_tx, actions_rx) = mpsc::channel(CHANNEL_ACTION_QUEUE);
        let session = ChannelSession {
            peer,
            frames: frames_rx,
            actions: actions_tx,
        };
        self.tx
            .send(session)
            .await
            .map_err(|_| ConnectError::Closed)?;
        Ok(ChannelProducer {
            frames: frames_tx,
            actions: actions_rx,
        })
    }

    /// Connect without waiting for accept queue space.
    pub fn try_connect(
        &self,
        peer: crate::identity::PeerIdentity,
    ) -> Result<ChannelProducer, ConnectError> {
        let (frames_tx, frames_rx) = mpsc::channel(CHANNEL_FRAME_QUEUE);
        let (actions_tx, actions_rx) = mpsc::channel(CHANNEL_ACTION_QUEUE);
        let session = ChannelSession {
            peer,
            frames: frames_rx,
            actions: actions_tx,
        };
        self.tx.try_send(session).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => ConnectError::Full,
            mpsc::error::TrySendError::Closed(_) => ConnectError::Closed,
        })?;
        Ok(ChannelProducer {
            frames: frames_tx,
            actions: actions_rx,
        })
    }
}

#[derive(Debug)]
pub(crate) struct ChannelSession {
    pub peer: crate::identity::PeerIdentity,
    pub frames: mpsc::Receiver<Inbound>,
    pub actions: mpsc::Sender<ActionFrame>,
}

/// An accepted connection handed to the connector accept loop.
pub(crate) enum Accepted {
    Channel(ChannelSession),
    Unix {
        stream: tokio::net::UnixStream,
        cred: PeerCred,
    },
}

/// The listener side of the same-uid AF_UNIX transport.
#[derive(Debug)]
pub(crate) struct UnixSource {
    listener: tokio::net::UnixListener,
    path: PathBuf,
}

impl UnixSource {
    /// Bind the listener at `path` (directory 0700 when created, socket 0600, stale socket of
    /// this user replaced after checking its type, any other existing path refused).
    pub(crate) fn bind(path: &Path) -> io::Result<UnixSource> {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = path.as_os_str().as_bytes();
        if bytes.is_empty() || bytes.len() > UNIX_PATH_MAX || bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bad socket path length",
            ));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !parent.exists() {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
            let meta = std::fs::symlink_metadata(parent)?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "socket parent is not a directory",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if meta.uid() != effective_uid() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "socket parent belongs to another uid",
                    ));
                }
            }
            if meta.permissions().mode() & 0o777 != 0o700 {
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "socket path exists and is not a socket",
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    if meta.uid() != effective_uid() {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "stale socket belongs to another uid",
                        ));
                    }
                }
                std::fs::remove_file(path)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = tokio::net::UnixListener::bind(path)?;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(UnixSource {
            listener,
            path: path.to_owned(),
        })
    }

    /// Accept the next same-uid connection. A foreign-uid peer is closed immediately and
    /// returned as `None` (counted by the caller through `on_foreign_uid`).
    pub(crate) async fn accept(&self, counters: &crate::AccessKitState) -> Option<Accepted> {
        loop {
            match self.listener.accept().await {
                Ok((stream, _addr)) => {
                    let Ok(cred) = peer_cred(&stream) else {
                        counters.bump_socket_errors();
                        drop(stream);
                        continue;
                    };
                    if !crate::identity::peer_uid_allows(cred) {
                        counters.bump_foreign_uid();
                        drop(stream);
                        continue;
                    }
                    return Some(Accepted::Unix { stream, cred });
                }
                Err(e) => {
                    counters.bump_socket_errors();
                    let transient = matches!(
                        e.raw_os_error(),
                        Some(LIBC_EMFILE | LIBC_ENFILE | LIBC_ECONNABORTED)
                    );
                    // Back off briefly on resource exhaustion; a cancelled accept stops promptly.
                    tokio::time::sleep(if transient {
                        Duration::from_millis(50)
                    } else {
                        Duration::from_millis(10)
                    })
                    .await;
                }
            }
        }
    }

    pub(crate) fn unlink(&self) {
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// Raw errno constants without pulling libc into the connector.
const LIBC_EMFILE: i32 = 24;
const LIBC_ENFILE: i32 = 23;
const LIBC_ECONNABORTED: i32 = 103;

impl Drop for UnixSource {
    fn drop(&mut self) {
        self.unlink();
    }
}

/// The session's uniform transport endpoints. For Unix, the reader and writer tasks are owned
/// by `tasks`; the session calls [`SessionIo::shutdown`] on exit.
pub(crate) struct SessionIo {
    pub frames: mpsc::Receiver<Inbound>,
    pub actions: mpsc::Sender<ActionFrame>,
    tasks: TaskSet,
}

impl SessionIo {
    pub(crate) fn channel(
        frames: mpsc::Receiver<Inbound>,
        actions: mpsc::Sender<ActionFrame>,
        token: CancellationToken,
    ) -> SessionIo {
        SessionIo {
            frames,
            actions,
            tasks: TaskSet::new(token),
        }
    }

    pub(crate) fn unix(
        stream: tokio::net::UnixStream,
        token: CancellationToken,
        limits: Limits,
        counters: &crate::AccessKitState,
    ) -> SessionIo {
        let (mut reader, mut writer) = stream.into_split();
        let (frames_tx, frames_rx) = mpsc::channel(UNIX_FRAME_QUEUE);
        let (actions_tx, mut actions_rx) = mpsc::channel::<ActionFrame>(UNIX_ACTION_QUEUE);
        let mut tasks = TaskSet::new(token);
        let reader_counters = counters.clone();
        let budget = std::sync::Arc::new(Semaphore::new(limits.max_frame_bytes));
        let reader_limits = limits;
        tasks.spawn("accesskit-unix-reader", async move {
            // Updates before the producer's Hello stay raw so the handshake can enforce its
            // strict pre-Hello byte/node caps before any decode/allocation (M-2).
            let mut hello_seen = false;
            loop {
                let mut header = [0u8; HEADER_LEN];
                match reader.read(&mut header[..1]).await {
                    Ok(0) | Err(_) => {
                        let _ = frames_tx.send(Inbound::Closed).await;
                        return;
                    }
                    Ok(_) => {}
                }
                if reader.read_exact(&mut header[1..]).await.is_err() {
                    let _ = frames_tx
                        .send(Inbound::ProtocolError(ProtocolError::Truncated))
                        .await;
                    return;
                }
                reader_counters.bump_bytes(HEADER_LEN as u64);
                let hdr = match decode_header(&header, &reader_limits) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = frames_tx.send(Inbound::ProtocolError(e)).await;
                        return;
                    }
                };
                // Charge the frame against the per-session byte budget before allocation/read;
                // the reader stops reading (kernel backpressure) while the budget is exhausted.
                let permit = if hdr.len == 0 {
                    None
                } else {
                    let Ok(n) = u32::try_from(hdr.len) else {
                        let _ = frames_tx
                            .send(Inbound::ProtocolError(ProtocolError::FrameTooLarge))
                            .await;
                        return;
                    };
                    match std::sync::Arc::clone(&budget).acquire_many_owned(n).await {
                        Ok(p) => Some(p),
                        Err(_) => return,
                    }
                };
                let mut payload = vec![0u8; hdr.len];
                if hdr.len > 0 && reader.read_exact(&mut payload).await.is_err() {
                    let _ = frames_tx
                        .send(Inbound::ProtocolError(ProtocolError::Truncated))
                        .await;
                    return;
                }
                reader_counters.bump_bytes(hdr.len as u64);
                if hdr.kind == FrameKind::Hello {
                    hello_seen = true;
                }
                if hdr.kind == FrameKind::Update && hello_seen {
                    let limits_for_decode = reader_limits.clone();
                    let raw_len = payload.len();
                    let decoded = if raw_len > LARGE_DECODE_BYTES {
                        match tokio::task::spawn_blocking(move || {
                            decode_update(&payload, &limits_for_decode)
                        })
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err(ProtocolError::MalformedJson),
                        }
                    } else {
                        decode_update(&payload, &reader_limits)
                    };
                    match decoded {
                        Ok(update) => {
                            if frames_tx
                                .send(Inbound::Update {
                                    update: Box::new(update),
                                    raw_len,
                                    permit,
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(e) => {
                            if frames_tx.send(Inbound::InvalidUpdate(e)).await.is_err() {
                                return;
                            }
                        }
                    }
                } else if frames_tx
                    .send(Inbound::Raw(RawPacket {
                        kind: hdr.kind,
                        payload,
                        permit,
                    }))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        tasks.spawn("accesskit-unix-writer", async move {
            while let Some(action) = actions_rx.recv().await {
                let Ok(body) = encode_action_payload(&action) else {
                    return;
                };
                let Ok(frame) = encode_frame(FrameKind::Action, &body) else {
                    return;
                };
                if writer.write_all(&frame).await.is_err() {
                    return;
                }
            }
        });
        SessionIo {
            frames: frames_rx,
            actions: actions_tx,
            tasks,
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        self.tasks.shutdown(Duration::from_millis(100)).await;
    }
}

impl std::fmt::Debug for SessionIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionIo").finish_non_exhaustive()
    }
}

impl ChannelSource {
    pub(crate) async fn accept(&mut self) -> Option<Accepted> {
        self.rx.recv().await.map(Accepted::Channel)
    }
}
