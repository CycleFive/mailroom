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
        in_flight_secs: 2700,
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

// ---------- the in-flight guard ----------

/// Nyx's live shape after this change: a 15 minute floor, the guard doing the rest.
fn nyx() -> WakeConfig {
    WakeConfig {
        min_interval_secs: 900,
        ..cfg()
    }
}

/// A state as `record` leaves it after a delivered wake at `t` covering up to `covered`.
fn woken(t: i64, covered: i64) -> WakeState {
    let mut s = WakeState::default();
    record(&mut s, Some(200), false, covered, t);
    s
}

#[test]
fn a_delivered_wake_is_in_flight_until_acked() {
    let w = nyx();
    let s = woken(T - 100, 3);
    assert_eq!(s.in_flight_since, T - 100);
    assert!(in_flight(&s, T, &w));
    // New mail lands during the run; batch has passed. It is held, not dropped.
    let recs = [head(4, &["routed:review"], 200)];
    assert_eq!(decide(&recs, &s, T, &w), Decision::Hold("wake in flight"));
}

#[test]
fn a_failed_wake_is_not_in_flight() {
    let mut s = WakeState::default();
    record(&mut s, Some(503), false, 3, T);
    assert_eq!(s.in_flight_since, 0);
    assert!(!in_flight(&s, T, &nyx()));
}

#[test]
fn a_shadow_wake_is_in_flight_too_so_a_comparison_matches() {
    let mut s = WakeState::default();
    record(&mut s, None, true, 3, T);
    assert_eq!(s.in_flight_since, T);
}

#[test]
fn an_ack_that_covers_the_wake_releases_the_guard() {
    let w = nyx();
    let mut s = woken(T - 700, 3);
    let recs = [head(4, &["mine"], 200)];
    assert_eq!(decide(&recs, &s, T, &w), Decision::Hold("wake in flight"));
    assert!(acked(&mut s, 3));
    assert_eq!(s.in_flight_since, 0);
    // 700 s since the wake: still under the 900 s floor...
    assert_eq!(decide(&recs, &s, T, &w), Decision::Hold("min interval"));
    // ...and rings once the floor has passed.
    assert_eq!(decide(&recs, &s, T + 200, &w), Decision::Wake(Why::New));
    // A later ack past the covered seq does the same, and a second ack changes nothing.
    let mut s = woken(T - 700, 3);
    assert!(acked(&mut s, 9));
    assert!(!acked(&mut s, 9));
}

#[test]
fn a_partial_ack_below_the_covered_seq_keeps_the_guard() {
    let w = nyx();
    let mut s = woken(T - 600, 5);
    assert!(!acked(&mut s, 4));
    assert_eq!(s.in_flight_since, T - 600);
    assert!(in_flight(&s, T, &w));
    // An ack when nothing is in flight touches nothing.
    let mut idle = WakeState::default();
    assert!(!acked(&mut idle, 100));
}

#[test]
fn the_guard_times_out_when_no_ack_comes() {
    let w = nyx(); // in_flight_secs 2700
    let s = woken(T - 2699, 3);
    let recs = [head(4, &["mine"], 300)];
    assert_eq!(decide(&recs, &s, T, &w), Decision::Hold("wake in flight"));
    // At the timeout the guard no longer holds, even before `expire` has cleaned the flag.
    let s = woken(T - 2700, 3);
    assert!(!in_flight(&s, T, &w));
    assert_eq!(decide(&recs, &s, T, &w), Decision::Wake(Why::New));
    // `expire` clears the flag and counts it once.
    let mut s = woken(T - 2700, 3);
    assert!(expire(&mut s, T, &w));
    assert_eq!((s.in_flight_since, s.in_flight_timeouts), (0, 1));
    assert!(!expire(&mut s, T, &w));
    // A live guard is left alone.
    let mut live = woken(T - 100, 3);
    assert!(!expire(&mut live, T, &w));
    assert_eq!(live.in_flight_since, T - 100);
}

#[test]
fn the_guard_also_holds_a_rewake_but_never_past_rewake_secs() {
    let covered = [head(1, &["mine"], 9000)];
    // A rewake due inside the guard window is held...
    let w = WakeConfig {
        rewake_secs: 3000,
        in_flight_secs: 2700,
        ..nyx()
    };
    assert_eq!(
        decide(&covered, &woken(T - 2000, 1), T, &w),
        Decision::Hold("wake in flight")
    );
    // ...and goes out once the guard has timed out.
    assert_eq!(
        decide(&covered, &woken(T - 3000, 1), T, &w),
        Decision::Wake(Why::Rewake)
    );
    // A guard configured longer than rewake_secs is capped, so it cannot block the rewake.
    let long = WakeConfig {
        rewake_secs: 600,
        in_flight_secs: 7200,
        ..nyx()
    };
    assert_eq!(in_flight_limit(&long), 600);
    assert_eq!(
        decide(&covered, &woken(T - 600, 1), T, &long),
        Decision::Wake(Why::Rewake)
    );
}

#[test]
fn zero_turns_the_guard_off() {
    let w = WakeConfig {
        in_flight_secs: 0,
        ..nyx()
    };
    let s = woken(T - 1000, 3);
    assert!(!in_flight(&s, T, &w));
    let recs = [head(4, &["mine"], 200)];
    // Only the floor holds, as before this change.
    assert_eq!(decide(&recs, &s, T, &w), Decision::Wake(Why::New));
    // With the guard off the flag is cleared without counting a timeout.
    let mut s = woken(T - 100, 3);
    assert!(!expire(&mut s, T, &w));
    assert_eq!((s.in_flight_since, s.in_flight_timeouts), (0, 0));
}

#[test]
fn lothrops_mention_does_not_bypass_the_guard_or_the_floor() {
    // Assumption (docs/README): the run in flight is draining and reads the mention on its
    // next pass; ringing would only start a duplicate. anytime_require still lifts quiet hours.
    let w = nyx();
    let urgent = [head(4, &["routed:mention", "from:lothrop"], 200)];
    let s = woken(T - 300, 3);
    assert_eq!(decide(&urgent, &s, T, &w), Decision::Hold("wake in flight"));
    // After the ack the 15 minute floor still applies to it...
    let mut s = woken(T - 300, 3);
    assert!(acked(&mut s, 3));
    assert_eq!(decide(&urgent, &s, T, &w), Decision::Hold("min interval"));
    // ...and then it rings, even in quiet hours (the existing anytime bypass).
    let quiet_nyx = WakeConfig {
        allowed_start_hour: 12,
        allowed_end_hour: 4,
        ..nyx()
    };
    let seven_am = T + 20 * 3600; // 07:00 New York, outside 12:00-04:00
    let urgent_late = [Head {
        ingested: seven_am - 200,
        ..urgent[0].clone()
    }];
    let s2 = WakeState {
        last_wake: seven_am - 1000,
        waked_max_seq: 3,
        ..WakeState::default()
    };
    assert_eq!(
        decide(&urgent_late, &s2, seven_am, &quiet_nyx),
        Decision::Wake(Why::New)
    );
    let ordinary_late = [Head {
        ingested: seven_am - 200,
        ..head(4, &["mine"], 0)
    }];
    assert_eq!(
        decide(&ordinary_late, &s2, seven_am, &quiet_nyx),
        Decision::Hold("quiet hours (queued)")
    );
}

#[test]
fn mail_that_lands_mid_run_and_is_drained_never_rings() {
    // The routine reads, acks and re-reads. Seq 4 lands while it runs; the next pass reads it
    // and acks it. The guard held the ring meanwhile, and the ack leaves nothing unread.
    let w = nyx();
    let mut s = woken(T - 600, 3);
    let mid_run = [head(4, &["routed:review"], 120)];
    assert_eq!(decide(&mid_run, &s, T, &w), Decision::Hold("wake in flight"));
    assert!(acked(&mut s, 4));
    assert_eq!(decide(&[], &s, T + 60, &w), Decision::Hold("nothing routed"));
}

#[test]
fn a_cursor_that_covers_the_wake_clears_a_flag_whose_ack_was_lost() {
    // The tick that posted saved its state after the agent's ack had already cleared the
    // flag, so the flag came back. The next tick settles it against the read cursor.
    let w = nyx();
    let mut s = woken(T - 300, 3);
    let recs = [head(4, &["mine"], 1200)];
    assert_eq!(decide(&recs, &s, T, &w), Decision::Hold("wake in flight"));
    let cursor = 3;
    assert!(acked(&mut s, cursor));
    assert!(!in_flight(&s, T, &w));
    assert_eq!(s.in_flight_timeouts, 0);
    // A cursor still short of the covered seq leaves a live wake alone.
    let mut s = woken(T - 300, 5);
    assert!(!acked(&mut s, 4));
    assert!(in_flight(&s, T, &w));
}
