// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end tests of `gorca-diag`: allowlist, redaction, manifest, archive round-trip and the
//! "no network" property.

#![allow(clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gorca_diag::redact::Redactor;
use gorca_diag::{
    BundleInput, CreatedBy, PresentSample, Versions, parse_diag_args, write_bundle,
    write_bundle_with_redactor,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "gorca-diag-test-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read_bundle(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let file = fs::File::open(path).expect("open bundle");
    let decoder = zstd::stream::read::Decoder::new(file).expect("zstd decoder");
    let mut archive = tar::Archive::new(decoder);
    let mut out = BTreeMap::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let name = entry
            .path()
            .expect("entry path")
            .to_string_lossy()
            .into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("read entry");
        out.insert(name, data);
    }
    out
}

fn text<'a>(bundle: &'a BTreeMap<String, Vec<u8>>, name: &str) -> &'a str {
    std::str::from_utf8(bundle.get(name).expect("entry exists")).expect("utf-8 entry")
}

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    config_dir: PathBuf,
    state_dir: PathBuf,
}

fn fixture() -> Fixture {
    let root = TempDir::new("bundle");
    let home = root.path.join("home");
    let config_dir = home.join(".config/gorca");
    let state_dir = home.join(".local/state/gorca");
    let crash_dir = state_dir.join("crash");
    fs::create_dir_all(&config_dir).expect("config dir");
    fs::create_dir_all(&crash_dir).expect("crash dir");

    let home_str = home.to_string_lossy();
    fs::write(
        config_dir.join("gorca.toml"),
        format!(
            "# saved near {home_str}/notes\nschema = 2\n[speech]\nrate = 50\n[keymap.global]\n\"gorca+t\" = \"info.window_title\"\n"
        ),
    )
    .expect("write config");
    fs::write(
        state_dir.join("session.toml"),
        format!("schema = 1\nphase = \"running\"\nnote = \"{home_str}/state\"\n"),
    )
    .expect("write session");
    fs::write(state_dir.join("counters.toml"), "from_disk = true\n").expect("write counters");
    fs::write(
        state_dir.join("ext-settings.toml"),
        "version = 1\n\n[ext-gnome-shell]\nrate = \"EXTENSION-SECRET-VALUE\"\n",
    )
    .expect("write ext settings");
    fs::write(
        crash_dir.join("report-20261219T101112Z-42.toml"),
        format!("schema = 1\nmessage = \"panic at {home_str}/x password=CRASHPASS\"\n"),
    )
    .expect("write crash report");

    // Planted files outside the allowlist must never enter the bundle.
    fs::write(state_dir.join("planted-secret.txt"), "PLANTED-STATE-SECRET")
        .expect("plant state file");
    fs::write(config_dir.join("private.key"), "PLANTED-CONFIG-SECRET").expect("plant config");
    fs::write(crash_dir.join("not-a-report.txt"), "PLANTED-CRASH-SECRET")
        .expect("plant crash file");

    Fixture {
        _root: root,
        home,
        config_dir,
        state_dir,
    }
}

fn write_fixture_bundle(fx: &Fixture, presentation: Option<&[PresentSample]>) -> PathBuf {
    let out = fx.home.parent().expect("parent").join(format!(
        "out/gorca-diagnostics-{}.tar.zst",
        std::process::id()
    ));
    let versions = Versions {
        gorca_version: "0.1.0".to_owned(),
        gorca_rev: "deadbeef".to_owned(),
        build_profile: "release".to_owned(),
        rustc: "rustc test".to_owned(),
        gnome_shell: "GNOME Shell test".to_owned(),
        mutter: "mutter test".to_owned(),
        atspi: "atspi test".to_owned(),
        speech_backend: "ssip".to_owned(),
        speech_server: "speech-dispatcher test".to_owned(),
        kernel: "Linux test".to_owned(),
        session_type: "wayland".to_owned(),
        desktop: "GNOME".to_owned(),
    };
    let input = BundleInput {
        state_dir: fx.state_dir.clone(),
        config_dir: fx.config_dir.clone(),
        out: out.clone(),
        created_by: CreatedBy::Cli,
        journal: false,
        presentation,
        counters_toml: Some("live = true\n"),
        versions,
    };
    let summary = write_bundle(&input).expect("write bundle");
    assert_eq!(summary.out, out);
    assert_eq!(
        summary.entries.first().map(String::as_str),
        Some("manifest.toml")
    );
    assert!(summary.bytes > 0);
    out
}

#[test]
fn bundle_is_allowlisted_redacted_and_round_trips() {
    let fx = fixture();
    let sys = Redactor::from_system();
    let mut session_extra = String::new();
    if let Some(user) = sys.user() {
        let _ = writeln!(session_extra, "user = \"{user}\"");
    }
    if let Some(host) = sys.host() {
        let _ = writeln!(session_extra, "host = \"{host}\"");
    }
    if !session_extra.is_empty() {
        let path = fx.state_dir.join("session.toml");
        let old = fs::read_to_string(&path).expect("session");
        fs::write(&path, format!("{old}{session_extra}")).expect("append session");
    }
    let samples = [
        PresentSample {
            text: "visible text".to_owned(),
            secret: false,
        },
        PresentSample {
            text: "HUNTER2-SECRET".to_owned(),
            secret: true,
        },
    ];
    let out = write_fixture_bundle(&fx, Some(&samples));
    let bundle = read_bundle(&out);

    // Exact allowlist of archive entries.
    assert_eq!(
        bundle.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "config/gorca.toml",
            "config/keymap.toml",
            "crash/report-20261219T101112Z-42.toml",
            "extensions.toml",
            "manifest.toml",
            "presentation.log",
            "state/counters.toml",
            "state/session.toml",
            "versions.toml",
        ]
    );

    let home = fx.home.to_string_lossy().into_owned();
    let all: String = bundle
        .values()
        .map(|v| String::from_utf8_lossy(v).into_owned())
        .collect::<Vec<_>>()
        .join("\n");

    // R1: planted files and their contents never appear.
    assert!(!all.contains("PLANTED-STATE-SECRET"));
    assert!(!all.contains("PLANTED-CONFIG-SECRET"));
    assert!(!all.contains("PLANTED-CRASH-SECRET"));
    assert!(!all.contains("planted-secret.txt"));
    assert!(!all.contains("private.key"));
    assert!(!all.contains("not-a-report.txt"));

    // R2/R3: home, user and host are placeholders in every text entry.
    assert!(!all.contains(&home));
    assert!(text(&bundle, "config/gorca.toml").contains('~'));
    assert!(text(&bundle, "state/session.toml").contains("~/state"));
    if let Some(user) = sys.user() {
        assert!(
            bundle
                .values()
                .all(|v| !String::from_utf8_lossy(v).contains(user))
        );
        assert!(text(&bundle, "state/session.toml").contains("<user>"));
    }
    if let Some(host) = sys.host() {
        assert!(
            bundle
                .values()
                .all(|v| !String::from_utf8_lossy(v).contains(host))
        );
        assert!(text(&bundle, "state/session.toml").contains("<host>"));
    }

    // R4/R5: secret samples and credential fields are replaced; extension values never appear.
    assert!(!all.contains("HUNTER2-SECRET"));
    assert!(text(&bundle, "presentation.log").contains("visible text"));
    assert!(text(&bundle, "presentation.log").contains("<secret>"));
    assert!(!all.contains("CRASHPASS"));
    assert!(text(&bundle, "crash/report-20261219T101112Z-42.toml").contains("<secret>"));
    assert!(!all.contains("EXTENSION-SECRET-VALUE"));
    assert!(text(&bundle, "extensions.toml").contains("key = \"rate\""));
    assert!(text(&bundle, "extensions.toml").contains("value_len = 22"));

    // Live counters snapshot wins over the file on disk.
    assert_eq!(text(&bundle, "state/counters.toml"), "live = true\n");

    // Resolved keymap holds command names only and honours the user override.
    let keymap = text(&bundle, "config/keymap.toml");
    assert!(keymap.contains("\"gorca+t\" = \"info.window_title\""));
    assert!(keymap.contains("speech.mode_cycle"));
    assert!(keymap.contains("[keymap.global]"));
    assert!(keymap.contains("[keymap.browse]"));

    // Versions and manifest.
    let versions = text(&bundle, "versions.toml");
    assert!(versions.contains("gorca_rev = \"deadbeef\""));
    assert!(versions.contains("gnome_shell = \"GNOME Shell test\""));
    let manifest = text(&bundle, "manifest.toml");
    assert!(manifest.contains("format = 1"));
    assert!(manifest.contains("created_by = \"cli\""));
    assert!(manifest.contains("gorca_rev = \"deadbeef\""));
    assert!(manifest.contains("journal = false"));
    assert!(manifest.contains("presentation = true"));
    for name in bundle.keys() {
        if name != "manifest.toml" {
            assert!(
                manifest.contains(&format!("path = \"{name}\"")),
                "manifest misses {name}"
            );
        }
    }
    assert!(!manifest.contains("planted"));
    assert!(!manifest.contains("journal/gorca.log"));
}

#[test]
fn bundle_without_opt_in_omits_presentation_and_journal() {
    let fx = fixture();
    let out = write_fixture_bundle(&fx, None);
    let bundle = read_bundle(&out);
    assert!(!bundle.contains_key("presentation.log"));
    assert!(!bundle.contains_key("journal/gorca.log"));
    let manifest = text(&bundle, "manifest.toml");
    assert!(manifest.contains("presentation = false"));
    // No temporary file is left next to the destination.
    let out_dir = out.parent().expect("out parent");
    let names: Vec<String> = fs::read_dir(out_dir)
        .expect("read out dir")
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(
        names,
        [out.file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned()]
    );
}

#[test]
fn bundle_file_directory_and_entries_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let out = write_fixture_bundle(&fx, None);
    let dir_mode = fs::metadata(out.parent().expect("parent"))
        .expect("out dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        dir_mode, 0o700,
        "newly created bundle directory must be 0700"
    );
    let file_mode = fs::metadata(&out).expect("bundle").permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600, "bundle file must be 0600");

    let file = fs::File::open(&out).expect("open bundle");
    let decoder = zstd::stream::read::Decoder::new(file).expect("zstd decoder");
    let mut archive = tar::Archive::new(decoder);
    let mut entries = 0;
    for entry in archive.entries().expect("entries") {
        let entry = entry.expect("entry");
        entries += 1;
        let mode = entry.header().mode().expect("mode");
        assert_eq!(mode & 0o777, 0o600, "archive entry mode must be 0600");
    }
    assert!(entries > 0);
}

#[test]
fn bundle_handles_missing_state_and_config_dirs() {
    let root = TempDir::new("missing");
    let out = root.path.join("bundle.tar.zst");
    let input = BundleInput {
        state_dir: root.path.join("state"),
        config_dir: root.path.join("config"),
        out: out.clone(),
        created_by: CreatedBy::Command,
        journal: false,
        presentation: None,
        counters_toml: None,
        versions: Versions::default(),
    };
    let summary = write_bundle(&input).expect("write bundle");
    assert_eq!(summary.out, out);
    let bundle = read_bundle(&out);
    assert!(bundle.contains_key("manifest.toml"));
    assert!(text(&bundle, "config/gorca.toml").contains("not present"));
    assert!(text(&bundle, "state/session.toml").contains("not present"));
    assert!(text(&bundle, "state/counters.toml").contains("not present"));
    assert!(text(&bundle, "manifest.toml").contains("created_by = \"command\""));
}

#[test]
fn crate_has_no_network_code() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let banned = [
        "std::net",
        "TcpStream",
        "TcpListener",
        "UdpSocket",
        "UnixStream",
        "UnixDatagram",
        "reqwest",
        "ureq",
        "hyper::",
    ];
    let mut files = vec![src.join("lib.rs")];
    for entry in fs::read_dir(&src).expect("read src").flatten() {
        if entry.path().extension().is_some_and(|e| e == "rs") {
            files.push(entry.path());
        }
    }
    for file in files {
        let text = fs::read_to_string(&file).expect("read source");
        for needle in banned {
            assert!(
                !text.contains(needle),
                "{} contains banned network token {needle}",
                file.display()
            );
        }
    }
}

#[test]
fn explicit_redactor_home_covers_a_private_session_home() {
    let root = TempDir::new("privatehome");
    let home = root.path.join("home");
    let config_dir = root.path.join("cfg/gorca");
    let state_dir = root.path.join("state/gorca");
    fs::create_dir_all(&config_dir).expect("config dir");
    fs::create_dir_all(&state_dir).expect("state dir");
    let home_str = home.to_string_lossy().into_owned();
    fs::write(
        state_dir.join("session.toml"),
        format!("note = \"{home_str}/work\"\n"),
    )
    .expect("write session");
    let out = root.path.join("bundle.tar.zst");
    let input = BundleInput {
        state_dir,
        config_dir,
        out,
        created_by: CreatedBy::Cli,
        journal: false,
        presentation: None,
        counters_toml: Some(&format!("note = \"{home_str}/live\"\n")),
        versions: Versions::default(),
    };
    let redactor = Redactor::from_system().with_home(Some(&home_str));
    write_bundle_with_redactor(&input, &redactor).expect("write bundle");
    let bundle = read_bundle(&input.out);
    assert!(!text(&bundle, "state/session.toml").contains(&home_str));
    assert!(text(&bundle, "state/session.toml").contains("~/work"));
    assert!(!text(&bundle, "state/counters.toml").contains(&home_str));
    assert!(text(&bundle, "state/counters.toml").contains("~/live"));
}

#[test]
fn non_ascii_config_and_crash_are_redacted_without_panicking() {
    let fx = fixture();
    fs::write(
        fx.config_dir.join("gorca.toml"),
        "schema = 2\n# русский комментарий 密码\npassword = \"конфиг-секрет\"\nmode = \"обычный\"\n",
    )
    .expect("write non-ASCII config");
    fs::write(
        fx.state_dir.join("crash/report-20261219T101112Z-42.toml"),
        "message = \"ошибка 密码 password=аварийный-секрет\"\n",
    )
    .expect("write non-ASCII crash report");
    let out = write_fixture_bundle(&fx, None);
    let bundle = read_bundle(&out);

    let config = text(&bundle, "config/gorca.toml");
    assert!(config.contains("русский комментарий 密码"));
    assert!(config.contains("mode = \"обычный\""));
    assert!(config.contains("password = <secret>"));
    assert!(!config.contains("конфиг-секрет"));

    let crash = text(&bundle, "crash/report-20261219T101112Z-42.toml");
    assert!(crash.contains("ошибка 密码"));
    assert!(crash.contains("password=<secret>"));
    assert!(!crash.contains("аварийный-секрет"));
}

#[test]
fn cli_help_and_bad_option() {
    assert!(parse_diag_args(["--help"]).expect("parse").help);
    assert!(parse_diag_args(["--nope"]).is_err());
}
