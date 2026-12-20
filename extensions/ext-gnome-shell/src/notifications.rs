// SPDX-License-Identifier: GPL-3.0-or-later
//! In-memory notification history (M15a S-4, ADR-0034 section 2.3).
//!
//! The core hands every notice read of the Shell here (`Hooks::notice` or the native adapter).
//! Banners are kept in a small ring in memory only; nothing is never written to disk. A banner
//! whose text matches any obvious-secret detector of ADR-0002 X-11 is dropped whole and never
//! enters the ring. The ring is exposed as the `notifications` chooser source: Enter moves to the
//! originating application/window when it is alive and dismisses the record; Shift+Enter copies
//! the notification text (the clipboard write is the core's M15 path).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use gorca_ext_api::i18n;
use gorca_ext_api::{
    ListActRequest, ListCategory, ListEffect, ListItem, ListItemAction, ListItemState,
    ListPageData, ListPageReply, ListPageRequest, ListSourceInfo,
};

use crate::NAME;
use crate::role;

/// The chooser registry name (ADR-0034 section 2.3: `notifications.list` opens `notifications`).
pub const SOURCE_NAME: &str = "notifications";
/// Records kept in memory; the oldest are dropped beyond this.
pub const MAX_RECORDS: usize = 32;
/// Largest page returned by the source (ADR-0034 call-size sanity limit).
pub const PAGE_ITEMS: usize = 64;
/// Longest single text field kept from a banner, in characters.
const MAX_FIELD_CHARS: usize = 400;
/// X-11: a whitespace-free run at least this long may be a secret when its entropy is high.
const ENTROPY_MIN_RUN: usize = 32;
/// Assignment keys that make a following value look like a secret (X-11).
const ASSIGNMENT_KEYS: &[&str] = &[
    "password", "passwd", "secret", "token", "api_key", "api-key", "apikey", "auth", "bearer",
];

/// One remembered notification. Text is only in memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Record {
    pub id: u64,
    pub app: String,
    pub title: String,
    pub body: String,
}

impl Record {
    /// The text Shift+Enter copies.
    pub fn text(&self) -> String {
        let mut out = String::new();
        if !self.app.is_empty() {
            out.push_str(&self.app);
            out.push_str(": ");
        }
        out.push_str(&self.title);
        if !self.body.is_empty() {
            if !self.title.is_empty() {
                out.push_str(" - ");
            }
            out.push_str(&self.body);
        }
        out
    }

    /// The item detail shown by the chooser: application and body.
    fn detail(&self) -> Option<String> {
        match (self.app.is_empty(), self.body.is_empty()) {
            (true, true) => None,
            (false, true) => Some(self.app.clone()),
            (true, false) => Some(self.body.clone()),
            (false, false) => Some(format!("{} - {}", self.app, self.body)),
        }
    }

    fn item(&self) -> ListItem {
        ListItem {
            label: if self.title.is_empty() {
                self.body.clone()
            } else {
                self.title.clone()
            },
            detail: self.detail(),
            lang: None,
            key: self.id,
            level: None,
            state: ListItemState::default(),
            actions: vec![ListItemAction::Move, ListItemAction::CopyText],
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    next_id: u64,
    records: VecDeque<Record>,
}

/// The in-memory ring. Shared by the capture hook and the chooser source.
#[derive(Default)]
pub struct NotificationHistory {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for NotificationHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .records
            .len();
        f.debug_struct("NotificationHistory")
            .field("len", &len)
            .finish_non_exhaustive()
    }
}

/// Parsed fields of one banner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Banner {
    pub app: String,
    pub title: String,
    pub body: String,
}

/// Collapse whitespace/control characters and bound the length.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_FIELD_CHARS));
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            pending_space = !out.is_empty();
            continue;
        }
        if out.chars().count() >= MAX_FIELD_CHARS {
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out.trim().to_owned()
}

fn looks_like_relative_time(text: &str) -> bool {
    let l = text.to_lowercase();
    [
        "just now",
        "seconds ago",
        "second ago",
        "minutes ago",
        "minute ago",
        "hours ago",
        "hour ago",
        "days ago",
        "day ago",
        "now",
        "назад",
        "только что",
        "секунд",
        "минут",
        "час",
    ]
    .iter()
    .any(|p| l.contains(p))
}

/// Parse the text labels of a Shell banner: `[app, relative time, title, body...]`. Alerts
/// without the time label are accepted too. `None` when nothing readable remains.
pub fn parse_banner(app_hint: Option<&str>, texts: &[String]) -> Option<Banner> {
    let cleaned: Vec<String> = texts
        .iter()
        .map(|t| clean(t))
        .filter(|t| !t.is_empty())
        .collect();
    let hint = app_hint.map(clean).filter(|s| !s.is_empty());
    let (app, rest) = match cleaned.as_slice() {
        [] => return None,
        [one] => (hint.unwrap_or_default(), vec![one.clone()]),
        [first, second] => (first.clone(), vec![second.clone()]),
        [first, second, tail @ ..] => {
            if looks_like_relative_time(second) {
                (first.clone(), tail.to_vec())
            } else {
                let mut r = vec![second.clone()];
                r.extend_from_slice(tail);
                (first.clone(), r)
            }
        }
    };
    let title = rest.first().cloned().unwrap_or_default();
    let body = rest.get(1..).map(|b| b.join(" ")).unwrap_or_default();
    if app.is_empty() && title.is_empty() && body.is_empty() {
        return None;
    }
    if title.is_empty() && body.is_empty() {
        return None;
    }
    Some(Banner { app, title, body })
}

// ---- X-11 obvious-secret detectors -------------------------------------------------------

fn is_ascii_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn has_token_prefix(line: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "xoxo-",
        "xoxs-",
        "xoxr-",
        "sk-",
        "sk_live_",
        "rk_live_",
        "npm_",
        "pypi-",
        "AIza",
        "ya29.",
    ];
    for p in PREFIXES {
        if let Some(pos) = line.find(p) {
            let tail = &line[pos + p.len()..];
            if tail.chars().filter(|c| !c.is_whitespace()).take(4).count() >= 4 {
                return true;
            }
        }
    }
    // AKIA/ASIA + 16 uppercase alphanumerics.
    for p in ["AKIA", "ASIA"] {
        if let Some(pos) = line.find(p) {
            let tail = &line[pos + p.len()..];
            let n = tail
                .bytes()
                .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                .count();
            if n >= 16 {
                return true;
            }
        }
    }
    // JWT: eyJ... . eyJ... . ...
    let b = line.as_bytes();
    let mut i = 0;
    while i + 3 <= b.len() {
        if &b[i..i + 3] == b"eyJ" {
            let a = i;
            let mut j = i + 3;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'-' | b'_')) {
                j += 1;
            }
            if j < b.len() && b[j] == b'.' {
                let mut k = j + 1;
                let d1 = k;
                while k < b.len() && (b[k].is_ascii_alphanumeric() || matches!(b[k], b'-' | b'_')) {
                    k += 1;
                }
                if k > d1 && k < b.len() && b[k] == b'.' {
                    let d2 = k + 1;
                    let mut m = d2;
                    while m < b.len()
                        && (b[m].is_ascii_alphanumeric() || matches!(b[m], b'-' | b'_'))
                    {
                        m += 1;
                    }
                    if m > d2 && (a == 0 || !is_ascii_alnum(b[a - 1])) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn has_assignment(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("authorization:") || lower.contains("authorization=") {
        return true;
    }
    for key in ASSIGNMENT_KEYS {
        let mut start = 0;
        while let Some(pos) = lower[start..].find(key) {
            let at = start + pos;
            let before_ok = at == 0
                || !lower.as_bytes()[at - 1].is_ascii_alphanumeric()
                    && lower.as_bytes()[at - 1] != b'_';
            let after = at + key.len();
            let after_ok = after >= lower.len()
                || !lower.as_bytes()[after].is_ascii_alphanumeric()
                    && lower.as_bytes()[after] != b'_';
            if before_ok && after_ok {
                let rest = lower[after..].trim_start();
                if let Some(v) = rest.strip_prefix([':', '=']).map(str::trim_start)
                    && !v.is_empty()
                    && v.chars().next().is_some_and(|c| !c.is_whitespace())
                {
                    return true;
                }
            }
            start = at + key.len();
        }
    }
    false
}

fn shannon_entropy(run: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut n = 0usize;
    for c in run.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    let nf = f64::from(u32::try_from(n).unwrap_or(u32::MAX));
    counts.values().fold(0.0, |acc, &c| {
        let p = f64::from(u32::try_from(c).unwrap_or(u32::MAX)) / nf;
        acc - p * p.log2()
    })
}

fn is_base64ish(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

fn is_hexish(c: char) -> bool {
    c.is_ascii_hexdigit()
}

fn has_high_entropy_run(line: &str) -> bool {
    for run in line.split_whitespace() {
        let run: String = run
            .chars()
            .filter(|c| {
                !matches!(
                    c,
                    '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>'
                )
            })
            .collect();
        let len = run.chars().count();
        if len < ENTROPY_MIN_RUN {
            continue;
        }
        if run.chars().all(is_hexish) && shannon_entropy(&run) >= 3.0 {
            return true;
        }
        if run.chars().all(is_base64ish) && shannon_entropy(&run) >= 4.0 {
            return true;
        }
    }
    false
}

fn has_password_prompt(line: &str) -> bool {
    let l = line.to_lowercase();
    if l.contains("password")
        || l.contains("passphrase")
        || l.contains("passcode")
        || l.contains("verification code")
        || l.contains("one-time code")
        || l.contains("пароль")
        || l.contains("код подтверждения")
    {
        return true;
    }
    if l.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "pin" || w == "otp" || w == "2fa")
    {
        return true;
    }
    if l.contains("enter ") && l.contains(" for ") && l.ends_with(':') {
        return true;
    }
    false
}

fn has_private_key(line: &str) -> bool {
    (line.contains("-----BEGIN") && line.contains("PRIVATE KEY-----"))
        || line.contains("BEGIN OPENSSH PRIVATE KEY")
        || line.contains("BEGIN PGP PRIVATE KEY BLOCK")
}

/// True when `line` matches any obvious-secret detector of ADR-0002 X-11. False positives cost
/// one unlisted banner; false negatives are the risk, so the detectors favour recall.
pub fn is_obvious_secret_line(line: &str) -> bool {
    has_password_prompt(line)
        || has_private_key(line)
        || has_token_prefix(line)
        || has_assignment(line)
        || has_high_entropy_run(line)
}

/// True when any line of any banner label matches X-11 (the whole banner is then dropped).
pub fn is_secret_banner(texts: &[String], banner: &Banner) -> bool {
    let mut all = String::new();
    for t in texts {
        all.push_str(t);
        all.push('\n');
    }
    all.push_str(&banner.app);
    all.push('\n');
    all.push_str(&banner.title);
    all.push('\n');
    all.push_str(&banner.body);
    all.lines().any(is_obvious_secret_line)
}

// ---- the ring ------------------------------------------------------------------------------

/// Case-fold roughly like the core's shared fold (lowercase and `ё` to `е`; the core already
/// folded the query before it reaches the extension). No allocation beyond the result.
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ё' { 'е' } else { c })
        .collect()
}

impl NotificationHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one captured banner. Returns the new id, or `None` when the notice is not an alert,
    /// has no readable text, or matches an X-11 obvious-secret detector (dropped whole).
    pub fn record(&self, app_hint: Option<&str>, texts: &[String]) -> Option<u64> {
        let banner = parse_banner(app_hint, texts)?;
        if is_secret_banner(texts, &banner) {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.next_id = inner.next_id.saturating_add(1);
        let id = inner.next_id;
        while inner.records.len() >= MAX_RECORDS {
            inner.records.pop_back();
        }
        // Newest first.
        inner.records.push_front(Record {
            id,
            app: banner.app,
            title: banner.title,
            body: banner.body,
        });
        Some(id)
    }

    /// Record a notice only when its fused role is the alert/notification role.
    pub fn record_notice(
        &self,
        role_code: u16,
        app_hint: Option<&str>,
        texts: &[String],
    ) -> Option<u64> {
        if role_code != role::ALERT {
            return None;
        }
        self.record(app_hint, texts)
    }

    /// The source descriptions this history offers.
    #[must_use]
    pub fn sources(&self) -> Vec<ListSourceInfo> {
        vec![ListSourceInfo {
            name: SOURCE_NAME.to_owned(),
            title: i18n::msg(NAME, "chooser-title", &[]),
            categories: vec![ListCategory {
                id: 0,
                title: i18n::msg(NAME, "chooser-category", &[]),
            }],
        }]
    }

    /// The records, newest first (tests and diagnostics).
    #[must_use]
    pub fn records(&self) -> Vec<Record> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .records
            .iter()
            .cloned()
            .collect()
    }

    /// Number of records matching `filter` (for `ChooserSource::count`).
    #[must_use]
    pub fn count(&self, filter: &str) -> usize {
        self.filtered(filter).len()
    }

    /// Whether a record with this id is still held.
    #[must_use]
    pub fn has(&self, id: u64) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .records
            .iter()
            .any(|r| r.id == id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .records
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn filtered(&self, filter: &str) -> Vec<Record> {
        let records = self.records();
        let q = fold(filter);
        if q.is_empty() {
            return records;
        }
        let mut prefix = Vec::new();
        let mut other = Vec::new();
        for r in records {
            let hay = fold(&format!("{} {} {}", r.app, r.title, r.body));
            if !hay.contains(&q) {
                continue;
            }
            if fold(&r.title).starts_with(&q) {
                prefix.push(r);
            } else {
                other.push(r);
            }
        }
        prefix.extend(other);
        prefix
    }

    /// One page of the `notifications` source, synchronously in memory (well inside 250 ms).
    #[must_use]
    pub fn page(&self, req: &ListPageRequest) -> ListPageReply {
        if req.source != SOURCE_NAME || req.category != 0 {
            return ListPageReply::Unavailable("no such source".to_owned());
        }
        let filtered = self.filtered(&req.filter);
        let total = filtered.len();
        let start = usize::try_from(req.start).unwrap_or(usize::MAX).min(total);
        let end = usize::try_from(req.end)
            .unwrap_or(usize::MAX)
            .min(total)
            .min(start.saturating_add(PAGE_ITEMS));
        let items = filtered[start..end].iter().map(Record::item).collect();
        ListPageReply::Page(ListPageData {
            items,
            total: u32::try_from(total).ok(),
            more: end < total,
        })
    }

    /// Apply an item action: Enter dismisses the record and reports the application/window to
    /// move to; Shift+Enter returns the text to copy. Unknown items do nothing.
    #[must_use]
    pub fn act(&self, req: &ListActRequest) -> Vec<ListEffect> {
        if req.source != SOURCE_NAME {
            return Vec::new();
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pos) = inner.records.iter().position(|r| r.id == req.key) else {
            return Vec::new();
        };
        if req.secondary {
            let text = inner.records[pos].text();
            return vec![ListEffect::CopyText(text)];
        }
        let Some(record) = inner.records.remove(pos) else {
            return Vec::new();
        };
        // The record was removed above: the source's act also dismisses the notification.
        vec![ListEffect::MoveTo {
            app: record.app,
            window: None,
        }]
    }

    /// Remove one record (dismiss without an action).
    pub fn dismiss(&self, id: u64) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pos) = inner.records.iter().position(|r| r.id == id) {
            inner.records.remove(pos);
            true
        } else {
            false
        }
    }
}

/// Shared history handle used by the extension value and the native adapter.
pub type SharedHistory = Arc<NotificationHistory>;

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn request(filter: &str) -> ListPageRequest {
        ListPageRequest {
            source: SOURCE_NAME.to_owned(),
            category: 0,
            start: 0,
            end: 64,
            filter: filter.to_owned(),
            generation: 1,
            deadline_ms: 250,
        }
    }

    fn items(reply: ListPageReply) -> Vec<ListItem> {
        match reply {
            ListPageReply::Page(p) => p.items,
            ListPageReply::Unavailable(r) => panic!("unavailable: {r}"),
        }
    }

    /// Fixture transcribed from the M4b Shell probe (`docs/reports/m4b-shell-probe.md`): a real
    /// Shell banner has labels [app, relative time, title, body].
    fn fixture_records() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
        include_str!("../tests/fixtures/notifications.tsv")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| {
                let mut it = l.split('|').map(str::trim);
                (
                    it.next().unwrap_or(""),
                    it.next().unwrap_or(""),
                    it.next().unwrap_or(""),
                    it.next().unwrap_or(""),
                )
            })
            .collect()
    }

    #[test]
    fn recorded_banners_are_listed_newest_first_with_app_title_and_body() {
        let h = NotificationHistory::new();
        for (app, time, title, body) in fixture_records().into_iter().take(2) {
            let mut t = texts(&[app, time, title]);
            if !body.is_empty() {
                t.push(body.to_owned());
            }
            assert!(h.record(Some("gnome-shell"), &t).is_some(), "{app}");
        }
        let recs = h.records();
        assert_eq!(recs.len(), 2);
        // newest first
        assert_eq!(recs[0].title, fixture_records()[1].2);
        assert_eq!(recs[0].app, fixture_records()[1].0);
        assert_eq!(recs[0].body, fixture_records()[1].3);
        let page = items(h.page(&request("")));
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].label, recs[0].title);
        assert_eq!(
            page[0].actions,
            vec![ListItemAction::Move, ListItemAction::CopyText]
        );
        assert_eq!(page[0].key, recs[0].id);
    }

    #[test]
    fn filter_matches_app_title_and_body_and_prefers_title_prefix() {
        let h = NotificationHistory::new();
        h.record(
            None,
            &texts(&[
                "Terminal",
                "Just now",
                "Build finished",
                "All 12 tests passed",
            ]),
        );
        h.record(
            None,
            &texts(&[
                "Firefox",
                "Just now",
                "Download complete",
                "build.log saved",
            ]),
        );
        h.record(
            None,
            &texts(&["Chat", "1 minute ago", "New message", "Bob: hello"]),
        );
        let all = items(h.page(&request("")));
        assert_eq!(all.len(), 3);
        let by_body = items(h.page(&request("build")));
        assert_eq!(by_body.len(), 2);
        assert_eq!(by_body[0].label, "Build finished");
        let by_app = items(h.page(&request("firefox")));
        assert_eq!(by_app.len(), 1);
        assert_eq!(by_app[0].label, "Download complete");
        assert!(items(h.page(&request("zzzz"))).is_empty());
        // A page is capped at 64 and reports `more`.
        let req = ListPageRequest {
            start: 2,
            end: 3,
            ..request("")
        };
        let Some(ListPageReply::Page(p)) = Some(h.page(&req)) else {
            panic!("page")
        };
        assert_eq!(p.items.len(), 1);
        assert!(!p.more);
        let beyond = ListPageRequest {
            start: 2,
            end: 2,
            ..request("")
        };
        let Some(ListPageReply::Page(p)) = Some(h.page(&beyond)) else {
            panic!("page")
        };
        assert!(p.items.is_empty());
        assert!(
            p.more,
            "an empty slice before the end still has a later page"
        );
    }

    #[test]
    fn enter_dismisses_and_moves_to_the_app_while_shift_enter_copies() {
        let h = NotificationHistory::new();
        let id = h
            .record(
                None,
                &texts(&["probe-app", "Just now", "Probe title", "Probe body"]),
            )
            .expect("recorded");
        let rec = h.records()[0].clone();
        let copy = h.act(&ListActRequest {
            source: SOURCE_NAME.to_owned(),
            key: id,
            secondary: true,
        });
        assert_eq!(
            copy,
            vec![ListEffect::CopyText(
                "probe-app: Probe title - Probe body".to_owned()
            )]
        );
        assert_eq!(h.len(), 1, "copy does not dismiss");
        let go = h.act(&ListActRequest {
            source: SOURCE_NAME.to_owned(),
            key: id,
            secondary: false,
        });
        assert_eq!(
            go,
            vec![ListEffect::MoveTo {
                app: "probe-app".to_owned(),
                window: None
            }]
        );
        assert!(h.is_empty(), "enter dismisses");
        // A stale key does nothing.
        assert!(
            h.act(&ListActRequest {
                source: SOURCE_NAME.to_owned(),
                key: rec.id,
                secondary: false
            })
            .is_empty()
        );
    }

    #[test]
    fn obvious_secrets_never_enter_the_history() {
        let canaries: &[&[&str]] = &[
            &[
                "Terminal",
                "Just now",
                "sudo prompt",
                "[sudo] password for alice:",
            ],
            &["Terminal", "Just now", "Login", "Password: hunter2"],
            &["Terminal", "Just now", "Ключ", "Введите пароль: secret"],
            &["Terminal", "Just now", "Code", "Verification code 482913"],
            &[
                "Terminal",
                "Just now",
                "Key",
                "-----BEGIN OPENSSH PRIVATE KEY-----",
            ],
            &[
                "Terminal",
                "Just now",
                "GitHub",
                "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            ],
            &[
                "Terminal",
                "Just now",
                "Slack",
                "xoxb-1234-test",
            ],
            &[
                "Terminal",
                "Just now",
                "Stripe",
                "sk_live_51Habcdefghijklmnop",
            ],
            &["Terminal", "Just now", "AWS", "AKIAIOSFODNN7EXAMPLE"],
            &[
                "Terminal",
                "Just now",
                "JWT",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcDEF123",
            ],
            &["Terminal", "Just now", "Env", "api_key=abcdef123456"],
            &[
                "Terminal",
                "Just now",
                "Header",
                "Authorization: Bearer abcdef123456",
            ],
            &[
                "Terminal",
                "Just now",
                "Run",
                "aB3dE5fG7hI9jK1lM2nO4pQ6rS8tU0vW1xY3zA5bC7dE9fG",
            ],
        ];
        let h = NotificationHistory::new();
        for c in canaries {
            let t = texts(c);
            assert_eq!(h.record(Some("gnome-shell"), &t), None, "leaked: {c:?}");
        }
        assert!(h.is_empty());
    }

    #[test]
    fn ordinary_banner_text_is_not_treated_as_a_secret() {
        let h = NotificationHistory::new();
        for (app, time, title, body) in fixture_records() {
            let mut t = texts(&[app, time, title]);
            if !body.is_empty() {
                t.push(body.to_owned());
            }
            assert!(
                h.record(Some("gnome-shell"), &t).is_some(),
                "{app}: {title}"
            );
        }
        assert!(h.len() >= 3);
    }

    #[test]
    fn only_alerts_and_non_empty_banners_are_recorded() {
        let h = NotificationHistory::new();
        assert_eq!(
            h.record_notice(role::DIALOG, None, &texts(&["Settings", "Dialog"])),
            None
        );
        assert_eq!(
            h.record_notice(role::ALERT, None, &texts(&["   ", "\n"])),
            None
        );
        assert!(
            h.record_notice(role::ALERT, None, &texts(&["app", "Just now", "Title"]))
                .is_some()
        );
    }

    #[test]
    fn the_ring_drops_the_oldest_records_beyond_the_cap() {
        let h = NotificationHistory::new();
        for i in 0..MAX_RECORDS + 5 {
            assert!(
                h.record(None, &texts(&["app", "Just now", &format!("Title {i}")]))
                    .is_some()
            );
        }
        assert_eq!(h.len(), MAX_RECORDS);
        let recs = h.records();
        assert_eq!(recs[0].title, format!("Title {}", MAX_RECORDS + 4));
        assert!(!recs.iter().any(|r| r.title == "Title 0"));
    }

    #[test]
    fn the_source_metadata_names_the_notifications_source() {
        let h = NotificationHistory::new();
        let s = h.sources();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, SOURCE_NAME);
        assert_eq!(s[0].categories.len(), 1);
        assert_eq!(s[0].categories[0].id, 0);
    }
}
