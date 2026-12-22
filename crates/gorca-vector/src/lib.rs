// SPDX-License-Identifier: GPL-3.0-or-later
//! Exact f32 vector index and canonical scalar cosine (ADR-0002 §5.2, ADR-0036 §3.8).
//!
//! `ExactF32` is the only implementation in 0.6.0: a deterministic scalar scan with the
//! filter applied before ranking, ties broken by [`ItemId`] ascending and a fixed scalar
//! dot-product accumulation order. No SIMD, no ANN, no tokio, no transport.

use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use smallvec::SmallVec;

#[cfg(test)]
mod tests;

/// Stable item identity inside one [`VectorIndex`] (a unique content key's local slot).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ItemId(pub u32);

impl ItemId {
    /// Raw numeric id.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Exact vector index contract (ADR-0002 §5.2).
///
/// `knn` must apply `filter` before ranking (no post-filter recall loss), return at most `k`
/// items ordered by cosine score descending with ties by [`ItemId`] ascending, and use a fixed
/// scalar accumulation order. Scores are cosines on L2-normalised f32 vectors (VI-4).
pub trait VectorIndex: Send + Sync {
    /// Vector dimension accepted by [`VectorIndex::upsert`] and [`VectorIndex::knn`].
    fn dim(&self) -> u16;

    /// Number of stored items.
    fn len(&self) -> usize;

    /// Whether the index is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Insert or replace the vector of `id`. A slice whose length differs from [`Self::dim`] is
    /// ignored (fail closed; the implementation never panics).
    fn upsert(&mut self, id: ItemId, v: &[f32]);

    /// Remove `id` if present.
    fn remove(&mut self, id: ItemId);

    /// Up to `k` items with the largest cosine to `q`, filter applied before ranking.
    fn knn(
        &self,
        q: &[f32],
        k: usize,
        filter: &dyn Fn(ItemId) -> bool,
    ) -> SmallVec<[(ItemId, f32); 16]>;
}

/// Canonical scalar dot product: fixed left-to-right accumulation in `f32` over the common
/// prefix. Non-finite inputs are not sanitised; callers store finite encoder vectors.
#[must_use]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut sum = 0.0f32;
    for i in 0..n {
        sum += a[i] * b[i];
    }
    sum
}

/// L2 norm accumulated in `f64` in fixed index order (used to unit-normalise f32 vectors).
#[must_use]
pub fn norm_f64(v: &[f32]) -> f64 {
    let mut sum = 0.0f64;
    for &x in v {
        let x = f64::from(x);
        sum += x * x;
    }
    sum.sqrt()
}

/// Unit-normalise `v` in `f64`, returning an `Arc<[f32]>`. A zero vector stays all zeros so
/// cosine with it is defined as 0 and never NaN.
#[must_use]
#[allow(clippy::cast_possible_truncation)] // f32 storage is the ADR-0002 VI-3/VI-4 unit-vector format
pub fn unit_arc(v: &[f32]) -> Arc<[f32]> {
    let norm = norm_f64(v);
    if norm == 0.0 || !norm.is_finite() {
        return Arc::from(vec![0.0f32; v.len()]);
    }
    let mut out = Vec::with_capacity(v.len());
    for &x in v {
        out.push((f64::from(x) / norm) as f32);
    }
    out.into()
}

/// Canonical cosine of two vectors: both unit-normalised in `f64` in fixed order, then the
/// fixed scalar dot product in `f32`. Length mismatch uses the common prefix; a zero vector
/// yields 0.
#[must_use]
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let an = unit_arc(a);
    let bn = unit_arc(b);
    let n = an.len().min(bn.len());
    let mut sum = 0.0f32;
    for i in 0..n {
        sum += an[i] * bn[i];
    }
    sum
}

/// Normalise `v` into a stack buffer for dimensions up to 256 (the 0.6c encoders use 256 and
/// 64), falling back to the heap for larger dimensions. Same f64 norm accumulation and f32 casts
/// as [`unit_arc`], so scores are bit-identical.
#[inline]
fn unit_small(v: &[f32]) -> SmallVec<[f32; 256]> {
    let norm = norm_f64(v);
    let mut out: SmallVec<[f32; 256]> = SmallVec::with_capacity(v.len());
    if norm == 0.0 || !norm.is_finite() {
        out.resize(v.len(), 0.0);
        return out;
    }
    #[allow(clippy::cast_possible_truncation)]
    for &x in v {
        out.push((f64::from(x) / norm) as f32);
    }
    out
}

/// One block of eight candidates in dimension-major (structure-of-arrays) layout:
/// `data[block][dimension][lane]`. The inner loop over dimensions accumulates each lane's sum in
/// the exact left-to-right f32 order of the canonical scalar dot product; lanes are independent
/// and contiguous, so portable autovectorisation and wider kernels can process them without
/// reassociation. Padding lanes in the last block are zero and never exposed.
#[derive(Clone, Debug)]
pub struct ExactF32 {
    dim: u16,
    /// Sorted `ItemId`s: block `i / 8`, lane `i % 8`.
    ids: Vec<ItemId>,
    data: Vec<f32>,
}

impl ExactF32 {
    /// Create an empty index of dimension `dim`.
    #[must_use]
    pub fn new(dim: u16) -> Self {
        Self {
            dim,
            ids: Vec::new(),
            data: Vec::new(),
        }
    }

    fn find(&self, id: ItemId) -> Result<usize, usize> {
        self.ids.binary_search(&id)
    }

    fn row(&self, pos: usize) -> Vec<f32> {
        let dim = usize::from(self.dim);
        let mut out = Vec::with_capacity(dim);
        let block = (pos / 8) * dim * 8;
        let lane = pos % 8;
        for d in 0..dim {
            out.push(self.data.get(block + d * 8 + lane).copied().unwrap_or(0.0));
        }
        out
    }

    fn write_row(&mut self, pos: usize, vector: &[f32]) {
        let dim = usize::from(self.dim);
        let block = (pos / 8) * dim * 8;
        let lane = pos % 8;
        for d in 0..dim {
            if let Some(slot) = self.data.get_mut(block + d * 8 + lane) {
                *slot = vector.get(d).copied().unwrap_or(0.0);
            }
        }
    }

    fn rebuild(&mut self, ids: Vec<ItemId>, rows: &[Vec<f32>]) {
        let dim = usize::from(self.dim);
        let blocks = rows.len().div_ceil(8);
        self.data.clear();
        self.data.resize(blocks * dim * 8, 0.0);
        self.ids = ids;
        for (pos, row) in rows.iter().enumerate() {
            let block = (pos / 8) * dim * 8;
            let lane = pos % 8;
            for (d, &value) in row.iter().enumerate().take(dim) {
                self.data[block + d * 8 + lane] = value;
            }
        }
    }

    fn append_sorted(&mut self, id: ItemId, vector: &[f32]) {
        let dim = usize::from(self.dim);
        let pos = self.ids.len();
        let block = pos / 8;
        let needed = (block + 1) * dim * 8;
        if self.data.len() < needed {
            self.data.resize(needed, 0.0);
        }
        self.ids.push(id);
        self.write_row(pos, vector);
    }

    /// Insert or replace with an already unit-normalised vector, copying it into the blocked
    /// layout. The caller must pass a unit vector of exactly `dim` finite values (the
    /// `HashNgramV1` output); a wrong length is ignored. Non-unit input is still scored
    /// deterministically as the fixed dot with the unit query, so callers that need canonical
    /// cosine of arbitrary vectors should use [`VectorIndex::upsert`] or [`cosine`].
    #[allow(clippy::needless_pass_by_value)]
    pub fn upsert_shared(&mut self, id: ItemId, vector: Arc<[f32]>) {
        if vector.len() != usize::from(self.dim) {
            return;
        }
        match self.find(id) {
            Ok(slot) => self.write_row(slot, &vector),
            Err(slot) if slot == self.ids.len() => self.append_sorted(id, &vector),
            Err(slot) => {
                let mut rows: Vec<Vec<f32>> = (0..self.ids.len()).map(|i| self.row(i)).collect();
                let mut ids = self.ids.clone();
                ids.insert(slot, id);
                rows.insert(slot, vector.to_vec());
                self.rebuild(ids, &rows);
            }
        }
    }

    /// Copy of the stored vector of `id`, if present (the index stores dimensions blocked across
    /// eight candidates for the exact scan, so a single vector is reconstructed on demand).
    #[must_use]
    pub fn vector(&self, id: ItemId) -> Option<Vec<f32>> {
        let slot = self.find(id).ok()?;
        Some(self.row(slot))
    }

    /// Whether `id` is present.
    #[must_use]
    pub fn contains(&self, id: ItemId) -> bool {
        self.find(id).is_ok()
    }

    /// Clear every entry.
    pub fn clear(&mut self) {
        self.ids.clear();
        self.data.clear();
    }

    /// Conservative map/layout overhead of this index (for a related index the vector payload is
    /// charged by the feature store budget; this adds per-entry bookkeeping and block padding).
    #[must_use]
    pub fn overhead_bytes(&self) -> usize {
        let dim = usize::from(self.dim);
        let padded = self.ids.len().div_ceil(8).saturating_mul(8);
        self.ids.len().saturating_mul(64).saturating_add(
            padded
                .saturating_sub(self.ids.len())
                .saturating_mul(dim)
                .saturating_mul(std::mem::size_of::<f32>()),
        )
    }

    /// Exact scan with an optional cooperative cancellation flag. Returns `None` when the flag
    /// was observed set before a result was produced (the caller reports a typed timeout).
    #[must_use]
    pub fn knn_cancelled(
        &self,
        q: &[f32],
        k: usize,
        filter: &dyn Fn(ItemId) -> bool,
        cancel: Option<&AtomicBool>,
    ) -> Option<SmallVec<[(ItemId, f32); 16]>> {
        if k == 0 || q.len() != usize::from(self.dim) {
            return Some(SmallVec::new());
        }
        let dim = usize::from(self.dim);
        let qn = unit_small(q);
        let n = self.ids.len();
        let blocks = n.div_ceil(8);
        // Ranking requests every unique key as k. A bounded top-k list would be quadratic there;
        // collect and sort once instead whenever k is a meaningful fraction of the index.
        if k >= 64 && k.saturating_mul(4) >= n {
            let mut scored: Vec<(ItemId, f32)> = Vec::with_capacity(n);
            for block in 0..blocks {
                if let Some(cancel) = cancel
                    && block.is_multiple_of(128)
                    && cancel.load(AtomicOrdering::Relaxed)
                {
                    return None;
                }
                let allowed = self.scan_block(block, dim, &qn, filter);
                for entry in allowed.into_iter().flatten() {
                    scored.push(entry);
                }
            }
            scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            scored.truncate(k);
            return Some(scored.into_iter().collect());
        }
        let mut hits: SmallVec<[(ItemId, f32); 16]> = SmallVec::new();
        for block in 0..blocks {
            if let Some(cancel) = cancel
                && block.is_multiple_of(128)
                && cancel.load(AtomicOrdering::Relaxed)
            {
                return None;
            }
            let hits_block = self.scan_block(block, dim, &qn, filter);
            for entry in hits_block.into_iter().flatten() {
                offer(&mut hits, k, entry.0, entry.1);
            }
        }
        Some(hits)
    }

    /// Score the valid, filter-accepted lanes of one block (`None` for padded/filtered lanes).
    fn scan_block(
        &self,
        block: usize,
        dim: usize,
        qn: &[f32],
        filter: &dyn Fn(ItemId) -> bool,
    ) -> [Option<(ItemId, f32)>; 8] {
        let base_pos = block * 8;
        let valid = (self.ids.len() - base_pos).min(8);
        let mut allowed = [false; 8];
        let mut any_allowed = false;
        for (lane, slot) in allowed.iter_mut().enumerate().take(valid) {
            if let Some(id) = self.ids.get(base_pos + lane)
                && filter(*id)
            {
                *slot = true;
                any_allowed = true;
            }
        }
        if !any_allowed {
            return [None; 8];
        }
        let data_base = block * dim * 8;
        let mut sums = [0.0f32; 8];
        for d in 0..dim {
            let x = qn.get(d).copied().unwrap_or(0.0);
            let row_base = data_base + d * 8;
            if let Some(row) = self.data.get(row_base..row_base + 8)
                && let Ok(row) = <&[f32; 8]>::try_from(row)
            {
                for (sum, value) in sums.iter_mut().zip(row) {
                    *sum += x * *value;
                }
            }
        }
        let mut out = [None; 8];
        for (lane, entry) in out.iter_mut().enumerate().take(valid) {
            if allowed[lane]
                && let Some(&id) = self.ids.get(base_pos + lane)
            {
                *entry = Some((id, sums[lane]));
            }
        }
        out
    }
}

/// Offer one scored candidate to the bounded best-first top-k list (ties by `ItemId` asc).
#[inline]
fn offer(hits: &mut SmallVec<[(ItemId, f32); 16]>, k: usize, id: ItemId, score: f32) {
    let better_than = |other: (ItemId, f32)| match score.total_cmp(&other.1) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => id < other.0,
    };
    if hits.len() >= k
        && let Some(&worst) = hits.get(k - 1)
        && !better_than(worst)
    {
        return;
    }
    let pos = hits
        .iter()
        .position(|&hit| better_than(hit))
        .unwrap_or(hits.len());
    if pos < k {
        hits.insert(pos, (id, score));
        if hits.len() > k {
            hits.pop();
        }
    }
}

impl VectorIndex for ExactF32 {
    fn dim(&self) -> u16 {
        self.dim
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn upsert(&mut self, id: ItemId, v: &[f32]) {
        if v.len() != usize::from(self.dim) {
            return;
        }
        let normalized: SmallVec<[f32; 256]> = unit_small(v);
        match self.find(id) {
            Ok(slot) => self.write_row(slot, &normalized),
            Err(slot) if slot == self.ids.len() => self.append_sorted(id, &normalized),
            Err(slot) => {
                let mut rows: Vec<Vec<f32>> = (0..self.ids.len()).map(|i| self.row(i)).collect();
                let mut ids = self.ids.clone();
                ids.insert(slot, id);
                rows.insert(slot, normalized.to_vec());
                self.rebuild(ids, &rows);
            }
        }
    }

    fn remove(&mut self, id: ItemId) {
        if let Ok(slot) = self.find(id) {
            let mut ids = self.ids.clone();
            ids.remove(slot);
            let rows: Vec<Vec<f32>> = (0..self.ids.len())
                .filter(|&i| i != slot)
                .map(|i| self.row(i))
                .collect();
            self.rebuild(ids, &rows);
        }
    }

    fn knn(
        &self,
        q: &[f32],
        k: usize,
        filter: &dyn Fn(ItemId) -> bool,
    ) -> SmallVec<[(ItemId, f32); 16]> {
        self.knn_cancelled(q, k, filter, None).unwrap_or_default()
    }
}

impl Default for ExactF32 {
    fn default() -> Self {
        Self::new(0)
    }
}
