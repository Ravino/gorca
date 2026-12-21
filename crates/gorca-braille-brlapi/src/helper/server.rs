// SPDX-License-Identifier: GPL-3.0-or-later
//! Helper protocol server (IPC thread): link/frame state machines, presentation cache, layout
//! and single-writer stdout framing (ADR-0009 sections 3.2, 8.2, 8.4, 8.5, 8.7).

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gorca_braille::config::BrailleConfig;
use gorca_braille::config::EffectiveDots;
use gorca_braille::keys::BrailleControl;
use gorca_braille::layout::{
    BrailleMode, CursorOut, Frame, LayoutPolicy, Viewport, initial_viewport, layout, pan_viewport,
};
use gorca_braille::present::{
    Anchor, BraillePresentation, CellRoute, Join, LangTag, PresentId, PresentKind, RouteSpan,
    StyleHint,
};
use gorca_braille::proto::{
    ClientMsg, HelperMsg, HelperNotice, PROTO_VERSION, decode_client_payload, encode_helper,
    read_frame,
};
use gorca_braille::state::{
    FrameAction, FrameEvent, FrameState as FrameStateEnum, LinkAction, LinkEvent, LinkState,
    LinkWire, ReadyInfo, UnavailableReason, frame_step, link_step,
};
use gorca_braille::tables::{SourceKind, TableOverride, TablePolicy};
use gorca_braille::translate::{TranslatedPresentation, TranslatedRegion};
use gorca_model::Epoch;

use super::brlapi::BrlapiWorker;
use super::translate::TranslationWorker;
use super::{
    BrlEvent, ClientEvent, Clock, Event, KeyConfig, TranslateRequest, ValidateRequest, WorkerEvent,
};

/// Maximum cached presentations (current + flash restore history).
const MAX_PRESENTATIONS: usize = 16;
/// Maximum policy-keyed translation entries reused across presentations.
const MAX_KEYED_TRANSLATIONS: usize = 8;
/// Maximum wire error message length.
const MAX_ERROR_MESSAGE_LEN: usize = 1024;
/// Initial library load wait before emitting `Hello` (ADR deadline is 300 ms).
const HELLO_LIB_WAIT: Duration = Duration::from_millis(250);

/// Wire error codes (protocol v1).
const ERR_VERSION: u16 = 1;
const ERR_PROTOCOL: u16 = 2;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct PolicyKey {
    ui_lang: LangTag,
    overrides: Vec<(String, String)>,
    computer: gorca_braille::config::ComputerBraille,
    dots: EffectiveDots,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct RegionKey {
    text: std::sync::Arc<str>,
    lang: Option<LangTag>,
    style: StyleHint,
    join: Join,
    spans: Vec<RouteSpan>,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct PresentKey {
    ui_lang: LangTag,
    policy: PolicyKey,
    regions: Vec<RegionKey>,
    cursor: Option<Anchor>,
}

#[derive(Clone, Debug)]
struct Entry {
    presentation: BraillePresentation,
    translated: Option<(PresentKey, TranslatedPresentation)>,
    viewport: Option<Viewport>,
}

struct ExpectedTranslate {
    seq: u64,
    id: PresentId,
    key: PresentKey,
}

struct Server {
    events_rx: Receiver<Event>,
    clock: Clock,
    out: io::Stdout,
    config: BrailleConfig,
    effective_overrides: TableOverride,
    config_generation: u64,
    cache_generation: u64,
    libs_brl: Option<Result<(), UnavailableReason>>,
    libs_louis: Option<Result<(), UnavailableReason>>,
    brl_ver: Option<gorca_braille::proto::LibVer>,
    louis_ver: Option<gorca_braille::proto::LibVer>,
    link_state: LinkState,
    generation_counter: u64,
    open_generation: u64,
    connect_generation: u64,
    brl: Option<BrlapiWorker>,
    louis: Option<TranslationWorker>,
    pending_retry: bool,
    frame_state: FrameStateEnum,
    entries: HashMap<PresentId, Entry>,
    entry_order: VecDeque<PresentId>,
    keyed: Vec<(PresentKey, TranslatedPresentation)>,
    expected_translate: Option<ExpectedTranslate>,
    next_seq: u64,
    viewport: Viewport,
    viewport_present: Option<PresentId>,
    last_displayed_regions: Option<Vec<TranslatedRegion>>,
    shown: Option<(PresentId, Frame)>,
    client_version_ok: bool,
    exit_requested: bool,
    exit_code: i32,
}

/// Create the helper server and run the protocol loop; returns the process exit code.
pub fn run() -> i32 {
    let clock = Clock::start();
    let (events_tx, events_rx) = channel();
    let brl = BrlapiWorker::spawn(events_tx.clone(), clock.clone());
    let louis = TranslationWorker::spawn(events_tx.clone());
    let mut server = Server {
        events_rx,
        clock,
        out: io::stdout(),
        config: BrailleConfig::default(),
        effective_overrides: TableOverride::auto(),
        config_generation: 0,
        cache_generation: 0,
        libs_brl: None,
        libs_louis: None,
        brl_ver: None,
        louis_ver: None,
        link_state: LinkState::Disabled,
        generation_counter: 0,
        open_generation: 0,
        connect_generation: 0,
        brl,
        louis: Some(louis),
        pending_retry: false,
        frame_state: FrameStateEnum::Empty,
        entries: HashMap::new(),
        entry_order: VecDeque::new(),
        keyed: Vec::new(),
        expected_translate: None,
        next_seq: 0,
        viewport: Viewport::default(),
        viewport_present: None,
        last_displayed_regions: None,
        shown: None,
        client_version_ok: false,
        exit_requested: false,
        exit_code: 0,
    };
    server.wait_initial_libs();
    server.emit(&HelperMsg::Hello {
        version: PROTO_VERSION,
        brlapi: server.brl_ver.clone(),
        louis: server.louis_ver.clone(),
    });
    let _stdin_reader = spawn_stdin_reader(events_tx);
    server.run_loop();
    server.shutdown_workers();
    server.exit_code
}

fn spawn_stdin_reader(tx: Sender<Event>) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("gorca-brl-stdin".to_owned())
        .spawn(move || {
            let stdin = io::stdin();
            let mut reader = stdin.lock();
            loop {
                match read_frame(&mut reader) {
                    Ok(None) => {
                        let _ = tx.send(Event::Client(ClientEvent::Eof));
                        break;
                    }
                    Ok(Some(frame)) => match decode_client_payload(frame.tag, &frame.payload) {
                        Ok(msg) => {
                            if tx.send(Event::Client(ClientEvent::Msg(msg))).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Event::Client(ClientEvent::Error(format!("{err}"))));
                        }
                    },
                    Err(err) => {
                        let _ = tx.send(Event::Client(ClientEvent::Fatal(format!("{err}"))));
                        break;
                    }
                }
            }
        })
        .ok()
}

impl Server {
    fn emit(&mut self, msg: &HelperMsg) {
        let bytes = match encode_helper(msg) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("gorca-braille-helper: failed to encode helper message: {err}");
                return;
            }
        };
        let mut out = self.out.lock();
        if out.write_all(&bytes).is_err() || out.flush().is_err() {
            self.exit_requested = true;
            self.exit_code = 1;
        }
    }

    fn emit_error(&mut self, code: u16, message: &str) {
        let bounded: String = message.chars().take(MAX_ERROR_MESSAGE_LEN).collect();
        self.emit(&HelperMsg::Error {
            code,
            message: bounded,
        });
    }

    fn wait_initial_libs(&mut self) {
        let deadline = Instant::now() + HELLO_LIB_WAIT;
        while self.libs_brl.is_none() || self.libs_louis.is_none() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.events_rx.recv_timeout(remaining) {
                Ok(Event::Brl(BrlEvent::Libs { libver, status })) => {
                    self.brl_ver = libver;
                    self.libs_brl = Some(status);
                }
                Ok(Event::Worker(WorkerEvent::Libs { libver, status })) => {
                    self.louis_ver = libver;
                    self.libs_louis = Some(status);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    fn run_loop(&mut self) {
        while !self.exit_requested {
            let now = self.clock.now_ms();
            self.check_timers(now);
            if self.exit_requested {
                break;
            }
            let now = self.clock.now_ms();
            match self.next_timeout_ms(now) {
                Some(ms) => match self.events_rx.recv_timeout(Duration::from_millis(ms)) {
                    Ok(event) => self.handle_event(event),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match self.events_rx.recv() {
                    Ok(event) => self.handle_event(event),
                    Err(_) => break,
                },
            }
        }
    }

    fn link_deadline(&self) -> Option<u64> {
        match &self.link_state {
            LinkState::Connecting { deadline_ms, .. } => Some(*deadline_ms),
            LinkState::Disconnected { next_ms, .. } => Some(*next_ms),
            LinkState::Lost { since_ms } => Some(*since_ms),
            LinkState::Disabled | LinkState::Unavailable(_) | LinkState::Ready(_) => None,
        }
    }

    fn next_timeout_ms(&self, now: u64) -> Option<u64> {
        let mut deadline: Option<u64> = None;
        let mut consider = |at: u64| {
            deadline = Some(match deadline {
                Some(cur) => cur.min(at),
                None => at,
            });
        };
        if let Some(at) = self.link_deadline() {
            consider(at);
        }
        if let Some(at) = self.frame_state.flash_deadline() {
            consider(at);
        }
        deadline.map(|at| at.saturating_sub(now).min(1000))
    }

    fn check_timers(&mut self, now: u64) {
        if let Some(at) = self.link_deadline()
            && now >= at
        {
            let event = LinkEvent::Timer { now_ms: now };
            self.dispatch_link(event);
        }
        if let Some(at) = self.frame_state.flash_deadline()
            && now >= at
        {
            self.handle_flash_timer(now);
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Client(ClientEvent::Msg(msg)) => self.handle_client_msg(msg),
            Event::Client(ClientEvent::Error(message)) => {
                self.emit_error(ERR_PROTOCOL, &message);
            }
            Event::Client(ClientEvent::Fatal(message)) => {
                self.emit_error(ERR_PROTOCOL, &message);
                self.exit_requested = true;
                self.exit_code = 1;
            }
            Event::Client(ClientEvent::Eof) => {
                self.dispatch_link(LinkEvent::Shutdown);
                self.exit_requested = true;
            }
            Event::Brl(ev) => self.handle_brl_event(ev),
            Event::Worker(ev) => self.handle_worker_event(ev),
        }
    }

    fn handle_client_msg(&mut self, msg: ClientMsg) {
        match msg {
            ClientMsg::Hello { version } => {
                if version == PROTO_VERSION {
                    self.client_version_ok = true;
                } else {
                    self.client_version_ok = false;
                    self.emit_error(
                        ERR_VERSION,
                        &format!("protocol version {version} is not supported"),
                    );
                    let wire = LinkWire::Unavailable(UnavailableReason::AbiUnsupported);
                    self.emit(&HelperMsg::State { link: wire });
                    self.emit(&HelperMsg::Notice {
                        notice: HelperNotice::Unavailable {
                            reason: UnavailableReason::AbiUnsupported,
                        },
                    });
                    self.exit_requested = true;
                }
            }
            ClientMsg::Configure { config } => self.handle_configure(config),
            ClientMsg::Show { presentation } => self.handle_show(&presentation),
            ClientMsg::Control { cmd } => self.handle_control(cmd),
            ClientMsg::Ping => {
                // A Pong must prove the BrlAPI thread is responsive; the IPC thread answers
                // directly only when the worker could not be spawned at all.
                if let Some(brl) = &self.brl {
                    brl.ping();
                } else {
                    self.emit(&HelperMsg::Pong);
                }
            }
        }
    }

    fn key_config(&self) -> KeyConfig {
        KeyConfig {
            routing_keys: self.config.routing_keys,
            extended_keys: self.config.extended_keys,
        }
    }

    fn libs_ok(&self) -> bool {
        matches!(self.libs_brl, Some(Ok(()))) && matches!(self.libs_louis, Some(Ok(())))
    }

    fn lib_failure_reason(&self) -> UnavailableReason {
        for res in [&self.libs_brl, &self.libs_louis] {
            if let Some(Err(reason)) = res
                && *reason == UnavailableReason::AbiUnsupported
            {
                return UnavailableReason::AbiUnsupported;
            }
        }
        UnavailableReason::MissingLib
    }

    fn request_loads(&mut self) {
        if let Some(brl) = &self.brl {
            brl.request_load();
        }
        if let Some(louis) = &self.louis {
            louis.request_load();
        }
        if self.config.enabled {
            self.pending_retry = true;
        }
    }

    fn current_cell_dots(&self) -> u8 {
        match &self.link_state {
            LinkState::Ready(info) => info.display.cell_dots,
            _ => 8,
        }
    }

    fn ready_info(&self) -> Option<ReadyInfo> {
        match &self.link_state {
            LinkState::Ready(info) => Some(info.clone()),
            _ => None,
        }
    }

    fn enter_unavailable(&mut self, reason: UnavailableReason) {
        let old = self.link_state.clone();
        if let LinkState::Unavailable(old_reason) = &old
            && *old_reason == reason
        {
            return;
        }
        self.clear_shown();
        let wire_reason = reason;
        self.link_state = LinkState::Unavailable(reason);
        let wire = LinkWire::Unavailable(wire_reason);
        self.emit(&HelperMsg::State { link: wire });
        if !matches!(old, LinkState::Unavailable(_)) {
            self.emit(&HelperMsg::Notice {
                notice: HelperNotice::Unavailable {
                    reason: wire_reason,
                },
            });
        }
    }

    fn handle_configure(&mut self, mut new_cfg: BrailleConfig) {
        new_cfg.sanitize();
        let old = self.config.clone();
        let was_enabled = old.enabled;
        let table_changed = new_cfg.table != old.table;
        let policy_other_changed = new_cfg.computer_braille != old.computer_braille
            || new_cfg.dots != old.dots
            || new_cfg.ui_lang != old.ui_lang;
        let layout_changed = new_cfg.cursor != old.cursor
            || new_cfg.status_cells != old.status_cells
            || new_cfg.display_size != old.display_size;
        let keys_changed =
            new_cfg.routing_keys != old.routing_keys || new_cfg.extended_keys != old.extended_keys;
        let policy_changed = table_changed || policy_other_changed;

        self.config = new_cfg.clone();
        self.config.table = self.effective_overrides.clone();
        self.config_generation = self.config_generation.saturating_add(1);
        let generation = self.config_generation;
        if policy_changed {
            self.cache_generation = self.cache_generation.saturating_add(1);
            self.keyed.clear();
        }
        let now = self.clock.now_ms();

        if !new_cfg.enabled {
            if was_enabled {
                self.dispatch_link(LinkEvent::Enable {
                    on: false,
                    libs_ok: self.libs_ok(),
                    now_ms: now,
                });
            }
            return;
        }

        if table_changed {
            if self.libs_louis_ok() {
                if let Some(worker) = &self.louis {
                    worker.post_validate(ValidateRequest {
                        generation,
                        requested: new_cfg.table.clone(),
                        ui_lang: new_cfg.ui_lang.clone(),
                        cache_generation: self.cache_generation,
                        clear_cache: policy_other_changed,
                    });
                }
            } else {
                self.effective_overrides = new_cfg.table.clone();
                self.config.table = new_cfg.table.clone();
            }
        }

        if was_enabled {
            match &self.link_state {
                LinkState::Unavailable(_)
                | LinkState::Disconnected { .. }
                | LinkState::Lost { .. } => {
                    if self.libs_ok() {
                        self.dispatch_link(LinkEvent::Refresh { now_ms: now });
                    } else {
                        self.request_loads();
                    }
                }
                LinkState::Disabled => self.enable_link(now),
                LinkState::Connecting { .. } | LinkState::Ready(_) => {}
            }
        } else {
            self.enable_link(now);
        }

        if let Some(brl) = &self.brl
            && matches!(self.link_state, LinkState::Ready(_))
            && keys_changed
        {
            brl.set_keys(self.open_generation, self.key_config());
        }
        if matches!(self.link_state, LinkState::Ready(_)) && (policy_changed || layout_changed) {
            self.refresh_current();
        }
    }

    fn libs_louis_ok(&self) -> bool {
        matches!(self.libs_louis, Some(Ok(())))
    }

    fn enable_link(&mut self, now: u64) {
        if !self.config.enabled {
            return;
        }
        if self.libs_ok() {
            match &self.link_state {
                LinkState::Disabled => {
                    self.dispatch_link(LinkEvent::Enable {
                        on: true,
                        libs_ok: true,
                        now_ms: now,
                    });
                }
                LinkState::Unavailable(_)
                | LinkState::Disconnected { .. }
                | LinkState::Lost { .. } => {
                    self.dispatch_link(LinkEvent::Refresh { now_ms: now });
                }
                LinkState::Connecting { .. } | LinkState::Ready(_) => {}
            }
        } else {
            let reason = self.lib_failure_reason();
            self.enter_unavailable(reason);
            if !matches!(self.libs_brl, Some(Ok(()))) || !matches!(self.libs_louis, Some(Ok(()))) {
                // Keep trying to load only if a library failed (not while still loading).
                if matches!(self.libs_brl, Some(Err(_))) || matches!(self.libs_louis, Some(Err(_)))
                {
                    self.request_loads();
                }
            }
        }
    }

    fn handle_control(&mut self, cmd: BrailleControl) {
        match cmd {
            BrailleControl::Pan { dir, step } => {
                if self.frame_state.is_flashing() {
                    return;
                }
                let Some(info) = self.ready_info() else {
                    return;
                };
                let Some(id) = self.frame_state.current() else {
                    return;
                };
                let Some(entry) = self.entries.get(&id) else {
                    return;
                };
                let Some((_key, translated)) = &entry.translated else {
                    return;
                };
                let cell_dots = info.display.cell_dots;
                let policy = self.layout_policy(&entry.presentation, cell_dots);
                let new_vp = pan_viewport(
                    &self.viewport,
                    translated,
                    &info.display,
                    &policy,
                    dir,
                    step,
                );
                self.viewport = new_vp;
                self.try_render_id(id);
            }
            BrailleControl::Refresh => {
                let now = self.clock.now_ms();
                match &self.link_state {
                    LinkState::Ready(_) => self.dispatch_link(LinkEvent::Refresh { now_ms: now }),
                    LinkState::Unavailable(_)
                    | LinkState::Disconnected { .. }
                    | LinkState::Lost { .. } => {
                        if self.libs_ok() {
                            self.dispatch_link(LinkEvent::Refresh { now_ms: now });
                        } else {
                            self.request_loads();
                        }
                    }
                    LinkState::Disabled => {
                        if self.config.enabled {
                            self.enable_link(now);
                        }
                    }
                    LinkState::Connecting { .. } => {}
                }
            }
        }
    }

    fn handle_show(&mut self, presentation: &BraillePresentation) {
        let now = self.clock.now_ms();
        let id = presentation.id;
        self.intern_presentation(presentation.clone());
        let (next, actions) = frame_step(
            self.frame_state,
            FrameEvent::Show {
                id,
                flash: presentation.flash,
                now_ms: now,
            },
        );
        self.frame_state = next;
        let mut cleared = false;
        for action in actions {
            match action {
                FrameAction::Display(pid) => {
                    if pid != id {
                        self.try_render_id(pid);
                    }
                }
                FrameAction::Clear => cleared = true,
                FrameAction::ArmTimer { .. } | FrameAction::CancelTimer => {}
            }
        }
        if cleared {
            self.clear_display();
        }
        if presentation.flash || self.frame_state.current() == Some(id) {
            self.try_render_id(id);
        }
    }

    fn handle_flash_timer(&mut self, now: u64) {
        let (next, actions) = frame_step(self.frame_state, FrameEvent::Timer { now_ms: now });
        self.frame_state = next;
        for action in actions {
            match action {
                FrameAction::Display(pid) => self.try_render_id(pid),
                FrameAction::Clear => self.clear_display(),
                FrameAction::ArmTimer { .. } | FrameAction::CancelTimer => {}
            }
        }
    }

    fn intern_presentation(&mut self, presentation: BraillePresentation) {
        let id = presentation.id;
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.presentation = presentation;
            return;
        }
        let protected_current = self.frame_state.current();
        let protected_restore = match self.frame_state {
            FrameStateEnum::Showing { restore, .. } => restore,
            FrameStateEnum::Empty => None,
        };
        while self.entries.len() >= MAX_PRESENTATIONS {
            let Some(old_id) = self.entry_order.pop_front() else {
                break;
            };
            if Some(old_id) == protected_current || Some(old_id) == protected_restore {
                self.entry_order.push_back(old_id);
                continue;
            }
            self.entries.remove(&old_id);
        }
        self.entry_order.push_back(id);
        self.entries.insert(
            id,
            Entry {
                presentation,
                translated: None,
                viewport: None,
            },
        );
    }

    fn handle_brl_event(&mut self, ev: BrlEvent) {
        let now = self.clock.now_ms();
        match ev {
            BrlEvent::Libs { libver, status } => {
                self.brl_ver = libver;
                self.libs_brl = Some(status);
                self.after_libs();
            }
            BrlEvent::Connected { generation, info } => {
                if generation == self.open_generation
                    && matches!(self.link_state, LinkState::Connecting { .. })
                {
                    self.connect_generation = generation;
                    self.dispatch_link(LinkEvent::Connected { info });
                } else if let Some(brl) = &self.brl {
                    brl.close(generation);
                }
            }
            BrlEvent::InvalidDisplay { generation } => {
                if generation == self.open_generation
                    && matches!(self.link_state, LinkState::Connecting { .. })
                {
                    // A zero/invalid display (for example an unplugged device reporting
                    // DISPLAY_SIZE [0,0]) during reconnect is transient: retry with backoff
                    // rather than entering terminal Unavailable.
                    self.dispatch_link(LinkEvent::Failed { now_ms: now });
                }
            }
            BrlEvent::EnterFailed { generation } => {
                if generation == self.open_generation
                    && matches!(self.link_state, LinkState::Ready(_))
                {
                    self.dispatch_link(LinkEvent::IoLost { now_ms: now });
                }
            }
            BrlEvent::IoLost { generation } => {
                if generation != self.open_generation {
                    return;
                }
                match &self.link_state {
                    LinkState::Ready(_) => {
                        self.dispatch_link(LinkEvent::IoLost { now_ms: now });
                    }
                    LinkState::Connecting { .. } => {
                        self.dispatch_link(LinkEvent::Failed { now_ms: now });
                    }
                    LinkState::Disabled
                    | LinkState::Unavailable(_)
                    | LinkState::Disconnected { .. }
                    | LinkState::Lost { .. } => {
                        if let Some(brl) = &self.brl {
                            brl.close(generation);
                        }
                    }
                }
            }
            BrlEvent::Resized { generation, info } => {
                if generation == self.open_generation
                    && matches!(self.link_state, LinkState::Ready(_))
                {
                    self.dispatch_link(LinkEvent::Resized { info });
                }
            }
            BrlEvent::Key { key, at_ms } => {
                let driver = self.ready_info().map(|info| info.driver);
                self.emit(&HelperMsg::Key { key, driver, at_ms });
            }
            BrlEvent::Route { cell, at_ms } => {
                if self.frame_state.is_flashing() {
                    return;
                }
                let Some(id) = self.frame_state.current() else {
                    return;
                };
                let Some((frame_id, frame)) = self.shown.as_ref() else {
                    return;
                };
                if *frame_id != id {
                    return;
                }
                let hit = frame.route(usize::try_from(cell).unwrap_or(usize::MAX));
                if hit != CellRoute::None {
                    self.emit(&HelperMsg::Route {
                        present: id,
                        hit,
                        at_ms,
                    });
                }
            }
            BrlEvent::RouteLine { cell: _ } => {}
            BrlEvent::Written {
                generation,
                id,
                epoch,
                cells,
            } => {
                if generation == self.open_generation
                    && matches!(self.link_state, LinkState::Ready(_))
                    && id.0 != 0
                {
                    self.emit(&HelperMsg::Shown { id, epoch, cells });
                }
            }
            BrlEvent::Pong => self.emit(&HelperMsg::Pong),
        }
    }

    fn handle_worker_event(&mut self, ev: WorkerEvent) {
        match ev {
            WorkerEvent::Libs { libver, status } => {
                self.louis_ver = libver;
                let was_ok = self.libs_louis_ok();
                self.libs_louis = Some(status);
                self.after_libs();
                if self.libs_louis_ok() && !was_ok && matches!(self.link_state, LinkState::Ready(_))
                {
                    self.refresh_current();
                }
            }
            WorkerEvent::Validated {
                generation,
                accepted,
                notices,
                cache_generation: _,
            } => {
                if generation != self.config_generation {
                    return;
                }
                for notice in notices {
                    self.emit(&HelperMsg::Notice { notice });
                }
                let changed = accepted != self.effective_overrides;
                self.effective_overrides = accepted.clone();
                if self.config.enabled {
                    self.config.table = accepted;
                }
                if changed {
                    self.keyed.clear();
                    if matches!(self.link_state, LinkState::Ready(_))
                        && matches!(self.frame_state, FrameStateEnum::Showing { .. })
                    {
                        self.refresh_current();
                    }
                }
            }
            WorkerEvent::Translated { seq, translated } => {
                let Some(expected) = self.expected_translate.as_ref() else {
                    return;
                };
                if expected.seq != seq || expected.id != translated.id {
                    return;
                }
                let Some(expected) = self.expected_translate.take() else {
                    return;
                };
                let cell_dots = self.current_cell_dots();
                let current_key = self
                    .entries
                    .get(&expected.id)
                    .map(|entry| self.key_for(&entry.presentation, cell_dots).0);
                if current_key.as_ref() == Some(&expected.key) {
                    if let Some(entry) = self.entries.get_mut(&expected.id)
                        && entry.presentation.id == translated.id
                        && entry.presentation.epoch == translated.epoch
                    {
                        entry.translated = Some((expected.key.clone(), translated.clone()));
                    }
                    self.key_cache_insert(expected.key, translated);
                    if self.frame_state.current() == Some(expected.id) {
                        self.try_render_id(expected.id);
                    }
                } else {
                    self.ensure_translation(expected.id);
                    if self.frame_state.current() == Some(expected.id) {
                        self.try_render_id(expected.id);
                    }
                }
            }
        }
    }

    fn after_libs(&mut self) {
        if !self.config.enabled {
            return;
        }
        let now = self.clock.now_ms();
        if self.libs_ok() {
            match &self.link_state {
                LinkState::Unavailable(_) => {
                    self.dispatch_link(LinkEvent::Refresh { now_ms: now });
                }
                LinkState::Disabled => self.enable_link(now),
                _ => {}
            }
            if !matches!(self.link_state, LinkState::Ready(_))
                && self.pending_retry
                && matches!(self.link_state, LinkState::Unavailable(_))
            {
                self.pending_retry = false;
                self.dispatch_link(LinkEvent::Refresh { now_ms: now });
            }
        } else if matches!(self.link_state, LinkState::Disabled)
            && (matches!(self.libs_brl, Some(Err(_))) || matches!(self.libs_louis, Some(Err(_))))
        {
            let reason = self.lib_failure_reason();
            self.enter_unavailable(reason);
        }
    }

    fn dispatch_link(&mut self, event: LinkEvent) {
        let old = self.link_state.clone();
        let (next, actions) = link_step(old.clone(), event);
        self.link_state = next.clone();
        for action in actions {
            self.apply_link_action(action);
        }
        if let LinkState::Unavailable(reason) = &next
            && !matches!(old, LinkState::Unavailable(_))
        {
            self.emit(&HelperMsg::Notice {
                notice: HelperNotice::Unavailable { reason: *reason },
            });
        }
    }

    fn apply_link_action(&mut self, action: LinkAction) {
        match action {
            LinkAction::Emit(wire) => {
                if matches!(wire, LinkWire::Disabled | LinkWire::Lost { .. }) {
                    self.clear_shown();
                }
                if matches!(wire, LinkWire::Disabled) {
                    self.frame_state = FrameStateEnum::Empty;
                    self.viewport_present = None;
                    self.last_displayed_regions = None;
                    self.expected_translate = None;
                }
                self.emit(&HelperMsg::State { link: wire });
            }
            LinkAction::OpenConnection { deadline_ms } => {
                self.generation_counter = self.generation_counter.saturating_add(1);
                self.open_generation = self.generation_counter;
                self.connect_generation = self.generation_counter;
                self.shown = None;
                if let Some(brl) = &self.brl {
                    brl.open(self.open_generation, deadline_ms);
                }
            }
            LinkAction::CloseHandle => {
                self.clear_shown();
                if let Some(brl) = &self.brl {
                    brl.close(self.open_generation);
                }
            }
            LinkAction::LeaveTtyAndClose => {
                self.clear_shown();
                if let Some(brl) = &self.brl {
                    brl.leave_and_close(self.open_generation);
                }
            }
            LinkAction::ResetBackoff | LinkAction::ScheduleTimer { at_ms: _ } => {}
            LinkAction::EnterTtyAndApplyKeys => {
                if let Some(brl) = &self.brl {
                    brl.enter_tty(self.open_generation, self.key_config());
                }
            }
            LinkAction::Redraw => {
                self.redraw_current();
            }
            LinkAction::ExitProcess => {
                self.exit_requested = true;
            }
        }
    }

    fn clear_shown(&mut self) {
        self.shown = None;
    }

    fn clear_display(&mut self) {
        self.shown = None;
        self.viewport_present = None;
        self.last_displayed_regions = None;
        let Some(info) = self.ready_info() else {
            return;
        };
        let count = usize::from(info.display.cols).saturating_mul(usize::from(info.display.rows));
        if let Some(brl) = &self.brl {
            brl.write(
                self.open_generation,
                PresentId(0),
                Epoch(0),
                vec![0_u8; count],
                None,
                None,
            );
        }
    }

    fn redraw_current(&mut self) {
        if !matches!(self.link_state, LinkState::Ready(_)) {
            return;
        }
        if let Some(id) = self.frame_state.current() {
            self.try_render_id(id);
        }
    }

    fn refresh_current(&mut self) {
        self.redraw_current();
    }

    fn mode_for_kind(kind: PresentKind) -> BrailleMode {
        match kind {
            PresentKind::Focus | PresentKind::Change | PresentKind::Info | PresentKind::Notice => {
                BrailleMode::Focus
            }
            PresentKind::Review => BrailleMode::Review,
            PresentKind::Browse => BrailleMode::Browse,
            PresentKind::Chooser => BrailleMode::Chooser,
            PresentKind::Prompt => BrailleMode::Prompt,
        }
    }

    fn layout_policy(&self, presentation: &BraillePresentation, cell_dots: u8) -> LayoutPolicy {
        LayoutPolicy::new(
            self.config.effective_dots(cell_dots),
            self.config.cursor,
            self.config.status_cells,
            self.config.display_size,
            Self::mode_for_kind(presentation.kind),
        )
    }

    fn key_for(
        &self,
        presentation: &BraillePresentation,
        cell_dots: u8,
    ) -> (PresentKey, TablePolicy) {
        let policy = TablePolicy::from_config(&self.config, cell_dots);
        let policy_key = PolicyKey {
            ui_lang: policy.ui_lang.clone(),
            overrides: policy
                .overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            computer: policy.computer,
            dots: policy.dots,
        };
        let source = SourceKind::Prose;
        let mut cursor_relevant = false;
        let mut regions = Vec::with_capacity(presentation.regions.len());
        for region in &presentation.regions {
            let lang = region
                .lang
                .clone()
                .unwrap_or_else(|| presentation.ui_lang.clone());
            let choice = policy.resolve(&lang, region.style, source);
            if choice.contracted {
                cursor_relevant = true;
            }
            regions.push(RegionKey {
                text: region.text.clone(),
                lang: region.lang.clone(),
                style: region.style,
                join: region.join,
                spans: region.route.spans().to_vec(),
            });
        }
        let key = PresentKey {
            ui_lang: presentation.ui_lang.clone(),
            policy: policy_key,
            regions,
            cursor: if cursor_relevant {
                presentation.cursor
            } else {
                None
            },
        };
        (key, policy)
    }

    fn key_cache_get(&self, key: &PresentKey) -> Option<&TranslatedPresentation> {
        self.keyed.iter().find(|(k, _)| k == key).map(|(_, t)| t)
    }

    fn key_cache_insert(&mut self, key: PresentKey, translated: TranslatedPresentation) {
        if let Some(pos) = self.keyed.iter().position(|(k, _)| *k == key) {
            self.keyed.remove(pos);
        }
        while self.keyed.len() >= MAX_KEYED_TRANSLATIONS {
            self.keyed.remove(0);
        }
        self.keyed.push((key, translated));
    }

    fn ensure_translation(&mut self, id: PresentId) {
        let Some(entry) = self.entries.get(&id) else {
            return;
        };
        let presentation = entry.presentation.clone();
        let cell_dots = self.current_cell_dots();
        let (key, policy) = self.key_for(&presentation, cell_dots);
        if let Some(entry) = self.entries.get(&id)
            && let Some((existing_key, _)) = &entry.translated
            && *existing_key == key
        {
            return;
        }
        if let Some(cached) = self.key_cache_get(&key).cloned() {
            let mut translated = cached;
            translated.id = presentation.id;
            translated.epoch = presentation.epoch;
            translated.kind = presentation.kind;
            translated.cursor = presentation.cursor;
            translated.selection = presentation.selection;
            translated.withheld = presentation.withheld;
            translated.flash = presentation.flash;
            translated.ui_lang = presentation.ui_lang.clone();
            if let Some(entry) = self.entries.get_mut(&id) {
                entry.translated = Some((key, translated));
            }
            return;
        }
        if !self.libs_louis_ok() {
            return;
        }
        let Some(worker) = &self.louis else {
            return;
        };
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        worker.post_translate(TranslateRequest {
            seq,
            presentation,
            policy,
            cache_generation: self.cache_generation,
        });
        self.expected_translate = Some(ExpectedTranslate { seq, id, key });
    }

    fn try_render_id(&mut self, id: PresentId) {
        let Some(info) = self.ready_info() else {
            return;
        };
        self.ensure_translation(id);
        let cell_dots = info.display.cell_dots;
        let Some(entry) = self.entries.get(&id) else {
            return;
        };
        let Some((stored_key, translated)) = entry.translated.clone() else {
            return;
        };
        let presentation = entry.presentation.clone();
        let current_key = self.key_for(&presentation, cell_dots).0;
        if stored_key != current_key {
            self.ensure_translation(id);
            return;
        }
        let entry_viewport = entry.viewport;
        let layout_policy = self.layout_policy(&presentation, cell_dots);
        if self.viewport_present != Some(id) {
            if let Some(vp) = entry_viewport {
                self.viewport = vp;
            } else if let Some(prev) = &self.last_displayed_regions {
                let current_regions: Vec<TranslatedRegion> =
                    translated.regions.iter().cloned().collect();
                if *prev != current_regions {
                    self.viewport = initial_viewport(&translated, &info.display, &layout_policy);
                }
            } else {
                self.viewport = initial_viewport(&translated, &info.display, &layout_policy);
            }
            self.viewport_present = Some(id);
        }
        let frame = layout(
            &translated,
            &self.viewport,
            &info.display,
            &layout_policy,
            &presentation.ui_lang,
        );
        let dots = self.config.effective_dots(cell_dots);
        let cells: Vec<u8> = frame.cells.iter().map(|c| c.mask()).collect();
        let cursor = match frame.cursor {
            CursorOut::Server { cell } => Some(cell),
            CursorOut::Overlay { .. } | CursorOut::None => None,
        };
        let fallback = if cursor.is_some() && !dots.is_six() {
            Some(0xC0)
        } else {
            None
        };
        if let Some(brl) = &self.brl {
            brl.write(
                self.open_generation,
                translated.id,
                translated.epoch,
                cells,
                cursor,
                fallback,
            );
        }
        self.shown = Some((id, frame));
        self.last_displayed_regions = Some(translated.regions.iter().cloned().collect());
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.viewport = Some(self.viewport);
        }
    }

    fn shutdown_workers(&mut self) {
        if let Some(mut brl) = self.brl.take() {
            brl.shutdown();
        }
        if let Some(mut louis) = self.louis.take() {
            louis.shutdown();
        }
    }
}
