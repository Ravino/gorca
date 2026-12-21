// SPDX-License-Identifier: GPL-3.0-or-later
//! Local third-party packages: scanning `$XDG_DATA_HOME/gorca/plugins` and the state machine of
//! ADR-0031 §2.3.3.
//!
//! The state of a package is a **function of its inputs** ([`derive`]): the inspection of the
//! package, the trust file, the package's record, the outcome of activation and the quarantine
//! flag. Every event of the ADR's table (a record written or removed, `enabled` toggled, files
//! changed, activation, link failure, quarantine, daemon start) changes one of the inputs, and
//! re-deriving gives the table's target state; a test pins the table. Nothing is compiled outside
//! [`LocalState::Active`] (LS-1).

use std::path::{Path, PathBuf};

use crate::layout::PackageDigest;
use crate::package::{Inspection, PackageError, inspect_dir_with};
use crate::sysscope::SystemScopes;
use crate::trust_store::{TrustFile, TrustRecord};

/// Most directories one scan looks at.
pub const MAX_PACKAGES: usize = 4096;

/// The state of one local package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalState {
    /// A valid package with no usable trust record: never compiled.
    Found,
    /// The package fails the layout, caps, ownership or manifest rules (`code` is stable).
    Invalid {
        /// The refusal code.
        code: String,
    },
    /// The manifest matches the record; the full digest is not verified yet.
    Trusted {
        /// The trusted digest.
        digest: PackageDigest,
        /// An application plugin waits for application scopes (SC-6): no refusal, no re-trust.
        awaiting_app_scopes: bool,
    },
    /// The full digest is verified and the component linked: actors may run.
    Active {
        /// The verified digest.
        digest: PackageDigest,
    },
    /// The record says `enabled = false`.
    Disabled,
    /// The manifest hash or the full digest differs from the record.
    Changed {
        /// What the user trusted.
        trusted: PackageDigest,
    },
    /// The component does not link against this host.
    Incompatible,
    /// Disabled in three scopes within ten minutes (ADR-0019 §2.5).
    Quarantined,
}

impl LocalState {
    /// A short stable name for lists and logs.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Invalid { .. } => "invalid",
            Self::Trusted { .. } => "trusted",
            Self::Active { .. } => "active",
            Self::Disabled => "disabled",
            Self::Changed { .. } => "changed",
            Self::Incompatible => "incompatible",
            Self::Quarantined => "quarantined",
        }
    }

    /// True for the only state in which code of the package may run.
    #[must_use]
    pub fn runs(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

/// What activation (full digest check, compile, link) found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Not attempted yet.
    NotTried,
    /// The full digest equals the record's and the component links.
    Verified,
    /// The full digest differs from the record's.
    DigestDiffers,
    /// The component does not link.
    LinkFailed,
}

/// The inputs of [`derive`].
#[derive(Debug)]
pub struct Inputs<'a> {
    /// The inspection, or the refusal code.
    pub inspection: Result<&'a Inspection, &'a str>,
    /// The trust file.
    pub trust: &'a TrustFile,
    /// The record of this package, if the file is usable and has one.
    pub record: Option<&'a TrustRecord>,
    /// The outcome of activation.
    pub activation: Activation,
    /// The package was quarantined this session and nothing changed since.
    pub quarantined: bool,
}

/// The state of a package given its inputs (the table of ADR-0031 §2.3.3).
#[must_use]
pub fn derive(i: &Inputs<'_>) -> LocalState {
    let insp = match i.inspection {
        Ok(x) => x,
        Err(code) => {
            return LocalState::Invalid {
                code: code.to_owned(),
            };
        }
    };
    let Some(rec) = i.record else {
        return LocalState::Found;
    };
    if !matches!(i.trust, TrustFile::Usable(_)) {
        return LocalState::Found;
    }
    if !rec.enabled {
        return LocalState::Disabled;
    }
    if insp.manifest_sha256 != rec.manifest {
        return LocalState::Changed {
            trusted: rec.digest,
        };
    }
    if i.quarantined {
        return LocalState::Quarantined;
    }
    match i.activation {
        // Application scopes are supported (12g): not awaiting anything; the manifest passed
        // MV-9 during inspection. The field stays for the table's shape.
        Activation::NotTried => LocalState::Trusted {
            digest: rec.digest,
            awaiting_app_scopes: false,
        },
        Activation::Verified => LocalState::Active { digest: rec.digest },
        Activation::DigestDiffers => LocalState::Changed {
            trusted: rec.digest,
        },
        Activation::LinkFailed => LocalState::Incompatible,
    }
}

/// One directory of the user's plugin directory, inspected.
#[derive(Debug)]
pub struct Found {
    /// The directory.
    pub dir: PathBuf,
    /// The directory name (the package id when the package is valid, PK-1).
    pub name: String,
    /// The inspection, or the refusal.
    pub inspection: Result<Inspection, PackageError>,
}

/// Inspect every package directory below `root`. Entries whose name starts with `.` (the
/// installer's staging directories) and plain files are skipped; a symlink is a package
/// directory like any other and fails its inspection. Sorted by name.
#[must_use]
pub fn scan(root: &Path) -> Vec<Found> {
    scan_with(root, None)
}

/// [`scan`] with the loaded system scopes data for MV-9 on application packages.
#[must_use]
pub fn scan_with(root: &Path, scopes: Option<&SystemScopes>) -> Vec<Found> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<(String, PathBuf)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if name.starts_with('.') {
                return None;
            }
            let ft = e.file_type().ok()?;
            (ft.is_dir() || ft.is_symlink()).then(|| (name, e.path()))
        })
        .take(MAX_PACKAGES)
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|(name, dir)| Found {
            inspection: inspect_dir_with(&dir, scopes),
            dir,
            name,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::parse_manifest;
    use crate::trust_store::TrustSnapshot;

    fn insp(world: &str) -> Inspection {
        let urls = if world == "site" {
            "[match]\nurls = [\"https://a.example.org/*\"]\n"
        } else {
            "[match]\napps = [\"gedit\"]\n"
        };
        let m = parse_manifest(&format!(
            "manifest-version = 2\n[plugin]\nid = \"example.t\"\nname = \"T\"\nversion = \"1.0.0\"\nauthor = \"Jane\"\nworld = \"{world}\"\nmin-gorca = \"0.12.0\"\n{urls}"
        ))
        .expect("manifest");
        Inspection {
            manifest: m,
            manifest_sha256: [5; 32],
            catalogs: vec![],
        }
    }

    fn rec(manifest: u8, enabled: bool) -> TrustRecord {
        TrustRecord {
            id: "example.t".into(),
            digest: PackageDigest([9; 32]),
            manifest: [manifest; 32],
            enabled,
            consent: vec![],
            trusted_on: String::new(),
        }
    }

    fn usable() -> TrustFile {
        TrustFile::Usable(TrustSnapshot::default())
    }

    /// Every row of the ADR's table, as inputs and the state it names.
    #[test]
    fn the_state_table() {
        use Activation::{DigestDiffers, LinkFailed, NotTried, Verified};
        let site = insp("site");
        let app = insp("app-module");
        let good = rec(5, true);
        let other_manifest = rec(6, true);
        let off = rec(5, false);
        let u = usable();
        let run = |i: Result<&Inspection, &str>,
                   trust: &TrustFile,
                   r: Option<&TrustRecord>,
                   a: Activation,
                   q: bool| {
            derive(&Inputs {
                inspection: i,
                trust,
                record: r,
                activation: a,
                quarantined: q,
            })
            .name()
        };
        // Found: valid package, no usable record (no record, or the file is unusable).
        assert_eq!(run(Ok(&site), &u, None, NotTried, false), "found");
        assert_eq!(
            run(
                Ok(&site),
                &TrustFile::Unusable(crate::trust_store::Unusable::Writable),
                Some(&good),
                Verified,
                false
            ),
            "found",
            "an unusable file turns every package off"
        );
        // Invalid, whatever the record says.
        assert_eq!(
            run(Err("extra-entry"), &u, Some(&good), Verified, false),
            "invalid"
        );
        // Trusted: the manifest matches, nothing verified yet.
        assert_eq!(run(Ok(&site), &u, Some(&good), NotTried, false), "trusted");
        // Active: verified.
        assert_eq!(run(Ok(&site), &u, Some(&good), Verified, false), "active");
        // Disabled: enabled = false, even if everything else matches.
        assert_eq!(run(Ok(&site), &u, Some(&off), Verified, false), "disabled");
        // Changed: the manifest hash differs, or the full digest differs at activation.
        assert_eq!(
            run(Ok(&site), &u, Some(&other_manifest), NotTried, false),
            "changed"
        );
        assert_eq!(
            run(Ok(&site), &u, Some(&other_manifest), Verified, false),
            "changed"
        );
        assert_eq!(
            run(Ok(&site), &u, Some(&good), DigestDiffers, false),
            "changed"
        );
        // Incompatible: the link check failed (not a fault).
        assert_eq!(
            run(Ok(&site), &u, Some(&good), LinkFailed, false),
            "incompatible"
        );
        // Quarantined: sticky while nothing changes.
        assert_eq!(
            run(Ok(&site), &u, Some(&good), Verified, true),
            "quarantined"
        );
        // Changed beats quarantine (new bytes, new decision), Disabled beats everything.
        assert_eq!(
            run(Ok(&site), &u, Some(&other_manifest), Verified, true),
            "changed"
        );
        assert_eq!(run(Ok(&site), &u, Some(&off), Verified, true), "disabled");
        // Record removed: back to Found from any state.
        for a in [NotTried, Verified, DigestDiffers, LinkFailed] {
            assert_eq!(run(Ok(&site), &u, None, a, false), "found");
        }
        // An application plugin is Trusted, awaiting application scopes (SC-6), never refused.
        let st = derive(&Inputs {
            inspection: Ok(&app),
            trust: &u,
            record: Some(&good),
            activation: NotTried,
            quarantined: false,
        });
        assert_eq!(
            st,
            LocalState::Trusted {
                digest: PackageDigest([9; 32]),
                awaiting_app_scopes: false
            }
        );
        assert!(!st.runs());
        assert!(
            LocalState::Active {
                digest: PackageDigest([0; 32])
            }
            .runs()
        );
    }
}
