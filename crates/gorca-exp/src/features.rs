// SPDX-License-Identifier: GPL-3.0-or-later
//! Frozen text-free feature extraction and closed command vocabulary of `exp.gru.v1`
//! (ADR-0039 §4.3). Only integer codes from an `ExpEvent`/`ContextFeatures` enter the model;
//! no text, node id, URL or timestamp exists on the input.

use gorca_layer::ExpEvent;

use crate::context::ContextFeatures;
use crate::error::ExpError;

/// Feature schema version recorded in the checkpoint header.
pub const FEATURE_SCHEMA_V1: u16 = 1;
/// Input dimension of the GRU (sum of the ten embedding widths).
pub const MODEL_INPUT_DIM: usize = 48;
/// Closed command vocabulary size (slot 0 is UNKNOWN).
pub const MODEL_VOCAB: usize = 48;
/// Maximum caller-supplied candidates (never the whole command table).
pub const MAX_CANDIDATES: usize = 16;
/// Number of frozen feature fields.
pub const FEATURE_FIELDS: usize = 10;
/// Total rows across the ten field embedding tables.
pub const EMBED_ROWS: usize = 275;
/// Total embedding parameters (`sum(rows * dim)`).
pub const EMBED_PARAMS: usize = 1676;

/// Frozen field order of the model input.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum FeatureField {
    /// Mode code.
    Mode,
    /// Semantic role code.
    Role,
    /// Depth bucket.
    Depth,
    /// Previous command vocabulary slot.
    PrevCmd,
    /// Previous outcome code (7 = none/segment start).
    PrevOutcome,
    /// Node status bits.
    Status,
    /// Landmark code.
    Landmark,
    /// Input channel code.
    Channel,
    /// Dwell bucket.
    Dwell,
    /// Chooser item class.
    ItemClass,
}

impl FeatureField {
    /// All fields in frozen order.
    pub const ALL: [FeatureField; FEATURE_FIELDS] = [
        FeatureField::Mode,
        FeatureField::Role,
        FeatureField::Depth,
        FeatureField::PrevCmd,
        FeatureField::PrevOutcome,
        FeatureField::Status,
        FeatureField::Landmark,
        FeatureField::Channel,
        FeatureField::Dwell,
        FeatureField::ItemClass,
    ];

    /// Field index in the frozen order.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            FeatureField::Mode => 0,
            FeatureField::Role => 1,
            FeatureField::Depth => 2,
            FeatureField::PrevCmd => 3,
            FeatureField::PrevOutcome => 4,
            FeatureField::Status => 5,
            FeatureField::Landmark => 6,
            FeatureField::Channel => 7,
            FeatureField::Dwell => 8,
            FeatureField::ItemClass => 9,
        }
    }

    /// Number of embedding rows of this field.
    #[must_use]
    pub const fn rows(self) -> usize {
        FIELD_ROWS[self.index()]
    }

    /// Embedding width of this field.
    #[must_use]
    pub const fn dim(self) -> usize {
        FIELD_DIMS[self.index()]
    }

    /// Offset of this field in the 48-dim input vector.
    #[must_use]
    pub const fn offset(self) -> usize {
        FIELD_OFFSETS[self.index()]
    }

    /// Stable field name (diagnostics and tests only).
    #[must_use]
    pub const fn name(self) -> &'static str {
        FIELD_ORDER[self.index()]
    }
}

/// Frozen field names.
pub const FIELD_ORDER: [&str; FEATURE_FIELDS] = [
    "mode",
    "role",
    "depth",
    "prev_cmd",
    "prev_outcome",
    "status",
    "landmark",
    "channel",
    "dwell",
    "item_class",
];
/// Embedding rows per field.
pub const FIELD_ROWS: [usize; FEATURE_FIELDS] = [7, 96, 8, 48, 8, 64, 16, 7, 5, 16];
/// Embedding width per field.
pub const FIELD_DIMS: [usize; FEATURE_FIELDS] = [4, 8, 4, 8, 4, 4, 4, 4, 4, 4];
/// Offsets of each field in the 48-dim input vector.
pub const FIELD_OFFSETS: [usize; FEATURE_FIELDS] = [0, 4, 12, 16, 24, 28, 32, 36, 40, 44];
/// Flat offsets of each field embedding table inside the parameter vector.
pub const FIELD_EMBED_OFFSETS: [usize; FEATURE_FIELDS] =
    [0, 28, 796, 828, 1212, 1244, 1500, 1564, 1592, 1612];

/// Closed command vocabulary numeric ids (`CoreCmd` discriminants, frozen for `gru.v1`).
/// Slot 0 is UNKNOWN; slots 1..=16 are the general candidates, 17..=32 browse candidates and
/// 33..=47 extended navigation-habit commands.
pub const VOCAB_IDS: [u16; MODEL_VOCAB] = [
    0, 89, 90, 87, 88, 91, 92, 57, 55, 60, 58, 63, 61, 64, 65, 69, 68, 105, 106, 109, 110, 116,
    115, 117, 118, 137, 138, 169, 170, 102, 103, 101, 96, 145, 146, 147, 148, 161, 162, 163, 164,
    149, 150, 143, 144, 151, 152, 157,
];

/// Closed vocabulary slot of a command id (0 = UNKNOWN).
#[must_use]
pub fn slot_of_command(command: u16) -> u8 {
    for (slot, id) in VOCAB_IDS.iter().enumerate() {
        if *id == command {
            return u8::try_from(slot).unwrap_or(0);
        }
    }
    0
}

/// Command id of a vocabulary slot (0 maps to 0/UNKNOWN).
#[must_use]
pub fn command_of_slot(slot: u8) -> u16 {
    VOCAB_IDS[usize::from(slot) % MODEL_VOCAB]
}

/// Build the 48-bit candidate mask, rejecting more than [`MAX_CANDIDATES`] unique commands.
///
/// # Errors
/// Returns [`ExpError::ModelInvalid`] when the candidate set exceeds the bound.
pub fn candidate_mask(candidates: &[u16]) -> Result<u64, ExpError> {
    if candidates.len() > MAX_CANDIDATES {
        return Err(ExpError::ModelInvalid("candidate set exceeds 16"));
    }
    let mut mask = 0u64;
    let mut unique = 0usize;
    for &cid in candidates {
        let slot = slot_of_command(cid);
        let bit = 1u64 << slot;
        if mask & bit == 0 {
            mask |= bit;
            if slot != 0 {
                unique += 1;
            }
        }
    }
    if unique > MAX_CANDIDATES {
        return Err(ExpError::ModelInvalid("unique candidate count exceeds 16"));
    }
    Ok(mask)
}

/// Expand a candidate mask into the fixed 48-slot boolean array.
#[must_use]
pub fn mask_to_bools(mask: u64) -> [bool; MODEL_VOCAB] {
    let mut out = [false; MODEL_VOCAB];
    for (slot, v) in out.iter_mut().enumerate() {
        *v = (mask >> slot) & 1 != 0;
    }
    out
}

/// Indices of set bits, ascending.
#[must_use]
pub fn mask_slots(mask: u64) -> smallvec::SmallVec<[u8; 16]> {
    let mut out = smallvec::SmallVec::new();
    for slot in 0..MODEL_VOCAB {
        if (mask >> slot) & 1 != 0 {
            out.push(u8::try_from(slot).unwrap_or(0));
        }
    }
    out
}

/// Ten frozen feature row indices of one input.
pub type FeatureIndices = [u8; FEATURE_FIELDS];

/// Ten feature row indices with context/event constructors.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ModelInput {
    /// Row index in each field embedding table.
    pub feats: FeatureIndices,
}

impl ModelInput {
    /// Build from a validated event plus the preceding event's outcome code (if any).
    #[must_use]
    pub fn from_event(event: &ExpEvent, prev_outcome: Option<u8>) -> Self {
        Self {
            feats: event_feature_indices(event, prev_outcome),
        }
    }

    /// Build from coarse context features (live suggestion seam).
    #[must_use]
    pub fn from_context(ctx: &ContextFeatures) -> Self {
        Self {
            feats: context_feature_indices(ctx),
        }
    }

    /// Raw row index for one field.
    #[must_use]
    pub fn bucket(&self, field: FeatureField) -> u8 {
        self.feats[field.index()]
    }

    /// Raw row index for one field index.
    #[must_use]
    pub fn raw(&self, field: usize) -> u8 {
        self.feats.get(field).copied().unwrap_or(0)
    }

    /// Feature code reported in explain records (raw row index).
    #[must_use]
    pub fn feature_code(&self, field: FeatureField) -> u16 {
        u16::from(self.bucket(field))
    }

    /// Whether every row lies within its embedding table.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.feats
            .iter()
            .enumerate()
            .all(|(i, row)| usize::from(*row) < FIELD_ROWS[i])
    }
}

/// Map raw event fields to the ten frozen row indices.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn feature_indices(
    mode: u8,
    role: u16,
    depth: u8,
    prev_command: Option<u16>,
    prev_outcome: Option<u8>,
    status: u8,
    landmark: u8,
    channel: u8,
    dwell: u8,
    item_class: u8,
) -> FeatureIndices {
    let mode_i = if mode < 6 { mode } else { 6 };
    let role_i = if role <= 93 {
        u8::try_from(role).unwrap_or(95)
    } else {
        95
    };
    let depth_i = (if depth > 31 { 31 } else { depth } >> 2) & 0x7;
    let prev_cmd_i = prev_command.map_or(0, slot_of_command);
    let prev_out_i = prev_outcome.filter(|v| *v < 7).unwrap_or(7);
    let status_i = if status < 64 { status } else { 63 };
    let landmark_i = if landmark < 16 { landmark } else { 15 };
    let channel_i = if channel < 6 { channel } else { 6 };
    let dwell_i = if dwell < 4 { dwell } else { 4 };
    let item_i = if item_class < 16 { item_class } else { 15 };
    [
        mode_i, role_i, depth_i, prev_cmd_i, prev_out_i, status_i, landmark_i, channel_i, dwell_i,
        item_i,
    ]
}

/// Extract the frozen feature rows from a text-free event.
#[must_use]
pub fn event_feature_indices(event: &ExpEvent, prev_outcome: Option<u8>) -> FeatureIndices {
    feature_indices(
        event.mode,
        event.node.role,
        event.node.depth,
        event.prev_command,
        prev_outcome,
        event.node.status,
        event.node.landmark,
        event.channel,
        event.dwell,
        event.item_class,
    )
}

/// Extract the frozen feature rows from a model context. The extended
/// [`ContextFeatures`] carries exact role/depth/channel/dwell/prev_outcome/item_class, so live
/// queries use the same feature schema as worker replay; callers that only have coarse
/// heuristic buckets set `role = role_bucket * 16`, `depth = depth_bucket * 4`.
#[must_use]
pub fn context_feature_indices(ctx: &ContextFeatures) -> FeatureIndices {
    feature_indices(
        ctx.mode,
        ctx.role,
        ctx.depth,
        ctx.prev_command.map(|c| c.0),
        ctx.prev_outcome,
        ctx.status,
        ctx.landmark,
        ctx.channel,
        ctx.dwell,
        ctx.item_class,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_layer::{ChannelCode, DwellBucket, HashedScopeKey, NodeClass, OutcomeCode};

    fn fixture() -> ExpEvent {
        ExpEvent {
            seq: 1,
            day: 19_000,
            scope: HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788),
            mode: 1,
            channel: ChannelCode::Key.code(),
            command: 117,
            prev_command: None,
            node: NodeClass {
                role: 28,
                parent_role: 36,
                depth: 9,
                flags: 0,
                children: 2,
                has_text: true,
                view_mask: 3,
                status: 0,
                landmark: 3,
            },
            outcome: OutcomeCode::Advanced.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: None,
            item_class: 0,
        }
    }

    #[test]
    fn feature_extraction_matches_frozen_order_and_fixture() {
        let ev = fixture();
        assert_eq!(
            event_feature_indices(&ev, None),
            [1, 28, 2, 0, 7, 0, 3, 0, 1, 0]
        );
        let mut ev2 = ev.clone();
        ev2.mode = 0;
        ev2.node.role = 49;
        ev2.node.depth = 13;
        ev2.prev_command = Some(117);
        ev2.node.landmark = 3;
        ev2.dwell = 2;
        assert_eq!(
            event_feature_indices(&ev2, Some(3)),
            [0, 49, 3, 23, 3, 0, 3, 0, 2, 0]
        );
    }

    #[test]
    fn feature_bounds_clamp_stably() {
        let rows = feature_indices(9, 500, 255, Some(999), Some(9), 200, 99, 99, 99, 99);
        assert_eq!(rows, [6, 95, 7, 0, 7, 63, 15, 6, 4, 15]);
    }

    #[test]
    fn vocabulary_roundtrip_and_candidate_mask() {
        assert_eq!(slot_of_command(117), 23);
        assert_eq!(slot_of_command(999), 0);
        for slot in 0..MODEL_VOCAB {
            let id = command_of_slot(u8::try_from(slot).unwrap_or(0));
            assert_eq!(usize::from(slot_of_command(id)), slot);
        }
        let cands = [
            105, 106, 117, 118, 145, 146, 147, 148, 161, 162, 163, 164, 137, 143, 149, 101,
        ];
        let mask = candidate_mask(&cands).expect("mask");
        assert_eq!(mask, 13_187_756_195_840);
        assert_eq!(mask_slots(mask).len(), 16);
        assert!(candidate_mask(&[0; 17]).is_err());
    }

    #[test]
    fn input_validation_checks_rows() {
        let mut input = ModelInput { feats: [0; 10] };
        assert!(input.is_valid());
        input.feats[1] = 96;
        assert!(!input.is_valid());
    }
}
