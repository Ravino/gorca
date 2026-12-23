// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic `gorca.content.v1` JSONL serialisation (ADR-0037 §4.4), library-only.
//!
//! Byte-equal for the same header/nodes/edges; no timestamps, text, names, keys or vectors.
//! The caller supplies the already-formatted scope JSON and status/class names so this crate
//! stays free of graph/represent/connector types.

use std::fmt::Write as _;

use crate::error::ContentError;
use crate::similarity::ContentEdge;

/// Export schema identifier.
pub const CONTENT_SCHEMA: &str = "gorca.content.v1";

/// Version/parameter block of the export header.
#[derive(Copy, Clone, Debug)]
pub struct ContentExportParams<'a> {
    pub views: &'a str,
    pub encoders: &'a str,
    pub fusion_version: &'a str,
    pub fusion_prior_milli: [u16; 5],
    pub similarity_version: &'a str,
    pub tau_q16_per_space: &'a [(&'a str, u16, u16)],
    pub directed: bool,
    pub symmetric_mode: &'a str,
    pub enrich_version: &'a str,
    pub beta_milli: [u16; 5],
    pub semantic_alt_version: &'a str,
    pub content_dim: usize,
}

/// Export header.
#[derive(Copy, Clone, Debug)]
pub struct ContentExportHeader<'a> {
    pub scope_json: &'a str,
    pub revision: u64,
    pub epoch: u64,
    pub truncated: bool,
    pub params: ContentExportParams<'a>,
}

/// One node row.
#[derive(Copy, Clone, Debug)]
pub struct ContentExportNode<'a> {
    pub i: u32,
    pub role: u16,
    pub depth: u8,
    pub redacted: bool,
    pub view_mask: u8,
    pub status: &'a str,
    pub class: &'a str,
    pub inferred_mask: u8,
}

/// Serialise the header, then nodes in input order, then edges sorted `(from, to, views_mask)`.
///
/// # Errors
/// [`ContentError::Export`] when the formatter rejects output (in-memory `String` never does).
pub fn to_jsonl(
    header: &ContentExportHeader<'_>,
    nodes: &[ContentExportNode<'_>],
    edges: &[ContentEdge],
) -> Result<String, ContentError> {
    let mut out = String::new();
    write_header(&mut out, header, nodes.len(), edges.len()).map_err(|_| ContentError::Export)?;
    for node in nodes {
        writeln!(
            out,
            "{{\"kind\":\"node\",\"i\":{},\"role\":{},\"depth\":{},\"redacted\":{},\"view_mask\":{},\"status\":\"{}\",\"class\":\"{}\",\"inferred_mask\":{}}}",
            node.i,
            node.role,
            node.depth,
            node.redacted,
            node.view_mask,
            node.status,
            node.class,
            node.inferred_mask
        )
        .map_err(|_| ContentError::Export)?;
    }
    let mut sorted: Vec<ContentEdge> = edges.to_vec();
    sorted.sort_by_key(|e| (e.from, e.to, e.views_mask));
    for edge in sorted {
        writeln!(
            out,
            "{{\"kind\":\"edge\",\"graph\":\"similarity\",\"from\":{},\"to\":{},\"cos_q16\":{},\"weight_milli\":{},\"views_mask\":{}}}",
            edge.from, edge.to, edge.cos_q16, edge.weight_milli, edge.views_mask
        )
        .map_err(|_| ContentError::Export)?;
    }
    Ok(out)
}

fn write_header(
    out: &mut String,
    header: &ContentExportHeader<'_>,
    node_count: usize,
    edge_count: usize,
) -> std::fmt::Result {
    let p = &header.params;
    write!(
        out,
        "{{\"kind\":\"content\",\"schema\":\"{CONTENT_SCHEMA}\",\"scope\":{},\"revision\":{},\"epoch\":{},\"truncated\":{},\"params\":{{\"views\":\"{}\",\"encoders\":\"{}\",\"fusion_version\":\"{}\",\"fusion_prior_milli\":[{},{},{},{},{}],\"similarity_version\":\"{}\",\"tau_q16_per_space\":[",
        header.scope_json,
        header.revision,
        header.epoch,
        header.truncated,
        p.views,
        p.encoders,
        p.fusion_version,
        p.fusion_prior_milli[0],
        p.fusion_prior_milli[1],
        p.fusion_prior_milli[2],
        p.fusion_prior_milli[3],
        p.fusion_prior_milli[4],
        p.similarity_version
    )?;
    for (i, &(space, tau, kmax)) in p.tau_q16_per_space.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write!(
            out,
            "{{\"space\":\"{space}\",\"tau_q16\":{tau},\"kmax\":{kmax}}}"
        )?;
    }
    writeln!(
        out,
        "],\"kmax\":{},\"directed\":{},\"symmetric_mode\":\"{}\",\"enrich_version\":\"{}\",\"beta_milli\":[{},{},{},{},{}],\"semantic_alt_version\":\"{}\",\"content_dim\":{}}},\"counts\":{{\"nodes\":{},\"edges\":{}}}}}",
        p.tau_q16_per_space
            .iter()
            .map(|&(_, _, kmax)| kmax)
            .max()
            .unwrap_or(0),
        p.directed,
        p.symmetric_mode,
        p.enrich_version,
        p.beta_milli[0],
        p.beta_milli[1],
        p.beta_milli[2],
        p.beta_milli[3],
        p.beta_milli[4],
        p.semantic_alt_version,
        p.content_dim,
        node_count,
        edge_count
    )
}
