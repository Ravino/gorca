// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity selectors, scope keys, foreign boundaries and the system-scope classifier of
//! ADR-0031 (§2.4 SC-3/SY-1, §2.11). These are the types that site plugins (12b) already use and
//! that application scopes (12f/12g) will fill in; application scopes are **not** implemented:
//! [`classify`] answers [`Classification::Unknown`] for every one of them, and third-party code
//! runs only on [`Classification::Ordinary`].

use std::fmt;

/// Longest selector string.
pub const MAX_SELECTOR_LEN: usize = 256;

/// One entry of a manifest's `[match] apps` (ADR-0031 MV-8). No wildcards.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IdSelector {
    /// A bare name: the `Exe` file name of the verified executable (`gedit`).
    Name(String),
    /// `exe:<canonical path>`: the canonical path of the verified executable, exact.
    Exe(String),
    /// `snap:<name>`.
    Snap(String),
    /// `flatpak:<app id>`.
    Flatpak(String),
    /// `desktop:<desktop id>`.
    Desktop(String),
}

/// Why a selector was refused (the text never quotes the selector: LG-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectorError {
    /// Empty, too long or with a control character.
    #[error("selector is empty, too long or has a control character")]
    Shape,
    /// A wildcard character.
    #[error("selectors have no wildcards")]
    Wildcard,
    /// A form that does not exist.
    #[error("not a bare name, `exe:`, `snap:`, `flatpak:` or `desktop:` selector")]
    Form,
    /// The part after the prefix is not valid for that form.
    #[error("the value after the prefix is not valid")]
    Value,
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')
}

impl IdSelector {
    /// Parse one `apps` entry.
    pub fn parse(s: &str) -> Result<Self, SelectorError> {
        if s.is_empty() || s.len() > MAX_SELECTOR_LEN || s.chars().any(char::is_control) {
            return Err(SelectorError::Shape);
        }
        if s.contains(['*', '?', '[']) {
            return Err(SelectorError::Wildcard);
        }
        let Some((prefix, value)) = s.split_once(':') else {
            return if s.bytes().all(name_char) {
                Ok(Self::Name(s.to_owned()))
            } else {
                Err(SelectorError::Value)
            };
        };
        let ok_id = |v: &str| !v.is_empty() && v.bytes().all(name_char);
        match prefix {
            "exe" => {
                let canonical = value.starts_with('/')
                    && value.len() > 1
                    && !value.ends_with('/')
                    && value
                        .split('/')
                        .skip(1)
                        .all(|c| !c.is_empty() && c != "." && c != "..");
                if canonical {
                    Ok(Self::Exe(value.to_owned()))
                } else {
                    Err(SelectorError::Value)
                }
            }
            "snap" if ok_id(value) && !value.contains('.') => Ok(Self::Snap(value.to_owned())),
            "flatpak" if ok_id(value) && value.contains('.') => Ok(Self::Flatpak(value.to_owned())),
            "desktop" if ok_id(value) => Ok(Self::Desktop(value.to_owned())),
            "snap" | "flatpak" | "desktop" => Err(SelectorError::Value),
            _ => Err(SelectorError::Form),
        }
    }

    /// The identity string a verified application of this selector carries (what the daemon
    /// compares with the scope's application identity).
    #[must_use]
    pub fn identity(&self) -> String {
        match self {
            Self::Name(n) => n.clone(),
            Self::Exe(p) => format!("exe:{p}"),
            Self::Snap(n) => format!("snap:{n}"),
            Self::Flatpak(i) => format!("flatpak:{i}"),
            Self::Desktop(i) => format!("desktop:{i}"),
        }
    }
}

impl fmt::Display for IdSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.identity())
    }
}

/// Identity of one scope, the key a plugin's state and matching are bound to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScopeKey {
    /// One document of a browser: bound to the document generation and to the origin of its
    /// top-level URL (ADR-0031 SC-2). Nothing about an origin crosses a generation.
    Document {
        /// The document actor.
        doc: u64,
        /// The document generation (a navigation starts a new one).
        generation: u64,
        /// `scheme://host:port` ([`crate::urlmatch::origin_of`]); empty when unknown.
        origin: String,
    },
    /// One application peer (12g): never classified `Ordinary` before system scopes ship.
    App {
        /// The bus peer.
        peer: String,
        /// The verified identity string.
        identity: String,
    },
}

/// What cuts the tree of a scope: a subtree behind a boundary is absent from every read of a
/// third party, never matched by a `[[watch]]` and never the target of a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Boundary {
    /// A nested document or frame inside a document scope (SC-3).
    Frame,
    /// An embedded web document seen from an application scope (SC-5, 12g).
    Document,
    /// A node owned by another peer (AS-3, 12g).
    Peer,
    /// A secret node (SS-3).
    Secret,
    /// A system scope (SS-1, SS-2, SS-4, SS-5).
    System,
}

/// The system scopes a third party may never touch (ADR-0031 §2.11.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsKind {
    /// SS-1 authentication prompters.
    Authentication,
    /// SS-2 the desktop shell and consent UI.
    Shell,
    /// SS-3 secret nodes.
    Secret,
    /// SS-4 gorca itself.
    Gorca,
    /// SS-5 credential entry in a terminal.
    TerminalCredential,
}

/// The answer of [`classify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classification {
    /// An ordinary scope: third-party code may run.
    Ordinary,
    /// A system scope: no third-party code, ever.
    System(SsKind),
    /// Not known to be ordinary: treated as a system scope (fail closed).
    Unknown,
}

/// Classify a scope (ADR-0031 SY-1, v0). Fails closed: a document scope with a usable origin is
/// ordinary (a verified browser's document is never SS-1, SS-2, SS-4 or SS-5, which are
/// application scopes; SS-3 is enforced per node); every application scope and a document with no
/// origin is [`Classification::Unknown`] until the `gorca.system-scopes` package (12f) answers.
#[must_use]
pub fn classify(key: &ScopeKey) -> Classification {
    match key {
        ScopeKey::Document { origin, .. } if !origin.is_empty() => Classification::Ordinary,
        ScopeKey::Document { .. } | ScopeKey::App { .. } => Classification::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_parse_and_refuse_wildcards() {
        let ok = [
            ("gedit", IdSelector::Name("gedit".into())),
            ("firefox-esr", IdSelector::Name("firefox-esr".into())),
            (
                "exe:/usr/lib/example/helper",
                IdSelector::Exe("/usr/lib/example/helper".into()),
            ),
            ("snap:example", IdSelector::Snap("example".into())),
            (
                "flatpak:org.example.App",
                IdSelector::Flatpak("org.example.App".into()),
            ),
            (
                "desktop:org.example.App",
                IdSelector::Desktop("org.example.App".into()),
            ),
        ];
        for (s, want) in ok {
            let got = IdSelector::parse(s).expect(s);
            assert_eq!(got, want);
            assert_eq!(got.identity(), s);
        }
        for bad in [
            "",
            "*",
            "gedit*",
            "exe:/usr/lib/*",
            "exe:usr/bin/x",
            "exe:/usr/../bin/x",
            "exe:/usr//bin/x",
            "exe:/usr/bin/",
            "exe:",
            "snap:",
            "flatpak:noid",
            "flatpak:",
            "desktop:",
            "http://x",
            "unknown:thing",
            "a/b",
            "tab\tname",
        ] {
            assert!(IdSelector::parse(bad).is_err(), "{bad:?}");
        }
        assert!(IdSelector::parse(&"a".repeat(MAX_SELECTOR_LEN + 1)).is_err());
    }

    #[test]
    fn the_classifier_fails_closed() {
        let doc = |origin: &str| ScopeKey::Document {
            doc: 1,
            generation: 1,
            origin: origin.into(),
        };
        assert_eq!(
            classify(&doc("http://127.0.0.1:80")),
            Classification::Ordinary
        );
        assert_eq!(classify(&doc("")), Classification::Unknown);
        assert_eq!(
            classify(&ScopeKey::App {
                peer: ":1.5".into(),
                identity: "gedit".into()
            }),
            Classification::Unknown
        );
    }
}
