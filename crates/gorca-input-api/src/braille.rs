// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille display input: canonical keys, routing events and the bounded lane channel
//! (ADR-0009 sections 6.4 and 10.2).

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

pub use gorca_braille::BrailleKey;
use gorca_braille::present::{CellRoute, PresentId};

/// Bound of the helper-to-input-lane braille channel (ADR-0009 §6.5).
pub const BRAILLE_QUEUE: usize = 64;

/// A positional routing-key hit resolved against a presented frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BrailleRouteEvent {
    /// Presentation the hit belongs to.
    pub present: PresentId,
    /// Resolved hit.
    pub hit: CellRoute,
    /// Receipt time on the input lane.
    pub at: Instant,
}

/// Input from the braille service: a display key or a routing-key hit.
#[derive(Clone, Debug)]
pub enum BrailleInput {
    /// A normalized display key. `driver` is the active BrlAPI driver code, if known.
    Key {
        key: BrailleKey,
        driver: Option<Arc<str>>,
        at: Instant,
    },
    /// A routing-key hit (no chord; advances the epoch).
    Route(BrailleRouteEvent),
}

impl fmt::Display for BrailleRouteEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {:+?}", self.present, self.at)
    }
}

/// Bounded braille channel from the service bridge to the input lane (capacity 64).
pub fn braille_channel() -> (
    gorca_rt::mpsc::Sender<BrailleInput>,
    gorca_rt::mpsc::Receiver<BrailleInput>,
) {
    gorca_rt::mpsc::channel(BRAILLE_QUEUE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_is_bounded_at_sixty_four() {
        let (tx, mut rx) = braille_channel();
        let at = Instant::now();
        for _ in 0..BRAILLE_QUEUE {
            assert!(
                tx.try_send(BrailleInput::Key {
                    key: BrailleKey::PanLeft,
                    driver: Some(Arc::from("vr")),
                    at,
                })
                .is_ok()
            );
        }
        assert!(
            tx.try_send(BrailleInput::Key {
                key: BrailleKey::PanRight,
                driver: None,
                at,
            })
            .is_err()
        );
        assert!(rx.try_recv().is_ok());
        assert!(
            tx.try_send(BrailleInput::Route(BrailleRouteEvent {
                present: PresentId(1),
                hit: CellRoute::None,
                at,
            }))
            .is_ok()
        );
    }

    #[test]
    fn braille_modifier_is_virtual() {
        let m = crate::Modifiers::BRAILLE | crate::Modifiers::CONTROL;
        assert_eq!(m.to_wire(), crate::Modifiers::CONTROL);
    }
}
