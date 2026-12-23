// SPDX-License-Identifier: GPL-3.0-or-later
//! Rule 18: SIMD and `target_feature` containment (ADR-0027 CD-1/CD-9, ADR-0038 section 2.5).
//!
//! - `std::arch` / `core::arch` imports, `#[target_feature(...)]` attributes and the runtime
//!   detection macros may appear only in `gorca-cpu/src/arch/` (the crate's one `unsafe`
//!   module tree) or `gorca-input-xkb` (its pre-existing use), plus the `kernel_impl!` macro
//!   definition in `gorca-cpu/src/registry.rs`, which generates the one legal attribute.
//! - Build configuration must never bake in a CPU: `target-cpu=native` and
//!   `target-feature=+avx` are rejected in `.cargo/config.toml`, the root `Cargo.toml`, the
//!   GitHub workflows, the release scripts and Debian packaging rules.
//!
//! Scope: non-comment lines of non-test sources under `crates/*/src` and `extensions/*/src`;
//! test modules (from the first `#[cfg(test)]` line) are skipped for the Rust scan. Comments
//! are skipped in both scans so documentation may name the forbidden tokens.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const ALLOWED_SRC: &[&str] = &[
    "crates/gorca-cpu/src/arch/",
    "crates/gorca-input-xkb/src/",
    "crates/gorca-cpu/src/registry.rs",
];

const FORBIDDEN_TOKENS: &[(&str, &str)] = &[
    ("std::arch", "std::arch"),
    ("core::arch", "core::arch"),
    ("#[target_feature", "#[target_feature]"),
    ("is_x86_feature_detected!", "is_x86_feature_detected!"),
    (
        "is_aarch64_feature_detected!",
        "is_aarch64_feature_detected!",
    ),
];

/// A violation in one file.
#[derive(Debug, Eq, PartialEq)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    pub what: String,
}

fn exempt(rel: &str) -> bool {
    ALLOWED_SRC.iter().any(|p| rel.starts_with(p) || rel == *p)
}

/// Scan one Rust source. `rel` is repository-relative.
#[must_use]
pub fn scan_rust(rel: &str, source: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    if exempt(rel) {
        return hits;
    }
    for (i, raw) in source.lines().enumerate() {
        let t = raw.trim_start();
        if t.starts_with("#[cfg(test)]") {
            break;
        }
        if t.starts_with("//") {
            continue;
        }
        // Ignore a trailing line comment so a code line followed by a note is still checked,
        // but the note itself is not.
        let code = raw.split("//").next().unwrap_or(raw);
        for (needle, what) in FORBIDDEN_TOKENS {
            if code.contains(needle) {
                hits.push(Hit {
                    file: rel.to_owned(),
                    line: i + 1,
                    what: (*what).to_owned(),
                });
            }
        }
    }
    hits
}

const FORBIDDEN_BUILD: &[&str] = &["target-cpu=native", "target-feature=+avx"];

/// Scan one build/configuration file for a native-CPU setting. `rel` is repository-relative.
#[must_use]
pub fn scan_build_file(rel: &str, text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let t = raw.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let code = raw.split('#').next().unwrap_or(raw);
        for needle in FORBIDDEN_BUILD {
            if code.contains(needle) {
                hits.push(Hit {
                    file: rel.to_owned(),
                    line: i + 1,
                    what: (*needle).to_owned(),
                });
            }
        }
    }
    hits
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            rust_files(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
    Ok(())
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn build_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for relpath in [".cargo/config.toml", "Cargo.toml"] {
        let p = root.join(relpath);
        if p.is_file() {
            out.push(p);
        }
    }
    for dir in [".github/workflows", "tools/release"] {
        let d = root.join(dir);
        if !d.is_dir() {
            continue;
        }
        for e in std::fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_file()
                && p.extension()
                    .is_some_and(|x| matches!(x.to_str(), Some("yml" | "yaml" | "sh" | "toml")))
            {
                out.push(p);
            }
        }
    }
    let deb = root.join("debian");
    if deb.is_dir() {
        let mut stack = vec![deb];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d)? {
                let p = e?.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Scan the workspace under `root`.
pub fn scan_workspace(root: &Path) -> Result<Vec<Hit>> {
    let mut hits = Vec::new();
    for group in ["crates", "extensions"] {
        let dir = root.join(group);
        if !dir.is_dir() {
            continue;
        }
        for krate in std::fs::read_dir(&dir)? {
            let src = krate?.path().join("src");
            if !src.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            rust_files(&src, &mut files)?;
            for f in files {
                let r = rel(root, &f);
                if exempt(&r) {
                    continue;
                }
                let text = std::fs::read_to_string(&f)
                    .with_context(|| format!("reading {}", f.display()))?;
                hits.extend(scan_rust(&r, &text));
            }
        }
    }
    for f in build_files(root)? {
        let r = rel(root, &f);
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        hits.extend(scan_build_file(&r, &text));
    }
    Ok(hits)
}

/// Run rule 18 over the repository this crate lives in. `true` when clean.
pub fn run() -> Result<bool> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let hits = scan_workspace(&root)?;
    if hits.is_empty() {
        println!(
            "architecture rule: ok (std::arch/target_feature only in gorca-cpu/src/arch/ and \
             gorca-input-xkb; no target-cpu=native build settings)"
        );
        return Ok(true);
    }
    for h in &hits {
        eprintln!(
            "rule 18: {}:{} uses `{}` outside the allow-list",
            h.file, h.line, h.what
        );
    }
    eprintln!("{} architecture rule violation(s)", hits.len());
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_use_outside_the_allowlist_is_flagged() {
        let src = "use core::arch::x86_64::_mm256_add_ps;\n\
                   #[target_feature(enable = \"avx2\")]\n\
                   unsafe fn f() {}\n\
                   // std::arch in a comment is fine\n\
                   fn g() { if std::arch::is_x86_feature_detected!(\"avx2\") {} }\n";
        let hits = scan_rust("crates/gorca-vector/src/lib.rs", src);
        let whats: Vec<&str> = hits.iter().map(|h| h.what.as_str()).collect();
        assert!(whats.contains(&"core::arch"), "{hits:?}");
        assert!(whats.contains(&"#[target_feature]"), "{hits:?}");
        assert!(whats.contains(&"is_x86_feature_detected!"), "{hits:?}");
    }

    #[test]
    fn allowlisted_modules_and_test_modules_are_clean() {
        let src = "use core::arch::x86_64::_mm256_add_ps;\n#[target_feature(enable = \"avx2\")]\nfn f() {}\n";
        assert!(scan_rust("crates/gorca-cpu/src/arch/f32_dot_x86.rs", src).is_empty());
        assert!(scan_rust("crates/gorca-input-xkb/src/lib.rs", src).is_empty());
        let test_only =
            "fn a() {}\n#[cfg(test)]\nmod tests { use core::arch::x86_64::_mm256_add_ps; }\n";
        assert!(scan_rust("crates/gorca-vector/src/lib.rs", test_only).is_empty());
    }

    #[test]
    fn native_cpu_build_settings_are_flagged() {
        let hits = scan_build_file(
            ".github/workflows/ci.yml",
            "# target-cpu=native in a comment\n\
             RUSTFLAGS: -C target-cpu=native\n\
             cargo build --config 'build.rustflags=[\"-C\", \"target-cpu=native\"]'\n",
        );
        assert!(
            hits.iter()
                .any(|h| h.line == 2 && h.what == "target-cpu=native")
        );
        assert!(hits.iter().any(|h| h.line == 3));
        assert!(scan_build_file("Cargo.toml", "[profile.release]\ncodegen-units = 1\n").is_empty());
    }

    #[test]
    fn the_real_workspace_obeys_the_rule() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let hits = scan_workspace(&root).unwrap();
        assert!(hits.is_empty(), "{hits:?}");
    }
}
