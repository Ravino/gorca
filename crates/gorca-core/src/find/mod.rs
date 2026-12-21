// SPDX-License-Identifier: GPL-3.0-or-later
//! Find: folded index, wrap-once search, match count and cancellation (ADR-0034 §2.5, S-7).
//!
//! The index is built lazily for one revision of a surface (a web document snapshot or a review
//! line model): folded text ([`gorca_text::fold::FoldedText`]), one original scalar offset per
//! folded scalar, and line starts. Secrets are never part of the searchable folded text: a
//! sensitive node or an obvious-secret line (X-11) is replaced by NUL sentinels, so a query can
//! neither match it nor cross it. Matching is plain folded substring (`memchr`/`memmem`) with no
//! regex; the match at the exact origin is not returned to a repeat that would wrap onto itself.
//!
//! The module also owns the Reader-side state machine ([`FindState`]), the background worker that
//! serializes find jobs (at most one in flight) and the flow helpers in [`flow`].

pub mod doc;
pub mod flow;
pub mod review;
pub mod sources;

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use gorca_model::DocId;
use gorca_text::fold::{FoldedText, fold_search};

pub use doc::build_doc_index;
pub use review::build_review_index;
pub use sources::{
    ChannelFindListener, FindDone, FindJob, FindJobSource, FindListener, FindWorker,
};

/// Folded text up to this many scalars is scanned inline on the Reader; longer text is scanned
/// on the cpu pool with generation drop (ADR-0034 §2.5, W5).
pub const MAX_WINDOW_CHARS: usize = 16 * 1024;
/// Upper bound of one folded index. A document larger than this is truncated (its count is
/// reported as unknown and only the prefix is searchable), so a hostile page cannot make the
/// index unbounded.
pub const MAX_INDEX_SCALARS: usize = 8 * 1024 * 1024;
/// Bounds of the cached per-document indexes: at most this many documents and this many folded
/// scalars in total (one maximal index is kept even if it alone reaches the cap).
const MAX_CACHED_DOC_INDEXES: usize = 4;
const MAX_CACHED_DOC_SCALARS: usize = MAX_INDEX_SCALARS;

const CANCEL_CHECK_EVERY_BYTES: usize = 64 * 1024;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FindDir {
    Forward,
    Backward,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FindOutcome {
    Found {
        /// Original scalar offset of the match start (document flat offset, or review flat offset).
        orig: u32,
        /// The match came from the wrapped part of the scan.
        wrapped: bool,
        /// 1-based position of the match in document order (0 when `total` is `None`).
        ordinal: u32,
        /// Total matches of the query in the surface, when the scan covered the whole surface.
        total: Option<u32>,
    },
    NoMatches,
}

/// What a surface is, for cache lookup and stale-result validation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FindSurface {
    Doc {
        doc: DocId,
        rev: u64,
    },
    Review {
        model: crate::review::cursor::ModelId,
    },
}

impl FindSurface {
    pub fn doc(doc: DocId, rev: u64) -> Self {
        Self::Doc { doc, rev }
    }

    pub fn review(model: crate::review::cursor::ModelId) -> Self {
        Self::Review { model }
    }
}

/// One folded search surface.
#[derive(Clone, Debug)]
pub struct FindIndex {
    folded: String,
    /// Per folded scalar: original surface scalar offset.
    orig: Vec<u32>,
    /// Folded scalar offset of every line start.
    line_starts: Vec<u32>,
    /// Review surface: original line starts in the flat review coordinate and their lengths.
    orig_lines: Vec<u32>,
    line_lens: Vec<u32>,
    /// Revision of the document the index was built from (`None` for review).
    rev: Option<u64>,
    truncated: bool,
}

impl FindIndex {
    pub fn from_doc_parts(folded: FoldedText, rev: u64, truncated: bool) -> Self {
        let mut line_starts = vec![0];
        let mut scalar = 0u32;
        for c in folded.text.chars() {
            scalar = scalar.saturating_add(1);
            if c == '\n' {
                line_starts.push(scalar);
            }
        }
        Self {
            folded: folded.text,
            orig: folded.orig,
            line_starts,
            orig_lines: Vec::new(),
            line_lens: Vec::new(),
            rev: Some(rev),
            truncated,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_review_parts(
        folded: FoldedText,
        line_starts: Vec<u32>,
        orig_lines: Vec<u32>,
        line_lens: Vec<u32>,
        truncated: bool,
    ) -> Self {
        Self {
            folded: folded.text,
            orig: folded.orig,
            line_starts,
            orig_lines,
            line_lens,
            rev: None,
            truncated,
        }
    }

    pub fn folded(&self) -> &str {
        &self.folded
    }

    pub fn orig(&self) -> &[u32] {
        &self.orig
    }

    pub fn line_starts(&self) -> &[u32] {
        &self.line_starts
    }

    pub fn rev(&self) -> Option<u64> {
        self.rev
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Folded scalar count; the inline scan limit is [`MAX_WINDOW_CHARS`].
    pub fn folded_scalars(&self) -> usize {
        self.orig.len()
    }

    pub fn inline_window(&self) -> bool {
        self.folded_scalars() <= MAX_WINDOW_CHARS
    }

    /// Original surface coordinate of a folded scalar.
    pub fn orig_at(&self, folded_scalar: usize) -> Option<u32> {
        self.orig.get(folded_scalar).copied()
    }

    /// Review line and scalar offset (in the line's text) of an original flat offset.
    pub fn review_line_at(&self, orig: u32) -> Option<(u32, u32)> {
        if self.orig_lines.is_empty() {
            return None;
        }
        let idx = self
            .orig_lines
            .partition_point(|s| *s <= orig)
            .saturating_sub(1);
        let start = *self.orig_lines.get(idx)?;
        Some((
            u32::try_from(idx).unwrap_or(u32::MAX),
            orig.saturating_sub(start),
        ))
    }

    /// Original flat offset of `(line, zone, offset)` inside a review line's text.
    pub fn review_flat(&self, line: u32, in_line: u32) -> Option<u32> {
        let start = *self.orig_lines.get(line as usize)?;
        let len = *self.line_lens.get(line as usize)?;
        Some(start.saturating_add(in_line.min(len.saturating_sub(1))))
    }

    /// The flat original offset where `line` starts (for review origin computation).
    pub fn review_line_start(&self, line: u32) -> Option<u32> {
        self.orig_lines.get(line as usize).copied()
    }

    pub fn review_line_len(&self, line: u32) -> Option<u32> {
        self.line_lens.get(line as usize).copied()
    }

    /// Scan folded text for `folded_query`.
    ///
    /// `skip_origin` excludes the match at the exact origin (a repeat that would wrap onto
    /// itself). `want_count` asks for the ordinal and total; without it the forward scan stops at
    /// the first match after the origin. `None` means the generation changed while scanning.
    #[allow(clippy::too_many_arguments)]
    pub fn search_folded(
        &self,
        folded_query: &str,
        origin: u32,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        cancel: &AtomicU64,
        generation: u64,
    ) -> Option<FindOutcome> {
        if folded_query.is_empty() || folded_query.contains('\0') {
            return Some(FindOutcome::NoMatches);
        }
        let hay = self.folded.as_bytes();
        let needle = folded_query.as_bytes();
        let qchars = u32::try_from(folded_query.chars().count()).unwrap_or(u32::MAX);
        let finder = memchr::memmem::Finder::new(needle);
        let mut byte_pos = 0usize;
        let mut scalar_pos = 0u32;
        let mut ordinal = 0u32;

        // Forward state.
        let mut first_after: Option<(u32, u32)> = None; // (orig, ordinal)
        let mut first_wrap: Option<(u32, u32)> = None;
        // Backward state.
        let mut last_before: Option<(u32, u32)> = None;
        let mut last_after: Option<(u32, u32)> = None;
        let mut origin_match: Option<(u32, u32)> = None;
        let mut last_checked_byte = 0usize;

        while byte_pos < hay.len() {
            if cancel.load(Ordering::Relaxed) != generation
                || byte_pos.saturating_sub(last_checked_byte) >= CANCEL_CHECK_EVERY_BYTES
            {
                if cancel.load(Ordering::Relaxed) != generation {
                    return None;
                }
                last_checked_byte = byte_pos;
            }
            let Some(found) = finder.find(&hay[byte_pos..]) else {
                break;
            };
            let abs = byte_pos + found;
            let skipped = self.folded[byte_pos..abs].chars().count();
            let match_scalar =
                scalar_pos.saturating_add(u32::try_from(skipped).unwrap_or(u32::MAX));
            let match_orig = self.orig.get(match_scalar as usize).copied()?;
            ordinal = ordinal.saturating_add(1);

            match dir {
                FindDir::Forward => {
                    let after = match_orig > origin || (!skip_origin && match_orig == origin);
                    if after {
                        if first_after.is_none() {
                            first_after = Some((match_orig, ordinal));
                            if !want_count {
                                return Some(FindOutcome::Found {
                                    orig: match_orig,
                                    wrapped: false,
                                    ordinal: 0,
                                    total: None,
                                });
                            }
                        }
                    } else if match_orig < origin && first_wrap.is_none() {
                        first_wrap = Some((match_orig, ordinal));
                    }
                }
                FindDir::Backward => match match_orig.cmp(&origin) {
                    std::cmp::Ordering::Less => last_before = Some((match_orig, ordinal)),
                    std::cmp::Ordering::Equal => {
                        if !skip_origin && origin_match.is_none() {
                            origin_match = Some((match_orig, ordinal));
                        }
                    }
                    std::cmp::Ordering::Greater => last_after = Some((match_orig, ordinal)),
                },
            }

            let end = abs.saturating_add(needle.len());
            byte_pos = end;
            scalar_pos = match_scalar.saturating_add(qchars);
        }

        let total = (!self.truncated).then_some(ordinal);
        let pick = match dir {
            FindDir::Forward => first_after
                .map(|(o, n)| (o, false, n))
                .or_else(|| first_wrap.map(|(o, n)| (o, true, n))),
            FindDir::Backward => origin_match
                .map(|(o, n)| (o, false, n))
                .or_else(|| last_before.map(|(o, n)| (o, false, n)))
                .or_else(|| last_after.map(|(o, n)| (o, true, n))),
        };
        Some(match pick {
            Some((orig, wrapped, ordinal)) => FindOutcome::Found {
                orig,
                wrapped,
                ordinal,
                total,
            },
            None => FindOutcome::NoMatches,
        })
    }

    /// Fold and search a raw query in one call.
    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        raw_query: &str,
        origin: u32,
        dir: FindDir,
        skip_origin: bool,
        want_count: bool,
        cancel: &AtomicU64,
        generation: u64,
    ) -> Option<FindOutcome> {
        let folded = fold_search(raw_query);
        self.search_folded(
            &folded,
            origin,
            dir,
            skip_origin,
            want_count,
            cancel,
            generation,
        )
    }
}

/// Secret-line filters applied while building an index (ADR-0002 X-11, ADR-0034 S-2).
///
/// This is the core's conservative subset of X-11: password prompt lines and the next three
/// lines, PEM private-key blocks (bounded to 200 lines), known token prefixes/JWTs, credential
/// assignments and long high-entropy runs. Over-marking only makes a line unsearchable.
#[derive(Clone, Debug, Default)]
pub(crate) struct SecretLines {
    prompt_following: u8,
    pem_remaining: u32,
}

const PROMPT_FOLLOWING: u8 = 3;
const PEM_FOLLOWING: u32 = 200;
/// Lines before a selection that can still affect its X-11 secret state: a PEM block lasts
/// [`PEM_FOLLOWING`] lines, a prompt or credential assignment [`PROMPT_FOLLOWING`].
pub(crate) const SECRET_STATE_LOOKBACK_LINES: u32 = PEM_FOLLOWING + 1;

impl SecretLines {
    pub(crate) fn is_secret(&mut self, line: &str) -> bool {
        let mut secret = false;
        if self.prompt_following > 0 {
            self.prompt_following -= 1;
            secret = true;
        }
        if self.pem_remaining > 0 {
            if line.contains("-----END ") {
                self.pem_remaining = 0;
            } else {
                self.pem_remaining -= 1;
            }
            secret = true;
        }
        // Detectors still run inside an active window so a prompt or credential line renews
        // the window (taking the longer remaining count).
        if crate::terminal::is_secret_prompt(line) {
            self.prompt_following = self.prompt_following.max(PROMPT_FOLLOWING);
            secret = true;
        }
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY") {
            if line.contains("-----END ") {
                self.pem_remaining = 0;
            } else {
                self.pem_remaining = self.pem_remaining.max(PEM_FOLLOWING);
            }
            secret = true;
        }
        if line_has_secret_token(line) || line_has_assignment(line) || high_entropy_run(line) {
            // A credential-shaped line may be the head of a prompt whose answer arrives on a
            // following line; drop the next three lines too (X-11 favours recall).
            self.prompt_following = self.prompt_following.max(PROMPT_FOLLOWING);
            secret = true;
        }
        secret
    }

    /// Fail closed when the preceding context could not be read completely: treat the following
    /// lines as if a secret prompt or PEM block had just been seen, dropping the bounded window.
    pub(crate) fn force_secret_prefix(&mut self) {
        self.prompt_following = PROMPT_FOLLOWING;
        self.pem_remaining = PEM_FOLLOWING;
    }

    /// Whether the filter is still inside a prompt-following or PEM-secret window.
    pub(crate) fn is_pending(&self) -> bool {
        self.prompt_following > 0 || self.pem_remaining > 0
    }
}

fn token_prefix(run: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "xoxo-",
        "xoxr-",
        "xoxs-",
        "sk-",
        "sk_live_",
        "rk_live_",
        "AIza",
        "ya29.",
        "npm_",
        "pypi-",
    ];
    PREFIXES.iter().any(|p| run.starts_with(p))
        || ((run.starts_with("AKIA") || run.starts_with("ASIA")) && run.len() >= 20)
}

fn jwt_like(run: &str) -> bool {
    if !run.starts_with("eyJ") || run.len() < 20 {
        return false;
    }
    let mut dots = 0u8;
    for b in run.bytes() {
        if b == b'.' {
            dots = dots.saturating_add(1);
        } else if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return false;
        }
    }
    dots >= 2
}

fn high_entropy_run(run: &str) -> bool {
    let bytes = run.as_bytes();
    if bytes.len() < 32 {
        return false;
    }
    let mut hex = true;
    let mut b64 = true;
    for &b in bytes {
        if !b.is_ascii_hexdigit() {
            hex = false;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'-' || b == b'_') {
            b64 = false;
        }
    }
    if !hex && !b64 {
        return false;
    }
    let mut counts = [0u32; 128];
    for &b in bytes {
        counts[usize::from(b)] += 1;
    }
    let len = f64::from(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
    let mut h = 0f64;
    for c in counts {
        if c > 0 {
            let p = f64::from(c) / len;
            h -= p * p.log2();
        }
    }
    if hex { h >= 3.0 } else { h >= 4.0 }
}

fn line_has_secret_token(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'))
        .any(|run| token_prefix(run) || jwt_like(run) || high_entropy_run(run))
}

fn line_has_assignment(line: &str) -> bool {
    const KEYS: &[&str] = &[
        "password", "passwd", "secret", "token", "api_key", "api-key", "apikey", "auth", "bearer",
    ];
    let lower = line.to_lowercase();
    if lower.contains("authorization:") {
        return true;
    }
    for key in KEYS {
        let mut from = 0usize;
        while let Some(at) = lower[from..].find(key) {
            let pos = from + at + key.len();
            let rest = lower[pos..].trim_start();
            if let Some(after) = rest.strip_prefix([':', '=']) {
                let after = after.trim_start();
                if !after.is_empty() && !after.starts_with("//") {
                    return true;
                }
            }
            from = pos;
        }
    }
    false
}

/// A find job queued for the background worker.
#[derive(Debug)]
pub struct PendingFind {
    pub generation: u64,
    pub query: String,
    pub folded_query: String,
    pub dir: FindDir,
    pub skip_origin: bool,
    pub want_count: bool,
    /// Where the search started; applied to validate the result.
    pub origin: FindOrigin,
    pub surface: PendingSurface,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingSurface {
    Doc {
        doc: DocId,
        rev: u64,
        cursor_off: u32,
    },
    Review {
        model: crate::review::cursor::ModelId,
        /// Flat origin offset the scan starts from.
        origin: u32,
        /// The review cursor's flat offset when the search started (`None` when it had none).
        cursor: Option<u32>,
        /// The navigator node the model was built for (Focus start), if any.
        nav: Option<gorca_model::NodeKey>,
        /// The terminal fail-closed secret state the index was requested under.
        secret_held: bool,
    },
    /// Outside Browse with no model yet: the existing review build runs; the search starts when
    /// the model arrives.
    ReviewBuild {
        nav: gorca_model::NodeKey,
        /// The review build that was started for this find.
        build: crate::review::BuildId,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FindOrigin {
    Offset(u32),
    Start,
    End,
}

/// What the Reader remembers between a find request and its result.
#[derive(Debug)]
pub struct PendingFindState {
    pub find: PendingFind,
    /// The surface of the pending search; `None` while waiting for a review model build.
    pub surface: Option<FindSurface>,
}

/// Cached folded indexes and pending find state.
#[derive(Debug, Default)]
pub struct FindState {
    pub generation: Arc<AtomicU64>,
    pub next_gen: u64,
    pub pending: Option<PendingFindState>,
    pub docs: HashMap<DocId, (u64, Arc<FindIndex>)>,
    /// Least-recently-stored document order for [`Self::docs`] eviction.
    doc_lru: Vec<DocId>,
    /// `(model, terminal secret hold, index)`: the terminal fail-closed flag is part of the key
    /// so a cached index built while the hold was off is never used while it is on, and a hold
    /// index is rebuilt once the hold clears.
    pub review: Option<(crate::review::cursor::ModelId, bool, Arc<FindIndex>)>,
    pub worker: Arc<FindWorker>,
    pub listener: Option<FindListenerHandle>,
    pub counters: FindCounters,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FindCounters {
    pub builds: u64,
    pub searches: u64,
    pub inline_searches: u64,
    pub pool_searches: u64,
    pub stale_dropped: u64,
    /// Results dropped because the surface, revision or cursor changed since the request.
    pub cancelled: u64,
    pub index_truncated: u64,
}

/// A debug-printable handle around the installed listener.
#[derive(Clone)]
pub struct FindListenerHandle(Arc<dyn FindListener>);

impl FindListenerHandle {
    pub fn new(listener: Arc<dyn FindListener>) -> Self {
        Self(listener)
    }

    pub fn arc(&self) -> Arc<dyn FindListener> {
        Arc::clone(&self.0)
    }

    pub fn done(&self, msg: FindDone) {
        self.0.done(msg);
    }
}

impl fmt::Debug for FindListenerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FindListenerHandle")
    }
}

impl FindState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The current generation, bumped on every new request or cancellation.
    pub fn bump_generation(&mut self) -> u64 {
        self.next_gen = self.next_gen.saturating_add(1);
        self.generation.store(self.next_gen, Ordering::Release);
        self.next_gen
    }

    /// Cancel a pending find: drop it and invalidate in-flight work.
    pub fn cancel_pending(&mut self) {
        if self.pending.take().is_some() {
            self.counters.cancelled += 1;
        }
        self.bump_generation();
    }

    /// Invalidate cached indexes for `doc` (revision change or close) and any pending find on it.
    pub fn invalidate_doc(&mut self, doc: DocId) {
        self.docs.remove(&doc);
        self.doc_lru.retain(|d| *d != doc);
        let on_doc = self.pending.as_ref().is_some_and(
            |p| matches!(p.surface, Some(FindSurface::Doc { doc: d, .. }) if d == doc),
        );
        if on_doc {
            self.cancel_pending();
        }
    }

    /// Drop every cached document index (document close notices and tests).
    pub fn forget_docs(&mut self) {
        self.docs.clear();
        self.doc_lru.clear();
    }

    pub fn cached_doc(&mut self, doc: DocId, rev: u64) -> Option<Arc<FindIndex>> {
        let hit = self
            .docs
            .get(&doc)
            .filter(|(r, _)| *r == rev)
            .map(|(_, i)| Arc::clone(i))?;
        self.doc_lru.retain(|d| *d != doc);
        self.doc_lru.push(doc);
        Some(hit)
    }

    pub fn store_doc(&mut self, doc: DocId, rev: u64, index: Arc<FindIndex>) {
        self.docs.insert(doc, (rev, index));
        self.doc_lru.retain(|d| *d != doc);
        self.doc_lru.push(doc);
        while self.doc_lru.len() > MAX_CACHED_DOC_INDEXES {
            let old = self.doc_lru.remove(0);
            self.docs.remove(&old);
        }
        loop {
            let total: usize = self.docs.values().map(|(_, i)| i.folded_scalars()).sum();
            if total <= MAX_CACHED_DOC_SCALARS || self.docs.len() <= 1 {
                break;
            }
            let Some(old) = self.doc_lru.first().copied() else {
                break;
            };
            self.doc_lru.remove(0);
            self.docs.remove(&old);
        }
    }

    pub fn cached_review(
        &self,
        model: crate::review::cursor::ModelId,
        secret_held: bool,
    ) -> Option<Arc<FindIndex>> {
        self.review
            .as_ref()
            .filter(|(id, held, _)| *id == model && *held == secret_held)
            .map(|(_, _, i)| Arc::clone(i))
    }

    pub fn store_review(
        &mut self,
        model: crate::review::cursor::ModelId,
        secret_held: bool,
        index: Arc<FindIndex>,
    ) {
        self.review = Some((model, secret_held, index));
    }

    /// Reset the state (tests).
    pub fn reset(&mut self) {
        self.pending = None;
        self.docs.clear();
        self.doc_lru.clear();
        self.review = None;
        self.counters = FindCounters::default();
        self.bump_generation();
    }
}

/// Lock helper that ignores poisoning (the worker mutex holds only a job slot).
pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Test helper: the threshold used by inline vs pool scans.
pub fn inline_limit() -> usize {
    MAX_WINDOW_CHARS
}

#[cfg(test)]
mod latency_tests;
#[cfg(test)]
mod tests;
