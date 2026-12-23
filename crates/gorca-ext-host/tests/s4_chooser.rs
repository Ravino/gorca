// SPDX-License-Identifier: GPL-3.0-or-later
//! M15a S-4: the WIT `chooser` export, the `ExtChooserSource` host port and the native
//! `ext-gnome-shell` notification history end to end (no D-Bus, no Reader).
#![allow(
    clippy::disallowed_methods,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_core::ChooserId;
use gorca_core::chooser::{
    ChooserAction, ChooserEffect, ChooserOut, ChooserPageListener, ChooserPageMsg, FoldedFilter,
    PageResult,
};
use gorca_core::{ExtSink, ExtSource, MirrorDirectory, NoticeFacts};
use gorca_ext_host::{ExtHost, Manifest};
use gorca_i18n::Lang;
use gorca_model::sem::SemRole;
use gorca_model::{AppId, AppInfo, ConnectorId, ConnectorKind, LocalId, NodeKey};

const MANIFEST: &str = include_str!("../../../extensions/ext-gnome-shell/ext.toml");

/// The native case builds its host while the WASM case compiles the component; the heavy
/// compile can deschedule the native `list_sources` call past its 2 ms hook limit and leave
/// the chooser source list empty (v0.8.0 tag CI). Serialize the two tests.
static SERIAL: Mutex<()> = Mutex::new(());

fn info() -> AppInfo {
    AppInfo {
        toolkit: Arc::from("clutter"),
        app_name: Arc::from("gnome-shell"),
        pid: None,
        connector_kind: ConnectorKind::Atspi,
        verified_shell: true,
        dump_complete: false,
        exe: None,
        evidence: Box::default(),
        same_uid: true,
        text_unit: gorca_model::TextUnit::Scalar,
        text_insert_slack: 0,
        edit_quirks: gorca_model::EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: gorca_model::WebEngine::None,
        root: Some(NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        }),
        sem_tables: None,
    }
}

#[derive(Default)]
struct Collector {
    msgs: Mutex<Vec<ChooserPageMsg>>,
}

impl ChooserPageListener for Collector {
    fn page(&self, msg: ChooserPageMsg) {
        self.msgs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(msg);
    }
}

impl Collector {
    fn take(&self) -> Vec<ChooserPageMsg> {
        std::mem::take(&mut *self.msgs.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Default)]
struct Effects {
    got: Mutex<Vec<ChooserEffect>>,
}

impl std::fmt::Debug for Effects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Effects")
    }
}

impl ExtSink for Effects {
    fn speak(&self, _text: String, _interrupt: bool) {}
    fn notice(&self, _text: String) {}
    fn chooser_effect(&self, effects: Vec<ChooserEffect>) {
        self.got
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(effects);
    }
}

fn run_case(host: &ExtHost) {
    ext_gnome_shell::register_catalogs();
    let effects = Arc::new(Effects::default());
    host.set_sink(effects.clone() as Arc<dyn ExtSink>);
    let app = AppId {
        connector: ConnectorId(1),
        serial: 1,
    };
    let ae = host.attach(app, &info()).expect("the Shell matches");
    let banner: Vec<Arc<str>> = ["probe-app", "Just now", "Probe title", "Probe body"]
        .into_iter()
        .map(Arc::from)
        .collect();
    ae.notice(&NoticeFacts {
        role: SemRole::Alert,
        app_name: Some("gnome-shell"),
        texts: &banner,
        window: info().root.expect("root"),
    });

    let regs = host.chooser_sources();
    assert_eq!(
        regs.len(),
        1,
        "one chooser source registered by ext-gnome-shell"
    );
    assert_eq!(&*regs[0].name, "notifications");
    let mut src = (regs[0].make)();
    // MF-3: the extension's encoded message references resolve in the UI language through the
    // host boundary, and the native and WASM paths agree with the catalog (title, category).
    assert_eq!(src.title().rendered(Lang::En).as_ref(), "notifications");
    assert_eq!(src.title().rendered(Lang::Ru).as_ref(), "уведомления");
    let cats = src.categories();
    assert_eq!(cats.len(), 1);
    assert_eq!(cats[0].title.rendered(Lang::En).as_ref(), "history");
    assert_eq!(cats[0].title.rendered(Lang::Ru).as_ref(), "история");

    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
    let r = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
    assert_eq!(r, PageResult::Pending, "extension pages are asynchronous");
    let deadline = Instant::now() + Duration::from_secs(2);
    let msgs = loop {
        let msgs = collector.take();
        if !msgs.is_empty() || Instant::now() >= deadline {
            break msgs;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(msgs.len(), 1, "one page reply");
    let msg = &msgs[0];
    assert_eq!((msg.id, msg.generation, msg.req), (ChooserId(1), 1, 1));
    let Ok(page) = &msg.result else {
        panic!("page expected: {:?}", msg.result);
    };
    assert_eq!(page.items.len(), 1);
    let item = &page.items[0];
    assert_eq!(&*item.label, "Probe title");
    assert_eq!(
        &*item.detail.clone().expect("detail"),
        "probe-app - Probe body"
    );
    assert_eq!(
        src.actions(item).as_slice(),
        &[ChooserAction::Move, ChooserAction::CopyText]
    );
    assert!(src.validate(item));

    let _ = src.act(item, ChooserAction::Move, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    let got = loop {
        let got = effects
            .got
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !got.is_empty() || Instant::now() >= deadline {
            break got;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        got,
        vec![ChooserEffect::MoveTo {
            app: Arc::from("probe-app"),
            window: None
        }]
    );

    // A second page sees the record gone: Enter dismissed it in the extension slot.
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 2, Some(collector.clone()));
    let _ = src.page(0, 0..64, FoldedFilter::default(), 2, &out);
    let deadline = Instant::now() + Duration::from_secs(2);
    let msgs = loop {
        let msgs = collector.take();
        if !msgs.is_empty() || Instant::now() >= deadline {
            break msgs;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let Ok(page) = &msgs[0].result else {
        panic!("page expected");
    };
    assert!(page.items.is_empty());
}

#[test]
fn the_native_shell_extension_registers_notifications_and_serves_pages_and_actions() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let mut b = ExtHost::builder(Arc::new(MirrorDirectory::new()));
    let manifest = Manifest::parse(&MANIFEST.replace("backend = \"wasm\"", "backend = \"native\""))
        .expect("manifest");
    b.add_native(
        manifest,
        Arc::new(|| Box::new(ext_gnome_shell::ShellExtension::default())),
    )
    .expect("add native");
    let host = b.build();
    run_case(&host);
}

/// Build the component once for the WASM half of the same contract (the guest adapter and the
/// host's WIT lifting must agree with the native build on notice, page, validation and action).
fn shell_wasm_bytes() -> Vec<u8> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target/ext-wasm");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = Command::new(cargo)
        .current_dir(&root)
        .args([
            "build",
            "--quiet",
            "-p",
            "ext-gnome-shell",
            "--target",
            "wasm32-wasip2",
            "--release",
            "--target-dir",
        ])
        .arg(&target)
        .env("CARGO_PROFILE_RELEASE_DEBUG", "false")
        .env("CARGO_PROFILE_RELEASE_STRIP", "true")
        .status()
        .expect("run cargo");
    assert!(status.success(), "building ext-gnome-shell as a component");
    std::fs::read(
        target
            .join("wasm32-wasip2/release")
            .join("ext_gnome_shell.wasm"),
    )
    .expect("the component")
}

#[test]
fn the_wasm_shell_extension_registers_notifications_and_serves_pages_and_actions() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let manifest = Manifest::parse(MANIFEST).expect("manifest");
    let mut b = ExtHost::builder(Arc::new(MirrorDirectory::new()));
    b.add_wasm(manifest, &shell_wasm_bytes())
        .expect("load the component");
    let host = b.build();
    run_case(&host);
}
