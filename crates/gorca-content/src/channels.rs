// SPDX-License-Identifier: GPL-3.0-or-later
//! Diagnostic `channels.v1` crosswalk between content views and output channels (ADR-0037
//! §3.8). Explanatory metadata only: never an input to `req.v1`, `phi`, `psi`, status or
//! ranking, and never read by `gorca-represent`.

use crate::views::View;

/// Version of the view-to-output crosswalk table.
pub const CHANNELS_VERSION: &str = "channels.v1";

/// Output/requirement channel namespace (`C = {Speech, Braille, Layout}` plus diagnostics).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OutputChannel {
    /// Speech output channel.
    Speech,
    /// Braille output channel.
    Braille,
    /// Layout/geometry requirement channel (unserved in 0.7).
    Layout,
    /// Navigation/orientation, not a content channel.
    Navigation,
}

impl OutputChannel {
    /// Stable machine code used in diagnostics and goldens.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Speech => "speech",
            Self::Braille => "braille",
            Self::Layout => "layout",
            Self::Navigation => "navigation",
        }
    }

    /// All channels in fixed declaration order.
    pub const ALL: [Self; 4] = [Self::Speech, Self::Braille, Self::Layout, Self::Navigation];
}

/// Availability of a channel for one content view.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChannelStatus {
    /// Served today.
    Served,
    /// Planned behind future verified facts.
    Future,
    /// No output capability; the view does not serve the channel.
    Unserved,
}

impl ChannelStatus {
    /// Stable machine code used in diagnostics and goldens.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Served => "served",
            Self::Future => "future",
            Self::Unserved => "unserved",
        }
    }
}

/// One row of the `channels.v1` crosswalk.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChannelCrosswalk {
    /// Content view.
    pub view: View,
    /// Primary output channel.
    pub primary: OutputChannel,
    /// Availability of the primary channel for this view.
    pub primary_status: ChannelStatus,
    /// Secondary output channel, if any.
    pub secondary: Option<OutputChannel>,
    /// Availability of the secondary channel for this view.
    pub secondary_status: Option<ChannelStatus>,
    /// Short diagnostic note (never user-facing text).
    pub note: &'static str,
}

/// Frozen `channels.v1` table in view order (ADR-0037 §3.8).
pub const CHANNELS_V1: [ChannelCrosswalk; 5] = [
    ChannelCrosswalk {
        view: View::Text,
        primary: OutputChannel::Speech,
        primary_status: ChannelStatus::Served,
        secondary: Some(OutputChannel::Braille),
        secondary_status: Some(ChannelStatus::Served),
        note: "name/description/eligible leaf text",
    },
    ChannelCrosswalk {
        view: View::Struct,
        primary: OutputChannel::Navigation,
        primary_status: ChannelStatus::Served,
        secondary: Some(OutputChannel::Braille),
        secondary_status: Some(ChannelStatus::Served),
        note: "role/depth/children/flags, not direct content",
    },
    ChannelCrosswalk {
        view: View::Layout,
        primary: OutputChannel::Layout,
        primary_status: ChannelStatus::Unserved,
        secondary: None,
        secondary_status: None,
        note: "residual visual/spatial requirement; layout channel unserved (u_layout=0)",
    },
    ChannelCrosswalk {
        view: View::Code,
        primary: OutputChannel::Braille,
        primary_status: ChannelStatus::Served,
        secondary: Some(OutputChannel::Speech),
        secondary_status: Some(ChannelStatus::Served),
        note: "code/math notation and operators favour braille; speech secondary",
    },
    ChannelCrosswalk {
        view: View::Ocr,
        primary: OutputChannel::Speech,
        primary_status: ChannelStatus::Future,
        secondary: Some(OutputChannel::Braille),
        secondary_status: Some(ChannelStatus::Future),
        note: "only with future verified OCR facts (0.8)",
    },
];

/// Look up the crosswalk row for `view`.
#[must_use]
pub fn channel_for(view: View) -> &'static ChannelCrosswalk {
    &CHANNELS_V1[view.index()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_v1_matches_adr_table() {
        assert_eq!(CHANNELS_VERSION, "channels.v1");
        let text = channel_for(View::Text);
        assert_eq!(text.primary, OutputChannel::Speech);
        assert_eq!(text.secondary, Some(OutputChannel::Braille));
        let code = channel_for(View::Code);
        assert_eq!(code.primary, OutputChannel::Braille);
        assert_eq!(code.secondary, Some(OutputChannel::Speech));
        let layout = channel_for(View::Layout);
        assert_eq!(layout.primary, OutputChannel::Layout);
        assert_eq!(layout.primary_status, ChannelStatus::Unserved);
        assert_eq!(layout.secondary, None);
        let ocr = channel_for(View::Ocr);
        assert_eq!(ocr.primary_status, ChannelStatus::Future);
        assert_eq!(ocr.secondary_status, Some(ChannelStatus::Future));
        let structure = channel_for(View::Struct);
        assert_eq!(structure.primary, OutputChannel::Navigation);
        assert_eq!(structure.secondary, Some(OutputChannel::Braille));
        assert_eq!(OutputChannel::ALL.len(), 4);
        assert_eq!(OutputChannel::Speech.code(), "speech");
        assert_eq!(ChannelStatus::Served.code(), "served");
    }
}
