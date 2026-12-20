// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca diag` and the daemon-side diagnostics bundle (ADR-0013 section 2.10, M11 S-6).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gorca_diag::manifest::now_unix_secs;
use gorca_diag::{
    BundleInput, CreatedBy, DiagCli, Redactor, collect_versions, default_bundle_path,
    write_bundle_with_redactor,
};

use crate::state::StateLayout;

/// Bundles kept under `$STATE_DIRECTORY/diag`.
pub const KEEP_BUNDLES: usize = 5;
/// Deadline for one bundle on the blocking thread.
pub const BUNDLE_DEADLINE: Duration = Duration::from_secs(10);

pub const DIAG_USAGE: &str = "\
gorca diag [--out PATH] [--no-journal]

Write a local, redacted diagnostics bundle (.tar.zst).
    --out PATH                 destination file (default: $HOME/gorca-diagnostics-<UTC>.tar.zst)
    --no-journal               omit journal/gorca.log
    -h, --help                 print this help
";

fn redactor(home: Option<&Path>) -> Redactor {
    let home_str = home.and_then(|p| p.to_str());
    Redactor::from_system().with_home(home_str)
}

fn versions_from_env(get: &dyn Fn(&str) -> Option<String>) -> gorca_diag::Versions {
    collect_versions(&|k| get(k))
}

/// `gorca diag ...`: write the bundle and return the text to print plus whether it worked.
pub fn run_diag_cli(
    cli: &DiagCli,
    layout: &StateLayout,
    home: Option<&Path>,
    get: &dyn Fn(&str) -> Option<String>,
) -> (String, bool) {
    if cli.help {
        return (DIAG_USAGE.to_owned(), true);
    }
    let Some(state_dir) = layout.state_dir.clone() else {
        return ("gorca: no state directory is known\n".to_owned(), false);
    };
    let Some(config_dir) = layout.config_dir.clone() else {
        return (
            "gorca: no configuration directory is known\n".to_owned(),
            false,
        );
    };
    let out = if let Some(p) = &cli.out {
        p.clone()
    } else {
        let Some(h) = home else {
            return ("gorca: HOME is not set; use --out PATH\n".to_owned(), false);
        };
        default_bundle_path(h, now_unix_secs())
    };
    let input = BundleInput {
        state_dir,
        config_dir,
        out,
        created_by: CreatedBy::Cli,
        journal: !cli.no_journal,
        // Presentation text (say-all, window titles) is opt-in only through the library API;
        // the CLI and the daemon command never bundle it by default (ADR-0013 section 2.10).
        presentation: None,
        counters_toml: None,
        versions: versions_from_env(get),
    };
    match write_bundle_with_redactor(&input, &redactor(home)) {
        Ok(summary) => (format!("{}\n", summary.out.display()), true),
        Err(e) => (format!("gorca: diagnostics bundle failed: {e}\n"), false),
    }
}

/// Write one bundle for the daemon command path (`session.save_diagnostics`) on a blocking
/// thread under [`BUNDLE_DEADLINE`], rotate to [`KEEP_BUNDLES`], and return the bundle path.
#[allow(clippy::too_many_arguments)] // one call site builds the complete BundleInput
pub async fn save_bundle(
    state_dir: PathBuf,
    config_dir: PathBuf,
    home: Option<PathBuf>,
    version_env: BTreeMap<String, String>,
    counters_toml: String,
    journal: bool,
) -> Result<PathBuf, String> {
    let diag_dir = state_dir.join("diag");
    let out = diag_dir.join(gorca_diag::default_bundle_name(now_unix_secs()));
    let job = tokio::task::spawn_blocking(move || {
        let versions = collect_versions(&|k| version_env.get(k).cloned());
        let input = BundleInput {
            state_dir,
            config_dir,
            out,
            created_by: CreatedBy::Command,
            journal,
            // Never include presentation text by default (MF-1): say-all text and window
            // titles must not leave the process unless a future explicit opt-in asks for it.
            presentation: None,
            counters_toml: Some(&counters_toml),
            versions,
        };
        write_bundle_with_redactor(&input, &redactor(home.as_deref())).map(|s| s.out)
    });
    match tokio::time::timeout(BUNDLE_DEADLINE, job).await {
        Ok(Ok(Ok(path))) => {
            rotate_bundles(&diag_dir);
            Ok(path)
        }
        Ok(Ok(Err(e))) => Err(e.to_string()),
        Ok(Err(e)) => Err(format!("bundle task failed: {e}")),
        Err(_) => Err(format!("bundle did not finish within {BUNDLE_DEADLINE:?}")),
    }
}

/// Keep the newest [`KEEP_BUNDLES`] `gorca-diagnostics-*.tar.zst` files in `dir`.
pub fn rotate_bundles(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            (meta.is_file() && name.starts_with("gorca-diagnostics-") && name.ends_with(".tar.zst"))
                .then_some(name)
        })
        .collect();
    names.sort();
    if names.len() <= KEEP_BUNDLES {
        return;
    }
    for name in &names[..names.len() - KEEP_BUNDLES] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_keeps_the_newest_five_bundles() {
        let dir = std::env::temp_dir().join(format!("gorca-diag-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(
                dir.join(format!("gorca-diagnostics-2026010{i}T000000Z.tar.zst")),
                b"x",
            )
            .unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
        rotate_bundles(&dir);
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names.len(), 6);
        assert!(names.contains(&"notes.txt".to_owned()));
        assert!(names.contains(&"gorca-diagnostics-20260103T000000Z.tar.zst".to_owned()));
        assert!(!names.contains(&"gorca-diagnostics-20260102T000000Z.tar.zst".to_owned()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_writes_a_bundle_to_an_explicit_out_path() {
        let root = std::env::temp_dir().join(format!("gorca-diag-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let state = root.join("state");
        let config = root.join("config");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let layout = StateLayout {
            state_dir: Some(state),
            config_dir: Some(config),
            cache_dir: None,
        };
        let out = root.join("bundle.tar.zst");
        let cli = DiagCli {
            out: Some(out.clone()),
            no_journal: true,
            help: false,
        };
        let env = |k: &str| match k {
            "XDG_SESSION_TYPE" => Some("wayland".to_owned()),
            _ => None,
        };
        let (text, ok) = run_diag_cli(&cli, &layout, Some(&root), &env);
        assert!(ok, "{text}");
        assert!(text.contains(&out.display().to_string()), "{text}");
        let meta = std::fs::metadata(&out).unwrap();
        assert!(meta.len() > 0);
        // Help prints usage and writes nothing.
        let help = DiagCli { help: true, ..cli };
        let (text, ok) = run_diag_cli(&help, &layout, Some(&root), &env);
        assert!(ok && text.contains("gorca diag"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
