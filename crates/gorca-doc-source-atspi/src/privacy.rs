// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0002 X-10: detect a browser private/incognito window from the AT-SPI window frame.
//!
//! Neither Firefox nor Chromium exposes a private-browsing state on the document object or in
//! `Document.GetAttributes`. The signal lives on the top-level window `frame`:
//!
//! * Firefox exposes non-localized chrome DOM markers in the frame's `Collection.GetTree`
//!   (`class: private-browsing-indicator-icon` / `private-browsing-indicator-label`, or
//!   `id: reset-pbm-toolbar-button`). This is the primary, locale-independent route. The English
//!   title suffix (`Mozilla Firefox Private Browsing`) is a fallback.
//! * Chromium exposes only localized display strings: the window title gains a trailing profile
//!   suffix (`<title> - Chromium (Incognito)`), and the avatar toolbar button's name/description
//!   says Incognito. The title shape (a known browser product followed by a parenthesized suffix)
//!   is accepted for any localized suffix; the chrome labels match a list of common localized
//!   incognito strings.
//!
//! Every call is bounded by one [`Deadline`]; a hung browser or a missing Collection interface
//! yields [`Detection::Unknown`] (fail open for availability, never blocks the build), and the
//! source re-checks on the next navigation/resync.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_doc_source_api::web_attrs;
use gorca_model::WebEngine;
use gorca_rt::Deadline;

use crate::fetch;
use crate::p2p::AppConn;
use crate::roles::raw;
use crate::wire::{self, AttrInterner, PathKey, RawNode, TreeReply};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const COLLECTION: &str = "org.a11y.atspi.Collection";
/// Ancestors walked from the document web node to the browser window frame and application.
const MAX_HOPS: usize = 64;

/// Why a window frame was classified private, for logs and tests (never logs a title/name).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PrivateMark {
    /// Firefox chrome DOM class/id marker in the frame's `GetTree`.
    FirefoxChrome,
    /// Firefox window title suffix fallback.
    FirefoxTitle,
    /// Chromium window title shape `<title> - <product> (<suffix>)`.
    ChromiumTitle,
    /// Chromium chrome label (avatar name/description) matching an incognito phrase.
    ChromiumChrome,
}

/// The detected private window: its top-level window-frame AT-SPI path and the signal that
/// classified it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrivateWindow {
    pub path: String,
    pub mark: PrivateMark,
}

/// Outcome of one bounded privacy probe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Detection {
    Private(PrivateWindow),
    /// The window is not private.
    Normal,
    /// The window frame or chrome tree could not be read within the budget.
    Unknown,
}

/// Frames whose English title marks Firefox private browsing (`Mozilla Firefox Private Browsing`).
fn firefox_title_private(name: &str) -> bool {
    let name = name.trim();
    let tail = name
        .rsplit_once(" — ")
        .or_else(|| name.rsplit_once(" – "))
        .or_else(|| name.rsplit_once(" - "))
        .map_or(name, |(_, t)| t)
        .trim();
    let lower = tail.to_ascii_lowercase();
    (tail.contains("Firefox") || lower.contains("firefox")) && lower.ends_with("private browsing")
}

/// Browser product names that Chromium/Blink windows put before the parenthesized suffix. The
/// suffix itself is localized, so only the shape and the untranslated product are checked.
const BLINK_PRODUCTS: &[&str] = &[
    "Chromium",
    "Chrome",
    "Google Chrome",
    "Brave",
    "Microsoft Edge",
];

fn blink_product_tail(prefix: &str) -> bool {
    let product = prefix
        .rsplit_once(" - ")
        .or_else(|| prefix.rsplit_once(" — "))
        .or_else(|| prefix.rsplit_once(" – "))
        .map_or(prefix, |(_, p)| p)
        .trim();
    BLINK_PRODUCTS
        .iter()
        .any(|p| product.eq_ignore_ascii_case(p))
}

/// Chromium window title shape: `<title> - <product> (<localized incognito/profile label>)`.
/// A normal page title that itself ends in parentheses still has the product appended after it
/// (`News (2026) - Chromium`), so it does not end in `)` and is not matched.
fn chromium_title_private(name: &str) -> bool {
    let name = name.trim_end();
    if !name.ends_with(')') {
        return false;
    }
    let Some(open) = name.rfind(" (") else {
        return false;
    };
    let tail = &name[open + 2..name.len() - 1];
    if tail.is_empty() || tail.chars().count() > 64 || tail.contains(['(', ')']) {
        return false;
    }
    let prefix = name[..open].trim_end();
    blink_product_tail(prefix)
}

/// Common localized incognito/private-window labels in Chromium chrome (window title suffix and
/// avatar button name/description). Matched case-insensitively as a phrase, never the bare word
/// "private".
const INCOGNITO_PHRASES: &[&str] = &[
    "incognito",
    "incógnito",
    "inprivate",
    "private browsing",
    "private window",
    "navigation privée",
    "naviguer en privé",
    "navegación privada",
    "navegacion privada",
    "navegación de incógnito",
    "navegação anônima",
    "navegacao anonima",
    "navegação privada",
    "navigazione in incognito",
    "navigazione privata",
    "privates surfen",
    "inkognito",
    "privater modus",
    "приватный просмотр",
    "режим инкогнито",
    "инкогнито",
    "przeglądanie prywatne",
    "okno incognito",
    "nawigacja prywatna",
    "privát böngészés",
    "inkognitó",
    "gizli gezinme",
    "privé browsen",
    "privémodus",
    "navigatie privată",
    "mod privat",
    "soukromé prohlížení",
    "anonymní režim",
    "privátna navigácia",
    "ιδιωτική περιήγηση",
    "ανώνυμη περιήγηση",
    "プライベートブラウズ",
    "シークレット",
    "无痕",
    "隐私浏览",
    "隱私瀏覽",
    "시크릿",
    "الإبحار الخاص",
    "تصفح خاص",
];

fn is_incognito_label(text: &str) -> bool {
    let lower = text.to_lowercase();
    INCOGNITO_PHRASES.iter().any(|p| lower.contains(p))
}

fn attr_value(node: &RawNode, key: gorca_model::AttrKey) -> Option<&str> {
    node.attrs
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| &**v)
}

/// Firefox non-localized chrome markers in a window-frame `GetTree` reply.
fn firefox_chrome_marked(tree: &TreeReply) -> bool {
    for node in &tree.nodes {
        if let Some(id) = attr_value(node, web_attrs::DOM_ID)
            && id == "reset-pbm-toolbar-button"
        {
            return true;
        }
        if let Some(class) = attr_value(node, web_attrs::CLASS)
            && class
                .split_ascii_whitespace()
                .any(|t| t.starts_with("private-browsing-indicator"))
        {
            return true;
        }
    }
    false
}

/// Chromium chrome marker: a chrome node whose accessible name or description is an incognito
/// label (in practice the avatar toolbar button: name `Incognito`, description `You're
/// Incognito`, localized).
fn chromium_chrome_marked(tree: &TreeReply) -> bool {
    for node in &tree.nodes {
        if node.name.as_deref().is_some_and(is_incognito_label) {
            return true;
        }
        if let Some(desc) = attr_value(node, web_attrs::DESCRIPTION)
            && is_incognito_label(desc)
        {
            return true;
        }
    }
    false
}

/// Pure classification of one window frame, split out for unit tests and replay fixtures.
pub fn classify_window(
    engine: WebEngine,
    frame_name: Option<&str>,
    tree: Option<&TreeReply>,
) -> Option<PrivateMark> {
    match engine {
        WebEngine::Gecko => {
            if tree.is_some_and(firefox_chrome_marked) {
                Some(PrivateMark::FirefoxChrome)
            } else if frame_name.is_some_and(firefox_title_private) {
                Some(PrivateMark::FirefoxTitle)
            } else {
                None
            }
        }
        WebEngine::Blink => {
            if frame_name.is_some_and(chromium_title_private) {
                Some(PrivateMark::ChromiumTitle)
            } else if tree.is_some_and(chromium_chrome_marked) {
                Some(PrivateMark::ChromiumChrome)
            } else {
                None
            }
        }
        WebEngine::None => None,
    }
}

async fn role_of(conn: &AppConn, path: &str, dl: Deadline) -> Option<u32> {
    let m = conn
        .call(conn.next_lane(), dl, path, ACCESSIBLE, "GetRole", &())
        .await
        .ok()?;
    wire::parse_u32(m.body().data().bytes()).ok()
}

async fn parent_of(conn: &AppConn, path: &str, dl: Deadline) -> Option<(String, String)> {
    let m = conn
        .call(
            conn.next_lane(),
            dl,
            path,
            PROPERTIES,
            "Get",
            &(ACCESSIBLE, "Parent"),
        )
        .await
        .ok()?;
    wire::parse_variant_ref(m.body().data().bytes()).ok()
}

async fn name_of(conn: &AppConn, path: &str, dl: Deadline) -> Option<String> {
    let m = conn
        .call(
            conn.next_lane(),
            dl,
            path,
            PROPERTIES,
            "Get",
            &(ACCESSIBLE, "Name"),
        )
        .await
        .ok()?;
    let body = m.body();
    let s = wire::parse_variant_string(body.data().bytes()).ok()?;
    (!s.is_empty()).then(|| s.to_owned())
}

/// Walk the document's ancestors to the browser's top-level frame and classify it within
/// `budget`. Never blocks past `budget`; a call timeout yields [`Detection::Unknown`].
pub async fn detect_private_window(
    conn: &Arc<AppConn>,
    root_path: &str,
    engine: WebEngine,
    budget: Duration,
) -> Detection {
    if engine == WebEngine::None {
        return Detection::Normal;
    }
    let dl = Deadline(Instant::now() + budget);
    let mut cur = root_path.to_owned();
    let mut frame: Option<String> = None;
    let mut paths: HashMap<String, usize> = HashMap::new();
    let mut reached_top = false;
    for _ in 0..MAX_HOPS {
        if Instant::now() >= dl.0 {
            return Detection::Unknown;
        }
        let seen = paths.entry(cur.clone()).or_insert(0);
        *seen += 1;
        if *seen > 1 {
            break;
        }
        let Some(role) = role_of(conn, &cur, dl).await else {
            return if frame.is_some() {
                // The chain broke above a frame we already found: still classify it, bounded.
                break;
            } else {
                Detection::Unknown
            };
        };
        if role == raw::FRAME || role == raw::WINDOW {
            frame = Some(cur.clone());
        }
        if role == raw::APPLICATION {
            reached_top = true;
            break;
        }
        let Some((_, parent)) = parent_of(conn, &cur, dl).await else {
            if Instant::now() >= dl.0 {
                return Detection::Unknown;
            }
            break;
        };
        if parent.is_empty() || parent.ends_with("/null") || parent == cur {
            break;
        }
        cur = parent;
    }
    let Some(frame) = frame else {
        return if reached_top {
            Detection::Normal
        } else {
            Detection::Unknown
        };
    };
    if Instant::now() >= dl.0 {
        return Detection::Unknown;
    }
    // Read the frame name and the chrome tree concurrently under the same deadline. The tree
    // call is optional: the title alone can identify Chromium/Firefox private windows.
    let interner = AttrInterner::default();
    let name_fut = name_of(conn, &frame, dl);
    let tree_fut = async {
        let msg = conn
            .call(
                conn.next_lane(),
                dl,
                &frame,
                COLLECTION,
                "GetTree",
                &fetch::tree_args(),
            )
            .await
            .ok()?;
        wire::parse_get_tree(msg.body().data().bytes(), &interner).ok()
    };
    let (name, tree) = tokio::join!(name_fut, tree_fut);
    let root_name = tree.as_ref().and_then(|t| {
        PathKey::parse(&frame)
            .and_then(|k| t.nodes.iter().find(|n| n.path == k))
            .or_else(|| t.nodes.first())
            .and_then(|n| n.name.as_deref())
            .map(str::to_owned)
    });
    let had_name = name.is_some();
    let frame_name = name.or(root_name);
    match classify_window(engine, frame_name.as_deref(), tree.as_ref()) {
        Some(mark) => Detection::Private(PrivateWindow { path: frame, mark }),
        None => {
            if Instant::now() > dl.0 && tree.is_none() && !had_name {
                Detection::Unknown
            } else {
                Detection::Normal
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn node(name: &str, attrs: &[(&str, &str)]) -> RawNode {
        let interner = AttrInterner::default();
        let mut a = smallvec::SmallVec::new();
        for (k, v) in attrs {
            a.push((interner.key(k), Arc::from(*v)));
        }
        RawNode {
            path: PathKey(0),
            bus: 0,
            name: (!name.is_empty()).then(|| Arc::from(name)),
            child_count: 0,
            attrs: a,
            other_path: None,
            aliased: smallvec::SmallVec::new(),
        }
    }

    fn tree(nodes: Vec<RawNode>) -> TreeReply {
        TreeReply {
            nodes,
            buses: vec![Box::from(":1.1")],
        }
    }

    #[test]
    fn firefox_private_chrome_markers_are_recognized_and_normal_chrome_is_not() {
        let private = tree(vec![node(
            "",
            &[
                ("tag", "image"),
                ("class", "private-browsing-indicator-icon"),
            ],
        )]);
        assert_eq!(
            classify_window(WebEngine::Gecko, None, Some(&private)),
            Some(PrivateMark::FirefoxChrome)
        );
        let label = tree(vec![node(
            "Private browsing",
            &[("class", "private-browsing-indicator-label")],
        )]);
        assert_eq!(
            classify_window(WebEngine::Gecko, None, Some(&label)),
            Some(PrivateMark::FirefoxChrome)
        );
        let reset = tree(vec![node(
            "Clear Private Session",
            &[("id", "reset-pbm-toolbar-button")],
        )]);
        assert_eq!(
            classify_window(WebEngine::Gecko, None, Some(&reset)),
            Some(PrivateMark::FirefoxChrome)
        );
        let normal = tree(vec![node(
            "Back",
            &[("id", "back-button"), ("class", "toolbarbutton-1")],
        )]);
        assert_eq!(
            classify_window(
                WebEngine::Gecko,
                Some("Parity Page — Mozilla Firefox"),
                Some(&normal)
            ),
            None
        );
    }

    #[test]
    fn firefox_title_fallback_needs_the_private_suffix_after_the_product() {
        assert_eq!(
            classify_window(
                WebEngine::Gecko,
                Some("Parity Page — Mozilla Firefox Private Browsing"),
                None
            ),
            Some(PrivateMark::FirefoxTitle)
        );
        assert_eq!(
            classify_window(
                WebEngine::Gecko,
                Some("Private Browsing Tips — Mozilla Firefox"),
                None
            ),
            None
        );
        assert_eq!(
            classify_window(
                WebEngine::Gecko,
                Some("Parity Page — Mozilla Firefox"),
                None
            ),
            None
        );
    }

    #[test]
    fn chromium_title_shape_is_locale_independent_and_does_not_match_page_parentheses() {
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Parity Page - Chromium (Incognito)"),
                None
            ),
            Some(PrivateMark::ChromiumTitle)
        );
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Parity Page - Chromium (Navigation privée)"),
                None
            ),
            Some(PrivateMark::ChromiumTitle)
        );
        assert_eq!(
            classify_window(WebEngine::Blink, Some("Chromium (Inkognito)"), None),
            Some(PrivateMark::ChromiumTitle)
        );
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Parity Page - Google Chrome (InPrivate)"),
                None
            ),
            Some(PrivateMark::ChromiumTitle)
        );
        assert_eq!(
            classify_window(WebEngine::Blink, Some("Parity Page - Chromium"), None),
            None
        );
        assert_eq!(
            classify_window(WebEngine::Blink, Some("News (2026) - Chromium"), None),
            None
        );
        assert_eq!(
            classify_window(WebEngine::Blink, Some("My (Incognito) - Chromium"), None),
            None
        );
        // A page title that imitates the private suffix still has the browser product appended.
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Song - Chromium (Incognito) - Chromium"),
                None
            ),
            None
        );
        // An unrelated product with a parenthesized page suffix is not a Blink private window.
        assert_eq!(
            classify_window(WebEngine::Blink, Some("Notes (work) - Gedit"), None),
            None
        );
    }

    #[test]
    fn chromium_chrome_avatar_label_is_a_localized_fallback() {
        let private = tree(vec![
            node("You", &[("class", "AvatarToolbarButton")]),
            node(
                "Incognito",
                &[
                    ("class", "AvatarToolbarButton"),
                    ("description", "You're Incognito"),
                ],
            ),
        ]);
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Parity Page - Chromium"),
                Some(&private)
            ),
            Some(PrivateMark::ChromiumChrome)
        );
        let french = tree(vec![node(
            "Navigation privée",
            &[("class", "AvatarToolbarButton")],
        )]);
        assert_eq!(
            classify_window(WebEngine::Blink, Some("Page - Chromium"), Some(&french)),
            Some(PrivateMark::ChromiumChrome)
        );
        let normal = tree(vec![node("You", &[("class", "AvatarToolbarButton")])]);
        assert_eq!(
            classify_window(
                WebEngine::Blink,
                Some("Parity Page - Chromium"),
                Some(&normal)
            ),
            None
        );
    }
}
