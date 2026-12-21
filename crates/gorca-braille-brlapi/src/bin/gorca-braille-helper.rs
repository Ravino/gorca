// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-braille-helper`: host-glibc sidecar process for braille output (ADR-0009 section 3.2).
//!
//! Speaks protocol v1 on stdin/stdout, dlopens `libbrlapi` and `liblouis` at runtime, owns all
//! FFI and reconnects internally. The daemon-side service supervises this process.

#[path = "../helper/mod.rs"]
mod helper;

fn main() {
    let code = helper::server::run();
    std::process::exit(code);
}
