// SPDX-License-Identifier: GPL-3.0-or-later
//! Links the statically built musl libxkbcommon for the portable release binary.
//!
//! `tools/release/build-portable.sh` compiles libxkbcommon 1.7.0 with musl-gcc against the
//! target XKB data paths (`/usr/share/X11/xkb`) and passes its directory in
//! `GORCA_XKBCOMMON_LIB_DIR`. The portable binary is static-pie with no dynamic loader, so a
//! runtime `dlopen` of the distribution's glibc `libxkbcommon.so.0` cannot work; the crate's
//! `static-xkbcommon` feature calls the linked functions directly instead.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_STATIC_XKBCOMMON").is_none() {
        return;
    }
    println!("cargo:rerun-if-env-changed=GORCA_XKBCOMMON_LIB_DIR");
    let Ok(dir) = std::env::var("GORCA_XKBCOMMON_LIB_DIR") else {
        eprintln!(
            "gorca-input-xkb static-xkbcommon: GORCA_XKBCOMMON_LIB_DIR is not set; \
             build the portable binary with tools/release/build-portable.sh"
        );
        std::process::exit(1);
    };
    println!("cargo:rustc-link-search=native={dir}");
    println!("cargo:rustc-link-lib=static=xkbcommon");
    println!("cargo:rerun-if-changed={dir}/libxkbcommon.a");
}
