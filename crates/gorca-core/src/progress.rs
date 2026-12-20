// SPDX-License-Identifier: GPL-3.0-or-later
//! Progress reporting for focused progress bars/meters and the Shell's level read-back
//! (ADR-0017 CU-7, S-7).
//!
//! A small tracker parses a leading percentage from the value text, reports at most once per
//! node per second, and resets on focus change or value source loss. The Reader emits the
//! localized percentage and/or `CueId::ProgressTick` according to `report.progress`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gorca_i18n::{Lang, MsgId as M, tf_in};
use gorca_model::NodeKey;

use crate::feedback::{Plan, progress_plan, progress_tone};
use crate::reader::{Reader, ReaderEffect, ReaderEffects};

/// The minimum interval between two reports for one node.
const REPORT_GAP: Duration = Duration::from_secs(1);

/// Parse a leading integer 0..=100 from a value text such as `50%`, `50` or a localized
/// `25 percent`. A value that does not start with digits, is above 100, or has a decimal part
/// (`50.5%`, `50,5%`) is unknown and ignored; anything after the leading integer (a unit word,
/// `%`, text) is allowed.
pub(crate) fn parse_percent(text: &str) -> Option<u8> {
    let s = text.trim();
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &s[digits.len()..];
    if !rest
        .chars()
        .next()
        .is_none_or(|c| c == '%' || c.is_whitespace())
    {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    u8::try_from(n).ok().filter(|n| *n <= 100)
}

#[derive(Copy, Clone, Debug)]
struct Entry {
    last_reported: Option<u8>,
    last_at: Option<Instant>,
}

/// Per-node progress state. One entry per node is bounded by the few value sources alive; a
/// focus change clears them.
#[derive(Debug, Default)]
pub(crate) struct ProgressTracker {
    entries: HashMap<NodeKey, Entry>,
}

impl ProgressTracker {
    /// Observe a value of `node`. `None` when the value is unknown/indeterminate (which resets
    /// this node's state), unchanged from the last report, or inside the one-second gap.
    pub(crate) fn observe(
        &mut self,
        node: NodeKey,
        value: Option<&str>,
        now: Instant,
    ) -> Option<u8> {
        let percent = parse_percent(value?)?;
        let entry = self.entries.entry(node).or_insert(Entry {
            last_reported: None,
            last_at: None,
        });
        if entry.last_reported == Some(percent) {
            return None;
        }
        if let Some(at) = entry.last_at
            && now.saturating_duration_since(at) < REPORT_GAP
        {
            return None;
        }
        entry.last_reported = Some(percent);
        entry.last_at = Some(now);
        Some(percent)
    }

    /// Forget a value source that could not be read or whose value became unknown.
    pub(crate) fn forget(&mut self, node: NodeKey) {
        self.entries.remove(&node);
    }

    /// Focus changed: start over.
    pub(crate) fn reset(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Reader {
    /// Feed a value text for `node` and return a percentage when a report is due.
    pub(crate) fn progress_observe(&mut self, node: NodeKey, value: Option<&str>) -> Option<u8> {
        if value.is_none() {
            self.progress.forget(node);
            return None;
        }
        if let Some(p) = self.progress.observe(node, value, self.now) {
            Some(p)
        } else {
            if parse_percent(value.unwrap_or_default()).is_none() {
                self.progress.forget(node);
            }
            None
        }
    }

    /// Emit the progress report for `percent` under `report.progress`: localized percentage
    /// and/or `CueId::ProgressTick`, speech first.
    pub(crate) fn emit_progress(&mut self, percent: u8, fx: &mut ReaderEffects) {
        let mode = self.cmd.effective.report.progress;
        let plan: Plan = progress_plan(mode, self.cues_available());
        if plan.speech {
            let lang = Lang::from_code(&self.cmd.effective.speech.language);
            let text = tf_in(
                lang,
                M::ProgressPercent,
                &[("n", u64::from(percent).into())],
            );
            self.say_queued(&text, fx);
        }
        if plan.cue {
            fx.push(ReaderEffect::Cue(progress_tone(percent)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{AppId, ConnectorId, LocalId};

    fn key(n: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(n),
        }
    }

    #[test]
    fn percent_parsing_accepts_leading_integers_in_range() {
        assert_eq!(parse_percent("50%"), Some(50));
        assert_eq!(parse_percent("50"), Some(50));
        assert_eq!(parse_percent(" 50 % "), Some(50));
        assert_eq!(parse_percent("0%"), Some(0));
        assert_eq!(parse_percent("100"), Some(100));
        assert_eq!(parse_percent("007%"), Some(7));
        assert_eq!(parse_percent("25 percent"), Some(25));
        assert_eq!(parse_percent("25 процентов"), Some(25));
        assert_eq!(parse_percent("50% done"), Some(50));
        assert_eq!(parse_percent("50 of 100"), Some(50));
    }

    #[test]
    fn percent_parsing_ignores_unknown_and_indeterminate_values() {
        for s in [
            "",
            " ",
            "%",
            "indeterminate",
            "unknown",
            "-5",
            "101%",
            "255",
            "50.5%",
            "50,5%",
            "abc 50",
            "٥٠%",
        ] {
            assert_eq!(parse_percent(s), None, "{s:?}");
        }
        assert_eq!(parse_percent("99999999999999999999"), None);
    }

    #[test]
    fn the_tracker_reports_changes_at_most_once_per_second() {
        let n = key(1);
        let t = Instant::now();
        let mut tr = ProgressTracker::default();
        assert_eq!(tr.observe(n, None, t), None);
        assert_eq!(tr.observe(n, Some("indeterminate"), t), None);
        assert_eq!(tr.len(), 0);
        assert_eq!(tr.observe(n, Some("10%"), t), Some(10));
        // A repeated value does not report again, even after the gap.
        assert_eq!(tr.observe(n, Some("10%"), t + REPORT_GAP), None);
        // Within one second a new value is suppressed, not recorded as reported.
        assert_eq!(
            tr.observe(n, Some("20%"), t + Duration::from_millis(500)),
            None
        );
        // After the gap the latest change reports.
        assert_eq!(
            tr.observe(n, Some("30%"), t + Duration::from_millis(1100)),
            Some(30)
        );
        // Another node has its own window.
        assert_eq!(
            tr.observe(key(2), Some("30%"), t + Duration::from_millis(1100)),
            Some(30)
        );
        // Value source loss resets the entry.
        tr.forget(n);
        assert_eq!(
            tr.observe(n, Some("30%"), t + Duration::from_millis(1200)),
            Some(30)
        );
    }

    #[test]
    fn reset_clears_every_node() {
        let mut tr = ProgressTracker::default();
        let t = Instant::now();
        assert_eq!(tr.observe(key(1), Some("5%"), t), Some(5));
        assert_eq!(tr.observe(key(2), Some("6%"), t), Some(6));
        assert_eq!(tr.len(), 2);
        tr.reset();
        assert_eq!(tr.len(), 0);
        assert_eq!(tr.observe(key(1), Some("5%"), t), Some(5));
    }
}
