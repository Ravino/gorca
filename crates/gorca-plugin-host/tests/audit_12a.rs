// SPDX-License-Identifier: GPL-3.0-or-later
//! Reviewer audit probes of ADR-0031 slice 12a (package digest, closed layout, manifest v2),
//! kept as regression tests through the public API: MV-1 (no third-party wildcard), MV-6
//! (spoofed names), MV-3 (reasons resolve in the real catalog) and the nesting guard.

use gorca_plugin_host::package::{PackageError, check_reasons, check_third_party, parse_manifest};
use gorca_plugin_host::urlmatch::UrlPattern;

fn man(name: &str, urls: &str) -> String {
    format!(
        "manifest-version = 2\n[plugin]\nid = \"example.hello\"\nname = \"{name}\"\n\
         version = \"1.0.0\"\nauthor = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
         [match]\nurls = [{urls}]\n"
    )
}

/// MV-1: no public-suffix wildcard. `*.` followed by two labels is accepted today even when the
/// two labels are themselves a public suffix (ICANN `co.uk`, `com.ru`; private `github.io`).
#[test]
fn mv1_refuses_multi_label_public_suffix_wildcards() {
    for pat in [
        "https://*.co.uk/*",
        "https://*.com.ru/*",
        "https://*.github.io/*",
        "https://*.blogspot.com/*",
        "https://*.com.au/*",
    ] {
        let p = UrlPattern::parse(pat).expect("parses");
        assert!(
            !p.is_exact_host(),
            "{pat} is a wildcard and must not count as an exact host"
        );
        let m = parse_manifest(&man("Hello", &format!("\"{pat}\""))).expect("manifest");
        assert!(check_third_party(&m).is_err(), "{pat} passes MV-1");
    }
}

/// MV-6: the display name must not start with "gorca" (any case) and must not equal a reserved
/// word. Format (Cf) characters, bidi controls and compatibility forms are spoken as nothing or
/// as the ASCII letter, so they spoof the system today.
#[test]
fn mv6_refuses_spoofed_reserved_names() {
    let mut passed = Vec::new();
    for name in [
        "\u{200B}gorca helper", // zero-width space before
        "g\u{200D}orca helper", // zero-width joiner inside
        "\u{2060}Gorca",        // word joiner
        "\u{202E}acrog",        // RLO: displays as "gorca"
        "\u{FEFF}gorca",        // BOM
        "ｇｏｒｃａ helper",    // fullwidth, NFKC -> gorca
        "System\u{200B}",       // reserved word + ZWSP
        "GNOME\u{00A0}Shell",   // NBSP inside a reserved phrase
        "Screen\u{00AD}reader", // soft hyphen
    ] {
        let Ok(m) = parse_manifest(&man(name, "\"https://hello.example.org/*\"")) else {
            continue; // refused by the parser: fine
        };
        let r = check_third_party(&m);
        if !matches!(r, Err(PackageError::Rule { rule: "MV-6", .. })) {
            passed.push(name);
        }
    }
    assert!(passed.is_empty(), "names that passed MV-6: {passed:?}");
}

/// MV-3: a reason must *resolve* in i18n/en.msg. The validator's ad-hoc key scan accepts a key
/// that the real catalog parser (`gorca_i18n::ext::ExtCatalog::parse`) skips, here a line over
/// the template bound, so the review would show a reason that never resolves.
#[test]
fn mv3_reason_must_resolve_in_the_real_catalog() {
    let text = "manifest-version = 2\n[plugin]\nid = \"example.hello\"\nname = \"Hello\"\n\
         version = \"1.0.0\"\nauthor = \"Jane\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
         [permissions]\ngrants = [\"read-names\"]\n[permissions.reasons]\nread-names = \"why\"\n\
         [match]\nurls = [\"https://hello.example.org/*\"]\n";
    let m = parse_manifest(text).expect("manifest");
    let en = format!("why = {}\n", "x".repeat(2000));
    assert!(
        check_reasons(&m, Some(&en)).is_err(),
        "a reason whose catalog line the i18n parser drops must not satisfy MV-3"
    );
}

/// Parser robustness: a 64 KiB manifest of nested arrays must be refused, not overflow the
/// stack of the thread that parses it (the daemon parses manifests of untrusted local packages
/// in 12b to list them as `Found`). Passes on a default 2 MiB stack (toml_edit's own depth
/// limit); a regression guard. It aborts on a 256 KiB stack in a debug build.
#[test]
fn deeply_nested_manifest_does_not_overflow_the_stack() {
    let depth = 30_000;
    let text = format!(
        "manifest-version = 2\nx = {}{}\n",
        "[".repeat(depth),
        "]".repeat(depth)
    );
    assert!(text.len() < 64 << 10);
    let h = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || parse_manifest(&text).is_err())
        .expect("spawn");
    assert!(h.join().expect("no panic"));
}
