// SPDX-License-Identifier: GPL-3.0-or-later
//! Schema v1..v6 -> v7 migration, save upgrade reporting and corrupt-file recovery (ADR-0013
//! section 2.8, ADR-0002 X-5, ADR-0034/ADR-0035 CF-8, fixture matrix H4).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use gorca_config::{Overlay, Presets, RestartReport, SCHEMA, SaveError, load, save};

const V1: &str = include_str!("fixtures/v1-full.toml");
const V2: &str = include_str!("fixtures/v2.toml");
const V3: &str = include_str!("fixtures/v3.toml");
const V4: &str = include_str!("fixtures/v4.toml");
const V5: &str = include_str!("fixtures/v5.toml");
const V6: &str = include_str!("fixtures/v6.toml");
const V7: &str = include_str!("fixtures/v7.toml");
const V8: &str = include_str!("fixtures/v8.toml");
const FUTURE: &str = include_str!("fixtures/future.toml");
const SCHEMA_ZERO: &str = include_str!("fixtures/schema-zero.toml");
const BROKEN: &str = include_str!("fixtures/broken.toml");

#[test]
fn v1_migrates_in_memory_and_keeps_comments_unknown_and_obsolete_keys() {
    assert_eq!(SCHEMA, 14);
    let l = load(Some(V1), &Presets::builtin());
    assert!(l.file_ok);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 61);
    assert_eq!(l.settings.speech.pitch, 42);
    assert!(!l.settings.report.clickable);
    assert_eq!(l.settings.report.restart, RestartReport::Once);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("future_unknown_key"))
    );
}

#[test]
fn v1_save_upgrades_to_v7_keeping_comments_and_unknown_keys() {
    let out = save(V1, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(1));
    assert!(
        out.text.starts_with("# A settings file from schema 1"),
        "{}",
        out.text
    );
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("rate = 61 # trailing comment"));
    assert!(out.text.contains("future_unknown_key = \"kept\""));
    assert!(out.text.contains("[old_section]\nkept = 1"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 61);
}

#[test]
fn v2_migrates_to_v7_and_keeps_comments() {
    let l = load(Some(V2), &Presets::builtin());
    assert!(l.diags.is_empty(), "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.report.restart, RestartReport::Always);
    assert!(!l.settings.report.safe_mode);
    assert!(!l.settings.report.diagnostics);
    let out = save(V2, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(2));
    assert!(
        out.text
            .contains("# a schema 2 file: the migration only stamps the schema")
    );
    assert!(out.text.contains("schema = 14"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.settings.report.restart, RestartReport::Always);
    assert!(l.diags.is_empty(), "{:?}", l.diags);
}

#[test]
fn v3_migrates_to_v7_and_keeps_comments_unknowns_and_empty_extensions() {
    let l = load(Some(V3), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 55);
    assert_eq!(l.settings.sounds.mode, gorca_config::SoundMode::Both);
    assert!(l.settings.extensions.disabled.is_empty());
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("unknown_section"))
    );
    let out = save(V3, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(3));
    assert!(out.text.contains("# keep the rate comment"));
    assert!(out.text.contains("rate = 55 # trailing"));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("[unknown_section]\nkept = \"yes\""));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.settings.speech.rate, 55);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("unknown_section"))
    );
}

#[test]
fn v4_migrates_to_v7_with_the_new_defaults_and_keeps_extensions_disabled() {
    let l = load(Some(V4), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 55);
    assert_eq!(l.settings.extensions.disabled, ["demo"]);
    // New schema-5 keys keep their defaults on migration.
    assert!(l.settings.report.chooser_status);
    assert!(l.settings.report.chooser_timeout);
    assert!(l.settings.report.find_wrap);
    assert!(l.settings.report.find_count);
    assert!(l.settings.report.review_follows);
    assert!(l.settings.report.review_marks);
    assert!(l.settings.review.focus_follows);
    assert!(l.settings.review.caret_follows);
    assert!(l.settings.review.simple);
    assert!(!l.settings.review.mouse_follows);
    assert_eq!(
        l.settings.browse.selection_model,
        gorca_config::SelectionModel::Virtual
    );
    let out = save(V4, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(4));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("# keep the rate comment"));
    assert!(out.text.contains("disabled = [\"demo\"]"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.settings.extensions.disabled, ["demo"]);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("unknown_section"))
    );
}

#[test]
fn v5_migrates_to_v7_keeping_the_new_keys_and_default_denylist() {
    let l = load(Some(V5), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 55);
    assert_eq!(l.settings.extensions.disabled, ["demo"]);
    assert!(!l.settings.report.chooser_status);
    assert!(!l.settings.report.chooser_timeout);
    assert!(!l.settings.report.find_wrap);
    assert!(!l.settings.report.find_count);
    assert!(!l.settings.report.review_follows);
    assert!(!l.settings.report.review_marks);
    assert!(l.settings.review.focus_follows);
    assert!(!l.settings.review.caret_follows);
    assert!(!l.settings.review.simple);
    assert!(l.settings.review.mouse_follows);
    assert_eq!(
        l.settings.browse.selection_model,
        gorca_config::SelectionModel::Native
    );
    assert_eq!(
        l.settings.security.sensitive_apps,
        gorca_config::Settings::default().security.sensitive_apps
    );
    let out = save(V5, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(5));
    assert!(out.text.contains("# keep the rate comment"));
    assert!(out.text.contains("chooser_status = false"));
    assert!(out.text.contains("selection_model = \"native\""));
    assert!(out.text.contains("schema = 14"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.settings, load(Some(V5), &Presets::builtin()).settings);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("unknown_section"))
    );
}

#[test]
fn v6_upgrades_to_v7_with_the_addon_notice_defaults() {
    let l = load(Some(V6), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(
        l.settings.security.sensitive_apps,
        ["custom-vault*", "my-pinentry"]
    );
    assert_eq!(l.settings.speech.rate, 55);
    assert!(l.settings.report.addon_found);
    assert!(l.settings.report.addon_changed);
    assert!(l.settings.report.addon_incompatible);
    assert!(l.file_ok && l.diags.is_empty(), "{:?}", l.diags);
    let out = save(V6, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(6));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("# user-edited denylist"));
    assert!(
        out.text
            .contains("sensitive_apps = [\"custom-vault*\", \"my-pinentry\"]")
    );
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(
        l.settings.security.sensitive_apps,
        ["custom-vault*", "my-pinentry"]
    );
}

#[test]
fn v7_migrates_to_v9_preserving_comments_and_keeps_the_denylist() {
    let l = load(Some(V7), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(
        l.settings.security.sensitive_apps,
        ["custom-vault*", "my-pinentry"]
    );
    assert_eq!(l.settings.speech.rate, 55);
    // Schema 8 keys keep their defaults on migration.
    assert!(l.settings.braille.enabled);
    assert_eq!(
        l.settings.braille.cursor,
        gorca_braille::CursorStyle::Dots78
    );
    assert_eq!(
        l.settings.braille.verbosity,
        gorca_braille::BrailleVerbosity::Brief
    );
    assert!(l.settings.report.braille);
    assert!(l.file_ok && l.diags.is_empty(), "{:?}", l.diags);
    let out = save(V7, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(7));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("# user-edited denylist"));
    assert!(out.text.contains("# a schema 7 file"));
    assert!(
        out.text
            .contains("sensitive_apps = [\"custom-vault*\", \"my-pinentry\"]")
    );
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(
        l.settings.security.sensitive_apps,
        ["custom-vault*", "my-pinentry"]
    );
}

#[test]
fn v8_migrates_to_v9_preserving_comments_unknowns_and_defaults() {
    let l = load(Some(V8), &Presets::builtin());
    assert!(l.file_ok);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 55);
    assert!(!l.settings.braille.enabled);
    assert_eq!(l.settings.braille.cursor, gorca_braille::CursorStyle::Blink);
    assert_eq!(
        l.settings.security.sensitive_apps,
        ["custom-vault*", "my-pinentry"]
    );
    // Schema 9 keys keep their defaults on migration.
    assert!(!l.settings.sources.accesskit);
    assert_eq!(l.settings.sources.accesskit_socket, "");
    assert_eq!(
        l.settings.sources.prefer,
        gorca_config::SourcePreference::Atspi
    );
    let out = save(V8, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(8));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains(
        "# a schema 8 file: braille settings and comments survive the schema 9 migration"
    ));
    assert!(out.text.contains("rate = 55 # trailing comment"));
    assert!(out.text.contains("# user-edited denylist"));
    assert!(
        out.text
            .contains("sensitive_apps = [\"custom-vault*\", \"my-pinentry\"]")
    );
    let l = load(Some(&out.text), &Presets::builtin());
    assert!(l.file_ok && l.diags.is_empty(), "{:?}", l.diags);
    assert!(!l.settings.sources.accesskit);
}

#[test]
fn sources_keys_load_validate_and_mark_restart() {
    let l = load(
        Some(
            "schema = 9\n[sources]\naccesskit = true\naccesskit_socket = \"/run/user/1000/gorca/ak.sock\"\nprefer = \"accesskit\"\n",
        ),
        &Presets::builtin(),
    );
    assert!(l.diags.is_empty(), "{:?}", l.diags);
    assert!(l.settings.sources.accesskit);
    assert_eq!(
        l.settings.sources.accesskit_socket,
        "/run/user/1000/gorca/ak.sock"
    );
    assert_eq!(
        l.settings.sources.prefer,
        gorca_config::SourcePreference::AccessKit
    );
    for key in [
        "sources.accesskit",
        "sources.accesskit_socket",
        "sources.prefer",
    ] {
        let id = gorca_config::KeyId::parse(key).expect(key);
        let def = id.def();
        assert_eq!(def.scope, gorca_config::KeyScope::Base, "{key}");
        assert!(!def.vendor && def.privacy, "{key}");
        assert_eq!(def.apply, gorca_config::Apply::Restart, "{key}");
        assert_eq!(def.since, 9, "{key}");
    }
    let bad = "schema = 9\n[sources]\naccesskit = true\naccesskit_socket = \"relative.sock\"\nprefer = \"bogus\"\n";
    let l = load(Some(bad), &Presets::builtin());
    assert!(l.settings.sources.accesskit);
    assert_eq!(l.settings.sources.accesskit_socket, "");
    assert_eq!(
        l.settings.sources.prefer,
        gorca_config::SourcePreference::Atspi
    );
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("sources.accesskit_socket")),
        "{:?}",
        l.diags
    );
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("sources.prefer")),
        "{:?}",
        l.diags
    );
    let long = format!(
        "schema = 9\n[sources]\naccesskit_socket = \"/{}\"\n",
        "x".repeat(108)
    );
    let l = load(Some(&long), &Presets::builtin());
    assert_eq!(l.settings.sources.accesskit_socket, "");
    assert!(l.diags.iter().any(|d| d.to_string().contains("107")));
}

#[test]
fn future_schema_honours_known_keys_and_refuses_save() {
    let l = load(Some(FUTURE), &Presets::builtin());
    assert!(l.newer_schema);
    assert_eq!(l.settings.speech.rate, 70);
    assert_eq!(l.diags.len(), 1, "{:?}", l.diags);
    assert_eq!(
        save(FUTURE, &Overlay::default()),
        Err(SaveError::NewerSchema(99))
    );
}

#[test]
fn corrupt_oversize_and_bad_schema_files_degrade_to_defaults() {
    let l = load(Some(BROKEN), &Presets::builtin());
    assert!(!l.file_ok);
    assert_eq!(l.settings, gorca_config::Settings::default());
    let l = load(Some(SCHEMA_ZERO), &Presets::builtin());
    assert!(!l.diags.is_empty());
    assert_eq!(l.settings.speech.rate, 70);
    let big = "x".repeat(gorca_config::MAX_FILE_BYTES + 1);
    let l = load(Some(&big), &Presets::builtin());
    assert!(!l.file_ok);
    for junk in [
        "\u{0}\u{1}\u{2}",
        "[speech]\r\nrate = 60\r\n",
        "schema = -1\n",
    ] {
        let l = load(Some(junk), &Presets::builtin());
        assert!(l.settings.speech.rate <= 100);
    }
}

#[test]
fn report_keys_round_trip_through_overlay() {
    let o = Overlay {
        restart: Some(RestartReport::Off),
        safe_mode: Some(false),
        diagnostics: Some(false),
        ..Overlay::default()
    };
    let out = save("schema = 2\n", &o).expect("save").text;
    let l = load(Some(&out), &Presets::builtin());
    assert_eq!(l.settings.report.restart, RestartReport::Off);
    assert!(!l.settings.report.safe_mode);
    assert!(!l.settings.report.diagnostics);
}

#[test]
fn schema9_migrates_to_schema10_stamp_only_preserving_comments_and_unknowns() {
    const V9: &str = include_str!("fixtures/schema9.toml");
    let l = load(Some(V9), &Presets::builtin());
    assert!(l.file_ok, "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 57);
    assert!(l.settings.sources.accesskit);
    assert!(l.settings.experimental.representation);
    // Keys absent from the schema-9 file take the schema-13 defaults.
    assert!(l.settings.experimental.related);
    assert!(l.settings.experimental.map_surface);
    assert!(l.settings.experimental.semantic_graph);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("keep_me") || d.to_string().contains("unknown")),
        "{:?}",
        l.diags
    );
    let out = save(V9, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(9));
    assert!(
        out.text.contains(
            "# a schema 9 file: comments and unknown keys survive the schema 10 migration"
        )
    );
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("rate = 57 # trailing comment"));
    assert!(out.text.contains("[keep_me]\nunknown_key = \"kept\""));
    assert!(out.text.contains("[experimental]\nrepresentation = true"));
}

#[test]
fn schema10_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns() {
    const V10: &str = include_str!("fixtures/schema10.toml");
    let l = load(Some(V10), &Presets::builtin());
    assert!(l.file_ok, "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 58);
    assert!(l.settings.experimental.representation);
    // Absent schema-11 keys take the schema-13 defaults.
    assert!(l.settings.experimental.semantic_graph);
    assert!(l.settings.experimental.semantic_alternative);
    let out = save(V10, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(10));
    assert!(
        out.text.contains(
            "# a schema 10 file: comments and unknown keys survive the schema 12 migration"
        )
    );
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("rate = 58 # trailing comment"));
    assert!(out.text.contains("[keep_me]\nunknown_key = \"kept\""));
    assert!(out.text.contains("[experimental]\nrepresentation = true"));
}

#[test]
fn schema11_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns() {
    const V11: &str = include_str!("fixtures/schema11.toml");
    let l = load(Some(V11), &Presets::builtin());
    assert!(l.file_ok, "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 59);
    assert!(l.settings.experimental.semantic_graph);
    // Absent schema-12 keys take the schema-13 defaults; learned_weights stays off.
    assert!(l.settings.experimental.experience);
    assert!(l.settings.experimental.experience_heuristics);
    assert!(l.settings.experimental.experience_model);
    assert!(l.settings.experimental.experience_map);
    assert!(!l.settings.experimental.learned_weights);
    let out = save(V11, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(11));
    assert!(
        out.text.contains(
            "# a schema 11 file: comments and unknown keys survive the schema 12 migration"
        )
    );
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("rate = 59 # trailing comment"));
    assert!(out.text.contains("[keep_me]\nunknown_key = \"kept\""));
    assert!(out.text.contains("[experimental]\nsemantic_graph = true"));
}

#[test]
fn schema13_flags_default_on_and_effective_rules_hold() {
    let l = load(Some("schema = 13\n"), &Presets::builtin());
    assert!(l.file_ok, "{:?}", l.diags);
    assert!(l.diags.is_empty(), "{:?}", l.diags);
    let e = &l.settings.experimental;
    assert!(
        e.representation
            && e.related
            && e.summaries
            && e.map_surface
            && e.semantic_graph
            && e.semantic_alternative
            && e.experience
            && e.experience_heuristics
            && e.experience_model
            && e.experience_map
    );
    assert!(!e.learned_weights, "no qualified pack is bundled");
    assert!(e.related_effective());
    assert!(e.summaries_effective());
    assert!(e.semantic_graph_effective());
    assert!(e.related_v2_effective());
    assert!(e.semantic_alternative_effective());
    assert!(e.map_surface_effective());
    assert!(e.experience_effective());
    assert!(e.experience_heuristics_effective());
    assert!(e.experience_model_effective());
    assert!(e.experience_map_effective());
    assert!(!e.learned_weights_effective(true));
    // Explicit kill-switches still turn each layer off.
    let off = load(
        Some(
            "schema = 13\n[experimental]\nrepresentation = false\nrelated = false\nsummaries = false\nmap_surface = false\nsemantic_graph = false\nsemantic_alternative = false\nexperience = false\nexperience_heuristics = false\nexperience_model = false\nexperience_map = false\nlearned_weights = false\n",
        ),
        &Presets::builtin(),
    );
    assert!(off.diags.is_empty(), "{:?}", off.diags);
    let e = &off.settings.experimental;
    assert!(
        !e.representation
            && !e.related
            && !e.summaries
            && !e.map_surface
            && !e.semantic_graph
            && !e.semantic_alternative
            && !e.experience
            && !e.experience_heuristics
            && !e.experience_model
            && !e.experience_map
            && !e.learned_weights
    );
    assert!(!e.related_effective());
    assert!(!e.summaries_effective());
    assert!(!e.map_surface_effective());
    assert!(!e.experience_effective());
    assert!(!e.experience_heuristics_effective());
    assert!(!e.experience_model_effective());
    assert!(!e.experience_map_effective());
    assert!(!e.learned_weights_effective(true));
    let mut all = e.clone();
    all.representation = true;
    all.semantic_graph = true;
    all.map_surface = true;
    all.related = true;
    all.summaries = true;
    all.experience = true;
    all.experience_heuristics = true;
    all.experience_model = true;
    all.experience_map = true;
    all.learned_weights = true;
    assert!(all.summaries_effective());
    assert!(all.map_surface_effective());
    assert!(all.experience_effective());
    assert!(all.experience_heuristics_effective());
    assert!(all.experience_model_effective());
    assert!(all.experience_map_effective());
    assert!(all.learned_weights_effective(true));
    assert!(!all.learned_weights_effective(false));
    // Children stay off without the experience master.
    let mut no_master = all.clone();
    no_master.experience = false;
    assert!(!no_master.experience_effective());
    assert!(!no_master.experience_heuristics_effective());
    assert!(!no_master.experience_model_effective());
    assert!(!no_master.experience_map_effective());
    // Safe mode forces everything off while leaving the file model intact for the caller.
    let safe = all.safe_off();
    assert!(!safe.representation && !safe.experience && !safe.learned_weights);
    assert!(!safe.experience_heuristics_effective());
    assert!(all.experience);
}

#[test]
fn schema12_warnings_cover_experience_children_map_and_learned_weights() {
    let l = load(
        Some(
            "schema = 12\n[experimental]\nrepresentation = false\nexperience = false\nmap_surface = true\nexperience_heuristics = true\nexperience_model = true\nexperience_map = true\nlearned_weights = true\nsemantic_graph = false\n",
        ),
        &Presets::builtin(),
    );
    assert!(l.file_ok, "{:?}", l.diags);
    assert!(!l.settings.experimental.experience_heuristics_effective());
    assert!(!l.settings.experimental.experience_model_effective());
    assert!(!l.settings.experimental.experience_map_effective());
    assert!(!l.settings.experimental.map_surface_effective());
    assert!(!l.settings.experimental.learned_weights_effective(true));
    for (key, needs) in [
        ("experience_heuristics", "experience"),
        ("experience_model", "experience"),
        ("experience_map", "experience"),
        ("map_surface", "representation"),
        ("learned_weights", "semantic_graph"),
    ] {
        assert!(
            l.diags.iter().any(|d| matches!(
                &d.msg,
                gorca_config::DiagMsg::ExperimentalDependency { key: k, needs: n }
                    if *k == key && *n == needs
            )),
            "missing warning {key} -> {needs}: {:?}",
            l.diags
        );
    }
    assert!(l.diags.iter().any(|d| matches!(
        &d.msg,
        gorca_config::DiagMsg::ExperimentalNoVerifiedPack {
            key: "learned_weights"
        }
    )));
    // Map surface with representation on but semantic graph off names semantic_graph.
    let l = load(
        Some(
            "schema = 13\n[experimental]\nrepresentation = true\nsemantic_graph = true\nmap_surface = true\nexperience = true\nexperience_heuristics = true\n",
        ),
        &Presets::builtin(),
    );
    assert!(l.settings.experimental.map_surface_effective());
    assert!(l.settings.experimental.experience_heuristics_effective());
    assert!(
        !l.diags
            .iter()
            .any(|d| matches!(&d.msg, gorca_config::DiagMsg::ExperimentalDependency { .. }))
    );
    for key in [
        "experience",
        "experience_heuristics",
        "experience_model",
        "experience_map",
        "learned_weights",
    ] {
        let id = gorca_config::KeyId::parse(&format!("experimental.{key}")).expect(key);
        let def = id.def();
        assert_eq!(def.scope, gorca_config::KeyScope::Base, "{key}");
        assert!(!def.vendor && def.privacy, "{key}");
        assert_eq!(def.apply, gorca_config::Apply::Restart, "{key}");
        assert_eq!(def.since, 12, "{key}");
    }
}

#[test]
fn semantic_flags_daemon_notice_at_startup_succeed_and_warn_dependencies() {
    let l = load(
        Some(
            "schema = 11\n[experimental]\nrepresentation = false\nsemantic_graph = true\nsemantic_alternative = true\n",
        ),
        &Presets::builtin(),
    );
    assert!(l.file_ok);
    assert!(l.settings.experimental.semantic_graph);
    assert!(l.settings.experimental.semantic_alternative);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("semantic_graph")),
        "{:?}",
        l.diags
    );
    assert!(
        l.diags.iter().any(|d| matches!(
            &d.msg,
            gorca_config::DiagMsg::ExperimentalDependency {
                key: "semantic_graph",
                needs: "representation"
            }
        )),
        "{:?}",
        l.diags
    );
    // With the graph on but representation off, the alternative names the actual missing
    // dependency instead of claiming semantic_graph is off.
    assert!(
        l.diags.iter().any(|d| matches!(
            &d.msg,
            gorca_config::DiagMsg::ExperimentalDependency {
                key: "semantic_alternative",
                needs: "representation"
            }
        )),
        "{:?}",
        l.diags
    );
    // Without semantic_graph, the alternative warns about the graph even when representation is
    // on; no content runtime may be enabled by the reserved key alone.
    let alt_only = load(
        Some(
            "schema = 11\n[experimental]\nrepresentation = true\nrelated = true\nsemantic_graph = false\nsemantic_alternative = true\n",
        ),
        &Presets::builtin(),
    );
    assert!(
        alt_only.diags.iter().any(|d| matches!(
            &d.msg,
            gorca_config::DiagMsg::ExperimentalDependency {
                key: "semantic_alternative",
                needs: "semantic_graph"
            }
        )),
        "{:?}",
        alt_only.diags
    );
    assert!(!alt_only.settings.experimental.semantic_graph_effective());
    assert!(
        !alt_only
            .settings
            .experimental
            .semantic_alternative_effective()
    );
    let safe = gorca_config::ExperimentalSettings {
        representation: true,
        semantic_graph: true,
        semantic_alternative: true,
        ..Default::default()
    }
    .safe_off();
    assert!(!safe.semantic_graph && !safe.semantic_alternative);
    for key in [
        "experimental.semantic_graph",
        "experimental.semantic_alternative",
    ] {
        let id = gorca_config::KeyId::parse(key).expect(key);
        let def = id.def();
        assert_eq!(def.scope, gorca_config::KeyScope::Base, "{key}");
        assert!(!def.vendor && def.privacy, "{key}");
        assert_eq!(def.apply, gorca_config::Apply::Restart, "{key}");
        assert_eq!(def.since, 11, "{key}");
    }
}

#[test]
fn schema12_migrates_to_schema13_preserving_explicit_values_comments_and_unknowns() {
    const V12: &str = include_str!("fixtures/schema12.toml");
    let l = load(Some(V12), &Presets::builtin());
    assert!(l.file_ok, "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 60);
    // Every explicitly written old value is kept, including explicit false.
    let e = &l.settings.experimental;
    assert!(
        !e.representation
            && !e.related
            && !e.summaries
            && !e.map_surface
            && !e.semantic_graph
            && !e.semantic_alternative
            && !e.experience
            && !e.experience_heuristics
            && !e.experience_model
            && !e.experience_map
            && !e.learned_weights
    );
    assert!(!l.settings.plugins.enabled && !l.settings.plugins.synthetic);
    assert!(!l.settings.vactions.enabled);
    assert!(!l.settings.report.synthetic_structure);
    assert!(
        l.diags
            .iter()
            .any(|d| d.to_string().contains("keep_me") || d.to_string().contains("unknown")),
        "{:?}",
        l.diags
    );
    let out = save(V12, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(12));
    assert!(
        out.text
            .contains("# a schema 12 file: explicit old defaults survive the schema 13 migration")
    );
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("rate = 60 # trailing comment"));
    assert!(out.text.contains("[keep_me]\nunknown_key = \"kept\""));
    assert!(out.text.contains("[experimental]\nrepresentation = false"));
    assert!(out.text.contains("[plugins]\nenabled = false"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert!(!l.settings.experimental.representation);
    assert!(!l.settings.plugins.enabled);
}

#[test]
fn schema12_without_explicit_keys_takes_the_schema13_defaults() {
    let l = load(Some("schema = 12\n"), &Presets::builtin());
    assert!(l.file_ok && l.diags.is_empty(), "{:?}", l.diags);
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings, gorca_config::Settings::default());
    assert!(l.settings.experimental.representation);
    assert!(l.settings.experimental.experience);
    assert!(!l.settings.experimental.learned_weights);
    assert!(l.settings.plugins.enabled && l.settings.plugins.synthetic);
    assert!(l.settings.vactions.enabled);
    assert!(l.settings.report.synthetic_structure);
}

#[test]
fn schema13_migrates_to_schema14_preserving_values_and_webbridge_default() {
    let src =
        "schema = 13\n# keep this comment\n[speech]\nrate = 52\n[webbridge]\nenabled = true\n";
    let out = save(src, &Overlay::default()).expect("save");
    assert_eq!(out.upgraded_from, Some(13));
    assert!(out.text.contains("schema = 14"));
    assert!(out.text.contains("# keep this comment"));
    assert!(out.text.contains("rate = 52"));
    assert!(out.text.contains("[webbridge]\nenabled = true"));
    let l = load(Some(&out.text), &Presets::builtin());
    assert_eq!(l.schema, 14);
    assert_eq!(l.settings.speech.rate, 52);
    assert!(l.settings.webbridge.enabled);
    let d = load(Some("schema = 13\n"), &Presets::builtin());
    assert_eq!(d.schema, 14);
    assert!(!d.settings.webbridge.enabled, "webbridge is off by default");
}
