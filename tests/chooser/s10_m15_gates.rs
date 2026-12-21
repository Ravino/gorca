// SPDX-License-Identifier: GPL-3.0-or-later
// S-10 M15 gates: CH4 cross-sink canary sweep (elements list, copy projection, clipboard read,
// history, tracing), CH5 info.clipboard 10k/4 MiB timing and privacy, SM-3 model-B 200-trial
// Shift+End then Ctrl+C equality, SM-5 Ctrl+C -> "copied" gorca-side latency.
//
// Appended to `crates/gorca-core/src/browse/tests.rs` by tests/chooser/run_s10.sh, after
// s10_find_ch4.rs, so it reuses the browse Rig and the S10 capture subscriber.

fn s10_gets(fx: &ReaderEffects) -> Vec<u64> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Clipboard(crate::ClipboardEffect::Get { req, .. }) = e {
                Some(*req)
            } else {
                None
            }
        })
        .collect()
}

fn s10_done(req: u64, result: Result<crate::ClipboardOutcome, crate::ClipError>) -> ReaderMsg {
    ReaderMsg::Background(crate::BackgroundMsg::Clipboard(crate::ClipboardMsg::Done {
        req,
        result,
    }))
}

fn s10_text_reply(req: u64, text: &str) -> ReaderMsg {
    let t = crate::ClipText::new(text.to_owned()).expect("fits");
    s10_done(req, Ok(crate::ClipboardOutcome::Text(t)))
}

fn s10_key_repeat(r: &mut Rig, cmd: CoreCmd, repeat: u8) -> ReaderEffects {
    r.now += Duration::from_millis(50);
    let ev = KeyEvent {
        keycode: 1,
        keysym: 1,
        unichar: 0,
        modifiers: Modifiers::empty(),
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::Command(cmd.id()),
            kind: PressKind::Press,
            repeat,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

fn s10_speak_id(fx: &ReaderEffects) -> Option<gorca_model::UttId> {
    fx.iter().find_map(|e| {
        if let ReaderEffect::Speak(s) = e {
            Some(s.utterance.id)
        } else {
            None
        }
    })
}

fn s10_last_spoken_text(r: &Rig) -> Option<String> {
    r.reader.cmd.last_spoken.as_ref().map(|u| {
        u.segments
            .iter()
            .map(|g| &*g.text)
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn s10_p99(mut samples: Vec<Duration>) -> (Duration, Duration, Duration) {
    samples.sort_unstable();
    let n = samples.len();
    let p50 = samples[n / 2];
    let p99 = samples[(n * 99 / 100).min(n - 1)];
    let max = samples[n - 1];
    (p50, p99, max)
}

// ---- CH4 page: heading, visible text, secret password field with canary, X-11 lines, a link ---

fn s10_ch4_page() -> Vec<DocDelta> {
    use gorca_model::sem::{Group, GroupMask, SemFlags, SemRole};
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Canary page"));
    let mut heading = block(src(2, Role::Heading, Some(1002)));
    heading.attrs.push((web_attrs::LEVEL, Arc::from("1")));
    let heading_text = run(3, "Visible heading line");
    let para = block(src(4, Role::Paragraph, Some(1004)));
    let before = run(5, "visible before");
    let mut rec = gorca_model::sem::SrcRecord::default();
    rec.sem.role = SemRole::TextBox;
    rec.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    rec.name = Some(Arc::from("Password"));
    rec.known = GroupMask::EMPTY.with(Group::Role).with(Group::Flags);
    let mut field = src(6, Role::TextEntry, Some(1006));
    field.rec = Some(Arc::new(rec));
    field.synth_role = SemRole::TextBox;
    field.name = Some(Arc::from("Password"));
    field.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    let secret_child = run(7, S10_CANARY);
    let after = run(8, " visible after");
    let mut link = src(9, Role::Link, Some(1009));
    link.states |= StateSet::FOCUSABLE;
    let link_text = run(10, "visible link");
    let prompt_para = block(src(11, Role::Paragraph, Some(1011)));
    let prompt = run(12, &format!("Password: {S10_CANARY}"));
    let token_para = block(src(13, Role::Paragraph, Some(1013)));
    let token = run(14, &format!("token = {S10_SECRET_TOKEN}"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            body,
            heading,
            heading_text,
            para,
            before,
            field,
            secret_child,
            after,
            link,
            link_text,
            prompt_para,
            prompt,
            token_para,
            token,
        ]),
        kids(1, &[2, 4, 11, 13]),
        kids(2, &[3]),
        kids(4, &[5, 6, 8, 9]),
        kids(6, &[7]),
        kids(9, &[10]),
        kids(11, &[12]),
        kids(13, &[14]),
        DocDelta::Settled { batch: 1 },
    ]
}

fn s10_ch4_events_offenders(events: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    let captured = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let canary = S10_CANARY.to_lowercase();
    let token = S10_SECRET_TOKEN.to_lowercase();
    captured
        .into_iter()
        .filter(|e| {
            let l = e.to_lowercase();
            l.contains(&canary) || l.contains(&token)
        })
        .collect()
}

fn s10_ch4_assert_said_clean(label: &str, said: &[String]) {
    let joined = said.join(" | ").to_lowercase();
    assert!(
        !joined.contains(&S10_CANARY.to_lowercase()),
        "{label}: canary spoken: {joined}"
    );
    assert!(
        !joined.contains(&S10_SECRET_TOKEN.to_lowercase()),
        "{label}: secret token spoken: {joined}"
    );
}

#[test]
fn s10_ch4_elements_list_chooser_and_filter_never_leak_the_canary() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = S10Capture {
        events: Arc::clone(&events),
    };
    let mut said_all: Vec<String> = Vec::new();
    let mut filter_speech: Vec<String> = Vec::new();
    tracing::subscriber::with_default(capture, || {
        let mut r = rig_with(s10_ch4_page());
        let _ = r.focus(1001);
        let fx = r.key(CoreCmd::BrowseElementsList);
        assert!(matches!(r.reader.mode(), Mode::Chooser { .. }));
        said_all.extend(spoken(&fx));
        // Headings -> links -> form fields.
        let fx = r.key(CoreCmd::ChooserCategoryNext);
        said_all.extend(spoken(&fx));
        let fx = r.key(CoreCmd::ChooserCategoryNext);
        said_all.extend(spoken(&fx));
        let form_said = spoken(&fx).join(" | ");
        assert!(form_said.contains("Password"), "{form_said}");
        assert!(!form_said.contains(S10_CANARY), "{form_said}");
        // Filter typed with the canary: nothing secret may be echoed or matched.
        for c in S10_CANARY.chars() {
            let fx = r.entry(c);
            filter_speech.extend(spoken(&fx));
        }
        let _ = r.reserved(ReservedKey::Cancel);
        // Speech history and the chooser entry list carry no canary.
        let hist = s10_history_text(&r);
        assert!(
            !hist.to_lowercase().contains(&S10_CANARY.to_lowercase()),
            "speech history leaked the canary: {hist:?}"
        );
    });
    let _ = s10_ch4_events_offenders(&events);
    said_all.extend(filter_speech.iter().cloned());
    s10_ch4_assert_said_clean("elements list", &said_all);
    let offenders = s10_ch4_events_offenders(&events);
    assert!(
        offenders.is_empty(),
        "canary in {} log events: {offenders:?}",
        offenders.len()
    );
    println!(
        "S10|CH4_ELEMENTS|PASS|0 canary in elements labels, category speech, filter speech, history and logs"
    );
}

#[test]
fn s10_ch4_copy_projection_and_clipboard_write_drop_secret_and_x11_lines() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = S10Capture {
        events: Arc::clone(&events),
    };
    let (text, said) = tracing::subscriber::with_default(capture, || {
        let mut r = rig_with(s10_ch4_page());
        let _ = r.focus(1001);
        let _ = r.key(CoreCmd::BrowseSelectAll);
        let fx = r.key(CoreCmd::BrowseCopy);
        let sets = clipboard_sets(&fx);
        assert_eq!(sets.len(), 1, "one copy write: {sets:?}");
        let (req, text) = sets[0].clone();
        let said = spoken(&fx);
        let fx = r.reader.handle(clip_written(req), r.now);
        assert!(
            spoken(&fx).iter().any(|s| s == "copied"),
            "copy done says copied: {:?}",
            spoken(&fx)
        );
        // The projection and the sink text carry visible text, never the canary or token.
        assert!(text.contains("Visible heading line"), "{text:?}");
        assert!(text.contains("visible before"), "{text:?}");
        assert!(text.contains("visible after"), "{text:?}");
        assert!(text.contains("visible link"), "{text:?}");
        assert!(!text.contains(S10_CANARY), "canary in copy text: {text:?}");
        assert!(
            !text.contains(S10_SECRET_TOKEN),
            "token in copy text: {text:?}"
        );
        assert!(
            !text.to_lowercase().contains("password:"),
            "X-11 prompt line in copy text: {text:?}"
        );
        let hist = s10_history_text(&r);
        assert!(
            !hist.to_lowercase().contains(&S10_CANARY.to_lowercase()),
            "history after copy: {hist:?}"
        );
        (text, said)
    });
    s10_ch4_assert_said_clean("copy", &said);
    let offenders = s10_ch4_events_offenders(&events);
    assert!(
        offenders.is_empty(),
        "canary in {} log events: {offenders:?}",
        offenders.len()
    );
    println!(
        "S10|CH4_COPY|PASS|0 canary/token/X-11 line in copy projection, clipboard Set text, speech, history or logs; copied_chars={}",
        text.chars().count()
    );
}

#[test]
fn s10_ch4_clipboard_read_is_sensitive_and_never_reaches_history_viewer_or_logs() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = S10Capture {
        events: Arc::clone(&events),
    };
    let r = tracing::subscriber::with_default(capture, || {
        let mut r = rig();
        let _ = r.focus(1002);
        let hist_base = r.reader.cmd.quick.history.items_len();
        let last_base = s10_last_spoken_text(&r);
        let fx = r.key(CoreCmd::InfoClipboard);
        let req = s10_gets(&fx)[0];
        let payload = format!("{S10_CANARY} {S10_SECRET_TOKEN}");
        let fx = r.reader.handle(s10_text_reply(req, &payload), r.now);
        assert_eq!(spoken(&fx), [payload.as_str()], "explicit read speaks it");
        let id = s10_speak_id(&fx).expect("spoken");
        assert!(
            r.reader.cmd.viewer_gate.is_private(id),
            "clipboard read must be hidden from the speech viewer"
        );
        assert_eq!(
            r.reader.cmd.quick.history.items_len(),
            hist_base,
            "clipboard read adds no history"
        );
        assert_eq!(
            s10_last_spoken_text(&r),
            last_base,
            "clipboard read never replaces repeat-last"
        );
        // The clipboard read never became repeat-last; speech.copy_last cannot write it.
        let fx = r.key(CoreCmd::SpeechCopyLast);
        for (_, text) in clipboard_sets(&fx) {
            assert!(
                !text.contains(S10_CANARY) && !text.contains(S10_SECRET_TOKEN),
                "speech.copy_last wrote clipboard content: {text:?}"
            );
        }
        for said in spoken(&fx) {
            assert!(
                !said.contains(S10_CANARY) && !said.contains(S10_SECRET_TOKEN),
                "speech.copy_last spoke clipboard content: {said:?}"
            );
        }
        // ClipText's Debug and the error types never carry content.
        let t = crate::ClipText::new(payload.clone()).unwrap();
        let dbg = format!("{t:?}");
        assert!(!dbg.contains(S10_CANARY), "ClipText Debug leaked: {dbg}");
        let err = crate::ClipError::TooLarge;
        assert!(!format!("{err:?} {err}").contains(S10_CANARY));
        r
    });
    let hist = s10_history_text(&r);
    assert!(
        !hist.to_lowercase().contains(&S10_CANARY.to_lowercase()),
        "history leaked the clipboard canary: {hist:?}"
    );
    let offenders = s10_ch4_events_offenders(&events);
    assert!(
        offenders.is_empty(),
        "canary in {} log events: {offenders:?}",
        offenders.len()
    );
    println!(
        "S10|CH4_CLIPBOARD_READ|PASS|0 canary in history, viewer, repeat-last, speech.copy_last, tracing and ClipText Debug"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_ch4_x5_sensitive_app_denylist_redacts_speech_and_mirror() {
    // X-5 (ADR-0002): a user-editable sensitive-app denylist matched on application identity.
    // X-5 landed in schema 6 (commit 962d411a); the gate is mandatory now, never a SKIP.
    let key = gorca_config::KeyId::of("security", "sensitive_apps")
        .expect("X-5: security.sensitive_apps must exist in the gorca-config schema");
    // The documented file syntax parses into the effective settings and patches the key.
    let loaded = gorca_config::load(
        Some("[security]\nsensitive_apps = [\"*x5-canary-app*\"]\n"),
        &gorca_config::Presets::default(),
    );
    assert!(
        loaded.file_ok,
        "X-5 settings file must parse: {:?}",
        loaded.diags
    );
    assert!(
        loaded.patch.contains(key),
        "security.sensitive_apps must be accepted as a config key"
    );
    assert_eq!(
        gorca_config::get_value(&loaded.settings, key),
        gorca_config::Value::StrList(vec!["*x5-canary-app*".to_owned()]),
        "the parsed denylist must carry the pattern"
    );

    use gorca_connector_api::{
        BackendOp, BackendReply, Connector, ConnectorCtx, ConnectorError, ScopeKey,
    };
    type AppEntry = (
        gorca_model::AppId,
        std::sync::Arc<gorca_connector_api::AppPort>,
    );
    #[derive(Clone, Default)]
    struct X5Handle {
        apps: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, AppEntry>>>,
        ready: std::sync::Arc<tokio::sync::Notify>,
    }
    impl X5Handle {
        async fn wait_app(&self, scope: &str) -> gorca_model::AppId {
            loop {
                let notified = self.ready.notified();
                if let Some((app, _)) = self
                    .apps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(scope)
                    .cloned()
                {
                    return app;
                }
                notified.await;
            }
        }
        fn key(&self, scope: &str, local: u64) -> Option<gorca_model::NodeKey> {
            self.apps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(scope)
                .map(|(app, _)| gorca_model::NodeKey {
                    app: *app,
                    local: gorca_model::LocalId(local),
                })
        }
        fn focus(&self, scope: &str, local: u64) {
            if let Some(node) = self.key(scope, local)
                && let Some((_, port)) = self
                    .apps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(scope)
                    .cloned()
            {
                port.push(gorca_model::NodeEvent::FocusChanged { node });
            }
        }
    }
    struct X5Connector {
        apps: Vec<(String, Vec<(u64, gorca_model::Role, String)>)>,
        handle: X5Handle,
    }
    impl Connector for X5Connector {
        fn kind(&self) -> gorca_model::ConnectorKind {
            gorca_model::ConnectorKind::Fake
        }
        fn run(
            self: Box<Self>,
            ctx: ConnectorCtx,
        ) -> gorca_rt::BoxFuture<'static, Result<(), ConnectorError>> {
            Box::pin(async move {
                let mut tasks = gorca_rt::TaskSet::new(ctx.shutdown.child_token());
                for (scope, nodes) in self.apps {
                    let info = gorca_model::AppInfo {
                        toolkit: std::sync::Arc::from("scripted"),
                        app_name: std::sync::Arc::from(scope.as_str()),
                        pid: None,
                        connector_kind: gorca_model::ConnectorKind::Fake,
                        verified_shell: false,
                        dump_complete: false,
                        exe: None,
                        text_unit: gorca_model::TextUnit::Scalar,
                        text_insert_slack: 0,
                        edit_quirks: gorca_model::EditQuirks::default(),
                        page_events_settle_ms: 0,
                        web_engine: gorca_model::WebEngine::None,
                        root: None,
                        sem_tables: None,
                    };
                    let deadline =
                        gorca_rt::Deadline::for_class(&ctx.clock, gorca_rt::BudgetClass::Startup);
                    let mut port = ctx
                        .registry
                        .announce(
                            ScopeKey(std::sync::Arc::from(scope.as_str())),
                            info.clone(),
                            gorca_connector_api::AppIdentity::default(),
                            deadline,
                        )
                        .await
                        .map_err(|e| ConnectorError::Startup(e.to_string()))?;
                    let (_tx, closed) = gorca_rt::mpsc::channel(1);
                    let mut requests = std::mem::replace(&mut port.requests, closed);
                    let app = port.app;
                    let port = std::sync::Arc::new(port);
                    // A real connector sends Appeared once the app root answers; without it the
                    // app actor never evaluates X-5.
                    let _ = port.lifecycle(gorca_model::AppLifecycle::Appeared(info));
                    self.handle
                        .apps
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(scope.clone(), (app, std::sync::Arc::clone(&port)));
                    self.handle.ready.notify_waiters();
                    tasks.spawn("x5-app", async move {
                        while let Some(req) = requests.recv().await {
                            let r = match &req.op {
                                BackendOp::Fetch { node, .. } => nodes
                                    .iter()
                                    .find(|(id, _, _)| *id == node.local.0)
                                    .map(|(_, role, name)| {
                                        let snap = gorca_model::NodeSnapshot::new(
                                            gorca_model::NodeKey {
                                                app,
                                                local: node.local,
                                            },
                                            gorca_model::Freshness::Defunct,
                                        )
                                        .with_name(Some(std::sync::Arc::from(name.as_str())))
                                        .with_have(gorca_model::PropMask::PRESENT)
                                        .with_test_source(*role, gorca_model::StateSet::empty());
                                        BackendReply::Node(std::sync::Arc::new(snap))
                                    })
                                    .ok_or(gorca_connector_api::BackendError::Gone),
                                _ => Err(gorca_connector_api::BackendError::NotSupported),
                            };
                            let _ = req.reply.send(r);
                        }
                    });
                }
                ctx.shutdown.cancelled().await;
                tasks.shutdown(std::time::Duration::from_millis(200)).await;
                Ok(())
            })
        }
    }

    const CANARY: &str = "x5-canary-9e7b3c";
    #[derive(Debug, Default)]
    struct X5Speech(std::sync::Mutex<Vec<String>>);
    impl crate::SpeechOut for X5Speech {
        fn submit(&self, u: gorca_model::Utterance) {
            let text = u
                .segments
                .iter()
                .map(|s| &*s.text)
                .collect::<Vec<_>>()
                .join(" ");
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(text);
        }
        fn notify_epoch(&self) {}
    }
    /// The speech-history privacy mark the Reader passes with every spoken node: a secret
    /// utterance (ADR-0034 S-3/S-4) is refused by history, the viewer, repeat and copy.
    #[derive(Debug, Default)]
    struct X5Present(std::sync::Mutex<Vec<(String, bool)>>);
    impl crate::PresentationSink for X5Present {
        fn record(&self, text: &str, secret: bool) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((text.to_owned(), secret));
        }
    }
    let speech = Arc::new(X5Speech::default());
    let present = Arc::new(X5Present::default());
    let mut core = crate::Core::new(crate::CoreConfig::default())
        .with_speech(Arc::clone(&speech) as Arc<dyn crate::SpeechOut>)
        .with_presentation_sink(Arc::clone(&present) as Arc<dyn crate::PresentationSink>);
    let cell = core.settings_cell();
    let registry = core.connector_registrar(gorca_model::ConnectorId(1));
    let mirrors = core.mirrors();
    let shutdown = gorca_rt::CancellationToken::new();
    let core_task = tokio::spawn(core.run(shutdown.clone()));
    // The Reader publishes its startup snapshot (defaults) when its lane starts; install the
    // loaded user settings after that, before any application announces.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cell.store(Arc::new(loaded.settings));
    let handle = X5Handle::default();
    let conn = X5Connector {
        apps: vec![
            (
                "x5-canary-app".to_owned(),
                vec![
                    (1, gorca_model::Role::Heading, CANARY.to_owned()),
                    (2, gorca_model::Role::StaticText, CANARY.to_owned()),
                ],
            ),
            (
                "ordinary-app".to_owned(),
                vec![(
                    1,
                    gorca_model::Role::StaticText,
                    "ordinary visible text".to_owned(),
                )],
            ),
        ],
        handle: handle.clone(),
    };
    let ctx = ConnectorCtx {
        id: gorca_model::ConnectorId(1),
        registry,
        shutdown: shutdown.clone(),
        clock: gorca_rt::Clock::System,
    };
    let conn_task = tokio::spawn(Box::new(conn).run(ctx));
    handle.wait_app("x5-canary-app").await;
    handle.wait_app("ordinary-app").await;

    // Focus a node of the sensitive application: its mirror snapshot is marked secret through
    // the shared secret mechanism.
    handle.focus("x5-canary-app", 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let n = speech
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if n >= 1 || tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let said = speech
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        !said.is_empty(),
        "the sensitive app focus must still produce speech"
    );
    let key = handle.key("x5-canary-app", 1).expect("sensitive node key");
    let snap = mirrors
        .lookup(key)
        .hit()
        .expect("sensitive snapshot")
        .clone();
    assert!(snap.is_sensitive(), "X-5 snapshot must be sensitive");
    assert!(
        snap.sem()
            .entry
            .as_ref()
            .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)),
        "X-5 fused entry must carry SECRET"
    );
    // S-7/PR-0: immediate speech may present names the mirror exposes, but the utterance is
    // marked secret so speech history, the viewer, repeat and copy refuse it.
    {
        let seen = present
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            seen.iter().any(|(_, secret)| *secret),
            "X-5 focus utterance must be marked secret for speech history: {seen:?}"
        );
    }

    // Negative control: an ordinary application is not affected by the denylist.
    handle.focus("ordinary-app", 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let said = speech
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if said.iter().any(|l| l.contains("ordinary visible text"))
            || tokio::time::Instant::now() > deadline
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let said = speech
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        said.iter().any(|l| l.contains("ordinary visible text")),
        "ordinary app must still speak its text: {said:?}"
    );
    {
        let seen = present
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            seen.iter()
                .any(|(text, secret)| !*secret && text.contains("ordinary visible text")),
            "ordinary app utterance must not be marked secret: {seen:?}"
        );
    }
    let ok = handle.key("ordinary-app", 1).expect("ordinary node key");
    let ordinary = mirrors.lookup(ok).hit().expect("ordinary snapshot").clone();
    assert!(
        !ordinary.is_sensitive(),
        "ordinary app must not be forced secret"
    );

    shutdown.cancel();
    assert_eq!(core_task.await.unwrap(), Ok(()));
    assert!(conn_task.await.unwrap().is_ok());
    println!(
        "S10|CH4_X5|PASS|key=security.sensitive_apps parsed; sensitive-app snapshot+entry SECRET; speech utterance marked secret; ordinary control visible"
    );
}

// ---- CH4 X-6: a modal dialog with a password excludes its whole subtree from every sink ------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_ch4_x6_modal_prompt_subtree_is_secret_at_core_pipeline() {
    // X-6 (ADR-0002): a modal dialog containing a password field excludes the whole dialog
    // subtree; a password outside a modal dialog only marks itself. This gate drives the real
    // Core connector -> app actor -> fusion -> mirror -> Reader presentation path.
    use gorca_connector_api::{
        BackendError, BackendOp, BackendReply, Connector, ConnectorCtx, ConnectorError, ScopeKey,
    };
    use gorca_model::sem::SemFlags;
    use std::sync::Arc;

    type AppEntry = (
        gorca_model::AppId,
        Arc<gorca_connector_api::AppPort>,
    );
    #[derive(Clone, Default)]
    struct X6Handle {
        apps: Arc<Mutex<std::collections::HashMap<String, AppEntry>>>,
        ready: Arc<tokio::sync::Notify>,
    }
    impl X6Handle {
        async fn wait_app(&self, scope: &str) -> gorca_model::AppId {
            loop {
                let notified = self.ready.notified();
                if let Some((app, _)) = self
                    .apps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(scope)
                    .cloned()
                {
                    return app;
                }
                notified.await;
            }
        }
        fn key(&self, scope: &str, local: u64) -> Option<gorca_model::NodeKey> {
            self.apps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(scope)
                .map(|(app, _)| gorca_model::NodeKey {
                    app: *app,
                    local: gorca_model::LocalId(local),
                })
        }
        fn focus(&self, scope: &str, local: u64) {
            if let Some(node) = self.key(scope, local)
                && let Some((_, port)) = self
                    .apps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(scope)
                    .cloned()
            {
                port.push(gorca_model::NodeEvent::FocusChanged { node });
            }
        }
    }

    #[derive(Clone)]
    struct NodeDef {
        id: u64,
        parent: Option<u64>,
        role: gorca_model::Role,
        states: gorca_model::StateSet,
        name: &'static str,
    }

    fn snap_of(
        app: gorca_model::AppId,
        n: &NodeDef,
    ) -> Arc<gorca_model::NodeSnapshot> {
        let key = gorca_model::NodeKey {
            app,
            local: gorca_model::LocalId(n.id),
        };
        let parent = n.parent.map(|p| gorca_model::NodeKey {
            app,
            local: gorca_model::LocalId(p),
        });
        Arc::new(
            gorca_model::NodeSnapshot::new(
                key,
                gorca_model::Freshness::Fresh {
                    at: std::time::Instant::now(),
                },
            )
            .with_name(Some(Arc::from(n.name)))
            .with_parent(parent)
            .with_have(
                gorca_model::PropMask::PRESENT
                    | gorca_model::PropMask::NAME
                    | gorca_model::PropMask::ROLE
                    | gorca_model::PropMask::STATES,
            )
            .with_test_source(
                n.role,
                n.states | gorca_model::StateSet::SHOWING | gorca_model::StateSet::VISIBLE,
            ),
        )
    }

    fn reply_for(
        app: gorca_model::AppId,
        nodes: &[NodeDef],
        op: &BackendOp,
    ) -> Result<BackendReply, BackendError> {
        match op {
            BackendOp::Fetch { node, .. } => nodes
                .iter()
                .find(|n| n.id == node.local.0)
                .map(|n| BackendReply::Node(snap_of(app, n)))
                .ok_or(BackendError::Gone),
            BackendOp::Ancestry {
                node, max_depth, ..
            } => {
                let mut out = Vec::new();
                let mut cur = nodes.iter().find(|n| n.id == node.local.0);
                for _ in 0..=usize::from(*max_depth) {
                    let Some(n) = cur else { break };
                    out.push(snap_of(app, n));
                    cur = n.parent.and_then(|p| nodes.iter().find(|x| x.id == p));
                }
                Ok(BackendReply::Subtree(gorca_model::SnapshotBatch::new(out)))
            }
            BackendOp::ChildSnapshots { node, range, .. } => {
                let kids: Vec<_> = nodes
                    .iter()
                    .filter(|n| n.parent == Some(node.local.0))
                    .skip(range.start as usize)
                    .take(range.end.saturating_sub(range.start) as usize)
                    .map(|n| snap_of(app, n))
                    .collect();
                Ok(BackendReply::Subtree(gorca_model::SnapshotBatch::new(kids)))
            }
            BackendOp::Siblings {
                parent,
                node,
                before,
                after,
                ..
            } => {
                let kids: Vec<_> = nodes
                    .iter()
                    .filter(|n| n.parent == Some(parent.local.0))
                    .collect();
                let idx = kids.iter().position(|n| n.id == node.local.0).unwrap_or(0);
                let start = idx.saturating_sub(*before as usize);
                let end = (idx + 1 + *after as usize).min(kids.len());
                let out: Vec<_> = kids[start..end]
                    .iter()
                    .map(|n| snap_of(app, n))
                    .collect();
                Ok(BackendReply::Subtree(gorca_model::SnapshotBatch::new(out)))
            }
            BackendOp::Subtree { root, max_nodes } => {
                let mut out = Vec::new();
                let mut stack = vec![root.local.0];
                let mut truncated = false;
                while let Some(id) = stack.pop() {
                    if out.len() >= *max_nodes as usize {
                        truncated = true;
                        break;
                    }
                    if let Some(n) = nodes.iter().find(|n| n.id == id) {
                        out.push(snap_of(app, n));
                        for k in nodes.iter().filter(|n| n.parent == Some(id)) {
                            stack.push(k.id);
                        }
                    }
                }
                let mut b = gorca_model::SnapshotBatch::new(out);
                b.truncated = truncated;
                Ok(BackendReply::Subtree(b))
            }
            BackendOp::CacheDump { max_nodes } => {
                let out: Vec<_> = nodes
                    .iter()
                    .take(*max_nodes as usize)
                    .map(|n| snap_of(app, n))
                    .collect();
                Ok(BackendReply::Subtree(gorca_model::SnapshotBatch::new(out)))
            }
            BackendOp::Probe => Ok(BackendReply::ActionDone),
            _ => Err(BackendError::NotSupported),
        }
    }

    struct X6Connector {
        scope: String,
        nodes: Vec<NodeDef>,
        handle: X6Handle,
    }
    impl Connector for X6Connector {
        fn kind(&self) -> gorca_model::ConnectorKind {
            gorca_model::ConnectorKind::Fake
        }
        fn run(
            self: Box<Self>,
            ctx: ConnectorCtx,
        ) -> gorca_rt::BoxFuture<'static, Result<(), ConnectorError>> {
            Box::pin(async move {
                let mut tasks = gorca_rt::TaskSet::new(ctx.shutdown.child_token());
                let scope = self.scope.clone();
                let info = gorca_model::AppInfo {
                    toolkit: Arc::from("scripted"),
                    app_name: Arc::from(scope.as_str()),
                    pid: None,
                    connector_kind: gorca_model::ConnectorKind::Fake,
                    verified_shell: false,
                    dump_complete: true,
                    exe: None,
                    text_unit: gorca_model::TextUnit::Scalar,
                    text_insert_slack: 0,
                    edit_quirks: gorca_model::EditQuirks::default(),
                    page_events_settle_ms: 0,
                    web_engine: gorca_model::WebEngine::None,
                    root: None,
                    sem_tables: None,
                };
                let deadline =
                    gorca_rt::Deadline::for_class(&ctx.clock, gorca_rt::BudgetClass::Startup);
                let mut port = ctx
                    .registry
                    .announce(
                        ScopeKey(Arc::from(scope.as_str())),
                        info.clone(),
                        gorca_connector_api::AppIdentity::default(),
                        deadline,
                    )
                    .await
                    .map_err(|e| ConnectorError::Startup(e.to_string()))?;
                let (_tx, closed) = gorca_rt::mpsc::channel(1);
                let mut requests = std::mem::replace(&mut port.requests, closed);
                let app = port.app;
                let port = Arc::new(port);
                let _ = port.lifecycle(gorca_model::AppLifecycle::Appeared(info));
                // A cache dump / initial push carries the whole dialog tree into the app actor.
                let snaps: Vec<_> = self.nodes.iter().map(|n| snap_of(app, n)).collect();
                let _ = port.push_snapshot(gorca_model::SnapshotBatch::new(snaps));
                self.handle
                    .apps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(scope.clone(), (app, Arc::clone(&port)));
                self.handle.ready.notify_waiters();
                let nodes = self.nodes.clone();
                tasks.spawn("x6-app", async move {
                    while let Some(req) = requests.recv().await {
                        let r = reply_for(app, &nodes, &req.op);
                        let _ = req.reply.send(r);
                    }
                });
                ctx.shutdown.cancelled().await;
                tasks.shutdown(std::time::Duration::from_millis(200)).await;
                Ok(())
            })
        }
    }

    const CANARY: &str = "x6-modal-canary-7c4d1e";
    let nodes = vec![
        NodeDef {
            id: 1,
            parent: None,
            role: gorca_model::Role::Dialog,
            states: gorca_model::StateSet::MODAL,
            name: "Unlock",
        },
        NodeDef {
            id: 2,
            parent: Some(1),
            role: gorca_model::Role::Heading,
            states: gorca_model::StateSet::empty(),
            name: "Enter password",
        },
        NodeDef {
            id: 3,
            parent: Some(1),
            role: gorca_model::Role::PasswordEntry,
            states: gorca_model::StateSet::EDITABLE | gorca_model::StateSet::FOCUSABLE,
            name: "Password",
        },
        NodeDef {
            id: 4,
            parent: Some(1),
            role: gorca_model::Role::StaticText,
            states: gorca_model::StateSet::empty(),
            name: CANARY,
        },
        NodeDef {
            id: 5,
            parent: None,
            role: gorca_model::Role::StaticText,
            states: gorca_model::StateSet::empty(),
            name: "outside-visible",
        },
        NodeDef {
            id: 6,
            parent: None,
            role: gorca_model::Role::Dialog,
            states: gorca_model::StateSet::empty(),
            name: "Palette",
        },
        NodeDef {
            id: 7,
            parent: Some(6),
            role: gorca_model::Role::PasswordEntry,
            states: gorca_model::StateSet::EDITABLE,
            name: "Search",
        },
        NodeDef {
            id: 8,
            parent: Some(6),
            role: gorca_model::Role::StaticText,
            states: gorca_model::StateSet::empty(),
            name: "palette-visible",
        },
    ];

    #[derive(Debug, Default)]
    struct X6Speech(Mutex<Vec<String>>);
    impl crate::SpeechOut for X6Speech {
        fn submit(&self, u: gorca_model::Utterance) {
            let text = u
                .segments
                .iter()
                .map(|s| &*s.text)
                .collect::<Vec<_>>()
                .join(" ");
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(text);
        }
        fn notify_epoch(&self) {}
    }
    #[derive(Debug, Default)]
    struct X6Present(Mutex<Vec<(String, bool)>>);
    impl crate::PresentationSink for X6Present {
        fn record(&self, text: &str, secret: bool) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((text.to_owned(), secret));
        }
    }
    let speech = Arc::new(X6Speech::default());
    let present = Arc::new(X6Present::default());
    let mut core = crate::Core::new(crate::CoreConfig::default())
        .with_speech(Arc::clone(&speech) as Arc<dyn crate::SpeechOut>)
        .with_presentation_sink(Arc::clone(&present) as Arc<dyn crate::PresentationSink>);
    let registry = core.connector_registrar(gorca_model::ConnectorId(1));
    let mirrors = core.mirrors();
    let shutdown = gorca_rt::CancellationToken::new();
    let core_task = tokio::spawn(core.run(shutdown.clone()));
    let handle = X6Handle::default();
    let conn = X6Connector {
        scope: "x6-modal-app".to_owned(),
        nodes: nodes.clone(),
        handle: handle.clone(),
    };
    let ctx = ConnectorCtx {
        id: gorca_model::ConnectorId(1),
        registry,
        shutdown: shutdown.clone(),
        clock: gorca_rt::Clock::System,
    };
    let conn_task = tokio::spawn(Box::new(conn).run(ctx));
    handle.wait_app("x6-modal-app").await;

    // Wait for fusion to mark the modal dialog subtree SECRET in the mirror.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let ready = (1..=4).all(|id| {
            handle
                .key("x6-modal-app", id)
                .and_then(|k| mirrors.lookup(k).hit())
                .is_some_and(|s| {
                    s.is_sensitive()
                        && s.sem()
                            .entry
                            .as_ref()
                            .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET))
                })
        });
        if ready || tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    for id in 1..=4 {
        let key = handle.key("x6-modal-app", id).expect("modal node key");
        let snap = mirrors.lookup(key).hit().expect("modal node snapshot");
        assert!(
            snap.is_sensitive(),
            "X-6 modal node {id} must be secret; got {snap:?}"
        );
        assert!(
            snap.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET)),
            "X-6 modal node {id} fused entry must carry SECRET"
        );
    }
    for id in [5, 6, 8] {
        let key = handle.key("x6-modal-app", id).expect("visible node key");
        let snap = mirrors.lookup(key).hit().expect("visible node snapshot");
        assert!(
            !snap.is_sensitive(),
            "X-6 node {id} outside the modal password dialog must stay visible"
        );
        assert!(
            snap.sem()
                .entry
                .as_ref()
                .is_none_or(|e| !e.sem.flags.contains(SemFlags::SECRET)),
            "X-6 node {id} fused entry must not carry SECRET"
        );
    }
    // A password outside a modal dialog is secret itself (native password role), not its siblings.
    let p7 = handle.key("x6-modal-app", 7).expect("non-modal password key");
    assert!(
        mirrors
            .lookup(p7)
            .hit()
            .is_some_and(|s| s.is_sensitive()),
        "the non-modal dialog password stays secret"
    );

    // Focus the canary static text inside the modal dialog: the utterance must be marked secret
    // for speech history, viewer, repeat and copy (PR-0 still allows speech itself).
    handle.focus("x6-modal-app", 4);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let seen = present
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.iter().any(|(_, secret)| *secret) || tokio::time::Instant::now() > deadline {
            break;
        }
        drop(seen);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let seen = present
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        seen.iter().any(|(_, secret)| *secret),
        "X-6 focus utterance inside the modal dialog must be marked secret: {seen:?}"
    );
    assert!(
        seen.iter()
            .all(|(text, secret)| *secret || !text.contains(CANARY)),
        "a non-secret presentation leaked the modal canary: {seen:?}"
    );
    let said = speech
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        !said.is_empty(),
        "the modal dialog child must still produce speech"
    );

    // Negative control: a static text sibling in a non-modal dialog speaks normally.
    handle.focus("x6-modal-app", 8);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let seen = present
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen
            .iter()
            .any(|(text, secret)| !*secret && text.contains("palette-visible"))
            || tokio::time::Instant::now() > deadline
        {
            break;
        }
        drop(seen);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let seen = present
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        seen.iter()
            .any(|(text, secret)| !*secret && text.contains("palette-visible")),
        "non-modal dialog sibling must speak as non-secret: {seen:?}"
    );

    shutdown.cancel();
    assert_eq!(core_task.await.unwrap(), Ok(()));
    assert!(conn_task.await.unwrap().is_ok());
    println!(
        "S10|CH4_X6|PASS|modal subtree nodes 1..=4 SECRET in mirror; outside/non-modal 5,6,8 visible; password 7 secret; focus utterance marked secret; non-modal sibling speaks normally"
    );
}

// ---- CH5: info.clipboard 10k and 4 MiB boundary timing, first speech, privacy, over-limit ------

#[test]
fn s10_ch5_info_clipboard_10k_and_4mib_first_speech_latency_and_privacy() {
    const TRIALS: usize = 40;
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = S10Capture {
        events: Arc::clone(&events),
    };
    let text10k = "abcdefghij".repeat(1000);
    let full4m = "m".repeat(crate::clipboard::MAX_CLIP_BYTES);
    let mut samples10k: Vec<Duration> = Vec::with_capacity(TRIALS);
    let mut samples4m: Vec<Duration> = Vec::with_capacity(TRIALS);
    tracing::subscriber::with_default(capture, || {
        let mut r = rig();
        let _ = r.focus(1002);
        let hist_base = r.reader.cmd.quick.history.items_len();
        let last_base = s10_last_spoken_text(&r);
        for i in 0..TRIALS {
            let t0 = Instant::now();
            let fx = r.key(CoreCmd::InfoClipboard);
            let req = s10_gets(&fx)[0];
            let fx = r.reader.handle(s10_text_reply(req, &text10k), r.now);
            samples10k.push(t0.elapsed());
            let said = spoken(&fx);
            assert_eq!(said, ["clipboard: 1 line, 10000 characters"], "trial {i}");
            let id = s10_speak_id(&fx).expect("spoken");
            assert!(r.reader.cmd.viewer_gate.is_private(id), "viewer hidden");
            assert_eq!(
                r.reader.cmd.quick.history.items_len(),
                hist_base,
                "no history"
            );
            assert_eq!(s10_last_spoken_text(&r), last_base, "not repeatable");
        }
        // Second press (x2, command repeat 2) speaks the whole 10k text.
        let fx = s10_key_repeat(&mut r, CoreCmd::InfoClipboard, 2);
        let req = s10_gets(&fx)[0];
        let fx = r.reader.handle(s10_text_reply(req, &text10k), r.now);
        assert_eq!(spoken(&fx), vec![text10k.clone()]);
        let id = s10_speak_id(&fx).expect("spoken");
        assert!(r.reader.cmd.viewer_gate.is_private(id), "x2 viewer hidden");
        assert_eq!(r.reader.cmd.quick.history.items_len(), hist_base);
        assert_eq!(s10_last_spoken_text(&r), last_base);

        for i in 0..TRIALS {
            let t0 = Instant::now();
            let fx = r.key(CoreCmd::InfoClipboard);
            let req = s10_gets(&fx)[0];
            let fx = r.reader.handle(s10_text_reply(req, &full4m), r.now);
            samples4m.push(t0.elapsed());
            let said = spoken(&fx);
            assert_eq!(said, ["clipboard: 1 line, 4194304 characters"], "trial {i}");
            let id = s10_speak_id(&fx).expect("spoken");
            assert!(r.reader.cmd.viewer_gate.is_private(id), "viewer hidden");
            assert_eq!(
                r.reader.cmd.quick.history.items_len(),
                hist_base,
                "no history"
            );
            assert_eq!(s10_last_spoken_text(&r), last_base, "not repeatable");
        }
        // Over 4 MiB: ClipText refuses (TooLarge); SF-11 keeps TooLarge out of the
        // "unavailable" class, so the read path fails cleanly with "clipboard read failed",
        // without speaking or storing the payload.
        let over = format!(
            "S10OVERLIMIT{}",
            "o".repeat(crate::clipboard::MAX_CLIP_BYTES)
        );
        assert_eq!(crate::ClipText::new(over), Err(crate::ClipError::TooLarge));
        let fx = r.key(CoreCmd::InfoClipboard);
        let req = s10_gets(&fx)[0];
        let fx = r
            .reader
            .handle(s10_done(req, Err(crate::ClipError::TooLarge)), r.now);
        assert_eq!(spoken(&fx), ["clipboard read failed"]);
        // The clean failure may be remembered as an error notice, but never the payload.
        let hist = s10_history_text(&r).to_lowercase();
        assert!(
            !hist.contains("s10overlimit"),
            "over-limit payload in history: {hist}"
        );
        if let Some(u) = &r.reader.cmd.last_spoken {
            let s: String = u.segments.iter().map(|g| &*g.text).collect();
            assert!(
                !s.to_lowercase().contains("s10overlimit"),
                "payload in last_spoken: {s}"
            );
        }
    });
    let offenders = s10_ch4_events_offenders(&events);
    assert!(
        offenders.is_empty(),
        "clipboard text in {} log events: {offenders:?}",
        offenders.len()
    );
    let (p50_10k, p99_10k, max_10k) = s10_p99(samples10k);
    let (p50_4m, p99_4m, max_4m) = s10_p99(samples4m);
    assert!(
        p99_10k <= Duration::from_millis(250) && p99_4m <= Duration::from_millis(250),
        "first speech p99 over 250 ms: 10k {p99_10k:?}, 4MiB {p99_4m:?}"
    );
    println!(
        "S10|CH5|PASS|core_first_speech trials={TRIALS} 10k_p50_us={} 10k_p99_us={} 4mib_p50_us={} 4mib_p99_us={} over_4mib=TooLarge->clipboard_read_failed no_history_viewer_last_spoken logs=0",
        p50_10k.as_micros(),
        p99_10k.as_micros(),
        p50_4m.as_micros(),
        p99_4m.as_micros()
    );
    let _ = (max_10k, max_4m);
}

// ---- SM-3 / SM-5: model B (virtual selection), Shift+End then Ctrl+C at 5 ms spacing ---------

fn s10_send_cmd(
    r: &mut Rig,
    cmd: CoreCmd,
    keysym: u32,
    mods: Modifiers,
    dt_ms: u64,
) -> ReaderEffects {
    r.now += Duration::from_millis(dt_ms);
    let ev = KeyEvent {
        keycode: if cmd == CoreCmd::BrowseCopy { 54 } else { 1 },
        keysym,
        unichar: if keysym == 0x63 { 0x63 } else { 0 },
        modifiers: mods,
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::Command(cmd.id()),
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

#[test]
fn s10_sm3_model_b_shift_end_then_ctrl_c_at_5ms_equals_projection_200_of_200() {
    const TRIALS: usize = 200;
    let mut equal = 0usize;
    let mut lengths: Vec<usize> = Vec::new();
    for trial in 0..TRIALS {
        let mut r = rig();
        let _ = r.focus(1002);
        assert_eq!(
            r.reader.web.as_ref().expect("browse state").model,
            crate::browse::SelectionModel::Virtual,
            "model B (virtual selection) is the default"
        );
        // Start on the first line or move down a line first, so the selection length varies.
        let _ = s10_send_cmd(
            &mut r,
            CoreCmd::BrowseCursorTop,
            0xff50,
            Modifiers::empty(),
            5,
        );
        for _ in 0..(trial % 3) {
            let _ = s10_send_cmd(
                &mut r,
                CoreCmd::BrowseCursorNextLine,
                0xff54,
                Modifiers::empty(),
                5,
            );
        }
        // Shift+End.
        let _ = s10_send_cmd(
            &mut r,
            CoreCmd::BrowseSelectLineEnd,
            0xff57,
            Modifiers::SHIFT,
            5,
        );
        // Ctrl+C exactly 5 ms later.
        let fx = s10_send_cmd(&mut r, CoreCmd::BrowseCopy, 0x63, Modifiers::CONTROL, 5);
        let sel = r
            .reader
            .web
            .as_ref()
            .and_then(|b| b.sel)
            .expect("Shift+End set a virtual range");
        let expected = r
            .docs
            .get(DocId(1))
            .expect("doc")
            .read
            .with(|d| super::copy::project(d, sel.0, sel.1));
        assert!(!expected.text.is_empty(), "trial {trial}: projection empty");
        let sets = clipboard_sets(&fx);
        assert_eq!(
            sets.len(),
            1,
            "trial {trial}: one clipboard write: {sets:?}"
        );
        let (req, text) = sets[0].clone();
        if text == expected.text {
            equal += 1;
        } else {
            println!(
                "S10|SM3_MISMATCH|trial={trial} expected={:?} got={:?}",
                expected.text, text
            );
        }
        lengths.push(text.chars().count());
        let fx = r.reader.handle(clip_written(req), r.now);
        assert!(
            spoken(&fx).iter().any(|s| s == "copied"),
            "trial {trial}: copied not announced: {:?}",
            spoken(&fx)
        );
    }
    let max_len = lengths.iter().copied().max().unwrap_or(0);
    let min_len = lengths.iter().copied().min().unwrap_or(0);
    assert_eq!(
        equal, TRIALS,
        "model B Ctrl+C == projection {equal}/{TRIALS}"
    );
    println!(
        "S10|SM3|PASS|trials={TRIALS} equal={equal}/{TRIALS} spacing_ms=5 model=virtual selected_chars_min={min_len} selected_chars_max={max_len}"
    );
}

#[test]
fn s10_sm5_model_b_ctrl_c_to_copied_speech_gorca_side_p99_le_15ms() {
    const TRIALS: usize = 200;
    let mut sums: Vec<Duration> = Vec::with_capacity(TRIALS);
    let mut keys: Vec<Duration> = Vec::with_capacity(TRIALS);
    let mut dones: Vec<Duration> = Vec::with_capacity(TRIALS);
    let mut r = rig();
    let _ = r.focus(1002);
    for trial in 0..TRIALS {
        let _ = s10_send_cmd(
            &mut r,
            CoreCmd::BrowseCursorTop,
            0xff50,
            Modifiers::empty(),
            5,
        );
        let _ = s10_send_cmd(
            &mut r,
            CoreCmd::BrowseSelectLineEnd,
            0xff57,
            Modifiers::SHIFT,
            5,
        );
        let t0 = Instant::now();
        let fx = s10_send_cmd(&mut r, CoreCmd::BrowseCopy, 0x63, Modifiers::CONTROL, 5);
        let key_dt = t0.elapsed();
        let sets = clipboard_sets(&fx);
        assert_eq!(sets.len(), 1, "trial {trial}");
        let (req, _) = sets[0].clone();
        let t1 = Instant::now();
        let fx = r.reader.handle(clip_written(req), r.now);
        let done_dt = t1.elapsed();
        assert!(
            spoken(&fx).iter().any(|s| s == "copied"),
            "trial {trial}: {:?}",
            spoken(&fx)
        );
        keys.push(key_dt);
        dones.push(done_dt);
        sums.push(key_dt + done_dt);
    }
    let (sum_p50, sum_p99, sum_max) = s10_p99(sums);
    let (key_p50, key_p99, _) = s10_p99(keys);
    let (done_p50, done_p99, _) = s10_p99(dones);
    let ceiling = Duration::from_millis(15);
    assert!(
        sum_p99 <= ceiling,
        "SM-5 gorca-side p99 {sum_p99:?} exceeds 15 ms (p50 {sum_p50:?}, max {sum_max:?})"
    );
    println!(
        "S10|SM5|PASS|trials={TRIALS} gorca_side_p50_us={} gorca_side_p99_us={} key_p50_us={} key_p99_us={} done_p50_us={} done_p99_us={} ceiling_ms=15",
        sum_p50.as_micros(),
        sum_p99.as_micros(),
        key_p50.as_micros(),
        key_p99.as_micros(),
        done_p50.as_micros(),
        done_p99.as_micros()
    );
}

/// Regression for the product bug the typed browser find exposed (owner: rust-engineer).
///
/// ADR-0034 §2.5: a key *press* cancels a pending find. In the real pipeline Mutter's
/// KeyboardMonitor delivers a press and a release for every key; the release of the very Enter
/// that submitted the prompt arrives ~3 ms later and currently clears the pending cold find
/// (and bumps the generation), so the worker's answer is dropped and the find is silent.
/// This test pins the rule: the release must leave the pending find alone.
#[test]
fn s10_find_prompt_key_release_must_not_cancel_pending_find() {
    let listener: Arc<dyn crate::find::FindListener> = Arc::new(|_done: crate::find::FindDone| {});
    let mut r = rig_build(page(), WebEngine::None, Some(listener));
    let _ = r.focus(1002);
    let _ = r.key(CoreCmd::BrowseFind);
    for c in "Welcome".chars() {
        let _ = r.entry(c);
    }
    let _ = r.reserved(ReservedKey::Accept);
    assert!(
        r.reader.find.pending.is_some(),
        "the cold document find is pending on the worker"
    );
    // The Enter release, classified as Swallowed like every non-press.
    r.now += Duration::from_millis(3);
    let fx = r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: KeyEvent {
                keycode: 36,
                keysym: 0xff0d,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: false,
            },
            class: KeyClass::Swallowed,
            kind: PressKind::Release,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    );
    assert!(spoken(&fx).is_empty());
    assert!(
        r.reader.find.pending.is_some(),
        "the Enter release must not cancel the pending find (ADR-0034 §2.5 cancels on a key press)"
    );
    println!("S10|FIND_RELEASE_REGRESSION|PASS|key release leaves the pending find in place");
}
