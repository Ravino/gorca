#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! Block C: the M7 quick-nav categories, live-region toggle, last live region and refresh.

use super::*;
use crate::doc_actor::live::LiveMsg;
use gorca_model::sem::{Group, GroupMask, SemRole, SrcRecord, TagName};

fn with_attrs(mut n: SrcNode, pairs: &[(gorca_model::AttrKey, &str)]) -> SrcNode {
    for (k, v) in pairs {
        n.attrs.push((*k, Arc::from(*v)));
    }
    n
}

/// A source record for the nodes whose style or reference signature comes from the record
/// (the legacy test path otherwise derives the entry from attributes only).
fn with_rec(mut n: SrcNode, role: SemRole, tag: &str, class: Option<&str>) -> SrcNode {
    let mut rec = SrcRecord::default();
    rec.sem.role = role;
    rec.name = n.name.clone();
    rec.tag = TagName::new(tag).0;
    rec.class = class.map(Arc::from);
    rec.known = GroupMask::EMPTY.with(Group::Role).with(Group::Name);
    n.rec = Some(Arc::new(rec));
    n
}

/// body(1) with one node of every Block C quick-nav category in document order, then the
/// style paragraphs and an alert.
fn m7_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("M7 page"));
    let mut intro = block(src(40, Role::Paragraph, Some(1040)));
    intro.name = Some(Arc::from("Intro"));
    let mut h7 = with_attrs(
        block(src(2, Role::Heading, Some(1002))),
        &[(web_attrs::LEVEL, "7")],
    );
    h7.name = Some(Arc::from("Seven"));
    let mut h8 = with_attrs(
        block(src(4, Role::Heading, Some(1004))),
        &[(web_attrs::LEVEL, "8")],
    );
    h8.name = Some(Arc::from("Eight"));
    let mut h9 = with_attrs(
        block(src(6, Role::Heading, Some(1006))),
        &[(web_attrs::LEVEL, "9")],
    );
    h9.name = Some(Arc::from("Nine"));
    let mut slider = src(8, Role::Slider, Some(1008));
    slider.name = Some(Arc::from("Volume"));
    slider.states |= StateSet::FOCUSABLE;
    let mut group = with_attrs(
        block(src(9, Role::Panel, Some(1009))),
        &[
            (web_attrs::TAG, "fieldset"),
            (web_attrs::XML_ROLES, "group"),
        ],
    );
    group.name = Some(Arc::from("Options"));
    let mut tab = src(10, Role::Tab, Some(1010));
    tab.name = Some(Arc::from("First tab"));
    tab.states |= StateSet::FOCUSABLE;
    let mut figure = with_attrs(
        block(src(12, Role::Panel, Some(1012))),
        &[(web_attrs::TAG, "figure"), (web_attrs::XML_ROLES, "figure")],
    );
    figure.name = Some(Arc::from("Chart"));
    let mut item = src(14, Role::MenuItem, Some(1014));
    item.name = Some(Arc::from("Open"));
    let mut toggle = src(16, Role::Button, Some(1016));
    toggle.name = Some(Arc::from("Bold"));
    toggle.states |= StateSet::PRESSED | StateSet::FOCUSABLE;
    let mut progress = src(18, Role::ProgressBar, Some(1018));
    progress.name = Some(Arc::from("Loading"));
    let mut math = with_attrs(
        block(src(20, Role::Panel, Some(1020))),
        &[(web_attrs::TAG, "math"), (web_attrs::XML_ROLES, "math")],
    );
    math.name = Some(Arc::from("x squared"));
    let mut status = src(22, Role::StatusBar, Some(1022));
    status.name = Some(Arc::from("Status"));
    let mut reference = with_rec(
        src(24, Role::StaticText, Some(1024)),
        SemRole::StaticText,
        "cite",
        None,
    );
    reference.name = Some(Arc::from("Source"));
    reference.text = Some(Arc::from("Source"));
    let p1 = with_rec(
        block(src(26, Role::Paragraph, Some(1026))),
        SemRole::Paragraph,
        "p",
        Some("note"),
    );
    let p2 = with_rec(
        block(src(28, Role::Paragraph, Some(1028))),
        SemRole::Paragraph,
        "p",
        Some("note"),
    );
    let p3 = with_rec(
        block(src(30, Role::Paragraph, Some(1030))),
        SemRole::Paragraph,
        "p",
        Some("warning"),
    );
    let p4 = with_rec(
        block(src(32, Role::Paragraph, Some(1032))),
        SemRole::Paragraph,
        "p",
        Some("note"),
    );
    let mut alert = src(34, Role::Alert, Some(1034));
    alert.name = Some(Arc::from("Alert"));
    alert.text = Some(Arc::from("Watch out"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            body,
            intro,
            run(41, "Intro"),
            h7,
            run(3, "Seven"),
            h8,
            run(5, "Eight"),
            h9,
            run(7, "Nine"),
            slider,
            group,
            run(91, "Group text"),
            tab,
            figure,
            run(13, "Chart body"),
            item,
            toggle,
            progress,
            math,
            status,
            run(23, "Ready"),
            reference,
            p1,
            run(27, "First note"),
            p2,
            run(29, "Second note"),
            p3,
            run(31, "Warning line"),
            p4,
            run(33, "Fourth note"),
            alert,
            run(35, "Watch out"),
        ]),
        kids(
            1,
            &[
                40, 2, 4, 6, 8, 9, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30, 32, 34,
            ],
        ),
        kids(40, &[41]),
        kids(2, &[3]),
        kids(4, &[5]),
        kids(6, &[7]),
        kids(9, &[91]),
        kids(12, &[13]),
        kids(22, &[23]),
        kids(26, &[27]),
        kids(28, &[29]),
        kids(30, &[31]),
        kids(32, &[33]),
        kids(34, &[35]),
        DocDelta::Settled { batch: 1 },
    ]
}

#[test]
fn m7_quicknav_finds_every_new_category_with_its_own_message() {
    let mut r = rig_with(m7_page());
    let _ = r.focus(1001);
    let next = [
        (CoreCmd::QuicknavNextHeading7, "Seven"),
        (CoreCmd::QuicknavNextHeading8, "Eight"),
        (CoreCmd::QuicknavNextHeading9, "Nine"),
        (CoreCmd::QuicknavNextSlider, "Volume"),
        (CoreCmd::QuicknavNextGrouping, "Options"),
        (CoreCmd::QuicknavNextTab, "First tab"),
        (CoreCmd::QuicknavNextFigure, "Chart"),
        (CoreCmd::QuicknavNextMenuItem, "Open"),
        (CoreCmd::QuicknavNextToggleButton, "Bold"),
        (CoreCmd::QuicknavNextProgressBar, "Loading"),
        (CoreCmd::QuicknavNextMath, "x squared"),
        (CoreCmd::QuicknavNextLiveRegion, "Ready"),
        (CoreCmd::QuicknavNextReference, "Source"),
    ];
    for (cmd, want) in next {
        let fx = r.key(cmd);
        let said = spoken(&fx).join(" | ");
        assert!(
            said.contains(want),
            "{cmd:?}: expected {want:?} in {said:?}"
        );
    }
    // Previous direction finds the earlier node of the category.
    let fx = r.key(CoreCmd::QuicknavPrevSlider);
    assert!(
        spoken(&fx).join(" ").contains("Volume"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavPrevHeading7);
    assert!(spoken(&fx).join(" ").contains("Seven"), "{:?}", spoken(&fx));
    // No node of a category in that direction: its own "nothing found" message.
    let fx = r.key(CoreCmd::QuicknavNextHeading7);
    assert_eq!(spoken(&fx), ["no next heading level 7"]);
    let fx = r.key(CoreCmd::QuicknavPrevHeading8);
    assert_eq!(spoken(&fx), ["no previous heading level 8"]);
    let fx = r.key(CoreCmd::QuicknavPrevReference);
    assert_eq!(spoken(&fx), ["no previous reference"]);
}

#[test]
fn m7_same_and_different_style_compare_the_nodes_class_signature() {
    let mut r = rig_with(m7_page());
    let _ = r.focus(1001);
    let fx = r.key(CoreCmd::QuicknavNextParagraph);
    assert!(
        spoken(&fx).join(" ").contains("First note"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavNextSameStyle);
    assert!(
        spoken(&fx).join(" ").contains("Second note"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavNextSameStyle);
    assert!(
        spoken(&fx).join(" ").contains("Fourth note"),
        "skips the warning paragraph: {:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavPrevDifferentStyle);
    assert!(
        spoken(&fx).join(" ").contains("Warning line"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavNextDifferentStyle);
    assert!(
        spoken(&fx).join(" ").contains("Fourth note"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavNextSameStyle);
    assert_eq!(spoken(&fx), ["no next text of the same style"]);
}

#[test]
fn m7_live_regions_toggle_mutes_and_last_live_region_jumps_to_the_spoken_region() {
    let mut r = rig_with(m7_page());
    let _ = r.focus(1001);
    // Before any live region was spoken there is none to jump to.
    let fx = r.key(CoreCmd::QuicknavNextLastLiveRegion);
    assert_eq!(spoken(&fx), ["no last live region"]);
    let region_id = r.join.get(nk(1022)).expect("status joined").1;
    let live = |text: &str| {
        ReaderMsg::Doc(DocNotice::Live {
            doc: DocId(1),
            msg: LiveMsg {
                text: Arc::from(text),
                assertive: false,
                region: Some(region_id),
            },
        })
    };
    let fx = r.reader.handle(live("Status ready"), r.now);
    assert!(
        spoken(&fx).join(" ").contains("Status ready"),
        "{:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::QuicknavNextLastLiveRegion);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("Ready"), "last live region: {said:?}");
    assert_eq!(
        r.reader.web.as_ref().and_then(|b| b.last_live),
        Some((DocId(1), region_id))
    );
    // Toggle off: announcements are muted for the session and the state is confirmed.
    let fx = r.key(CoreCmd::BrowseLiveRegionsToggle);
    assert_eq!(spoken(&fx), ["live region announcements off"]);
    let fx = r.reader.handle(live("Should stay quiet"), r.now);
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
    assert_eq!(
        r.reader.web.as_ref().map(|b| b.counters.live_disabled),
        Some(1)
    );
    let fx = r.key(CoreCmd::BrowseLiveRegionsToggle);
    assert_eq!(spoken(&fx), ["live region announcements on"]);
    let fx = r.reader.handle(live("Back on"), r.now);
    assert!(
        spoken(&fx).join(" ").contains("Back on"),
        "{:?}",
        spoken(&fx)
    );
}

#[test]
fn m7_browse_refresh_asks_the_active_document_to_rebuild_and_confirms() {
    let mut r = rig_with(m7_page());
    let _ = r.focus(1001);
    let fx = r.key(CoreCmd::BrowseRefresh);
    assert_eq!(spoken(&fx), ["page refreshed"]);
    assert!(
        fx.iter()
            .any(|e| matches!(e, ReaderEffect::Web(WebEffect::Relatch { .. }))),
        "refresh re-latches App-level browse.enabled: {fx:?}"
    );
    let mut rebuilt = false;
    while let Ok(msg) = r.ctl.try_recv() {
        if matches!(msg, DocCtl::Rebuild) {
            rebuilt = true;
        }
    }
    assert!(rebuilt, "the active document receives DocCtl::Rebuild");
}

#[test]
fn m7_quicknav_refresh_and_live_toggle_messages_are_russian() {
    let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
    let mut r = rig_with(m7_page());
    let _ = r.focus(1001);
    let fx = r.key(CoreCmd::QuicknavPrevHeading7);
    assert_eq!(spoken(&fx), ["нет предыдущего заголовка уровня 7"]);
    let fx = r.key(CoreCmd::BrowseLiveRegionsToggle);
    assert_eq!(spoken(&fx), ["объявления живых областей выключены"]);
    let fx = r.key(CoreCmd::BrowseLiveRegionsToggle);
    assert_eq!(spoken(&fx), ["объявления живых областей включены"]);
    let fx = r.key(CoreCmd::BrowseRefresh);
    assert_eq!(spoken(&fx), ["страница обновлена"]);
}
