// SPDX-License-Identifier: GPL-3.0-or-later
//! Content map runtime (ADR-0039 §5.3): RAM-only SOM snapshots built from the already-built
//! content `node_views`, bounded cache and a supervised worker with deadlines/cancellation.

mod commands;
mod mode;
mod runtime;
mod source;
#[cfg(test)]
mod tests;
mod worker;

pub(crate) use mode::{
    Lens, MAP_ZOOM_THRESHOLD, MapLevel, MapMember, MapNav, MapSession, MapSource,
    build_content_submap, cell_visible_at, content_cell_label, content_cell_members,
    experience_cell_label, find_visible_cell, map_cell_member_list, step_visible,
};
pub use runtime::{
    MAP_BUILD_DEADLINE, MAP_CACHE_BUDGET, MAP_DEBOUNCE, MAP_MAX_BYTES, MAP_REQUEST_QUEUE,
    MAP_UPDATE_DEADLINE, MapLookup, MapRequest, MapRuntime, MapSnapshot,
};
pub(crate) use source::{MapChoice, MapSourceChooser};
pub use worker::run_worker_supervised;

#[cfg(test)]
pub(crate) use runtime::test_snapshot;
