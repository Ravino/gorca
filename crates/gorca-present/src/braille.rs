// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille rendering: `PresIr` (always redacted) to braille regions, cursor, selection and
//! routing spans (ADR-0009 sections 6.3 and 7).
//!
//! One region per rendered field, joined by a blank cell. Role and state catalog words use the
//! `braille.verbosity = "brief"` abbreviations when present, and are identical to speech at
//! `"full"`. Text and value fields carrying a `Field.span` get a linear caret route; a secret
//! field renders only the localized `braille-hidden` marker with no route or cursor.

use std::sync::Arc;

use gorca_braille::present::scalar_count;
use gorca_braille::{
    Anchor, BrailleVerbosity, Join, LangTag, Region, RouteMap, Selection, StyleHint,
};
use gorca_i18n::{Arg as I18nArg, Lang, MsgId};
use gorca_present_ir::{
    Arg, ArgVal, Content, Field, FieldFlags, FieldKind, IrFlags, PresIr, Redacted,
};
use smallvec::SmallVec;

/// Inputs of [`render_braille`].
#[derive(Clone, Debug)]
pub struct BrailleRenderCtx<'a> {
    /// UI language code (`"en"`, `"ru"`).
    pub ui_lang: &'a str,
    /// Role/state abbreviation verbosity.
    pub verbosity: BrailleVerbosity,
    /// Node the presentation is about (routing target).
    pub node: gorca_model::NodeKey,
    /// Default table style hint.
    pub style: StyleHint,
    /// Flat-text caret offset when known.
    pub caret: Option<u32>,
    /// Flat-text selection range `[start, end)` when known.
    pub selection: Option<(u32, u32)>,
}

/// Result of rendering one redacted IR.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrailleRendered {
    /// Ordered regions (one per rendered field).
    pub regions: SmallVec<[Region; 6]>,
    /// Cursor anchor when the caret lies in a routable field.
    pub cursor: Option<Anchor>,
    /// Selection anchor when the selection lies in a routable field.
    pub selection: Option<Selection>,
    /// Whole-presentation secret marker: the caller must use
    /// `BraillePresentation::withheld(ui_lang, marker)` instead of these regions.
    pub withheld: bool,
}

fn pairs(args: &[Arg]) -> SmallVec<[(&str, I18nArg<'_>); 4]> {
    args.iter()
        .filter_map(|a| {
            let v = match &a.val {
                ArgVal::Num(n) => I18nArg::Num(*n),
                ArgVal::Text(t) => I18nArg::Str(t),
                ArgVal::Opaque { .. } => return None,
            };
            Some((&*a.name, v))
        })
        .collect()
}

/// The full catalog word of a message (speech equivalence at `verbosity = "full"`).
fn msg_full(lang: Lang, id: MsgId, args: &[Arg]) -> String {
    if args.is_empty() {
        gorca_i18n::t_in(lang, id).to_owned()
    } else {
        gorca_i18n::tf_in(lang, id, &pairs(args))
    }
}

/// The catalog word of a role or state field at `verbosity`.
fn msg_word(lang: Lang, id: MsgId, args: &[Arg], verbosity: BrailleVerbosity) -> String {
    if verbosity == BrailleVerbosity::Brief
        && args.is_empty()
        && let Some(abbrev) = id.braille_abbrev()
    {
        return gorca_i18n::t_in(lang, abbrev).to_owned();
    }
    msg_full(lang, id, args)
}

fn field_text(field: &Field, lang: Lang, verbosity: BrailleVerbosity) -> Option<String> {
    let text = match &field.content {
        Content::Text(s) => {
            let clean = gorca_i18n::ext::sanitize(s);
            clean.into_owned()
        }
        Content::Msg { id, args } => {
            if matches!(field.kind, FieldKind::ROLE | FieldKind::STATE) {
                msg_word(lang, *id, args, verbosity)
            } else {
                msg_full(lang, *id, args)
            }
        }
        Content::Ext(_) | Content::UnknownMsg(_) | Content::Opaque { .. } => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// Render `ir` for braille (ADR-0009 §6.3, §7). `ir` must already be redacted.
#[must_use]
pub fn render_braille(ir: &Redacted, ctx: &BrailleRenderCtx<'_>) -> BrailleRendered {
    let lang = Lang::from_code(ctx.ui_lang);
    let present_ir: &PresIr = ir;
    if present_ir.flags.contains(IrFlags::SECRET) {
        // Defensive: callers must not render content for a whole-secret IR. The region carries
        // only the localized marker; the Reader builds a withheld presentation instead.
        let marker = gorca_i18n::t_in(lang, MsgId::BrailleHidden);
        let mut regions = SmallVec::new();
        regions.push(Region::hidden(marker, None));
        return BrailleRendered {
            regions,
            cursor: None,
            selection: None,
            withheld: true,
        };
    }
    let ui_lang = LangTag::from_tag(ctx.ui_lang);
    let marker = gorca_i18n::t_in(lang, MsgId::BrailleHidden);
    let mut regions: SmallVec<[Region; 6]> = SmallVec::new();
    // Flat-text spans that produced a linear route: (region index, span start, span end, text len).
    let mut routed: SmallVec<[(u8, u32, u32, u32); 4]> = SmallVec::new();

    for field in &present_ir.fields {
        if field.flags.contains(FieldFlags::SECRET) {
            let mut region = Region::new(marker).with_style(StyleHint::Auto);
            if regions.is_empty() {
                region = region.with_join(Join::None);
            }
            regions.push(region);
            continue;
        }
        let Some(text) = field_text(field, lang, ctx.verbosity) else {
            continue;
        };
        let len = scalar_count(&text);
        let mut route = RouteMap::new();
        let mut span_ok = None;
        if matches!(field.kind, FieldKind::TEXT | FieldKind::VALUE)
            && let Some(span) = field.span
            && span.end > span.start
            && len == span.end - span.start
        {
            let _ = route.push_linear(0..len, ctx.node, span.start);
            span_ok = Some((span.start, span.end, len));
        }
        let mut region = Region::new(Arc::<str>::from(text))
            .with_lang(ui_lang.clone())
            .with_style(ctx.style)
            .with_route(route);
        if regions.is_empty() {
            region = region.with_join(Join::None);
        }
        let index = regions.len();
        if let Some((start, end, len)) = span_ok
            && let Ok(idx) = u8::try_from(index)
        {
            routed.push((idx, start, end, len));
        }
        regions.push(region);
    }

    let mut cursor = None;
    if let Some(caret) = ctx.caret {
        for &(region, start, end, len) in &routed {
            if start <= caret && caret < end {
                cursor = Some(Anchor {
                    region,
                    offset: caret.saturating_sub(start).min(len.saturating_sub(1)),
                });
                break;
            }
        }
    }
    let mut selection = None;
    if let Some((sel_start, sel_end)) = ctx.selection
        && sel_end > sel_start
    {
        for &(region, start, end, len) in &routed {
            if sel_start < end && sel_end > start {
                let s = sel_start.saturating_sub(start).min(len);
                let e = sel_end.saturating_sub(start).min(len);
                if e > s {
                    selection = Some(Selection {
                        region,
                        start: s,
                        end: e,
                    });
                }
                break;
            }
        }
    }

    BrailleRendered {
        regions,
        cursor,
        selection,
        withheld: false,
    }
}

/// The localized whole-secret marker (`braille-hidden`) in `ui_lang`.
#[must_use]
pub fn hidden_marker(ui_lang: &str) -> &'static str {
    let lang = Lang::from_code(ui_lang);
    gorca_i18n::t_in(lang, MsgId::BrailleHidden)
}

#[cfg(test)]
mod tests {
    use gorca_i18n::MsgId as M;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};
    use gorca_present_ir::{Field, FlatSpan, Origin, Reason};

    use super::*;

    fn node() -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(7),
        }
    }

    fn ir(fields: Vec<Field>) -> PresIr {
        PresIr::new(Reason::Focus, node(), 0, fields.into())
    }

    fn f(kind: FieldKind, content: Content) -> Field {
        Field::new(kind, content, Origin::default())
    }

    fn ctx(verbosity: BrailleVerbosity) -> BrailleRenderCtx<'static> {
        BrailleRenderCtx {
            ui_lang: "en",
            verbosity,
            node: node(),
            style: StyleHint::Auto,
            caret: None,
            selection: None,
        }
    }

    #[test]
    fn brief_abbreviates_roles_and_states_and_full_equals_speech() {
        let i = ir(vec![
            f(FieldKind::NAME, Content::Text("OK".into())),
            f(FieldKind::ROLE, Content::word(M::RoleButton)),
            f(FieldKind::STATE, Content::word(M::StateChecked)),
        ]);
        let red = i.redacted();
        let brief = render_braille(&red, &ctx(BrailleVerbosity::Brief));
        assert_eq!(
            brief.regions.iter().map(|r| &*r.text).collect::<Vec<_>>(),
            ["OK", "btn", "chk"]
        );
        let full = render_braille(&red, &ctx(BrailleVerbosity::Full));
        assert_eq!(
            full.regions.iter().map(|r| &*r.text).collect::<Vec<_>>(),
            ["OK", "button", "checked"]
        );
        // Names are never abbreviated even under brief.
        let named = render_braille(
            &ir(vec![f(FieldKind::NAME, Content::word(M::RoleButton))]).redacted(),
            &ctx(BrailleVerbosity::Brief),
        );
        assert_eq!(
            &*named.regions[0].text, "button",
            "names are never abbreviated"
        );
    }

    #[test]
    fn full_verbosity_matches_render_tokens_exactly() {
        let i = ir(vec![
            f(FieldKind::NAME, Content::Text("Apply".into())),
            f(FieldKind::ROLE, Content::word(M::RoleButton)),
            f(FieldKind::STATE, Content::word(M::StateChecked)),
        ]);
        let red = i.redacted();
        let opts = crate::RenderOpts::default();
        let speech: Vec<String> = crate::render(red.ir(), opts)
            .into_iter()
            .map(|t| t.text.as_str().to_owned())
            .collect();
        let braille = render_braille(&red, &ctx(BrailleVerbosity::Full));
        let braille: Vec<String> = braille.regions.iter().map(|r| r.text.to_string()).collect();
        assert_eq!(braille, speech);
    }

    #[test]
    fn text_and_value_spans_route_to_flat_offsets_and_carry_cursor() {
        let mut text = f(FieldKind::TEXT, Content::Text("hello".into()));
        text.span = Some(FlatSpan { start: 10, end: 15 });
        let mut value = f(FieldKind::VALUE, Content::Text("world".into()));
        value.span = Some(FlatSpan { start: 20, end: 25 });
        let i = ir(vec![
            f(FieldKind::NAME, Content::Text("Field".into())),
            text,
            value,
        ]);
        let mut c = ctx(BrailleVerbosity::Brief);
        c.caret = Some(22);
        c.selection = Some((21, 24));
        let out = render_braille(&i.redacted(), &c);
        assert!(!out.withheld);
        assert_eq!(out.regions.len(), 3);
        let r = &out.regions[1];
        assert_eq!(
            r.route.resolve(2),
            gorca_braille::CellRoute::Caret {
                node: node(),
                offset: 12
            }
        );
        let r2 = &out.regions[2];
        assert_eq!(
            r2.route.resolve(1),
            gorca_braille::CellRoute::Caret {
                node: node(),
                offset: 21
            }
        );
        assert_eq!(
            out.cursor,
            Some(Anchor {
                region: 2,
                offset: 2
            })
        );
        assert_eq!(
            out.selection,
            Some(Selection {
                region: 2,
                start: 1,
                end: 4
            })
        );
    }

    #[test]
    fn length_mismatch_or_missing_span_has_no_route() {
        let mut text = f(FieldKind::TEXT, Content::Text("longer".into()));
        text.span = Some(FlatSpan { start: 0, end: 3 });
        let out = render_braille(&ir(vec![text]).redacted(), &ctx(BrailleVerbosity::Brief));
        assert!(out.regions[0].route.is_empty());
        assert_eq!(out.cursor, None);
    }

    #[test]
    fn secret_fields_render_the_marker_with_no_route_or_cursor() {
        let mut secret = f(FieldKind::VALUE, Content::Text("hunter2".into()));
        secret.flags = FieldFlags::SECRET;
        secret.span = Some(FlatSpan { start: 0, end: 7 });
        let i = ir(vec![
            f(FieldKind::NAME, Content::Text("Password".into())),
            secret,
            f(FieldKind::ROLE, Content::word(M::RolePasswordEntry)),
        ]);
        let red = i.redacted();
        let mut c = ctx(BrailleVerbosity::Brief);
        c.caret = Some(2);
        c.selection = Some((0, 7));
        let out = render_braille(&red, &c);
        assert!(!out.withheld, "single secret field, not the whole IR");
        assert_eq!(out.regions.len(), 3);
        assert_eq!(&*out.regions[1].text, "hidden");
        assert!(out.regions[1].route.is_empty());
        assert_eq!(out.cursor, None);
        assert_eq!(out.selection, None);
        assert!(!out.regions.iter().any(|r| r.text.contains("hunter2")));
    }

    #[test]
    fn whole_secret_ir_is_withheld_with_the_localized_marker() {
        let mut i = ir(vec![f(FieldKind::NAME, Content::Text("visible".into()))]);
        i.flags = IrFlags::SECRET;
        let out = render_braille(&i.redacted(), &ctx(BrailleVerbosity::Brief));
        assert!(out.withheld);
        assert_eq!(out.regions.len(), 1);
        assert_eq!(&*out.regions[0].text, "hidden");
        assert!(out.regions[0].route.is_empty());
        assert_eq!(out.cursor, None);
        assert_eq!(out.selection, None);
    }

    #[test]
    fn hidden_marker_follows_the_ui_language() {
        assert_eq!(hidden_marker("en"), "hidden");
        assert_eq!(hidden_marker("ru"), "скрыто");
    }
}
