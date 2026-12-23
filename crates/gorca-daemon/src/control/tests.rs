// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests of the Control1 server helpers (moved here from `mod.rs`).
use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use gorca_config::control::{
    self as ctl, ControlRefusal, ControlTarget, TriggerSpec, TriggerSpecKind,
};
use gorca_config::profiles::{
    BaseLayers, ExtKeyMeta, ExtSchema, ExtType, ProfileCell, ProfileSet, ProfileSnapshot, UserBase,
    parse_user_profile, product_rows,
};
use gorca_config::{ChordSpec, ContextName, Presets, Value, load};
use gorca_output_api::CueId;
use gorca_rt::{CancellationToken, Deadline};

use super::*;

const GLOBAL: &str = "schema = 5\n[speech]\nrate = 70\nvoice = \"curr\"\nlanguage = \"en\"\nvoices = [\"ru=milena\", \"en=alice\"]\n[browse]\nenabled = false\n[extensions]\ndisabled = [\"ext-foo\"]\n";

struct NoCreds;

impl CredentialSource for NoCreds {
    fn lookup(
        &self,
        _name: &str,
        _deadline: Deadline,
    ) -> BoxFuture<'_, Result<auth::RawCredentials, ControlError>> {
        Box::pin(async { Err(ControlError::AccessDenied("no credentials".into())) })
    }
}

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
        ],
    );
    ext
}

fn snapshot() -> ProfileSnapshot {
    let ext = ext_schema();
    let loaded = load(Some(GLOBAL), &Presets::builtin());
    assert!(loaded.file_ok);
    let mut base = BaseLayers {
        user: UserBase {
            file: loaded.patch,
            ext: BTreeMap::new(),
            hash: loaded.hash,
        },
        ext_defaults: ext.defaults(),
        ext_schema: ext.clone(),
        ..BaseLayers::default()
    };
    base.ext_states
        .insert("ext-foo".to_owned(), ExtState::Active);
    let ff = parse_user_profile(
        "firefox",
        "schema = 5\n[profile]\nname = \"Firefox\"\n[[profile.trigger]]\napp = { name = [\"firefox\"] }\n[speech]\nrate = 60\n",
        &ext,
    )
    .profile
    .unwrap();
    let term = parse_user_profile(
        "terminal",
        "schema = 5\n[profile]\nname = \"Terminal\"\ntrigger = [{ context = \"terminal\" }]\n[speech]\nrate = 40\n",
        &ext,
    )
    .profile
    .unwrap();
    let (set, diags) = ProfileSet::build(product_rows(), vec![Arc::new(ff), Arc::new(term)]);
    assert!(diags.is_empty(), "{diags:?}");
    ProfileSnapshot::new(Arc::new(set), Arc::new(base))
}

fn state_with(
    snap: ProfileSnapshot,
    read: ControlReadView,
) -> (Arc<ControlState>, Arc<ProfileCell>) {
    let cell = Arc::new(ProfileCell::new(snap));
    let settings = Arc::new(ArcSwap::from_pointee(
        ctl::effective_without_focus(&cell.load()).settings,
    ));
    let read_view = Arc::new(ArcSwap::from_pointee(read));
    let cfg = ControlConfig::new(cell.clone(), settings, read_view, CancellationToken::new());
    let mut st = ControlState::new(cfg, Arc::new(NoCreds));
    st.safe_mode = false;
    (Arc::new(st), cell)
}

fn state() -> Arc<ControlState> {
    state_with(snapshot(), ControlReadView::default()).0
}

#[test]
fn control_is_off_in_shadow_mode_and_without_a_session_address() {
    let mut opts = Options::default();
    assert!(!control_enabled(&opts), "no session bus address");
    opts.session_address = Some("unix:path=/tmp/private-bus".to_owned());
    assert!(control_enabled(&opts));
    opts.shadow = true;
    assert!(!control_enabled(&opts), "shadow mode");
}

#[test]
fn changed_kinds_render_in_canonical_order() {
    let k = ChangedKinds::EXTENSIONS | ChangedKinds::SETTINGS | ChangedKinds::COMMANDS;
    assert_eq!(k.names(), vec!["settings", "commands", "extensions"]);
    assert!(ChangedKinds::default().is_empty());
}

#[test]
fn notifier_unions_and_clears() {
    let n = ChangedNotifier::new();
    n.notify(ChangedKinds::SETTINGS);
    n.notify(ChangedKinds::PROFILES);
    let k = n.take();
    assert_eq!(
        k.bits(),
        (ChangedKinds::SETTINGS | ChangedKinds::PROFILES).bits()
    );
    assert!(n.take().is_empty());
}

#[test]
fn trigger_wire_encoding_round_trips_every_kind_and_rejects_bad_shapes() {
    let specs = vec![
        TriggerSpec {
            app_name: vec!["firefox*".to_owned()],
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
                window_kind: Some(WindowKind::Dialog),
            },
        },
        TriggerSpec {
            app_name: Vec::new(),
            app_exe: Vec::new(),
            app_desktop_id: Vec::new(),
            kind: TriggerSpecKind::Context(FocusContext::Terminal),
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
    for spec in &specs {
        let wire = encode_trigger(spec);
        assert_eq!(
            decode_trigger(wire),
            Ok(spec.clone()),
            "lossless for {spec:?}"
        );
    }
    // Bad shapes.
    assert_eq!(
        decode_trigger(HashMap::new()),
        Err(ControlRefusal::BadTrigger)
    );
    let mut bad_kind = encode_trigger(&specs[0]);
    bad_kind.insert("kind".to_owned(), ov_strings(&["app".to_owned()]));
    assert_eq!(decode_trigger(bad_kind), Err(ControlRefusal::BadTrigger));
    let mut unknown_field = encode_trigger(&specs[0]);
    unknown_field.insert("extra".to_owned(), ov_str("x"));
    assert_eq!(
        decode_trigger(unknown_field),
        Err(ControlRefusal::BadTrigger)
    );
    let mut bad_ctx = encode_trigger(&specs[2]);
    bad_ctx.insert("context".to_owned(), ov_str("nowhere"));
    assert_eq!(decode_trigger(bad_ctx), Err(ControlRefusal::BadTrigger));
    let mut bad_window_kind = encode_trigger(&specs[1]);
    bad_window_kind.insert("window_kind".to_owned(), ov_str("sheet"));
    assert_eq!(
        decode_trigger(bad_window_kind),
        Err(ControlRefusal::BadTrigger)
    );
    let mut many = encode_trigger(&specs[0]);
    many.insert(
        "app".to_owned(),
        OwnedValue::from(HashMap::from([(
            "name".to_owned(),
            ov_strings(&(0..17).map(|i| format!("app{i}")).collect::<Vec<_>>()),
        )])),
    );
    assert_eq!(decode_trigger(many), Err(ControlRefusal::BadTrigger));
}

#[test]
fn value_wire_round_trips_and_rejects_wrong_variants() {
    let vals = [
        Value::Bool(true),
        Value::Int(-7),
        Value::Str("ru".to_owned()),
        Value::StrList(vec!["a".to_owned(), "b".to_owned()]),
        Value::Map(BTreeMap::from([("gorca/vscode".to_owned(), false)])),
    ];
    for v in vals {
        let w = value_to_wire(&v).unwrap();
        assert_eq!(value_from_wire(w), Ok(v));
    }
    assert_eq!(
        value_from_wire(OwnedValue::from(1.5f64)),
        Err(ControlRefusal::WrongType)
    );
    assert_eq!(
        value_from_wire(OwnedValue::from(7u32)),
        Err(ControlRefusal::WrongType)
    );
    let bad_map = OwnedValue::from(HashMap::from([("a".to_owned(), "b".to_owned())]));
    assert_eq!(value_from_wire(bad_map), Err(ControlRefusal::WrongType));
}

#[test]
fn schema_lists_core_and_ext_keys_with_bounds_options_and_localized_labels() {
    let st = state();
    let (keys, sections) = st.get_schema(Lang::En);
    assert_eq!(keys.len(), SETTINGS.len() + 2);
    assert_eq!(sections.len(), gorca_config::sections().count() + 1);
    assert!(
        sections
            .iter()
            .any(|(id, title)| id == "ext.ext-foo" && title.contains("ext-foo"))
    );
    let rate = keys.iter().find(|k| k.path == "speech.rate").unwrap();
    assert_eq!(rate.ty, "int");
    assert_eq!(
        rate.bounds.get("min").and_then(|v| i64::try_from(v).ok()),
        Some(0)
    );
    assert_eq!(
        rate.bounds.get("max").and_then(|v| i64::try_from(v).ok()),
        Some(100)
    );
    assert!(!rate.label.is_empty() && !rate.help.is_empty());
    assert_eq!(rate.flags & ctl::FLAG_FOCUS, ctl::FLAG_FOCUS);
    assert_eq!(rate.since, 1);
    let backend = keys.iter().find(|k| k.path == "speech.backend").unwrap();
    let opts = backend.bounds.get("options").unwrap();
    let opts: Vec<(String, String)> =
        Vec::<(String, String)>::try_from(opts.try_clone().unwrap()).unwrap();
    assert_eq!(opts.len(), 3);
    assert!(opts.iter().any(|(v, l)| v == "auto" && l == "Automatic"));
    let ext_flag = keys.iter().find(|k| k.path == "ext.ext-foo.flag").unwrap();
    assert_eq!(ext_flag.label, "Foo flag");
    assert_eq!(ext_flag.help, "The foo flag.");
    assert_eq!(ext_flag.ty, "bool");
    assert_eq!(ext_flag.flags & ctl::FLAG_VENDOR, ctl::FLAG_VENDOR);
    let ext_level = keys.iter().find(|k| k.path == "ext.ext-foo.level").unwrap();
    assert_eq!(
        ext_level
            .bounds
            .get("min")
            .and_then(|v| i64::try_from(v).ok()),
        Some(0)
    );
    assert_eq!(
        ext_level
            .bounds
            .get("max")
            .and_then(|v| i64::try_from(v).ok()),
        Some(10)
    );
    // Keys are sorted by path.
    let paths: Vec<&str> = keys.iter().map(|k| k.path.as_str()).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    assert_eq!(paths, sorted);
    // The language parameter selects the catalog.
    let (ru_keys, _) = st.get_schema(Lang::Ru);
    let ru_rate = ru_keys.iter().find(|k| k.path == "speech.rate").unwrap();
    assert_ne!(ru_rate.label, rate.label);
    assert_ne!(ru_rate.help, rate.help);
}

#[test]
fn effective_layer_reads_and_dirty_flags() {
    let (st, cell) = state_with(snapshot(), ControlReadView::default());
    let ff_ctx = CtxInput {
        app: Some("firefox".to_owned()),
        ..Default::default()
    };
    let r = st
        .get_effective(
            &ff_ctx,
            vec![
                "speech.rate".into(),
                "browse.enabled".into(),
                "ext.ext-foo.flag".into(),
            ],
        )
        .unwrap();
    assert_eq!(r.len(), 3);
    let rate = &r["speech.rate"];
    assert_eq!(rate.layer, "profile");
    assert_eq!(rate.source, "firefox");
    assert_eq!(
        Value::Int(60),
        value_from_wire(rate.value.try_clone().unwrap()).unwrap()
    );
    assert!(!rate.dirty);
    let browse = &r["browse.enabled"];
    assert_eq!(browse.layer, "user-base");
    assert_eq!(browse.source, "");
    assert_eq!(
        Value::Bool(false),
        value_from_wire(browse.value.try_clone().unwrap()).unwrap()
    );
    let ext = &r["ext.ext-foo.flag"];
    assert_eq!(ext.layer, "ext-default");
    assert_eq!(ext.source, "ext-foo");
    assert_eq!(
        Value::Bool(true),
        value_from_wire(ext.value.try_clone().unwrap()).unwrap()
    );

    // Every schema key with an empty list.
    let all = st.get_effective(&CtxInput::default(), Vec::new()).unwrap();
    assert_eq!(all.len(), SETTINGS.len() + 2);
    // Unknown key, too many keys, and bad ctx are Invalid.
    assert!(matches!(
        st.get_effective(&CtxInput::default(), vec!["speech.nope".into()]),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        st.get_effective(
            &CtxInput::default(),
            vec!["speech.rate".into(); MAX_KEYS + 1]
        ),
        Err(ControlError::Invalid(_))
    ));
    let parsed = CtxInput::parse(HashMap::from([("unknown".to_owned(), ov_str("x"))]));
    assert!(matches!(parsed, Err(ControlError::Invalid(_))));
    assert!(matches!(
        CtxInput::parse(HashMap::from([("context".to_owned(), ov_str("nowhere"))])),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        CtxInput::parse(HashMap::from([("path".to_owned(), ov_str("/x"))])),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        CtxInput::parse(HashMap::from([(
            "window_kind".to_owned(),
            ov_str("dialog")
        )])),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        CtxInput::parse(HashMap::from([("exe".to_owned(), ov_str("/x"))])),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        CtxInput::parse(HashMap::from([("app".to_owned(), OwnedValue::from(7i64))])),
        Err(ControlError::Invalid(_))
    ));
    let good = CtxInput::parse(HashMap::from([
        ("app".to_owned(), ov_str("firefox")),
        ("window".to_owned(), ov_str("Mozilla")),
        ("window_kind".to_owned(), ov_str("dialog")),
        ("context".to_owned(), ov_str("terminal")),
        ("host".to_owned(), ov_str("example.org")),
        ("path".to_owned(), ov_str("/x")),
    ]))
    .unwrap();
    let facts = good.facts();
    assert_eq!(facts.window.unwrap().kind, WindowKind::Dialog);
    assert_eq!(facts.site.unwrap().host, "example.org");

    // Dirty after a set delta; dirty persists after resetting a file-set key (pending removal).
    let snap = cell.load();
    let ff = ControlTarget::Profile("firefox".into());
    let s = ctl::plan_control_set(
        &snap,
        &ff,
        &ctl::key_ref(&snap, "speech.rate").unwrap(),
        Value::Int(55),
    )
    .unwrap();
    cell.store(s);
    let r = st
        .get_effective(&ff_ctx, vec!["speech.rate".into()])
        .unwrap();
    assert_eq!(r["speech.rate"].layer, "profile");
    assert!(r["speech.rate"].dirty);
    assert_eq!(
        Value::Int(55),
        value_from_wire(r["speech.rate"].value.try_clone().unwrap()).unwrap()
    );

    let snap = cell.load();
    let s =
        ctl::plan_control_reset(&snap, &ff, &ctl::key_ref(&snap, "speech.rate").unwrap()).unwrap();
    cell.store(s);
    let r = st
        .get_effective(
            &CtxInput::default(),
            vec!["speech.rate".into(), "speech.volume".into()],
        )
        .unwrap();
    assert_eq!(r["speech.rate"].layer, "user-base");
    assert!(!r["speech.rate"].dirty);
    // GetLayer: global own values, profiles, defaults, rows, ext defaults, errors.
    let global = st.get_layer("global").unwrap();
    assert_eq!(global.len(), 6);
    assert!(global.contains_key("speech.rate"));
    let prof = st.get_layer("profile:firefox").unwrap();
    assert!(
        prof.is_empty(),
        "the pending removal of the profile's only key applies"
    );
    assert_eq!(st.get_layer("global").unwrap().len(), 6);
    assert!(
        st.get_layer("profile:nope")
            .err()
            .is_some_and(|e| matches!(e, ControlError::NotFound(_)))
    );
    assert!(matches!(
        st.get_layer("nope"),
        Err(ControlError::Invalid(_))
    ));
    assert_eq!(st.get_layer("defaults").unwrap().len(), SETTINGS.len());
    assert!(st.get_layer("preset").unwrap().is_empty());
    assert!(
        st.get_layer("ext-defaults:ext-foo")
            .unwrap()
            .contains_key("ext.ext-foo.flag")
    );
    assert_eq!(st.get_layer("row:gorca/vscode").unwrap().len(), 1);
    let dm = st.dirty_map();
    assert_eq!(
        dm.get("profile:firefox").unwrap(),
        &vec!["speech.rate".to_owned()]
    );
}

#[tokio::test]
async fn profiles_commands_cues_voices_extensions_and_content_lists() {
    let text = "schema = 5\n[keymap]\nreplace_preset = true\n[keymap.global]\n\"gorca+ctrl+s\" = \"settings.save\"\n";
    let km = load(Some(text), &Presets::builtin());
    let read = ControlReadView {
        keymap: km.keymap,
        user_commands: ctl::user_keymap_commands(text),
        dictionaries: vec![DictInfoWire {
            id: "default".into(),
            kind: "user".into(),
            path: "/tmp/default.dic".into(),
            rules: 3,
            writable: true,
            active: true,
            diags: Vec::new(),
        }],
        symbols: vec![SymInfoWire {
            tag: "en".into(),
            path: "/tmp/symbols-en.dic".into(),
            rules: 5,
            writable: true,
            shipped: false,
        }],
        text: None,
    };
    let (st, cell) = state_with(snapshot(), read);
    let list = st.profiles_list();
    assert!(list.iter().any(|p| p.id == "firefox"
        && p.kind == "user"
        && p.name == "Firefox"
        && p.enabled
        && !p.dirty));
    assert!(
        list.iter()
            .any(|p| p.id == "terminal" && p.name == "Terminal")
    );
    assert!(
        list.iter()
            .any(|p| p.id == "gorca/vscode" && p.kind == "first-party")
    );
    let ff = list.iter().find(|p| p.id == "firefox").unwrap();
    assert_eq!(ff.triggers.len(), 1);
    let decoded = decode_trigger(ff.triggers[0].fields.clone()).unwrap();
    assert_eq!(decoded.app_name, vec!["firefox".to_owned()]);
    assert_eq!(decoded.kind, TriggerSpecKind::App);

    // Active in fold order; a context profile matches terminal; a disabled profile drops out.
    let active = st.profiles_active(&CtxInput {
        app: Some("firefox".to_owned()),
        ..Default::default()
    });
    assert_eq!(active, vec![("firefox".to_owned(), "Firefox".to_owned())]);
    let active = st.profiles_active(&CtxInput {
        context: Some(FocusContext::Terminal),
        ..Default::default()
    });
    assert_eq!(active, vec![("terminal".to_owned(), "Terminal".to_owned())]);
    let snap = cell.load();
    let off = ctl::plan_profile_enabled(&snap, "firefox", false).unwrap();
    cell.store(off);
    assert!(
        st.profiles_active(&CtxInput {
            app: Some("firefox".into()),
            ..Default::default()
        })
        .is_empty()
    );

    // Pins.
    let snap = cell.load();
    let pinned = ctl::plan_profile_pin(&snap, "firefox", "firefox").unwrap();
    cell.store(pinned);
    assert_eq!(
        st.profiles_pins().get("firefox").map(String::as_str),
        Some("firefox")
    );
    let snap = cell.load();
    let pinned = ctl::plan_profile_pin(&snap, "firefox", "global").unwrap();
    cell.store(pinned);
    assert_eq!(
        st.profiles_pins().get("firefox").map(String::as_str),
        Some("global")
    );

    // Profiles.List dirty flags after create/rename/delete.
    let snap = cell.load();
    let (s, id) = ctl::plan_profile_create(&snap, "Fresh", &[]).unwrap();
    cell.store(s);
    let list = st.profiles_list();
    let fresh = list.iter().find(|p| p.id == id).unwrap();
    assert!(fresh.dirty && fresh.created && !fresh.pending_delete);
    let snap = cell.load();
    let s = ctl::plan_profile_delete(&snap, "terminal").unwrap();
    cell.store(s);
    let list = st.profiles_list();
    assert!(
        list.iter()
            .find(|p| p.id == "terminal")
            .unwrap()
            .pending_delete
    );
    assert!(list.iter().find(|p| p.id == "firefox").unwrap().dirty);

    // Commands.List: every CoreCmd, localized help, effective chord, overridden flag.
    let cmds = st.commands_list(Lang::En, "").unwrap();
    assert_eq!(cmds.len(), CoreCmd::ALL.len());
    let save = cmds.iter().find(|c| c.name == "settings.save").unwrap();
    assert_eq!(save.chord, "gorca+ctrl+s");
    assert!(save.overridden);
    assert!(!save.help.is_empty());
    assert_eq!(
        save.available,
        CoreCmd::ALL
            .iter()
            .find(|c| c.spec().name == "settings.save")
            .unwrap()
            .is_implemented()
    );
    let other = cmds.iter().find(|c| c.name == "speech.rate_up").unwrap();
    assert!(!other.overridden);
    assert!(matches!(
        st.commands_list(Lang::En, &"x".repeat(129)),
        Err(ControlError::Invalid(_))
    ));

    // Speech.Cues: 71 values, id == name, localized labels.
    let cues = st.speech_cues();
    assert_eq!(cues.len(), 71);
    for c in &cues {
        assert_eq!(c.id, c.name);
        assert!(!c.label.is_empty());
        assert!(!c.audible, "no speech handle in this unit state");
    }
    assert!(
        cues.iter()
            .any(|c| c.name == "indent-47" && c.label.contains("47"))
    );
    assert!(
        cues.iter()
            .any(|c| c.name == "progress-9" && c.label.contains("90"))
    );
    assert_eq!(cues.iter().filter(|c| c.id == "boundary").count(), 1);
    // UiLanguage from speech.language.
    assert_eq!(st.ui_language(), "en");
    let snap = cell.load();
    let ru = ctl::plan_control_set(
        &snap,
        &ControlTarget::Global,
        &ctl::key_ref(&snap, "speech.language").unwrap(),
        Value::Str("ru".to_owned()),
    )
    .unwrap();
    cell.store(ru);
    // The settings cell is independent in this unit test; update it too.
    st.settings.store(Arc::new(
        ctl::effective_without_focus(&cell.load()).settings,
    ));
    assert_eq!(st.ui_language(), "ru");
    let cues = st.speech_cues();
    assert!(
        cues.iter()
            .find(|c| c.name == "boundary")
            .unwrap()
            .label
            .contains("Граница")
    );

    // Speech.Voices: filtered by the requested language (empty = the configured language),
    // paging and caps (SF-4).
    let (voices, total, complete) = st.speech_voices("", 0, 10).unwrap();
    assert!(!complete);
    assert_eq!(total, 2, "ru: current curr + configured milena: {voices:?}");
    assert!(
        voices
            .iter()
            .any(|v| v.name == "curr" && v.language == "ru" && v.source == "current")
    );
    assert!(
        voices
            .iter()
            .any(|v| v.name == "milena" && v.language == "ru" && v.source == "configured")
    );
    assert!(
        !voices.iter().any(|v| v.language == "en"),
        "the en voices are filtered out: {voices:?}"
    );
    let (en_voices, en_total, _) = st.speech_voices("en", 0, 10).unwrap();
    assert_eq!(en_total, 1);
    assert_eq!(en_voices.len(), 1);
    assert_eq!(
        (en_voices[0].name.as_str(), en_voices[0].source.as_str()),
        ("alice", "configured")
    );
    let (page, total2, _) = st.speech_voices("", 1, 1).unwrap();
    assert_eq!(total2, total);
    assert_eq!(page.len(), 1);
    assert!(matches!(
        st.speech_voices("", 0, MAX_PAGE_LIMIT + 1),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        st.speech_voices("", MAX_PAGE_OFFSET + 1, 1),
        Err(ControlError::Invalid(_))
    ));

    // Extensions.List: enabled from extensions.disabled, running from ExtStates.
    let exts = st.extensions_list().await.unwrap();
    let e = exts.iter().find(|e| e.id == "ext-foo").unwrap();
    assert_eq!(e.kind, "extension");
    assert!(!e.enabled);
    assert!(e.running);
    assert!(e.diags.is_empty());

    // Content lists come from the read view.
    assert_eq!(st.dictionaries_list().len(), 1);
    assert_eq!(st.dictionaries_list()[0].rules, 3);
    assert_eq!(st.symbols_list()[0].tag, "en");
    assert_eq!(st.symbols_list()[0].rules, 5);
}

#[test]
fn ctx_and_caps_helpers_enforce_wire_limits() {
    assert!(check_bytes("abc", 3, "x").is_ok());
    assert!(matches!(
        check_bytes("abcd", 3, "x"),
        Err(ControlError::Invalid(_))
    ));
    assert!(check_scalars("ёж", 2, "x").is_ok());
    assert!(matches!(
        check_scalars("ёж", 1, "x"),
        Err(ControlError::Invalid(_))
    ));
    assert!(check_page(MAX_PAGE_OFFSET, MAX_PAGE_LIMIT).is_ok());
    assert!(matches!(
        check_page(MAX_PAGE_OFFSET + 1, 0),
        Err(ControlError::Invalid(_))
    ));
    assert!(matches!(
        check_page(0, MAX_PAGE_LIMIT + 1),
        Err(ControlError::Invalid(_))
    ));
    assert!(
        check_bytes(
            &"k".repeat(MAX_KEY_PATH_BYTES),
            MAX_KEY_PATH_BYTES,
            "key path"
        )
        .is_ok()
    );
    assert!(matches!(
        check_bytes(
            &"k".repeat(MAX_KEY_PATH_BYTES + 1),
            MAX_KEY_PATH_BYTES,
            "key path"
        ),
        Err(ControlError::Invalid(_))
    ));
}

#[test]
fn cue_ids_are_unique_and_named_in_the_catalog() {
    let mut names: Vec<&str> = CueId::kinds().map(CueId::name).collect();
    let before = names.len();
    assert_eq!(before, 71);
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), before);
    for name in names {
        if name.starts_with("indent-") || name.starts_with("progress-") {
            continue;
        }
        assert!(
            ctl::message(Lang::En, &format!("settings-cue-{name}")).is_some(),
            "{name}"
        );
        assert!(
            ctl::message(Lang::Ru, &format!("settings-cue-{name}")).is_some(),
            "{name}"
        );
    }
    assert!(ctl::message(Lang::En, "settings-cue-indent").is_some());
    assert!(ctl::message(Lang::Ru, "settings-cue-indent").is_some());
    assert!(ctl::message(Lang::En, "settings-cue-progress").is_some());
    assert!(ctl::message(Lang::Ru, "settings-cue-progress").is_some());
    // Chord and context names used by Commands.Bind/Unbind.
    assert!(ChordSpec::parse("gorca+ctrl+s").is_ok());
    assert_eq!(ContextName::parse("global"), Some(ContextName::Global));
}

#[tokio::test]
async fn refused_bind_returns_a_localized_diag_and_never_touches_gorca_toml() {
    use crate::config_task::{ConfigSource, ConfigTask, ExtStateSource};
    let dir = std::env::temp_dir().join(format!(
        "gorca-bind-refusal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gorca.toml");
    let original = "# keep\nschema = 11\n[speech]\nrate = 40\n";
    std::fs::write(&path, original).unwrap();
    let (ctl_tx, mut ctl_rx) = mpsc::channel(32);
    let (_req_tx, req_rx) = mpsc::channel(8);
    let (content_tx, content_rx) = mpsc::channel(8);
    let task = ConfigTask {
        source: ConfigSource {
            path: Some(path.clone()),
            ext_dir: None,
            ext_states: ExtStateSource::default(),
            overrides: crate::platform::PlatformOverrides::default(),
            no_probe: true,
            safe_mode: false,
        },
        links: gorca_input_api::LaneLinks::new(),
        control: ctl_tx,
        requests: req_rx,
        speech: None,
        env_language: String::new(),
        read_view: Arc::new(ArcSwap::from_pointee(ControlReadView::default())),
        changed: ChangedNotifier::new(),
        content: Some(content_rx),
    };
    let stop = CancellationToken::new();
    let handle = tokio::spawn(task.run(stop.clone()));
    let loaded = loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ctl_rx.recv())
            .await
            .expect("config task start")
            .expect("control channel");
        if let crate::ControlMsg::Settings(gorca_core::SettingsMsg::Loaded(l)) = msg {
            break l;
        }
    };
    assert_eq!(loaded.settings.speech.rate, 40);

    let mut st = state();
    Arc::get_mut(&mut st).unwrap().content = Some(content_tx);
    let refused = super::wire::bind_command(&st, "global", "gorca+alt+c", "info.coverage")
        .await
        .unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].code, "wrong-context");
    assert_eq!(refused[0].path, "gorca+alt+c");
    assert_eq!(
        refused[0].message,
        "the command cannot be bound in this context"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let refused = super::wire::bind_command(&st, "chooser", "gorca+alt+r", "browse.related")
        .await
        .unwrap();
    assert_eq!(refused[0].code, "wrong-context");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let refused = super::wire::bind_command(&st, "focus", "gorca+alt+x", "no.such.command")
        .await
        .unwrap();
    assert_eq!(refused[0].code, "unknown-command");
    assert_eq!(refused[0].message, "unknown command");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let refused = super::wire::bind_command(&st, "focus", "not a chord", "info.coverage")
        .await
        .unwrap();
    assert_eq!(refused[0].code, "bad-chord");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    let accepted = super::wire::bind_command(&st, "focus", "gorca+alt+c", "info.coverage")
        .await
        .unwrap();
    assert!(accepted.is_empty(), "{accepted:?}");
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("# keep"), "{after}");
    assert!(
        after.contains("\"gorca+alt+c\" = \"info.coverage\""),
        "{after}"
    );
    stop.cancel();
    let _ = handle.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dictionaries_preview_applies_the_layers_of_the_requested_app() {
    use gorca_speech::dict::{CompiledLayer, Limits, Rule, RuleKind, compile_rules};

    fn layer(pattern: &str, replace: &str) -> Arc<CompiledLayer> {
        let rule = Rule {
            id: 1,
            kind: RuleKind::Word,
            pattern: pattern.to_owned(),
            replace: replace.to_owned(),
            case: false,
            lang: None,
        };
        Arc::new(compile_rules(&[rule], Limits::default()).expect("rule compiles"))
    }

    let mut snap = snapshot();
    let mut base = (*snap.base).clone();
    base.ext_matchers.insert(
        "ext-foo".to_owned(),
        vec![gorca_config::glob::Glob::new("firefox*").expect("glob")],
    );
    snap.base = Arc::new(base);
    let mut dicts = gorca_speech::dict::DictSet::default();
    dicts.set_profile("firefox", layer("zorba", "profile-z"));
    dicts.set_extension("ext-foo", layer("qux", "ext-q"));
    let text = Arc::new(gorca_speech::TextSnapshot::new(
        Arc::new(gorca_speech::symbols::SymbolTables::default()),
        Arc::new(dicts),
    ));
    let read = ControlReadView {
        text: Some(text),
        ..ControlReadView::default()
    };
    let (st, _cell) = state_with(snap, read);
    let preview = |text, app| super::wire::preview_transform(&st, text, "en", app);
    assert_eq!(preview("zorba", "firefox"), "profile-z");
    assert_eq!(preview("qux", "firefox"), "ext-q");
    assert_eq!(
        preview("zorba", ""),
        "zorba",
        "empty app uses the global scope"
    );
    assert_eq!(preview("zorba", "other"), "zorba");
    assert_eq!(preview("qux", "other"), "qux");
}
