// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pure Telegram Web rules (class tokens -> derived values), kept host-testable so the guest
//! stays a thin adapter over the model reads.

use crate::chat::has_class;

/// `Select::Off` / `Select::On` registry codes (`gorca-model`, `SemRole` group `select`).
pub const SELECT_OFF: u16 = 1;
pub const SELECT_ON: u16 = 2;

/// The selection state of a message row: `Some(On|Off)` in selection mode, `None` outside it.
/// A selected row in selection mode is `On`; in selection mode but not selected is `Off`.
pub fn selection_code(row_class: &str, ancestor_in_mode: bool) -> Option<u16> {
    let in_mode = ancestor_in_mode || has_class(row_class, "is-in-selection-mode");
    if !in_mode {
        return None;
    }
    Some(if has_class(row_class, "is-selected") {
        SELECT_ON
    } else {
        SELECT_OFF
    })
}

/// True for the class attribute of an `EmbeddedMessage` reply/quote block.
pub fn is_quote_class(class: &str) -> bool {
    has_class(class, "EmbeddedMessage")
}

/// Roles that are genuine selection controls (`gorca-model` registry): a real checkbox, radio,
/// switch or checkable menu item is left to the engine that exposes it. Web A's
/// `.message-select-control` is a decorative div with an icon (no role, no checked state, no
/// pointer events of its own); it must be hidden instead of announced as an unnamed section or
/// graphic. A native control is never hidden here.
pub fn is_native_check_role(role: u16) -> bool {
    matches!(role, 11 | 43 | 44 | 51 | 64)
}

/// `SemFlags::FOCUSABLE` / `CLICKABLE` and the structural focus bits of the state word a plugin
/// reads through `model::states`.
const STATE_FOCUSABLE: u64 = 1 << 7;
const STATE_CLICKABLE: u64 = 1 << 22;
const STATE_STRUCT_FOCUSABLE: u64 = 1 << 35;
const STATE_STRUCT_FOCUSED: u64 = 1 << 36;

/// Roles of controls the user operates (`SemRole::is_interactive`): a `.message-select-control`
/// rendered as one of these is a real control and is kept, whatever its class says.
pub fn is_interactive_role(role: u16) -> bool {
    matches!(
        role,
        8 | 11 | 14 | 31 | 42 | 43 | 44 | 51 | 59 | 61 | 62 | 64 | 65 | 70 | 71
    )
}

/// True when the state word shows an action or keyboard focus on the node.
pub fn has_action_or_focus(states: u64) -> bool {
    states & (STATE_FOCUSABLE | STATE_CLICKABLE | STATE_STRUCT_FOCUSABLE | STATE_STRUCT_FOCUSED)
        != 0
}

/// True when a `.message-select-control` node is decorative and should be hidden: a role-less
/// node with no action or focus, or a non-interactive role (generic div, image/svg, text) with
/// no action or focus. A real interactive control (button, link, check/radio/switch, menu item,
/// text box) or any node carrying a click action or focus is never hidden.
pub fn decorative_select_control(role: Option<u16>, states: u64) -> bool {
    if has_action_or_focus(states) {
        return false;
    }
    match role {
        Some(r) => !is_interactive_role(r),
        None => true,
    }
}

/// The text a link without an observed name should be called: its own non-empty name first, else
/// the trimmed text of its subtree (`@mention`, the sender name), joined by spaces and cut to
/// `max` characters. `None` when nothing readable is found.
pub fn link_text(own_name: Option<&str>, parts: &[&str], max: usize) -> Option<String> {
    if own_name.is_some_and(|n| !n.trim().is_empty()) {
        return None;
    }
    let mut out = String::new();
    for p in parts {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(p);
        if out.chars().count() >= max {
            break;
        }
    }
    let out = out.trim();
    (!out.is_empty()).then(|| out.chars().take(max).collect())
}

/// The selection toolbar is announced only while it is shown (`shown` and not `hidden`).
pub fn toolbar_shown(class: &str) -> bool {
    has_class(class, "shown") && !has_class(class, "hidden")
}

/// A real Telegram button that can be the unnamed voice-message transcribe control: the
/// `Button default primary` div or a button carrying the transcribe icon class.
pub fn transcribe_candidate(class: &str) -> bool {
    has_class(class, "icon-transcribe")
        || (has_class(class, "Button")
            && has_class(class, "default")
            && has_class(class, "primary"))
}

/// True for the play control of a voice message (`button.toggle-play`).
pub fn is_toggle_play(class: &str) -> bool {
    has_class(class, "toggle-play")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_state_requires_selection_mode() {
        assert_eq!(
            selection_code("Message is-in-selection-mode is-selected", false),
            Some(SELECT_ON)
        );
        assert_eq!(
            selection_code("Message is-in-selection-mode", false),
            Some(SELECT_OFF)
        );
        assert_eq!(selection_code("Message is-selected", false), None);
        assert_eq!(selection_code("Message", false), None);
        assert_eq!(selection_code("Message is-selected", true), Some(SELECT_ON));
        assert_eq!(selection_code("Message", true), Some(SELECT_OFF));
        assert_eq!(selection_code("Message own", false), None);
    }

    #[test]
    fn decorative_select_controls_are_hidden_and_real_controls_kept() {
        // Web A: a role-less node or a div/graphic/text with no action or focus is decorative.
        assert!(decorative_select_control(None, 0));
        assert!(decorative_select_control(Some(1), 0));
        assert!(decorative_select_control(Some(29), 0));
        assert!(decorative_select_control(Some(81), 0));
        // A real engine checkbox/radio/switch/menuitem-check/button/link is left as it is.
        for role in [8, 11, 14, 31, 42, 43, 44, 51, 59, 61, 62, 64, 65, 70, 71] {
            assert!(is_interactive_role(role));
            assert!(!decorative_select_control(Some(role), 0), "role {role}");
        }
        for role in [11, 43, 44, 51, 64] {
            assert!(is_native_check_role(role));
        }
        // A role-less or generic node that carries an action or focus is a real control too.
        assert!(!decorative_select_control(None, STATE_CLICKABLE));
        assert!(!decorative_select_control(None, STATE_FOCUSABLE));
        assert!(!decorative_select_control(None, STATE_STRUCT_FOCUSED));
        assert!(!decorative_select_control(Some(1), STATE_CLICKABLE));
        assert!(!decorative_select_control(Some(1), STATE_STRUCT_FOCUSABLE));
    }

    #[test]
    fn link_text_fills_an_empty_name_from_its_subtree_only() {
        assert_eq!(
            link_text(None, &["@bob_example"], 160).as_deref(),
            Some("@bob_example")
        );
        assert_eq!(
            link_text(None, &["Alice", "Example"], 160).as_deref(),
            Some("Alice Example")
        );
        assert_eq!(link_text(None, &["", "  "], 160), None);
        assert_eq!(link_text(Some("Alice"), &["Alice Example"], 160), None);
        assert_eq!(link_text(None, &["@a"], 160).as_deref(), Some("@a"));
        let long = "x".repeat(300);
        assert_eq!(
            link_text(None, &[&long], 160).map(|s| s.chars().count()),
            Some(160)
        );
    }

    #[test]
    fn quote_titles_and_selector_classes() {
        assert!(is_quote_class(
            "DbUwzy9t peer-color-4 Cm9Nsgvf EmbeddedMessage no-selection"
        ));
        assert!(is_quote_class("EmbeddedMessage is-quote"));
        assert!(!is_quote_class("message-title"));
        assert!(toolbar_shown("MessageSelectToolbar with-composer shown"));
        assert!(!toolbar_shown("MessageSelectToolbar with-composer hidden"));
        assert!(!toolbar_shown("MessageSelectToolbar"));
        assert!(!toolbar_shown(
            "MessageSelectToolbar with-composer shown hidden"
        ));
        assert!(is_toggle_play(
            "Button toggle-play smaller primary round has-ripple"
        ));
        assert!(!is_toggle_play("Button default primary"));
        assert!(transcribe_candidate("Button default primary"));
        assert!(transcribe_candidate("icon-transcribe"));
        assert!(!transcribe_candidate(
            "Button HtxjjRCC default secondary round"
        ));
        assert!(!transcribe_candidate(
            "Button rich-editor-button default translucent"
        ));
    }
}
