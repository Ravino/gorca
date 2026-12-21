// SPDX-License-Identifier: GPL-3.0-or-later
//! AT-SPI connector view of the shared identity crate ([`gorca_identity::proc`]) plus the async
//! wrappers that run its blocking `/proc` reads off the executor under a deadline.

pub use gorca_identity::proc::*;

use gorca_model::IdentityEvidence;

/// The verified identity off the async executor under a deadline: [`verified_identity`] where
/// `/proc` is readable, else (gorca in a private user namespace) the identity helper's answer
/// ([`crate::identity_svc`]).
#[allow(dead_code)]
pub async fn exe_of_async(pid: u32, start: u64) -> Option<String> {
    let job = tokio::task::spawn_blocking(move || {
        crate::identity_client::resolve(pid, start, std::time::Duration::from_millis(200))
    });
    match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(e)) => e,
        Ok(Err(_)) | Err(_) => None,
    }
}

/// Verified identity evidence off the async executor under a deadline (the helper path carries
/// the identity string; a native name has no canonical path there).
pub async fn evidence_of_async(pid: u32, start: u64) -> Option<IdentityEvidence> {
    let job = tokio::task::spawn_blocking(move || {
        crate::identity_client::resolve_evidence(pid, start, std::time::Duration::from_millis(200))
    });
    match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(e)) => e,
        Ok(Err(_)) | Err(_) => None,
    }
}

/// [`age_ms`] off the async executor (a short `/proc` read under a deadline).
pub async fn age_ms_async(start_ticks: u64) -> Option<u64> {
    let job = tokio::task::spawn_blocking(move || age_ms(start_ticks));
    match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(a)) => a,
        Ok(Err(_)) | Err(_) => None,
    }
}

/// [`read_proc_info`] off the async executor: `/proc` reads are fast but they are synchronous
/// file I/O, so they run on a blocking thread under a deadline. Unknown on timeout.
pub async fn read_proc_info_async(pid: u32) -> ProcInfo {
    let job = tokio::task::spawn_blocking(move || read_proc_info(pid));
    match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(info)) => info,
        Ok(Err(_)) | Err(_) => ProcInfo::default(),
    }
}

/// [`read_proc_evidence`] off the async executor, under the same deadline as
/// [`read_proc_info_async`].
pub async fn read_proc_evidence_async(pid: u32) -> ProcInfo {
    let job = tokio::task::spawn_blocking(move || read_proc_evidence(pid));
    match tokio::time::timeout(std::time::Duration::from_millis(250), job).await {
        Ok(Ok(info)) => info,
        Ok(Err(_)) | Err(_) => ProcInfo::default(),
    }
}
