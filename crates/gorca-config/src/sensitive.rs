// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0002 X-5 sensitive applications: the user-editable denylist and its generic matcher.
//!
//! The core never branches on an application name: the list is config data, matched against the
//! identity fields the connector reported (`AppInfo.app_name`, `AppInfo.toolkit` and the verified
//! executable). Every pattern is a [`Glob`] (ADR-0016 GL-1), matched case-insensitively against
//! each field. Matching is pure, iterative and allocation-free; an invalid pattern (over the
//! 256-byte glob limit) is ignored rather than matching everything.

use crate::glob::Glob;

/// The shipped denylist (ADR-0002 X-5): password managers, pinentry, ssh-askpass and polkit
/// authentication agents. The user setting replaces this list as a whole; an empty list disables
/// X-5 matching.
pub const DEFAULT_SENSITIVE_APPS: &[&str] = &[
    "*keepassxc*",
    "*bitwarden*",
    "*seahorse*",
    "*gcr-prompter*",
    "pinentry*",
    "*ssh-askpass*",
    "polkit-*authentication-agent*",
];

/// A compiled sensitive-app denylist. An empty matcher matches nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SensitiveMatcher {
    globs: Vec<Glob>,
}

impl SensitiveMatcher {
    /// Compile `patterns`; patterns over the glob limit are skipped.
    pub fn new(patterns: &[String]) -> Self {
        Self::from_strs(patterns.iter().map(String::as_str))
    }

    /// Compile the shipped defaults.
    pub fn defaults() -> Self {
        Self::from_strs(DEFAULT_SENSITIVE_APPS.iter().copied())
    }

    /// Compile patterns given as string slices.
    pub fn from_strs<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        let globs = patterns
            .into_iter()
            .filter_map(|p| Glob::new(p).ok())
            .collect();
        Self { globs }
    }

    /// Number of usable patterns.
    pub fn len(&self) -> usize {
        self.globs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.globs.is_empty()
    }

    /// Whether an application with `app_name`, `toolkit` and optional verified `exe` matches
    /// any pattern. A pattern matches a field when its glob matches the whole field; `exe` is
    /// also matched after a `flatpak:` or `snap:` prefix, so `org.keepassxc.KeePassXC` matches
    /// a Flatpak identity as well as the raw executable.
    pub fn matches_app(&self, app_name: &str, toolkit: &str, exe: Option<&str>) -> bool {
        if self.globs.is_empty() {
            return false;
        }
        self.globs.iter().any(|g| {
            g.matches(app_name)
                || g.matches(toolkit)
                || exe
                    .is_some_and(|e| g.matches(e) || stripped_exe(e).is_some_and(|s| g.matches(s)))
        })
    }
}

/// The application id inside a `flatpak:<id>` or `snap:<name>` verified executable identity.
fn stripped_exe(exe: &str) -> Option<&str> {
    ["flatpak:", "snap:"]
        .iter()
        .find_map(|p| exe.strip_prefix(p))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn matcher(patterns: &[&str]) -> SensitiveMatcher {
        SensitiveMatcher::from_strs(patterns.iter().copied())
    }

    #[test]
    fn defaults_cover_the_adr_examples_and_not_ordinary_apps() {
        let m = SensitiveMatcher::defaults();
        for (app, toolkit, exe) in [
            ("KeePassXC", "gtk", Some("keepassxc")),
            ("Bitwarden", "gtk", Some("bitwarden")),
            ("Seahorse", "gtk", Some("seahorse")),
            ("gcr-prompter", "gtk", Some("gcr-prompter")),
            ("pinentry-gtk-2", "gtk", Some("pinentry-gtk-2")),
            ("ssh-askpass", "gtk", Some("ssh-askpass")),
            ("x11-ssh-askpass", "gtk", Some("x11-ssh-askpass")),
            (
                "polkit-gnome-authentication-agent-1",
                "gtk",
                Some("polkit-gnome-authentication-agent-1"),
            ),
            ("Bitwarden", "gtk", Some("flatpak:com.bitwarden.desktop")),
            ("KeePassXC", "gtk", Some("snap:keepassxc")),
        ] {
            assert!(m.matches_app(app, toolkit, exe), "{app:?} {exe:?}");
        }
        for (app, toolkit, exe) in [
            ("Firefox", "gecko", Some("firefox-esr")),
            ("gnome-terminal", "vte", Some("gnome-terminal-server")),
            ("Files", "gtk", Some("nautilus")),
            ("", "gtk", None),
        ] {
            assert!(!m.matches_app(app, toolkit, exe), "{app:?} {exe:?}");
        }
    }

    #[test]
    fn matching_is_case_insensitive_and_checks_all_three_identity_fields() {
        let m = matcher(&["Vault*"]);
        assert!(m.matches_app("Vaultwarden", "gtk", None));
        assert!(m.matches_app("Other", "VaultToolkit", None));
        assert!(m.matches_app("Other", "gtk", Some("vault-cli")));
        assert!(!m.matches_app("Other", "gtk", Some("keepassxc")));
        // The toolkit alone can match, as ADR-0002 X-5 lists it.
        let toolkit = matcher(&["vte"]);
        assert!(toolkit.matches_app("gnome-terminal", "VTE", None));
        // An empty list matches nothing; an over-long pattern is ignored, not treated as `*`.
        assert!(!SensitiveMatcher::default().matches_app("KeePassXC", "gtk", None));
        let long = "x".repeat(300);
        assert!(!matcher(&[&long]).matches_app(&long, "gtk", None));
    }

    #[test]
    fn defaults_agree_with_the_settings_default_list() {
        let settings_default = crate::Settings::default().security.sensitive_apps;
        assert_eq!(
            DEFAULT_SENSITIVE_APPS,
            settings_default
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
    }
}
