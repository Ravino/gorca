// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic JSONL export of a [`FieldSnapshot`] (`gorca.field.v1`, ADR-0036 §4.4).
//!
//! Byte-equal for the same snapshot and parameters. No timestamps, no raw text, no lengths and
//! no stable hashes: only role, depth, redaction bit, requirements, coverage, status, class,
//! alternative, and per-edge from/to/kind/weight/psi. Separate from the GV JSONL export.

use std::io::Write;

use crate::field::FieldSnapshot;
use crate::math::CoverageStatus;
use crate::tables::ReqClass;
use crate::units::ChannelMask;

fn write_scope<W: Write + ?Sized>(
    out: &mut W,
    scope: gorca_graph::GraphScope,
) -> std::io::Result<()> {
    match scope {
        gorca_graph::GraphScope::Surface(key) => write!(
            out,
            "{{\"kind\":\"surface\",\"connector\":{},\"serial\":{},\"local\":{}}}",
            key.app.connector.0, key.app.serial, key.local.0
        ),
        gorca_graph::GraphScope::Document(id) => {
            write!(out, "{{\"kind\":\"document\",\"id\":{}}}", id.0)
        }
        gorca_graph::GraphScope::Desktop => out.write_all(b"{\"kind\":\"desktop\"}"),
    }
}

fn channel_names(mask: ChannelMask) -> String {
    let mut names = String::new();
    for channel in mask.iter() {
        if !names.is_empty() {
            names.push('+');
        }
        names.push_str(channel.name());
    }
    names
}

/// Write the field snapshot as JSONL, streaming to `out`.
pub fn write_jsonl<W: Write + ?Sized>(field: &FieldSnapshot, out: &mut W) -> std::io::Result<()> {
    let meta = &field.meta;
    let params = &meta.params;
    write!(
        out,
        "{{\"kind\":\"field\",\"schema\":\"{}\",\"scope\":",
        meta.schema
    )?;
    write_scope(out, meta.scope)?;
    writeln!(
        out,
        ",\"revision\":{},\"epoch\":{},\"truncated\":{},\"params\":{{\"field_version\":\"{}\",\"requirement_table\":\"{}\",\"weight_table\":\"{}\",\"theta_q16\":{},\"lambda_milli\":{},\"max_hops\":{},\"max_nodes\":{},\"include_geometry\":{},\"max_scalars\":{},\"rrf_k\":{},\"rrf_weights_milli\":[{},{},{}]}},\"channels\":\"{}\",\"availability\":[{},{},{}],\"context\":[{},{},{}]}}",
        meta.revision,
        meta.epoch.0,
        meta.truncated,
        params.field_version,
        params.requirement_table,
        params.weight_table,
        params.theta_q16,
        params.lambda_milli,
        params.max_hops,
        params.max_nodes,
        params.include_geometry,
        params.max_scalars,
        params.rrf_k,
        params.rrf_weights_milli[0],
        params.rrf_weights_milli[1],
        params.rrf_weights_milli[2],
        channel_names(ChannelMask::from_bits(meta.channels_mask)),
        meta.availability[0],
        meta.availability[1],
        meta.availability[2],
        meta.context[0],
        meta.context[1],
        meta.context[2]
    )?;
    for (i, node) in field.nodes.iter().enumerate() {
        let identity = field.identities.get(i).copied().unwrap_or_default();
        let status = CoverageStatus::from_code(node.status).unwrap_or(CoverageStatus::Unknown);
        let class = ReqClass::from_code(node.class).unwrap_or(ReqClass::None);
        write!(
            out,
            "{{\"kind\":\"node\",\"i\":{i},\"role\":{},\"depth\":{},\"redacted\":{},\"req\":[{},{},{}],\"phi\":{},\"status\":\"{}\",\"class\":\"{}\",\"alt\":",
            identity.role,
            identity.depth,
            identity.redacted,
            node.req[0],
            node.req[1],
            node.req[2],
            node.phi,
            status.name(),
            class.name()
        )?;
        match node.alternative() {
            Some(alt) => write!(
                out,
                "{{\"target\":{},\"hops\":{},\"kind\":\"{}\"}}}}",
                alt.target,
                alt.hops,
                alt.kind.name()
            )?,
            None => out.write_all(b"null}")?,
        }
        out.write_all(b"\n")?;
    }
    for i in 0..field.nodes.len() {
        let Some(range) = (|| {
            let lo = usize::try_from(*field.edge_offsets.get(i)?).ok()?;
            let hi = usize::try_from(*field.edge_offsets.get(i + 1)?).ok()?;
            Some(lo..hi.min(field.edge_targets.len()))
        })() else {
            continue;
        };
        for e in range {
            let Some(&target) = field.edge_targets.get(e) else {
                continue;
            };
            let Some(&kind) = field.edge_kinds.get(e) else {
                continue;
            };
            let weight = field.edge_weight.get(e).copied().unwrap_or(0);
            let edge_psi = field.edge_psi.get(e).copied().unwrap_or(0);
            writeln!(
                out,
                "{{\"kind\":\"edge\",\"from\":{i},\"to\":{target},\"edge\":\"{}\",\"weight\":{weight},\"psi\":{edge_psi}}}",
                kind.name()
            )?;
        }
    }
    Ok(())
}

/// Convenience for tests/diagnostics: the JSONL export as bytes.
#[must_use]
pub fn to_jsonl(field: &FieldSnapshot) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = write_jsonl(field, &mut out);
    out
}
