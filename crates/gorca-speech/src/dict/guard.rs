// SPDX-License-Identifier: GPL-3.0-or-later
//! Silence guard (ADR-0017 DM-5): a compiled layer that destroys most of a fixed probe corpus is
//! rejected before it can be activated.

use smallvec::SmallVec;

use super::{CompiledLayer, DiagKind, DictDiag, apply_layer};

const PROBES_EN: &str = include_str!("../../data/dict/probes-en.txt");
const PROBES_RU: &str = include_str!("../../data/dict/probes-ru.txt");

/// Probe sentences and short words grouped by normalized language tag.
#[derive(Clone, Debug, Default)]
pub struct ProbeCorpus {
    entries: SmallVec<[(String, String); 4]>,
}

impl ProbeCorpus {
    fn from_text(tag: &str, text: &str) -> Self {
        let joined = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        let mut corpus = Self::default();
        if !joined.is_empty() {
            corpus.entries.push((tag.to_owned(), joined));
        }
        corpus
    }

    /// The built-in English and Russian probe corpus (~2 KiB each).
    pub fn builtin() -> Self {
        let mut corpus = Self::from_text("en", PROBES_EN);
        corpus
            .entries
            .extend(Self::from_text("ru", PROBES_RU).entries);
        corpus
    }

    pub fn push(&mut self, tag: &str, text: &str) {
        let norm =
            crate::lang::normalize_tag(tag).map_or_else(|| tag.to_owned(), |t| t.to_string());
        self.entries.push((norm, text.to_owned()));
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(t, s)| (t.as_str(), s.as_str()))
    }
}

/// Reject a layer whose output on any probe language loses at least 90 % of the probe characters
/// or is empty (DM-5).
pub fn check_silence(layer: &CompiledLayer, probes: &ProbeCorpus) -> Result<(), DictDiag> {
    for (tag, text) in probes.entries() {
        let input_chars = text.chars().count();
        if input_chars == 0 {
            continue;
        }
        let out = apply_layer(layer, tag, text);
        let out_chars = out.chars().count();
        if out_chars == 0 || out_chars.saturating_mul(10) <= input_chars {
            return Err(DictDiag::new(
                "silence_guard",
                None,
                None,
                DiagKind::Guard,
                format!("dict_silence_guard:{tag}:{out_chars}/{input_chars}"),
            ));
        }
    }
    Ok(())
}
