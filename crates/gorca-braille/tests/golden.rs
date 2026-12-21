// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic golden layout/routing/truncation/secret tests with a fake translator
//! (ADR-0009 section 14.1). The fake translator fixes cells and position arrays so layout,
//! routing and cursor behavior are locked before liblouis exists (0.4b).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation
)]

use gorca_braille::config::StatusCells;
use gorca_braille::keys::{PanDir, PanStep};
use gorca_braille::layout::{
    BrailleMode, CursorOut, DisplayInfo, LayoutPolicy, STATUS_SELECTION, STATUS_WITHHELD, Viewport,
    initial_viewport, layout, pan_viewport,
};
use gorca_braille::present::role_word;
use gorca_braille::present::{
    Anchor, BraillePresentation, CellRoute, HIDDEN_KEY, Join, LangTag, PresentId, PresentKind,
    Region, RouteMap, Selection, StyleHint,
};
use gorca_braille::tables::{SourceKind, TableOverride, TablePolicy};
use gorca_braille::translate::{
    IdentityTranslator, TranslateError, TranslateJob, TranslateOut, Translator,
    translate_presentation,
};
use gorca_braille::{BrailleConfig, BrailleVerbosity, Cell, CursorStyle, EffectiveDots};
use gorca_model::{AppId, ConnectorId, Epoch, LocalId, NodeKey};

/// Fake translator with fixed outputs for the golden corpus texts.
#[derive(Debug)]
struct FakeTranslator;

impl Translator for FakeTranslator {
    fn translate(&self, job: &TranslateJob) -> Result<TranslateOut, TranslateError> {
        let text = job.text.as_ref();
        let (cells, cell_src, src_cell): (Vec<Cell>, Vec<u32>, Vec<u32>) = match text {
            // "the" (3 scalars) contracts to one cell; space and "quick" are 1:1.
            "the quick" => (
                vec![
                    Cell(0x1E),
                    Cell(0x00),
                    Cell(0x1F),
                    Cell(0x25),
                    Cell(0x0A),
                    Cell(0x09),
                    Cell(0x05),
                ],
                vec![0, 3, 4, 5, 6, 7, 8],
                vec![0, 0, 0, 1, 2, 3, 4, 5, 6],
            ),
            // Capital sign cell maps to input 0, like liblouis inputPos [0, 0, 1].
            "Ab" => (
                vec![Cell(0x20), Cell(0x01), Cell(0x03)],
                vec![0, 0, 1],
                vec![0, 2],
            ),
            "Привет мир" => (
                vec![
                    Cell(0x4F),
                    Cell(0x17),
                    Cell(0x0A),
                    Cell(0x3A),
                    Cell(0x11),
                    Cell(0x1E),
                    Cell(0x00),
                    Cell(0x0D),
                    Cell(0x0A),
                    Cell(0x17),
                ],
                (0..10).collect(),
                (0..10).collect(),
            ),
            _ => {
                let scalars: Vec<char> = text.chars().collect();
                let n = u32::try_from(scalars.len()).unwrap();
                let cells: Vec<Cell> = (0..scalars.len())
                    .map(|i| Cell(u8::try_from((i % 0x3F) + 1).unwrap_or(1)))
                    .collect();
                (cells, (0..n).collect(), (0..n).collect())
            }
        };
        let src_len = u32::try_from(text.chars().count()).unwrap();
        let out_len = u32::try_from(cells.len()).unwrap();
        let cursor = job.cursor.and_then(|c| {
            if cells.is_empty() {
                None
            } else if c >= src_len {
                Some(out_len - 1)
            } else {
                src_cell.get(usize::try_from(c).unwrap()).copied()
            }
        });
        Ok(TranslateOut {
            cells,
            cell_src,
            src_cell,
            src_len,
            cursor,
            dots_overflow: 0,
        })
    }
}

fn policy_with_override(ui: &str, table: &str) -> TablePolicy {
    let (ov, issues) = TableOverride::parse(table, &LangTag::from_tag(ui));
    assert!(issues.is_empty(), "override issues: {issues:?}");
    let cfg = BrailleConfig {
        ui_lang: LangTag::from_tag(ui),
        table: ov,
        ..BrailleConfig::default()
    };
    TablePolicy::from_config(&cfg, 8)
}

fn default_policy() -> LayoutPolicy {
    LayoutPolicy::new(
        EffectiveDots::Eight,
        CursorStyle::Dots78,
        StatusCells::Off,
        0,
        BrailleMode::Focus,
    )
}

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
fn golden_contraction_routing_cursor_and_selection() {
    let policy = policy_with_override("en", "en=en-us-g2.ctb");
    let mut route = RouteMap::new();
    route.push_review_line(0..9, 3, 100);
    let p = BraillePresentation::new(
        PresentId(1),
        Epoch(1),
        PresentKind::Review,
        LangTag::from_tag("en"),
        [Region::new("the quick")
            .with_style(StyleHint::Literary)
            .with_route(route)],
    )
    .with_cursor(Anchor {
        region: 0,
        offset: 1,
    })
    .with_selection(Selection {
        region: 0,
        start: 1,
        end: 4,
    });
    let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
    assert_eq!(translated.stats.map_invalid, 0);
    assert!(translated.regions[0].mapping_valid);
    assert_eq!(translated.regions[0].route.spans().len(), 1);

    let display = DisplayInfo::new(20, 1, 8);
    let layout_policy = LayoutPolicy::new(
        EffectiveDots::Eight,
        CursorStyle::Dots78,
        StatusCells::Right,
        0,
        BrailleMode::Review,
    );
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &layout_policy,
        &p.ui_lang,
    );
    assert_eq!(frame.content_len, 7);
    assert_eq!(frame.window, 0);
    // "the" contraction is cell 0; selection [1,4) covers the contraction + space; cursor is
    // inside the contraction and maps to cell 0: selection dot 7 then cursor dots 7+8.
    assert_eq!(frame.cell(0, 0).unwrap(), Cell(0x1E | 0x40 | 0xC0));
    assert_eq!(frame.cell(1, 0).unwrap(), Cell(0x40));
    assert_eq!(frame.cell(2, 0).unwrap(), Cell(0x1F));
    assert_eq!(frame.cell(6, 0).unwrap(), Cell(0x05));
    assert_eq!(frame.cell(19, 0).unwrap(), Cell(STATUS_SELECTION));
    assert_eq!(
        frame.cursor,
        CursorOut::Overlay {
            cell: 0,
            mask: 0xC0
        }
    );
    // Cell 0 sourced from scalar 0 -> review offset 100; the space cell from scalar 3 -> 103.
    assert_eq!(
        frame.route(0),
        CellRoute::Review {
            line: 3,
            offset: 100
        }
    );
    assert_eq!(
        frame.route(1),
        CellRoute::Review {
            line: 3,
            offset: 103
        }
    );
    assert_eq!(
        frame.route(6),
        CellRoute::Review {
            line: 3,
            offset: 108
        }
    );
    assert_eq!(frame.route(7), CellRoute::None);
    assert_eq!(frame.route(19), CellRoute::None);
}

#[test]
fn golden_cap_sign_anchor_mapping() {
    let policy = policy_with_override("en", "auto");
    let n = node(4);
    let mut route = RouteMap::new();
    route.push_linear(0..2, n, 10);
    let p = BraillePresentation::new(
        PresentId(2),
        Epoch(2),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [Region::new("Ab").with_route(route)],
    )
    .with_cursor(Anchor {
        region: 0,
        offset: 1,
    });
    let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
    let region = &translated.regions[0];
    assert_eq!(region.cells, vec![Cell(0x20), Cell(0x01), Cell(0x03)]);
    assert_eq!(region.cell_src, vec![0, 0, 1]);
    assert_eq!(region.src_cell, vec![0, 2]);
    // Cursor anchor scalar 1 maps to output cell 2 (the letter b).
    assert_eq!(region.src_cell(1), Some(2));
    assert_eq!(region.src_cell(2), Some(2));

    let display = DisplayInfo::new(10, 1, 8);
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &default_policy(),
        &p.ui_lang,
    );
    assert_eq!(frame.cell(0, 0).unwrap(), Cell(0x20));
    assert_eq!(frame.cell(1, 0).unwrap(), Cell(0x01));
    assert_eq!(frame.cell(2, 0).unwrap(), Cell(0x03 | 0xC0));
    assert_eq!(
        frame.cursor,
        CursorOut::Overlay {
            cell: 2,
            mask: 0xC0
        }
    );
    // The cap sign and the letter A both come from scalar 0 -> offset 10; b -> 11.
    assert_eq!(
        frame.route(0),
        CellRoute::Caret {
            node: n,
            offset: 10
        }
    );
    assert_eq!(
        frame.route(1),
        CellRoute::Caret {
            node: n,
            offset: 10
        }
    );
    assert_eq!(
        frame.route(2),
        CellRoute::Caret {
            node: n,
            offset: 11
        }
    );

    // Anchor at scalar 0 maps to the cap sign cell.
    let p0 = BraillePresentation::new(
        PresentId(3),
        Epoch(2),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [Region::new("Ab")],
    )
    .with_cursor(Anchor {
        region: 0,
        offset: 0,
    });
    let t0 = translate_presentation(&p0, &FakeTranslator, &policy, SourceKind::Prose);
    assert_eq!(t0.regions[0].src_cell(0), Some(0));
}

#[test]
fn golden_cyrillic_latin_mixed_regions_and_scalar_offsets() {
    let policy = policy_with_override("ru", "auto");
    let mut r1 = RouteMap::new();
    r1.push_review_line(0..10, 2, 0);
    let mut r2 = RouteMap::new();
    r2.push_review_line(0..2, 5, 0);
    let p = BraillePresentation::new(
        PresentId(3),
        Epoch(3),
        PresentKind::Review,
        LangTag::from_tag("ru"),
        [
            Region::new("Привет мир").with_route(r1),
            Region::new("Ab")
                .with_lang(LangTag::from_tag("en"))
                .with_style(StyleHint::Literary)
                .with_join(Join::Space)
                .with_route(r2),
        ],
    );
    let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
    assert_eq!(translated.stats.map_invalid, 0);
    let display = DisplayInfo::new(12, 2, 8);
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &default_policy(),
        &p.ui_lang,
    );
    // 10 Cyrillic cells + 1 join blank + 3 Latin cells = 14, wrapped at 12 columns.
    assert_eq!(frame.content_len, 14);
    let row0: Vec<u8> = (0..12).map(|c| frame.cell(c, 0).unwrap().mask()).collect();
    assert_eq!(
        row0,
        vec![
            0x4F, 0x17, 0x0A, 0x3A, 0x11, 0x1E, 0x00, 0x0D, 0x0A, 0x17, 0x00, 0x20
        ]
    );
    assert_eq!(frame.cell(0, 1).unwrap(), Cell(0x01));
    assert_eq!(frame.cell(1, 1).unwrap(), Cell(0x03));
    assert_eq!(frame.route(0), CellRoute::Review { line: 2, offset: 0 });
    assert_eq!(frame.route(9), CellRoute::Review { line: 2, offset: 9 });
    // Join separator has no route.
    assert_eq!(frame.route(10), CellRoute::None);
    // Region 2 starts at logical cell 11: cap sign (source 0) wraps to row 1.
    assert_eq!(frame.route(11), CellRoute::Review { line: 5, offset: 0 });
    assert_eq!(frame.route(12), CellRoute::Review { line: 5, offset: 0 });
    assert_eq!(frame.route(13), CellRoute::Review { line: 5, offset: 1 });
}

#[test]
fn golden_truncation_and_route_clipping() {
    let ui = LangTag::from_tag("ru");
    let cfg = BrailleConfig {
        ui_lang: ui.clone(),
        ..BrailleConfig::default()
    };
    let policy = TablePolicy::from_config(&cfg, 8);
    let mut route = RouteMap::new();
    route.push_review_line(0..5000, 1, 0);
    let long = "я".repeat(5000);
    let regions = std::iter::once(
        Region::new(long)
            .with_lang(ui.clone())
            .with_join(Join::Space)
            .with_route(route),
    )
    .chain((1..10).map(|i| Region::new(format!("{i}")).with_join(Join::Space)))
    .collect::<Vec<_>>();
    let p = BraillePresentation::new(
        PresentId(4),
        Epoch(4),
        PresentKind::Focus,
        ui.clone(),
        regions,
    );
    let translated = translate_presentation(&p, &IdentityTranslator, &policy, SourceKind::Prose);
    assert_eq!(translated.stats.present_truncated, 5000 - 4096 + 2);
    assert_eq!(translated.regions.len(), 8);
    assert_eq!(translated.regions[0].cells.len(), 4096);
    assert_eq!(translated.regions[0].route.spans()[0].src, 0..4096);
    let total: usize = translated.regions.iter().map(|r| r.cells.len()).sum();
    assert!(total <= 8192);
    let display = DisplayInfo::new(80, 2, 8);
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &default_policy(),
        &p.ui_lang,
    );
    assert_eq!(frame.content_len, 4096 + 14);
    assert_eq!(frame.window, 0);
    // The 80-cell frame only shows the start of the first, truncated region.
    assert!(
        frame.routes[..80]
            .iter()
            .all(|r| matches!(r, CellRoute::Review { line: 1, .. }))
    );
}

#[test]
fn golden_secret_withheld_and_hidden_field_fail_closed() {
    let policy = policy_with_override("en", "auto");
    let forbidden = FakePresentationText::new();
    // A hidden field inside a normal presentation carries the marker and no route.
    let mut visible_route = RouteMap::new();
    visible_route.push_linear(0..4, node(8), 0);
    let p = BraillePresentation::new(
        PresentId(5),
        Epoch(5),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [
            Region::new("Name").with_route(visible_route),
            Region::hidden("hidden", None).with_join(Join::Space),
        ],
    );
    let translated = translate_presentation(&p, &IdentityTranslator, &policy, SourceKind::Ui);
    assert_eq!(translated.regions[0].src_len, 4);
    assert_eq!(translated.regions[1].src_len, 6);
    assert!(translated.regions[1].route.is_empty());
    let display = DisplayInfo::new(20, 1, 8);
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &default_policy(),
        &p.ui_lang,
    );
    // Logical cells: Name (0..4), join blank (4), hidden (5..11).
    assert!(matches!(frame.route(0), CellRoute::Caret { .. }));
    assert_eq!(frame.route(4), CellRoute::None);
    assert_eq!(frame.route(5), CellRoute::None);
    assert_eq!(frame.route(10), CellRoute::None);

    // Whole-secret presentation built through the fail-closed constructor.
    let withheld = BraillePresentation::withheld(LangTag::from_tag("en"), "hidden");
    let translated =
        translate_presentation(&withheld, &IdentityTranslator, &policy, SourceKind::Ui);
    let pol = LayoutPolicy::new(
        EffectiveDots::Eight,
        CursorStyle::Dots78,
        StatusCells::Right,
        0,
        BrailleMode::Focus,
    );
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &pol,
        &withheld.ui_lang,
    );
    assert!(frame.routes.iter().all(|r| *r == CellRoute::None));
    assert_eq!(frame.cursor, CursorOut::None);
    assert_eq!(frame.cell(19, 0).unwrap(), Cell(STATUS_WITHHELD));
    // Only the marker cells are present; the marker is six ASCII computer cells.
    assert_eq!(frame.content_len, 6);

    // A forged withheld presentation is stripped by translate_presentation / apply_limits.
    let mut forged = BraillePresentation::new(
        PresentId(6),
        Epoch(6),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [
            Region::hidden("hidden", None),
            Region::new(forbidden.text.clone()),
        ],
    )
    .with_cursor(Anchor {
        region: 0,
        offset: 0,
    });
    forged.withheld = true;
    let translated = translate_presentation(&forged, &IdentityTranslator, &policy, SourceKind::Ui);
    assert_eq!(translated.regions.len(), 1);
    assert!(translated.regions[0].route.is_empty());
    assert!(translated.cursor.is_none());
    assert!(translated.selection.is_none());
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &default_policy(),
        &forged.ui_lang,
    );
    assert_eq!(frame.content_len, 6);
    assert!(frame.routes.iter().all(|r| *r == CellRoute::None));
    forbidden.check_not_present(&frame);
    assert_eq!(HIDDEN_KEY, "braille-hidden");
}

struct FakePresentationText {
    text: String,
}

impl FakePresentationText {
    fn new() -> Self {
        FakePresentationText {
            text: "canary-secret".to_owned(),
        }
    }

    /// Ensure no cell of the secret text was rendered as its source characters.
    fn check_not_present(&self, frame: &gorca_braille::Frame) {
        let secret_cells: Vec<u8> = self
            .text
            .chars()
            .map(|c| {
                IdentityTranslator::new()
                    .translate(&TranslateJob::new("en-us-comp8.ctb", c.to_string()))
                    .unwrap()
                    .cells[0]
                    .mask()
            })
            .collect();
        let frame_masks: Vec<u8> = frame.cells.iter().map(|c| c.mask()).collect();
        assert!(
            !frame_masks
                .windows(secret_cells.len())
                .any(|w| w == secret_cells.as_slice())
        );
    }
}

#[test]
fn golden_edge_widths_and_determinism() {
    let policy = policy_with_override("en", "auto");
    let p = BraillePresentation::new(
        PresentId(7),
        Epoch(7),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [
            Region::new("abcdef").with_join(Join::Space),
            Region::new("ghij").with_join(Join::Space),
        ],
    )
    .with_cursor(Anchor {
        region: 0,
        offset: 2,
    });
    let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
    assert_eq!(translated.stats.map_invalid, 0);
    let expected_widths = [(1_u16, 1_u16), (12, 1), (40, 1), (80, 1), (0, 0)];
    for (cols, rows) in expected_widths {
        let display = DisplayInfo::new(cols, rows, 8);
        let frame = layout(
            &translated,
            &Viewport::default(),
            &display,
            &default_policy(),
            &p.ui_lang,
        );
        let again = layout(
            &translated,
            &Viewport::default(),
            &display,
            &default_policy(),
            &p.ui_lang,
        );
        assert_eq!(frame, again, "layout must be deterministic at width {cols}");
        assert_eq!(frame.cells.len(), usize::from(cols) * usize::from(rows));
        assert_eq!(frame.routes.len(), frame.cells.len());
        assert_eq!(frame.content_len, 11); // 6 + 1 join + 4
        let expected_window = match cols {
            1 => 2,
            2 => 1,
            _ => 0,
        };
        assert_eq!(frame.window, expected_window);
        if cols == 0 {
            assert_eq!(frame.cursor, CursorOut::None);
        } else {
            // Cursor at logical cell 2 (content column 2) is visible on every width >= 3.
            if cols >= 3 {
                assert_eq!(
                    frame.cursor,
                    CursorOut::Overlay {
                        cell: 2,
                        mask: 0xC0
                    }
                );
            }
        }
    }
    // Panning properties at width 40: page = 40, content 11, so window stays 0.
    let display = DisplayInfo::new(40, 1, 8);
    let right = pan_viewport(
        &Viewport::default(),
        &translated,
        &display,
        &default_policy(),
        PanDir::Right,
        PanStep::Page,
    );
    assert_eq!(right.start, 0);
    // With width 4, page = 4, content 11: max_start 7; page pan clamps to 7; half pan 2.
    let display = DisplayInfo::new(4, 1, 8);
    let right = pan_viewport(
        &Viewport::default(),
        &translated,
        &display,
        &default_policy(),
        PanDir::Right,
        PanStep::Page,
    );
    assert_eq!(right.start, 4);
    let right = pan_viewport(
        &right,
        &translated,
        &display,
        &default_policy(),
        PanDir::Right,
        PanStep::Page,
    );
    assert_eq!(right.start, 7);
    let left = pan_viewport(
        &right,
        &translated,
        &display,
        &default_policy(),
        PanDir::Left,
        PanStep::Half,
    );
    assert_eq!(left.start, 5);
    let half = pan_viewport(
        &Viewport::default(),
        &translated,
        &display,
        &default_policy(),
        PanDir::Right,
        PanStep::Half,
    );
    assert_eq!(half.start, 2);
    let cell = pan_viewport(
        &Viewport::default(),
        &translated,
        &display,
        &default_policy(),
        PanDir::Right,
        PanStep::Cell,
    );
    assert_eq!(cell.start, 1);
    let initial = initial_viewport(&translated, &display, &default_policy());
    // Cursor cell 2 is inside page 4 ([0,4)): initial window stays 0.
    assert_eq!(initial.start, 0);
}

#[test]
fn golden_layout_property_matrix_never_panics() {
    let policy = policy_with_override("en", "auto");
    for len in [0_usize, 1, 5, 17, 64] {
        let text = "a".repeat(len);
        let p = BraillePresentation::new(
            PresentId(8),
            Epoch(8),
            PresentKind::Focus,
            LangTag::from_tag("en"),
            [Region::new(text)].into_iter().collect::<Vec<_>>(),
        )
        .with_cursor(Anchor {
            region: 0,
            offset: (len / 2) as u32,
        });
        let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
        for cols in 0..=120_u16 {
            for rows in 0..=3_u16 {
                let display = DisplayInfo::new(cols, rows, if cols % 2 == 0 { 8 } else { 6 });
                let dots = if cols % 2 == 0 {
                    EffectiveDots::Eight
                } else {
                    EffectiveDots::Six
                };
                let layout_policy = LayoutPolicy::new(
                    dots,
                    CursorStyle::Dots78,
                    if cols % 3 == 0 {
                        StatusCells::Both
                    } else {
                        StatusCells::Off
                    },
                    0,
                    BrailleMode::Focus,
                );
                for start in [0_u32, 1, 3, 1000] {
                    let frame = layout(
                        &translated,
                        &Viewport { start },
                        &display,
                        &layout_policy,
                        &p.ui_lang,
                    );
                    assert_eq!(
                        frame.cells.len(),
                        usize::from(frame.cols) * usize::from(frame.rows)
                    );
                    assert_eq!(frame.routes.len(), frame.cells.len());
                    assert!(frame.window <= frame.content_len);
                    assert_eq!(
                        frame,
                        layout(
                            &translated,
                            &Viewport { start },
                            &display,
                            &layout_policy,
                            &p.ui_lang
                        )
                    );
                    // Withheld layout never routes.
                    let mut withheld = translated.clone();
                    withheld.withheld = true;
                    let wf = layout(
                        &withheld,
                        &Viewport { start },
                        &display,
                        &layout_policy,
                        &p.ui_lang,
                    );
                    assert!(wf.routes.iter().all(|r| *r == CellRoute::None));
                    assert_eq!(wf.cursor, CursorOut::None);
                }
            }
        }
    }
}

#[test]
fn golden_verbosity_helpers_match_full_speech_words() {
    assert_eq!(
        role_word("role-button", "button", Some("btn"), BrailleVerbosity::Full),
        "button"
    );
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
        role_word("state-checked", "checked", None, BrailleVerbosity::Brief),
        "checked"
    );
}

#[test]
fn golden_display_size_clamping_and_status_suppression() {
    let policy = policy_with_override("en", "auto");
    let p = BraillePresentation::new(
        PresentId(9),
        Epoch(9),
        PresentKind::Focus,
        LangTag::from_tag("en"),
        [Region::new("abcdefghij")],
    );
    let translated = translate_presentation(&p, &FakeTranslator, &policy, SourceKind::Prose);
    let display = DisplayInfo::new(20, 1, 8);
    // Configured 12 logical columns, both status cells -> 10 content columns within 20 cells;
    // hardware columns 12..19 remain blank.
    let layout_policy = LayoutPolicy::new(
        EffectiveDots::Eight,
        CursorStyle::Off,
        StatusCells::Both,
        12,
        BrailleMode::Focus,
    );
    let frame = layout(
        &translated,
        &Viewport::default(),
        &display,
        &layout_policy,
        &p.ui_lang,
    );
    assert_eq!(frame.cols, 20);
    assert_eq!(frame.cells.len(), 20);
    assert_eq!(frame.cell(0, 0).unwrap(), BrailleMode::Focus.glyph());
    assert_eq!(frame.cell(10, 0).unwrap().mask(), 10);
    assert_eq!(frame.cell(11, 0).unwrap(), Cell::BLANK);
    assert!(frame.cells[12..].iter().all(|c| c.is_blank()));
    assert_eq!(frame.route(0), CellRoute::None);
    assert_eq!(frame.route(11), CellRoute::None);
    // Very narrow display: status cells suppressed, content uses all columns.
    let narrow = DisplayInfo::new(8, 1, 8);
    let frame = layout(
        &translated,
        &Viewport::default(),
        &narrow,
        &LayoutPolicy::new(
            EffectiveDots::Eight,
            CursorStyle::Off,
            StatusCells::Left,
            0,
            BrailleMode::Focus,
        ),
        &p.ui_lang,
    );
    assert_eq!(frame.cell(0, 0).unwrap().mask(), 1);
    assert_eq!(frame.cell(7, 0).unwrap().mask(), 8);
}
