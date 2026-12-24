// SPDX-License-Identifier: GPL-3.0-or-later
//! Runtime store of plugin navigation hints and annotations (ADR-0039 §3.7, 0.8.1b/0.9c).
//!
//! Hints are advisory S4 evidence: they never fuse into observed names/descriptions/flags and
//! they never trigger automatic speech. The explicit elements chooser reads them with source
//! attribution and hedging. The store is keyed by document source node id and replaced per
//! `(node, group, source)` so a stale derivation retract cannot remove a newer claim of another
//! source, while revocation/mask clears everything the masked source contributed.

use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use gorca_layer::AugmentationGroup;
use gorca_model::SrcNodeId;
use gorca_model::sem::TrustTier;

/// Advisory hint/annotation kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum HintGroup {
    /// `nav.quicknav_hint` evidence.
    NavQuicknavHint,
    /// `nav.landmark_hint` evidence.
    NavLandmarkHint,
    /// `content.description_annotation`.
    DescriptionAnnotation,
    /// `content.image_alt_annotation`.
    ImageAltAnnotation,
}

impl HintGroup {
    /// Decode from a wire group code; only the four augmentation groups are recognized.
    #[must_use]
    pub fn from_code(code: u16) -> Option<Self> {
        let group = AugmentationGroup::from_wire_code(code)?;
        Some(match group {
            AugmentationGroup::NavQuicknavHint => HintGroup::NavQuicknavHint,
            AugmentationGroup::NavLandmarkHint => HintGroup::NavLandmarkHint,
            AugmentationGroup::ContentDescriptionAnnotation => HintGroup::DescriptionAnnotation,
            AugmentationGroup::ContentImageAltAnnotation => HintGroup::ImageAltAnnotation,
        })
    }

    /// Wire group code.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            HintGroup::NavQuicknavHint => 0x8007,
            HintGroup::NavLandmarkHint => 0x8008,
            HintGroup::DescriptionAnnotation => 24,
            HintGroup::ImageAltAnnotation => 25,
        }
    }

    /// Whether this is a navigation hint (else an annotation text).
    #[must_use]
    pub const fn is_nav(self) -> bool {
        matches!(
            self,
            HintGroup::NavQuicknavHint | HintGroup::NavLandmarkHint
        )
    }
}

/// Validated navigation-hint payload.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct NavHint {
    /// Quick-nav class code (bit index of the document category).
    pub class_code: u16,
    /// Priority in per-mille (`0..=1000`).
    pub priority_milli: u16,
    /// Confidence in per-mille (`0..=1000`).
    pub confidence_milli: u16,
}

/// Hint value: navigation evidence or annotation text.
#[derive(Clone, Eq, PartialEq, Hash)]
pub enum HintValue {
    /// Navigation hint.
    Nav(NavHint),
    /// Explicitly attributed annotation text (never auto-spoken, never fused).
    Text(Arc<str>),
}

impl std::fmt::Debug for HintValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HintValue::Nav(n) => f.debug_struct("Nav").field("hint", n).finish(),
            HintValue::Text(t) => f
                .debug_struct("Text")
                .field("chars", &t.chars().count())
                .finish(),
        }
    }
}

/// One stored hint with provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HintEntry {
    /// Hint group.
    pub group: HintGroup,
    /// Value.
    pub value: HintValue,
    /// Stable source/plugin name.
    pub source: Arc<str>,
    /// Trust tier of the source.
    pub tier: TrustTier,
    /// Confidence per-mille.
    pub p_milli: u16,
    /// True when the hint must be hedged/unverified in speech/display (T3 or low confidence).
    pub hedged: bool,
}

impl HintEntry {
    fn key(&self) -> (HintGroup, Arc<str>) {
        (self.group, Arc::clone(&self.source))
    }
}

/// Lock-free snapshot store of hints. Reads clone an immutable map snapshot.
#[derive(Debug, Default)]
pub struct PluginHints {
    by_node: ArcSwap<BTreeMap<SrcNodeId, Arc<[HintEntry]>>>,
}

impl PluginHints {
    /// Empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the store has no hints.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_node.load().is_empty()
    }

    /// Hints of one node in deterministic order (group, source name).
    #[must_use]
    pub fn lookup(&self, node: SrcNodeId) -> Arc<[HintEntry]> {
        self.by_node
            .load()
            .get(&node)
            .cloned()
            .unwrap_or_else(|| Arc::from(Vec::new()))
    }

    /// Every `(node, hints)` pair in ascending node order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<(SrcNodeId, Arc<[HintEntry]>)> {
        self.by_node
            .load()
            .iter()
            .map(|(n, h)| (*n, Arc::clone(h)))
            .collect()
    }

    /// Set/replace the hint of `(node, group, source)`.
    #[allow(clippy::needless_pass_by_value)]
    pub fn set(&self, node: SrcNodeId, entry: HintEntry) {
        self.by_node.rcu(|cur| {
            let mut next = BTreeMap::clone(cur);
            let mut list: Vec<HintEntry> = next
                .get(&node)
                .map(|h| h.iter().cloned().collect())
                .unwrap_or_default();
            let key = entry.key();
            list.retain(|h| h.key() != key);
            list.push(entry.clone());
            list.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.source.cmp(&b.source)));
            next.insert(node, Arc::from(list));
            next
        });
    }

    /// Retract one `(node, group, source)` hint.
    pub fn retract(&self, node: SrcNodeId, group: HintGroup, source: &str) {
        self.by_node.rcu(|cur| {
            let Some(existing) = cur.get(&node) else {
                return BTreeMap::clone(cur);
            };
            let kept: Vec<HintEntry> = existing
                .iter()
                .filter(|h| !(h.group == group && h.source.as_ref() == source))
                .cloned()
                .collect();
            if kept.len() == existing.len() {
                return BTreeMap::clone(cur);
            }
            let mut next = BTreeMap::clone(cur);
            if kept.is_empty() {
                next.remove(&node);
            } else {
                next.insert(node, Arc::from(kept));
            }
            next
        });
    }

    /// Remove every hint of one node (the node left the document or was released).
    pub fn clear_node(&self, node: SrcNodeId) {
        self.by_node.rcu(|cur| {
            if !cur.contains_key(&node) {
                return BTreeMap::clone(cur);
            }
            let mut next = BTreeMap::clone(cur);
            next.remove(&node);
            next
        });
    }

    /// Remove every hint contributed by one source (mask/quarantine/revocation).
    pub fn clear_source(&self, source: &str) {
        self.by_node.rcu(|cur| {
            let mut next = BTreeMap::new();
            for (&node, hints) in cur.iter() {
                let kept: Vec<HintEntry> = hints
                    .iter()
                    .filter(|h| h.source.as_ref() != source)
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    next.insert(node, Arc::from(kept));
                }
            }
            next
        });
    }

    /// Remove all hints (scope close).
    pub fn clear(&self) {
        self.by_node.store(Arc::new(BTreeMap::new()));
    }

    /// Best navigation hint for `node` and group: unhedged first, then priority, confidence,
    /// source name; ties are deterministic.
    #[must_use]
    pub fn best_nav(&self, node: SrcNodeId, group: HintGroup) -> Option<HintEntry> {
        let hints = self.lookup(node);
        hints
            .iter()
            .filter(|h| h.group == group)
            .max_by(|a, b| {
                let a_nav = match &a.value {
                    HintValue::Nav(n) => Some(*n),
                    HintValue::Text(_) => None,
                };
                let b_nav = match &b.value {
                    HintValue::Nav(n) => Some(*n),
                    HintValue::Text(_) => None,
                };
                match (a_nav, b_nav) {
                    (Some(x), Some(y)) => (!a.hedged)
                        .cmp(&(!b.hedged))
                        .then_with(|| x.priority_milli.cmp(&y.priority_milli))
                        .then_with(|| x.confidence_milli.cmp(&y.confidence_milli))
                        .then_with(|| b.source.cmp(&a.source)),
                    _ => std::cmp::Ordering::Equal,
                }
            })
            .cloned()
    }

    /// Annotation text for `node` and group, choosing the best provenance deterministically
    /// (unhedged, highest confidence, source name ascending).
    #[must_use]
    pub fn annotation(&self, node: SrcNodeId, group: HintGroup) -> Option<HintEntry> {
        let hints = self.lookup(node);
        hints
            .iter()
            .filter(|h| h.group == group && matches!(h.value, HintValue::Text(_)))
            .max_by(|a, b| {
                (!a.hedged)
                    .cmp(&(!b.hedged))
                    .then_with(|| a.p_milli.cmp(&b.p_milli))
                    .then_with(|| b.source.cmp(&a.source))
            })
            .cloned()
    }
}

/// Parse a wire payload string for `nav.quicknav_hint`/`nav.landmark_hint` (JSON
/// `{"class_code":N,"priority_milli":N,"confidence_milli":N}`). Validates milli bounds.
/// Unknown, duplicate or missing fields fail closed.
#[must_use]
pub fn parse_nav_hint(text: &str) -> Option<NavHint> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    skip_ws(bytes, &mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;
    let mut class_code = None;
    let mut priority_milli = None;
    let mut confidence_milli = None;
    loop {
        skip_ws(bytes, &mut pos);
        if bytes.get(pos) == Some(&b'}') {
            pos += 1;
            break;
        }
        let key = parse_json_string(bytes, &mut pos)?;
        skip_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        skip_ws(bytes, &mut pos);
        let value = parse_u16(bytes, &mut pos)?;
        match key.as_str() {
            "class_code" if class_code.is_none() => class_code = Some(value),
            "priority_milli" if priority_milli.is_none() => priority_milli = Some(value),
            "confidence_milli" if confidence_milli.is_none() => confidence_milli = Some(value),
            _ => return None,
        }
        skip_ws(bytes, &mut pos);
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            Some(b'}') => {
                pos += 1;
                break;
            }
            _ => return None,
        }
    }
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return None;
    }
    let hint = NavHint {
        class_code: class_code?,
        priority_milli: priority_milli?,
        confidence_milli: confidence_milli?,
    };
    if hint.priority_milli > 1000 || hint.confidence_milli > 1000 {
        return None;
    }
    Some(hint)
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while matches!(bytes.get(*pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        *pos += 1;
    }
}

fn parse_json_string(bytes: &[u8], pos: &mut usize) -> Option<String> {
    if bytes.get(*pos) != Some(&b'"') {
        return None;
    }
    *pos += 1;
    let mut out = String::new();
    loop {
        match bytes.get(*pos) {
            Some(b'"') => {
                *pos += 1;
                return Some(out);
            }
            Some(b'\\') => {
                *pos += 1;
                match bytes.get(*pos) {
                    Some(b'"') => out.push('"'),
                    Some(b'\\') => out.push('\\'),
                    _ => return None,
                }
                *pos += 1;
            }
            Some(&b) if b.is_ascii() && b >= 0x20 => {
                out.push(char::from(b));
                *pos += 1;
            }
            _ => return None,
        }
    }
}

fn parse_u16(bytes: &[u8], pos: &mut usize) -> Option<u16> {
    let start = *pos;
    let mut value: u32 = 0;
    while let Some(&b) = bytes.get(*pos) {
        if !b.is_ascii_digit() {
            break;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    u16::try_from(value).ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn entry(
        group: HintGroup,
        source: &str,
        value: HintValue,
        hedged: bool,
        p_milli: u16,
    ) -> HintEntry {
        HintEntry {
            group,
            value,
            source: Arc::from(source),
            tier: if hedged {
                TrustTier::T3Untrusted
            } else {
                TrustTier::T2FirstParty
            },
            p_milli,
            hedged,
        }
    }

    #[test]
    fn nav_payload_parses_strictly_and_validates_milli_bounds() {
        let ok = parse_nav_hint(
            r#" { "class_code" : 4, "priority_milli" : 500, "confidence_milli" : 950 } "#,
        );
        assert_eq!(
            ok,
            Some(NavHint {
                class_code: 4,
                priority_milli: 500,
                confidence_milli: 950,
            })
        );
        assert!(parse_nav_hint("not json").is_none());
        assert!(parse_nav_hint(r#"{"class_code":4,"priority_milli":500}"#).is_none());
        assert!(
            parse_nav_hint(r#"{"class_code":4,"priority_milli":500,"confidence_milli":950,"x":1}"#)
                .is_none()
        );
        assert!(
            parse_nav_hint(r#"{"class_code":4,"priority_milli":1001,"confidence_milli":950}"#)
                .is_none()
        );
        assert!(
            parse_nav_hint(r#"{"class_code":4,"priority_milli":500,"confidence_milli":1001}"#)
                .is_none()
        );
        assert!(
            parse_nav_hint(
                r#"{"class_code":4,"priority_milli":500,"confidence_milli":951} trailing"#
            )
            .is_none()
        );
    }

    #[test]
    fn store_replaces_per_source_and_prefers_unhedged_then_confidence() {
        let store = PluginHints::new();
        let node = SrcNodeId(3);
        store.set(
            node,
            entry(
                HintGroup::NavQuicknavHint,
                "p0",
                HintValue::Nav(NavHint {
                    class_code: 1,
                    priority_milli: 500,
                    confidence_milli: 950,
                }),
                false,
                850,
            ),
        );
        store.set(
            node,
            entry(
                HintGroup::NavQuicknavHint,
                "p1",
                HintValue::Nav(NavHint {
                    class_code: 2,
                    priority_milli: 900,
                    confidence_milli: 990,
                }),
                true,
                500,
            ),
        );
        let best = store.best_nav(node, HintGroup::NavQuicknavHint).unwrap();
        assert_eq!(&*best.source, "p0", "unhedged wins even at lower priority");
        // Replacing the same (node, group, source) keeps one row.
        store.set(
            node,
            entry(
                HintGroup::NavQuicknavHint,
                "p0",
                HintValue::Nav(NavHint {
                    class_code: 4,
                    priority_milli: 700,
                    confidence_milli: 980,
                }),
                false,
                850,
            ),
        );
        assert_eq!(store.lookup(node).len(), 2);
        let best = store.best_nav(node, HintGroup::NavQuicknavHint).unwrap();
        assert_eq!(
            best.value,
            HintValue::Nav(NavHint {
                class_code: 4,
                priority_milli: 700,
                confidence_milli: 980,
            })
        );
        // Retract one source; clear_source removes the rest without touching others.
        store.retract(node, HintGroup::NavQuicknavHint, "p0");
        assert_eq!(store.lookup(node).len(), 1);
        store.set(
            SrcNodeId(4),
            entry(
                HintGroup::DescriptionAnnotation,
                "p1",
                HintValue::Text(Arc::from("a")),
                true,
                500,
            ),
        );
        store.clear_source("p1");
        assert!(store.is_empty());
        // A released node drops its hints immediately (freshness on DOM removal/reset).
        store.set(
            SrcNodeId(5),
            entry(
                HintGroup::DescriptionAnnotation,
                "p0",
                HintValue::Text(Arc::from("node")),
                true,
                500,
            ),
        );
        assert!(!store.lookup(SrcNodeId(5)).is_empty());
        store.clear_node(SrcNodeId(5));
        assert!(store.is_empty());
        store.clear_node(SrcNodeId(5));
        // Debug never renders annotation text.
        store.set(
            node,
            entry(
                HintGroup::DescriptionAnnotation,
                "p0",
                HintValue::Text(Arc::from("secret-canary")),
                true,
                500,
            ),
        );
        assert!(!format!("{:?}", store.lookup(node)).contains("secret-canary"));
        store.clear();
        assert!(store.is_empty());
    }
}
