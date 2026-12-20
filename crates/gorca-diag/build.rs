// SPDX-License-Identifier: GPL-3.0-or-later
//! Stamps the diagnostics crate with the git revision and rustc version, matching the daemon's
//! `GORCA_GIT_REV` stamp so a bundle names the exact build it came from.

use std::process::Command;

fn run(args: &[&str]) -> String {
    let mut it = args.iter();
    let Some(program) = it.next() else {
        return String::new();
    };
    Command::new(program)
        .args(it)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn main() {
    let rev = run(&["git", "rev-parse", "--short", "HEAD"]);
    let rev = if rev.is_empty() {
        "unknown".to_owned()
    } else {
        rev
    };
    println!("cargo:rustc-env=GORCA_DIAG_GIT_REV={rev}");
    let rustc = run(&["rustc", "--version"]);
    let rustc = if rustc.is_empty() {
        "unknown".to_owned()
    } else {
        rustc
    };
    println!("cargo:rustc-env=GORCA_DIAG_RUSTC={rustc}");
    let gitdir = run(&["git", "rev-parse", "--git-dir"]);
    if !gitdir.is_empty() {
        println!("cargo:rerun-if-changed={gitdir}/logs/HEAD");
        println!("cargo:rerun-if-changed={gitdir}/HEAD");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
