// SPDX-License-Identifier: GPL-3.0-or-later
//! RAM-only [`FeatureStore`] (ADR-0002 §7, ADR-0036 §3.8, §5.3).
//!
//! Maps `(ContentKey, EncoderId)` to one shared vector buffer with a reference count, keeps
//! posting lists `ContentKey -> sorted node indices`, and enforces a hard memory cap (default
//! 96 MiB). Unreferenced entries are evicted LRU when capacity is needed; if the cap cannot be
//! met the store is marked partial and keeps no entry above the cap. No persistence, no files,
//! no logs; [`FeatureStore`] Debug prints counts and bytes only.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use gorca_model::fact::ContentKey;
use smallvec::SmallVec;

use crate::encoder::EncoderId;

/// Default store budget (ADR-0002 RT-2/PM-7, ADR-0036 §3.8): 96 MiB.
pub const DEFAULT_STORE_BUDGET: usize = 96 * 1024 * 1024;
/// Fixed per-entry bookkeeping charged against the cap (counts keep the bound conservative).
pub const ENTRY_OVERHEAD: usize = 64;
/// Bytes charged per posting node index.
const POSTING_BYTES: usize = std::mem::size_of::<u32>();

/// Public view of one stored vector entry (ADR-0002 §5.2).
#[derive(Clone)]
pub struct VectorEntry {
    pub data: Arc<[f32]>,
    pub refcount: u32,
}

impl fmt::Debug for VectorEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VectorEntry")
            .field("dim", &self.data.len())
            .field("refcount", &self.refcount)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct StoredEntry {
    data: Option<Arc<[f32]>>,
    refcount: u32,
    tick: u64,
    bytes: usize,
}

type EntryKey = (ContentKey, EncoderId);

/// RAM-only content-keyed feature store with LRU eviction and a hard cap.
pub struct FeatureStore {
    budget: usize,
    /// When false the store tracks keys, postings, LRU and vector bytes but does not retain the
    /// vector buffers (the related index keeps a single blocked copy in `ExactF32`).
    retain_vectors: bool,
    entries: BTreeMap<EntryKey, StoredEntry>,
    /// Encoders present for each content key (keeps posting ownership O(1) instead of scanning).
    key_encoders: BTreeMap<ContentKey, SmallVec<[EncoderId; 2]>>,
    postings: BTreeMap<ContentKey, SmallVec<[u32; 4]>>,
    /// Unreferenced entries ordered by (tick, key, encoder): the LRU victim is the first item.
    evictable: BTreeSet<(u64, ContentKey, EncoderId)>,
    bytes: usize,
    tick: u64,
    partial: bool,
    evictions: u64,
}

impl fmt::Debug for FeatureStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeatureStore")
            .field("entries", &self.entries.len())
            .field("postings_keys", &self.postings.len())
            .field("bytes", &self.bytes)
            .field("budget", &self.budget)
            .field("partial", &self.partial)
            .field("evictions", &self.evictions)
            .finish_non_exhaustive()
    }
}

impl Default for FeatureStore {
    fn default() -> Self {
        Self::new(DEFAULT_STORE_BUDGET)
    }
}

impl FeatureStore {
    /// Empty store with a hard cap of `budget` bytes.
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            retain_vectors: true,
            entries: BTreeMap::new(),
            key_encoders: BTreeMap::new(),
            postings: BTreeMap::new(),
            evictable: BTreeSet::new(),
            bytes: 0,
            tick: 0,
            partial: false,
            evictions: 0,
        }
    }

    /// Store variant for indexes whose vector payload lives in a blocked exact index: entries
    /// still own keys, postings, LRU state and vector-byte accounting, but the passed buffers are
    /// validated and dropped instead of retained a second time.
    #[must_use]
    pub fn new_metadata_only(budget: usize) -> Self {
        let mut store = Self::new(budget);
        store.retain_vectors = false;
        store
    }

    /// Hard cap in bytes.
    #[must_use]
    pub const fn budget(&self) -> usize {
        self.budget
    }

    /// Bytes currently charged against the cap (vectors, entry overhead and postings).
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Number of stored vectors.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no vector is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the cap prevented storing some input since the last clear.
    #[must_use]
    pub const fn partial(&self) -> bool {
        self.partial
    }

    /// Number of unreferenced entries evicted by the LRU.
    #[must_use]
    pub const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Mark the index partial (for example a truncated scope snapshot).
    pub fn mark_partial(&mut self) {
        self.partial = true;
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn has_vector(&self, key: ContentKey) -> bool {
        self.key_encoders
            .get(&key)
            .is_some_and(|encoders| !encoders.is_empty())
    }

    /// Update an entry's LRU tick and its position in the evictable set when unreferenced.
    fn touch_entry(&mut self, key: ContentKey, encoder: EncoderId) {
        let tick = self.next_tick();
        let Some(entry) = self.entries.get_mut(&(key, encoder)) else {
            return;
        };
        if entry.refcount == 0 {
            self.evictable.remove(&(entry.tick, key, encoder));
            self.evictable.insert((tick, key, encoder));
        }
        entry.tick = tick;
    }

    /// Remove one entry and its vector bytes; drop the posting list when it was the last
    /// encoder for that content key. Returns removed bytes.
    fn remove_entry(&mut self, key: ContentKey, encoder: EncoderId) -> usize {
        let Some(entry) = self.entries.remove(&(key, encoder)) else {
            return 0;
        };
        self.evictable.remove(&(entry.tick, key, encoder));
        let mut remaining = false;
        if let Some(encoders) = self.key_encoders.get_mut(&key) {
            if let Some(pos) = encoders.iter().position(|&e| e == encoder) {
                encoders.remove(pos);
            }
            remaining = !encoders.is_empty();
            if !remaining {
                self.key_encoders.remove(&key);
            }
        }
        let mut removed = entry.bytes;
        if !remaining && let Some(p) = self.postings.remove(&key) {
            removed = removed.saturating_add(p.len().saturating_mul(POSTING_BYTES));
        }
        self.bytes = self.bytes.saturating_sub(removed);
        removed
    }

    /// Evict unreferenced entries in LRU order until `needed` bytes fit. Returns whether
    /// enough room is available without exceeding the budget.
    fn make_room(&mut self, needed: usize) -> bool {
        loop {
            if self.bytes.saturating_add(needed) <= self.budget {
                return true;
            }
            let Some((_, key, encoder)) = self.evictable.first().copied() else {
                return false;
            };
            self.remove_entry(key, encoder);
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    /// Insert or replace one vector. A wrong dimension is rejected without changing `partial`.
    /// When the hard cap cannot be met, the entry is not stored, `partial()` becomes true and
    /// `false` is returned; no entry ever exceeds the cap.
    pub fn insert(&mut self, key: ContentKey, encoder: EncoderId, data: Arc<[f32]>) -> bool {
        if usize::from(encoder.dim) != data.len() || data.len() > self.budget {
            if data.len() > self.budget {
                self.partial = true;
            }
            return false;
        }
        let bytes = data
            .len()
            .saturating_mul(std::mem::size_of::<f32>())
            .saturating_add(ENTRY_OVERHEAD);
        if self.entries.contains_key(&(key, encoder)) {
            // Same encoder id implies the same dimension; replace in place and touch.
            let tick = self.next_tick();
            let Some(entry) = self.entries.get_mut(&(key, encoder)) else {
                return false;
            };
            if entry.refcount == 0 {
                self.evictable.remove(&(entry.tick, key, encoder));
            }
            self.bytes = self.bytes.saturating_sub(entry.bytes);
            entry.data = self.retain_vectors.then_some(data);
            entry.bytes = bytes;
            self.bytes = self.bytes.saturating_add(bytes);
            entry.tick = tick;
            if entry.refcount == 0 {
                self.evictable.insert((tick, key, encoder));
            }
            if self.bytes > self.budget {
                // Replacing the same-sized data cannot grow the vector bytes, but a caller
                // may have shrunk the budget only at construction. Keep the hard invariant.
                self.remove_entry(key, encoder);
                self.partial = true;
                return false;
            }
            return true;
        }
        if !self.make_room(bytes) {
            self.partial = true;
            return false;
        }
        let tick = self.next_tick();
        self.entries.insert(
            (key, encoder),
            StoredEntry {
                data: self.retain_vectors.then_some(data),
                refcount: 0,
                tick,
                bytes,
            },
        );
        let encoders = self.key_encoders.entry(key).or_default();
        if !encoders.contains(&encoder) {
            encoders.push(encoder);
        }
        self.evictable.insert((tick, key, encoder));
        self.bytes = self.bytes.saturating_add(bytes);
        true
    }

    /// Borrow the shared vector of `(key, encoder)` and touch its LRU position.
    pub fn get(&mut self, key: ContentKey, encoder: EncoderId) -> Option<Arc<[f32]>> {
        let data = {
            let entry = self.entries.get(&(key, encoder))?;
            Arc::clone(entry.data.as_ref()?)
        };
        self.touch_entry(key, encoder);
        Some(data)
    }

    /// Look up one entry without touching LRU (diagnostics/tests).
    #[must_use]
    pub fn entry(&self, key: ContentKey, encoder: EncoderId) -> Option<VectorEntry> {
        self.entries.get(&(key, encoder)).and_then(|e| {
            Some(VectorEntry {
                data: Arc::clone(e.data.as_ref()?),
                refcount: e.refcount,
            })
        })
    }

    /// Increment the reference count of an existing entry (one per live binding/posting
    /// owner) and touch it. Returns false when the entry is absent.
    pub fn acquire(&mut self, key: ContentKey, encoder: EncoderId) -> bool {
        let tick = self.next_tick();
        let Some(entry) = self.entries.get_mut(&(key, encoder)) else {
            return false;
        };
        if entry.refcount == 0 {
            self.evictable.remove(&(entry.tick, key, encoder));
        }
        entry.refcount = entry.refcount.saturating_add(1);
        entry.tick = tick;
        true
    }

    /// Decrement the reference count (never below zero); returns the new count (0 if absent).
    pub fn release(&mut self, key: ContentKey, encoder: EncoderId) -> u32 {
        let Some(entry) = self.entries.get_mut(&(key, encoder)) else {
            return 0;
        };
        entry.refcount = entry.refcount.saturating_sub(1);
        let count = entry.refcount;
        let tick = entry.tick;
        if count == 0 {
            self.evictable.insert((tick, key, encoder));
        }
        count
    }

    /// Current reference count of an entry.
    #[must_use]
    pub fn refcount(&self, key: ContentKey, encoder: EncoderId) -> Option<u32> {
        self.entries.get(&(key, encoder)).map(|e| e.refcount)
    }

    /// Add `node_index` to the posting list of `key`, keeping it sorted and deduplicated.
    /// Returns false (and marks the store partial) only if the cap rejects the posting bytes or
    /// the vector for that key is absent.
    pub fn add_posting(&mut self, key: ContentKey, node_index: u32) -> bool {
        if !self.has_vector(key) {
            return false;
        }
        let Some(list) = self.postings.get_mut(&key) else {
            if self.bytes.saturating_add(POSTING_BYTES) > self.budget {
                self.partial = true;
                return false;
            }
            let mut fresh: SmallVec<[u32; 4]> = SmallVec::new();
            fresh.push(node_index);
            self.postings.insert(key, fresh);
            self.bytes = self.bytes.saturating_add(POSTING_BYTES);
            return true;
        };
        match list.binary_search(&node_index) {
            Ok(_) => true,
            Err(pos) => {
                if self.bytes.saturating_add(POSTING_BYTES) > self.budget {
                    self.partial = true;
                    return false;
                }
                list.insert(pos, node_index);
                self.bytes = self.bytes.saturating_add(POSTING_BYTES);
                true
            }
        }
    }

    /// Sorted, deduplicated posting list of one content key.
    #[must_use]
    pub fn postings(&self, key: ContentKey) -> &[u32] {
        self.postings.get(&key).map_or(&[], SmallVec::as_slice)
    }

    /// Remove one vector entry (its postings stay only if another encoder shares the key).
    pub fn remove(&mut self, key: ContentKey, encoder: EncoderId) {
        let _ = self.remove_entry(key, encoder);
    }

    /// Drop every encoder and every posting of one content key (revocation/masking).
    pub fn drop_key(&mut self, key: ContentKey) {
        let encoders: SmallVec<[EncoderId; 2]> =
            self.key_encoders.get(&key).cloned().unwrap_or_default();
        for encoder in encoders {
            let _ = self.remove_entry(key, encoder);
        }
        if let Some(p) = self.postings.remove(&key) {
            self.bytes = self
                .bytes
                .saturating_sub(p.len().saturating_mul(POSTING_BYTES));
        }
    }

    /// Drop everything (scope close/app Gone/revocation/config reload).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.key_encoders.clear();
        self.postings.clear();
        self.evictable.clear();
        self.bytes = 0;
        self.tick = 0;
        self.partial = false;
    }

    /// Whether `(key, encoder)` is stored.
    #[must_use]
    pub fn contains(&self, key: ContentKey, encoder: EncoderId) -> bool {
        self.entries.contains_key(&(key, encoder))
    }
}
