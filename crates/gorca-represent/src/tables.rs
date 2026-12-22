// SPDX-License-Identifier: GPL-3.0-or-later
//! Versioned heuristic tables (ADR-0036 §3.7): `RequirementTable req.v1`, `WeightTable wt.v1`
//! and `FieldParams field.v1`.
//!
//! All values are heuristic initial priors `[H]`; the role sets, conditions, per-mille values,
//! class names and version ids are table rows (mirrored in
//! `tools/research/representation/reference.py`). Code only evaluates the conditions.

use gorca_graph::NodeFeatures;
use gorca_graph::types::EdgeKind;
use gorca_model::SemRole;

use crate::units::{
    CHANNEL_COUNT, DEFAULT_MAX_NODES, ENCODING_MAX_SCALARS, FIELD_VERSION, Frac16, MILLI, Milli,
    REQUIREMENT_TABLE_VERSION, RRF_K, RRF_WEIGHTS_MILLI, WEIGHT_TABLE_VERSION,
};

/// Internal flag bit of `NodeFeatures::flags` carrying `struct_known` (GV-2).
pub const STRUCT_KNOWN_BIT: u16 = 1 << 7;

/// Whether the snapshot carried node states (`struct_known` bit 7).
#[must_use]
pub const fn struct_known(node: &NodeFeatures) -> bool {
    node.flags & STRUCT_KNOWN_BIT != 0
}

/// Requirement/role class codes (ADR-0036 §5.2); append-only.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum ReqClass {
    TextContent = 0,
    Code = 1,
    TableStructure = 2,
    Math = 3,
    FigureDescribed = 4,
    FigureNameOnly = 5,
    FigureUndescribed = 6,
    FallbackText = 7,
    #[default]
    None = 8,
}

/// Number of requirement classes.
pub const REQ_CLASS_COUNT: usize = 9;

impl ReqClass {
    /// Every class in code order.
    pub const ALL: [ReqClass; REQ_CLASS_COUNT] = [
        ReqClass::TextContent,
        ReqClass::Code,
        ReqClass::TableStructure,
        ReqClass::Math,
        ReqClass::FigureDescribed,
        ReqClass::FigureNameOnly,
        ReqClass::FigureUndescribed,
        ReqClass::FallbackText,
        ReqClass::None,
    ];

    /// Stable code (`0..=8`).
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Decode a stable code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<ReqClass> {
        match code {
            0 => Some(ReqClass::TextContent),
            1 => Some(ReqClass::Code),
            2 => Some(ReqClass::TableStructure),
            3 => Some(ReqClass::Math),
            4 => Some(ReqClass::FigureDescribed),
            5 => Some(ReqClass::FigureNameOnly),
            6 => Some(ReqClass::FigureUndescribed),
            7 => Some(ReqClass::FallbackText),
            8 => Some(ReqClass::None),
            _ => None,
        }
    }

    /// Stable protocol name (JSONL export).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ReqClass::TextContent => "text_content",
            ReqClass::Code => "code",
            ReqClass::TableStructure => "table_structure",
            ReqClass::Math => "math",
            ReqClass::FigureDescribed => "figure_described",
            ReqClass::FigureNameOnly => "figure_name_only",
            ReqClass::FigureUndescribed => "figure_undescribed",
            ReqClass::FallbackText => "fallback_text",
            ReqClass::None => "none",
        }
    }
}

/// Role-row condition (data, not a code branch). Conditions are evaluated in row order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MatchCondition {
    /// Any node of the listed roles.
    Any,
    /// `desc_len > 0`.
    HasDescription,
    /// `desc_len == 0 && name_len > 0`.
    NoDescriptionHasName,
    /// `desc_len == 0 && name_len == 0`.
    NoDescriptionNoName,
    /// Any of `name_len`, `desc_len`, `text_len` is non-zero.
    HasContent,
    /// None of `name_len`, `desc_len`, `text_len` is non-zero.
    NoContent,
}

impl MatchCondition {
    /// Evaluate the condition on the node's lengths.
    #[must_use]
    pub const fn matches(self, node: &NodeFeatures) -> bool {
        match self {
            MatchCondition::Any => true,
            MatchCondition::HasDescription => node.desc_len > 0,
            MatchCondition::NoDescriptionHasName => node.desc_len == 0 && node.name_len > 0,
            MatchCondition::NoDescriptionNoName => node.desc_len == 0 && node.name_len == 0,
            MatchCondition::HasContent => has_content(node),
            MatchCondition::NoContent => !has_content(node),
        }
    }
}

/// Whether any content length is non-zero (saturating arithmetic, no overflow).
#[must_use]
pub const fn has_content(node: &NodeFeatures) -> bool {
    node.name_len > 0 || node.desc_len > 0 || node.text_len > 0
}

/// One requirement-table row (ADR-0036 §3.7). `roles` is a `SemRole` code set.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReqRow {
    pub class: ReqClass,
    pub roles: &'static [u16],
    pub condition: MatchCondition,
    /// `[r_speech, r_braille, r_layout]` in per-mille; all-zero when `excluded`.
    pub req: [u16; CHANNEL_COUNT],
    pub excluded: bool,
}

/// Evaluation outcome of the requirement table before coverage is applied.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RequirementDecision {
    /// X-5/X-6/X-7/X-10/X-11 redaction already applied by the GV builder.
    Redacted,
    /// States were never fetched (`struct_known` false): Unknown, not Absent.
    Unknown,
    /// Structural container or no content: excluded (`R = 0`).
    Excluded,
    /// Scored content node with requirement vector and class.
    Scored {
        class: ReqClass,
        req: [u16; CHANNEL_COUNT],
    },
}

const FIGURE_ROLES: &[u16] = &[SemRole::Figure as u16, SemRole::Img as u16];
const MATH_ROLES: &[u16] = &[SemRole::Math as u16];
const TABLE_ROLES: &[u16] = &[
    SemRole::Table as u16,
    SemRole::Grid as u16,
    SemRole::TreeGrid as u16,
    SemRole::Row as u16,
    SemRole::RowGroup as u16,
    SemRole::Cell as u16,
    SemRole::GridCell as u16,
    SemRole::ColumnHeader as u16,
    SemRole::RowHeader as u16,
];
const CODE_ROLES: &[u16] = &[SemRole::Code as u16];
const TEXT_ROLES: &[u16] = &[
    SemRole::StaticText as u16,
    SemRole::Paragraph as u16,
    SemRole::Heading as u16,
    SemRole::ListItem as u16,
    SemRole::Link as u16,
    SemRole::Button as u16,
    SemRole::Checkbox as u16,
    SemRole::Radio as u16,
    SemRole::Switch as u16,
    SemRole::Tab as u16,
    SemRole::TextBox as u16,
    SemRole::SearchBox as u16,
    SemRole::Combobox as u16,
    SemRole::SpinButton as u16,
    SemRole::Slider as u16,
    SemRole::MenuItem as u16,
    SemRole::MenuItemCheckbox as u16,
    SemRole::MenuItemRadio as u16,
    SemRole::Option as u16,
    SemRole::TreeItem as u16,
    SemRole::Term as u16,
    SemRole::Definition as u16,
    SemRole::Blockquote as u16,
    SemRole::Caption as u16,
    SemRole::Time as u16,
    SemRole::Note as u16,
    SemRole::Details as u16,
    SemRole::Summary as u16,
    SemRole::Comment as u16,
    SemRole::Suggestion as u16,
    SemRole::Deletion as u16,
    SemRole::Insertion as u16,
    SemRole::Emphasis as u16,
    SemRole::Strong as u16,
    SemRole::Mark as u16,
    SemRole::Subscript as u16,
    SemRole::Superscript as u16,
    SemRole::Meter as u16,
    SemRole::ProgressBar as u16,
    SemRole::Status as u16,
    SemRole::Alert as u16,
    SemRole::Log as u16,
    SemRole::Tooltip as u16,
];
const UNKNOWN_ROLE: &[u16] = &[SemRole::Unknown as u16];
/// Structural/container roles (ADR-0036 §3.7 order 10, without `Unknown`, which is structural
/// only when it carries no content).
const STRUCTURAL_ROLES: &[u16] = &[
    SemRole::Generic as u16,
    SemRole::Application as u16,
    SemRole::Document as u16,
    SemRole::DocumentWeb as u16,
    SemRole::Window as u16,
    SemRole::Dialog as u16,
    SemRole::AlertDialog as u16,
    SemRole::Group as u16,
    SemRole::List as u16,
    SemRole::Menu as u16,
    SemRole::Menubar as u16,
    SemRole::Toolbar as u16,
    SemRole::TabList as u16,
    SemRole::TabPanel as u16,
    SemRole::Tree as u16,
    SemRole::Form as u16,
    SemRole::Region as u16,
    SemRole::Main as u16,
    SemRole::Navigation as u16,
    SemRole::Banner as u16,
    SemRole::ContentInfo as u16,
    SemRole::Complementary as u16,
    SemRole::Search as u16,
    SemRole::Feed as u16,
    SemRole::Article as u16,
    SemRole::Listbox as u16,
    SemRole::RadioGroup as u16,
    SemRole::Presentation as u16,
    SemRole::Separator as u16,
    SemRole::Scrollbar as u16,
    SemRole::Iframe as u16,
    SemRole::Marquee as u16,
    SemRole::Timer as u16,
];

const EXCLUDED_REQ: [u16; CHANNEL_COUNT] = [0, 0, 0];
const REQ_V1_ROWS: &[ReqRow] = &[
    ReqRow {
        class: ReqClass::FigureDescribed,
        roles: FIGURE_ROLES,
        condition: MatchCondition::HasDescription,
        req: [800, 200, 0],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::FigureNameOnly,
        roles: FIGURE_ROLES,
        condition: MatchCondition::NoDescriptionHasName,
        req: [800, 200, 200],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::FigureUndescribed,
        roles: FIGURE_ROLES,
        condition: MatchCondition::NoDescriptionNoName,
        req: [0, 0, 1000],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::Math,
        roles: MATH_ROLES,
        condition: MatchCondition::Any,
        req: [500, 800, 200],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::TableStructure,
        roles: TABLE_ROLES,
        condition: MatchCondition::Any,
        req: [700, 600, 200],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::Code,
        roles: CODE_ROLES,
        condition: MatchCondition::HasContent,
        req: [1000, 300, 0],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::TextContent,
        roles: TEXT_ROLES,
        condition: MatchCondition::HasContent,
        req: [1000, 100, 0],
        excluded: false,
    },
    ReqRow {
        class: ReqClass::None,
        roles: UNKNOWN_ROLE,
        condition: MatchCondition::NoContent,
        req: EXCLUDED_REQ,
        excluded: true,
    },
    ReqRow {
        class: ReqClass::None,
        roles: STRUCTURAL_ROLES,
        condition: MatchCondition::Any,
        req: EXCLUDED_REQ,
        excluded: true,
    },
];

/// `RequirementTable req.v1` (ADR-0036 §3.7).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RequirementTable {
    pub version: &'static str,
    pub rows: &'static [ReqRow],
    pub fallback_class: ReqClass,
    pub fallback_req: [u16; CHANNEL_COUNT],
}

impl RequirementTable {
    /// The `req.v1` table.
    #[must_use]
    pub const fn v1() -> RequirementTable {
        RequirementTable {
            version: REQUIREMENT_TABLE_VERSION,
            rows: REQ_V1_ROWS,
            fallback_class: ReqClass::FallbackText,
            fallback_req: [1000, 100, 0],
        }
    }

    /// Evaluate the table in precedence order: redacted, unknown, rows, fallback.
    #[must_use]
    pub const fn evaluate(&self, node: &NodeFeatures) -> RequirementDecision {
        if node.redacted {
            return RequirementDecision::Redacted;
        }
        if !struct_known(node) {
            return RequirementDecision::Unknown;
        }
        let mut i = 0;
        while i < self.rows.len() {
            let row = &self.rows[i];
            if row.condition.matches(node) && role_in(node.role, row.roles) {
                if row.excluded {
                    return RequirementDecision::Excluded;
                }
                let req = row.req;
                return RequirementDecision::Scored {
                    class: row.class,
                    req,
                };
            }
            i += 1;
        }
        if has_content(node) {
            let req = self.fallback_req;
            RequirementDecision::Scored {
                class: self.fallback_class,
                req,
            }
        } else {
            RequirementDecision::Excluded
        }
    }
}

/// Whether `role` is in `roles` (small linear scan over const tables).
const fn role_in(role: u16, roles: &[u16]) -> bool {
    let mut i = 0;
    while i < roles.len() {
        if roles[i] == role {
            return true;
        }
        i += 1;
    }
    false
}

/// One edge-kind row of `WeightTable wt.v1` (ADR-0036 §3.7).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WeightRow {
    pub kind: EdgeKind,
    /// Heuristic prior `alpha_kind` in per-mille.
    pub prior: Milli,
    /// Alternative-path tier: 0 semantic, 1 containment, 2 sequence/geometry.
    pub tier: u8,
    /// Deterministic within-path kind preference (smaller is preferred): `DescribedBy` first.
    pub priority: u8,
}

const WEIGHT_V1_ROWS: &[WeightRow] = &[
    WeightRow {
        kind: EdgeKind::DescribedBy,
        prior: Milli(900),
        tier: 0,
        priority: 0,
    },
    WeightRow {
        kind: EdgeKind::LabelledBy,
        prior: Milli(950),
        tier: 0,
        priority: 1,
    },
    WeightRow {
        kind: EdgeKind::Controls,
        prior: Milli(850),
        tier: 0,
        priority: 2,
    },
    WeightRow {
        kind: EdgeKind::FlowsTo,
        prior: Milli(800),
        tier: 0,
        priority: 3,
    },
    WeightRow {
        kind: EdgeKind::Child,
        prior: Milli(900),
        tier: 1,
        priority: 4,
    },
    WeightRow {
        kind: EdgeKind::FlowNext,
        prior: Milli(800),
        tier: 2,
        priority: 5,
    },
    WeightRow {
        kind: EdgeKind::GeomBelow,
        prior: Milli(500),
        tier: 2,
        priority: 6,
    },
    WeightRow {
        kind: EdgeKind::GeomRightOf,
        prior: Milli(500),
        tier: 2,
        priority: 7,
    },
];

/// `WeightTable wt.v1` (ADR-0036 §3.3, §3.7).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WeightTable {
    pub version: &'static str,
    pub rows: &'static [WeightRow],
    /// Structural factor when both endpoints are `struct_known` and not redacted.
    pub c_struct_known: Milli,
    /// Structural factor otherwise.
    pub c_struct_unknown: Milli,
}

impl WeightTable {
    /// The `wt.v1` table.
    #[must_use]
    pub const fn v1() -> WeightTable {
        WeightTable {
            version: WEIGHT_TABLE_VERSION,
            rows: WEIGHT_V1_ROWS,
            c_struct_known: Milli(1000),
            c_struct_unknown: Milli(750),
        }
    }

    /// Row of one edge kind (every [`EdgeKind`] has a row in `wt.v1`).
    #[must_use]
    pub fn row(&self, kind: EdgeKind) -> Option<WeightRow> {
        self.rows.iter().copied().find(|row| row.kind == kind)
    }

    /// Heuristic kind prior.
    #[must_use]
    pub fn prior(&self, kind: EdgeKind) -> Milli {
        self.row(kind).map_or(Milli::ZERO, |row| row.prior)
    }

    /// Alternative-path tier (0 semantic, 1 containment, 2 sequence/geometry).
    #[must_use]
    pub fn tier(&self, kind: EdgeKind) -> u8 {
        self.row(kind).map_or(u8::MAX, |row| row.tier)
    }

    /// Deterministic kind preference used for path tie-breaking.
    #[must_use]
    pub fn priority(&self, kind: EdgeKind) -> u8 {
        self.row(kind).map_or(u8::MAX, |row| row.priority)
    }

    /// `w = clamp(round_half_up(prior * c_struct / 1000), 1, 1000)` for a non-redacted edge.
    #[must_use]
    pub fn weight_from_struct(&self, kind: EdgeKind, c_struct: Milli) -> Milli {
        let prior = u128::from(self.prior(kind).clamped_value());
        let c = u128::from(c_struct.clamped_value());
        let rounded = crate::units::round_half_up(prior * c, u128::from(MILLI));
        let clamped = rounded.clamp(1, u128::from(MILLI));
        Milli(u16::try_from(clamped).unwrap_or(MILLI))
    }

    /// Edge weight from the two endpoint feature records (ADR-0036 §3.3): redacted endpoints
    /// carry `w = 0`; otherwise `c_struct = 1000` when both are `struct_known`, else `750`.
    #[must_use]
    pub fn edge_weight(
        &self,
        kind: EdgeKind,
        first: &NodeFeatures,
        second: &NodeFeatures,
    ) -> Milli {
        if first.redacted || second.redacted {
            return Milli::ZERO;
        }
        let c_struct = if struct_known(first) && struct_known(second) {
            self.c_struct_known
        } else {
            self.c_struct_unknown
        };
        self.weight_from_struct(kind, c_struct)
    }
}

/// `FieldParams field.v1` (ADR-0036 §3.7): fixed thresholds and hard limits.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FieldParams {
    /// Presentability threshold `theta` (default 0.5 = 32768).
    pub theta: Frac16,
    /// Channel penalty `lambda` (default 0.15 = 150 per-mille).
    pub lambda: Milli,
    /// Alternative path hop limit (default and hard maximum 2).
    pub max_hops: u8,
    /// Graph snapshot node limit passed to the GV builder (default 50 000).
    pub max_nodes: usize,
    /// Whether the GV builder includes geometric edges (default true).
    pub include_geometry: bool,
    /// Encoder scale limit for 0.6c (default and hard maximum 4096 scalars).
    pub max_scalars: u32,
    /// RRF constant for 0.6c (default 60).
    pub rrf_k: u32,
    /// RRF view weights in per-mille (default text 1000, structure 500, graph 250).
    pub rrf_weights_milli: [u16; 3],
}

impl FieldParams {
    /// The `field.v1` defaults.
    #[must_use]
    pub const fn v1() -> FieldParams {
        FieldParams {
            theta: Frac16::HALF,
            lambda: Milli(150),
            max_hops: crate::units::MAX_ALT_HOPS,
            max_nodes: DEFAULT_MAX_NODES,
            include_geometry: true,
            max_scalars: ENCODING_MAX_SCALARS,
            rrf_k: RRF_K,
            rrf_weights_milli: RRF_WEIGHTS_MILLI,
        }
    }

    /// Copy with the hard limits enforced: `lambda <= 1000`, `max_hops <= 2`,
    /// `max_scalars <= 4096`.
    #[must_use]
    pub const fn sanitized(&self) -> FieldParams {
        FieldParams {
            theta: self.theta,
            lambda: self.lambda.clamped(),
            max_hops: if self.max_hops > crate::units::MAX_ALT_HOPS {
                crate::units::MAX_ALT_HOPS
            } else {
                self.max_hops
            },
            max_nodes: self.max_nodes,
            include_geometry: self.include_geometry,
            max_scalars: if self.max_scalars > ENCODING_MAX_SCALARS {
                ENCODING_MAX_SCALARS
            } else {
                self.max_scalars
            },
            rrf_k: self.rrf_k,
            rrf_weights_milli: self.rrf_weights_milli,
        }
    }
}

impl Default for FieldParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// Versions and values stamped into a field snapshot (`gorca.field.v1`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FieldParamsMeta {
    pub field_version: &'static str,
    pub requirement_table: &'static str,
    pub weight_table: &'static str,
    pub theta_q16: u16,
    pub lambda_milli: u16,
    pub max_hops: u8,
    pub max_nodes: usize,
    pub include_geometry: bool,
    pub max_scalars: u32,
    pub rrf_k: u32,
    pub rrf_weights_milli: [u16; 3],
}

impl FieldParamsMeta {
    /// Build metadata from sanitised parameters.
    #[must_use]
    pub const fn new(params: &FieldParams) -> FieldParamsMeta {
        let p = params.sanitized();
        FieldParamsMeta {
            field_version: FIELD_VERSION,
            requirement_table: REQUIREMENT_TABLE_VERSION,
            weight_table: WEIGHT_TABLE_VERSION,
            theta_q16: p.theta.0,
            lambda_milli: p.lambda.0,
            max_hops: p.max_hops,
            max_nodes: p.max_nodes,
            include_geometry: p.include_geometry,
            max_scalars: p.max_scalars,
            rrf_k: p.rrf_k,
            rrf_weights_milli: p.rrf_weights_milli,
        }
    }
}
