// SPDX-License-Identifier: GPL-3.0-or-later
//! Click-handler owners, editable blocks and application ancestors in the browse reader. The
//! fixtures are plain generic blocks; the engine's default action name rides in an attribute the
//! way the document source delivers it.

use super::*;
use crate::browse::commands::in_application;

/// A generic block of the page: `Panel` with a block display, and the engine's default action
/// name when given (`click` on an owner, `clickAncestor` on its descendants).
fn generic_block(id: u64, local: Option<u64>, action: Option<&str>) -> SrcNode {
    let mut n = block(src(id, Role::Panel, local));
    if let Some(a) = action {
        n.attrs.push((web_attrs::DEFAULT_ACTION, Arc::from(a)));
    }
    n
}

fn publish_nodes(r: &mut Rig, deltas: Vec<DocDelta>, rev: u64) {
    let out = r.tr.apply(&mut r.writer, deltas).unwrap();
    r.writer.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
}

/// The page of the click-handler tests, below the standard page:
///   tile (click) "Open the tile"
///   card (click) > span (clickAncestor) "Card caption"
///   plain block "Plain block"
///   h2 (click) "Clicky heading"
///   outer (click) > inner (click) "Nested text"
///   deep (click) > 10 plain wrappers > "Deep text"
fn with_click_owners(r: &mut Rig) {
    r.focus(1002);
    let mut h = block(src(47, Role::Heading, Some(1047)));
    h.attrs.push((web_attrs::LEVEL, Arc::from("2")));
    h.attrs
        .push((web_attrs::DEFAULT_ACTION, Arc::from("click")));
    // The span is a descendant of an owner: the engine says `clickAncestor`, which is not a click
    // handler of its own.
    let mut span = src(43, Role::Panel, None);
    span.attrs
        .push((web_attrs::DEFAULT_ACTION, Arc::from("clickAncestor")));
    let mut nodes = vec![
        generic_block(40, Some(1040), Some("click")),
        run(41, "Open the tile"),
        generic_block(42, Some(1042), Some("click")),
        span,
        run(44, "Card caption"),
        generic_block(45, Some(1045), None),
        run(46, "Plain block"),
        h,
        run(48, "Clicky heading"),
        generic_block(49, Some(1049), Some("click")),
        generic_block(50, Some(1050), Some("click")),
        run(51, "Nested text"),
        generic_block(60, Some(1060), Some("click")),
    ];
    for i in 0..10 {
        nodes.push(generic_block(61 + i, None, None));
    }
    nodes.push(run(80, "Deep text"));
    let mut deltas = vec![
        DocDelta::Upsert(nodes),
        kids(1, &[2, 4, 9, 11, 13, 40, 42, 45, 47, 49, 60]),
        kids(40, &[41]),
        kids(42, &[43]),
        kids(43, &[44]),
        kids(45, &[46]),
        kids(47, &[48]),
        kids(49, &[50]),
        kids(50, &[51]),
        kids(60, &[61]),
    ];
    for i in 0..9 {
        deltas.push(kids(61 + i, &[62 + i]));
    }
    deltas.push(kids(70, &[80]));
    deltas.push(DocDelta::Settled { batch: 2 });
    publish_nodes(r, deltas, 2);
}

fn act_node(fx: &ReaderEffects) -> Option<DocNodeId> {
    effects_web(fx).iter().find_map(|a| {
        if let WebEffect::Act {
            act: DocAction::Activate(act),
            node,
            ..
        } = a
            && act.intent == gorca_model::ActivateIntent::Primary
        {
            Some(*node)
        } else {
            None
        }
    })
}

#[test]
fn quick_nav_clickable_stops_at_owners_only_and_says_clickable_once() {
    let mut r = rig();
    with_click_owners(&mut r);
    // The standard page has a link first: a link is not a click owner (its action is `jump`).
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["clickable Open the tile"]);
    // The card's span is a `clickAncestor` descendant: not a stop of its own.
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["clickable Card caption"]);
    // A heading owner is announced as a heading: its role is the announcement.
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["heading level 2 Clicky heading"]);
    // The outermost owner of a nested run says it, once.
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["clickable Nested text"]);
    // The inner owner starts where the outer one does: the next stop is the deep owner.
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["clickable Deep text"]);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["no next clickable"]);
    let fx = r.key(CoreCmd::QuicknavPrevClickable);
    assert_ne!(spoken(&fx), ["no previous clickable"]);
    // Walked from the top, neither the plain block nor the link is ever a stop.
    r.focus(1002);
    let mut seen = Vec::new();
    for _ in 0..8 {
        let fx = r.key(CoreCmd::QuicknavNextClickable);
        seen.extend(spoken(&fx));
    }
    assert!(!seen.iter().any(|s| s.contains("Plain block")), "{seen:?}");
    assert!(!seen.iter().any(|s| s.contains("the docs")), "{seen:?}");
}

#[test]
fn reading_a_line_says_clickable_for_a_bare_owner_and_not_for_a_plain_block() {
    let mut r = rig();
    with_click_owners(&mut r);
    r.key(CoreCmd::QuicknavNextClickable);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["clickable Card caption"]);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["Plain block"], "no handler: no word");
}

#[test]
fn enter_clicks_the_click_owner_even_many_wrappers_above_the_cursor() {
    let mut r = rig();
    with_click_owners(&mut r);
    // On the tile's text: the owner is the click target.
    place_cursor(&mut r, 41);
    let owner = r.join.get(nk(1040)).unwrap().1;
    assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), Some(owner));
    // On the card's span text: the owner is two levels up.
    place_cursor(&mut r, 44);
    let owner = r.join.get(nk(1042)).unwrap().1;
    assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), Some(owner));
    // Ten wrappers between the text and the owner: further than a control is looked for, the
    // owner is still found (and the document never is).
    place_cursor(&mut r, 80);
    let owner = r.join.get(nk(1060)).unwrap().1;
    assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), Some(owner));
    // A plain block with no owner above it: the innermost object is asked (the source does
    // nothing when the engine names no action for it).
    place_cursor(&mut r, 46);
    let plain = r.join.get(nk(1045)).unwrap().1;
    assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), Some(plain));
}

fn button(id: u64, local: u64, name: &str) -> SrcNode {
    let mut b = src(id, Role::Button, Some(local));
    b.states |= StateSet::FOCUSABLE;
    b.name = Some(Arc::from(name));
    b
}

fn application(id: u64, local: u64) -> SrcNode {
    let mut a = generic_block(id, Some(local), None);
    a.role = Role::Application;
    a.synth_role = gorca_model::SemRole::Application;
    a
}

/// The page of the application tests, below the standard page:
///   app > p "Board intro" + button "Board action"
///   plain div > button "Outside action"
///   app2 > nested document > button "Inner action"
fn with_applications(r: &mut Rig) {
    r.focus(1002);
    let mut frame = block(src(87, Role::DocumentWeb, Some(1087)));
    frame.name = Some(Arc::from("Inner doc"));
    publish_nodes(
        r,
        vec![
            DocDelta::Upsert(vec![
                application(80, 1080),
                block(src(81, Role::Paragraph, None)),
                run(83, "Board intro"),
                button(82, 1082, "Board action"),
                generic_block(84, None, None),
                button(85, 1085, "Outside action"),
                application(86, 1086),
                frame,
                button(88, 1088, "Inner action"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 80, 84, 86]),
            kids(80, &[81, 82]),
            kids(81, &[83]),
            kids(84, &[85]),
            kids(86, &[87]),
            kids(87, &[88]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1082, Role::Button, "Board action", StateSet::FOCUSABLE),
                snap(1085, Role::Button, "Outside action", StateSet::FOCUSABLE),
                snap(1088, Role::Button, "Inner action", StateSet::FOCUSABLE),
                snap(1080, Role::Application, "", StateSet::empty()),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
}

#[test]
fn a_focus_inside_an_application_container_is_application_focus_mode() {
    let mut r = rig();
    with_applications(&mut r);
    // Outside any application: a button browses.
    r.focus(1085);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    // Inside role=application, a child of the container: application focus mode.
    r.focus(1082);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Application,
                ..
            }
        ),
        "{:?}",
        r.mode()
    );
    // Only the toggle leaves it: Escape reaches the page.
    let before = r.mode();
    r.key(CoreCmd::BrowseEscape);
    assert_eq!(r.mode(), before);
}

#[test]
fn the_application_walk_covers_every_ancestor_and_stops_at_the_document() {
    let mut r = rig();
    with_applications(&mut r);
    let id = |l: u64| r.join.get(nk(l)).unwrap().1;
    let (app1, inside, outside, frame, inner) = (id(1080), id(1082), id(1085), id(1087), id(1088));
    let doc = r.docs.get(DocId(1)).unwrap();
    doc.read.with(|d| {
        assert!(in_application(d, app1), "the container itself");
        assert!(in_application(d, inside), "a child");
        assert!(!in_application(d, outside), "a sibling subtree");
        assert!(
            !in_application(d, d.root().unwrap()),
            "the document is never inside"
        );
        // A nested document is the boundary: an application above it does not reach in, and the
        // nested document itself is not "in" the application.
        assert!(!in_application(d, frame));
        assert!(!in_application(d, inner));
        // A grandchild (the paragraph's text) counts too.
        let text = d
            .preorder()
            .find(|n| {
                d.node(*n)
                    .and_then(|v| v.data)
                    .is_some_and(|m| m.src == Some(SrcNodeId(83)))
            })
            .unwrap();
        assert!(in_application(d, text), "a grandchild");
    });
}

/// A `contenteditable` host as the engines export it: a generic block (or, for a `<section>`, the
/// region landmark) that is focusable and editable, with the DOM tag as an attribute.
fn editable_host(id: u64, local: u64, tag: &str, name: &str, extra: StateSet) -> SrcNode {
    let mut n = generic_block(id, Some(local), None);
    n.states |= StateSet::FOCUSABLE | StateSet::EDITABLE | extra;
    n.attrs.push((web_attrs::TAG, Arc::from(tag)));
    n.name = Some(Arc::from(name));
    n
}

fn with_editable_blocks(r: &mut Rig) {
    r.focus(1002);
    // A line of the host: the engines give it `editable` but never `focusable`.
    let mut line = generic_block(92, None, None);
    line.states |= StateSet::EDITABLE;
    line.attrs.push((web_attrs::TAG, Arc::from("div")));
    publish_nodes(
        r,
        vec![
            DocDelta::Upsert(vec![
                editable_host(90, 1090, "div", "Message block", StateSet::empty()),
                run(91, "Draft message"),
                editable_host(93, 1093, "span", "Notes block", StateSet::empty()),
                line,
                run(94, "First note line"),
                editable_host(95, 1095, "div", "Locked block", StateSet::READ_ONLY),
                run(96, "Locked content"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 90, 93, 95]),
            kids(90, &[91]),
            kids(93, &[92]),
            kids(92, &[94]),
            kids(95, &[96]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
}

#[test]
fn an_editable_generic_block_is_an_edit_field_for_quick_nav_and_not_its_lines() {
    let mut r = rig();
    with_editable_blocks(&mut r);
    // E from the top: the standard page's own edit first, then the two hosts; the read-only one
    // and the editable line are not fields.
    r.focus(1002);
    let mut said = Vec::new();
    for _ in 0..4 {
        let fx = r.key(CoreCmd::QuicknavNextEdit);
        said.extend(spoken(&fx));
    }
    assert!(said[0].contains("Name"), "{said:?}");
    assert!(
        said[1].contains("edit") && said[1].contains("Draft message"),
        "{said:?}"
    );
    assert!(
        said[2].contains("edit") && said[2].contains("First note line"),
        "{said:?}"
    );
    assert_eq!(said[3], "no next edit field", "{said:?}");
    // Form fields (F) find the same hosts.
    r.focus(1002);
    let mut forms = Vec::new();
    for _ in 0..3 {
        forms.extend(spoken(&r.key(CoreCmd::QuicknavNextFormField)));
    }
    assert!(
        forms.iter().filter(|s| s.contains("Draft message")).count() == 1,
        "{forms:?}"
    );
}

/// Review probes (2026-10-27). Each one fails on 90aa7cfc.
mod review_probes {
    use super::*;

    /// NVDA (`ia2Web.py`): an ARIA `role=document` is a `Document` whose read-only state creates
    /// its own browse-mode tree interceptor; `role=application` never does. The walk of
    /// `_isNVDAObjectInApplication` stops at that inner document (it is the buffer's root), so a
    /// link in a mail body (`application > document > link`, the Gmail pattern) browses.
    #[test]
    fn probe_a_document_role_inside_an_application_is_a_browse_boundary() {
        let mut r = rig();
        r.focus(1002);
        let mut body = block(src(91, Role::Document, Some(1091)));
        body.name = Some(Arc::from("Message body"));
        publish_nodes(
            &mut r,
            vec![
                DocDelta::Upsert(vec![
                    application(90, 1090),
                    body,
                    button(92, 1092, "Message link"),
                ]),
                kids(1, &[2, 4, 9, 11, 13, 90]),
                kids(90, &[91]),
                kids(91, &[92]),
                DocDelta::Settled { batch: 2 },
            ],
            2,
        );
        r.mirror.apply(
            SnapshotBatch {
                nodes: vec![snap(
                    1092,
                    Role::Button,
                    "Message link",
                    StateSet::FOCUSABLE,
                )],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let inner = r.join.get(nk(1092)).unwrap().1;
        let doc = r.docs.get(DocId(1)).unwrap();
        assert!(
            !doc.read.with(|d| in_application(d, inner)),
            "role=document inside role=application is its own browse document (NVDA)"
        );
    }

    /// The 64-hop fallback of `activation_target` does not stop at a nested document: Enter on
    /// text inside an iframe document with nothing to click in it clicks a click owner of the
    /// OUTER document (a wrapper around the iframe, or an app's root container).
    #[test]
    fn probe_enter_in_a_nested_document_never_clicks_an_owner_of_the_outer_document() {
        let mut r = rig();
        r.focus(1002);
        let mut frame = block(src(96, Role::DocumentWeb, Some(1096)));
        frame.name = Some(Arc::from("Framed"));
        publish_nodes(
            &mut r,
            vec![
                DocDelta::Upsert(vec![
                    generic_block(95, Some(1095), Some("click")),
                    frame,
                    block(src(97, Role::Paragraph, None)),
                    run(98, "Framed text"),
                ]),
                kids(1, &[2, 4, 9, 11, 13, 95]),
                kids(95, &[96]),
                kids(96, &[97]),
                kids(97, &[98]),
                DocDelta::Settled { batch: 2 },
            ],
            2,
        );
        place_cursor(&mut r, 98);
        let outer = r.join.get(nk(1095)).unwrap().1;
        assert_ne!(
            act_node(&r.key(CoreCmd::BrowseActivate)),
            Some(outer),
            "the click owner lies outside the cursor's document"
        );
        // Review r2: nothing at all is clicked (the paragraph has no object, the frame ends the walk).
        place_cursor(&mut r, 98);
        assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), None);
    }

    /// The fallback walk looks for click owners only: a link nine wrappers above the text (an
    /// `<a>` card) is skipped and an outer click owner (a list with a delegated handler, an app
    /// root) is clicked instead of the link.
    #[test]
    fn probe_enter_deep_inside_a_link_card_never_clicks_an_owner_above_the_link() {
        let mut r = rig();
        r.focus(1002);
        let mut link = src(101, Role::Link, Some(1101));
        link.states |= StateSet::FOCUSABLE;
        link.name = Some(Arc::from("Card link"));
        let mut nodes = vec![generic_block(100, Some(1100), Some("click")), link];
        for i in 0..9 {
            nodes.push(generic_block(110 + i, None, None));
        }
        nodes.push(run(130, "Card link text"));
        let mut deltas = vec![
            DocDelta::Upsert(nodes),
            kids(1, &[2, 4, 9, 11, 13, 100]),
            kids(100, &[101]),
            kids(101, &[110]),
        ];
        for i in 0..8 {
            deltas.push(kids(110 + i, &[111 + i]));
        }
        deltas.push(kids(118, &[130]));
        deltas.push(DocDelta::Settled { batch: 2 });
        publish_nodes(&mut r, deltas, 2);
        place_cursor(&mut r, 130);
        let owner = r.join.get(nk(1100)).unwrap().1;
        assert_ne!(
            act_node(&r.key(CoreCmd::BrowseActivate)),
            Some(owner),
            "the link is nearer than the outer click owner"
        );
        // Review r2: and it is the link itself, for the right reason.
        place_cursor(&mut r, 130);
        let link = r.join.get(nk(1101)).unwrap().1;
        assert_eq!(act_node(&r.key(CoreCmd::BrowseActivate)), Some(link));
    }
}

// ---------------------------------------------------------------------------------------------
// Review round 2: activation the NVDA way, document boundaries, report.clickable

/// Enter activates the INNERMOST node with an object at the cursor (NVDA `doAction()` on the
/// object at the cursor; Gecko and Blink dispatch the click on that element, so a delegated
/// handler sees the right target), never the owner on account of being the owner.
#[test]
fn enter_clicks_the_innermost_node_with_an_object_not_the_owner_above_it() {
    let mut r = rig();
    r.focus(1002);
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![
                generic_block(200, Some(1200), Some("click")),
                generic_block(201, Some(1201), None),
                run(202, "Row text"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 200]),
            kids(200, &[201]),
            kids(201, &[202]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    place_cursor(&mut r, 202);
    let row = r.join.get(nk(1201)).unwrap().1;
    let owner = r.join.get(nk(1200)).unwrap().1;
    let target = act_node(&r.key(CoreCmd::BrowseActivate));
    assert_eq!(target, Some(row), "the click lands where the cursor is");
    assert_ne!(target, Some(owner));
}

/// A React-style root container owns a listener (`click`, `mousedown` and `mouseup` listeners all
/// count for Gecko, and React 17+ puts them on the root). Plain text under it must never click
/// the root.
#[test]
fn a_root_container_with_a_listener_is_never_the_target_for_plain_text() {
    let mut r = rig();
    r.focus(1002);
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![
                generic_block(210, Some(1210), Some("click")),
                generic_block(211, Some(1211), None),
                block(src(212, Role::Paragraph, Some(1212))),
                run(213, "Plain article text"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 210]),
            kids(210, &[211]),
            kids(211, &[212]),
            kids(212, &[213]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    place_cursor(&mut r, 213);
    let root = r.join.get(nk(1210)).unwrap().1;
    let target = act_node(&r.key(CoreCmd::BrowseActivate));
    assert_ne!(target, Some(root), "never the root container");
    assert_eq!(target, r.join.get(nk(1212)).map(|j| j.1), "the paragraph");
}

/// A nearer link beats an owner further up, whatever the depth, and a walk never leaves its
/// document (the owner of an iframe's holder, the root of the outer page).
#[test]
fn the_nearest_link_wins_and_no_walk_crosses_a_document() {
    let mut r = rig();
    r.focus(1002);
    let mut frame = block(src(221, Role::DocumentWeb, Some(1221)));
    frame.name = Some(Arc::from("Inner page"));
    let mut link = src(224, Role::Link, Some(1224));
    link.states |= StateSet::FOCUSABLE;
    link.name = Some(Arc::from("Inner link"));
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![
                generic_block(220, Some(1220), Some("click")),
                frame,
                block(src(222, Role::Paragraph, Some(1222))),
                run(223, "Inside the frame"),
                link,
                run(225, "Inner link text"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 220]),
            kids(220, &[221]),
            kids(221, &[222, 224]),
            kids(222, &[223]),
            kids(224, &[225]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    let outer = r.join.get(nk(1220)).unwrap().1;
    // Text in the frame: the paragraph is the target, the owner outside the frame is not above
    // the cursor's document.
    place_cursor(&mut r, 223);
    let target = act_node(&r.key(CoreCmd::BrowseActivate));
    assert_eq!(target, r.join.get(nk(1222)).map(|j| j.1));
    assert_ne!(target, Some(outer));
    // The link inside the frame is the nearest control.
    place_cursor(&mut r, 225);
    let target = act_node(&r.key(CoreCmd::BrowseActivate));
    assert_eq!(target, r.join.get(nk(1224)).map(|j| j.1));
    assert_ne!(target, Some(outer));
}

/// An ARIA document inside an application browses (NVDA gives it its own tree interceptor): a
/// focus on a control in it is browse mode and Escape needs no toggle.
#[test]
fn a_focus_in_a_document_inside_an_application_browses() {
    let mut r = rig();
    r.focus(1002);
    let mut body = block(src(231, Role::Document, Some(1231)));
    body.name = Some(Arc::from("Message body"));
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![
                application(230, 1230),
                body,
                button(232, 1232, "Reply"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 230]),
            kids(230, &[231]),
            kids(231, &[232]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(1232, Role::Button, "Reply", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(1232);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
}

/// `report.clickable = false` drops the word and nothing else.
#[test]
fn report_clickable_off_says_nothing_about_clickable_and_keeps_the_rest() {
    let mut r = rig();
    with_click_owners(&mut r);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["clickable Open the tile"]);
    Arc::make_mut(&mut r.reader.cmd.effective).report.clickable = false;
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert_eq!(spoken(&fx), ["Open the tile"]);
    // Headings and links keep their role words.
    let fx = r.key(CoreCmd::QuicknavNextHeading);
    assert!(spoken(&fx)[0].contains("heading"), "{:?}", spoken(&fx));
}

// ---------------------------------------------------------------------------------------------
// Review round 2: the clickable quick navigation reads paragraphs and headings lazily

fn lazy_paragraph(id: u64, local: u64, action: &str) -> SrcNode {
    let mut n = block(src(id, Role::Paragraph, Some(local)));
    n.attrs.push((web_attrs::DEFAULT_ACTION, Arc::from(action)));
    n
}

fn probe_request(fx: &ReaderEffects) -> Option<(u32, usize)> {
    effects_web(fx).iter().find_map(|w| {
        if let WebEffect::ProbeActions { req, nodes, .. } = w {
            Some((*req, nodes.len()))
        } else {
            None
        }
    })
}

fn with_lazy_paragraphs(r: &mut Rig) {
    r.focus(1002);
    publish_nodes(
        r,
        vec![
            DocDelta::Upsert(vec![
                lazy_paragraph(300, 1300, "lazy"),
                run(301, "First lazy text"),
                lazy_paragraph(302, 1302, "lazy"),
                run(303, "Second lazy text"),
                lazy_paragraph(304, 1304, "lazy"),
                run(305, "Third lazy text"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 300, 302, 304]),
            kids(300, &[301]),
            kids(302, &[303]),
            kids(304, &[305]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
}

/// Paragraphs and headings are not asked in the build: Z asks for the ones ahead (deadline), and
/// goes on with the answer.
#[test]
fn the_clickable_key_reads_the_paragraphs_ahead_and_stops_at_the_owner_they_hold() {
    let mut r = rig();
    with_lazy_paragraphs(&mut r);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    let (req, asked) = probe_request(&fx).expect("the lazy paragraphs ahead are probed");
    assert_eq!(asked, 3);
    assert!(spoken(&fx).is_empty(), "nothing is said before the answer");
    // The source answers: the second paragraph owns a handler (pushed), the others have none
    // (named in the answer).
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![lazy_paragraph(302, 1302, "click")]),
            DocDelta::Settled { batch: 3 },
        ],
        3,
    );
    let none = vec![
        r.join.get(nk(1300)).unwrap().1,
        r.join.get(nk(1304)).unwrap().1,
    ];
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Probed {
            doc: DocId(1),
            req,
            none,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["clickable Second lazy text"]);
}

/// A source that does not answer must not leave the key silent.
#[test]
fn a_probe_nobody_answers_ends_with_the_search_over_what_is_known() {
    let mut r = rig();
    with_lazy_paragraphs(&mut r);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert!(probe_request(&fx).is_some());
    r.now += Duration::from_millis(400);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert_eq!(spoken(&fx), ["no next clickable"]);
}

/// Known owners and "none" answers are never asked twice.
#[test]
fn nothing_is_probed_when_everything_ahead_is_known() {
    let mut r = rig();
    r.focus(1002);
    publish_nodes(
        &mut r,
        vec![
            DocDelta::Upsert(vec![
                lazy_paragraph(310, 1310, "none"),
                run(311, "Known plain"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 310]),
            kids(310, &[311]),
            DocDelta::Settled { batch: 2 },
        ],
        2,
    );
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    assert!(probe_request(&fx).is_none());
    assert_eq!(spoken(&fx), ["no next clickable"]);
}

/// A press that scans for more than 250 ms plays the busy cue once: no words, no partial result.
#[test]
fn a_clickable_press_that_scans_long_plays_the_busy_cue_once() {
    let mut r = rig();
    with_lazy_paragraphs(&mut r);
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    let (req, _) = probe_request(&fx).expect("probed");
    assert!(
        !fx.iter().any(|e| matches!(e, ReaderEffect::Cue(_))),
        "not yet"
    );
    // The first answer comes late and names nothing: the scan goes on.
    r.now += Duration::from_millis(300);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Probed {
            doc: DocId(1),
            req,
            none: Vec::new(),
        }),
        r.now,
    );
    assert!(probe_request(&fx).is_some(), "the scan goes on");
    let cues = fx
        .iter()
        .filter(|e| matches!(e, ReaderEffect::Cue(gorca_output_api::CueId::Busy)))
        .count();
    assert_eq!(cues, 1);
    assert!(spoken(&fx).is_empty(), "no words, no partial result");
}

#[test]
fn the_busy_cue_follows_sounds_enabled() {
    let mut r = rig();
    with_lazy_paragraphs(&mut r);
    std::sync::Arc::make_mut(&mut r.reader.cmd.effective)
        .sounds
        .enabled = false;
    let fx = r.key(CoreCmd::QuicknavNextClickable);
    let (req, _) = probe_request(&fx).expect("probed");
    r.now += Duration::from_millis(300);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Probed {
            doc: DocId(1),
            req,
            none: Vec::new(),
        }),
        r.now,
    );
    assert!(
        probe_request(&fx).is_some(),
        "the scan still runs without its cue"
    );
    assert!(
        !fx.iter().any(|e| matches!(e, ReaderEffect::Cue(_))),
        "the direct Busy cue is gated by sounds.enabled"
    );
}
