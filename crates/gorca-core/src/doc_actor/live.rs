// SPDX-License-Identifier: GPL-3.0-or-later
//! Live-region policy (ADR-0003 section 13, M8): which changes of a document become speech,
//! and how many. Pure over a published `WebDoc` plus a caller-supplied clock, so it is tested
//! without a browser and costs nothing on the key path: the document actor feeds it the nodes a
//! batch touched and polls it for due messages.
//!
//! * A *region* is a node with a `live` attribute other than `off`, or a live ARIA role
//!   (`alert`, `status`, `log`). The nearest region above a touched node owns the change.
//! * A change is measured on the mirror, not on raw event strings (LR-2): the lines of the
//!   region before and after, new lines for `additions`, the whole text for `atomic`, removed
//!   lines for `relevant` containing `removals`/`all`.
//! * A burst settles per region: 50 ms after the last touch, 200 ms after the first (LR-3).
//! * Text present when a region appears is not spoken, except an `alert` added after the page
//!   settled (LR-4); `busy` defers a region until it clears or 3 s pass (LR-5).
//! * Bounded: a token bucket per region (polite 1/s burst 3, assertive 2/s burst 3), 4/s per
//!   document, a ring of 8 recent texts per region (the same text within 10 s is dropped), and
//!   at most one "N updates in region" summary per 5 s. All state is capped (64 regions).

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_doc::web::{NodeFlags, NodeView, WebDoc};
use gorca_model::DocNodeId;

/// Regions tracked per document; further regions are ignored.
pub const MAX_REGIONS: usize = 64;
/// Touched nodes looked at per batch.
const MAX_TOUCHED: usize = 4096;
/// Hops from a touched node up to its region.
const REGION_HOPS: usize = 24;
/// A burst is spoken this long after its last touch...
const SETTLE: Duration = Duration::from_millis(50);
/// ...and at the latest this long after its first.
const SETTLE_MAX: Duration = Duration::from_millis(200);
/// `aria-busy` defers a region at most this long.
const BUSY_MAX: Duration = Duration::from_secs(3);
/// Regions that appear within this time of the first batch are part of the page, not news.
const LOAD_QUIET: Duration = Duration::from_millis(600);
/// A batch touching at least this many nodes is page construction, not an update.
const BULK_TOUCH: usize = 64;
/// The same text in the same region is not spoken twice within this time.
const DEDUPE_WINDOW: Duration = Duration::from_secs(10);
/// A summary of dropped updates is spoken at most this often.
const SUMMARY_EVERY: Duration = Duration::from_secs(5);
/// Lines kept per region snapshot (the newest).
const MAX_LINES: usize = 256;
/// Characters kept per line.
const MAX_LINE: usize = 1024;
/// An announcement is cut at this many characters (a page cannot make the reader read a book).
pub const MAX_ANNOUNCE: usize = 300;
/// Characters of a region read per snapshot (bounds the cost of one settle).
const MAX_SNAPSHOT: u32 = 16 * 1024;
/// Snapshots taken per `tick` over all regions (the rest wait for the next tick).
const MAX_SNAPSHOTS_PER_TICK: usize = 16;
/// Per-document rate (messages per second, burst).
const DOC_RATE: (f32, f32) = (4.0, 4.0);

/// One thing to say.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveMsg {
    pub text: Arc<str>,
    pub assertive: bool,
    /// The live-region root that produced this message, when it is about one region.
    pub region: Option<DocNodeId>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Politeness {
    Off,
    Polite,
    Assertive,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent ARIA flags of one region
pub(super) struct Props {
    politeness: Politeness,
    atomic: bool,
    removals: bool,
    busy: bool,
    alert: bool,
}

impl Props {
    /// The properties of a region root from the node's fused semantics (ADR-0022 section 8):
    /// `live.root` is a region root (an `aria-live`, or the implicit live roles alert, status and
    /// log), the `LIVE_OFF` flag is an explicit `aria-live=off` (or a timer, a marquee) that mutes
    /// the enclosing region, `BUSY` is `aria-busy`. `None` for an ordinary or a hidden node.
    pub(super) fn from_sem(e: &gorca_model::sem::SemEntry, hidden: bool) -> Option<Props> {
        use gorca_model::sem::{Relevant, SemFlags, SemRole};
        if hidden {
            return None;
        }
        let s = &e.sem;
        let busy = s.flags.contains(SemFlags::BUSY);
        if s.flags.contains(SemFlags::LIVE_OFF) {
            return Some(Props {
                politeness: Politeness::Off,
                atomic: false,
                removals: false,
                busy,
                alert: false,
            });
        }
        let l = s.live.filter(|l| l.root)?;
        Some(Props {
            politeness: match l.politeness {
                gorca_model::event::Politeness::Polite => Politeness::Polite,
                gorca_model::event::Politeness::Assertive => Politeness::Assertive,
            },
            atomic: l.atomic,
            removals: l.relevant.contains(Relevant::REMOVALS),
            busy,
            alert: s.role == SemRole::Alert,
        })
    }
}

/// The properties of the region root `v` is, from its fused entry; `None` for an ordinary node,
/// a hidden one, and a node with no entry.
pub(super) fn props_from_sem(v: &NodeView<'_>) -> Option<Props> {
    Props::from_sem(v.sem_ref()?, v.flags.contains(NodeFlags::HIDDEN))
}

/// The live properties of a node that is a region root; `None` for an ordinary node. They come
/// from the node's fused entry (ADR-0022 section 8).
pub(super) fn props_of(v: &NodeView<'_>) -> Option<Props> {
    props_from_sem(v)
}

/// The region that owns a change at `id`: the nearest ancestor-or-self that is a region root.
fn region_of(doc: &WebDoc, id: DocNodeId) -> Option<(DocNodeId, Props)> {
    let mut cur = id;
    for _ in 0..REGION_HOPS {
        let v = doc.node(cur)?;
        if let Some(p) = props_of(&v) {
            return Some((cur, p));
        }
        cur = doc.parent(cur)?;
    }
    None
}

/// The non-empty lines of a region's text, whitespace collapsed.
fn lines_of(doc: &WebDoc, id: DocNodeId) -> Vec<String> {
    let Some((a, b)) = doc.subtree_text_range(id) else {
        return Vec::new();
    };
    let text = crate::speakable::text_in(doc, a, b.min(a.saturating_add(MAX_SNAPSHOT)));
    let mut out: Vec<String> = text
        .split('\n')
        .map(|l| {
            l.replace('\u{FFFC}', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|l| !l.is_empty())
        .map(|mut l| {
            if let Some((ix, _)) = l.char_indices().nth(MAX_LINE) {
                l.truncate(ix);
            }
            l
        })
        .collect();
    if out.len() > MAX_LINES {
        out.drain(..out.len() - MAX_LINES);
    }
    out
}

/// What was added (or removed) between two snapshots of a region, as one text.
fn diff(old: &[String], new: &[String], props: Props) -> Option<String> {
    if old == new {
        return None;
    }
    if props.atomic {
        let text = new.join(" ");
        return (!text.is_empty()).then(|| cut(text));
    }
    let mut pool: HashMap<&str, usize> = HashMap::new();
    for l in old {
        *pool.entry(l.as_str()).or_default() += 1;
    }
    let mut added: Vec<&str> = Vec::new();
    for l in new {
        match pool.get_mut(l.as_str()) {
            Some(n) if *n > 0 => *n -= 1,
            _ => added.push(l.as_str()),
        }
    }
    // The leftovers of the pool are the removed lines.
    let mut gone: Vec<&str> = Vec::new();
    let mut left = pool;
    for l in old {
        if let Some(n) = left.get_mut(l.as_str())
            && *n > 0
        {
            *n -= 1;
            gone.push(l.as_str());
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if let ([one], [was]) = (added.as_slice(), gone.as_slice())
        && let Some(rest) = one.strip_prefix(*was)
        && !rest.trim_matches(|c: char| !c.is_alphanumeric()).is_empty()
    {
        // The same line grew at its end ("Saved" -> "Saved. Retrying"): say what is new.
        parts.push(
            rest.trim_start_matches(|c: char| !c.is_alphanumeric())
                .to_owned(),
        );
    } else {
        parts.extend(added.iter().map(|s| (*s).to_owned()));
    }
    if props.removals {
        parts.extend(gone.iter().map(|s| (*s).to_owned()));
    }
    let text = parts.join(" ");
    (!text.trim().is_empty()).then(|| cut(text))
}

/// Cut an announcement at [`MAX_ANNOUNCE`] characters.
fn cut(mut text: String) -> String {
    if let Some((ix, _)) = text.char_indices().nth(MAX_ANNOUNCE) {
        text.truncate(ix);
    }
    text
}

/// Case and spacing do not make a message new.
fn normalise(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut last_space = true;
    for c in text.chars().take(512) {
        if c.is_whitespace() {
            if !last_space {
                ' '.hash(&mut h);
            }
            last_space = true;
        } else {
            last_space = false;
            // Digits count: "Log entry 1" and "Log entry 2" are different news (ADR-0003 GM 5.3
            // folded them; a counter, a log or a score must not be swallowed).
            for l in c.to_lowercase() {
                l.hash(&mut h);
            }
        }
    }
    h.finish()
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f32,
    last: Instant,
    rate: f32,
    burst: f32,
}

impl Bucket {
    fn new(rate: f32, burst: f32, now: Instant) -> Self {
        Self {
            tokens: burst,
            last: now,
            rate,
            burst,
        }
    }

    fn take(&mut self, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f32();
        self.last = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
struct Region {
    base: Vec<String>,
    first_dirty: Option<Instant>,
    last_touch: Instant,
    ring: VecDeque<(u64, Instant)>,
    bucket: Option<Bucket>,
    dropped: u32,
}

impl Region {
    fn new(base: Vec<String>, now: Instant) -> Self {
        Self {
            base,
            first_dirty: None,
            last_touch: now,
            ring: VecDeque::new(),
            bucket: None,
            dropped: 0,
        }
    }

    fn seen(&mut self, key: u64, now: Instant) -> bool {
        while self
            .ring
            .front()
            .is_some_and(|(_, t)| now.saturating_duration_since(*t) > DEDUPE_WINDOW)
        {
            self.ring.pop_front();
        }
        if self.ring.iter().any(|(k, _)| *k == key) {
            return true;
        }
        if self.ring.len() >= 8 {
            self.ring.pop_front();
        }
        self.ring.push_back((key, now));
        false
    }
}

/// Per-document live-region state.
#[derive(Debug)]
pub struct LiveTracker {
    regions: HashMap<DocNodeId, Region>,
    started: Option<Instant>,
    /// The initial load is over (one quiet period passed after construction began): later bulk
    /// batches are SPA re-renders, which must not hide a newly shown alert (review M-3).
    loaded: bool,
    doc_bucket: Option<Bucket>,
    next_summary: Option<Instant>,
}

impl Default for LiveTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTracker {
    pub fn new() -> Self {
        Self {
            regions: HashMap::new(),
            started: None,
            loaded: false,
            doc_bucket: None,
            next_summary: None,
        }
    }

    /// Forget everything (the document went dormant or navigated): regions found later are
    /// part of the page, not news.
    pub fn reset(&mut self) {
        self.regions.clear();
        self.started = None;
        self.loaded = false;
    }

    /// A batch was published: mark the regions that own the touched nodes.
    pub fn on_batch(&mut self, doc: &WebDoc, touched: &[DocNodeId], now: Instant) {
        // The quiet period runs from the last bulk batch of the initial load (page
        // construction), not from the first. Once it has passed, the document is loaded for good:
        // a later bulk batch is a re-render and never restarts it, so an alert that appears in
        // the same update as a hundred other changes is still news (M-3).
        if !self.loaded
            && self
                .started
                .is_some_and(|s| now.saturating_duration_since(s) >= LOAD_QUIET)
        {
            self.loaded = true;
        }
        if !self.loaded && (touched.len() >= BULK_TOUCH || self.started.is_none()) {
            self.started = Some(now);
        }
        let quiet = !self.loaded;
        let mut seen: std::collections::HashSet<DocNodeId> = std::collections::HashSet::new();
        for id in touched.iter().take(MAX_TOUCHED) {
            // M-1: a change inside a secret field/subtree never drives a live region, and a
            // secret region root is never tracked or announced.
            if crate::speakable::secret(doc, *id) {
                continue;
            }
            let Some((root, props)) = region_of(doc, *id) else {
                continue;
            };
            if crate::speakable::secret(doc, root) || !seen.insert(root) {
                continue;
            }
            if let Some(r) = self.regions.get_mut(&root) {
                r.first_dirty.get_or_insert(now);
                r.last_touch = now;
            } else if self.regions.len() < MAX_REGIONS {
                // A new region: its present text is not news, except an alert after the load.
                let base = if props.alert && !quiet {
                    Vec::new()
                } else {
                    lines_of(doc, root)
                };
                let mut r = Region::new(base, now);
                if props.alert && !quiet {
                    r.first_dirty = Some(now);
                }
                self.regions.insert(root, r);
            }
        }
        // Regions that left the document stop costing anything.
        if self.regions.len() > MAX_REGIONS / 2 {
            self.regions.retain(|id, _| doc.is_attached(*id));
        }
    }

    /// When `tick` next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let due = self
            .regions
            .values()
            .filter_map(|r| {
                r.first_dirty
                    .map(|f| (r.last_touch + SETTLE).min(f + SETTLE_MAX))
            })
            .min();
        match (due, self.next_summary) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Messages that are due at `now`, in region order of appearance (assertive first).
    pub fn tick(&mut self, doc: &WebDoc, now: Instant) -> Vec<LiveMsg> {
        let mut out: Vec<LiveMsg> = Vec::new();
        let mut gone: Vec<DocNodeId> = Vec::new();
        let ids: Vec<DocNodeId> = self.regions.keys().copied().collect();
        let mut budget = MAX_SNAPSHOTS_PER_TICK;
        for id in ids {
            let Some(region) = self.regions.get_mut(&id) else {
                continue;
            };
            let Some(first) = region.first_dirty else {
                continue;
            };
            if now < (region.last_touch + SETTLE).min(first + SETTLE_MAX) {
                continue;
            }
            let Some(v) = doc.node(id).filter(|_| doc.is_attached(id)) else {
                gone.push(id);
                continue;
            };
            if crate::speakable::secret(doc, id) {
                region.base = lines_of(doc, id);
                region.first_dirty = None;
                continue;
            }
            let Some(props) = props_of(&v) else {
                // No longer a region (hidden, attribute removed): follow the text silently.
                region.base = lines_of(doc, id);
                region.first_dirty = None;
                continue;
            };
            if props.busy && now.saturating_duration_since(first) < BUSY_MAX {
                continue;
            }
            if budget == 0 {
                // Over the per-tick budget: stays dirty, settles on the next tick.
                continue;
            }
            budget -= 1;
            region.first_dirty = None;
            let lines = lines_of(doc, id);
            let text = diff(&region.base, &lines, props);
            region.base = lines;
            if props.politeness == Politeness::Off {
                continue;
            }
            let Some(text) = text else { continue };
            if region.seen(normalise(&text), now) {
                continue;
            }
            let assertive = props.politeness == Politeness::Assertive;
            let (rate, burst) = if assertive { (2.0, 3.0) } else { (1.0, 3.0) };
            let rb = region
                .bucket
                .get_or_insert_with(|| Bucket::new(rate, burst, now));
            let doc_ok = self
                .doc_bucket
                .get_or_insert_with(|| Bucket::new(DOC_RATE.0, DOC_RATE.1, now));
            if rb.take(now) && doc_ok.take(now) {
                out.push(LiveMsg {
                    text: Arc::from(text.as_str()),
                    assertive,
                    region: Some(id),
                });
            } else {
                region.dropped = region.dropped.saturating_add(1);
                self.next_summary.get_or_insert(now + SUMMARY_EVERY);
            }
        }
        for id in gone {
            self.regions.remove(&id);
        }
        if self.next_summary.is_some_and(|t| now >= t) {
            self.next_summary = None;
            let mut total = 0u32;
            let mut name: Option<String> = None;
            for (id, r) in &mut self.regions {
                if r.dropped > 0 {
                    total = total.saturating_add(r.dropped);
                    if name.is_none() && !crate::speakable::secret(doc, *id) {
                        name = doc
                            .node(*id)
                            .and_then(|v| v.name.map(str::to_owned))
                            .filter(|n| !n.is_empty());
                    }
                    r.dropped = 0;
                }
            }
            if total > 0 {
                let text = match name {
                    Some(n) => gorca_i18n::msg!(LiveUpdatesIn, total = total, name = n.as_str()),
                    None => gorca_i18n::msg!(LiveUpdates, total = total),
                };
                out.push(LiveMsg {
                    text: Arc::from(text.as_str()),
                    assertive: false,
                    region: None,
                });
            }
        }
        out.sort_by_key(|m| !m.assertive);
        out
    }
}

#[cfg(test)]
mod tests {
    use gorca_doc::web::{Cat, DocOp, NodeData, NodeSpec, SubtreeSpec};
    use gorca_model::sem::SemRole;

    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn polite() -> Props {
        Props {
            politeness: Politeness::Polite,
            atomic: false,
            removals: false,
            busy: false,
            alert: false,
        }
    }

    #[test]
    fn additions_are_the_new_lines_only() {
        let d = diff(&lines(&["a", "b"]), &lines(&["a", "b", "c"]), polite());
        assert_eq!(d.as_deref(), Some("c"));
        assert_eq!(diff(&lines(&["a"]), &lines(&["a"]), polite()), None);
        // A replaced line is new text.
        let d = diff(&lines(&["Saved at 1"]), &lines(&["Saved at 2"]), polite());
        assert_eq!(d.as_deref(), Some("Saved at 2"));
        // A grown line says its tail.
        let d = diff(&lines(&["Saved"]), &lines(&["Saved. Retrying"]), polite());
        assert_eq!(d.as_deref(), Some("Retrying"));
    }

    #[test]
    fn atomic_says_the_whole_region_and_removals_only_when_relevant() {
        let atomic = Props {
            atomic: true,
            ..polite()
        };
        let d = diff(
            &lines(&["Ticker: 1 points"]),
            &lines(&["Ticker: 2 points"]),
            atomic,
        );
        assert_eq!(d.as_deref(), Some("Ticker: 2 points"));
        assert_eq!(diff(&lines(&["gone"]), &lines(&[]), polite()), None);
        let rm = Props {
            removals: true,
            ..polite()
        };
        assert_eq!(
            diff(&lines(&["gone"]), &lines(&[]), rm).as_deref(),
            Some("gone")
        );
    }

    #[test]
    fn normalise_ignores_case_digits_and_spacing() {
        assert_eq!(normalise("Score  12"), normalise("score 12"));
        assert_ne!(normalise("score 12"), normalise("score 13"));
    }

    #[test]
    fn a_bucket_allows_a_burst_then_the_rate() {
        let t0 = Instant::now();
        let mut b = Bucket::new(1.0, 3.0, t0);
        assert!(b.take(t0) && b.take(t0) && b.take(t0));
        assert!(!b.take(t0));
        assert!(b.take(t0 + Duration::from_millis(1100)));
        assert!(!b.take(t0 + Duration::from_millis(1200)));
    }

    /// The node data of a region root: a fused entry whose live group is `politeness`
    /// (`"polite"`, `"assertive"`, or `"off"` for the explicit `aria-live=off` flag).
    fn region_data(politeness: &str, role: gorca_model::sem::SemRole) -> NodeData {
        use gorca_model::sem::{Group, Live, Relevant, SemEntry, SemFlags};
        let mut e = SemEntry::default();
        e.sem.role = role;
        match politeness {
            "off" => e.sem.flags |= SemFlags::LIVE_OFF,
            p => {
                e.sem.live = Some(Live {
                    politeness: if p == "assertive" {
                        gorca_model::event::Politeness::Assertive
                    } else {
                        gorca_model::event::Politeness::Polite
                    },
                    atomic: false,
                    relevant: Relevant::default(),
                    root: true,
                });
            }
        }
        e.known.set(Group::Live, true);
        e.known.set(Group::Flags, true);
        NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        }
    }

    fn page(text: &str, live: &str) -> (WebDoc, DocNodeId) {
        let mut d = WebDoc::new(1);
        let m = region_data(live, gorca_model::sem::SemRole::Generic);
        let region = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Generic)
                .flags(NodeFlags::BLOCK | NodeFlags::LIVE)
                .name("Flood region")
                .data(Arc::new(m)),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text(text),
            )],
        );
        let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![region]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(root),
            })
            .is_ok()
        );
        let r = d.first_of(Cat::LIVE_REGION).unwrap();
        (d, r)
    }

    fn set_text(d: &mut WebDoc, region: DocNodeId, text: &str) -> DocNodeId {
        let leaf = d.first_child(region).unwrap();
        assert!(
            d.apply(&DocOp::SetText {
                id: leaf,
                text: Some(Arc::from(text)),
            })
            .is_ok()
        );
        leaf
    }

    // Review M-3 regression: an alert inserted in a batch that also touches >= BULK_TOUCH other
    // nodes (an SPA re-render) is spoken, exactly like the same alert alone.
    fn alert_after_load(extra_touched: usize) -> usize {
        let t0 = Instant::now();
        let (d0, r) = page("idle", "polite");
        let mut d = d0;
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        let _ = t.tick(&d, t0 + Duration::from_millis(700));
        let later = t0 + Duration::from_secs(5);
        let alert = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Alert)
                .flags(NodeFlags::BLOCK)
                .data(Arc::new(region_data(
                    "assertive",
                    gorca_model::sem::SemRole::Alert,
                ))),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Payment failed"),
            )],
        );
        let root = d.root().unwrap();
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: Some(root),
                before: None,
                subtree: Arc::new(alert)
            })
            .is_ok()
        );
        let a = d.children(root).last().unwrap();
        let mut touched = vec![a];
        touched.extend(std::iter::repeat_n(root, extra_touched));
        t.on_batch(&d, &touched, later);
        let mut n = 0;
        for ms in [60u64, 250, 1000] {
            n += t.tick(&d, later + Duration::from_millis(ms)).len();
        }
        n
    }

    #[test]
    fn an_alert_in_a_bulk_rerender_is_not_lost() {
        assert_eq!(alert_after_load(0), 1, "alert alone");
        assert_eq!(alert_after_load(BULK_TOUCH - 1), 1, "alert + a re-render");
        assert_eq!(alert_after_load(500), 1, "alert + a large re-render");
    }

    #[test]
    fn a_change_after_the_load_is_spoken_once_the_burst_settles() {
        let t0 = Instant::now();
        let (mut d, r) = page("idle", "polite");
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        // present at load: silent
        assert!(t.tick(&d, t0 + Duration::from_millis(300)).is_empty());
        let later = t0 + Duration::from_secs(3);
        let leaf = set_text(&mut d, r, "Saved at step 1");
        t.on_batch(&d, &[leaf], later);
        assert!(
            t.tick(&d, later + Duration::from_millis(10)).is_empty(),
            "settling"
        );
        let m = t.tick(&d, later + Duration::from_millis(60));
        assert_eq!(m.len(), 1);
        assert_eq!(&*m[0].text, "Saved at step 1");
        assert!(!m[0].assertive);
        // the same text again within 10 s is dropped
        let leaf = set_text(&mut d, r, "x");
        t.on_batch(&d, &[leaf], later + Duration::from_secs(1));
        let _ = t.tick(&d, later + Duration::from_millis(1100));
        let leaf = set_text(&mut d, r, "Saved at step 1");
        t.on_batch(&d, &[leaf], later + Duration::from_secs(2));
        assert!(t.tick(&d, later + Duration::from_millis(2100)).is_empty());
    }

    #[test]
    fn a_hostile_flood_of_regions_and_long_text_stays_bounded() {
        let t0 = Instant::now();
        let (mut d, r) = page("idle", "polite");
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        let start = t0 + Duration::from_secs(3);
        let long = "word ".repeat(4_000);
        let mut spoken = 0usize;
        let mut worst = 0usize;
        // 3 000 batches in 9 simulated seconds, each touching the region, with a huge text.
        for i in 0..3_000u32 {
            let now = start + Duration::from_micros(u64::from(i) * 3000);
            let leaf = set_text(&mut d, r, &format!("{i} {long}"));
            t.on_batch(&d, &[leaf], now);
            while let Some(due) = t.next_deadline().filter(|due| *due <= now) {
                for m in t.tick(&d, due) {
                    spoken += 1;
                    worst = worst.max(m.text.chars().count());
                }
            }
        }
        assert!(worst <= MAX_ANNOUNCE, "announcement of {worst} chars");
        // polite 1/s burst 3 over 10 s, plus summaries, far below the 3 000 updates
        assert!(spoken <= 20, "spoken {spoken}");
        assert!(t.regions.len() <= MAX_REGIONS);
    }

    #[test]
    fn a_flood_is_bounded_and_summarised() {
        let t0 = Instant::now();
        let (mut d, r) = page("idle", "polite");
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        let start = t0 + Duration::from_secs(3);
        let mut spoken = 0;
        let mut summaries = 0;
        for i in 0..200u32 {
            let now = start + Duration::from_millis(u64::from(i) * 5);
            let leaf = set_text(&mut d, r, &format!("Flood update {}", i * 7));
            t.on_batch(&d, &[leaf], now);
            // poll like the actor's timer: at the deadline
            while let Some(due) = t.next_deadline().filter(|due| *due <= now) {
                for m in t.tick(&d, due) {
                    if m.text.contains("updates in") {
                        summaries += 1;
                    } else {
                        spoken += 1;
                    }
                }
            }
        }
        for step in 0..60u64 {
            let now = start + Duration::from_millis(1000 + step * 100);
            for m in t.tick(&d, now) {
                if m.text.contains("updates in") {
                    summaries += 1;
                } else {
                    spoken += 1;
                }
            }
        }
        assert!(spoken <= 8, "spoken {spoken}");
        assert!(spoken >= 1);
        assert!(summaries <= 2, "summaries {summaries}");
    }

    // ---- the properties come from the fused entry --------------------------------------------

    /// A one-node document whose root carries `data`.
    fn one_node(data: NodeData, flags: NodeFlags) -> (WebDoc, DocNodeId) {
        let node = SubtreeSpec::leaf(
            NodeSpec::new(SemRole::Generic)
                .flags(flags)
                .data(Arc::new(data)),
        );
        let mut d = WebDoc::new(1);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(node),
            })
            .is_ok()
        );
        let r = d.root().unwrap();
        (d, r)
    }

    #[test]
    fn a_region_root_reads_its_politeness_from_the_entry() {
        use gorca_model::sem::SemRole;
        let (d, r) = one_node(region_data("polite", SemRole::Generic), NodeFlags::BLOCK);
        let (_, p) = region_of(&d, r).unwrap();
        assert_eq!(p.politeness, Politeness::Polite);
        assert!(!p.alert);
        let (d, r) = one_node(region_data("assertive", SemRole::Alert), NodeFlags::BLOCK);
        let (_, p) = region_of(&d, r).unwrap();
        assert_eq!((p.politeness, p.alert), (Politeness::Assertive, true));
        // `off` is a region root for the tracker: it mutes the enclosing region.
        let (d, r) = one_node(region_data("off", SemRole::Generic), NodeFlags::BLOCK);
        assert_eq!(
            region_of(&d, r).map(|(_, p)| p.politeness),
            Some(Politeness::Off)
        );
    }

    #[test]
    fn a_node_without_a_live_group_or_an_entry_is_no_region() {
        let (d, r) = one_node(NodeData::default(), NodeFlags::BLOCK);
        assert!(region_of(&d, r).is_none());
        let plain = NodeData {
            sem: Some(Arc::new(gorca_model::sem::SemEntry::default())),
            ..NodeData::default()
        };
        let (d, r) = one_node(plain, NodeFlags::BLOCK);
        assert!(region_of(&d, r).is_none());
    }

    #[test]
    fn a_hidden_region_is_no_region_and_busy_is_read_from_the_flags() {
        use gorca_model::sem::{SemFlags, SemRole};
        let (d, r) = one_node(
            region_data("polite", SemRole::Generic),
            NodeFlags::BLOCK | NodeFlags::HIDDEN,
        );
        assert!(region_of(&d, r).is_none());
        let mut data = region_data("polite", SemRole::Generic);
        let mut e = (**data.sem.as_ref().unwrap()).clone();
        e.sem.flags |= SemFlags::BUSY;
        data.sem = Some(Arc::new(e));
        let (d, r) = one_node(data, NodeFlags::BLOCK);
        assert!(region_of(&d, r).unwrap().1.busy);
    }

    #[test]
    fn a_secret_field_never_drives_a_live_region_or_leaks_its_text() {
        let mut d = WebDoc::new(1);
        let m = region_data("polite", SemRole::Generic);
        let region = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Generic)
                .flags(NodeFlags::BLOCK | NodeFlags::LIVE)
                .data(Arc::new(m)),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::PasswordBox).text("old"),
            )],
        );
        let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![region]);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(root),
            })
            .is_ok()
        );
        let r = d.first_of(Cat::LIVE_REGION).unwrap();
        let pw = d.first_child(r).unwrap();
        assert!(
            d.apply(&DocOp::SetText {
                id: pw,
                text: Some(Arc::from("SUPERSECRET-PW")),
            })
            .is_ok()
        );
        let t0 = Instant::now();
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        assert!(t.tick(&d, t0 + Duration::from_millis(300)).is_empty());
        let later = t0 + Duration::from_secs(5);
        t.on_batch(&d, &[pw], later);
        assert_eq!(t.next_deadline(), None);
        for step in 0..50u64 {
            for m in t.tick(&d, later + Duration::from_millis(step * 100)) {
                assert!(!m.text.contains("SUPERSECRET-PW"));
            }
        }
        assert!(t.regions.values().all(|r| r.first_dirty.is_none()));
    }

    #[test]
    fn a_secret_region_root_is_never_tracked() {
        use gorca_model::sem::SemFlags;
        let mut data = region_data("assertive", SemRole::PasswordBox);
        let mut e = (**data.sem.as_ref().unwrap()).clone();
        e.sem.flags |= SemFlags::SECRET;
        data.sem = Some(Arc::new(e));
        let region = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox)
                .flags(NodeFlags::BLOCK | NodeFlags::LIVE)
                .data(Arc::new(data)),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("SUPERSECRET-PW"),
            )],
        );
        let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![region]);
        let mut d = WebDoc::new(1);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(root),
            })
            .is_ok()
        );
        let r = d.root().and_then(|root| d.first_child(root)).unwrap();
        let t0 = Instant::now();
        let mut t = LiveTracker::new();
        t.on_batch(&d, &[r], t0);
        assert!(t.regions.is_empty());
        assert!(t.tick(&d, t0 + Duration::from_secs(5)).is_empty());
    }
}
