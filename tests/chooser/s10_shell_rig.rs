// SPDX-License-Identifier: GPL-3.0-or-later
// S-10 private-Shell clipboard gates: CH5 helper reads (10k, 4 MiB, over-4 MiB clean failure),
// W6/SM-4 sink write latency, SM-3 sink equality 200/200, SM-6 100 copies (Shell tree watched
// by s10_shell_watch.py), CH4 canary/payload journal sweep (checked by the outer script).
//
// Copied to `crates/gorca-shell-helper/tests/s10_shell_rig.rs` in the clean snapshot by
// tests/chooser/s10_private_shell.sh; run as the allow-listed caller binary `rs-a`.

use std::time::{Duration, Instant};

use gorca_rt::Deadline;
use gorca_shell_helper::{
    ClipboardClient, ClipboardError, HELPER_INTERFACE, HELPER_NAME, HELPER_PATH,
    MAX_CLIPBOARD_BYTES, SET_CLIPBOARD_METHOD,
};

const CANARY: &str = "S10-SHELL-CANARY-9e7b3c";

fn dl(ms: u64) -> Deadline {
    Deadline(Instant::now() + Duration::from_millis(ms))
}

fn pct(samples: &mut [Duration]) -> (Duration, Duration, Duration) {
    samples.sort_unstable();
    let n = samples.len();
    let p50 = samples[n / 2];
    let p99 = samples[(n * 99 / 100).min(n - 1)];
    let max = samples[n - 1];
    (p50, p99, max)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_private_shell_clipboard_gates() {
    if std::env::var("GORCA_S10_PRIVATE_RIG").ok().as_deref() != Some("1") {
        eprintln!("SKIPPED: GORCA_S10_PRIVATE_RIG is not set");
        return;
    }
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("private session bus");
    assert!(
        address.contains("/gorca-h."),
        "refusing to run outside the private session: {address}"
    );
    let _workdir = std::env::var("GORCA_S10_RIG_WORKDIR").expect("rig workdir");
    let conn = zbus::connection::Builder::address(address.as_str())
        .expect("address")
        .method_timeout(Duration::from_secs(10))
        .build()
        .await
        .expect("private session bus connection");
    let client = ClipboardClient::new(conn.clone());

    // Round trip + the canary that the outer script scans for in the helper journal.
    for text in ["hello gorca я😀", "", CANARY] {
        client.set_text(text, dl(500)).await.expect("set canary");
        let got = client.get_text(dl(500)).await.expect("get canary");
        assert_eq!(got, text, "round trip carries the exact text");
    }

    // ---- W6 / SM-4 at the sink boundary: 10k-character write latency ------------------------
    let text10k = "abcdefghij".repeat(1000);
    let trials = 40usize;
    let mut write_samples = Vec::with_capacity(trials);
    for i in 0..trials {
        let t0 = Instant::now();
        client
            .set_text(&text10k, dl(500))
            .await
            .unwrap_or_else(|e| panic!("10k write trial {i}: {e}"));
        write_samples.push(t0.elapsed());
        let got = client.get_text(dl(500)).await.expect("10k readback");
        assert_eq!(got.len(), 10_000, "10k readback len");
    }
    let (w50, w99, wmax) = pct(&mut write_samples);
    assert!(
        w99 <= Duration::from_millis(50),
        "W6 sink write p99 {w99:?} exceeds 50 ms (p50 {w50:?}, max {wmax:?})"
    );
    println!(
        "S10|W6_SINK|PASS|chars=10000 trials={trials} p50_us={} p99_us={} max_us={} ceiling_ms=50 (sink boundary; S-9b measured)",
        w50.as_micros(),
        w99.as_micros(),
        wmax.as_micros()
    );

    // ---- CH5 helper reads: 10k and 4 MiB first-speech transport ------------------------------
    let mut read10k = Vec::with_capacity(trials);
    for i in 0..trials {
        client.set_text(&text10k, dl(500)).await.expect("set 10k");
        let t0 = Instant::now();
        let got = client.get_text(dl(250)).await.expect("get 10k");
        read10k.push(t0.elapsed());
        assert_eq!(got.len(), 10_000, "10k read {i}");
    }
    let (r10_50, r10_99, r10_max) = pct(&mut read10k);
    assert!(
        r10_99 <= Duration::from_millis(250),
        "CH5 10k read p99 {r10_99:?} exceeds the 250 ms read deadline"
    );

    let full4m = "m".repeat(MAX_CLIPBOARD_BYTES);
    let trials4m = 20usize;
    let mut read4m = Vec::with_capacity(trials4m);
    for i in 0..trials4m {
        client
            .set_text(&full4m, dl(1000))
            .await
            .unwrap_or_else(|e| panic!("set 4 MiB trial {i}: {e}"));
        let t0 = Instant::now();
        let got = client.get_text(dl(250)).await.expect("get 4 MiB");
        read4m.push(t0.elapsed());
        assert_eq!(got.len(), MAX_CLIPBOARD_BYTES, "4 MiB read {i}");
    }
    let (r4_50, r4_99, r4_max) = pct(&mut read4m);
    assert!(
        r4_99 <= Duration::from_millis(250),
        "CH5 4 MiB read p99 {r4_99:?} exceeds the 250 ms read deadline"
    );

    // ---- CH5 over-4-MiB: clean failure, no content in errors, clipboard intact --------------
    client.set_text(&text10k, dl(500)).await.expect("set 10k");
    let over = "o".repeat(MAX_CLIPBOARD_BYTES + 1);
    assert!(
        matches!(
            client.set_text(&over, dl(500)).await,
            Err(ClipboardError::TooLarge(_))
        ),
        "the client refuses >4 MiB locally"
    );
    // The helper also enforces the cap on a raw call (the caller is allow-listed).
    let raw = gorca_dbus::call_method(
        &conn,
        dl(2000),
        HELPER_NAME,
        HELPER_PATH,
        HELPER_INTERFACE,
        SET_CLIPBOARD_METHOD,
        &(over.as_str(),),
    )
    .await;
    let raw_err = raw.expect_err("the helper refuses a >4 MiB SetClipboardText");
    let raw_text = format!("{raw_err} / {raw_err:?}");
    assert!(
        raw_text.contains("too-large") || raw_text.contains("Failed"),
        "unexpected over-limit helper error: {raw_text}"
    );
    assert!(
        !raw_text.contains("oooooooooooooooo"),
        "the over-limit error carries clipboard content: {raw_text}"
    );
    assert_eq!(
        client.get_text(dl(500)).await.expect("get after failure"),
        text10k,
        "a failed oversize write leaves the clipboard intact"
    );
    println!(
        "S10|CH5_HELPER|PASS|10k_get trials={trials} p50_us={} p99_us={} max_us={} | 4mib_get trials={trials4m} p50_us={} p99_us={} max_us={} | over_4mib=clean_TooLarge clipboard_intact",
        r10_50.as_micros(),
        r10_99.as_micros(),
        r10_max.as_micros(),
        r4_50.as_micros(),
        r4_99.as_micros(),
        r4_max.as_micros()
    );

    // ---- SM-3 sink equality: 200 trials write then read back --------------------------------
    let mut equal = 0usize;
    for trial in 0..200usize {
        let text = format!(
            "s10-projection-{trial:03}-{}",
            "x".repeat(trial % 37)
        );
        client.set_text(&text, dl(500)).await.expect("sm3 set");
        let got = client.get_text(dl(500)).await.expect("sm3 get");
        if got == text {
            equal += 1;
        }
    }
    assert_eq!(equal, 200, "SM-3 sink write/readback equality {equal}/200");
    println!("S10|SM3_SINK|PASS|trials=200 equal=200/200 exact_roundtrip");

    // ---- SM-6: 100 copies while the outer watcher polls the Shell AT-SPI tree ---------------
    client.set_text(CANARY, dl(500)).await.expect("sm6 canary");
    for i in 0..100usize {
        let text = format!("s10-sm6-copy-{i:03}-{}", "k".repeat(48));
        client
            .set_text(&text, dl(500))
            .await
            .unwrap_or_else(|e| panic!("SM-6 copy {i}: {e}"));
        if i % 10 == 0 {
            assert_eq!(client.get_text(dl(500)).await.expect("sm6 get"), text);
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    println!("S10|SM6_COPIES|PASS|copies=100 helper=real_shell_v4");
}
