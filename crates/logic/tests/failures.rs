//! Deadlines on reads, and items of the labels target that cannot be read.

mod support;

use std::cell::Cell;
use std::future::{pending, ready};

use mailroom_logic::claims::{poll_claims, ClaimsState};
use mailroom_logic::config::GithubSource;
use mailroom_logic::feed::{within, FeedError, Identity, Poll};
use mailroom_logic::identity::{Identities, Selves};
use mailroom_logic::record::NewRecord;
use mailroom_logic::time::epoch;
use pollster::block_on;
use support::FakeFeed;

const R: &str = "CycleFive/kharon";
const NOW: &str = "2026-12-28T12:00:00Z";
/// When the label was put on.
const L: &str = "2026-12-28T09:00:00Z";
const SEARCH: &str = "/search/issues?q=org:CycleFive is:open label:\"assigned:claude\",\"review:claude\"&sort=updated&order=desc&per_page=100";
/// The labels target's own interval.
const POLL: i64 = 300;

fn now() -> i64 {
    epoch(NOW).unwrap()
}

fn poll_at(f: &FakeFeed, prev: Option<ClaimsState>, at: i64) -> Poll<ClaimsState> {
    let me = Identity {
        id: "9".into(),
        login: "claudeduet[bot]".into(),
        name: "Claude Duet".into(),
    };
    let opts: GithubSource =
        serde_json::from_str(r#"{"broker":"B","labels":{"org":"CycleFive","tag":"claude"}}"#).unwrap();
    let selves = Selves::github(&me, &Identities::default());
    block_on(poll_claims(f, &selves, &opts, prev, at)).unwrap()
}

fn key(n: u64) -> String {
    format!("{R}#{n}")
}

fn events_path(n: u64) -> String {
    format!("/repos/{R}/issues/{n}/events?per_page=100&page=1")
}

/// The search lists the given items, item n updated n seconds after ten.
fn search(f: &FakeFeed, numbers: &[u64]) {
    let items: Vec<String> = numbers
        .iter()
        .map(|n| {
            format!(
                r#"{{"number":{n},"title":"Item {n}","html_url":"https://gh/{n}","updated_at":"2026-12-28T10:00:{n:02}Z","repository_url":"https://api.github.com/repos/{R}","labels":[{{"name":"assigned:claude"}}],"user":{{"login":"someone"}}}}"#
            )
        })
        .collect();
    f.on(
        SEARCH,
        &format!(
            r#"{{"total_count":{},"items":[{}]}}"#,
            numbers.len(),
            items.join(",")
        ),
    );
}

/// Item `n` can be read: labelled by lothrop, no comments.
fn readable(f: &FakeFeed, n: u64) {
    f.on(
        &events_path(n),
        &format!(
            r#"[{{"id":{},"event":"labeled","created_at":"{L}","actor":{{"login":"lothrop"}},"label":{{"name":"assigned:claude"}}}}]"#,
            500 + n
        ),
    );
    f.on(
        &format!("/repos/{R}/issues/{n}/comments?since={L}&per_page=100&page=1"),
        "[]",
    );
}

/// The search lists `numbers`, and all of them can be read.
fn feed_of(numbers: &[u64]) -> FakeFeed {
    let f = FakeFeed::strict();
    f.on(
        &format!("/repos/{R}/collaborators/lothrop/permission"),
        r#"{"permission":"admin","role_name":"admin"}"#,
    );
    search(&f, numbers);
    for n in numbers {
        readable(&f, *n);
    }
    f
}

fn message(p: &Poll<ClaimsState>) -> &str {
    p.problem.as_ref().map_or("", |p| p.message.as_str())
}

fn failed_records(p: &Poll<ClaimsState>) -> Vec<&NewRecord> {
    p.records
        .iter()
        .filter(|r| r.tags.iter().any(|t| t == "failed"))
        .collect()
}

// ---------- deadlines ----------

#[test]
fn a_read_that_never_answers_ends_at_the_deadline() {
    let hung = pending::<Result<String, FeedError>>();
    let e = block_on(within(hung, ready(()), 20)).unwrap_err();
    assert_eq!(e, FeedError::Timeout(20));
    assert_eq!(e.to_string(), "timed out: no complete answer within 20 s");
}

#[test]
fn a_read_that_answers_in_time_is_returned_as_it_is() {
    let answer = ready(Ok::<_, FeedError>("body".to_string()));
    assert_eq!(block_on(within(answer, pending(), 20)), Ok("body".into()));
    // An answer that is there when the deadline ends still counts.
    assert_eq!(block_on(within(ready(Ok(1)), ready(()), 20)), Ok(1));
    let refused = FeedError::Transport("no".into());
    let read = ready(Err::<(), _>(refused.clone()));
    assert_eq!(block_on(within(read, pending(), 20)), Err(refused));
}

#[test]
fn the_deadline_covers_every_step_of_a_read() {
    // Headers arrive, the body never does.
    let headers = Cell::new(false);
    let read = async {
        headers.set(true);
        pending::<Result<(), FeedError>>().await
    };
    assert_eq!(block_on(within(read, ready(()), 5)), Err(FeedError::Timeout(5)));
    assert!(headers.get());
}

#[test]
fn a_search_that_times_out_fails_the_poll() {
    let f = FakeFeed::strict();
    f.fail_with(SEARCH, FeedError::Timeout(20));
    let me = Identity {
        id: "9".into(),
        login: "x[bot]".into(),
        name: "x".into(),
    };
    let opts: GithubSource =
        serde_json::from_str(r#"{"broker":"B","labels":{"org":"CycleFive","tag":"claude"}}"#).unwrap();
    let selves = Selves::github(&me, &Identities::default());
    let e = block_on(poll_claims(&f, &selves, &opts, None, now()))
        .err()
        .unwrap();
    assert_eq!(e.to_string(), "timed out: no complete answer within 20 s");
}

// ---------- one item fails alone ----------

#[test]
fn a_poll_without_failures_has_no_problem() {
    let p = poll_at(&feed_of(&[1, 2]), None, now());
    assert_eq!(p.state.claims.len(), 2);
    assert_eq!(p.problem, None);
}

#[test]
fn one_bad_item_does_not_stop_the_others() {
    let f = feed_of(&[1, 2, 3]);
    f.fail(&events_path(1), 500);
    let p = poll_at(&f, None, now());
    // 1 is the oldest, so it is read first; 2 and 3 are claimed all the same.
    assert_eq!(
        p.state.claims.keys().collect::<Vec<_>>(),
        [&key(2), &key(3)],
        "{:?}",
        p.state
    );
    assert_eq!(p.records.len(), 2);
    let problem = p.problem.clone().unwrap();
    assert!(!problem.stopped);
    assert!(problem.message.contains(&key(1)), "{}", problem.message);
    assert!(problem.message.contains("status 500"), "{}", problem.message);

    // It is read again although it has not changed, and its mail is not lost.
    readable(&f, 1);
    let p = poll_at(&f, Some(p.state), now() + POLL);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].reference, key(1));
    assert_eq!(p.records[0].tags, ["routed:assigned"]);
    assert!(p.state.failing.is_empty());
    assert_eq!(p.problem, None);
}

#[test]
fn an_item_that_fails_half_way_mails_nothing_and_is_mailed_whole_later() {
    let f = feed_of(&[1]);
    let comments = format!("/repos/{R}/issues/1/comments?since={L}&per_page=100&page=1");
    f.fail_with(&comments, FeedError::Timeout(20));
    let p = poll_at(&f, None, now());
    assert!(p.records.is_empty(), "{:?}", p.records);
    assert!(p.state.claims.is_empty() && p.state.skipped.is_empty());
    assert!(message(&p).contains("timed out"), "{}", message(&p));

    f.on(&comments, "[]");
    let p = poll_at(&f, Some(p.state), now() + POLL);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].tags, ["routed:assigned"]);
}

#[test]
fn an_unreadable_answer_is_one_items_failure() {
    let f = feed_of(&[1, 2]);
    f.on(&events_path(1), "<html>");
    let p = poll_at(&f, None, now());
    assert!(p.state.claims.contains_key(&key(2)));
    assert!(message(&p).contains("decode error"), "{}", message(&p));
}

// ---------- the failed state ----------

#[test]
fn an_item_that_keeps_failing_is_reported_once_and_tried_less_often() {
    let f = feed_of(&[1]);
    f.fail(&events_path(1), 500);
    let mut state = None;
    let mut reports = Vec::new();
    let mut tried = Vec::new();
    // Six hours of polls.
    for i in 0..72 {
        let before = f.calls().len();
        let p = poll_at(&f, state, now() + i * POLL);
        if f.calls().len() > before + 1 {
            tried.push(i);
        }
        reports.extend(failed_records(&p).into_iter().cloned());
        assert_eq!(p.records.len(), usize::from(i == 2), "poll {i}: {:?}", p.records);
        // The target says so for as long as it lasts, also in a poll that did not try it.
        let word = if i < 2 { "failing" } else { "failed" };
        assert!(
            message(&p).contains(&format!("{} {word}", key(1))),
            "poll {i}: {}",
            message(&p)
        );
        state = Some(p.state);
    }
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert_eq!(r.id, format!("gh:{R}:failed:1:{NOW}"));
    assert_eq!(r.title, "failed: could not be read 3 polls in a row");
    assert_eq!(
        (r.reference.as_str(), r.url.as_str()),
        (key(1).as_str(), "https://gh/1")
    );
    // Visible with `keep: "tagged"`, but nothing that addresses the agent.
    assert_eq!(r.tags, ["failed"]);
    // Three polls in a row, then after 10, 20 and 40 minutes, then hourly.
    assert_eq!(tried, [0, 1, 2, 4, 8, 16, 28, 40, 52, 64]);

    // It recovers by itself, with its mail.
    readable(&f, 1);
    let p = poll_at(&f, state, now() + 76 * POLL);
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].tags, ["routed:assigned"]);
    assert!(p.state.failing.is_empty() && p.problem.is_none());
}

#[test]
fn a_success_in_between_starts_the_count_again() {
    let f = feed_of(&[1]);
    f.fail(&events_path(1), 500);
    let p = poll_at(&f, None, now());
    let p = poll_at(&f, Some(p.state), now() + POLL);
    assert_eq!(p.state.failing[&key(1)].polls, 2);
    readable(&f, 1);
    let p = poll_at(&f, Some(p.state), now() + 2 * POLL);
    assert!(p.state.failing.is_empty());
}

#[test]
fn failing_items_are_read_after_the_others() {
    let bad: Vec<u64> = (1..=3).collect();
    let f = feed_of(&bad);
    for n in &bad {
        f.fail(&events_path(*n), 500);
    }
    let p = poll_at(&f, None, now());
    assert_eq!(p.state.failing.len(), 3);
    // A newer item comes in: it is not held up by the three before it.
    search(&f, &[1, 2, 3, 9]);
    readable(&f, 9);
    let p = poll_at(&f, Some(p.state), now() + POLL);
    assert_eq!(p.state.claims.keys().collect::<Vec<_>>(), [&key(9)]);
}

#[test]
fn an_outage_is_not_tried_item_by_item() {
    let all: Vec<u64> = (1..=9).collect();
    let f = feed_of(&all);
    for n in &all {
        f.fail_with(&events_path(*n), FeedError::Timeout(20));
    }
    let p = poll_at(&f, None, now());
    assert_eq!(f.calls().len(), 1 + 3, "{:?}", f.calls());
    // Nothing could be read at all, so this was no successful poll.
    assert!(p.problem.unwrap().stopped);
}

#[test]
fn a_rate_limit_stops_the_poll_and_is_no_items_failure() {
    let limited = [
        FeedError::Status {
            status: 429,
            message: "slow down".into(),
        },
        FeedError::Status {
            status: 403,
            message: "You have exceeded a secondary rate limit.".into(),
        },
        FeedError::Status {
            status: 401,
            message: "Bad credentials".into(),
        },
    ];
    for e in limited {
        let f = feed_of(&[1, 2, 3]);
        f.fail_with(&events_path(2), e.clone());
        let p = poll_at(&f, None, now());
        // What was read before it is kept; what comes after waits.
        assert_eq!(p.state.claims.keys().collect::<Vec<_>>(), [&key(1)], "{e}");
        assert!(!f.calls().contains(&events_path(3)), "{e}");
        assert!(p.state.failing.is_empty(), "{e}");
        let problem = p.problem.unwrap();
        assert!(
            problem.stopped && problem.message.starts_with("stopped early"),
            "{e}"
        );
    }
    // Any other 403 is about the item.
    let f = feed_of(&[1, 2]);
    f.fail(&events_path(1), 403);
    let p = poll_at(&f, None, now());
    assert!(p.state.claims.contains_key(&key(2)));
    assert_eq!(p.state.failing.len(), 1);
}

#[test]
fn a_vanished_claim_that_cannot_be_looked_up_fails_alone() {
    let f = feed_of(&[1, 2]);
    let p = poll_at(&f, None, now());
    assert_eq!(p.state.claims.len(), 2);
    search(&f, &[]);
    f.fail(&format!("/repos/{R}/issues/1"), 500);
    f.on(
        &format!("/repos/{R}/issues/2"),
        r#"{"state":"closed","labels":[{"name":"assigned:claude"}]}"#,
    );
    let mut state = p.state;
    let mut titles = Vec::new();
    for i in 1..=3 {
        let p = poll_at(&f, Some(state), now() + i * POLL);
        titles.extend(p.records.iter().map(|r| r.title.clone()));
        assert!(message(&p).contains(&key(1)));
        state = p.state;
    }
    assert_eq!(
        titles,
        ["released: closed", "failed: could not be read 3 polls in a row"]
    );
    // The claim is kept: nothing says that it ended.
    assert_eq!(state.claims.keys().collect::<Vec<_>>(), [&key(1)]);
}

#[test]
fn a_failure_is_forgotten_when_the_item_no_longer_waits() {
    let f = feed_of(&[1]);
    f.fail(&events_path(1), 500);
    let p = poll_at(&f, None, now());
    // Closed or unlabelled before it was ever a claim.
    search(&f, &[]);
    let p = poll_at(&f, Some(p.state), now() + POLL);
    assert!(p.state.failing.is_empty());
    assert_eq!(p.problem, None);
}

#[test]
fn many_failing_items_are_counted_not_listed() {
    let all: Vec<u64> = (1..=5).collect();
    let f = feed_of(&all);
    let mut state = None;
    for n in &all {
        f.fail(&events_path(*n), 500);
    }
    // Three fail per poll, the others are not reached; let two of them through first.
    for i in 0..2 {
        search(&f, if i == 0 { &[1, 2] } else { &all });
        state = Some(poll_at(&f, state, now() + i * POLL).state);
    }
    let p = poll_at(&f, state, now() + 2 * POLL);
    assert_eq!(p.state.failing.len(), 5, "{:?}", p.state.failing);
    assert!(message(&p).ends_with("; and 2 more"), "{}", message(&p));
}

#[test]
fn state_stored_before_failures_were_tracked_still_loads() {
    let old: ClaimsState = serde_json::from_str(r#"{"claims":{},"skipped":{}}"#).unwrap();
    assert!(old.failing.is_empty());
}
