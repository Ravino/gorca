// SPDX-License-Identifier: GPL-3.0-or-later
//! Reviewer r2 probes of the 12a fixes (MV-6 key, nesting guard).

use gorca_plugin_host::package::{PackageError, check_third_party, parse_manifest};
use gorca_plugin_host::text::spoof_key;

fn man(name: &str, author: &str) -> String {
    format!(
        "manifest-version = 2\n[plugin]\nid = \"example.hello\"\nname = \"{name}\"\n\
         version = \"1.0.0\"\nauthor = \"{author}\"\nworld = \"site\"\nmin-gorca = \"0.12.0\"\n\
         [match]\nurls = [\"https://hello.example.org/*\"]\n"
    )
}

fn mv6(name: &str, author: &str) -> bool {
    match parse_manifest(&man(name, author)) {
        Err(_) => true,
        Ok(m) => matches!(
            check_third_party(&m),
            Err(PackageError::Rule { rule: "MV-6", .. })
        ),
    }
}

/// The user hears Russian cues: a Russian reserved word or a Cyrillic spelling of "gorca" is
/// spoken like the system's own words.
#[test]
fn mv6_refuses_russian_reserved_words_and_transliterations() {
    let mut passed = Vec::new();
    for n in [
        "Система",
        "Пароль",
        "Ошибка",
        "Уведомления",
        "Горка помощник",
        "Горца",
    ] {
        if !mv6(n, "Jane") {
            passed.push(n);
        }
    }
    assert!(passed.is_empty(), "passed MV-6: {passed:?}");
}

/// Real surnames pass as `author` (whole-word rule); the name keeps the prefix rule.
#[test]
fn mv6_real_surnames_pass_as_authors() {
    for a in ["Lukas Gorcakov", "Gorcakova Jana", "Jane"] {
        assert!(!mv6("Helpdesk", a), "author {a}");
    }
    for (n, a) in [("Systems Monitor", "Jane"), ("Shellfish Market", "Jane")] {
        assert!(!mv6(n, a), "{n}");
    }
    assert!(
        mv6("Go RCA Tools", "Jane"),
        "the name keeps the prefix rule"
    );
    assert!(
        mv6("Helpdesk", "Gorca"),
        "a bare reserved author is refused"
    );
    println!("key(system)={}", spoof_key("system"));
}

/// The same hidden nest at 30 000 levels is still refused without a stack overflow on a
/// default 2 MiB thread: toml_edit 0.25's own limit (80, feature `unbounded` off) holds.
#[test]
fn hidden_nest_is_bounded_by_toml_edit_on_a_default_stack() {
    let text = format!(
        "manifest-version = 2\nx = [\"\"\"a\"\"\"\", {}{}]\n",
        "[".repeat(30_000),
        "]".repeat(30_000)
    );
    let h = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || parse_manifest(&text).is_err())
        .expect("spawn");
    assert!(h.join().expect("no overflow"));
}
