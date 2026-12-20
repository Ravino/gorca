// SPDX-License-Identifier: GPL-3.0-or-later
//! User input profiles (ADR-0032 section 3.1, UP-1/UP-2/UP-6): `[[input.profile]]` rows of the
//! user's `gorca.toml`, keyed by a site origin or an application identity.
//!
//! Pure data: the parser lives in [`crate::load`], the targeted writer in [`crate::save`], and the
//! runtime precedence and grab-set rules in `gorca-core`.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// The two modes a user input profile can have (UP-2).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum InputMode {
    /// Pinned focus mode: documents enter focus, the grab set shrinks to the gorca modifiers and
    /// hatch chords, and the application keeps every other key.
    PinFocus,
    /// Every add-on pass set in scope is inactive; item-focus policy is unaffected.
    AddonKeysOff,
}

impl InputMode {
    pub const NAMES: &'static str = "\"pin-focus\" or \"addon-keys-off\"";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pin-focus" => Some(Self::PinFocus),
            "addon-keys-off" => Some(Self::AddonKeysOff),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::PinFocus => "pin-focus",
            Self::AddonKeysOff => "addon-keys-off",
        }
    }
}

/// Maximum bytes of one stored application key.
pub const MAX_APP_KEY_BYTES: usize = 512;

/// The key of an input profile (UP-1): a normalised site origin or an application identity.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ProfileKey {
    /// Scheme, normalised host and non-default port; no path, no wildcard.
    Site(Arc<str>),
    /// `Exe` file name, `snap:<name>`, `flatpak:<id>`, desktop attestation, or `name:<app name>`.
    App(Arc<str>),
}

impl ProfileKey {
    /// A strict site origin key (`https://example.org`, `http://localhost:8080`).
    pub fn site(text: &str) -> Option<Self> {
        parse_origin(text).map(Self::Site)
    }

    /// An application identity literal. Values are escaped literals and matched literally;
    /// empty values, control characters and overlong values are refused.
    pub fn app(text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_APP_KEY_BYTES || text.chars().any(char::is_control) {
            return None;
        }
        Some(Self::App(Arc::from(text)))
    }

    /// A key from user input (CLI `gorca input reset <key>`): an `http`/`https` origin, else an
    /// application identity literal.
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(rest) = text.split_once("://")
            && (rest.0.eq_ignore_ascii_case("http") || rest.0.eq_ignore_ascii_case("https"))
        {
            return Self::site(text);
        }
        Self::app(text)
    }

    /// The text written in `site =` or `app =`.
    pub fn as_text(&self) -> &str {
        match self {
            Self::Site(s) | Self::App(s) => s,
        }
    }

    /// `true` for a site key and for an application identity the identity helper verified;
    /// `name:<application name>` keys are unverified (UP-1).
    pub fn verified(&self) -> bool {
        match self {
            Self::Site(_) => true,
            Self::App(a) => !a.starts_with("name:"),
        }
    }

    pub fn is_site(&self) -> bool {
        matches!(self, Self::Site(_))
    }

    /// The field name in a `[[input.profile]]` row.
    pub fn field(&self) -> &'static str {
        match self {
            Self::Site(_) => "site",
            Self::App(_) => "app",
        }
    }
}

impl fmt::Display for ProfileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_text())
    }
}

/// The identity key for an application, from the identity helper's `exe` value and the
/// application's self-reported name (UP-1). A verified identity is used as it is; an application
/// without one gets `name:<application name>`.
pub fn app_key(exe: Option<&str>, app_name: &str) -> ProfileKey {
    let identity = match exe {
        Some(e) if !e.is_empty() => e.to_owned(),
        Some(_) | None => format!("name:{app_name}"),
    };
    // The identity helper clips its values; an application name comes from the application and
    // could be hostile or overlong. A key that cannot be stored is matched against nothing.
    ProfileKey::app(&identity).unwrap_or_else(|| ProfileKey::App(Arc::from("name:")))
}

/// The identity key for an application, from the identity helper's `exe` value and the
/// application's self-reported name, without allocating when a verified identity is present
/// (the hot focus path, ADR-0032 G-P8).
pub fn app_key_owned(exe: Option<&Arc<str>>, app_name: &str) -> ProfileKey {
    if let Some(e) = exe
        && !e.is_empty()
        && e.len() <= MAX_APP_KEY_BYTES
        && !e.chars().any(char::is_control)
    {
        return ProfileKey::App(Arc::clone(e));
    }
    app_key(None, app_name)
}

/// One site origin: the parsed parts and the canonical string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedUrl {
    /// Scheme, normalised host and non-default port (`https://example.org`).
    pub origin: Arc<str>,
    /// Normalised host, IPv6 literals in brackets.
    pub host: Arc<str>,
    /// Path without query or fragment; `/` when empty.
    pub path: Arc<str>,
}

struct UrlParts<'a> {
    scheme: &'a str,
    authority: &'a str,
    tail: &'a str,
}

fn split_url(url: &str) -> Option<UrlParts<'_>> {
    if url.is_empty()
        || url.len() > 2048
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let scheme = if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        "http"
    };
    Some(UrlParts {
        scheme,
        authority,
        tail: &rest[end..],
    })
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "https" { 443 } else { 80 }
}

/// Split `authority` into a normalised host and a non-default port.
fn split_authority(scheme: &str, authority: &str) -> Option<(String, Option<u16>)> {
    let (raw_host, raw_port) = if let Some(stripped) = authority.strip_prefix('[') {
        let close = stripped.find(']')?;
        let host = &authority[..close + 2];
        let after = &stripped[close + 1..];
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?),
        };
        (host, port)
    } else if let Some((h, port)) = authority.rsplit_once(':') {
        (h, Some(port))
    } else {
        (authority, None)
    };
    let port = match raw_port {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n: u16 = p.parse().ok()?;
            if n == 0 {
                return None;
            }
            Some(n).filter(|n| *n != default_port(scheme))
        }
    };
    let host = normalise_host(raw_host)?;
    Some((host, port))
}

/// `true` when `c` is allowed inside a host label (besides ASCII letters, digits, `-`, `_`).
fn host_label_char(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric() || c == '-' || c == '_'
    } else {
        !c.is_control()
            && !c.is_whitespace()
            && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            && !"*/\\?#@:[]<>\"'%|,;=".contains(c)
    }
}

/// Lower-case a host and convert non-ASCII labels to punycode; one trailing dot is dropped.
/// Bracketed IPv6 literals keep their brackets. `None` for an invalid host.
pub(crate) fn normalise_host(h: &str) -> Option<String> {
    if let Some(inner) = h.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        return Some(h.to_ascii_lowercase());
    }
    let h = h.strip_suffix('.').unwrap_or(h);
    if h.is_empty() || h.len() > 253 {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for label in h.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if !label.chars().all(host_label_char) {
            return None;
        }
        let lower: String = label.chars().flat_map(char::to_lowercase).collect();
        if lower.is_ascii() {
            out.push(lower);
        } else {
            let encoded = format!("xn--{}", punycode_encode(&lower)?);
            if encoded.len() > 63 {
                return None;
            }
            out.push(encoded);
        }
    }
    Some(out.join("."))
}

/// RFC 3492 encoder (the basic code points first, then the deltas).
fn punycode_encode(input: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    let digit = |d: u32| -> char {
        if d < 26 {
            char::from(b'a' + u8::try_from(d).unwrap_or(0))
        } else {
            char::from(b'0' + u8::try_from(d - 26).unwrap_or(0))
        }
    };
    let adapt = |mut delta: u32, num: u32, first: bool| -> u32 {
        delta = if first { delta / DAMP } else { delta / 2 };
        delta += delta / num;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (BASE - TMIN + 1) * delta / (delta + SKEW)
    };
    let cps: Vec<u32> = input.chars().map(u32::from).collect();
    let mut out: String = input.chars().filter(char::is_ascii).collect();
    let b = u32::try_from(out.len()).ok()?;
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    let total = u32::try_from(cps.len()).ok()?;
    while h < total {
        let m = cps.iter().copied().filter(|c| *c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in &cps {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta = delta.checked_add(1)?;
        n = n.checked_add(1)?;
    }
    Some(out)
}

/// Parse an `http`/`https` URL into its normalised origin, host and path. A URL that cannot be
/// reduced this way (another scheme, credentials, a bad port or host, control characters or
/// overlong input) yields `None`.
pub fn parse_url(url: &str) -> Option<ParsedUrl> {
    let p = split_url(url)?;
    let (host, port) = split_authority(p.scheme, p.authority)?;
    let origin = match port {
        Some(port) => format!("{}://{host}:{port}", p.scheme),
        None => format!("{}://{host}", p.scheme),
    };
    let path_end = p.tail.find(['?', '#']).unwrap_or(p.tail.len());
    let path = &p.tail[..path_end];
    let path = if path.is_empty() { "/" } else { path };
    Some(ParsedUrl {
        origin: Arc::from(origin),
        host: Arc::from(host),
        path: Arc::from(path),
    })
}

/// Parse a strict site origin: `http` or `https`, a valid host, an optional non-default port,
/// and nothing after the authority. Scheme and host are normalised (host lower-cased, IDN
/// labels as punycode), the default port is elided.
pub fn parse_origin(text: &str) -> Option<Arc<str>> {
    let p = split_url(text)?;
    if !p.tail.is_empty() {
        return None;
    }
    let (host, port) = split_authority(p.scheme, p.authority)?;
    let origin = match port {
        Some(port) => format!("{}://{host}:{port}", p.scheme),
        None => format!("{}://{host}", p.scheme),
    };
    Some(Arc::from(origin))
}

/// The interned `HashMap<ProfileKey, InputMode>` of the published settings snapshot (UP-6).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InputProfiles {
    map: HashMap<ProfileKey, InputMode>,
}

impl InputProfiles {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Insert one entry; returns the mode it replaced (a duplicate keeps the last).
    pub fn insert(&mut self, key: ProfileKey, mode: InputMode) -> Option<InputMode> {
        self.map.insert(key, mode)
    }

    pub fn get(&self, key: &ProfileKey) -> Option<InputMode> {
        self.map.get(key).copied()
    }

    pub fn site(&self, origin: &Arc<str>) -> Option<InputMode> {
        self.map.get(&ProfileKey::Site(Arc::clone(origin))).copied()
    }

    pub fn app(&self, identity: &Arc<str>) -> Option<InputMode> {
        self.map
            .get(&ProfileKey::App(Arc::clone(identity)))
            .copied()
    }

    pub fn remove(&mut self, key: &ProfileKey) -> Option<InputMode> {
        self.map.remove(key)
    }

    /// Every entry, sorted by key (`Site` then `App`, lexicographic).
    pub fn entries(&self) -> Vec<(ProfileKey, InputMode)> {
        let mut v: Vec<(ProfileKey, InputMode)> =
            self.map.iter().map(|(k, m)| (k.clone(), *m)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }
}

impl FromIterator<(ProfileKey, InputMode)> for InputProfiles {
    fn from_iter<T: IntoIterator<Item = (ProfileKey, InputMode)>>(iter: T) -> Self {
        Self {
            map: iter.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_normalised_and_default_ports_elided() {
        assert_eq!(
            parse_origin("HTTPS://Example.COM:443").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            parse_origin("http://Example.COM:80").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            parse_origin("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            parse_origin("HTTP://[2001:DB8::1]:8080").as_deref(),
            Some("http://[2001:db8::1]:8080")
        );
        assert_eq!(
            parse_origin("https://example.org.").as_deref(),
            Some("https://example.org")
        );
    }

    #[test]
    fn idn_hosts_are_punycoded_per_label() {
        assert_eq!(
            parse_origin("https://Bücher.example").as_deref(),
            Some("https://xn--bcher-kva.example")
        );
        assert_eq!(
            parse_origin("https://例え.テスト").as_deref(),
            Some("https://xn--r8jz45g.xn--zckzah")
        );
    }

    #[test]
    fn non_origins_and_hostile_values_are_refused() {
        for bad in [
            "",
            "example.org",
            "file:///tmp/x",
            "ftp://example.org",
            "https://user:pw@example.org",
            "https://example.org/path",
            "https://example.org/",
            "https://example.org?q",
            "https://example.org#f",
            "https://example.org:abc",
            "https://example.org:0",
            "https://example.org:",
            "https:///nohost",
            "https://*.example.org",
            "https://exa mple.org",
            "https://example..org",
            "https://example.org\u{0}",
            "https://[2001:db8::1",
            "https://example.org\\evil",
            "https://example.org\u{202e}",
        ] {
            assert!(parse_origin(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn urls_reduce_to_origin_host_and_path() {
        let u = parse_url("https://Example.COM:443/chat/room?token=secret#top").unwrap();
        assert_eq!(&*u.origin, "https://example.com");
        assert_eq!(&*u.host, "example.com");
        assert_eq!(&*u.path, "/chat/room");
        let u = parse_url("http://docs.example.org").unwrap();
        assert_eq!((&*u.host, &*u.path), ("docs.example.org", "/"));
        let u = parse_url("HTTP://[2001:DB8::1]:8080/x?y").unwrap();
        assert_eq!(&*u.host, "[2001:db8::1]");
        assert_eq!(&*u.origin, "http://[2001:db8::1]:8080");
        assert_eq!(&*u.path, "/x");
        assert!(parse_url("https://example.org\\evil").is_none());
    }

    #[test]
    fn app_keys_are_literal_and_bounded() {
        for ok in [
            "firefox-esr",
            "snap:firefox",
            "flatpak:org.x.Y",
            "name:My App",
        ] {
            assert_eq!(ProfileKey::app(ok).unwrap().as_text(), ok);
        }
        let hostile = "name:../../etc/\u{0}"; // NUL is refused
        assert!(ProfileKey::app(hostile).is_none());
        let rtl = "name:\u{202e}a";
        assert_eq!(ProfileKey::app(rtl).unwrap().as_text(), rtl);
        assert!(ProfileKey::app("").is_none());
        assert!(ProfileKey::app(&"a".repeat(MAX_APP_KEY_BYTES + 1)).is_none());
    }

    #[test]
    fn keys_report_verified_and_unverified() {
        assert!(ProfileKey::site("https://example.org").unwrap().verified());
        assert!(ProfileKey::app("firefox-esr").unwrap().verified());
        assert!(ProfileKey::app("snap:firefox").unwrap().verified());
        assert!(!ProfileKey::app("name:Game").unwrap().verified());
    }

    #[test]
    fn entries_are_sorted_and_duplicates_keep_the_last() {
        let mut p = InputProfiles::new();
        p.insert(
            ProfileKey::app("firefox-esr").unwrap(),
            InputMode::AddonKeysOff,
        );
        p.insert(
            ProfileKey::site("https://b.example").unwrap(),
            InputMode::PinFocus,
        );
        p.insert(
            ProfileKey::site("https://a.example").unwrap(),
            InputMode::PinFocus,
        );
        assert_eq!(
            p.insert(
                ProfileKey::site("https://a.example").unwrap(),
                InputMode::AddonKeysOff
            ),
            Some(InputMode::PinFocus)
        );
        let e = p.entries();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].0.as_text(), "https://a.example");
        assert_eq!(e[0].1, InputMode::AddonKeysOff);
        assert_eq!(e[1].0.as_text(), "https://b.example");
        assert_eq!(e[2].0.as_text(), "firefox-esr");
    }

    #[test]
    fn app_identity_falls_back_to_name_only_without_exe() {
        assert_eq!(
            app_key(Some("firefox-esr"), "Firefox").as_text(),
            "firefox-esr"
        );
        assert_eq!(app_key(Some("snap:x"), "X").as_text(), "snap:x");
        assert_eq!(app_key(None, "Game").as_text(), "name:Game");
        assert_eq!(app_key(Some(""), "Game").as_text(), "name:Game");
    }
}
