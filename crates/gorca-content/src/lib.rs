// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-content`: the pure deterministic, model-free content backend math of Block 0.7.0
//! (ADR-0037).
//!
//! Neutral, tokio-free, no I/O and no connector/graph/represent types. It depends only on
//! `gorca-vector` and `smallvec` and provides:
//!
//! * [`views`]: `View`, 5-bit availability masks, D=512 block layout and validated unit
//!   [`views::ViewSet`]s;
//! * [`fusion`]: explicit-mask `fusion.v1` weights and block fusion (empty mask -> `None`, no
//!   finite-shift softmax), canonical [`fusion::cos_q16`], [`fusion::fused_cos_q16`], the
//!   mask-ceiling rule [`fusion::mask_ceiling`]/[`fusion::effective_tau_q16`] and the
//!   allocation-free materialized fused cosine;
//! * [`similarity`]: per-space calibrated `similarity.v2` thresholds and `kmax`, self-excluded
//!   directed/symmetric content graph, lazy fused kNN and the calibration helper (fused
//!   predicates use the mask-ceiling-scaled threshold; uncalibrated spaces fail closed);
//! * [`enrich`]: closed-form one-step modality-separated enrichment with `inferred_mask`;
//! * [`rank`]: asymmetric degraded-query Related v2 weighted-RRF ranking;
//! * [`semantic`]: separately scored `semantic_alt.v1` `ContentSimilar` scan for `Uncovered`
//!   sources (direct one-hop, mask-ceiling threshold, optional enrichment; no `psi`/graph);
//! * [`channels`]: diagnostic `channels.v1` view-to-output crosswalk;
//! * [`eval`]: offline IR metrics, `L_mask`/`L_cls`/`L_con` references and label-leak
//!   diagnostics;
//! * [`separation`]: the Proposition A truth-separation invariant helper;
//! * [`export`] / [`explain`]: deterministic text-free `gorca.content.v1` serialisation and
//!   structured diagnostics.

pub mod channels;
pub mod enrich;
pub mod error;
pub mod eval;
pub mod explain;
pub mod export;
pub mod fusion;
pub mod learned;
pub mod rank;
pub mod semantic;
pub mod separation;
pub mod similarity;
pub mod views;
pub mod weights;

#[cfg(test)]
mod learned_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod weights_tests;

pub use channels::{
    CHANNELS_V1, CHANNELS_VERSION, ChannelCrosswalk, ChannelStatus, OutputChannel, channel_for,
};
pub use enrich::{DEFAULT_BETA_MILLI, ENRICH_VERSION, EnrichParams, Enriched, enrich};
pub use error::ContentError;
pub use eval::{
    LOSS_CLS_WEIGHT, LOSS_CON_WEIGHT, LOSS_MASK_WEIGHT, LabelLeakCase, LabelLeakReport,
    average_precision, combined_loss, cross_modal_f1, diversity_at_k, label_leak_diagnostic,
    loss_cls, loss_con, loss_mask, mrr_at_k, ndcg_at_k, one_nn_accuracy, precision_at_k,
    recall_at_k, recovery_cosine,
};
pub use explain::{
    EnrichmentExplain, FusionExplain, KNeighbourExplain, RankListExplain, RankingExplain,
    ThresholdExplain, explain_enrichment, explain_fusion, explain_knn, explain_ranking,
    explain_space, explain_thresholds,
};
pub use export::{
    CONTENT_SCHEMA, ContentExportHeader, ContentExportNode, ContentExportParams, to_jsonl,
};
pub use fusion::{
    DEFAULT_PRIORS_MILLI, FUSION_VERSION, FuseParams, Q16_REFERENCE, cos_q16, effective_tau_q16,
    finite_shift_defect_example, fuse, fused_cos_q16, mask_ceiling, materialized_fused_cos_q16,
    q16_from_cosine, weights,
};
pub use learned::{
    LEARNED_OPERATOR_VERSION, LEARNED_RANK_VERSION, LearnedEnriched, LearnedOperators,
    ProjectedViewSet, fixed_matrix_attention, fixed_projection, learned_effective_tau_q16,
    learned_fuse, learned_mask_ceiling, masked_softmax, rank_related_v2_learned,
    semantic_alternative_learned,
};
pub use rank::{
    RELATED_V2_VERSION, RELATED_V2_WEIGHTS_MILLI, RRF_K, RelatedQuery, RelatedRanking,
    RelatedV2Params, rank_related_v2,
};
pub use semantic::{
    SEMANTIC_ALT_TAU_Q16, SEMANTIC_ALT_VERSION, SemanticAlt, SemanticAltKind, SemanticAltParams,
    semantic_alternative,
};
pub use separation::{
    BackendOutput, TRUTH_SEPARATION_VERSION, TruthViolation, check_proposition_a,
};
pub use similarity::{
    BASE_TAU_GRID_COS, CalibratedSpace, CalibrationStats, ContentEdge, ContentGraph,
    EXTENDED_TAU_GRID_COS, KMAX_GRID, MAX_GRAPH_NODES, MAX_KMAX, SIMILARITY_V2,
    SIMILARITY_V2_ENTRIES, SIMILARITY_V3, SIMILARITY_V3_ENTRIES, SIMILARITY_V3_VERSION,
    SIMILARITY_VERSION, SimilarityParams, SimilarityTable, SpaceId, SymMode,
    build_calibrated_graph, build_content_graph, calibrate_space, calibration_stats,
    edge_weight_milli, knn_fused, knn_fused_calibrated, tau_grid_q16,
};
pub use views::{
    ACTIVE_VIEWS_MASK, ALL_VIEWS_MASK, BLOCK, BLOCK_DIMS, COMMON_DIM, VIEW_COUNT, View, ViewMask,
    ViewSet,
};
pub use weights::{
    ALIGN, AlignedF32, MAX_HEADER_BYTES, MAX_OWN_PACK_BYTES, MAX_PACK_BYTES, MAX_TENSOR_DIM,
    MAX_TENSOR_DIMS, MAX_TENSORS, PackHeader, PackKind, PackSummary, SimilarityRow, TensorSpec,
    WEIGHTS_FORMAT_VERSION, WEIGHTS_MAGIC, WEIGHTS_OPERATOR_VERSION, WEIGHTS_SIMILARITY_VERSION,
    WEIGHTS_VERSION, WeightPack, WeightsError, encode_pack, verify_weights_bytes,
};
