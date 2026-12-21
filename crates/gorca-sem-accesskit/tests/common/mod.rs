// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared test helpers: a dev-only JSON loader for the golden contract fixtures (production
//! decoding lives in the 0.5b connector) and small constructors.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ops::Range;

use gorca_sem_accesskit::{
    Current, Expanded, InvalidKind, Limits, LivePoliteness, LiveProps, LiveRelevant, NameFromKind,
    NodeId, NodeProps, NodeUpdate, Orientation, PopupKind, RectF, STATE_ACTIVE, STATE_BUSY,
    STATE_COLLAPSED, STATE_DISABLED, STATE_EXPANDED, STATE_FOCUSABLE, STATE_FOCUSED,
    STATE_HAS_POPUP, STATE_HIDDEN, STATE_INVALID, STATE_MANAGES_DESCENDANTS, STATE_MIXED,
    STATE_MODAL, STATE_MULTILINE, STATE_OFFSCREEN, STATE_READ_ONLY, STATE_REQUIRED,
    STATE_SELECTABLE, STATE_SELECTED, STATE_TOGGLED, STATE_TRANSIENT, STATE_VISITED, Sort,
    TextData, TextLine, Toggled, TreeId, TreeInfo, TreeUpdate, ValueData, WindowInfo,
};
use serde_json::Value;

pub fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

pub fn fixture_update(name: &str) -> TreeUpdate {
    parse_update(&fixture(name))
}

pub fn parse_update(v: &Value) -> TreeUpdate {
    let tree = v.get("tree").map(parse_tree);
    let nodes = v
        .get("nodes")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(parse_node).collect())
        .unwrap_or_default();
    let focus = v.get("focus").and_then(Value::as_u64).map(NodeId);
    let removed = v
        .get("removed")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_u64).map(NodeId).collect())
        .unwrap_or_default();
    TreeUpdate {
        tree,
        nodes,
        focus,
        removed,
    }
}

fn u64_of(v: &Value, k: &str) -> u64 {
    v.get(k)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{k}"))
}

fn parse_tree(v: &Value) -> TreeInfo {
    let window = v.get("window").and_then(|w| {
        let origin = w.get("origin")?.as_array()?;
        let size = w.get("size")?.as_array()?;
        Some(WindowInfo {
            title: w
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            origin: (origin.first()?.as_f64()?, origin.get(1)?.as_f64()?),
            size: (size.first()?.as_f64()?, size.get(1)?.as_f64()?),
            active: w.get("active").and_then(Value::as_bool).unwrap_or(false),
        })
    });
    TreeInfo {
        id: TreeId(u64_of(v, "id")),
        root: NodeId(u64_of(v, "root")),
        app_name: v.get("app_name").and_then(Value::as_str).map(str::to_owned),
        toolkit: v.get("toolkit").and_then(Value::as_str).map(str::to_owned),
        window,
        scale: v.get("scale").and_then(Value::as_f64),
        full: v.get("full").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn parse_states(v: &Value) -> u64 {
    let mut bits = 0u64;
    for s in v.as_array().into_iter().flatten() {
        let name = s.as_str().unwrap_or("");
        let bit = match name {
            "FOCUSED" => STATE_FOCUSED,
            "FOCUSABLE" => STATE_FOCUSABLE,
            "DISABLED" => STATE_DISABLED,
            "HIDDEN" => STATE_HIDDEN,
            "SELECTED" => STATE_SELECTED,
            "TOGGLED" => STATE_TOGGLED,
            "EXPANDED" => STATE_EXPANDED,
            "COLLAPSED" => STATE_COLLAPSED,
            "READ_ONLY" => STATE_READ_ONLY,
            "REQUIRED" => STATE_REQUIRED,
            "INVALID" => STATE_INVALID,
            "BUSY" => STATE_BUSY,
            "MODAL" => STATE_MODAL,
            "MULTILINE" => STATE_MULTILINE,
            "HAS_POPUP" => STATE_HAS_POPUP,
            "ACTIVE" => STATE_ACTIVE,
            "VISITED" => STATE_VISITED,
            "OFFSCREEN" => STATE_OFFSCREEN,
            "MIXED" => STATE_MIXED,
            "SELECTABLE" => STATE_SELECTABLE,
            "TRANSIENT" => STATE_TRANSIENT,
            "MANAGES_DESCENDANTS" => STATE_MANAGES_DESCENDANTS,
            other => panic!("unknown fixture state {other}"),
        };
        bits |= bit;
    }
    bits
}

fn parse_rect(v: &Value) -> Option<RectF> {
    Some(RectF {
        x: v.get("x")?.as_f64()?,
        y: v.get("y")?.as_f64()?,
        w: v.get("w")?.as_f64()?,
        h: v.get("h")?.as_f64()?,
    })
}

fn parse_value(v: &Value) -> Option<ValueData> {
    if let Some(s) = v.as_str() {
        return Some(ValueData::Text(s.to_owned()));
    }
    if let Some(s) = v.get("text").and_then(Value::as_str) {
        return Some(ValueData::Text(s.to_owned()));
    }
    let current = v.get("current")?.as_f64()?;
    let min = v.get("min")?.as_f64()?;
    let max = v.get("max")?.as_f64()?;
    Some(ValueData::Range {
        current,
        min,
        max,
        step: v.get("step").and_then(Value::as_f64),
    })
}

fn parse_selection(v: &Value) -> Range<u32> {
    let start = v.get("start").and_then(Value::as_u64).unwrap_or(0);
    let end = v.get("end").and_then(Value::as_u64).unwrap_or(0);
    let start = u32::try_from(start).unwrap_or(u32::MAX);
    let end = u32::try_from(end).unwrap_or(u32::MAX);
    start..end
}

fn parse_text(v: &Value) -> Option<TextData> {
    let value = v.get("value")?.as_str()?.to_owned();
    let word_starts = v.get("word_starts").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_u64)
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
            .collect()
    });
    let caret = v
        .get("caret")
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    let selections = v
        .get("selections")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(parse_selection).collect())
        .unwrap_or_default();
    let lines = v.get("lines").and_then(Value::as_array).map(|a| {
        a.iter()
            .map(|l| {
                let range = l.get("range").map(parse_selection).unwrap_or(0..0);
                TextLine {
                    range,
                    text: l
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    bounds: l.get("bounds").and_then(parse_rect),
                }
            })
            .collect()
    });
    Some(TextData {
        value,
        word_starts,
        caret,
        selections,
        lines,
    })
}

fn parse_props(v: Option<&Value>) -> NodeProps {
    let Some(v) = v else {
        return NodeProps::default();
    };
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let n = |k: &str| {
        v.get(k)
            .and_then(Value::as_u64)
            .map(|x| u32::try_from(x).unwrap_or(u32::MAX))
    };
    let b = |k: &str| v.get(k).and_then(Value::as_bool);
    NodeProps {
        orientation: s("orientation").map(|x| match x {
            "horizontal" => Orientation::Horizontal,
            "vertical" => Orientation::Vertical,
            other => panic!("orientation {other}"),
        }),
        level: n("level"),
        pos_in_set: n("pos_in_set"),
        set_size: n("set_size"),
        row: n("row"),
        column: n("column"),
        row_span: n("row_span"),
        column_span: n("column_span"),
        sort: s("sort").map(|x| match x {
            "none" => Sort::None,
            "ascending" => Sort::Ascending,
            "descending" => Sort::Descending,
            "other" => Sort::Other,
            other => panic!("sort {other}"),
        }),
        live: v.get("live").map(|l| {
            let politeness = match l.get("politeness").and_then(Value::as_str).unwrap_or("off") {
                "off" => LivePoliteness::Off,
                "polite" => LivePoliteness::Polite,
                "assertive" => LivePoliteness::Assertive,
                other => panic!("politeness {other}"),
            };
            LiveProps {
                politeness,
                atomic: l.get("atomic").and_then(Value::as_bool).unwrap_or(false),
                relevant: LiveRelevant {
                    additions: l
                        .get("relevant")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("additions"))),
                    removals: l
                        .get("relevant")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("removals"))),
                    text: l
                        .get("relevant")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("text"))),
                },
                root: l.get("root").and_then(Value::as_bool).unwrap_or(false),
            }
        }),
        current: s("current").map(|x| match x {
            "no" => Current::No,
            "true" => Current::True,
            "page" => Current::Page,
            "step" => Current::Step,
            "location" => Current::Location,
            "date" => Current::Date,
            "time" => Current::Time,
            other => panic!("current {other}"),
        }),
        invalid: s("invalid").map(|x| match x {
            "true" => InvalidKind::True,
            "grammar" => InvalidKind::Grammar,
            "spelling" => InvalidKind::Spelling,
            other => panic!("invalid {other}"),
        }),
        has_popup: s("has_popup").map(|x| match x {
            "menu" => PopupKind::Menu,
            "listbox" => PopupKind::Listbox,
            "tree" => PopupKind::Tree,
            "grid" => PopupKind::Grid,
            "dialog" => PopupKind::Dialog,
            other => panic!("has_popup {other}"),
        }),
        toggled: s("toggled").map(|x| match x {
            "off" => Toggled::Off,
            "on" => Toggled::On,
            "mixed" => Toggled::Mixed,
            other => panic!("toggled {other}"),
        }),
        expanded: s("expanded").map(|x| match x {
            "collapsed" => Expanded::Collapsed,
            "expanded" => Expanded::Expanded,
            other => panic!("expanded {other}"),
        }),
        keyshortcuts: s("keyshortcuts").map(str::to_owned),
        placeholder: s("placeholder").map(str::to_owned),
        role_description: s("role_description").map(str::to_owned),
        value_text: s("value_text").map(str::to_owned),
        name_from: s("name_from").map(|x| match x {
            "none" => NameFromKind::None,
            "content" => NameFromKind::Content,
            "author" => NameFromKind::Author,
            "placeholder" => NameFromKind::Placeholder,
            other => panic!("name_from {other}"),
        }),
        multiselectable: b("multiselectable"),
        secret: b("secret"),
    }
}

fn parse_node(v: &Value) -> NodeUpdate {
    NodeUpdate {
        id: NodeId(u64_of(v, "id")),
        role: v
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("generic")
            .to_owned(),
        states: v.get("states").map_or(0, parse_states),
        unknown_state_names: 0,
        label: v.get("label").and_then(Value::as_str).map(str::to_owned),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned),
        value: v.get("value").and_then(parse_value),
        bounds: v.get("bounds").and_then(parse_rect),
        children: v
            .get("children")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_u64).map(NodeId).collect())
            .unwrap_or_default(),
        actions: v
            .get("actions")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        text: v.get("text").and_then(parse_text),
        props: parse_props(v.get("props")),
        accessible_id: v
            .get("accessible_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

pub fn limits() -> Limits {
    Limits::default()
}

pub fn tree_info(id: u64, root: u64, full: bool) -> TreeInfo {
    TreeInfo {
        id: TreeId(id),
        root: NodeId(root),
        app_name: None,
        toolkit: None,
        window: None,
        scale: None,
        full,
    }
}

pub fn window_update(id: u64, root: NodeId, children: Vec<NodeId>) -> TreeUpdate {
    let mut owner = NodeUpdate::new(root, "window");
    owner.children = children;
    TreeUpdate::new(Some(tree_info(id, root.0, true)), vec![owner])
}
