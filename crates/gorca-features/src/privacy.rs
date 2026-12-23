// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure eligibility policy and normalised text/structure views (ADR-0036 §3.8, §5.2).
//!
//! `PrivacyPolicy::eligibility` runs before any key, hash or vector exists (PR-1). The core
//! adapter supplies a [`Candidate`] whose name/description/text already passed the existing
//! secret and X-11 line filters and whose secret/editable/terminal marks carry the X-1..X-11
//! decisions. Excluded inputs never get a [`crate::ContentKey`].

use std::fmt;

use unicode_normalization::UnicodeNormalization;

/// Modality of one content view: `Text`, `Struct`, `Layout`, `Code`, `Ocr` (reserved in 0.7).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Modality {
    Text,
    Struct,
    Layout,
    Code,
    Ocr,
}

impl Modality {
    /// Domain modality tag of content keys (ADR-0002 §7.1, ADR-0037 §3.2).
    #[must_use]
    pub const fn tag(self) -> &'static [u8] {
        match self {
            Modality::Text => b"text/v1",
            Modality::Struct => b"struct/v1",
            Modality::Layout => b"layout/v1",
            Modality::Code => b"code/v1",
            Modality::Ocr => b"ocr/v1",
        }
    }
}

/// Why an input is excluded from the feature store (ADR-0002 §6.2 subset).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Exclusion {
    /// X-1: password role (the name is excluded too).
    PasswordRole,
    /// X-2: descendant of a password role.
    InsidePassword,
    /// X-3: editable content (ancestor of an editable root, or no allowed label left).
    EditableContent,
    /// X-5: sensitive application denylist match.
    SensitiveApp,
    /// X-6: system prompt / modal shell dialog containing a password field.
    SystemPrompt,
    /// X-7: terminal content with `terminal_content` off (0.6.0 default).
    TerminalContent,
    /// X-11 / explicit secret mark / private window (X-10).
    SecretPattern,
    /// The node is redacted by the graph/source privacy decision.
    Redacted,
    /// The node's fields were not fetched/validated: fail closed.
    Unknown,
    /// No allowed text content remains after the policy.
    Empty,
    /// Reserved view (Ocr) never produced in 0.7.
    Reserved,
}

/// Result of eligibility: either normalised input ready for the encoder, or an exclusion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Eligibility {
    Allowed(NormalisedInput),
    Excluded(Exclusion),
}

/// Normalised view ready to be hashed and encoded.
#[derive(Clone, Eq, PartialEq)]
pub struct NormalisedInput {
    pub modality: Modality,
    pub text: String,
}

impl fmt::Debug for NormalisedInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalisedInput")
            .field("modality", &self.modality)
            .field("text_len", &self.text.len())
            .finish()
    }
}

/// Neutral candidate view supplied by the core adapter (ADR-0036 §5.2). Raw text is borrowed
/// for the duration of eligibility/encoding only and never stored.
#[derive(Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)] // independent X-1..X-11 policy marks from the core adapter
pub struct Candidate<'a> {
    // NodeFeatures fields used by the structure view.
    pub role: u16,
    pub flags: u16,
    pub depth: u8,
    pub children: u16,
    pub app_class: u32,
    /// Surface-relative `[x, y, w, h]` for the text-free Layout view.
    pub bounds: Option<[i16; 4]>,
    // Text fields, already passed through the core secret/X-11 line filter.
    pub name: Option<&'a str>,
    pub desc: Option<&'a str>,
    pub text: Option<&'a str>,
    /// Eligible Code/Math text for the Code view (only roles 12/39); never stored beyond encode.
    pub code: Option<&'a str>,
    // Policy marks from the existing X-1..X-11 decisions.
    pub secret: bool,
    pub password_role: bool,
    pub inside_password: bool,
    pub sensitive_app: bool,
    pub system_prompt: bool,
    pub redacted: bool,
    /// The node itself or an ancestor is editable (X-3): its own text is excluded, while the
    /// accessible name/description of an editable field itself may still be used.
    pub editable: bool,
    /// An ancestor is an editable root: every descendant is excluded from the text view (X-3).
    pub editable_ancestor: bool,
    /// Terminal content (X-7 off in 0.6.0).
    pub terminal: bool,
    /// Fields could not be fetched or validated (fail closed).
    pub unknown: bool,
}

impl fmt::Debug for Candidate<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let present = |v: Option<&str>| v.map(str::len);
        f.debug_struct("Candidate")
            .field("role", &self.role)
            .field("flags", &self.flags)
            .field("depth", &self.depth)
            .field("children", &self.children)
            .field("app_class", &self.app_class)
            .field("bounds", &self.bounds)
            .field("name_len", &present(self.name))
            .field("desc_len", &present(self.desc))
            .field("text_len", &present(self.text))
            .field("code_len", &present(self.code))
            .field("secret", &self.secret)
            .field("password_role", &self.password_role)
            .field("inside_password", &self.inside_password)
            .field("sensitive_app", &self.sensitive_app)
            .field("system_prompt", &self.system_prompt)
            .field("redacted", &self.redacted)
            .field("editable", &self.editable)
            .field("editable_ancestor", &self.editable_ancestor)
            .field("terminal", &self.terminal)
            .field("unknown", &self.unknown)
            .finish()
    }
}

/// Pure eligibility policy. Runs before normalisation/hash/key (PR-1).
pub trait PrivacyPolicy: Send + Sync {
    /// Evaluate one candidate for `modality`.
    fn eligibility(&self, candidate: &Candidate<'_>, modality: Modality) -> Eligibility;
}

/// The 0.6.0 default policy implementing the ADR-0002 X-1..X-11 subset.
#[derive(Copy, Clone, Debug, Default)]
pub struct DefaultPrivacyPolicy;

/// Encoder limit before hashing (ADR-0036 §3.8): 4096 Unicode scalars.
pub const TEXT_SCALAR_LIMIT: usize = 4096;

/// NFC-normalise, collapse whitespace and trim, preserving case, truncated at
/// [`TEXT_SCALAR_LIMIT`] scalars. Streaming and allocation-bounded by the cap.
#[must_use]
pub fn normalise_text(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    for c in raw.nfc() {
        if c.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= TEXT_SCALAR_LIMIT {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= TEXT_SCALAR_LIMIT {
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// Depth bucket of the structure view: 0, 1, 2, 3, or `4+`.
#[must_use]
pub fn depth_bucket(depth: u8) -> &'static str {
    match depth {
        0 => "0",
        1 => "1",
        2 => "2",
        3 => "3",
        _ => "4+",
    }
}

/// Children bucket of the structure view: 0, 1, 2-3, 4-7, or `8+`.
#[must_use]
pub fn children_bucket(children: u16) -> &'static str {
    match children {
        0 => "0",
        1 => "1",
        2..=3 => "2-3",
        4..=7 => "4-7",
        _ => "8+",
    }
}

/// Selected flag bits of the structure view. The input is the packed `NodeFeatures::flags`
/// bitset; the selection keeps structurally meaningful bits and drops transient/volatile ones:
/// `struct_known` (7), `required` (8), `read_only` (9), `modal` (11), `editable` (12) and
/// `has_error` (14), packed into bits 0..5 of the result.
#[must_use]
pub const fn selected_flags(flags: u16) -> u8 {
    const BITS: [(u16, u8); 6] = [(7, 0), (8, 1), (9, 2), (11, 3), (12, 4), (14, 5)];
    let mut out = 0u8;
    let mut i = 0;
    while i < BITS.len() {
        let (src, dst) = BITS[i];
        if flags & (1 << src) != 0 {
            out |= 1 << dst;
        }
        i += 1;
    }
    out
}

/// Deterministic structure-view token string over `NodeFeatures` only (ADR-0036 §3.8):
/// `role:<code> depth:<bucket> children:<bucket> flags:<selected bits> app_class:<u32>`.
/// No child-role histogram is invented.
#[must_use]
pub fn structure_tokens(role: u16, flags: u16, depth: u8, children: u16, app_class: u32) -> String {
    format!(
        "role:{role} depth:{} children:{} flags:{} app_class:{app_class}",
        depth_bucket(depth),
        children_bucket(children),
        selected_flags(flags)
    )
}

impl DefaultPrivacyPolicy {
    /// Build the normalised text view, honouring the editable X-3 rule.
    fn text_view(c: &Candidate<'_>) -> Eligibility {
        if c.editable_ancestor {
            return Eligibility::Excluded(Exclusion::EditableContent);
        }
        let mut raw = String::new();
        let mut push = |value: Option<&str>| {
            if let Some(v) = value
                && !v.trim().is_empty()
            {
                if !raw.is_empty() {
                    raw.push('\n');
                }
                raw.push_str(v);
            }
        };
        push(c.name);
        push(c.desc);
        if !c.editable {
            push(c.text);
        }
        let text = normalise_text(&raw);
        if text.is_empty() {
            return Eligibility::Excluded(if c.editable {
                Exclusion::EditableContent
            } else {
                Exclusion::Empty
            });
        }
        Eligibility::Allowed(NormalisedInput {
            modality: Modality::Text,
            text,
        })
    }

    fn structure_view(c: &Candidate<'_>) -> Eligibility {
        Eligibility::Allowed(NormalisedInput {
            modality: Modality::Struct,
            text: structure_tokens(c.role, c.flags, c.depth, c.children, c.app_class),
        })
    }

    fn layout_view(c: &Candidate<'_>) -> Eligibility {
        // Empty text or editable text does not exclude the text-free layout view; policy-level
        // exclusions are handled before this match.
        let features = crate::views::LayoutFeatures {
            role: c.role,
            flags: c.flags,
            depth: c.depth,
            children: c.children,
            bounds: c.bounds,
        };
        Eligibility::Allowed(NormalisedInput {
            modality: Modality::Layout,
            text: crate::views::layout_tokens(&features),
        })
    }

    fn code_view(c: &Candidate<'_>) -> Eligibility {
        // ADR-0037 §3.2: the Code view is built only from eligible Code/Math code text; names
        // and descriptions never synthesize a Code vector, editable fields and empty code text
        // produce no Code view.
        if c.role != 12 && c.role != 39 {
            return Eligibility::Excluded(Exclusion::Empty);
        }
        if c.editable_ancestor || c.editable {
            return Eligibility::Excluded(Exclusion::EditableContent);
        }
        let Some(code) = c.code else {
            return Eligibility::Excluded(Exclusion::Empty);
        };
        let text = normalise_text(code);
        if text.is_empty() {
            return Eligibility::Excluded(Exclusion::Empty);
        }
        Eligibility::Allowed(NormalisedInput {
            modality: Modality::Code,
            text,
        })
    }
}

impl PrivacyPolicy for DefaultPrivacyPolicy {
    fn eligibility(&self, candidate: &Candidate<'_>, modality: Modality) -> Eligibility {
        if candidate.unknown {
            return Eligibility::Excluded(Exclusion::Unknown);
        }
        if candidate.password_role {
            return Eligibility::Excluded(Exclusion::PasswordRole);
        }
        if candidate.inside_password {
            return Eligibility::Excluded(Exclusion::InsidePassword);
        }
        if candidate.sensitive_app {
            return Eligibility::Excluded(Exclusion::SensitiveApp);
        }
        if candidate.system_prompt {
            return Eligibility::Excluded(Exclusion::SystemPrompt);
        }
        if candidate.terminal {
            return Eligibility::Excluded(Exclusion::TerminalContent);
        }
        if candidate.redacted {
            return Eligibility::Excluded(Exclusion::Redacted);
        }
        if candidate.secret {
            return Eligibility::Excluded(Exclusion::SecretPattern);
        }
        match modality {
            Modality::Text => Self::text_view(candidate),
            Modality::Struct => Self::structure_view(candidate),
            Modality::Layout => Self::layout_view(candidate),
            Modality::Code => Self::code_view(candidate),
            Modality::Ocr => Eligibility::Excluded(Exclusion::Reserved),
        }
    }
}

impl fmt::Display for Exclusion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Exclusion::PasswordRole => "password role",
            Exclusion::InsidePassword => "inside password",
            Exclusion::EditableContent => "editable content",
            Exclusion::SensitiveApp => "sensitive app",
            Exclusion::SystemPrompt => "system prompt",
            Exclusion::TerminalContent => "terminal content",
            Exclusion::SecretPattern => "secret pattern",
            Exclusion::Redacted => "redacted",
            Exclusion::Unknown => "unknown",
            Exclusion::Empty => "empty",
            Exclusion::Reserved => "reserved",
        })
    }
}
