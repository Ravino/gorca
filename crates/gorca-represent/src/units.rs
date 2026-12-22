// SPDX-License-Identifier: GPL-3.0-or-later
//! Units, channels and exact fixed-point primitives (ADR-0036 §3.1).
//!
//! Inputs are per-mille `u16` (`0..=1000`), outputs are [`Frac16`] (`0..=65535`, denominator
//! 65535, zero and one exact). Rounding is round-half-up on non-negative integers:
//! `floor((2N + D) / (2D))`. No floating point appears in the field math.

use std::fmt;

/// Number of channels in the fixed order `[Speech, Braille, Layout]`.
pub const CHANNEL_COUNT: usize = 3;
/// Alias used by the field layout assertions.
pub const MAX_CHANNELS: usize = CHANNEL_COUNT;
/// Maximum non-empty channel subsets (`2^3 - 1`).
pub const MAX_SUBSETS: usize = (1 << CHANNEL_COUNT) - 1;
/// Hard limit on alternative path hops (`field.v1`).
pub const MAX_ALT_HOPS: u8 = 2;
/// Per-mille scale (`1.0` = 1000).
pub const MILLI: u16 = 1000;
/// Frac16 scale (`1.0` = 65535).
pub const ONE16: u16 = 65535;
/// Default snapshot node limit (`GraphLimits::default().max_nodes`).
pub const DEFAULT_MAX_NODES: usize = gorca_graph::DEFAULT_MAX_NODES;
/// Hard limit on encoder input scalars (`EncodingParams`, 0.6c).
pub const ENCODING_MAX_SCALARS: u32 = 4096;
/// Reciprocal-rank-fusion constant (`field.v1`, 0.6c).
pub const RRF_K: u32 = 60;
/// RRF view weights in per-mille (`text`, `structure`, `graph`) for 0.6c.
pub const RRF_WEIGHTS_MILLI: [u16; 3] = [1000, 500, 250];

/// Field snapshot schema id (ADR-0036 §4.4).
pub const FIELD_SCHEMA: &str = "gorca.field.v1";
/// Field parameter version (ADR-0036 §3.7).
pub const FIELD_VERSION: &str = "field.v1";
/// Requirement table version (ADR-0036 §3.7).
pub const REQUIREMENT_TABLE_VERSION: &str = "req.v1";
/// Weight table version (ADR-0036 §3.7).
pub const WEIGHT_TABLE_VERSION: &str = "wt.v1";

/// Output/requirement channels in the fixed thesis-mapped gorca order
/// (`Speech` = thesis auditory, `Braille` = tactile, `Layout` = visual/spatial).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum Channel {
    Speech = 0,
    Braille = 1,
    Layout = 2,
}

impl Channel {
    /// Channels in fixed order.
    pub const ALL: [Channel; CHANNEL_COUNT] = [Channel::Speech, Channel::Braille, Channel::Layout];

    /// Index in the fixed channel order.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Channel at an index in the fixed order.
    #[must_use]
    pub const fn from_index(index: u8) -> Option<Channel> {
        match index {
            0 => Some(Channel::Speech),
            1 => Some(Channel::Braille),
            2 => Some(Channel::Layout),
            _ => None,
        }
    }

    /// Stable protocol name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Channel::Speech => "speech",
            Channel::Braille => "braille",
            Channel::Layout => "layout",
        }
    }
}

/// Per-mille input (`0..=1000`). Values above 1000 are clamped by every consumer so hostile or
/// accidental input can never overflow the exact integer arithmetic (ADR-0036 P4).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(transparent)]
pub struct Milli(pub u16);

impl Milli {
    pub const ZERO: Milli = Milli(0);
    pub const ONE: Milli = Milli(MILLI);

    /// Clamp a raw value to the legal per-mille range.
    #[must_use]
    pub const fn from_per_mille(value: u16) -> Milli {
        if value > MILLI {
            Milli(MILLI)
        } else {
            Milli(value)
        }
    }

    /// Clamp to `0..=1000`.
    #[must_use]
    pub const fn clamped(self) -> Milli {
        Self::from_per_mille(self.0)
    }

    /// Raw per-mille value (not clamped).
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }

    /// Clamped per-mille value.
    #[must_use]
    pub const fn clamped_value(self) -> u16 {
        if self.0 > MILLI { MILLI } else { self.0 }
    }
}

/// Frac16 output (`0..=65535`) encodable as `q / 65535`; 0 and 1 are exact.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(transparent)]
pub struct Frac16(pub u16);

impl Frac16 {
    pub const ZERO: Frac16 = Frac16(0);
    pub const ONE: Frac16 = Frac16(ONE16);
    /// `theta = 0.5` (`round_half_up(32767.5) = 32768`, ADR-0036 §3.4).
    pub const HALF: Frac16 = Frac16(32768);

    /// Raw Frac16 value.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for Frac16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.0, ONE16)
    }
}

/// Channel subset bitmask (`bit m` = `Channel` index `m`); only the low three bits are used.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(transparent)]
pub struct ChannelMask(pub u8);

impl ChannelMask {
    pub const EMPTY: ChannelMask = ChannelMask(0);
    pub const ALL: ChannelMask = ChannelMask(0b111);

    /// Mask from raw bits (high bits ignored).
    #[must_use]
    pub const fn from_bits(bits: u8) -> ChannelMask {
        ChannelMask(bits & 0b111)
    }

    /// Singleton mask for one channel.
    #[must_use]
    pub const fn single(channel: Channel) -> ChannelMask {
        ChannelMask(1 << (channel as u8))
    }

    /// Whether `channel` is in the subset.
    #[must_use]
    pub const fn contains(self, channel: Channel) -> bool {
        self.0 & (1 << (channel as u8)) != 0
    }

    /// Masked bits (low three only).
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0 & 0b111
    }

    /// Whether the subset is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.bits() == 0
    }

    /// Number of channels in the subset.
    #[must_use]
    pub const fn count(self) -> u8 {
        let bits = self.bits();
        (bits & 1) + ((bits >> 1) & 1) + ((bits >> 2) & 1)
    }

    /// Add `channel`.
    #[must_use]
    pub const fn with(self, channel: Channel) -> ChannelMask {
        ChannelMask(self.bits() | (1 << (channel as u8)))
    }

    /// Channels in fixed order.
    pub fn iter(self) -> impl Iterator<Item = Channel> {
        Channel::ALL.into_iter().filter(move |c| self.contains(*c))
    }
}

/// Requirement vector `(r_speech, r_braille, r_layout)` in per-mille.
pub type ReqVec = [Milli; CHANNEL_COUNT];
/// Availability vector `(u_speech, u_braille, u_layout)` in per-mille.
pub type Availability = [Milli; CHANNEL_COUNT];
/// Context applicability vector `(k_speech, k_braille, k_layout)` in per-mille.
pub type Context = [Milli; CHANNEL_COUNT];

/// Active channel mask `M_cur = { m | u_m > 0 }` (ADR-0036 §3.2).
#[must_use]
pub fn active_mask(availability: &Availability) -> ChannelMask {
    let mut mask = ChannelMask::EMPTY;
    for channel in Channel::ALL {
        if availability[channel.index()].clamped_value() > 0 {
            mask = mask.with(channel);
        }
    }
    mask
}

/// Clamp every component of a vector to `0..=1000`.
#[must_use]
pub fn clamp_vector(v: &[Milli; CHANNEL_COUNT]) -> [Milli; CHANNEL_COUNT] {
    [v[0].clamped(), v[1].clamped(), v[2].clamped()]
}

/// Round-half-up of `num / den` for non-negative integers: `floor((2N + D) / (2D))`.
/// Returns 0 when `den == 0` (callers never divide by zero; this keeps the helper total).
#[must_use]
pub(crate) const fn round_half_up(num: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    (num * 2 + den) / (den * 2)
}
