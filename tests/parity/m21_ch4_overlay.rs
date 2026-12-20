
// ---- M21 S-17 CH4 review/marks/say-all/find/clipboard sweep (test-engineer overlay) --------

const S17_CANARY_PW: &str = "S17CANARY_PW_A1";
const S17_CANARY_SECRET_BTN: &str = "S17CANARY_BTN_B2";
const S17_CANARY_SECRET_LABEL: &str = "S17CANARY_LABEL_C3";
const S17_CANARY_LATE: &str = "S17CANARY_LATE_D4";
const S17_CANARY_X11: &str = "S17CANARY_X11_E5";
const S17_CANARIES: [&str; 5] = [
    S17_CANARY_PW,
    S17_CANARY_SECRET_BTN,
    S17_CANARY_SECRET_LABEL,
    S17_CANARY_LATE,
    S17_CANARY_X11,
];

fn s17_secret_window() -> Vec<Arc<NodeSnapshot>> {
    let mut v = dialog();
    // Node 3 stays a visible label.
    // Node 4: a password field whose value is a canary (native secret, X-6 modal-style).
    let i = v.iter().position(|s| s.key() == key(4)).expect("entry 4");
    let mut pw = (*node(
        4,
        Role::PasswordEntry,
        "Password",
        Some(2),
        &[],
        rect(80, 10, 200, 20),
    ))
    .clone()
    .with_value(Some(gorca_model::Value::Text(Arc::from(S17_CANARY_PW))));
    pw.set_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT));
    v[i] = Arc::new(pw);
    // Node 5: a button whose very name is a canary, force-secret (X-5/X-6 fail-closed answer).
    let i = v.iter().position(|s| s.key() == key(5)).expect("button 5");
    let mut btn = (*node(
        5,
        Role::Button,
        S17_CANARY_SECRET_BTN,
        Some(2),
        &[],
        rect(10, 50, 80, 24),
    ))
    .clone();
    btn.set_name(Some(Arc::from(S17_CANARY_SECRET_BTN)));
    v[i] = Arc::new(btn.force_secret());
    // Node 8: a status text whose name/text is a canary, force-secret.
    let i = v.iter().position(|s| s.key() == key(8)).expect("label 8");
    let mut lab = (*node(
        8,
        Role::Label,
        S17_CANARY_SECRET_LABEL,
        Some(7),
        &[],
        rect(4, 275, 60, 20),
    ))
    .clone()
    .with_value(Some(gorca_model::Value::Text(Arc::from(
        S17_CANARY_SECRET_LABEL,
    ))));
    lab.set_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT));
    v[i] = Arc::new(lab.force_secret());
    v
}

fn s17_scan_fx(fx: &ReaderEffects, where_: &str, fetches: Option<&[&str]>) {
    let mut all = String::new();
    for s in said(fx) {
        all.push_str(&s);
        all.push('\n');
    }
    for (c, _, _) in say_all_chunks(fx) {
        all.push_str(&c);
        all.push('\n');
    }
    for c in clipboard_writes(fx) {
        all.push_str(&c);
        all.push('\n');
    }
    for can in S17_CANARIES {
        assert!(
            !all.contains(can),
            "{where_}: canary {can} leaked into speech/say-all/clipboard: {all:?}"
        );
    }
    if let Some(bad_nodes) = fetches {
        for (_, op, _) in text_fetches(fx) {
            if let crate::text::TextOp::AtOffset { node, .. } = op {
                let id = node.local.0;
                assert!(
                    !bad_nodes.contains(&id.to_string().as_str()),
                    "{where_}: secret text node {id} was fetched: {op:?}"
                );
            }
        }
    }
}

#[test]
fn s17_ch4_review_marks_say_all_find_clipboard_sweep_never_leaks_canaries() {
    let commands = [
        CoreCmd::ObjectCurrent,
        CoreCmd::ReviewCurLine,
        CoreCmd::ReviewNextLine,
        CoreCmd::ReviewPrevLine,
        CoreCmd::ReviewCurWord,
        CoreCmd::ReviewNextWord,
        CoreCmd::ReviewPrevWord,
        CoreCmd::ReviewCurChar,
        CoreCmd::ReviewNextChar,
        CoreCmd::ReviewStartOfLine,
        CoreCmd::ReviewEndOfLine,
        CoreCmd::ReviewTop,
        CoreCmd::ReviewBottom,
        CoreCmd::ReviewNextPage,
        CoreCmd::ReviewPrevPage,
        CoreCmd::ReviewAbove,
        CoreCmd::ReviewBelow,
        CoreCmd::ReviewWhere,
        CoreCmd::ReviewSayAll,
        CoreCmd::ReviewCopyMark,
        CoreCmd::ReviewToMark,
        CoreCmd::ReviewCopy,
        CoreCmd::InfoReadWindow,
    ];

    // 1. Object review over secret nodes (password, forced secret button/label).
    let mut f = fixture();
    f.load(s17_secret_window());
    f.focus(4);
    for n in [4u64, 5, 8] {
        enter_at(
            &mut f,
            super::ReviewNode::Node(key(n)),
            super::ReviewKind::Object,
        );
        let mut fx = ReaderEffects::new();
        fx.extend(f.run(CoreCmd::ObjectCurrent));
        for cmd in commands {
            if cmd == CoreCmd::ReviewSayAll {
                // Do not leave say-all active between objects: scan its start, then stop it.
                let started = f.run(cmd);
                s17_scan_fx(&started, &format!("object {n} say_all"), Some(&["4", "8"]));
                f.reader.review_state();
                let _ = f.run(CoreCmd::ReviewToFocus);
                continue;
            }
            fx.extend(f.run(cmd));
        }
        s17_scan_fx(&fx, &format!("object {n}"), Some(&["4", "8"]));
    }
    // Secret text node is never fetched or spoken, and its copy is empty.
    let mut g = fixture();
    g.load(secret_dialog());
    g.focus(3);
    let _ = g.run(CoreCmd::ReviewModeNext);
    let mut gfx = ReaderEffects::new();
    for cmd in commands {
        gfx.extend(g.run(cmd));
    }
    s17_scan_fx(&gfx, "secret text object", Some(&["3"]));
    let mut all_g = said(&gfx).join("\n");
    for c in clipboard_writes(&gfx) {
        all_g.push_str(&c);
        all_g.push('\n');
    }
    assert!(!all_g.contains("hunter2"), "{all_g:?}");

    // 2. Screen review over the window geometry: lines, say-all, marks, clipboard, find.
    let mut s = fixture();
    s.load(s17_secret_window());
    s.focus(4);
    let fx = s.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("cold geometry build");
    let fx = s.review(ReviewMsg::Built {
        build,
        result: Ok(s.model(1)),
    });
    s17_scan_fx(&fx, "screen first line", None);
    let fx = s.run(CoreCmd::ReviewTop);
    s17_scan_fx(&fx, "screen top", None);
    let fx = s.run(CoreCmd::ReviewCopyMark);
    s17_scan_fx(&fx, "screen copy mark", None);
    let fx = s.run(CoreCmd::ReviewBottom);
    s17_scan_fx(&fx, "screen bottom", None);
    let _ = s.run(CoreCmd::ReviewNextLine);
    let _ = s.run(CoreCmd::ReviewEndOfLine);
    let fx = s.run(CoreCmd::ReviewCopy);
    let clip = clipboard_writes(&fx);
    s17_scan_fx(&fx, "screen copy", None);
    assert!(
        clip.iter().any(|c| c.contains("Cancel")),
        "visible text must still copy: {clip:?}"
    );
    let fx = say_all_start(&mut s);
    let chunks = say_all_chunks(&fx);
    s17_scan_fx(&fx, "screen say-all start", None);
    if chunks.is_empty() {
        // Every line of this model carries a secret zone (password entry and the two
        // force-secret nodes): R5-2 fails closed and starts nothing.
        eprintln!("S17_CH4_SCREEN_SAY_ALL_FAIL_CLOSED|all lines secret; zero chunks");
    } else {
        for (_, _, id) in chunks {
            let fx = progress(&mut s, id);
            s17_scan_fx(&fx, "screen say-all progress", None);
        }
    }
    // Control: the same geometry without secret nodes must emit every visible line.
    let mut ctl = fixture();
    ctl.load(dialog());
    ctl.focus(4);
    let fx = ctl.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("control geometry build");
    let _ = ctl.review(ReviewMsg::Built {
        build,
        result: Ok(ctl.model(1)),
    });
    let fx = say_all_start(&mut ctl);
    let ctl_chunks = say_all_chunks(&fx);
    s17_scan_fx(&fx, "control screen say-all start", None);
    assert!(
        !ctl_chunks.is_empty(),
        "non-secret screen say-all must speak the visible lines"
    );
    for (_, _, id) in ctl_chunks {
        let fx = progress(&mut ctl, id);
        s17_scan_fx(&fx, "control screen say-all progress", None);
    }
    let fx = s.find_query(S17_CANARIES[0]);
    s17_scan_fx(&fx, "screen find pw", None);
    let fx = s.find_query("CANARY");
    s17_scan_fx(&fx, "screen find CANARY", None);
    let joined = said(&fx).join(" ");
    assert!(
        !joined.to_uppercase().contains("S17CANARY"),
        "find echoed a canary: {joined:?}"
    );

    // 3. Text review: a late canary is dropped when the app becomes sensitive mid say-all.
    let mut t = fixture();
    let _ = open_text_with_lines(
        &mut t,
        &["alpha\n", "bravo\n", "charlie\n", &format!("{S17_CANARY_LATE}\n")],
    );
    let fx = say_all_start(&mut t);
    let chunks = say_all_chunks(&fx);
    s17_scan_fx(&fx, "text say-all start", None);
    assert_eq!(chunks.len(), 3, "three lines queued before the canary line");
    let first = chunks[0].2;
    assert!(t.writer.force_secret_all() >= 1, "X-5 fail-closed secret mark");
    let fx = progress(&mut t, first);
    s17_scan_fx(&fx, "text say-all after force-secret", None);
    assert!(
        !said(&fx).join(" ").contains(S17_CANARY_LATE),
        "late canary spoken after secret mark"
    );
    let dbg = format!("{:?}", t.reader.review_state());
    assert!(!dbg.contains(S17_CANARY_LATE), "canary in review state Debug: {dbg}");
    let fx = t.run(CoreCmd::ReviewCopyMark);
    let fx2 = t.run(CoreCmd::ReviewCopy);
    s17_scan_fx(&fx, "text copy mark after secret", None);
    s17_scan_fx(&fx2, "text copy after secret", None);

    // 4. Terminal X-11: prompt line and the line after it never speak, copy, or find.
    let mut v = term_fixture(None, None);
    v.focus_terminal(&format!(
        "top visible\nvisible alpha\nPassword: {S17_CANARY_X11}\n{S17_CANARY_LATE} after prompt\n"
    ));
    let fx = v.run(CoreCmd::ReviewCurLine);
    s17_scan_fx(&fx, "terminal cur line", None);
    let fx = v.run(CoreCmd::ReviewSayAll);
    s17_scan_fx(&fx, "terminal say-all", None);
    for (_, _, id) in say_all_chunks(&fx) {
        let fx = progress(&mut v, id);
        s17_scan_fx(&fx, "terminal say-all progress", None);
    }
    let fx = v.run(CoreCmd::ReviewCopyMark);
    s17_scan_fx(&fx, "terminal mark", None);
    let _ = v.run(CoreCmd::ReviewNextLine);
    let _ = v.run(CoreCmd::ReviewEndOfLine);
    let fx = v.run(CoreCmd::ReviewCopy);
    s17_scan_fx(&fx, "terminal copy", None);
    let fx = v.find_query(S17_CANARY_X11);
    s17_scan_fx(&fx, "terminal find X11", None);
    let fx = v.find_query("prompt");
    s17_scan_fx(&fx, "terminal find prompt", None);
    let fx = v.find_query("CANARY");
    s17_scan_fx(&fx, "terminal find CANARY", None);
    assert!(
        !said(&fx).join(" ").to_uppercase().contains("S17CANARY"),
        "terminal find echoed a canary: {:?}",
        said(&fx)
    );

    eprintln!(
        "S17_CH4_REVIEW_PASS|0 canary bytes in speech, say-all chunks, clipboard, text fetches and review Debug for Object/Screen/Text/Terminal/X-11/X-5/X-6"
    );
}

#[test]
fn s17_g4_where_and_caret_where_release_timing() {
    use std::time::Instant as StdInstant;
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha bravo\n", "charlie delta\n"]);
    for _ in 0..200 {
        let _ = f.run(CoreCmd::ReviewWhere);
    }
    let mut samples = Vec::with_capacity(2000);
    for _ in 0..2000 {
        let t = StdInstant::now();
        let fx = f.run(CoreCmd::ReviewWhere);
        let d = t.elapsed();
        assert!(!said(&fx).is_empty(), "where speaks");
        samples.push(d.as_secs_f64() * 1000.0);
    }
    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50 = sorted[sorted.len() / 2];
    let p99 = sorted[sorted.len() * 99 / 100];
    let max = *sorted.last().unwrap();
    eprintln!("S17_G4_WHERE|n=2000|p50_ms={p50:.4}|p99_ms={p99:.4}|max_ms={max:.4}");

    let mut g = fixture();
    g.load(dialog());
    g.focus(5);
    for _ in 0..200 {
        let _ = g.run(CoreCmd::InfoCaretWhere);
    }
    let mut cs = Vec::with_capacity(2000);
    for _ in 0..2000 {
        let t = StdInstant::now();
        let fx = g.run(CoreCmd::InfoCaretWhere);
        let d = t.elapsed();
        assert!(!said(&fx).is_empty(), "caret_where speaks");
        cs.push(d.as_secs_f64() * 1000.0);
    }
    cs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let cp50 = cs[cs.len() / 2];
    let cp99 = cs[cs.len() * 99 / 100];
    let cmax = *cs.last().unwrap();
    eprintln!("S17_G4_CARET_WHERE|n=2000|p50_ms={cp50:.4}|p99_ms={cp99:.4}|max_ms={cmax:.4}");
    if !cfg!(debug_assertions) {
        assert!(p99 <= 1.0, "review.where p99 {p99:.4} ms > 1 ms");
        assert!(cp99 <= 1.0, "info.caret_where p99 {cp99:.4} ms > 1 ms");
    }
}
