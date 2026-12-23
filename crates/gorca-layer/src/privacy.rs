// SPDX-License-Identifier: GPL-3.0-or-later
//! Fail-closed privacy markers and redaction helpers (ADR-0039 LC-5, §3.5, §4.1).
//!
//! A marker can always become *more* restrictive and never silently become less restrictive:
//! [`PrivacyMark::combine`] takes the strongest input, [`PrivacyMark::downgrade`] refuses any
//! reduction, [`Marked`] preserves its marker across `map`, and [`Redaction`] keeps the marker
//! even when the value is dropped. Every envelope requires a privacy marker (no serde default),
//! so a missing field fails deserialisation instead of defaulting to `Normal`.

use serde::{Deserialize, Serialize};

use crate::error::LayerError;

/// Privacy class of a layer descriptor (mirrors the ADR-0024 classes).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyClass {
    Normal,
    /// Allowed only when the grant says so.
    Restricted,
    /// Passwords, card numbers, ...: never visible to an optional layer.
    Secret,
}

/// How sensitive the data in an envelope or fact is. `Normal` is the only unconditional pass;
/// `Restricted` needs an explicit grant; every other mark is excluded from optional layers.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyMark {
    Normal,
    Restricted,
    SensitiveApp,
    TerminalPassword,
    Redacted,
    Secret,
    Unknown,
}

impl PrivacyMark {
    /// Every mark from least to most restrictive.
    pub const ALL: [PrivacyMark; 7] = [
        PrivacyMark::Normal,
        PrivacyMark::Restricted,
        PrivacyMark::SensitiveApp,
        PrivacyMark::TerminalPassword,
        PrivacyMark::Redacted,
        PrivacyMark::Secret,
        PrivacyMark::Unknown,
    ];

    /// Total restrictiveness order; larger is stricter.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            PrivacyMark::Normal => 0,
            PrivacyMark::Restricted => 1,
            PrivacyMark::SensitiveApp => 2,
            PrivacyMark::TerminalPassword => 3,
            PrivacyMark::Redacted => 4,
            PrivacyMark::Secret => 5,
            PrivacyMark::Unknown => 6,
        }
    }

    /// Keep the stricter of two marks. Never returns a weaker mark than either input.
    #[must_use]
    pub const fn combine(self, other: PrivacyMark) -> PrivacyMark {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    /// Combine a slice of marks; `Unknown` is the empty-slice default (fail closed).
    #[must_use]
    pub fn combine_all(marks: &[PrivacyMark]) -> PrivacyMark {
        let mut iter = marks.iter().copied();
        match iter.next() {
            Some(first) => iter.fold(first, PrivacyMark::combine),
            None => PrivacyMark::Unknown,
        }
    }

    /// The ADR-0024 privacy class of this mark (fail closed to `Secret`).
    #[must_use]
    pub const fn class(self) -> PrivacyClass {
        match self {
            PrivacyMark::Normal => PrivacyClass::Normal,
            PrivacyMark::Restricted => PrivacyClass::Restricted,
            PrivacyMark::SensitiveApp
            | PrivacyMark::TerminalPassword
            | PrivacyMark::Redacted
            | PrivacyMark::Secret
            | PrivacyMark::Unknown => PrivacyClass::Secret,
        }
    }

    /// Whether data with this marker may enter an optional layer given the restricted grant.
    ///
    /// # Errors
    /// Returns [`PrivacyExclusion::Marked`] for every mark other than `Normal` (and `Restricted`
    /// when `allow_restricted` is set).
    pub const fn optional_eligibility(
        self,
        allow_restricted: bool,
    ) -> Result<(), PrivacyExclusion> {
        match self {
            PrivacyMark::Normal => Ok(()),
            PrivacyMark::Restricted if allow_restricted => Ok(()),
            other => Err(PrivacyExclusion::Marked(other)),
        }
    }

    /// Boolean form of [`PrivacyMark::optional_eligibility`].
    #[must_use]
    pub const fn can_enter_optional_layer(self, allow_restricted: bool) -> bool {
        self.optional_eligibility(allow_restricted).is_ok()
    }

    /// Move to another mark only when it is not less restrictive.
    ///
    /// # Errors
    /// Returns [`LayerError::PrivacyDowngrade`] when `target` is weaker than `self`.
    pub fn tighten_or_keep(self, target: PrivacyMark) -> Result<PrivacyMark, LayerError> {
        if target.rank() >= self.rank() {
            Ok(target)
        } else {
            Err(LayerError::PrivacyDowngrade {
                from: self,
                to: target,
            })
        }
    }
}

/// A value carrying its privacy marker. Every transformation through [`Marked::map`] keeps the
/// marker; the marker can only be read out together with the value through explicit parts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Marked<T> {
    mark: PrivacyMark,
    value: T,
}

impl<T> Marked<T> {
    /// Attach a marker to a value.
    pub const fn new(mark: PrivacyMark, value: T) -> Self {
        Self { mark, value }
    }

    /// The marker.
    #[must_use]
    pub const fn mark(&self) -> PrivacyMark {
        self.mark
    }

    /// Borrow the value.
    #[must_use]
    pub const fn value(&self) -> &T {
        &self.value
    }

    /// Transform the value while keeping the marker intact.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Marked<U> {
        Marked {
            mark: self.mark,
            value: f(self.value),
        }
    }

    /// Extract both parts; the marker is never lost.
    #[must_use]
    pub fn into_parts(self) -> (PrivacyMark, T) {
        (self.mark, self.value)
    }

    /// Apply a policy gate: return the value only when the marker is eligible, otherwise the
    /// marker alone. The sensitive marker is never silently dropped.
    #[must_use]
    pub fn redact(self, allow_restricted: bool) -> Redaction<T> {
        let (mark, value) = self.into_parts();
        match mark.optional_eligibility(allow_restricted) {
            Ok(()) => Redaction::Visible { mark, value },
            Err(_) => Redaction::Redacted { mark },
        }
    }
}

/// Result of gating a marked value. A redacted value retains its original marker so callers
/// and diagnostics can explain why nothing is available.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Redaction<T> {
    Visible { mark: PrivacyMark, value: T },
    Redacted { mark: PrivacyMark },
}

impl<T> Redaction<T> {
    /// The privacy marker retained by either variant.
    #[must_use]
    pub const fn mark(&self) -> PrivacyMark {
        match self {
            Redaction::Visible { mark, .. } | Redaction::Redacted { mark } => *mark,
        }
    }

    /// True when the value was withheld.
    #[must_use]
    pub const fn is_redacted(&self) -> bool {
        matches!(self, Redaction::Redacted { .. })
    }

    /// Borrow the visible value, if any.
    #[must_use]
    pub const fn value(&self) -> Option<&T> {
        match self {
            Redaction::Visible { value, .. } => Some(value),
            Redaction::Redacted { .. } => None,
        }
    }

    /// Transform the visible value while preserving the marker and redaction state.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Redaction<U> {
        match self {
            Redaction::Visible { mark, value } => Redaction::Visible {
                mark,
                value: f(value),
            },
            Redaction::Redacted { mark } => Redaction::Redacted { mark },
        }
    }

    /// Extract the marker and the optional value; the marker is never lost.
    #[must_use]
    pub fn into_parts(self) -> (PrivacyMark, Option<T>) {
        match self {
            Redaction::Visible { mark, value } => (mark, Some(value)),
            Redaction::Redacted { mark } => (mark, None),
        }
    }
}

/// Reasons an experience event or optional-layer input is excluded (ADR-0039 §3.5, §4.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyExclusion {
    /// The envelope carried a non-eligible privacy marker.
    Marked(PrivacyMark),
    /// The node/input is a password field.
    Password,
    /// The node/input is editable (typing is never recorded).
    Editable,
    /// A private/incognito browsing context.
    PrivateContext,
    /// A terminal password prompt.
    TerminalPassword,
    /// A sensitive/denylisted application (X-5).
    SensitiveApp,
}

/// Inputs of the fail-closed eligibility gate that runs before any key, hash, event or
/// checkpoint write (ADR-0039 LC-5).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EligibilityInput {
    pub mark: PrivacyMark,
    pub editable: bool,
    pub password: bool,
    pub private_context: bool,
    pub terminal_password: bool,
    pub sensitive_app: bool,
}

impl EligibilityInput {
    /// A plain, eligible input with a `Normal` marker.
    #[must_use]
    pub const fn eligible() -> Self {
        Self {
            mark: PrivacyMark::Normal,
            editable: false,
            password: false,
            private_context: false,
            terminal_password: false,
            sensitive_app: false,
        }
    }

    /// Run the gate. Any sensitive context or non-`Normal` marker fails closed.
    ///
    /// # Errors
    /// Returns the first [`PrivacyExclusion`] in deterministic priority order.
    pub fn check(&self) -> Result<(), PrivacyExclusion> {
        if self.mark != PrivacyMark::Normal {
            return Err(PrivacyExclusion::Marked(self.mark));
        }
        if self.password {
            return Err(PrivacyExclusion::Password);
        }
        if self.editable {
            return Err(PrivacyExclusion::Editable);
        }
        if self.private_context {
            return Err(PrivacyExclusion::PrivateContext);
        }
        if self.terminal_password {
            return Err(PrivacyExclusion::TerminalPassword);
        }
        if self.sensitive_app {
            return Err(PrivacyExclusion::SensitiveApp);
        }
        Ok(())
    }

    /// Boolean form of [`EligibilityInput::check`].
    #[must_use]
    pub fn is_eligible(&self) -> bool {
        self.check().is_ok()
    }
}

/// A hashed scope key: the per-install HMAC of a profile/site scope id (ADR-0039 §3.5).
/// Stored as an opaque 64-bit tag; no raw scope string is ever carried.
#[derive(
    Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct HashedScopeKey(pub u64);

impl HashedScopeKey {
    /// Build the opaque tag from the core's keyed HMAC output.
    #[must_use]
    pub const fn from_hmac_tag(tag: u64) -> Self {
        Self(tag)
    }

    /// The 16-character lowercase hex file component used for checkpoint file names.
    #[must_use]
    pub fn file_component(self) -> String {
        format!("{:016x}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combine_never_weakens_a_marker() {
        for a in PrivacyMark::ALL {
            for b in PrivacyMark::ALL {
                let c = a.combine(b);
                assert!(c.rank() >= a.rank());
                assert!(c.rank() >= b.rank());
                assert_eq!(c, b.combine(a));
            }
        }
        assert_eq!(
            PrivacyMark::combine_all(&[PrivacyMark::Normal, PrivacyMark::Secret]),
            PrivacyMark::Secret
        );
        assert_eq!(PrivacyMark::combine_all(&[]), PrivacyMark::Unknown);
    }

    #[test]
    fn downgrade_is_refused() {
        assert_eq!(
            PrivacyMark::Secret.tighten_or_keep(PrivacyMark::Unknown),
            Ok(PrivacyMark::Unknown)
        );
        assert_eq!(
            PrivacyMark::Normal.tighten_or_keep(PrivacyMark::Restricted),
            Ok(PrivacyMark::Restricted)
        );
        let err = PrivacyMark::Secret
            .tighten_or_keep(PrivacyMark::Normal)
            .unwrap_err();
        assert!(matches!(
            err,
            LayerError::PrivacyDowngrade {
                from: PrivacyMark::Secret,
                to: PrivacyMark::Normal
            }
        ));
    }

    #[test]
    fn only_normal_and_restricted_with_grant_are_optional_eligible() {
        for mark in PrivacyMark::ALL {
            let allowed = mark.can_enter_optional_layer(false);
            assert_eq!(allowed, mark == PrivacyMark::Normal, "{mark:?}");
            assert_eq!(
                mark.can_enter_optional_layer(true),
                matches!(mark, PrivacyMark::Normal | PrivacyMark::Restricted),
                "{mark:?}"
            );
            assert_eq!(
                mark.optional_eligibility(false),
                if mark == PrivacyMark::Normal {
                    Ok(())
                } else {
                    Err(PrivacyExclusion::Marked(mark))
                }
            );
        }
    }

    #[test]
    fn classes_fail_closed_to_secret() {
        assert_eq!(PrivacyMark::Normal.class(), PrivacyClass::Normal);
        assert_eq!(PrivacyMark::Restricted.class(), PrivacyClass::Restricted);
        for mark in PrivacyMark::ALL {
            if !matches!(mark, PrivacyMark::Normal | PrivacyMark::Restricted) {
                assert_eq!(mark.class(), PrivacyClass::Secret, "{mark:?}");
            }
        }
    }

    #[test]
    fn marked_map_preserves_the_marker() {
        let marked = Marked::new(PrivacyMark::Secret, 7u32);
        let mapped = marked.map(|v| v + 1);
        assert_eq!(mapped.mark(), PrivacyMark::Secret);
        assert_eq!(mapped.value(), &8);
    }

    #[test]
    fn redaction_keeps_the_sensitive_marker_and_never_leaks_the_value() {
        for mark in [
            PrivacyMark::Secret,
            PrivacyMark::Redacted,
            PrivacyMark::Unknown,
        ] {
            let redacted = Marked::new(mark, "canary").redact(true);
            assert!(redacted.is_redacted());
            assert_eq!(redacted.mark(), mark);
            assert_eq!(redacted.value(), None);
            let (kept, value) = redacted.into_parts();
            assert_eq!(kept, mark);
            assert_eq!(value, None);
        }
        let visible = Marked::new(PrivacyMark::Normal, 5).redact(false);
        assert!(!visible.is_redacted());
        assert_eq!(visible.mark(), PrivacyMark::Normal);
        assert_eq!(visible.value(), Some(&5));
        let restricted = Marked::new(PrivacyMark::Restricted, 5).redact(false);
        assert!(restricted.is_redacted());
        assert_eq!(restricted.mark(), PrivacyMark::Restricted);
        let with_grant = Marked::new(PrivacyMark::Restricted, 5).redact(true);
        assert!(!with_grant.is_redacted());
    }

    #[test]
    fn eligibility_gate_excludes_every_sensitive_context() {
        assert_eq!(EligibilityInput::eligible().check(), Ok(()));
        let cases = [
            (
                EligibilityInput {
                    mark: PrivacyMark::Secret,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::Marked(PrivacyMark::Secret),
            ),
            (
                EligibilityInput {
                    password: true,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::Password,
            ),
            (
                EligibilityInput {
                    editable: true,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::Editable,
            ),
            (
                EligibilityInput {
                    private_context: true,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::PrivateContext,
            ),
            (
                EligibilityInput {
                    terminal_password: true,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::TerminalPassword,
            ),
            (
                EligibilityInput {
                    sensitive_app: true,
                    ..EligibilityInput::eligible()
                },
                PrivacyExclusion::SensitiveApp,
            ),
        ];
        for (input, want) in cases {
            assert_eq!(input.check(), Err(want));
            assert!(!input.is_eligible());
        }
    }

    #[test]
    fn scope_key_file_component_is_hex_and_text_free() {
        let key = HashedScopeKey::from_hmac_tag(0x0123_4567_89ab_cdef);
        assert_eq!(key.file_component(), "0123456789abcdef");
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(json, format!("{}", 0x0123_4567_89ab_cdef_u64));
    }

    #[test]
    fn eligibility_input_rejects_unknown_fields() {
        let json = r#"{"mark":"normal","editable":false,"password":false,"private_context":false,"terminal_password":false,"sensitive_app":false,"extra":1}"#;
        assert!(serde_json::from_str::<EligibilityInput>(json).is_err());
    }
}
