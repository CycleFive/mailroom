use std::collections::BTreeMap;

use mailroom_logic::config::WakeConfig;
use mailroom_logic::wake::*;

const T: i64 = 1_764_950_400; // 2025-12-05T16:00:00Z, 11:00 in America/New_York

fn cfg() -> WakeConfig {
    WakeConfig {
        tags: [
            "routed:mention",
            "routed:reply",
            "routed:assigned",
            "routed:review",
            "mine",
            "ci:master-failure",
        ]
        .map(String::from)
        .to_vec(),
        batch_secs: 90,
        min_interval_secs: 3600,
        rewake_secs: 7200,
        allowed_start_hour: 0,
        allowed_end_hour: 0,
        tz: "America/New_York".into(),
        anytime_require: vec![vec!["from:lothrop".into(), "routed:mention".into()]],
        shadow: false,
    }
}

/// Quiet outside 12:00-04:00 New York time, as Nyx's box-local waker once ran.
fn quiet() -> WakeConfig {
    WakeConfig {
        allowed_start_hour: 12,
        allowed_end_hour: 4,
        ..cfg()
    }
}

fn head(seq: i64, tags: &[&str], age: i64) -> Head {
    Head {
        seq,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        ingested: T - age,
    }
}

fn st(last_wake: i64, waked_max_seq: i64) -> WakeState {
    WakeState {
        last_wake,
        waked_max_seq,
        ..WakeState::default()
    }
}

#[test]
fn context_never_wakes() {
    let w = cfg();
    assert_eq!(
        decide(&[head(1, &[], 500)], &WakeState::default(), T, &w),
        Decision::Hold("nothing routed")
    );
    for tag in ["ctx", "gap", "claimed", "released", "untrusted-label"] {
        assert_eq!(
            decide(&[head(1, &[tag], 500)], &WakeState::default(), T, &w),
            Decision::Hold("nothing routed"),
            "{tag}"
        );
    }
    assert_eq!(
        decide(&[], &WakeState::default(), T, &w),
        Decision::Hold("nothing routed")
    );
}

#[test]
fn batches_then_wakes() {
    let w = cfg();
    assert_eq!(
        decide(&[head(1, &["mine"], 30)], &WakeState::default(), T, &w),
        Decision::Hold("batching")
    );
    assert_eq!(
        decide(&[head(1, &["mine"], 100)], &WakeState::default(), T, &w),
        Decision::Wake(Why::New)
    );
    // The earliest new record starts the window: a burst becomes one wake.
    let burst = [head(1, &["mine"], 95), head(2, &["routed:review"], 5)];
    assert_eq!(
        decide(&burst, &WakeState::default(), T, &w),
        Decision::Wake(Why::New)
    );
}

#[test]
fn min_interval_holds_and_then_releases() {
    let w = cfg();
    let recs = [head(2, &["mine"], 100)];
    assert_eq!(
        decide(&recs, &st(T - 1800, 1), T, &w),
        Decision::Hold("min interval")
    );
    assert_eq!(decide(&recs, &st(T - 3700, 1), T, &w), Decision::Wake(Why::New));
}

#[test]
fn rewakes_only_after_rewake_secs() {
    let w = cfg();
    let recs = [head(1, &["mine"], 100)];
    assert_eq!(
        decide(&recs, &st(T - 3600, 1), T, &w),
        Decision::Hold("already woken for these")
    );
    assert_eq!(
        decide(&recs, &st(T - 7199, 1), T, &w),
        Decision::Hold("already woken for these")
    );
    assert_eq!(
        decide(&recs, &st(T - 7200, 1), T, &w),
        Decision::Wake(Why::Rewake)
    );
}

#[test]
fn quiet_hours_queue_and_anytime_bypasses() {
    let w = quiet();
    let q = T - 4 * 3600; // 07:00 in New York
    let at = |seq, tags: &[&str]| Head {
        seq,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        ingested: q - 100,
    };
    assert_eq!(
        decide(&[at(1, &["routed:review"])], &WakeState::default(), q, &w),
        Decision::Hold("quiet hours (queued)")
    );
    assert_eq!(
        decide(
            &[at(1, &["routed:mention", "from:lothrop"])],
            &WakeState::default(),
            q,
            &w
        ),
        Decision::Wake(Why::New)
    );
    assert_eq!(
        decide(
            &[at(1, &["routed:reply", "from:lothrop"])],
            &WakeState::default(),
            q,
            &w
        ),
        Decision::Hold("quiet hours (queued)")
    );
    // A re-wake waits for the allowed hours too, even for a Lothrop mention.
    assert_eq!(
        decide(
            &[at(1, &["routed:mention", "from:lothrop"])],
            &st(q - 8000, 1),
            q,
            &w
        ),
        Decision::Hold("quiet hours (rewake queued)")
    );
    // At 11:00 New York the window is closed too; at 13:00 it is open.
    assert!(!in_hours(T, &w));
    assert!(in_hours(T + 2 * 3600, &w));
    // 0/0 is every hour.
    assert!(in_hours(q, &cfg()));
}

#[test]
fn backoff_holds_everything() {
    let w = cfg();
    let s = WakeState {
        next_try: T + 100,
        ..WakeState::default()
    };
    assert_eq!(
        decide(&[head(1, &["mine"], 100)], &s, T, &w),
        Decision::Hold("backoff after failed POST")
    );
}

#[test]
fn record_advances_only_on_2xx_or_shadow() {
    let mut s = WakeState::default();
    record(&mut s, Some(503), false, 7, T);
    assert_eq!((s.waked_max_seq, s.failures, s.next_try), (0, 1, T + 300));
    assert_eq!(s.last_status.as_deref(), Some("5xx"));
    record(&mut s, None, false, 7, T);
    assert_eq!((s.waked_max_seq, s.failures, s.next_try), (0, 2, T + 600));
    assert_eq!(s.last_status.as_deref(), Some("error"));
    for _ in 0..10 {
        record(&mut s, Some(500), false, 7, T);
    }
    assert_eq!(s.next_try, T + BACKOFF_CAP_SECS);
    record(&mut s, Some(204), false, 7, T);
    assert_eq!(
        (s.waked_max_seq, s.failures, s.next_try, s.last_wake, s.wakes),
        (7, 0, 0, T, 1)
    );
    assert_eq!(s.last_status.as_deref(), Some("2xx"));
    // A later wake that covers less does not move the cursor back.
    record(&mut s, Some(200), false, 3, T + 10);
    assert_eq!(s.waked_max_seq, 7);
    // A gone endpoint waits the longest interval at once; 429 backs off normally.
    let mut g = WakeState::default();
    record(&mut g, Some(410), false, 1, T);
    assert_eq!(g.next_try, T + BACKOFF_CAP_SECS);
    let mut r = WakeState::default();
    record(&mut r, Some(429), false, 1, T);
    assert_eq!(r.next_try, T + BACKOFF_START_SECS);
    // Shadow records the decision as if delivered, so its timing can be compared.
    let mut sh = WakeState::default();
    record(&mut sh, None, true, 4, T);
    assert_eq!((sh.waked_max_seq, sh.wakes), (4, 1));
    assert_eq!(sh.last_status.as_deref(), Some("shadow"));
}

#[test]
fn a_failed_wake_is_retried_after_backoff() {
    let w = cfg();
    let recs = [head(1, &["routed:review"], 100)];
    let mut s = WakeState::default();
    assert_eq!(decide(&recs, &s, T, &w), Decision::Wake(Why::New));
    record(&mut s, Some(502), false, 1, T);
    assert_eq!(
        decide(&recs, &s, T + 299, &w),
        Decision::Hold("backoff after failed POST")
    );
    assert_eq!(decide(&recs, &s, T + 300, &w), Decision::Wake(Why::New));
}

#[test]
fn body_has_counts_and_tags_only() {
    let w = cfg();
    let heads = [
        head(3, &["ctx"], 10),
        head(4, &["routed:review"], 10),
        head(5, &["mine"], 10),
    ];
    let mut by_tag = BTreeMap::new();
    by_tag.insert("routed:review".to_string(), 1);
    by_tag.insert("mine".to_string(), 1);
    by_tag.insert("ctx".to_string(), 1);
    let (b, covered) = body("nyx", &heads, by_tag, 5, Why::New, &w);
    assert_eq!(covered, 5);
    let json = serde_json::to_string(&b).unwrap();
    assert_eq!(
        json,
        r#"{"mailbox":"nyx","unread":3,"by_tag":{"ctx":1,"mine":1,"routed:review":1},"routed":2,"why":"new","last_seq":5,"via":"mailroom"}"#
    );
}

#[test]
fn signature_round_trips_and_rejects_replays() {
    let secret = b"test-only-secret";
    let body = r#"{"mailbox":"nyx","why":"new"}"#;
    let sig = sign(secret, T, body);
    assert!(sig.starts_with("sha256=") && sig.len() == 7 + 64);
    assert_eq!(verify(secret, &T.to_string(), &sig, body, T + 10), Ok(()));
    // Outside the skew window: a replay is refused even with a valid signature.
    assert_eq!(
        verify(secret, &T.to_string(), &sig, body, T + MAX_SKEW_SECS + 1),
        Err(VerifyError::Skew)
    );
    // The signature covers the timestamp and the body.
    assert_eq!(
        verify(secret, &(T + 1).to_string(), &sig, body, T),
        Err(VerifyError::BadSignature)
    );
    assert_eq!(
        verify(secret, &T.to_string(), &sig, "{}", T),
        Err(VerifyError::BadSignature)
    );
    assert_eq!(
        verify(b"other", &T.to_string(), &sig, body, T),
        Err(VerifyError::BadSignature)
    );
    assert_eq!(
        verify(secret, "soon", &sig, body, T),
        Err(VerifyError::BadTimestamp)
    );
    // Known answer (HMAC-SHA256, key "key", message "1.{}"), so receivers in other languages can check.
    assert_eq!(
        sign(b"key", 1, "{}"),
        "sha256=".to_string() + &hex_hmac_reference()
    );
}

/// Python: hmac.new(b"key", b"1.{}", "sha256").hexdigest()
fn hex_hmac_reference() -> String {
    "1ba6b8171186efc613e8bcc0cbdab2748f24984d7c5a84faa2637afa0e40d224".into()
}

#[test]
fn secret_names_follow_the_agent() {
    assert_eq!(
        secret_names("nyx"),
        (
            "WAKE_URL_NYX".into(),
            "WAKE_HMAC_NYX".into(),
            "WAKE_AUTH_NYX".into()
        )
    );
    assert_eq!(secret_names("my-bot").0, "WAKE_URL_MY_BOT");
}
