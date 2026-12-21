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
