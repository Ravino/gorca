// SPDX-License-Identifier: GPL-3.0-or-later
//! Text-free deterministic context features and the fixed context hash (ADR-0039 §4.2).
//!
//! The key hashes only integer fields `(mode, role_bucket, depth_bucket, prev_command, status,
//! landmark)` with a fixed FNV-1a-64 construction; no user-controlled strings or raw node ids
//! enter the hash.

use gorca_layer::bounds::MAX_DEPTH_CLASS;
use gorca_layer::{ExpEvent, HashedScopeKey, ModeCode};

use crate::types::CmdCode;

const DOMAIN_FULL: u64 = 0x6578_702e_6374_7831; // "exp.ctx1"
const DOMAIN_COARSE: u64 = 0x6578_702e_636f_6172; // "exp.coar"
const DOMAIN_MODE: u64 = 0x6578_702e_6d6f_6465; // "exp.mode"

/// Coarse role bucket (0..=15) from a semantic role code. Pure integer folding; the caller keeps
/// the exact role in the event's node class.
#[must_use]
pub fn role_bucket(role: u16) -> u8 {
    u8::try_from(role.min(255)).unwrap_or(255) >> 4
}

/// Coarse depth bucket (0..=7) from a depth class.
#[must_use]
pub const fn depth_bucket(depth: u8) -> u8 {
    if depth > MAX_DEPTH_CLASS {
        MAX_DEPTH_CLASS >> 2
    } else {
        depth >> 2
    }
}

/// Features of a navigation context; all fields are integers or fixed codes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextFeatures {
    /// Mode code (`ModeCode`).
    pub mode: u8,
    /// Coarse role bucket (heuristic context key).
    pub role_bucket: u8,
    /// Coarse depth bucket (heuristic context key).
    pub depth_bucket: u8,
    /// Exact semantic role code (model feature; 0..=93, 95 overflow).
    pub role: u16,
    /// Exact depth class (model feature; bucketed by the model).
    pub depth: u8,
    /// Previous command, if any.
    pub prev_command: Option<CmdCode>,
    /// Previous event outcome code (0..=6; `None` at segment start).
    pub prev_outcome: Option<u8>,
    /// Node status bits.
    pub status: u8,
    /// Landmark code.
    pub landmark: u8,
    /// Input channel code (model feature).
    pub channel: u8,
    /// Dwell bucket code (model feature).
    pub dwell: u8,
    /// Chooser item class (model feature).
    pub item_class: u8,
    /// Injected coarse day bucket (never a wall-clock timestamp).
    pub day: u32,
    /// Hashed scope tag.
    pub scope: HashedScopeKey,
}

impl ContextFeatures {
    /// Build context features from a validated event.
    #[must_use]
    pub fn from_event(event: &ExpEvent) -> Self {
        Self {
            mode: event.mode,
            role_bucket: role_bucket(event.node.role),
            depth_bucket: depth_bucket(event.node.depth),
            role: event.node.role,
            depth: event.node.depth,
            prev_command: event.prev_command.map(CmdCode),
            prev_outcome: None,
            status: event.node.status,
            landmark: event.node.landmark,
            channel: event.channel,
            dwell: event.dwell,
            item_class: event.item_class,
            day: event.day,
            scope: event.scope,
        }
    }

    /// Whether these features carry a known mode code.
    #[must_use]
    pub fn has_known_mode(&self) -> bool {
        ModeCode::from_code(self.mode).is_some()
    }

    /// Full context key.
    #[must_use]
    pub fn key(&self) -> u64 {
        self.hash_full()
    }

    /// Folded coarse context key (drops previous command, status and landmark).
    #[must_use]
    pub fn coarse_key(&self) -> u64 {
        let mut h = Fnv::new(DOMAIN_COARSE);
        h.write_u64(u64::from(self.mode));
        h.write_u64(u64::from(self.role_bucket));
        h.write_u64(u64::from(self.depth_bucket));
        h.finish()
    }

    /// Mode-only folded key.
    #[must_use]
    pub fn mode_key(&self) -> u64 {
        let mut h = Fnv::new(DOMAIN_MODE);
        h.write_u64(u64::from(self.mode));
        h.finish()
    }

    fn hash_full(&self) -> u64 {
        let mut h = Fnv::new(DOMAIN_FULL);
        h.write_u64(u64::from(self.mode));
        h.write_u64(u64::from(self.role_bucket));
        h.write_u64(u64::from(self.depth_bucket));
        h.write_u64(u64::from(self.prev_command.map_or(0xffff, |c| c.0)));
        h.write_u64(u64::from(self.status));
        h.write_u64(u64::from(self.landmark));
        h.finish()
    }
}

/// Deterministic context key helper.
#[must_use]
pub fn context_key(ctx: &ContextFeatures) -> u64 {
    ctx.key()
}

struct Fnv(u64);

impl Fnv {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    const fn new(domain: u64) -> Self {
        Self(Self::OFFSET ^ domain)
    }

    fn write_u64(&mut self, value: u64) {
        // Fixed little-endian bytes and byte-wise multiplication: deterministic on every host.
        for b in value.to_le_bytes() {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    const fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_layer::{ChannelCode, DwellBucket, NodeClass, OutcomeCode};

    fn event(mode: u8, role: u16, prev: Option<u16>) -> ExpEvent {
        ExpEvent {
            seq: 1,
            day: 19_000,
            scope: HashedScopeKey::from_hmac_tag(7),
            mode,
            channel: ChannelCode::Key.code(),
            command: 4,
            prev_command: prev,
            node: NodeClass {
                role,
                parent_role: 0,
                depth: 3,
                flags: 0,
                children: 0,
                has_text: false,
                view_mask: 1,
                status: 1,
                landmark: 2,
            },
            outcome: OutcomeCode::Advanced.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: None,
            item_class: 0,
        }
    }

    #[test]
    fn context_key_is_deterministic_and_distinguishes_fields() {
        let c = ContextFeatures::from_event(&event(1, 28, Some(3)));
        assert_eq!(c.key(), c.key());
        assert_eq!(c.key(), context_key(&c));
        let mut other = c.clone();
        other.mode = 2;
        assert_ne!(c.key(), other.key());
        let mut other = c.clone();
        other.prev_command = Some(CmdCode(9));
        assert_ne!(c.key(), other.key());
        let mut other = c.clone();
        other.status = 9;
        assert_ne!(c.key(), other.key());
        let mut other = c.clone();
        other.landmark = 9;
        assert_ne!(c.key(), other.key());
        let mut other = c.clone();
        other.role_bucket = 99;
        assert_ne!(c.key(), other.key());
        assert_ne!(c.key(), c.coarse_key());
        assert_ne!(c.coarse_key(), c.mode_key());
    }

    #[test]
    fn folds_ignore_dropped_fields() {
        let a = ContextFeatures::from_event(&event(1, 28, Some(3)));
        let mut b = a.clone();
        b.prev_command = None;
        b.status = 77;
        b.landmark = 88;
        assert_eq!(a.coarse_key(), b.coarse_key());
        let mut c = a.clone();
        c.role_bucket = 0;
        c.depth_bucket = 0;
        assert_eq!(a.mode_key(), c.mode_key());
    }

    #[test]
    fn buckets_are_bounded() {
        assert_eq!(role_bucket(0), 0);
        assert!(role_bucket(93) < 16);
        assert_eq!(role_bucket(999), 15);
        assert_eq!(depth_bucket(0), 0);
        assert!(depth_bucket(31) <= 7);
        assert_eq!(depth_bucket(255), 7);
    }
}
