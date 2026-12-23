// SPDX-License-Identifier: GPL-3.0-or-later
//! Content map runtime (ADR-0039 §5.3): RAM-only SOM snapshots built from the already-built
//! content `node_views`, bounded cache and a supervised worker with deadlines/cancellation.

mod runtime;
#[cfg(test)]
mod tests;
mod worker;

pub use runtime::{
    MAP_BUILD_DEADLINE, MAP_CACHE_BUDGET, MAP_DEBOUNCE, MAP_MAX_BYTES, MAP_REQUEST_QUEUE,
    MAP_UPDATE_DEADLINE, MapLookup, MapRequest, MapRuntime, MapSnapshot,
};
pub use worker::run_worker_supervised;

#[cfg(test)]
pub(crate) use runtime::test_snapshot;
