// SPDX-License-Identifier: GPL-3.0-or-later
//! ADR-0011 control metadata, explicit-target edits, profile CRUD, keymap plans and trigger
//! conversion (M14 S-1 tests).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use gorca_config::control::{
    self as ctl, ControlRefusal, ControlTarget, FLAG_ADVANCED, FLAG_APP, FLAG_BASE, FLAG_DOC,
    FLAG_FOCUS, FLAG_PRIVACY, FLAG_RESTART, FLAG_VENDOR, MAX_TRIGGERS, TriggerSpec,
    TriggerSpecKind,
};
use gorca_config::profiles::{
    BaseLayers, DiskView, ExtKeyMeta, ExtSchema, ExtType, FileId, Profile, ProfileSet,
    ProfileSnapshot, Trigger, UserBase, product_rows,
};
use gorca_config::{Apply, KeyId, KeyScope, Presets, SCHEMA, SETTINGS, Value, fnv1a, load};
use gorca_i18n::Lang;

const GLOBAL: &str = "schema = 5\n# keep this comment\n[speech]\nrate = 70 # trailing\nvolume = 90\n[browse]\nenabled = false\n";
const FIREFOX: &str = "schema = 5\n[profile]\nname = \"Firefox\"\n[[profile.trigger]]\napp = { name = [\"firefox\"] }\n[speech]\nrate = 60\n";
const TERMINAL: &str = "schema = 5\n[profile]\nname = \"Terminal\"\ntrigger = [{ context = \"terminal\" }]\n[speech]\nrate = 40\n";

fn ext_schema() -> ExtSchema {
    let mut ext = ExtSchema::new();
    ext.add_meta(
        "ext-foo",
        vec![
            (
                "flag".to_owned(),
                ExtType::Bool,
                ExtKeyMeta {
                    profileable: true,
                    privacy: false,
                    default: Some(Value::Bool(true)),
                    label: Some("Foo flag".to_owned()),
                    help: Some("The foo flag.".to_owned()),
                },
            ),
            (
                "level".to_owned(),
                ExtType::Int { min: 0, max: 10 },
                ExtKeyMeta {
                    profileable: true,
                    privacy: true,
                    default: Some(Value::Int(5)),
                    label: None,
                    help: None,
                },
            ),
            (
                "mode".to_owned(),
                ExtType::Enum(vec!["a".to_owned(), "b".to_owned()]),
                ExtKeyMeta {
                    profileable: false,
                    privacy: false,
                    default: None,
                    label: None,
                    help: None,
                },
            ),
        ],
    );
    ext.add_meta(
        "org.demo",
        vec![("on".to_owned(), ExtType::Bool, ExtKeyMeta::default())],
    );
    ext
}

fn parsed_profile(id: &str, text: &str, ext: &ExtSchema) -> Arc<Profile> {
    let parsed = gorca_config::profiles::parse_user_profile(id, text, ext);
    assert!(
        parsed
            .diags
            .iter()
            .all(|d| d.severity != gorca_config::Severity::Error),
        "{id}: {:?}",
        parsed.diags
    );
    Arc::new(parsed.profile.unwrap())
}

fn fixture() -> (ProfileSnapshot, Arc<BaseLayers>) {
    let ext = ext_schema();
    let loaded = load(Some(GLOBAL), &Presets::builtin());
    assert!(loaded.file_ok);
    let base = Arc::new(BaseLayers {
        user: UserBase {
            file: loaded.patch,
            ext: BTreeMap::new(),
            hash: loaded.hash,
        },
        ext_defaults: ext.defaults(),
        ext_schema: ext.clone(),
        ..BaseLayers::default()
    });
    let ff = parsed_profile("firefox", FIREFOX, &ext);
    let term = parsed_profile("terminal", TERMINAL, &ext);
    let (set, diags) = ProfileSet::build(product_rows(), vec![ff, term]);
    assert!(diags.is_empty(), "{diags:?}");
    (ProfileSnapshot::new(Arc::new(set), Arc::clone(&base)), base)
}

fn key(path: &str) -> KeyId {
    KeyId::parse(path).unwrap()
}

fn core_ref(path: &str) -> gorca_config::profiles::KeyRef {
    gorca_config::profiles::KeyRef::Core(key(path))
}

#[test]
fn every_settings_row_resolves_in_en_and_ru_with_flags_bounds_and_options() {
    let en = ctl::core_sections(Lang::En);
    let ru = ctl::core_sections(Lang::Ru);
    assert_eq!(en.len(), ru.len());
    assert_eq!(en.len(), gorca_config::sections().count());
    for (i, d) in SETTINGS.iter().enumerate() {
        let meta = ctl::core_key_meta(d);
        assert_eq!(meta.since, d.since);
        assert!(meta.since <= SCHEMA);
        for lang in [Lang::En, Lang::Ru] {
            assert!(
                ctl::message(lang, &meta.label_key).is_some(),
                "missing {} in {lang:?}",
                meta.label_key
            );
            assert!(
                ctl::message(lang, &meta.help_key).is_some(),
                "missing {} in {lang:?}",
                meta.help_key
            );
            assert!(
                ctl::message(lang, &meta.section_key).is_some(),
                "missing {} in {lang:?}",
                meta.section_key
            );
            let r = ctl::resolve_core_meta(lang, d, &meta);
            assert!(!r.label.is_empty());
            assert!(!r.help.is_empty(), "{} has empty help", d.path());
            assert_eq!(
                r.section, d.section,
                "KeyDef.section is the stable section id"
            );
            assert!(!ctl::section_title(lang, &r.section).is_empty());
            assert_eq!(r.ty, ctl::type_name_core(d.ty));
            assert_eq!(r.flags, meta.flags);
            assert_eq!(r.since, d.since);
            let expected_opts = ctl::enum_options(d).map_or(0, <[&str]>::len);
            assert_eq!(r.options.len(), expected_opts, "{}", d.path());
            for (v, label) in &r.options {
                assert!(
                    !label.is_empty(),
                    "empty label for option {v} of {}",
                    d.path()
                );
            }
            if !meta.option_keys.is_empty() {
                let keys_ok = meta.option_keys.iter().all(|(v, k)| {
                    ctl::message(Lang::En, k).is_some()
                        && ctl::message(Lang::Ru, k).is_some()
                        && !v.is_empty()
                });
                assert!(keys_ok, "option catalog keys for {}", d.path());
            }
        }
        let (scope_flag, scope) = match d.scope {
            KeyScope::Base => (FLAG_BASE, "base"),
            KeyScope::App => (FLAG_APP, "app"),
            KeyScope::Doc => (FLAG_DOC, "doc"),
            KeyScope::Focus => (FLAG_FOCUS, "focus"),
        };
        assert_eq!(
            meta.flags & scope_flag,
            scope_flag,
            "{} scope {scope}",
            d.path()
        );
        assert_eq!(meta.flags & FLAG_VENDOR != 0, d.vendor, "{}", d.path());
        assert_eq!(meta.flags & FLAG_PRIVACY != 0, d.privacy, "{}", d.path());
        assert_eq!(
            meta.flags & FLAG_RESTART != 0,
            d.apply == Apply::Restart,
            "{}",
            d.path()
        );
        assert_eq!(
            meta.flags & FLAG_ADVANCED != 0,
            ctl::is_advanced(d.section, d.key)
        );
        match d.ty {
            gorca_config::SettingType::Int { min, max } => {
                assert_eq!(meta.bounds.min, Some(min));
                assert_eq!(meta.bounds.max, Some(max));
                assert_eq!(meta.bounds.step, Some(1));
                assert_eq!(meta.bounds.max_len, None);
            }
            gorca_config::SettingType::Bool | gorca_config::SettingType::Map(_) => {
                assert_eq!(meta.bounds, ctl::Bounds::default());
            }
            gorca_config::SettingType::Str
            | gorca_config::SettingType::StrList
            | gorca_config::SettingType::Enum(_) => {
                assert!(meta.bounds.max_len.is_some(), "{}", d.path());
                assert_eq!(meta.bounds.min, None);
                assert_eq!(meta.bounds.max, None);
            }
        }
        let _ = (scope, i);
    }
    // Every section title resolves in both languages and follows schema order.
    let schema_sections: Vec<&str> = gorca_config::sections().collect();
    assert_eq!(
        en.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
        schema_sections
    );
    assert_eq!(
        ru.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
        schema_sections
    );
    for (section, title) in en.iter().zip(ru.iter()) {
        assert_eq!(section.0, title.0);
        assert!(!section.1.is_empty() && !title.1.is_empty());
        assert!(ctl::message(Lang::En, &format!("settings-section-{}", section.0)).is_some());
        assert!(ctl::message(Lang::Ru, &format!("settings-section-{}", section.0)).is_some());
    }
}

#[test]
fn every_refusal_and_diagnostic_code_resolves_in_en_and_ru() {
    let refusals = [
        ControlRefusal::UnknownKey,
        ControlRefusal::WrongType,
        ControlRefusal::Range,
        ControlRefusal::ForbiddenLayer,
        ControlRefusal::ReadOnly,
        ControlRefusal::VolumeFloor,
        ControlRefusal::BadTrigger,
        ControlRefusal::BadChord,
        ControlRefusal::ChordConflict,
        ControlRefusal::SavePending,
        ControlRefusal::DiskChanged,
        ControlRefusal::NewerSchema,
        ControlRefusal::Parse,
        ControlRefusal::NotFound,
    ];
    let mut codes: Vec<&str> = refusals.iter().map(ControlRefusal::code).collect();
    codes.extend([
        "silence-guard",
        "rejected-rule",
        "not-audible",
        "speech-off",
        "restart-required",
        "safe-mode",
        "io",
        "unavailable",
        "shell-conflict",
    ]);
    for code in codes {
        let key = format!("settings-err-{code}");
        assert!(
            ctl::message(Lang::En, &key).is_some(),
            "missing en catalog key {key}"
        );
        assert!(
            ctl::message(Lang::Ru, &key).is_some(),
            "missing ru catalog key {key}"
        );
        let en = ctl::error_diag(Lang::En, code, "x");
        let ru = ctl::error_diag(Lang::Ru, code, "x");
        assert_eq!(en.code, code);
        assert_eq!(en.severity, gorca_config::Severity::Error);
        assert!(!en.message.is_empty() && !ru.message.is_empty());
        assert_eq!(
            ctl::warning_diag(Lang::En, code, "x").severity,
            gorca_config::Severity::Warning
        );
    }
    assert!(ctl::message(Lang::En, "cmd-settings-open").is_some());
    assert!(ctl::message(Lang::Ru, "cmd-settings-open").is_some());

    // Structured diagnostics render from the catalog in both languages.
    let l = load(
        Some("schema = 5\n[speech]\nrate = \"bad\"\nunknown_key = 1\n"),
        &Presets::builtin(),
    );
    assert!(l.diags.len() >= 2, "{:?}", l.diags);
    for d in &l.diags {
        let en = ctl::render_diag(Lang::En, d);
        let ru = ctl::render_diag(Lang::Ru, d);
        assert!(!en.code.is_empty());
        assert_eq!(en.severity, d.severity);
        assert_eq!(en.path, d.path);
        assert!(!en.message.is_empty() && !ru.message.is_empty());
    }
    let en_msgs: Vec<String> = l
        .diags
        .iter()
        .map(|d| ctl::render_diag(Lang::En, d).message)
        .collect();
    let ru_msgs: Vec<String> = l
        .diags
        .iter()
        .map(|d| ctl::render_diag(Lang::Ru, d).message)
        .collect();
    assert_ne!(en_msgs, ru_msgs, "ru diagnostics should be translated");
    for name in [
        "boundary",
        "busy",
        "addon-keys-on",
        "addon-keys-off",
        "input-pinned",
        "mode-browse",
        "mode-focus",
        "error",
        "actions",
        "confirm",
        "lock-on",
        "lock-off",
        "capital",
        "indent",
        "progress",
    ] {
        assert!(
            ctl::message(Lang::En, &format!("settings-cue-{name}")).is_some(),
            "{name}"
        );
        assert!(
            ctl::message(Lang::Ru, &format!("settings-cue-{name}")).is_some(),
            "{name}"
        );
    }
}

#[test]
fn trigger_specs_convert_losslessly_and_enforce_caps() {
    let cases = vec![
        TriggerSpec {
            app_name: vec!["firefox*".to_owned(), "org.mozilla.*".to_owned()],
            app_exe: vec!["/usr/lib/firefox/firefox".to_owned()],
            app_desktop_id: vec!["firefox.desktop".to_owned()],
            kind: TriggerSpecKind::App,
        },
        TriggerSpec {
            app_name: vec!["code*".to_owned()],
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Window {
                title: "* — Visual Studio Code".to_owned(),
                window_kind: Some(gorca_config::profiles::WindowKind::Dialog),
            },
        },
        TriggerSpec {
            app_name: Vec::new(),
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Context(gorca_config::profiles::FocusContext::Terminal),
        },
        TriggerSpec {
            app_name: vec!["chrome*".to_owned()],
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Site {
                host: "docs.example.com".to_owned(),
                path: Some("/guide/*".to_owned()),
            },
        },
        TriggerSpec {
            app_name: Vec::new(),
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Site {
                host: "example.org".to_owned(),
                path: None,
            },
        },
    ];
    for spec in &cases {
        let t: Trigger = spec.to_trigger().unwrap();
        assert_eq!(&TriggerSpec::from_trigger(&t), spec);
        assert_eq!(&ctl::trigger_to_spec(&t), spec);
        assert_eq!(
            ctl::validate_trigger_specs(std::slice::from_ref(spec)).unwrap(),
            vec![t]
        );
    }

    // Caps: 17 globs in one matcher, 257-byte glob, empty title/host, context with matcher.
    let many = TriggerSpec {
        app_name: (0..17).map(|i| format!("app{i}")).collect(),
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::App,
    };
    assert_eq!(many.to_trigger(), Err(ControlRefusal::BadTrigger));
    let mixed_total = TriggerSpec {
        app_name: (0..8).map(|i| format!("a{i}")).collect(),
        app_exe: (0..8).map(|i| format!("e{i}")).collect(),
        app_desktop_id: vec!["d".to_owned()],
        kind: TriggerSpecKind::App,
    };
    assert_eq!(mixed_total.to_trigger(), Err(ControlRefusal::BadTrigger));
    let long = TriggerSpec {
        app_name: vec!["x".repeat(257)],
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::App,
    };
    assert_eq!(long.to_trigger(), Err(ControlRefusal::BadTrigger));
    let empty_title = TriggerSpec {
        app_name: vec!["app".to_owned()],
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::Window {
            title: String::new(),
            window_kind: None,
        },
    };
    assert_eq!(empty_title.to_trigger(), Err(ControlRefusal::BadTrigger));
    let empty_host = TriggerSpec {
        app_name: Vec::new(),
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::Site {
            host: String::new(),
            path: None,
        },
    };
    assert_eq!(empty_host.to_trigger(), Err(ControlRefusal::BadTrigger));
    let context_with_app = TriggerSpec {
        app_name: vec!["app".to_owned()],
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::Context(gorca_config::profiles::FocusContext::Menu),
    };
    assert_eq!(
        context_with_app.to_trigger(),
        Err(ControlRefusal::BadTrigger)
    );
    // 17 triggers and duplicate triggers in one profile.
    let one = cases[0].clone();
    assert_eq!(
        ctl::validate_trigger_specs(&vec![one.clone(); 17]),
        Err(ControlRefusal::BadTrigger)
    );
    assert_eq!(
        ctl::validate_trigger_specs(&[one.clone(), one]),
        Err(ControlRefusal::BadTrigger)
    );
    assert!(ctl::trigger_kind_matrix(&cases[3], KeyScope::Doc));
    assert!(!ctl::trigger_kind_matrix(&cases[3], KeyScope::App));
    assert!(ctl::trigger_kind_matrix(&cases[2], KeyScope::Focus));
    assert!(!ctl::trigger_kind_matrix(&cases[2], KeyScope::Base));
    assert_eq!(MAX_TRIGGERS, 16);
}

#[test]
fn explicit_target_matrix_rejects_bad_layer_keys_and_values() {
    let (snap, _) = fixture();
    let global = ControlTarget::Global;
    let ff = ControlTarget::Profile("firefox".to_owned());
    let term = ControlTarget::Profile("terminal".to_owned());

    assert_eq!(
        ctl::key_ref(&snap, "speech.nope"),
        Err(ControlRefusal::UnknownKey)
    );
    assert_eq!(
        ctl::key_ref(&snap, "ext.ext-foo.nope"),
        Err(ControlRefusal::UnknownKey)
    );
    assert_eq!(
        ctl::key_ref(&snap, "ext.org.demo.on"),
        Ok(gorca_config::profiles::KeyRef::Ext(
            "ext.org.demo.on".to_owned()
        ))
    );
    assert_eq!(
        ctl::ext_parts(&snap.base.ext_schema, "ext.org.demo.on"),
        Some(("org.demo", "on"))
    );

    // Base key in a profile -> forbidden-layer (both a Base row and extensions.disabled).
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &ff,
            &core_ref("speech.backend"),
            Value::Str("auto".into())
        )
        .map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &ff,
            &core_ref("extensions.disabled"),
            Value::StrList(Vec::new())
        )
        .map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    // PK-1 wrong type and range.
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &global,
            &core_ref("speech.rate"),
            Value::Str("fast".into())
        )
        .map(|_| ()),
        Err(ControlRefusal::WrongType)
    );
    assert_eq!(
        ctl::plan_control_set(&snap, &global, &core_ref("speech.rate"), Value::Int(101))
            .map(|_| ()),
        Err(ControlRefusal::Range)
    );
    assert_eq!(
        ctl::plan_control_set(&snap, &global, &core_ref("speech.rate"), Value::Int(-1)).map(|_| ()),
        Err(ControlRefusal::Range)
    );
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &global,
            &core_ref("speech.punctuation"),
            Value::Str("x".into())
        )
        .map(|_| ()),
        Err(ControlRefusal::WrongType)
    );
    // PC-1 volume floor applies to a profile, not to global.
    assert_eq!(
        ctl::plan_control_set(&snap, &ff, &core_ref("speech.volume"), Value::Int(19)).map(|_| ()),
        Err(ControlRefusal::VolumeFloor)
    );
    assert!(ctl::plan_control_set(&snap, &ff, &core_ref("speech.volume"), Value::Int(20)).is_ok());
    assert!(
        ctl::plan_control_set(&snap, &global, &core_ref("speech.volume"), Value::Int(10)).is_ok()
    );
    // NS-1 matrix: App/Window/Site triggers cannot set Focus? App can set App/Doc/Focus; a
    // context trigger may set only Focus keys.
    assert!(
        ctl::plan_control_set(&snap, &ff, &core_ref("browse.enabled"), Value::Bool(true)).is_ok()
    );
    assert_eq!(
        ctl::plan_control_set(&snap, &term, &core_ref("browse.enabled"), Value::Bool(true))
            .map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert!(ctl::plan_control_set(&snap, &term, &core_ref("speech.rate"), Value::Int(45)).is_ok());
    // Extension keys: profileable only in profiles; global may set any installed key.
    let flag = gorca_config::profiles::KeyRef::Ext("ext.ext-foo.flag".to_owned());
    let level = gorca_config::profiles::KeyRef::Ext("ext.ext-foo.level".to_owned());
    let mode = gorca_config::profiles::KeyRef::Ext("ext.ext-foo.mode".to_owned());
    assert!(ctl::plan_control_set(&snap, &ff, &flag, Value::Bool(false)).is_ok());
    assert!(ctl::plan_control_set(&snap, &ff, &level, Value::Int(3)).is_ok());
    assert_eq!(
        ctl::plan_control_set(&snap, &ff, &level, Value::Int(11)).map(|_| ()),
        Err(ControlRefusal::Range)
    );
    assert_eq!(
        ctl::plan_control_set(&snap, &ff, &mode, Value::Str("a".into())).map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert!(ctl::plan_control_set(&snap, &global, &mode, Value::Str("a".into())).is_ok());
    assert_eq!(
        ctl::plan_control_set(&snap, &ff, &flag, Value::Int(1)).map(|_| ()),
        Err(ControlRefusal::WrongType)
    );
    // NS-3: an extension key under a browse/focus mode context is forbidden.
    let (s, browse_id) = ctl::plan_profile_create(
        &snap,
        "Browse",
        &[TriggerSpec {
            app_name: Vec::new(),
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Context(gorca_config::profiles::FocusContext::BrowseMode),
        }],
    )
    .unwrap();
    assert_eq!(
        ctl::plan_control_set(
            &s,
            &ControlTarget::Profile(browse_id),
            &flag,
            Value::Bool(true)
        )
        .map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    // Unknown / row targets.
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &ControlTarget::Profile("nope".into()),
            &core_ref("speech.rate"),
            Value::Int(50)
        )
        .map(|_| ()),
        Err(ControlRefusal::NotFound)
    );
    assert_eq!(
        ctl::plan_control_set(
            &snap,
            &ControlTarget::Profile("gorca/vscode".into()),
            &core_ref("speech.rate"),
            Value::Int(50)
        )
        .map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert_eq!(ControlTarget::parse("profile:"), None);
    assert_eq!(ControlTarget::parse("other"), None);
    assert_eq!(ControlTarget::parse("global").unwrap().render(), "global");
    assert_eq!(
        ControlTarget::parse("profile:firefox").unwrap().render(),
        "profile:firefox"
    );
}

#[test]
fn profile_crud_rename_enable_pin_and_delete_save_plan() {
    let (snap, _) = fixture();
    let ff_snap = ctl::plan_control_set(
        &snap,
        &ControlTarget::Profile("firefox".into()),
        &core_ref("speech.rate"),
        Value::Int(55),
    )
    .unwrap();
    assert_eq!(
        ctl::dirty_map(&ff_snap).get("profile:firefox").unwrap(),
        &vec!["speech.rate".to_owned()]
    );
    // Deleting a profile with unsaved edits discards those edits: the deletion is the only
    // pending change, and Dirty names the deleted profile with no key paths (MF-1).
    let dirty_deleted = ctl::plan_profile_delete(&ff_snap, "firefox").unwrap();
    assert!(dirty_deleted.deltas.deleted.contains("firefox"));
    assert!(
        dirty_deleted
            .deltas
            .profiles
            .get("firefox")
            .is_none_or(gorca_config::profiles::LayerDelta::is_empty)
    );
    assert_eq!(
        ctl::dirty_map(&dirty_deleted).get("profile:firefox"),
        Some(&Vec::new())
    );
    let eff = ff_snap.resolve_for(&gorca_config::profiles::FocusFacts {
        app: Some(gorca_config::profiles::AppFacts {
            name: "firefox",
            exe: None,
            desktop_id: None,
        }),
        ..Default::default()
    });
    assert_eq!(eff.value(&core_ref("speech.rate")), Some(Value::Int(55)));

    // Create: empty triggers -> manual, safe id from the PE-6 naming.
    let (created, id) = ctl::plan_profile_create(&snap, "  New\x07 Profile  ", &[]).unwrap();
    assert!(id.starts_with("new-profile-") && id.len() <= 57);
    assert!(gorca_config::profiles::naming::is_valid_file_id(&id));
    let p = created.set.get(created.set.id_of(&id).unwrap()).unwrap();
    assert_eq!(p.name, "New Profile");
    assert!(p.manual && p.triggers.is_empty());
    assert!(created.deltas.created.contains_key(&id));
    assert!(!created.deltas.is_empty());
    assert_eq!(
        ctl::dirty_map(&created).get(&format!("profile:{id}")),
        Some(&Vec::new())
    );
    // Create with triggers is not manual and is validated.
    let app_trigger = TriggerSpec {
        app_name: vec!["myapp".to_owned()],
        app_exe: Vec::new(),
        app_desktop_id: Vec::new(),
        kind: TriggerSpecKind::App,
    };
    let (with_trig, id2) =
        ctl::plan_profile_create(&snap, "My App", std::slice::from_ref(&app_trigger)).unwrap();
    let p2 = with_trig
        .set
        .get(with_trig.set.id_of(&id2).unwrap())
        .unwrap();
    assert!(!p2.manual && p2.triggers.len() == 1);
    // Duplicate trigger of an existing profile is rejected.
    assert_eq!(
        ctl::plan_profile_create(
            &snap,
            "Dup",
            &[TriggerSpec {
                app_name: vec!["firefox".to_owned()],
                app_exe: Vec::new(),
                app_desktop_id: Vec::new(),
                kind: TriggerSpecKind::App,
            }]
        )
        .map(|_| ()),
        Err(ControlRefusal::BadTrigger)
    );
    // Created profile rename updates the created entry; delete of an unsaved profile drops it.
    let renamed = ctl::plan_profile_rename(&created, &id, "Renamed").unwrap();
    assert_eq!(renamed.deltas.created.get(&id).unwrap().name, "Renamed");
    assert_eq!(
        renamed
            .set
            .get(renamed.set.id_of(&id).unwrap())
            .unwrap()
            .name,
        "Renamed"
    );
    let dropped = ctl::plan_profile_delete(&renamed, &id).unwrap();
    assert!(!dropped.deltas.created.contains_key(&id));
    assert!(dropped.set.id_of(&id).is_none());

    // Rename existing user profile: pending rename, id fixed; rows forbidden; unknown not found.
    let renamed_ff = ctl::plan_profile_rename(&snap, "firefox", "FF \x00Renamed").unwrap();
    assert_eq!(
        renamed_ff.deltas.renamed.get("firefox").unwrap(),
        "FF Renamed"
    );
    assert_eq!(
        ctl::dirty_map(&renamed_ff).get("profile:firefox"),
        Some(&Vec::new())
    );
    assert_eq!(
        renamed_ff
            .set
            .get(renamed_ff.set.id_of("firefox").unwrap())
            .unwrap()
            .name,
        "FF Renamed"
    );
    assert_eq!(
        ctl::plan_profile_rename(&snap, "gorca/vscode", "X").map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert_eq!(
        ctl::plan_profile_rename(&snap, "nope", "X").map(|_| ()),
        Err(ControlRefusal::NotFound)
    );
    assert_eq!(
        ctl::plan_profile_rename(&snap, "firefox", "  \x01 ").map(|_| ()),
        Err(ControlRefusal::Parse)
    );

    // SetEnabled user profile toggles the delta and is_enabled.
    let ff = snap.set.get(snap.set.id_of("firefox").unwrap()).unwrap();
    assert!(snap.is_enabled(ff));
    let off = ctl::plan_profile_enabled(&snap, "firefox", false).unwrap();
    assert!(!off.is_enabled(ff));
    assert_eq!(
        off.deltas.profiles.get("firefox").unwrap().enabled,
        Some(false)
    );
    let on = ctl::plan_profile_enabled(&off, "firefox", true).unwrap();
    assert!(on.is_enabled(ff));
    assert!(
        on.deltas.is_empty(),
        "toggling back clears the user profile delta"
    );
    assert_eq!(
        ctl::plan_profile_enabled(&snap, "nope", true).map(|_| ()),
        Err(ControlRefusal::NotFound)
    );

    // SetEnabled row edits profiles.rows in the global delta.
    let row = snap
        .set
        .get(snap.set.id_of("gorca/vscode").unwrap())
        .unwrap();
    assert!(snap.is_enabled(row));
    let row_off = ctl::plan_profile_enabled(&snap, "gorca/vscode", false).unwrap();
    assert!(!row_off.is_enabled(row));
    assert!(
        ctl::dirty_map(&row_off)
            .get("global")
            .unwrap()
            .contains(&"profiles.rows".to_owned())
    );

    // Pins: session only, validated, empty clears; never changes dirty.
    let pinned = ctl::plan_profile_pin(&snap, "Firefox", "firefox").unwrap();
    assert!(pinned.deltas.is_empty());
    assert_eq!(ctl::dirty_map(&pinned), BTreeMap::new());
    assert_eq!(
        pinned
            .pins
            .0
            .get(&gorca_config::profiles::AppKey::of("firefox")),
        Some(&gorca_config::profiles::Pin::Profile("firefox".into()))
    );
    assert_eq!(
        ctl::plan_profile_pin(&snap, "app", "global")
            .unwrap()
            .pins
            .0
            .get(&gorca_config::profiles::AppKey::of("app")),
        Some(&gorca_config::profiles::Pin::GlobalOnly)
    );
    assert_eq!(
        ctl::plan_profile_pin(&snap, "app", "nope").map(|_| ()),
        Err(ControlRefusal::NotFound)
    );
    assert_eq!(
        ctl::plan_profile_pin(&snap, "app", "gorca/vscode").map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    assert_eq!(
        ctl::plan_profile_pin(&snap, "", "global").map(|_| ()),
        Err(ControlRefusal::Parse)
    );
    assert!(
        !ctl::plan_profile_pin(&snap, "app", "")
            .unwrap()
            .pins
            .0
            .contains_key(&gorca_config::profiles::AppKey::of("app"))
    );

    // Delete existing profile: pending deletion, live resolution ignores it, save deletes the
    // file only when its hash matches; a changed disk refuses.
    let deleted = ctl::plan_profile_delete(&snap, "firefox").unwrap();
    assert!(deleted.deltas.deleted.contains("firefox"));
    assert!(!deleted.is_enabled(ff));
    assert_eq!(
        ctl::dirty_map(&deleted).get("global"),
        None,
        "deletion is not a key delta"
    );
    assert_eq!(
        ctl::plan_profile_delete(&snap, "nope").map(|_| ()),
        Err(ControlRefusal::NotFound)
    );
    assert_eq!(
        ctl::plan_profile_delete(&snap, "gorca/vscode").map(|_| ()),
        Err(ControlRefusal::ForbiddenLayer)
    );
    let disk = DiskView {
        global: None,
        profiles: BTreeMap::from([("firefox".to_owned(), FIREFOX.to_owned())]),
    };
    let plan = deleted.plan_save(&disk).unwrap();
    assert!(ctl::plan_deletes(&plan, "firefox"));
    let step = plan
        .steps
        .iter()
        .find(|s| s.file == FileId::Profile("firefox".into()))
        .unwrap();
    assert!(step.delete);
    assert_eq!(step.expect_hash, fnv1a(FIREFOX.as_bytes()));
    assert_eq!(ctl::write_step_text(step), None);
    let done = deleted.complete(&plan, 1);
    assert!(done.set.id_of("firefox").is_none());
    assert!(done.deltas.is_empty());
    let changed = DiskView {
        global: None,
        profiles: BTreeMap::from([("firefox".to_owned(), format!("{FIREFOX}# changed\n"))]),
    };
    assert_eq!(
        deleted.plan_save(&changed).map(|_| ()),
        Err(gorca_config::profiles::SaveRefusal::ChangedOnDisk(
            FileId::Profile("firefox".into())
        ))
    );
    let missing = DiskView {
        global: None,
        profiles: BTreeMap::new(),
    };
    assert_eq!(
        deleted.plan_save(&missing).map(|_| ()),
        Err(gorca_config::profiles::SaveRefusal::MissingOnDisk(
            "firefox".into()
        ))
    );
}

#[test]
fn set_reset_save_removals_and_revert_algebra() {
    let (snap, base) = fixture();
    let global = ControlTarget::Global;
    let ff = ControlTarget::Profile("firefox".into());

    // GetLayer own values: file values, then delta on top, pending removals absent.
    let values = ctl::layer_values(&snap, "global").unwrap();
    assert_eq!(values.get("speech.rate"), Some(&Value::Int(70)));
    assert_eq!(values.get("speech.volume"), Some(&Value::Int(90)));
    let defaults = ctl::layer_values(&snap, "defaults").unwrap();
    assert_eq!(defaults.get("speech.rate"), Some(&Value::Int(50)));
    assert!(ctl::layer_values(&snap, "preset").unwrap().is_empty());
    assert_eq!(
        ctl::layer_values(&snap, "ext-defaults:ext-foo")
            .unwrap()
            .get("ext.ext-foo.flag"),
        Some(&Value::Bool(true))
    );
    assert_eq!(ctl::layer_values(&snap, "nope"), Err(ControlRefusal::Parse));
    let row_values = ctl::layer_values(&snap, "row:gorca/vscode").unwrap();
    assert!(!row_values.is_empty());

    // Session-only Set, including extension key, then Reset.
    let s1 =
        ctl::plan_control_set(&snap, &global, &core_ref("speech.rate"), Value::Int(80)).unwrap();
    let ext_flag = gorca_config::profiles::KeyRef::Ext("ext.ext-foo.flag".to_owned());
    let s1 = ctl::plan_control_set(&s1, &global, &ext_flag, Value::Bool(false)).unwrap();
    let lv = ctl::layer_values(&s1, "global").unwrap();
    assert_eq!(lv.get("speech.rate"), Some(&Value::Int(80)));
    assert_eq!(lv.get("ext.ext-foo.flag"), Some(&Value::Bool(false)));
    assert_eq!(
        ctl::dirty_map(&s1).get("global").unwrap(),
        &vec!["ext.ext-foo.flag".to_owned(), "speech.rate".to_owned()]
    );
    // Reset of a file-set key records a pending removal and applies as absent.
    let s2 = ctl::plan_control_reset(&s1, &global, &core_ref("speech.rate")).unwrap();
    assert!(s2.deltas.base.removed.contains(&core_ref("speech.rate")));
    let lv2 = ctl::layer_values(&s2, "global").unwrap();
    assert_eq!(lv2.get("speech.rate"), None);
    assert_eq!(
        ctl::dirty_map(&s2).get("global").unwrap(),
        &vec!["ext.ext-foo.flag".to_owned(), "speech.rate".to_owned()]
    );
    let eff = s2.resolve_for(&gorca_config::profiles::FocusFacts::default());
    assert_eq!(
        eff.value(&core_ref("speech.rate")),
        Some(Value::Int(50)),
        "removed file key falls back to default"
    );
    assert_eq!(
        eff.origin_of(&core_ref("speech.rate")),
        Some(gorca_config::profiles::LayerRef::Default)
    );
    // Reset of a file-unset key just drops the delta; resetting a clean key is a no-op.
    let s3 = ctl::plan_control_reset(&s2, &global, &ext_flag).unwrap();
    assert!(s3.deltas.base.ext.is_empty());
    assert_eq!(s3.deltas.base.removed.len(), 1);
    let s4 = ctl::plan_control_reset(&s3, &global, &ext_flag).unwrap();
    assert_eq!(s4.deltas, s3.deltas);
    assert_eq!(s4.generation, s3.generation, "a clean reset is a no-op");
    let p_clean = ctl::plan_control_reset(&snap, &ff, &core_ref("speech.volume")).unwrap();
    assert_eq!(
        p_clean.generation, snap.generation,
        "clean profile reset is a no-op"
    );
    assert!(p_clean.deltas.is_empty());
    // Set on a removed key clears the pending removal again.
    let s5 = ctl::plan_control_set(&s3, &global, &core_ref("speech.rate"), Value::Int(65)).unwrap();
    assert!(!s5.deltas.base.removed.contains(&core_ref("speech.rate")));
    assert_eq!(
        ctl::layer_values(&s5, "global").unwrap().get("speech.rate"),
        Some(&Value::Int(65))
    );

    // Save plan: rate=80 and removing volume preserves comments and writes the hash-checked step.
    let s_set =
        ctl::plan_control_set(&snap, &global, &core_ref("speech.rate"), Value::Int(80)).unwrap();
    let s_rm = ctl::plan_control_reset(&s_set, &global, &core_ref("speech.volume")).unwrap();
    let disk = DiskView {
        global: Some(GLOBAL.to_owned()),
        profiles: BTreeMap::new(),
    };
    let plan = s_rm.plan_save(&disk).unwrap();
    let step = plan
        .steps
        .iter()
        .find(|s| s.file == FileId::Global)
        .unwrap();
    assert!(!step.delete);
    assert_eq!(step.expect_hash, base.user.hash);
    let text = ctl::write_step_text(step).unwrap();
    assert!(text.contains("# keep this comment"));
    assert!(text.contains("rate = 80 # trailing"));
    assert!(!text.contains("volume = 90"));
    assert!(text.contains("enabled = false"));
    let done = s_rm.complete(&plan, plan.steps.len());
    assert!(done.deltas.is_empty());
    assert_eq!(ctl::dirty_map(&done), BTreeMap::new());
    let l = load(Some(text), &Presets::builtin());
    assert_eq!(l.settings.speech.rate, 80);
    assert_eq!(l.settings.speech.volume, 100);
    let disk2 = DiskView {
        global: Some(text.to_owned()),
        profiles: BTreeMap::new(),
    };
    assert_eq!(
        done.plan_save(&disk2).map(|_| ()),
        Err(gorca_config::profiles::SaveRefusal::NothingToSave)
    );

    // Profile delta and removal: resolution under the firefox focus.
    let facts = gorca_config::profiles::FocusFacts {
        app: Some(gorca_config::profiles::AppFacts {
            name: "firefox",
            exe: None,
            desktop_id: None,
        }),
        ..Default::default()
    };
    let p_set =
        ctl::plan_control_set(&snap, &ff, &core_ref("speech.rate"), Value::Int(66)).unwrap();
    assert_eq!(
        p_set.resolve_for(&facts).value(&core_ref("speech.rate")),
        Some(Value::Int(66))
    );
    let p_rm = ctl::plan_control_reset(&p_set, &ff, &core_ref("speech.rate")).unwrap();
    assert!(
        p_rm.deltas.profiles["firefox"]
            .removed
            .contains(&core_ref("speech.rate"))
    );
    assert_eq!(
        p_rm.resolve_for(&facts).value(&core_ref("speech.rate")),
        Some(Value::Int(70)),
        "profile removal falls through to global"
    );
    assert_eq!(
        ctl::layer_values(&p_rm, "profile:firefox")
            .unwrap()
            .get("speech.rate"),
        None
    );

    // Revert clears sets, removals, deletions, renames and created profiles.
    let with_all = {
        let (s, id) = ctl::plan_profile_create(&snap, "Tmp", &[]).unwrap();
        let s =
            ctl::plan_control_set(&s, &global, &core_ref("speech.rate"), Value::Int(88)).unwrap();
        let s = ctl::plan_control_reset(&s, &global, &core_ref("speech.volume")).unwrap();
        let s = ctl::plan_profile_delete(&s, "firefox").unwrap();
        let s = ctl::plan_profile_rename(&s, "terminal", "T2").unwrap();
        let _ = id;
        s
    };
    assert!(!with_all.deltas.is_empty());
    assert_eq!(with_all.deltas.base.removed.len(), 1);
    assert!(!with_all.deltas.deleted.is_empty());
    assert!(!with_all.deltas.renamed.is_empty());
    assert!(!with_all.deltas.created.is_empty());
    let reverted = with_all.revert();
    assert!(reverted.deltas.is_empty());
    assert!(reverted.set.id_of("firefox").is_some());
    assert!(reverted.set.id_of("terminal").is_some());
    assert_eq!(
        reverted
            .set
            .get(reverted.set.id_of("terminal").unwrap())
            .unwrap()
            .name,
        "Terminal"
    );
    assert_eq!(
        reverted.resolve_for(&facts).value(&core_ref("speech.rate")),
        Some(Value::Int(60)),
        "reverted profile file value applies again"
    );
}

#[test]
fn keymap_plans_bind_unbind_validate_and_report_user_commands() {
    let base = "# user settings\nschema = 10\n[speech]\nrate = 55\n";
    let p = ctl::plan_keymap_bind(base, "global", "gorca+ctrl+s", "settings.save").unwrap();
    assert_eq!(p.upgraded_from, None);
    assert!(p.text.contains("[keymap.global]"));
    assert!(p.text.contains("\"gorca+ctrl+s\" = \"settings.save\""));
    assert!(p.text.contains("rate = 55"));
    assert!(p.text.contains("# user settings"));

    // Same binding is idempotent; a different command on the same chord conflicts.
    let again = ctl::plan_keymap_bind(&p.text, "global", "GORCA+Ctrl+S", "settings.save").unwrap();
    assert_eq!(again.text, p.text);
    assert_eq!(
        ctl::plan_keymap_bind(&p.text, "global", "gorca+ctrl+s", "settings.reload").map(|_| ()),
        Err(ControlRefusal::ChordConflict)
    );
    // Unbinding writes none; binding the chord again replaces none without a conflict.
    let u = ctl::plan_keymap_unbind(&p.text, "global", "gorca+ctrl+s").unwrap();
    assert!(u.text.contains("\"gorca+ctrl+s\" = \"none\""));
    let re = ctl::plan_keymap_bind(&u.text, "global", "gorca+ctrl+s", "settings.reload").unwrap();
    assert!(re.text.contains("\"gorca+ctrl+s\" = \"settings.reload\""));
    // Chord normalisation reuses an existing spelling when one exists.
    let spelled = "schema = 5\n[keymap.global]\n\"gorca+Ctrl+S\" = \"settings.save\"\n";
    let u2 = ctl::plan_keymap_unbind(spelled, "global", "GORCA+ctrl+s").unwrap();
    assert!(u2.text.contains("\"gorca+Ctrl+S\" = \"none\""));

    // Validation: unknown context, bad chord, KC-5 plain text in global/focus, bad command.
    assert_eq!(
        ctl::plan_keymap_bind("", "nope", "gorca+t", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "t", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "focus", "t", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "ctrl+t", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert!(ctl::plan_keymap_bind("", "browse", "t", "cmd").is_ok());
    // Braille chords go through the same parser and KC-5 exemption.
    let brl = ctl::plan_keymap_bind(base, "global", "brl+pan_left", "braille.pan_left").unwrap();
    assert!(brl.text.contains("\"brl+pan_left\" = \"braille.pan_left\""));
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "brl+bogus", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "brl+pan_left*2", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "gorca+Hyper+t", "cmd").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "gorca+ctrl+s", "bad command").map(|_| ()),
        Err(ControlRefusal::Parse)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "gorca+ctrl+s", "none").map(|_| ()),
        Err(ControlRefusal::Parse)
    );
    assert_eq!(
        ctl::plan_keymap_bind("", "global", "gorca+ctrl+s", &"x".repeat(129)).map(|_| ()),
        Err(ControlRefusal::Parse)
    );
    assert_eq!(
        ctl::plan_keymap_bind("schema = 99\n", "global", "gorca+ctrl+s", "cmd").map(|_| ()),
        Err(ControlRefusal::NewerSchema)
    );
    assert_eq!(
        ctl::plan_keymap_bind("not = [toml", "global", "gorca+ctrl+s", "cmd").map(|_| ()),
        Err(ControlRefusal::Parse)
    );
    assert_eq!(
        ctl::plan_keymap_unbind("", "nope", "gorca+t").map(|_| ()),
        Err(ControlRefusal::BadChord)
    );
    // Old schema upgrades and reports it.
    let old = ctl::plan_keymap_bind(
        "schema = 3\n[speech]\nrate = 50\n",
        "review",
        "k",
        "review.start",
    )
    .unwrap();
    assert_eq!(old.upgraded_from, Some(3));
    assert!(old.text.contains("schema = 10"));

    // Commands.List overridden: user [keymap.<ctx>] commands except none, unknown contexts skipped.
    let text = "schema = 5\n[keymap.global]\n\"gorca+ctrl+s\" = \"settings.save\"\n\"gorca+ctrl+x\" = \"none\"\n[keymap.browse]\nt = \"mode.focus\"\n[keymap.\"app:firefox\".global]\n\"gorca+q\" = \"ignored\"\n";
    let cmds = ctl::user_keymap_commands(text);
    assert!(cmds.contains("settings.save"));
    assert!(cmds.contains("mode.focus"));
    assert!(!cmds.contains("none"));
    assert!(!cmds.contains("ignored"));
    assert!(ctl::user_keymap_commands("not toml").is_empty());
}

#[test]
fn extension_metadata_resolves_with_caps_and_localized_section() {
    let (snap, _) = fixture();
    let schema = &snap.base.ext_schema;
    let ty = schema.key("ext-foo", "flag").unwrap();
    let meta = schema.meta("ext-foo", "flag").unwrap().clone();
    let r = ctl::resolve_ext_meta(Lang::En, "ext-foo", "flag", ty, &meta, SCHEMA);
    assert_eq!(r.label, "Foo flag");
    assert_eq!(r.help, "The foo flag.");
    assert_eq!(r.ty, "bool");
    assert_eq!(r.default, Value::Bool(true));
    assert_eq!(r.flags & FLAG_VENDOR, FLAG_VENDOR);
    assert_eq!(r.flags & FLAG_PRIVACY, 0);
    assert_eq!(r.section, "ext.ext-foo");
    assert_eq!(
        ctl::section_title(Lang::En, &r.section),
        "Extension ext-foo"
    );
    let ru = ctl::resolve_ext_meta(Lang::Ru, "ext-foo", "flag", ty, &meta, SCHEMA);
    assert_eq!(ru.section, r.section);
    assert_ne!(
        ctl::section_title(Lang::Ru, &ru.section),
        ctl::section_title(Lang::En, &r.section)
    );
    let level_ty = schema.key("ext-foo", "level").unwrap();
    let level_meta = schema.meta("ext-foo", "level").unwrap().clone();
    let lr = ctl::resolve_ext_meta(Lang::En, "ext-foo", "level", level_ty, &level_meta, SCHEMA);
    assert_eq!(lr.label, "level");
    assert_eq!(lr.bounds.min, Some(0));
    assert_eq!(lr.bounds.max, Some(10));
    assert_eq!(lr.flags & FLAG_PRIVACY, FLAG_PRIVACY);
    let mode_ty = schema.key("ext-foo", "mode").unwrap();
    let mode_meta = schema.meta("ext-foo", "mode").unwrap().clone();
    let mr = ctl::resolve_ext_meta(Lang::En, "ext-foo", "mode", mode_ty, &mode_meta, SCHEMA);
    assert_eq!(
        mr.options,
        vec![
            ("a".to_owned(), "a".to_owned()),
            ("b".to_owned(), "b".to_owned())
        ]
    );
    assert_eq!(mr.default, Value::Str("a".to_owned()));
    // An extension id with a dot is split against the installed ids (longest first).
    assert_eq!(
        ctl::ext_parts(schema, "ext.org.demo.on"),
        Some(("org.demo", "on"))
    );
    assert_eq!(
        ctl::ext_parts(schema, "ext.org.demo.nope"),
        Some(("org.demo", "nope"))
    );
    assert_eq!(ctl::ext_parts(schema, "ext.unknown.on"), None);
    assert_eq!(
        ctl::ext_default(&ExtType::Int { min: 2, max: 5 }, &ExtKeyMeta::default()),
        Value::Int(2)
    );
}

#[test]
fn pending_rename_survives_reload_and_clears_on_revert_and_disk_change() {
    let (snap, base) = fixture();
    let renamed = ctl::plan_profile_rename(&snap, "firefox", "Firefox New").unwrap();
    assert_eq!(
        renamed.deltas.renamed.get("firefox").map(String::as_str),
        Some("Firefox New")
    );
    assert_eq!(
        renamed
            .deltas
            .renamed_from
            .get("firefox")
            .map(String::as_str),
        Some("Firefox")
    );
    // Renaming back to the file's name drops the pending rename entirely.
    let back = ctl::plan_profile_rename(&renamed, "firefox", "Firefox").unwrap();
    assert!(back.deltas.renamed.is_empty() && back.deltas.renamed_from.is_empty());
    assert!(back.deltas.is_empty());
    // Reload with the unchanged disk file re-applies the pending display name.
    let reloaded = renamed.reload(Arc::clone(&snap.set), Arc::clone(&base));
    assert_eq!(
        reloaded.deltas.renamed.get("firefox").map(String::as_str),
        Some("Firefox New")
    );
    assert_eq!(
        reloaded
            .deltas
            .renamed_from
            .get("firefox")
            .map(String::as_str),
        Some("Firefox")
    );
    let pid = reloaded.set.id_of("firefox").unwrap();
    assert_eq!(reloaded.set.get(pid).unwrap().name, "Firefox New");
    // Revert restores the file's name.
    let reverted = reloaded.revert();
    assert!(reverted.deltas.is_empty());
    let pid = reverted.set.id_of("firefox").unwrap();
    assert_eq!(reverted.set.get(pid).unwrap().name, "Firefox");
    // Reload with a changed file (hash mismatch) discards the pending rename; the disk name wins.
    let ext = ext_schema();
    let disk_text = FIREFOX.replace("name = \"Firefox\"", "name = \"Disk Name\"");
    let changed = parsed_profile("firefox", &disk_text, &ext);
    let (new_set, diags) = ProfileSet::build(product_rows(), vec![changed]);
    assert!(diags.is_empty(), "{diags:?}");
    let merged = renamed.reload(Arc::new(new_set), Arc::clone(&base));
    assert!(
        merged.deltas.renamed.is_empty(),
        "changed file wins over the pending rename"
    );
    assert!(merged.deltas.renamed_from.is_empty());
    let pid = merged.set.id_of("firefox").unwrap();
    assert_eq!(merged.set.get(pid).unwrap().name, "Disk Name");
}

#[test]
fn a_created_profile_without_edits_is_written_by_save_and_cleared_on_complete() {
    let (snap, _base) = fixture();
    let (created, id) = ctl::plan_profile_create(&snap, "New app", &[]).unwrap();
    assert!(created.deltas.created.contains_key(&id));
    assert!(!created.deltas.profiles.contains_key(&id));
    let disk = DiskView {
        global: Some(GLOBAL.to_owned()),
        profiles: BTreeMap::from([
            ("firefox".to_owned(), FIREFOX.to_owned()),
            ("terminal".to_owned(), TERMINAL.to_owned()),
        ]),
    };
    let plan = created.plan_save(&disk).unwrap();
    assert_eq!(plan.steps.len(), 1, "{plan:?}");
    assert_eq!(plan.steps[0].file, FileId::Profile(id.clone()));
    assert!(plan.steps[0].create);
    assert!(
        plan.steps[0].text.contains("New app"),
        "{}",
        plan.steps[0].text
    );
    let done = created.complete(&plan, plan.steps.len());
    assert!(!done.deltas.created.contains_key(&id));
    assert!(done.deltas.is_empty(), "{:?}", done.deltas);
    assert!(done.set.get(done.set.id_of(&id).unwrap()).is_some());
}

#[test]
fn a_pure_profile_rename_without_key_edits_is_written_by_save() {
    let (snap, _base) = fixture();
    let renamed = ctl::plan_profile_rename(&snap, "firefox", "Firefox Renamed").unwrap();
    assert!(!renamed.deltas.profiles.contains_key("firefox"));
    let disk = DiskView {
        global: Some(GLOBAL.to_owned()),
        profiles: BTreeMap::from([
            ("firefox".to_owned(), FIREFOX.to_owned()),
            ("terminal".to_owned(), TERMINAL.to_owned()),
        ]),
    };
    let plan = renamed.plan_save(&disk).unwrap();
    assert_eq!(plan.steps.len(), 1, "{plan:?}");
    assert_eq!(plan.steps[0].file, FileId::Profile("firefox".to_owned()));
    assert!(plan.steps[0].text.contains("Firefox Renamed"));
    let done = renamed.complete(&plan, plan.steps.len());
    assert!(done.deltas.renamed.is_empty());
    assert!(done.deltas.is_empty(), "{:?}", done.deltas);
}
