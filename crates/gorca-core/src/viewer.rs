// SPDX-License-Identifier: GPL-3.0-or-later
//! The privacy verdict shared by the speech history ring and the speech viewer gate (ADR-0011
//! §2.6): secret and key/typing-echo utterances are marked by utterance id and never reach a
//! viewer. Ids are never reused, so the gate keeps a bounded ring of the most recent ones.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

use gorca_model::UttId;

/// Most utterance ids remembered as private at once. Utterance ids increase monotonically; an
/// event for an evicted id can only be an old, already spoken utterance.
const GATE_CAP: usize = 4096;

/// How one utterance is treated by the history ring and the viewer gate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Privacy {
    Normal,
    /// A password field or a terminal secret prompt: the history keeps a placeholder, the
    /// viewer never sees it.
    Secret,
    /// Key or typing echo, or an utterance with no words: neither kept nor shown.
    Echo,
}

/// The one verdict both `after_message` (history) and the viewer gate use.
pub fn verdict(
    echo: &[UttId],
    in_secret: bool,
    sensitive: Option<UttId>,
    id: UttId,
    empty: bool,
) -> Privacy {
    if echo.contains(&id) || empty {
        Privacy::Echo
    } else if in_secret || sensitive == Some(id) {
        Privacy::Secret
    } else {
        Privacy::Normal
    }
}

/// Bounded set of utterance ids that must never reach a speech viewer.
#[derive(Debug, Default)]
pub struct ViewerGate {
    inner: Mutex<GateState>,
}

#[derive(Debug, Default)]
struct GateState {
    set: HashSet<UttId>,
    order: VecDeque<UttId>,
}

impl ViewerGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark `id` as secret or echo (idempotent).
    pub fn mark(&self, id: UttId) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.set.insert(id) {
            g.order.push_back(id);
            while g.order.len() > GATE_CAP {
                if let Some(old) = g.order.pop_front() {
                    g.set.remove(&old);
                }
            }
        }
    }

    /// True when `id` was marked private.
    pub fn is_private(&self, id: UttId) -> bool {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.set.contains(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_follows_echo_then_secret_then_empty() {
        let id = UttId(7);
        assert_eq!(
            verdict(&[UttId(7)], false, Some(UttId(7)), id, false),
            Privacy::Echo
        );
        assert_eq!(verdict(&[], true, None, id, false), Privacy::Secret);
        assert_eq!(verdict(&[], false, Some(id), id, false), Privacy::Secret);
        assert_eq!(verdict(&[], false, None, id, true), Privacy::Echo);
        assert_eq!(verdict(&[], false, None, id, false), Privacy::Normal);
    }

    #[test]
    fn the_gate_is_bounded_and_keeps_the_most_recent_ids() {
        let g = ViewerGate::new();
        for i in 1..=(GATE_CAP as u64 + 10) {
            g.mark(UttId(i));
        }
        assert!(g.is_private(UttId(GATE_CAP as u64 + 10)));
        assert!(!g.is_private(UttId(1)));
        assert!(!g.is_private(UttId(GATE_CAP as u64 + 11)));
    }
}
