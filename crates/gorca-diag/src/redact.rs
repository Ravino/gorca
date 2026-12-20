// SPDX-License-Identifier: GPL-3.0-or-later
//! Redaction rules of the diagnostics bundle (ADR-0013 section 2.10, PR-8):
//!
//! * R1 — allowlisted inputs only (enforced by `bundle.rs`, never by arbitrary reads here);
//! * R2 — `$HOME` becomes `~`;
//! * R3 — the user name and hostname become `<user>` and `<host>`;
//! * R4 — a secret-tainted presentation sample is always `<secret>`;
//! * R5 — every text input (journal lines, config, state, crash reports, presentation) goes
//!   through this one function; credential-looking `key=value` fields become `<secret>`;
//! * R6 — nothing leaves the machine (the crate has no network code).
//!
//! The user name, home and hostname are discovered from `/proc` and `/etc/passwd` rather than the
//! environment (library crates never read the environment, rule 8); the home is also derived from
//! the resolved config/state directories so a private-session `HOME` is covered.

use std::cmp::Reverse;
use std::path::Path;

use crate::PresentSample;

/// The identifiers a bundle redacts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Redactor {
    home: Option<String>,
    user: Option<String>,
    host: Option<String>,
}

impl Redactor {
    /// Build a redactor from explicit values (tests and callers that already resolved them).
    #[must_use]
    pub fn new(home: Option<&str>, user: Option<&str>, host: Option<&str>) -> Self {
        Self {
            home: normalize_value(home, true),
            user: normalize_value(user, false),
            host: normalize_value(host, false),
        }
    }

    /// Discover the identifiers from the host: uid from `/proc/self/status`, the passwd record,
    /// the kernel hostname, and the user's home derived from the state/config directory layout.
    #[must_use]
    pub fn from_system() -> Self {
        Self::discover(None, None)
    }

    /// Override the home path that is replaced by `~` (for callers that resolved `$HOME` from
    /// their environment getter, e.g. a private-session `HOME` outside the XDG config dirs).
    #[must_use]
    pub fn with_home(mut self, home: Option<&str>) -> Self {
        self.home = normalize_value(home, true);
        self
    }

    /// Like [`Self::from_system`], but prefers a home derived from `config_dir`/`state_dir`
    /// (`.../.config/gorca`, `.../.local/state/gorca`) over the passwd home.
    #[must_use]
    pub fn discover(config_dir: Option<&Path>, state_dir: Option<&Path>) -> Self {
        let uid = current_uid();
        let (user, passwd_home) = passwd_record(uid);
        let derived = config_dir
            .and_then(home_from_config_dir)
            .or_else(|| state_dir.and_then(home_from_state_dir));
        let home = derived.or(passwd_home);
        let host = read_hostname();
        Self {
            home: normalize_value(home.as_deref(), true),
            user: normalize_value(user.as_deref(), false),
            host: normalize_value(host.as_deref(), false),
        }
    }

    /// The home string that will be replaced by `~`, if known.
    #[must_use]
    pub fn home(&self) -> Option<&str> {
        self.home.as_deref()
    }

    /// The user name that will be replaced by `<user>`, if known.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The hostname that will be replaced by `<host>`, if known.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }
}

fn normalize_value(value: Option<&str>, strip_trailing_slash: bool) -> Option<String> {
    let v = value?.trim();
    let v = if strip_trailing_slash {
        v.trim_end_matches('/')
    } else {
        v
    };
    if v.is_empty() || v == "/" {
        None
    } else {
        Some(v.to_owned())
    }
}

fn current_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let real = rest.split_whitespace().next()?;
            return real.parse().ok();
        }
    }
    None
}

fn passwd_record(uid: Option<u32>) -> (Option<String>, Option<String>) {
    let Some(uid) = uid else {
        return (None, None);
    };
    let Ok(text) = std::fs::read_to_string("/etc/passwd") else {
        return (None, None);
    };
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 6 {
            continue;
        }
        if fields[2].parse::<u32>().ok() == Some(uid) {
            let user = (!fields[0].is_empty()).then(|| fields[0].to_owned());
            let home = (!fields[5].is_empty()).then(|| fields[5].to_owned());
            return (user, home);
        }
    }
    (None, None)
}

fn read_hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn home_from_config_dir(config_dir: &Path) -> Option<String> {
    let name = config_dir.file_name()?.to_str()?;
    if name != "gorca" {
        return None;
    }
    let parent = config_dir.parent()?;
    if parent.file_name()?.to_str()? != ".config" {
        return None;
    }
    parent.parent()?.to_str().map(str::to_owned)
}

fn home_from_state_dir(state_dir: &Path) -> Option<String> {
    let name = state_dir.file_name()?.to_str()?;
    if name != "gorca" {
        return None;
    }
    let state = state_dir.parent()?;
    if state.file_name()?.to_str()? != "state" {
        return None;
    }
    let local = state.parent()?;
    if local.file_name()?.to_str()? != ".local" {
        return None;
    }
    local.parent()?.to_str().map(str::to_owned)
}

/// Redact one text input. The function is total: every caller of the bundle uses this one path.
#[must_use]
pub fn redact(text: &str, r: &Redactor) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = redact_secret_values(text);
    let mut ids: Vec<(&str, &str)> = Vec::new();
    if let Some(home) = r.home.as_deref() {
        ids.push((home, "~"));
    }
    if let Some(user) = r.user.as_deref() {
        ids.push((user, "<user>"));
    }
    if let Some(host) = r.host.as_deref() {
        ids.push((host, "<host>"));
    }
    // Longest first: a hostname such as `runner-vm1` must not lose its `runner` prefix to the
    // user placeholder before the whole hostname can match.
    ids.sort_by_key(|(id, _)| Reverse(id.len()));
    for (id, placeholder) in ids {
        out = out.replace(id, placeholder);
    }
    out
}

/// Redact one presentation sample: secret-tainted samples are always `<secret>`.
///
/// The sample is normalised to one line (tabs/newlines escaped) so the log stays line-oriented.
#[must_use]
pub fn redact_sample(sample: &PresentSample, r: &Redactor) -> String {
    let text = if sample.secret {
        "<secret>".to_owned()
    } else {
        redact(&sample.text, r)
    };
    single_line(&text, 4096)
}

/// Escape tabs and newlines and cap the length at a UTF-8 boundary.
fn single_line(text: &str, max_bytes: usize) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c => escaped.push(c),
        }
    }
    truncate_utf8(escaped, max_bytes)
}

/// Truncate a string to at most `max_bytes` bytes without splitting a code point.
pub(crate) fn truncate_utf8(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text
}

const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "credential",
    "private_key",
    "access_token",
    "refresh_token",
];

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Replace credential-looking values (`password=...`, `token: ...`, `Authorization: Bearer ...`)
/// and PEM private-key blocks. Conservative: over-redaction is safe, under-redaction is not.
fn redact_secret_values(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_pem = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let newline = if line.ends_with('\n') { "\n" } else { "" };
        if in_pem {
            out.push_str("<secret>");
            out.push_str(newline);
            if trimmed.starts_with("-----END") {
                in_pem = false;
            }
            continue;
        }
        if trimmed.starts_with("-----BEGIN") && trimmed.contains("PRIVATE KEY-----") {
            out.push_str("<secret>");
            out.push_str(newline);
            in_pem = !trimmed.contains("-----END");
            continue;
        }
        out.push_str(&redact_secret_line(line));
    }
    out
}

fn redact_secret_line(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(ch) = line.get(i..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        if let Some((value_start, value_end)) = secret_value_at(line, i) {
            // Both ranges come from verified char boundaries (see `secret_value_at`).
            out.push_str(&line[cursor..value_start]);
            out.push_str("<secret>");
            cursor = value_end;
            i = value_end;
            continue;
        }
        i += ch.len_utf8();
    }
    out.push_str(&line[cursor..]);
    out
}

/// When a credential key starts at byte `i`, return the byte range of its value.
///
/// `i` must be a UTF-8 char boundary. Matching is done on bytes and the returned range is
/// checked to lie on char boundaries, so mixed-script text can never cause a panic.
fn secret_value_at(line: &str, i: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    if i >= bytes.len() || !line.is_char_boundary(i) {
        return None;
    }
    if i > 0 && is_word_byte(bytes[i - 1]) {
        return None;
    }
    let mut key_start = i;
    let quote = match bytes.get(i).copied() {
        Some(b'"' | b'\'') => {
            let q = bytes[i];
            key_start = i + 1;
            Some(q)
        }
        _ => None,
    };
    if !line.is_char_boundary(key_start) {
        return None;
    }
    let mut matched_len = None;
    for key in SECRET_KEYS {
        let Some(key_end) = key_start.checked_add(key.len()) else {
            continue;
        };
        let Some(prefix) = bytes.get(key_start..key_end) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case(key.as_bytes()) {
            continue;
        }
        // Require a boundary after the key: a closing quote, separator or whitespace.
        let after = bytes.get(key_end).copied();
        if after.is_some_and(|b| is_word_byte(b) || b == b'-') {
            continue;
        }
        matched_len = Some(key.len());
        break;
    }
    let key_len = matched_len?;
    let mut j = key_start.checked_add(key_len)?;
    if let Some(q) = quote {
        if bytes.get(j) != Some(&q) {
            return None;
        }
        j += 1;
    }
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j >= bytes.len() || (bytes[j] != b'=' && bytes[j] != b':') {
        return None;
    }
    j += 1;
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j >= bytes.len() || bytes[j] == b'\n' || bytes[j] == b'\r' {
        return None;
    }
    let value_start = j;
    if !line.is_char_boundary(value_start) {
        return None;
    }
    let end = if bytes[j] == b'"' || bytes[j] == b'\'' {
        let quote = bytes[j];
        j += 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == quote {
                j += 1;
                break;
            }
            if bytes[j] == b'\n' {
                break;
            }
            j += 1;
        }
        j.min(bytes.len())
    } else {
        // Unquoted value: consume the whole token up to whitespace/line end. Base64 and URL
        // credentials contain `/ ? & # = +`; over-redaction is safer than leaking the suffix.
        while j < bytes.len() && !bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let first_token = bytes.get(value_start..j)?;
        if first_token.eq_ignore_ascii_case(b"bearer") || first_token.eq_ignore_ascii_case(b"basic")
        {
            let mut k = j;
            while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                k += 1;
            }
            if k < bytes.len() {
                let mut m = k;
                while m < bytes.len() && !bytes[m].is_ascii_whitespace() {
                    m += 1;
                }
                j = m;
            }
        }
        j
    };
    if end <= value_start || !line.is_char_boundary(value_start) || !line.is_char_boundary(end) {
        return None;
    }
    Some((value_start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_redactor() -> Redactor {
        Redactor::new(Some("/home/alice"), Some("alice"), Some("workstation"))
    }

    #[test]
    fn home_user_and_host_become_placeholders() {
        let r = test_redactor();
        let text = "open /home/alice/.config/gorca/gorca.toml as alice on workstation\n";
        let out = redact(text, &r);
        assert_eq!(out, "open ~/.config/gorca/gorca.toml as <user> on <host>\n");
    }

    #[test]
    fn overlapping_user_and_host_redact_as_whole_tokens() {
        let r = Redactor::new(Some("/home/runner"), Some("runner"), Some("runner-vm1"));
        let text = "user = \"runner\"\nhost = \"runner-vm1\"\nnote = \"/home/runner/state\"\n";
        assert_eq!(
            redact(text, &r),
            "user = \"<user>\"\nhost = \"<host>\"\nnote = \"~/state\"\n"
        );
    }

    #[test]
    fn trailing_slash_on_home_is_normalised() {
        let r = Redactor::new(Some("/home/alice/"), Some("alice"), Some("host"));
        assert_eq!(redact("/home/alice/x", &r), "~/x");
        assert_eq!(r.home(), Some("/home/alice"));
    }

    #[test]
    fn credential_fields_are_replaced_conservatively() {
        let r = test_redactor();
        let text = concat!(
            "password = \"hunter2\"\n",
            "api_key=ABC123, other=1\n",
            "Authorization: Bearer eyJhbGciOi.payload.sig\n",
            "token: tok_xyz\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "MIIEvQIBADANBg\n",
        );
        let out = redact(text, &r);
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("ABC123"));
        assert!(!out.contains("eyJhbGciOi"));
        assert!(!out.contains("tok_xyz"));
        assert!(!out.contains("MIIEvQIBADANBg"));
        assert!(!out.contains("PRIVATE KEY"));
        assert!(out.contains("password = <secret>"));
        assert!(out.contains("api_key=<secret> other=1"));
        assert!(out.contains("Authorization: <secret>"));
        assert!(out.contains("token: <secret>"));
    }

    #[test]
    fn credential_shapes_with_slashes_and_quoted_json_keys_are_redacted() {
        let r = test_redactor();
        let text = concat!(
            "token=abc/def\n",
            "Authorization: Bearer eyJ/PAYLOAD\n",
            "url https://x/?api_key=abc/def&other=1#frag\n",
            "{\"password\": \"JSONPASS-7\", \"token\": \"JSONTOKEN-8\"}\n",
            "password = 'quoted/with/slash'\n",
        );
        let out = redact(text, &r);
        for leaked in [
            "abc/def",
            "eyJ/PAYLOAD",
            "JSONPASS-7",
            "JSONTOKEN-8",
            "quoted/with/slash",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked:?}:\n{out}");
        }
        assert!(out.contains("token=<secret>"));
        assert!(out.contains("Authorization: <secret>"));
        assert!(out.contains("\"password\": <secret>"));
        assert!(out.contains("\"token\": <secret>"));
    }

    #[test]
    fn ordinary_text_is_not_touched() {
        let r = test_redactor();
        let text = "the token is not a field; rate = 50\nno secrets here\n";
        assert_eq!(redact(text, &r), text);
    }

    #[test]
    fn non_ascii_lines_redact_without_panicking() {
        let r = test_redactor();
        let cases = [
            ("я тест password=hunter2", "я тест password=<secret>"),
            ("привет мир и пароль", "привет мир и пароль"),
            ("обычная строка без ключей", "обычная строка без ключей"),
            ("密码密码 password=x", "密码密码 password=<secret>"),
            ("café résumé token: tok_é", "café résumé token: <secret>"),
            (
                "журнал: {\"password\": \"CyrPass-1\", \"token\": \"CyrTok-2\"}",
                "журнал: {\"password\": <secret>, \"token\": <secret>}",
            ),
            (
                "русский password=секрет123 и 密码 api_key=ключ456",
                "русский password=<secret> и 密码 api_key=<secret>",
            ),
            (
                "пароль password=\"секрет\" остальное",
                "пароль password=<secret> остальное",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact(input, &r), want, "input {input:?}");
        }
    }

    #[test]
    fn every_char_boundary_of_mixed_text_is_safe() {
        let r = test_redactor();
        let prefix = "я тест 密码 café ";
        for (idx, _) in prefix
            .char_indices()
            .chain(std::iter::once((prefix.len(), '\0')))
        {
            let tail = &prefix[idx..];
            assert_eq!(redact(tail, &r), tail);
            let with_key = format!("{tail}password=secret");
            assert_eq!(redact(&with_key, &r), format!("{tail}password=<secret>"));
            let with_quoted = format!("{tail}{{\"password\": \"secret\"}}");
            assert_eq!(
                redact(&with_quoted, &r),
                format!("{tail}{{\"password\": <secret>}}")
            );
        }
    }

    #[test]
    fn secret_sample_is_always_secret_marker() {
        let r = test_redactor();
        let secret = PresentSample {
            text: "hunter2 alice /home/alice".to_owned(),
            secret: true,
        };
        assert_eq!(redact_sample(&secret, &r), "<secret>");
        let visible = PresentSample {
            text: "hello\nalice".to_owned(),
            secret: false,
        };
        assert_eq!(redact_sample(&visible, &r), "hello\\n<user>");
    }

    #[test]
    fn system_discovery_finds_a_hostname_or_none_without_panicking() {
        let r = Redactor::discover(
            Some(Path::new("/home/alice/.config/gorca")),
            Some(Path::new("/home/alice/.local/state/gorca")),
        );
        assert_eq!(r.home(), Some("/home/alice"));
        let sys = Redactor::from_system();
        // The host always has a hostname; user/home depend on a passwd entry.
        assert!(sys.host().is_some());
    }
}
