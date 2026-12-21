// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille presentations, regions, route maps and catalog key conventions (ADR-0009 section 3.1).

use std::fmt;
use std::ops::Range;
use std::str::FromStr;
use std::sync::Arc;

use gorca_model::{DocId, Epoch, NodeKey};
use smallvec::SmallVec;

use crate::config::BrailleVerbosity;

/// Maximum regions in one presentation (ADR-0009 section 4.2).
pub const MAX_REGIONS: usize = 8;
/// Maximum scalars in one region text.
pub const MAX_REGION_SCALARS: usize = 4096;
/// Maximum scalars across one presentation.
pub const MAX_PRESENT_SCALARS: usize = 8192;
/// Maximum route spans per region (ADR-0009 section 8.7).
pub const MAX_ROUTE_SPANS: usize = 64;

/// Catalog key prefix of braille abbreviations (`br-<base-key>`).
pub const ABBREV_KEY_PREFIX: &str = "br-";
/// Catalog key of the localized secret marker (`braille-hidden`).
pub const HIDDEN_KEY: &str = "braille-hidden";
/// Catalog key of the unbound braille key notice.
pub const UNBOUND_KEY: &str = "braille-key-unbound";

/// Presentation identifier, monotonic per Reader.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PresentId(pub u64);

impl PresentId {
    /// The next presentation id.
    #[must_use]
    pub const fn next(self) -> PresentId {
        PresentId(self.0.wrapping_add(1))
    }
}

impl fmt::Display for PresentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p{}", self.0)
    }
}

/// What produced a braille presentation.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PresentKind {
    /// Focus / focus-ancestor / window presentation.
    Focus,
    /// Change presentation of the focused node.
    Change,
    /// Review line, zone or object presentation.
    Review,
    /// Browse line or quick-nav item presentation.
    Browse,
    /// Chooser list presentation.
    Chooser,
    /// Prompt presentation.
    Prompt,
    /// Info / where-am-I presentation.
    Info,
    /// Notice or confirmation flash presentation.
    Notice,
}

impl PresentKind {
    /// Stable wire code (append-only within protocol 1).
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            PresentKind::Focus => 0,
            PresentKind::Change => 1,
            PresentKind::Review => 2,
            PresentKind::Browse => 3,
            PresentKind::Chooser => 4,
            PresentKind::Prompt => 5,
            PresentKind::Info => 6,
            PresentKind::Notice => 7,
        }
    }

    /// Decode a wire code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<PresentKind> {
        match code {
            0 => Some(PresentKind::Focus),
            1 => Some(PresentKind::Change),
            2 => Some(PresentKind::Review),
            3 => Some(PresentKind::Browse),
            4 => Some(PresentKind::Chooser),
            5 => Some(PresentKind::Prompt),
            6 => Some(PresentKind::Info),
            7 => Some(PresentKind::Notice),
            _ => None,
        }
    }
}

/// A normalised BCP-47-style language tag (`en`, `ru`, `en-us`).
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct LangTag(Arc<str>);

impl LangTag {
    /// Parse and normalise a tag; `None` for an empty, malformed or too-long tag.
    #[must_use]
    pub fn parse(tag: &str) -> Option<LangTag> {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.len() > 35 {
            return None;
        }
        let ok = trimmed.split(['-', '_']).all(|sub| {
            (1..=8).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphanumeric())
        });
        if !ok {
            return None;
        }
        Some(LangTag(Arc::from(
            trimmed.replace('_', "-").to_ascii_lowercase(),
        )))
    }

    /// Parse a tag, falling back to [`LangTag::default`] (`en`) for unknown/malformed input.
    #[must_use]
    pub fn from_tag(tag: &str) -> LangTag {
        LangTag::parse(tag).unwrap_or_default()
    }

    /// The normalised tag string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The primary language subtag (before the first `-`).
    #[must_use]
    pub fn primary(&self) -> &str {
        self.0.split('-').next().unwrap_or("")
    }
}

impl Default for LangTag {
    fn default() -> Self {
        LangTag(Arc::from("en"))
    }
}

impl fmt::Display for LangTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for LangTag {
    type Err = LangTagError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        LangTag::parse(s).ok_or_else(|| LangTagError {
            value: s.to_owned(),
        })
    }
}

/// A malformed language tag.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid language tag {value:?}")]
pub struct LangTagError {
    /// The rejected value.
    pub value: String,
}

/// Translation style hint of a region (ADR-0009 section 5.1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum StyleHint {
    /// Policy decides from source kind and `computer_braille`.
    #[default]
    Auto,
    /// Force a literary table.
    Literary,
    /// Force a computer table (6-dot fallback applies).
    Computer,
}

impl StyleHint {
    /// Stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            StyleHint::Auto => 0,
            StyleHint::Literary => 1,
            StyleHint::Computer => 2,
        }
    }

    /// Decode a wire code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<StyleHint> {
        match code {
            0 => Some(StyleHint::Auto),
            1 => Some(StyleHint::Literary),
            2 => Some(StyleHint::Computer),
            _ => None,
        }
    }
}

/// How a region joins the region before it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Join {
    /// Insert one blank separator cell.
    #[default]
    Space,
    /// Concatenate with no separator.
    None,
}

impl Join {
    /// Stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Join::Space => 0,
            Join::None => 1,
        }
    }

    /// Decode a wire code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Join> {
        match code {
            0 => Some(Join::Space),
            1 => Some(Join::None),
            _ => None,
        }
    }
}

/// A scalar offset inside a region of a presentation.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Anchor {
    /// Region index in `BraillePresentation::regions`.
    pub region: u8,
    /// Scalar offset in that region's text.
    pub offset: u32,
}

/// A scalar range `[start, end)` inside a region.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Selection {
    /// Region index.
    pub region: u8,
    /// Start scalar offset (inclusive).
    pub start: u32,
    /// End scalar offset (exclusive).
    pub end: u32,
}

/// Where a routed source range leads (ADR-0009 section 3.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RouteDest {
    /// Not routable.
    None,
    /// Destination offset = `base + (scalar - src.start)` in `node`'s flat text (caret).
    Linear {
        /// Target node.
        node: NodeKey,
    },
    /// Destination flat offset = `base + (scalar - src.start)` in `doc`.
    Browse {
        /// Target document.
        doc: DocId,
    },
    /// Destination scalar offset in review line `line`.
    ReviewLine {
        /// Review line index.
        line: u32,
    },
    /// Whole span routes to one `(node, offset)`.
    Fixed {
        /// Target node.
        node: NodeKey,
        /// Fixed offset.
        offset: u32,
    },
}

/// One source-scalar range and its routing destination.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct RouteSpan {
    /// Source scalar range in the region text.
    pub src: Range<u32>,
    /// Routing target.
    pub dest: RouteDest,
    /// Destination base offset.
    pub base: u32,
}

impl RouteSpan {
    /// Resolve a source scalar inside this span to a [`CellRoute`].
    #[must_use]
    pub fn route_at(&self, scalar: u32) -> CellRoute {
        let delta = scalar.saturating_sub(self.src.start);
        match self.dest {
            RouteDest::None => CellRoute::None,
            RouteDest::Linear { node } => CellRoute::Caret {
                node,
                offset: self.base.saturating_add(delta),
            },
            RouteDest::Browse { doc } => CellRoute::Browse {
                doc,
                offset: self.base.saturating_add(delta),
            },
            RouteDest::ReviewLine { line } => CellRoute::Review {
                line,
                offset: self.base.saturating_add(delta),
            },
            RouteDest::Fixed { node, offset } => CellRoute::Fixed { node, offset },
        }
    }
}

/// A region's routing map (bounded spans, first matching span wins).
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RouteMap {
    spans: SmallVec<[RouteSpan; 8]>,
}

impl RouteMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> RouteMap {
        RouteMap::default()
    }

    /// Append a span; returns false when the 64-span bound is reached.
    pub fn push(&mut self, span: RouteSpan) -> bool {
        if self.spans.len() >= MAX_ROUTE_SPANS {
            return false;
        }
        self.spans.push(span);
        true
    }

    /// Convenience: a linear caret span.
    pub fn push_linear(&mut self, src: Range<u32>, node: NodeKey, base: u32) -> bool {
        self.push(RouteSpan {
            src,
            dest: RouteDest::Linear { node },
            base,
        })
    }

    /// Convenience: a browse span.
    pub fn push_browse(&mut self, src: Range<u32>, doc: DocId, base: u32) -> bool {
        self.push(RouteSpan {
            src,
            dest: RouteDest::Browse { doc },
            base,
        })
    }

    /// Convenience: a review-line span.
    pub fn push_review_line(&mut self, src: Range<u32>, line: u32, base: u32) -> bool {
        self.push(RouteSpan {
            src,
            dest: RouteDest::ReviewLine { line },
            base,
        })
    }

    /// Convenience: a fixed span.
    pub fn push_fixed(&mut self, src: Range<u32>, node: NodeKey, offset: u32) -> bool {
        self.push(RouteSpan {
            src,
            dest: RouteDest::Fixed { node, offset },
            base: 0,
        })
    }

    /// The stored spans.
    #[must_use]
    pub fn spans(&self) -> &[RouteSpan] {
        &self.spans
    }

    /// True when no span exists.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Resolve a source scalar to its routing target (first matching span).
    #[must_use]
    pub fn resolve(&self, scalar: u32) -> CellRoute {
        for span in &self.spans {
            if span.src.start <= scalar && scalar < span.src.end {
                return span.route_at(scalar);
            }
        }
        CellRoute::None
    }

    /// Drop spans outside `0..scalar_len` and clamp partial spans (after truncation).
    pub fn clip(&mut self, scalar_len: u32) {
        self.spans.retain_mut(|span| {
            if span.src.start >= scalar_len {
                return false;
            }
            if span.src.end > scalar_len {
                span.src.end = scalar_len;
            }
            span.src.start < span.src.end
        });
    }
}

/// A resolved positional hit for one display cell (ADR-0009 section 6.4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CellRoute {
    /// Nothing to route to (padding, status cell, withheld, unmapped or stale).
    None,
    /// Move the caret to `node` at flat-text scalar offset `offset`.
    Caret {
        /// Target node.
        node: NodeKey,
        /// Flat-text scalar offset.
        offset: u32,
    },
    /// Move the review cursor to `line` at scalar offset `offset`.
    Review {
        /// Review line.
        line: u32,
        /// Scalar offset in the line.
        offset: u32,
    },
    /// Move the browse cursor to `doc` at flat offset `offset`.
    Browse {
        /// Target document.
        doc: DocId,
        /// Flat-text offset.
        offset: u32,
    },
    /// Activate/move to a fixed `(node, offset)` target.
    Fixed {
        /// Target node.
        node: NodeKey,
        /// Fixed offset.
        offset: u32,
    },
}

/// One region of a braille presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Region {
    /// Redacted rendered text in source scalars.
    pub text: Arc<str>,
    /// Content language; `None` = the presentation's UI language.
    pub lang: Option<LangTag>,
    /// Table style hint.
    pub style: StyleHint,
    /// How this region joins the previous one.
    pub join: Join,
    /// Routing spans into the source.
    pub route: RouteMap,
}

impl Region {
    /// A region with default language, `StyleHint::Auto`, `Join::Space` and no routes.
    #[must_use]
    pub fn new(text: impl Into<Arc<str>>) -> Region {
        Region {
            text: text.into(),
            lang: None,
            style: StyleHint::Auto,
            join: Join::Space,
            route: RouteMap::new(),
        }
    }

    /// A secret-marker region: the caller-supplied localized marker, no routes.
    ///
    /// Secret fields and withheld presentations use this constructor so no source text,
    /// span or route can be attached by mistake.
    #[must_use]
    pub fn hidden(marker: impl Into<Arc<str>>, lang: Option<LangTag>) -> Region {
        Region {
            text: marker.into(),
            lang,
            style: StyleHint::Auto,
            join: Join::None,
            route: RouteMap::new(),
        }
    }

    /// Set the content language.
    #[must_use]
    pub fn with_lang(mut self, lang: LangTag) -> Region {
        self.lang = Some(lang);
        self
    }

    /// Set the style hint.
    #[must_use]
    pub fn with_style(mut self, style: StyleHint) -> Region {
        self.style = style;
        self
    }

    /// Set the join to the previous region.
    #[must_use]
    pub fn with_join(mut self, join: Join) -> Region {
        self.join = join;
        self
    }

    /// Set the routing map.
    #[must_use]
    pub fn with_route(mut self, route: RouteMap) -> Region {
        self.route = route;
        self
    }
}

/// A braille presentation: ordered regions with cursor/selection anchors.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct BraillePresentation {
    /// Presentation identifier, monotonic per Reader.
    pub id: PresentId,
    /// Cancellation epoch of the producing Reader output.
    pub epoch: Epoch,
    /// What produced the presentation (status mode letter, flash policy).
    pub kind: PresentKind,
    /// Ordered regions; joined with one blank cell unless [`Join::None`].
    pub regions: SmallVec<[Region; 4]>,
    /// Cursor anchor (region index + scalar offset in the region text).
    pub cursor: Option<Anchor>,
    /// Selection anchor (region index + scalar range).
    pub selection: Option<Selection>,
    /// Whole-secret marker presentation: no content beyond the marker, no routes.
    pub withheld: bool,
    /// Show for 2 s, then restore the previous frame.
    pub flash: bool,
    /// Catalog and status language.
    pub ui_lang: LangTag,
}

impl BraillePresentation {
    /// Build a presentation with no cursor/selection, no flash and not withheld.
    #[must_use]
    pub fn new(
        id: PresentId,
        epoch: Epoch,
        kind: PresentKind,
        ui_lang: LangTag,
        regions: impl IntoIterator<Item = Region>,
    ) -> BraillePresentation {
        BraillePresentation {
            id,
            epoch,
            kind,
            regions: regions.into_iter().collect(),
            cursor: None,
            selection: None,
            withheld: false,
            flash: false,
            ui_lang,
        }
    }

    /// The whole-secret marker presentation (ADR-0009 section 3.1 and 7.2).
    ///
    /// It contains exactly one region with the caller-supplied localized catalog marker, no
    /// route, no cursor, no selection, and `withheld = true`. The pure crate never looks up
    /// catalog text itself.
    #[must_use]
    pub fn withheld(ui_lang: LangTag, marker: impl Into<Arc<str>>) -> BraillePresentation {
        let mut regions = SmallVec::new();
        regions.push(Region::hidden(marker, None));
        BraillePresentation {
            id: PresentId(0),
            epoch: Epoch::ZERO,
            kind: PresentKind::Info,
            regions,
            cursor: None,
            selection: None,
            withheld: true,
            flash: false,
            ui_lang,
        }
    }

    /// Set the cursor anchor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: Anchor) -> BraillePresentation {
        self.cursor = Some(cursor);
        self
    }

    /// Set the selection anchor.
    #[must_use]
    pub fn with_selection(mut self, selection: Selection) -> BraillePresentation {
        self.selection = Some(selection);
        self
    }

    /// Set the flash flag.
    #[must_use]
    pub fn with_flash(mut self, flash: bool) -> BraillePresentation {
        self.flash = flash;
        self
    }

    /// Apply the presentation bounds (ADR-0009 section 4.2): at most 8 regions, 4096 scalars per
    /// region and 8192 scalars total, truncated at scalar boundaries.
    ///
    /// A withheld presentation is additionally forced to its fail-closed shape: one region, no
    /// routes, no cursor, no selection. Returns the number of removed units (scalars and whole
    /// regions) for the `present_truncated` counter.
    pub fn apply_limits(&mut self) -> u32 {
        let mut truncated = 0_u32;
        if self.withheld {
            if self.regions.len() > 1 {
                truncated = truncated.saturating_add((self.regions.len() - 1) as u32);
                self.regions.truncate(1);
            }
            for region in &mut self.regions {
                region.route = RouteMap::new();
            }
            self.cursor = None;
            self.selection = None;
        }
        if self.regions.len() > MAX_REGIONS {
            truncated = truncated.saturating_add((self.regions.len() - MAX_REGIONS) as u32);
            self.regions.truncate(MAX_REGIONS);
        }
        let mut remaining = MAX_PRESENT_SCALARS;
        let mut keep = 0;
        for i in 0..self.regions.len() {
            if remaining == 0 {
                let scalars: u32 = self.regions[i..]
                    .iter()
                    .map(|r| scalar_count(&r.text))
                    .fold(0_u32, u32::saturating_add);
                truncated = truncated.saturating_add(scalars.max(1));
                break;
            }
            let cap = remaining.min(MAX_REGION_SCALARS);
            let (new_len, removed) = truncate_scalars(&self.regions[i].text, cap);
            if removed > 0 {
                truncated = truncated.saturating_add(removed);
                let text: Arc<str> = Arc::from(new_len);
                let region = &mut self.regions[i];
                region.text = text;
                let len = scalar_len_u32(&region.text);
                region.route.clip(len);
                if let Some(cursor) = &mut self.cursor
                    && usize::from(cursor.region) == i
                    && cursor.offset > len
                {
                    cursor.offset = len;
                }
                if let Some(selection) = &mut self.selection
                    && usize::from(selection.region) == i
                {
                    selection.start = selection.start.min(len);
                    selection.end = selection.end.min(len);
                }
            }
            remaining = remaining.saturating_sub(
                usize::try_from(scalar_len_u32(&self.regions[i].text)).unwrap_or(usize::MAX),
            );
            keep += 1;
        }
        if keep < self.regions.len() {
            truncated = truncated.saturating_add(1);
            self.regions.truncate(keep);
        }
        truncated
    }
}

/// Number of Unicode scalar values in `text`.
#[must_use]
pub fn scalar_count(text: &str) -> u32 {
    u32::try_from(text.chars().count()).unwrap_or(u32::MAX)
}

/// Number of Unicode scalar values in `text`, bounded to `u32`.
#[must_use]
pub fn scalar_len_u32(text: &str) -> u32 {
    scalar_count(text)
}

/// Truncate `text` to at most `max_scalars` Unicode scalar values, returning the prefix and the
/// number of removed scalars.
#[must_use]
pub fn truncate_scalars(text: &str, max_scalars: usize) -> (&str, u32) {
    for (count, (byte_idx, _)) in text.char_indices().enumerate() {
        if count == max_scalars {
            let removed = u32::try_from(text[byte_idx..].chars().count()).unwrap_or(u32::MAX);
            return (&text[..byte_idx], removed);
        }
    }
    (text, 0)
}

/// The catalog key of the braille abbreviation for a base catalog key (`br-<base-key>`).
///
/// Returns `None` for an empty key, a key that is already an abbreviation, or a key longer than
/// 64 bytes. The pure crate carries identifiers only, never localized words (PR-7).
#[must_use]
pub fn abbrev_key(base_key: &str) -> Option<String> {
    if base_key.is_empty() || base_key.len() > 64 || base_key.starts_with(ABBREV_KEY_PREFIX) {
        return None;
    }
    let ok = base_key
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok {
        return None;
    }
    Some(format!("{ABBREV_KEY_PREFIX}{base_key}"))
}

/// True when a catalog key is eligible for the braille brief abbreviation table: role and state
/// words only (`role-*`, `state-*`); names, values, descriptions and text are never abbreviated.
#[must_use]
pub fn abbreviatable(base_key: &str) -> bool {
    base_key.starts_with("role-") || base_key.starts_with("state-")
}

/// Select the word brailled for a role or state catalog entry (ADR-0009 section 6.3 and 11).
///
/// `base_key` is the catalog key (for example `role-button`), `full` its full translation and
/// `abbrev` its optional `br-*` abbreviation. At [`BrailleVerbosity::Full`] the result equals
/// speech; at `Brief` only role/state keys use the abbreviation when present.
#[must_use]
pub fn role_word<'a>(
    base_key: &str,
    full: &'a str,
    abbrev: Option<&'a str>,
    verbosity: BrailleVerbosity,
) -> &'a str {
    match verbosity {
        BrailleVerbosity::Full => full,
        BrailleVerbosity::Brief => {
            if abbreviatable(base_key) {
                abbrev.unwrap_or(full)
            } else {
                full
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{AppId, ConnectorId, LocalId};

    fn node(local: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 2,
            },
            local: LocalId(local),
        }
    }

    #[test]
    fn lang_tag_normalisation() {
        let t = LangTag::parse(" en_US ").unwrap();
        assert_eq!(t.as_str(), "en-us");
        assert_eq!(t.primary(), "en");
        assert_eq!(LangTag::from_tag("ru-RU").as_str(), "ru-ru");
        assert_eq!(LangTag::from_tag("").as_str(), "en");
        assert_eq!(LangTag::from_tag("bad tag").as_str(), "en");
        assert!(LangTag::parse("toolongsubtag").is_none());
        assert_eq!("RU".parse::<LangTag>().unwrap().as_str(), "ru");
    }

    #[test]
    fn route_map_resolution() {
        let n = node(7);
        let doc = DocId(3);
        let mut map = RouteMap::new();
        assert!(map.push_linear(0..5, n, 100));
        assert!(map.push_browse(5..9, doc, 20));
        assert!(map.push_review_line(9..12, 4, 0));
        assert!(map.push_fixed(12..20, n, 55));
        assert_eq!(
            map.resolve(0),
            CellRoute::Caret {
                node: n,
                offset: 100
            }
        );
        assert_eq!(
            map.resolve(4),
            CellRoute::Caret {
                node: n,
                offset: 104
            }
        );
        assert_eq!(map.resolve(6), CellRoute::Browse { doc, offset: 21 });
        assert_eq!(map.resolve(10), CellRoute::Review { line: 4, offset: 1 });
        assert_eq!(
            map.resolve(19),
            CellRoute::Fixed {
                node: n,
                offset: 55
            }
        );
        assert_eq!(map.resolve(20), CellRoute::None);
        assert_eq!(map.resolve(u32::MAX), CellRoute::None);
    }

    #[test]
    fn route_map_bounds_and_clip() {
        let n = node(1);
        let mut map = RouteMap::new();
        for i in 0..MAX_ROUTE_SPANS {
            assert!(map.push_fixed(0..1, n, u32::try_from(i).unwrap()));
        }
        assert!(!map.push_fixed(0..1, n, 999));
        assert_eq!(map.spans().len(), MAX_ROUTE_SPANS);

        let mut map = RouteMap::new();
        assert!(map.push_linear(0..10, n, 0));
        map.clip(4);
        assert_eq!(map.spans().len(), 1);
        assert_eq!(map.spans()[0].src, 0..4);
        map.clip(0);
        assert!(map.is_empty());
    }

    #[test]
    fn presentation_limits_truncate_regions_and_scalars() {
        let long_a = "a".repeat(MAX_REGION_SCALARS + 10);
        let mut p = BraillePresentation::new(
            PresentId(1),
            Epoch(1),
            PresentKind::Focus,
            LangTag::default(),
            (0..12).map(|i| Region::new(format!("{i}")).with_join(Join::None)),
        );
        let truncated = p.apply_limits();
        assert!(truncated > 0);
        assert_eq!(p.regions.len(), MAX_REGIONS);

        let mut p = BraillePresentation::new(
            PresentId(2),
            Epoch(2),
            PresentKind::Focus,
            LangTag::default(),
            [Region::new(long_a)],
        );
        let truncated = p.apply_limits();
        assert!(truncated > 0);
        assert_eq!(
            scalar_count(&p.regions[0].text),
            u32::try_from(MAX_REGION_SCALARS).unwrap()
        );
    }

    #[test]
    fn presentation_total_scalar_limit() {
        let chunk = "b".repeat(MAX_REGION_SCALARS);
        let mut p = BraillePresentation::new(
            PresentId(3),
            Epoch(3),
            PresentKind::Focus,
            LangTag::default(),
            (0..3).map(|_| Region::new(chunk.clone())),
        );
        // 3 * 4096 = 12288 > 8192; first two regions stay full, the third is dropped.
        let truncated = p.apply_limits();
        assert!(truncated > 0);
        assert_eq!(p.regions.len(), 2);
        assert_eq!(
            scalar_count(&p.regions[0].text),
            u32::try_from(MAX_REGION_SCALARS).unwrap()
        );
    }

    #[test]
    fn truncation_respects_unicode_scalars() {
        let (prefix, removed) = truncate_scalars("Привет", 3);
        assert_eq!(prefix, "При");
        assert_eq!(removed, 3);
        let (prefix, removed) = truncate_scalars("abc", 3);
        assert_eq!(prefix, "abc");
        assert_eq!(removed, 0);
        let (prefix, removed) = truncate_scalars("abc", 0);
        assert_eq!(prefix, "");
        assert_eq!(removed, 3);
    }

    #[test]
    fn withheld_presentation_is_fail_closed() {
        let p = BraillePresentation::withheld(LangTag::default(), "скрыто");
        assert!(p.withheld);
        assert_eq!(p.regions.len(), 1);
        assert_eq!(&*p.regions[0].text, "скрыто");
        assert!(p.regions[0].route.is_empty());
        assert!(p.cursor.is_none());
        assert!(p.selection.is_none());
        assert!(!p.flash);

        // Even a forged withheld presentation is stripped to one route-less region.
        let mut forged = BraillePresentation::new(
            PresentId(9),
            Epoch(9),
            PresentKind::Focus,
            LangTag::default(),
            [Region::new("secret"), Region::new("more")],
        );
        forged.withheld = true;
        forged.cursor = Some(Anchor {
            region: 0,
            offset: 1,
        });
        forged.selection = Some(Selection {
            region: 0,
            start: 0,
            end: 2,
        });
        let _ = forged.apply_limits();
        assert_eq!(forged.regions.len(), 1);
        assert!(forged.regions[0].route.is_empty());
        assert!(forged.cursor.is_none());
        assert!(forged.selection.is_none());
    }

    #[test]
    fn hidden_region_has_no_route_and_ignores_join() {
        let mut reg = Region::hidden("hidden", Some(LangTag::from_tag("ru")));
        reg.route = RouteMap::new();
        assert_eq!(reg.join, Join::None);
        assert!(reg.route.is_empty());
        assert_eq!(reg.lang.as_ref().map(LangTag::as_str), Some("ru"));
    }

    #[test]
    fn catalog_key_helpers_are_pure_identifiers() {
        assert_eq!(abbrev_key("role-button").as_deref(), Some("br-role-button"));
        assert_eq!(
            abbrev_key("state-checked").as_deref(),
            Some("br-state-checked")
        );
        assert_eq!(abbrev_key(""), None);
        assert_eq!(abbrev_key("br-role-button"), None);
        assert_eq!(abbrev_key("Bad Key"), None);
        assert!(abbreviatable("role-heading"));
        assert!(abbreviatable("state-expanded"));
        assert!(!abbreviatable("name-document"));
        assert!(!abbreviatable("aria-pressed"));
        assert_eq!(
            role_word(
                "role-button",
                "button",
                Some("btn"),
                BrailleVerbosity::Brief
            ),
            "btn"
        );
        assert_eq!(
            role_word("role-button", "button", Some("btn"), BrailleVerbosity::Full),
            "button"
        );
        assert_eq!(
            role_word("role-button", "button", None, BrailleVerbosity::Brief),
            "button"
        );
        assert_eq!(
            role_word("name-file", "file", Some("f"), BrailleVerbosity::Brief),
            "file"
        );
        assert_eq!(HIDDEN_KEY, "braille-hidden");
        assert_eq!(UNBOUND_KEY, "braille-key-unbound");
    }

    #[test]
    fn present_kind_codes_round_trip() {
        for kind in [
            PresentKind::Focus,
            PresentKind::Change,
            PresentKind::Review,
            PresentKind::Browse,
            PresentKind::Chooser,
            PresentKind::Prompt,
            PresentKind::Info,
            PresentKind::Notice,
        ] {
            assert_eq!(PresentKind::from_code(kind.code()), Some(kind));
        }
        assert_eq!(PresentKind::from_code(255), None);
    }
}
