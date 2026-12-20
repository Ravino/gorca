// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-5 privacy rules: sensitive nodes, X-5 sensitive applications, terminal content (X-7) and
//! X-11 obvious-secret lines.
//!
//! No raw text is ever stored in a [`crate::NodeFeatures`], [`crate::GraphSnapshot`] or JSONL
//! export (hashes, lengths and geometry only). A redacted record carries zero hashes and zero
//! lengths and the `redacted` bit; role and structure remain for navigation.

use std::collections::HashSet;

use gorca_model::sem::SemRole;

use crate::types::{NodeInfo, NodeProvider, Privacy};

/// Words of a password prompt, matched as substrings of the lowercased line (the same
/// fail-closed table as the core terminal layer; over-marking only costs a redacted record).
const SECRET_SUBSTR: &[&str] = &[
    "pass",
    "secret",
    "token",
    "credential",
    "verification code",
    "contrase\u{f1}a",
    "senha",
    "\u{43f}\u{430}\u{440}\u{43e}\u{43b}",
    "\u{441}\u{435}\u{43a}\u{440}\u{435}\u{442}",
    "\u{43a}\u{43e}\u{434}\u{43e}\u{432}\u{430}\u{44f} \u{444}\u{440}\u{430}\u{437}\u{430}",
    "\u{43a}\u{43e}\u{434} \u{43f}\u{43e}\u{434}\u{442}\u{432}\u{435}\u{440}\u{436}\u{434}\u{435}\u{43d}\u{438}\u{44f}",
    "\u{43f}\u{438}\u{43d}-\u{43a}\u{43e}\u{434}",
    "\u{43f}\u{438}\u{43d}\u{43a}\u{43e}\u{434}",
];

fn is_secret_prompt(line: &str) -> bool {
    let trimmed = line.trim_end();
    let last = trimmed.chars().last();
    if !matches!(last, Some(':' | '?' | '\u{ff1a}' | '\u{ff1f}')) {
        return false;
    }
    let l = trimmed.to_lowercase();
    SECRET_SUBSTR.iter().any(|w| l.contains(w))
        || l.split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "pin" || w == "otp")
}

fn token_prefix(run: &str) -> bool {
    // First-byte dispatch keeps the common word on a single compare (the X-11 scan runs over
    // every node name/text on the snapshot path).
    match run.as_bytes().first() {
        Some(b'g') => {
            run.starts_with("ghp_")
                || run.starts_with("gho_")
                || run.starts_with("github_pat_")
                || run.starts_with("glpat-")
        }
        Some(b'x') => {
            run.starts_with("xoxa-")
                || run.starts_with("xoxb-")
                || run.starts_with("xoxp-")
                || run.starts_with("xoxo-")
                || run.starts_with("xoxr-")
                || run.starts_with("xoxs-")
        }
        Some(b's') => run.starts_with("sk-") || run.starts_with("sk_live_"),
        Some(b'r') => run.starts_with("rk_live_"),
        Some(b'A') => {
            run.starts_with("AIza")
                || ((run.starts_with("AKIA") || run.starts_with("ASIA")) && run.len() >= 20)
        }
        Some(b'y') => run.starts_with("ya29."),
        Some(b'n') => run.starts_with("npm_"),
        Some(b'p') => run.starts_with("pypi-"),
        _ => false,
    }
}

fn jwt_like(run: &str) -> bool {
    if !run.starts_with("eyJ") || run.len() < 20 {
        return false;
    }
    let mut dots = 0u8;
    for b in run.bytes() {
        if b == b'.' {
            dots = dots.saturating_add(1);
        } else if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return false;
        }
    }
    dots >= 2
}

fn high_entropy_run(run: &str) -> bool {
    let bytes = run.as_bytes();
    if bytes.len() < 32 {
        return false;
    }
    let mut hex = true;
    let mut b64 = true;
    for &b in bytes {
        if !b.is_ascii_hexdigit() {
            hex = false;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'-' || b == b'_') {
            b64 = false;
        }
    }
    if !hex && !b64 {
        return false;
    }
    let mut counts = [0u32; 128];
    for &b in bytes {
        counts[usize::from(b)] += 1;
    }
    let len = f64::from(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
    let mut h = 0f64;
    for c in counts {
        if c > 0 {
            let p = f64::from(c) / len;
            h -= p * p.log2();
        }
    }
    if hex { h >= 3.0 } else { h >= 4.0 }
}

fn line_has_secret_token(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'))
        .any(|run| token_prefix(run) || jwt_like(run) || high_entropy_run(run))
}

fn line_has_assignment(line: &str) -> bool {
    if !line.contains([':', '=']) {
        return false;
    }
    let lower = line.to_lowercase();
    if lower.contains("authorization:") {
        return true;
    }
    for key in ASSIGNMENT_KEYS {
        let mut from = 0usize;
        while let Some(at) = lower[from..].find(key) {
            let pos = from + at + key.len();
            let rest = lower[pos..].trim_start();
            if let Some(after) = rest.strip_prefix([':', '=']) {
                let after = after.trim_start();
                if !after.is_empty() && !after.starts_with("//") {
                    return true;
                }
            }
            from = pos;
        }
    }
    false
}

const ASSIGNMENT_KEYS: &[&str] = &[
    "password", "passwd", "secret", "token", "api_key", "api-key", "apikey", "auth", "bearer",
];

/// Streaming X-11 classifier over lines (prompt + following 3 lines, PEM blocks, tokens,
/// assignments, high-entropy runs).
#[derive(Debug, Default)]
pub struct SecretLines {
    prompt_following: u8,
    pem_remaining: u32,
}

const PROMPT_FOLLOWING: u8 = 3;
const PEM_FOLLOWING: u32 = 200;

impl SecretLines {
    /// Whether this line is an obvious secret (or belongs to a prompt/PEM range).
    pub fn is_secret(&mut self, line: &str) -> bool {
        if self.prompt_following > 0 {
            self.prompt_following -= 1;
            return true;
        }
        if self.pem_remaining > 0 {
            if line.contains("-----END ") {
                self.pem_remaining = 0;
            } else {
                self.pem_remaining -= 1;
            }
            return true;
        }
        if is_secret_prompt(line) {
            self.prompt_following = PROMPT_FOLLOWING;
            return true;
        }
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY") {
            if line.contains("-----END ") {
                self.pem_remaining = 0;
            } else {
                self.pem_remaining = PEM_FOLLOWING;
            }
            return true;
        }
        if line_has_secret_token(line) || line_has_assignment(line) || high_entropy_run(line) {
            self.prompt_following = PROMPT_FOLLOWING;
            return true;
        }
        false
    }

    /// Feed one node text field (possibly several lines) through the stream and report whether
    /// any line of the field is an obvious secret, including lines covered by an earlier prompt
    /// or PEM header. Empty/absent fields consume no line of the prompt/PEM ranges.
    pub fn field_is_secret(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let active = self.prompt_following > 0 || self.pem_remaining > 0;
        if !active && !might_be_x11(text) {
            return false;
        }
        let mut hit = false;
        for line in text.lines() {
            if self.is_secret(line) {
                hit = true;
            }
        }
        hit
    }
}

/// Fast reject for the common non-secret node: every X-11 rule needs a prompt/assignment
/// punctuation, a token prefix or a long base64url/hex run. A clean name or sentence pays one
/// byte pass and no allocation.
const CLASS_RETURN: u8 = 1;
const CLASS_RUN: u8 = 2;
const CLASS_DASH: u8 = 4;
const CLASS_DOT: u8 = 8;
const CLASS_A: u8 = 16;
const CLASS_E: u8 = 32;

const fn x11_class_table() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let c = i as u8;
        let mut f = 0u8;
        if c == b':' || c == b'?' || c == b'=' || c == b'_' || c >= 0x80 {
            f |= CLASS_RETURN;
        }
        if c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'-' || c == b'_' {
            f |= CLASS_RUN;
        }
        if c == b'-' {
            f |= CLASS_DASH;
        }
        if c == b'.' {
            f |= CLASS_DOT;
        }
        if c == b'A' {
            f |= CLASS_A;
        }
        if c == b'e' {
            f |= CLASS_E;
        }
        t[i] = f;
        i += 1;
    }
    t
}

static X11_CLASS: [u8; 256] = x11_class_table();

fn might_be_x11(text: &str) -> bool {
    let b = text.as_bytes();
    let mut run = 0u32;
    let mut dash_streak = 0u32;
    let mut flags = 0u8;
    for (i, &c) in b.iter().enumerate() {
        let f = X11_CLASS[usize::from(c)];
        if f & CLASS_RETURN != 0 {
            return true;
        }
        if f & CLASS_RUN != 0 {
            run += 1;
            if run >= 32 {
                return true;
            }
        } else {
            run = 0;
        }
        if f & CLASS_DASH != 0 {
            dash_streak += 1;
            if dash_streak >= 2 {
                return true;
            }
            if (i >= 2 && b.get(i - 2..i) == Some(b"sk"))
                || (i >= 4 && b.get(i - 4..i - 1) == Some(b"xox"))
                || (i >= 4 && b.get(i - 4..i) == Some(b"pypi"))
                || (i >= 5 && b.get(i - 5..i) == Some(b"glpat"))
            {
                return true;
            }
        } else {
            dash_streak = 0;
        }
        if f & CLASS_DOT != 0 {
            flags |= 2;
            if i >= 4 && b.get(i - 4..i) == Some(b"ya29") {
                return true;
            }
        }
        if f & CLASS_E != 0 && b.get(i..i + 3) == Some(b"eyJ") {
            flags |= 1;
        }
        if f & CLASS_A != 0
            && let Some(p) = b.get(i..i + 4)
            && (p == b"AIza" || p == b"AKIA" || p == b"ASIA")
        {
            return true;
        }
    }
    flags == 3
}

/// True when any line of `text` matches X-11 (a secret prompt and the lines it covers, a PEM
/// private key block, a token, a credential assignment or a high-entropy run).
pub fn is_x11_secret(text: &str) -> bool {
    if text.is_empty() || !might_be_x11(text) {
        return false;
    }
    let mut filter = SecretLines::default();
    text.lines().any(|line| filter.is_secret(line))
}

/// Explicit (non-X-11) GV-5 redaction decision for one node: X-5 app, source secret mark,
/// password/coded-entry role or terminal content with X-7 off.
pub fn node_explicit_redacted(info: &NodeInfo<'_>, privacy: Privacy) -> bool {
    privacy.app_sensitive
        || info.secret
        || gorca_model::redact::coded_entry_is_secret(info.role, info.sem_flags)
        || (info.role == SemRole::Terminal.code() && !privacy.terminal_content_allowed)
}

/// Feed one node's fields (name, description, text, in that order) through the carried X-11
/// stream and report whether any line of any field is covered by an obvious-secret rule, an
/// earlier prompt window or an open PEM block. Empty/absent fields consume no line.
pub fn x11_stream_node(info: &NodeInfo<'_>, filter: &mut SecretLines) -> bool {
    let mut x11 = false;
    if let Some(s) = info.name
        && filter.field_is_secret(s)
    {
        x11 = true;
    }
    if let Some(s) = info.description
        && filter.field_is_secret(s)
    {
        x11 = true;
    }
    if let Some(s) = info.text
        && filter.field_is_secret(s)
    {
        x11 = true;
    }
    x11
}

/// GV-5 redaction decision for one node with a carried X-11 stream state: fields are fed in
/// order (name, description, text) so a prompt/PEM header covers the following lines even when
/// they are fields of later sibling nodes. Returns true when the node itself is redacted; the
/// caller propagates that to the subtree.
pub fn node_redacted_stream(
    info: &NodeInfo<'_>,
    privacy: Privacy,
    filter: &mut SecretLines,
) -> bool {
    if privacy.app_sensitive {
        return true;
    }
    let explicit = node_explicit_redacted(info, privacy);
    let x11 = x11_stream_node(info, filter);
    explicit || x11
}

/// Pre-order X-11 coverage set of `provider`'s surface tree: the ids whose fields are covered
/// by the same carried stream [`crate::build_snapshot`] feeds (root first, depth-first in
/// `children` order, fields name -> description -> text). Requires no privacy switch: explicit
/// redaction (X-5/X-7/secret mark) is applied separately by the caller. Encountered nodes are
/// visited once even for a hostile cycle.
pub fn x11_covered_ids<P: ?Sized + NodeProvider>(provider: &P) -> HashSet<P::Id> {
    let mut covered = HashSet::new();
    let Some(root) = provider.root() else {
        return covered;
    };
    let mut filter = SecretLines::default();
    let mut visited: HashSet<P::Id> = HashSet::new();
    let mut stack = vec![root];
    let mut children = Vec::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let mut hit = false;
        let mut got = false;
        let ok = provider.with_info(id, &mut |info| {
            got = true;
            hit = x11_stream_node(info, &mut filter);
        });
        if !ok || !got {
            continue;
        }
        if hit {
            covered.insert(id);
        }
        children.clear();
        provider.children(id, &mut |c| children.push(c));
        for &c in children.iter().rev() {
            stack.push(c);
        }
    }
    covered
}

/// GV-5 redaction decision for one node in isolation (its own fields with a fresh X-11 state).
pub fn node_redacted(info: &NodeInfo<'_>, privacy: Privacy) -> bool {
    let mut filter = SecretLines::default();
    node_redacted_stream(info, privacy, &mut filter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_detects_prompts_pem_tokens_assignments_and_entropy() {
        assert!(is_x11_secret("Password:"));
        assert!(is_x11_secret("[sudo] password for alice:"));
        assert!(is_x11_secret("Enter PIN:"));
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n";
        assert!(is_x11_secret(pem));
        assert!(is_x11_secret("export GITHUB_TOKEN=ghp_abcdef0123456789"));
        assert!(is_x11_secret("api_key: sk-1234567890"));
        assert!(is_x11_secret("Authorization: Bearer abc"));
        assert!(is_x11_secret("xoxb-123456-abcdef"));
        assert!(is_x11_secret("\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}:"));
        assert!(is_x11_secret("mQ8vN1xZ3rT6yU9iO2pL5kJ8hG4fD7sA1qW3eR6t"));
        assert!(!is_x11_secret("Save changes"));
        assert!(!is_x11_secret("A normal paragraph with words: and colons"));
        assert!(!is_x11_secret(""));
    }

    #[test]
    fn prompt_covers_the_following_three_lines() {
        let mut s = SecretLines::default();
        assert!(s.is_secret("Password:"));
        assert!(s.is_secret("hunter2"));
        assert!(s.is_secret("next"));
        assert!(s.is_secret("third"));
        assert!(!s.is_secret("ordinary line"));
    }

    #[test]
    fn redaction_covers_secret_terminal_password_and_x11() {
        let mut info = NodeInfo {
            role: SemRole::StaticText.code(),
            name: Some("Save"),
            ..NodeInfo::default()
        };
        assert!(!node_redacted(&info, Privacy::default()));
        info.secret = true;
        assert!(node_redacted(&info, Privacy::default()));
        info.secret = false;
        info.role = SemRole::PasswordBox.code();
        assert!(node_redacted(&info, Privacy::default()));
        info.role = SemRole::Terminal.code();
        assert!(node_redacted(&info, Privacy::default()));
        assert!(!node_redacted(
            &info,
            Privacy {
                app_sensitive: false,
                terminal_content_allowed: true,
            }
        ));
        info.role = SemRole::StaticText.code();
        info.name = Some("Password: hunter2");
        assert!(node_redacted(&info, Privacy::default()));
        info.name = Some("hunter2");
        info.description = Some("api_key: secret");
        assert!(node_redacted(&info, Privacy::default()));
    }
}
