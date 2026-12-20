// SPDX-License-Identifier: GPL-3.0-or-later
//! JSONL export of a [`GraphSnapshot`] (GV-3/GV-5): one node line, then one edge line per edge.
//!
//! Deterministic byte-equal for the same input and keys. No raw text is ever written; node lines
//! carry only the fixed [`crate::NodeFeatures`] fields and edge lines `(from, to, kind)`.

use std::io::Write;

use crate::types::GraphSnapshot;

/// Write the snapshot as JSONL, streaming to `out`. Returns the underlying write error.
pub fn write_jsonl<W: Write + ?Sized>(
    snapshot: &GraphSnapshot,
    out: &mut W,
) -> std::io::Result<()> {
    for (i, n) in snapshot.nodes.iter().enumerate() {
        write!(
            out,
            "{{\"kind\":\"node\",\"index\":{i},\"role\":{},\"flags\":{},\"depth\":{},\"toolkit\":{},\"redacted\":{},\"sibling_index\":{},\"child_count\":{},\"name_len\":{},\"desc_len\":{},\"text_len\":{},\"app_class\":{},\"sem_rev\":{}",
            n.role,
            n.flags,
            n.depth,
            n.toolkit,
            n.redacted,
            n.sibling_index,
            n.child_count,
            n.name_len,
            n.desc_len,
            n.text_len,
            n.app_class,
            n.sem_rev
        )?;
        if let Some(b) = n.bounds {
            write!(out, ",\"bounds\":[{},{},{},{}]", b[0], b[1], b[2], b[3])?;
        } else {
            write!(out, ",\"bounds\":null")?;
        }
        writeln!(
            out,
            ",\"name_hash\":{},\"desc_hash\":{},\"stable_hash\":{}}}",
            n.name_hash, n.desc_hash, n.stable_hash
        )?;
    }
    for i in 0..snapshot.nodes.len() {
        let lo = usize::try_from(snapshot.edge_offsets[i]).unwrap_or(0);
        let hi = usize::try_from(snapshot.edge_offsets[i + 1]).unwrap_or(lo);
        for e in lo..hi.min(snapshot.edge_targets.len()) {
            writeln!(
                out,
                "{{\"kind\":\"edge\",\"from\":{i},\"to\":{},\"edge\":\"{}\"}}",
                snapshot.edge_targets[e],
                snapshot.edge_kinds[e].name()
            )?;
        }
    }
    Ok(())
}

/// Convenience for tests: the JSONL export as bytes.
pub fn to_jsonl(snapshot: &GraphSnapshot) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = write_jsonl(snapshot, &mut out);
    out
}
