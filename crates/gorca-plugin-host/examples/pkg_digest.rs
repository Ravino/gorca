// SPDX-License-Identifier: GPL-3.0-or-later
//! Print the package digest (ADR-0031 PD-1) of each directory given: `<hex>  <dir>`.
//!
//! The one digest function behind `plugins/pins.txt`: `tools/build-plugins.sh` runs it on
//! `plugins/dist/<id>/`. The `gorca plugin digest` command (slice 12c) replaces this example.

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut ok = true;
    let mut any = false;
    for arg in std::env::args_os().skip(1) {
        any = true;
        match gorca_plugin_host::package::digest_dir(Path::new(&arg)) {
            Ok(d) => println!("{}  {}", d.to_hex(), Path::new(&arg).display()),
            Err(e) => {
                eprintln!("{}: {e}", Path::new(&arg).display());
                ok = false;
            }
        }
    }
    if !any {
        eprintln!("usage: pkg_digest DIR...");
        return ExitCode::from(2);
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
