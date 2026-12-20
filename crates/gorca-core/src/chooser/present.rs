// SPDX-License-Identifier: GPL-3.0-or-later
//! `PresIr` presentation of chooser items (ADR-0034 §2.8, IH-5).
//!
//! Items are built directly as `Reason::ListEntry` records using the frozen field kinds only:
//! `TEXT` (title/status), `NAME`, `STATE`, `LEVEL`, `DESCRIPTION` and `POSITION`. Speech and
//! braille read the same rendered tokens, so there is no braille-only path.

use std::sync::Arc;

use gorca_i18n::MsgId as M;
use gorca_model::{AppId, ConnectorId, Epoch, LocalId, NodeKey, Prio, Segment, UttId, Utterance};
use gorca_output_api::BrailleRegion;
use gorca_present::ir::FieldFlags;
use gorca_present::{
    Arg, Content, Field, FieldKind, IrFlags, LangTags, Origin, PresIr, Reason, RenderOpts, Token,
    render,
};
use smallvec::SmallVec;

use super::types::{ChooserItem, ChooserTitle, ItemState};

/// Which existing presentation fields the current report settings allow (ADR-0034 §2.8).
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ListReport {
    pub position: bool,
    pub descriptions: bool,
    pub heading_levels: bool,
    pub links_visited: bool,
    pub list_item_count: bool,
}

impl Default for ListReport {
    fn default() -> Self {
        Self {
            position: true,
            descriptions: true,
            heading_levels: true,
            links_visited: true,
            list_item_count: true,
        }
    }
}

/// One list entry rendered from its `PresIr`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListPresentation {
    pub ir: PresIr,
    pub tokens: SmallVec<[Token; 6]>,
}

/// What the title/status of one entry is.
#[derive(Clone, Debug, Default)]
pub struct EntryText {
    /// The chooser or category title (first utterance of a list or category).
    pub title: Option<Arc<str>>,
    /// Category total or filter match count, appended when the report flag asks.
    pub status: Option<Arc<str>>,
}

fn synthetic_key(item: &ChooserItem) -> NodeKey {
    match item.key {
        super::types::ItemKey::Node(k) => k,
        super::types::ItemKey::Doc { .. } | super::types::ItemKey::Opaque(_) => NodeKey {
            app: AppId {
                connector: ConnectorId(0),
                serial: 0,
            },
            local: LocalId(0),
        },
    }
}

fn text_field(kind: FieldKind, text: Arc<str>) -> Field {
    Field::new(kind, Content::Text(text), Origin::default())
}

fn item_fields(
    item: &ChooserItem,
    position: (Option<usize>, Option<usize>),
    report: ListReport,
    lang_tags: &mut LangTags,
    name_lang: Option<gorca_present::ir::LangId>,
) -> SmallVec<[Field; 6]> {
    let mut fields = SmallVec::new();
    let mut name = text_field(FieldKind::NAME, Arc::clone(&item.label));
    if let Some(lang) = name_lang {
        name = name.with_lang(lang);
    }
    if item.state.secret_stripped {
        name = name.with_flags(FieldFlags::SECRET);
    }
    fields.push(name);

    push_states(&mut fields, item.state, report);

    if let Some(level) = item.level
        && report.heading_levels
    {
        fields.push(Field::new(
            FieldKind::LEVEL,
            Content::msg(M::StateLevel, vec![Arg::num("l", i64::from(level))]),
            Origin::default(),
        ));
    }
    if let Some(detail) = &item.detail
        && report.descriptions
    {
        let mut f = text_field(FieldKind::DESCRIPTION, Arc::clone(detail));
        if let Some(lang) = name_lang
            && item.lang.is_some()
        {
            f = f.with_lang(lang);
        }
        fields.push(f);
    }
    if report.position
        && let (Some(at), total) = position
    {
        let num = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let content = match total {
            Some(of) if report.list_item_count => Content::msg(
                M::InfoPosition,
                vec![Arg::num("at", num(at)), Arg::num("of", num(of))],
            ),
            _ => Content::msg(M::PositionNoTotal, vec![Arg::num("at", num(at))]),
        };
        fields.push(Field::new(FieldKind::POSITION, content, Origin::default()));
    }
    // The language interner is borrowed for the render opts after the fields are built; nothing
    // else needs it here.
    let _ = lang_tags;
    fields
}

fn push_states(fields: &mut SmallVec<[Field; 6]>, state: ItemState, report: ListReport) {
    let add = |fields: &mut SmallVec<[Field; 6]>, id: M| {
        fields.push(Field::new(
            FieldKind::STATE,
            Content::word(id),
            Origin::default(),
        ));
    };
    if state.visited && report.links_visited {
        add(fields, M::StateVisited);
    }
    if state.checked {
        add(fields, M::StateChecked);
    }
    if state.expanded {
        add(fields, M::StateExpanded);
    }
    if state.selected {
        add(fields, M::StateSelected);
    }
    if state.current {
        add(fields, M::StateCurrent);
    }
}

/// Build the `ListEntry` presentation of `item`, optionally leading with the title and trailing
/// with the status.
pub fn present_entry(
    item: &ChooserItem,
    position: (Option<usize>, Option<usize>),
    report: ListReport,
    text: &EntryText,
    ui_lang: gorca_i18n::Lang,
    description_pause: bool,
) -> ListPresentation {
    let mut tags = LangTags::new();
    let name_lang = item.lang.as_deref().and_then(|tag| tags.intern(tag));
    let mut fields: SmallVec<[Field; 6]> = SmallVec::new();
    if let Some(title) = &text.title {
        fields.push(text_field(FieldKind::TEXT, Arc::clone(title)));
    }
    fields.extend(item_fields(item, position, report, &mut tags, name_lang));
    if let Some(status) = &text.status {
        fields.push(text_field(FieldKind::TEXT, Arc::clone(status)));
    }
    let mut ir = PresIr::new(Reason::ListEntry, synthetic_key(item), 0, fields);
    if item.state.secret_stripped {
        ir.flags = IrFlags::SECRET;
    }
    let opts = RenderOpts {
        description_pause,
        lang: ui_lang,
        lang_tags: Some(&tags),
        ..RenderOpts::default()
    };
    let tokens = render(&ir, opts);
    ListPresentation { ir, tokens }
}

/// Build the presentation of a chooser title alone (no items yet or a status answer).
pub fn title_text(title: &ChooserTitle, ui_lang: gorca_i18n::Lang) -> Arc<str> {
    title.rendered(ui_lang)
}

impl ListPresentation {
    /// The speech utterance from the same rendered tokens.
    pub fn utterance(&self, id: UttId, epoch: Epoch) -> Utterance {
        let segments: SmallVec<[Segment; 4]> = self
            .tokens
            .iter()
            .map(|t| Segment::new(Arc::from(t.text.as_str()), t.kind).with_lang(t.lang.as_deref()))
            .collect();
        Utterance {
            id,
            segments,
            lang: None,
            epoch,
            prio: Prio::Interrupt,
            may_refine: false,
            survives_focus_change: false,
            ttl_secs: 0,
            refines: None,
        }
    }

    /// The braille regions from the same rendered tokens (IH-5).
    pub fn braille_regions(&self) -> Vec<BrailleRegion> {
        self.tokens
            .iter()
            .map(|t| BrailleRegion {
                text: Arc::from(t.text.as_str()),
                cursor: None,
            })
            .collect()
    }

    /// The concatenated text of the tokens (diagnostics and tests).
    pub fn text(&self) -> String {
        self.tokens
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Only the frozen core field kinds may be used (no PresIr contract change).
    pub fn uses_only_existing_kinds(&self) -> bool {
        self.ir.fields.iter().all(|f| {
            matches!(
                f.kind,
                FieldKind::NAME
                    | FieldKind::ROLE
                    | FieldKind::STATE
                    | FieldKind::LEVEL
                    | FieldKind::DESCRIPTION
                    | FieldKind::POSITION
                    | FieldKind::SHORTCUT
                    | FieldKind::TEXT
            ) && !f.kind.is_extension()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::chooser::types::{ItemKey, ItemState};
    use gorca_output_api::{BrailleBackend, BrailleCaps, BrailleError};

    struct VirtualBraille {
        shown: Mutex<Vec<(Vec<BrailleRegion>, Epoch)>>,
    }

    impl BrailleBackend for VirtualBraille {
        fn caps(&self) -> BrailleCaps {
            BrailleCaps { cells: 40 }
        }

        fn show(&self, regions: &[BrailleRegion], epoch: Epoch) -> Result<(), BrailleError> {
            self.shown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((regions.to_vec(), epoch));
            Ok(())
        }
    }

    fn item() -> ChooserItem {
        let state = ItemState {
            visited: true,
            checked: true,
            ..ItemState::default()
        };
        ChooserItem::new("Read more", ItemKey::Opaque(1))
            .with_detail("https://example.org")
            .with_lang("en")
            .with_level(2)
            .with_state(state)
    }

    #[test]
    fn list_entry_uses_only_existing_field_kinds() {
        let p = present_entry(
            &item(),
            (Some(3), Some(10)),
            ListReport::default(),
            &EntryText {
                title: Some(Arc::from("Links")),
                status: Some(Arc::from("10 items")),
            },
            gorca_i18n::Lang::En,
            true,
        );
        assert_eq!(p.ir.reason, Reason::ListEntry);
        assert!(p.uses_only_existing_kinds());
        assert_eq!(p.ir.of_kind(FieldKind::NAME).count(), 1);
        assert_eq!(p.ir.of_kind(FieldKind::POSITION).count(), 1);
        assert_eq!(p.ir.of_kind(FieldKind::STATE).count(), 2);
        assert_eq!(p.ir.of_kind(FieldKind::LEVEL).count(), 1);
        assert_eq!(p.ir.of_kind(FieldKind::DESCRIPTION).count(), 1);
        assert_eq!(gorca_present::PRES_IR_VERSION, 1);
    }

    #[test]
    fn braille_equals_speech_from_the_same_pres_ir() {
        let p = present_entry(
            &item(),
            (Some(1), Some(4)),
            ListReport::default(),
            &EntryText::default(),
            gorca_i18n::Lang::En,
            false,
        );
        let u = p.utterance(UttId(9), Epoch(3));
        let regions = p.braille_regions();
        let backend = VirtualBraille {
            shown: Mutex::new(Vec::new()),
        };
        assert!(backend.show(&regions, Epoch(3)).is_ok());
        let shown = backend
            .shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(shown.len(), 1);
        let (shown_regions, shown_epoch) = &shown[0];
        assert_eq!(*shown_epoch, Epoch(3));
        let speech: Vec<&str> = u.segments.iter().map(|s| s.text.as_ref()).collect();
        let braille: Vec<&str> = shown_regions.iter().map(|r| r.text.as_ref()).collect();
        assert_eq!(speech, braille);
        assert_eq!(shown_regions, &regions);
    }

    #[test]
    fn secret_items_are_redactable() {
        let state = ItemState {
            secret_stripped: true,
            ..ItemState::default()
        };
        let secret = ChooserItem::new("password", ItemKey::Opaque(2)).with_state(state);
        let p = present_entry(
            &secret,
            (None, None),
            ListReport::default(),
            &EntryText::default(),
            gorca_i18n::Lang::En,
            false,
        );
        assert!(p.ir.flags.contains(IrFlags::SECRET));
        let red = p.ir.redacted();
        assert!(red.of_kind(FieldKind::NAME).all(Field::is_secret));
    }
}
