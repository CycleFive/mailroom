mod support;

use mailroom_logic::config::{GithubSource, Keep, WakeConfig};
use mailroom_logic::feed::{Identity, Poll, PollError};
use mailroom_logic::filter::apply;
use mailroom_logic::github::{poll_repo, GithubState};
use mailroom_logic::identity::{Identities, Selves};
use mailroom_logic::record::{Kind, NewRecord};
use mailroom_logic::time::epoch;
use mailroom_logic::wake::{wakeable, Head};
use pollster::block_on;
use support::FakeFeed;

const R: &str = "CycleFive/kharon";
const LAST_CHECK: &str = "2026-11-18T10:00:00Z";
const NOW: &str = "2026-11-18T12:00:00Z";

const ISSUES: &str = "/repos/CycleFive/kharon/issues?state=all&sort=updated&direction=desc&per_page=50";
const PULLS: &str = "/repos/CycleFive/kharon/pulls?state=all&sort=updated&direction=desc&per_page=50";
const ICOMMENTS: &str = "/repos/CycleFive/kharon/issues/comments?sort=created&direction=desc&per_page=50";
const RCOMMENTS: &str = "/repos/CycleFive/kharon/pulls/comments?sort=created&direction=desc&per_page=50";
const REVIEWS_P1: &str = "/repos/CycleFive/kharon/pulls/4/reviews?per_page=100&page=1";
const EVENTS: &str = "/repos/CycleFive/kharon/issues/events?per_page=50";

fn me() -> Identity {
    Identity {
        id: "9".into(),
        login: "claudeduet[bot]".into(),
        name: "Claude Duet".into(),
    }
}

fn selves() -> Selves {
    Selves::github(&me(), &Identities::default())
}

fn opts(review_label: Option<&str>, skip_self: bool) -> GithubSource {
    let label = review_label
        .map(|l| format!(r#","review_label":"{l}""#))
        .unwrap_or_default();
    let json = format!(r#"{{"broker":"B","repos":["{R}"],"skip_self":{skip_self}{label}}}"#);
    serde_json::from_str(&json).unwrap()
}

fn state() -> GithubState {
    GithubState {
        last_issue_number: 5,
        last_pr_number: 5,
        last_issue_comment_id: 100,
        last_review_comment_id: 100,
        last_event_id: 100,
        last_check_at: LAST_CHECK.into(),
        heads: Default::default(),
        ci_seen: Default::default(),
        ci_ready: false,
    }
}

/// A feed with all five always-made requests registered as empty lists.
fn feed() -> FakeFeed {
    let f = FakeFeed::new();
    for p in [ISSUES, PULLS, ICOMMENTS, RCOMMENTS, EVENTS] {
        f.on(p, "[]");
    }
    f
}

fn try_poll(
    f: &FakeFeed,
    o: &GithubSource,
    prev: Option<GithubState>,
) -> Result<Poll<GithubState>, PollError> {
    block_on(poll_repo(f, &selves(), R, o, prev, epoch(NOW).unwrap(), &[]))
}

fn poll(f: &FakeFeed, prev: Option<GithubState>) -> Poll<GithubState> {
    try_poll(f, &opts(Some("review:claude"), true), prev).unwrap()
}

/// The fixtures below are written by a member of the organization.
const TEAM: &str = r#""author_association":"MEMBER""#;

fn issue(n: u64, login: &str, extra: &str) -> String {
    format!(
        r#"{{"number":{n},"title":"Issue {n}","body":"body {n}","html_url":"https://gh/i/{n}","created_at":"2026-11-18T11:00:00Z","updated_at":"2026-11-18T11:00:00Z","user":{{"login":"{login}"}},{TEAM},"state":"open"{extra}}}"#
    )
}

fn pull(n: u64, login: &str, updated: &str, extra: &str) -> String {
    format!(
        r#"{{"number":{n},"title":"PR {n}","body":"pr body {n}","html_url":"https://gh/p/{n}","created_at":"2026-11-18T11:00:00Z","updated_at":"{updated}","user":{{"login":"{login}"}},{TEAM},"head":{{"ref":"x"}}{extra}}}"#
    )
}

fn icomment(id: u64, login: &str, body: &str, issue_no: u64, ts: &str) -> String {
    format!(
        r#"{{"id":{id},"body":"{body}","html_url":"https://gh/c/{id}","issue_url":"https://api.github.com/repos/CycleFive/kharon/issues/{issue_no}","created_at":"{ts}","user":{{"login":"{login}"}},{TEAM}}}"#
    )
}

fn rcomment(id: u64, login: &str, body: &str, pr_no: u64) -> String {
    format!(
        r#"{{"id":{id},"body":"{body}","html_url":"https://gh/rc/{id}","pull_request_url":"https://api.github.com/repos/CycleFive/kharon/pulls/{pr_no}","created_at":"2026-11-18T11:00:00Z","user":{{"login":"{login}"}},{TEAM}}}"#
    )
}

fn review(id: u64, login: &str, state: &str, submitted: Option<&str>) -> String {
    let sub = submitted
        .map(|s| format!(r#""submitted_at":"{s}""#))
        .unwrap_or_else(|| r#""submitted_at":null"#.to_string());
    format!(
        r#"{{"id":{id},"state":"{state}","body":"looks good","html_url":"https://gh/r/{id}",{sub},"user":{{"login":"{login}"}},{TEAM}}}"#
    )
}

fn event(id: u64, kind: &str, actor: &str, issue_author: &str, extra: &str) -> String {
    format!(
        r#"{{"id":{id},"event":"{kind}","created_at":"2026-11-18T11:00:00Z","actor":{{"login":"{actor}"}},"issue":{{"number":3,"html_url":"https://gh/i/3","user":{{"login":"{issue_author}"}}}}{extra}}}"#
    )
}

fn list(items: &[String]) -> String {
    format!("[{}]", items.join(","))
}

fn tags(r: &NewRecord) -> Vec<&str> {
    r.tags.iter().map(String::as_str).collect()
}

#[test]
fn first_contact_sets_watermarks_and_emits_nothing() {
    let f = feed();
    f.on(ISSUES, &list(&[issue(7, "a", ""), issue(3, "a", "")]));
    f.on(PULLS, &list(&[pull(9, "a", "2026-11-18T11:30:00Z", "")]));
    f.on(
        ICOMMENTS,
        &list(&[icomment(55, "a", "hi", 7, "2026-11-18T11:00:00Z")]),
    );
    f.on(RCOMMENTS, &list(&[rcomment(66, "a", "hi", 9)]));
    f.on(EVENTS, &list(&[event(77, "closed", "a", "a", "")]));
    let p = poll(&f, None);
    assert!(p.records.is_empty());
    assert_eq!(
        p.state,
        GithubState {
            last_issue_number: 7,
            last_pr_number: 9,
            last_issue_comment_id: 55,
            last_review_comment_id: 66,
            last_event_id: 77,
            last_check_at: "2026-11-18T11:59:00Z".into(),
            heads: Default::default(),
            ci_seen: Default::default(),
            ci_ready: false,
        }
    );
    assert!(f.calls().iter().all(|c| !c.contains("/reviews")));
    // Five activity lists, then the repository (404 here: CI stays unread and the poll
    // still succeeds). Workflow runs are not asked for when the repository cannot be read.
    assert_eq!(f.calls().len(), 6);
}

#[test]
fn new_issue_becomes_record() {
    let f = feed();
    f.on(ISSUES, &list(&[issue(7, "alice", ""), issue(5, "bob", "")]));
    let p = poll(&f, Some(state()));
    assert_eq!(p.records.len(), 1);
    let r = &p.records[0];
    assert_eq!(r.kind, Kind::Issue);
    assert_eq!(r.id, "gh:CycleFive/kharon:issue:7");
    assert_eq!(r.reference, "CycleFive/kharon#7");
    assert_eq!(r.actor, "alice");
    assert_eq!(r.title, "Issue 7");
    assert_eq!(r.body, "body 7");
    assert_eq!(r.url, "https://gh/i/7");
    assert_eq!(r.ts, "2026-11-18T11:00:00Z");
    assert!(r.tags.is_empty());
    assert_eq!(p.state.last_issue_number, 7);
}

#[test]
fn pull_requests_in_issue_list_are_skipped() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(8, "alice", r#","pull_request":{"url":"x"}"#)]),
    );
    let p = poll(&f, Some(state()));
    assert!(p.records.is_empty());
}

#[test]
fn issue_assigned_to_bot_is_tagged() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", r#","assignees":[{"login":"claudeduet[bot]"}]"#)]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(tags(&p.records[0]), ["routed:assigned"]);
}

#[test]
fn pr_with_review_label_or_requested_reviewer_is_routed_review() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[
            pull(
                7,
                "alice",
                "2026-11-18T09:00:00Z",
                r#","labels":[{"name":"review:claude"}]"#,
            ),
            pull(
                6,
                "alice",
                "2026-11-18T09:00:00Z",
                r#","requested_reviewers":[{"login":"claudeduet[bot]"}]"#,
            ),
        ]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(p.records.len(), 2);
    for r in &p.records {
        assert_eq!(r.kind, Kind::Pr);
        assert_eq!(tags(r), ["routed:review"]);
    }
    assert_eq!(p.records[0].id, "gh:CycleFive/kharon:pr:7");
    assert_eq!(p.state.last_pr_number, 7);
}

#[test]
fn mention_is_case_insensitive_and_uses_slug() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", "").replace("body 7", "@ClaudeDuet please")]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(tags(&p.records[0]), ["routed:mention"]);
}

#[test]
fn comment_on_bots_pr_is_mine() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[pull(4, "claudeduet[bot]", "2026-11-18T09:00:00Z", "")]),
    );
    f.on(
        ICOMMENTS,
        &list(&[
            icomment(101, "alice", "on mine", 4, "2026-11-18T11:00:00Z"),
            icomment(102, "alice", "on other", 3, "2026-11-18T11:00:00Z"),
        ]),
    );
    f.on(RCOMMENTS, &list(&[rcomment(103, "alice", "inline", 4)]));
    let p = poll(&f, Some(state()));
    assert_eq!(p.records.len(), 3);
    let by = |id: &str| p.records.iter().find(|r| r.id.ends_with(id)).unwrap();
    assert_eq!(tags(by("issue_comment:101")), ["mine"]);
    assert!(by("issue_comment:102").tags.is_empty());
    assert_eq!(by("review_comment:103").kind, Kind::ReviewComment);
    assert_eq!(tags(by("review_comment:103")), ["mine"]);
    assert_eq!(by("issue_comment:101").title, "");
    assert_eq!(by("issue_comment:101").reference, "CycleFive/kharon#4");
}

fn with_reviews(f: &FakeFeed, reviews: &[String]) {
    f.on(
        PULLS,
        &list(&[pull(4, "claudeduet[bot]", "2026-11-18T11:00:00Z", "")]),
    );
    f.on(REVIEWS_P1, &list(reviews));
}

#[test]
fn review_is_kept_only_when_submitted_after_last_check() {
    let f = feed();
    with_reviews(
        &f,
        &[
            review(1, "alice", "COMMENTED", Some("2026-11-18T09:00:00Z")),
            review(2, "bob", "APPROVED", Some("2026-11-18T10:30:00Z")),
        ],
    );
    let p = poll(&f, Some(state()));
    let reviews: Vec<_> = p.records.iter().filter(|r| r.kind == Kind::Review).collect();
    assert_eq!(reviews.len(), 1);
    let r = reviews[0];
    assert_eq!(r.title, "APPROVED");
    assert_eq!(r.id, "gh:CycleFive/kharon:review:2");
    assert_eq!(r.ts, "2026-11-18T10:30:00Z");
    assert_eq!(r.reference, "CycleFive/kharon#4");
    assert_eq!(tags(r), ["mine"]);
}

#[test]
fn pending_review_without_submitted_at_is_skipped() {
    let f = feed();
    with_reviews(&f, &[review(1, "alice", "PENDING", None)]);
    let p = poll(&f, Some(state()));
    assert!(p.records.iter().all(|r| r.kind != Kind::Review));
}

#[test]
fn reviews_fetched_only_for_pulls_updated_since_last_check() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[
            pull(4, "a", "2026-11-18T11:00:00Z", ""),
            pull(3, "a", "2026-11-18T09:00:00Z", ""),
        ]),
    );
    f.on(REVIEWS_P1, "[]");
    poll(&f, Some(state()));
    let reviews: Vec<_> = f.calls().into_iter().filter(|c| c.contains("/reviews")).collect();
    assert_eq!(reviews, [REVIEWS_P1]);
}

#[test]
fn labeled_event_with_review_label_is_routed_review() {
    let f = feed();
    f.on(
        EVENTS,
        &list(&[event(
            101,
            "labeled",
            "alice",
            "alice",
            r#","label":{"name":"review:claude"}"#,
        )]),
    );
    let p = poll(&f, Some(state()));
    let r = &p.records[0];
    assert_eq!(r.kind, Kind::Event);
    assert_eq!(r.title, "labeled review:claude");
    assert_eq!(r.id, "gh:CycleFive/kharon:event:101");
    assert_eq!(r.actor, "alice");
    assert_eq!(r.body, "");
    assert_eq!(r.url, "https://gh/i/3");
    assert_eq!(r.reference, "CycleFive/kharon#3");
    assert_eq!(tags(r), ["routed:review"]);
}

#[test]
fn assigned_event_for_someone_else_has_no_routed_tag() {
    let f = feed();
    f.on(
        EVENTS,
        &list(&[
            event(
                101,
                "assigned",
                "alice",
                "alice",
                r#","assignee":{"login":"bob"}"#,
            ),
            event(
                102,
                "assigned",
                "alice",
                "alice",
                r#","assignee":{"login":"claudeduet[bot]"}"#,
            ),
            event(
                103,
                "review_requested",
                "alice",
                "claudeduet[bot]",
                r#","requested_reviewer":{"login":"claudeduet[bot]"}"#,
            ),
        ]),
    );
    let p = poll(&f, Some(state()));
    let by = |id: &str| p.records.iter().find(|r| r.id.ends_with(id)).unwrap();
    assert_eq!(by("event:101").title, "assigned bob");
    assert!(by("event:101").tags.is_empty());
    assert_eq!(tags(by("event:102")), ["routed:assigned"]);
    assert_eq!(by("event:103").title, "review_requested claudeduet[bot]");
    assert_eq!(tags(by("event:103")), ["routed:review", "mine"]);
}

#[test]
fn unlisted_event_types_are_ignored() {
    let f = feed();
    f.on(EVENTS, &list(&[event(150, "subscribed", "alice", "alice", "")]));
    let p = poll(&f, Some(state()));
    assert!(p.records.is_empty());
    assert_eq!(p.state.last_event_id, 150);
}

#[test]
fn own_activity_is_skipped_but_advances_watermarks() {
    let f = feed();
    let bot = "claudeduet[bot]";
    f.on(ISSUES, &list(&[issue(7, bot, "")]));
    f.on(PULLS, &list(&[pull(8, bot, "2026-11-18T09:00:00Z", "")]));
    f.on(
        ICOMMENTS,
        &list(&[icomment(120, bot, "x", 7, "2026-11-18T11:00:00Z")]),
    );
    f.on(RCOMMENTS, &list(&[rcomment(121, bot, "x", 8)]));
    f.on(EVENTS, &list(&[event(122, "closed", bot, bot, "")]));
    let p = poll(&f, Some(state()));
    assert!(p.records.is_empty());
    assert_eq!(
        (
            p.state.last_issue_number,
            p.state.last_pr_number,
            p.state.last_issue_comment_id,
            p.state.last_review_comment_id,
            p.state.last_event_id
        ),
        (7, 8, 120, 121, 122)
    );
    // With skip_self off the same activity is emitted.
    let p = try_poll(&f, &opts(None, false), Some(state())).unwrap();
    assert_eq!(p.records.len(), 5);
}

#[test]
fn body_excerpt_is_600_chars_with_marker() {
    let f = feed();
    let long = "é".repeat(700);
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", "").replace("body 7", &format!("  {long}  "))]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(p.records[0].body, format!("{} [...]", "é".repeat(600)));
}

#[test]
fn null_body_is_empty_string() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", "").replace(r#""body 7""#, "null")]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(p.records[0].body, "");
}

#[test]
fn last_check_at_is_stored_sixty_seconds_early() {
    let f = feed();
    let p = poll(&f, Some(state()));
    assert_eq!(p.state.last_check_at, "2026-11-18T11:59:00Z");
    assert_eq!(p.state.last_issue_number, 5);
}

#[test]
fn any_failed_request_returns_err() {
    let f = feed();
    f.fail(RCOMMENTS, 502);
    assert!(try_poll(&f, &opts(None, true), Some(state())).is_err());
    assert!(try_poll(&f, &opts(None, true), None).is_err());
}

#[test]
fn records_are_sorted_by_ts() {
    let f = feed();
    f.on(ISSUES, &list(&[issue(7, "alice", "")])); // 11:00
    f.on(
        ICOMMENTS,
        &list(&[
            icomment(101, "alice", "late", 7, "2026-11-18T11:40:00Z"),
            icomment(102, "alice", "early", 7, "2026-11-18T10:20:00Z"),
        ]),
    );
    let p = poll(&f, Some(state()));
    let ids: Vec<_> = p.records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "gh:CycleFive/kharon:issue_comment:102",
            "gh:CycleFive/kharon:issue:7",
            "gh:CycleFive/kharon:issue_comment:101",
        ]
    );
}

fn reviews_page(_n: u64, first_id: u64, count: u64, submitted: &str) -> String {
    list(
        &(first_id..first_id + count)
            .map(|id| review(id, "alice", "COMMENTED", Some(submitted)))
            .collect::<Vec<_>>(),
    )
}

fn page_path(n: u64) -> String {
    format!("/repos/CycleFive/kharon/pulls/4/reviews?per_page=100&page={n}")
}

fn gaps(p: &Poll<GithubState>) -> Vec<&NewRecord> {
    p.records.iter().filter(|r| r.kind == Kind::Gap).collect()
}

#[test]
fn review_past_the_hundredth_is_recorded() {
    let f = feed();
    f.on(PULLS, &list(&[pull(4, "a", "2026-11-18T11:00:00Z", "")]));
    f.on(&page_path(1), &reviews_page(1, 1, 100, "2026-11-18T09:00:00Z"));
    let mut page2: Vec<String> = (101..120)
        .map(|id| review(id, "alice", "COMMENTED", Some("2026-11-18T09:00:00Z")))
        .collect();
    page2.push(review(120, "bob", "APPROVED", Some("2026-11-18T11:30:00Z")));
    f.on(&page_path(2), &list(&page2));
    let p = poll(&f, Some(state()));
    let reviews: Vec<_> = p.records.iter().filter(|r| r.kind == Kind::Review).collect();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].id, "gh:CycleFive/kharon:review:120");
    assert!(gaps(&p).is_empty());
    assert_eq!(f.calls().iter().filter(|c| c.contains("/reviews")).count(), 2);
}

#[test]
fn ten_full_review_pages_yield_a_gap_record() {
    let f = feed();
    f.on(PULLS, &list(&[pull(4, "a", "2026-11-18T11:00:00Z", "")]));
    for n in 1..=10 {
        f.on(
            &page_path(n),
            &reviews_page(n, (n - 1) * 100 + 1, 100, "2026-11-18T09:00:00Z"),
        );
    }
    let p = poll(&f, Some(state()));
    let g = gaps(&p);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].id, format!("gh:gap:{R}:reviews:4:{}", epoch(NOW).unwrap()));
    assert_eq!(g[0].reference, R);
    assert_eq!(g[0].url, "https://github.com/CycleFive/kharon");
    assert_eq!(f.calls().iter().filter(|c| c.contains("/reviews")).count(), 10);
}

#[test]
fn a_failing_reviews_page_fails_the_poll() {
    let f = feed();
    f.on(PULLS, &list(&[pull(4, "a", "2026-11-18T11:00:00Z", "")]));
    f.on(&page_path(1), &reviews_page(1, 1, 100, "2026-11-18T09:00:00Z"));
    f.fail(&page_path(2), 500);
    assert!(try_poll(&f, &opts(None, true), Some(state())).is_err());
}

fn full<F: Fn(u64) -> String>(first: u64, make: F) -> String {
    list(&(first..first + 50).map(make).collect::<Vec<_>>())
}

#[test]
fn full_all_new_list_pages_back_and_yields_no_gap() {
    let f = feed();
    // issue comments ids 101..=150 are all above the stored 100
    f.on(
        ICOMMENTS,
        &full(101, |id| icomment(id, "a", "x", 3, "2026-11-18T11:00:00Z")),
    );
    // page 2 reaches an already-seen comment, so the read is complete
    f.on(
        &format!("{ICOMMENTS}&page=2"),
        &list(&[icomment(100, "a", "x", 3, "2026-11-18T11:00:00Z")]),
    );
    let p = poll(&f, Some(state()));
    assert!(gaps(&p).is_empty());
    assert_eq!(
        p.records.iter().filter(|r| r.kind == Kind::IssueComment).count(),
        50
    );
    assert_eq!(p.state.last_issue_comment_id, 150);
    assert_eq!(
        f.calls().iter().filter(|c| c.contains("issues/comments")).count(),
        2
    );
}

#[test]
fn list_still_full_at_the_page_cap_yields_one_gap_naming_it() {
    let f = feed();
    for pg in 1..=5u64 {
        let path = if pg == 1 {
            ICOMMENTS.to_string()
        } else {
            format!("{ICOMMENTS}&page={pg}")
        };
        f.on(
            &path,
            &full(101 + (pg - 1) * 50, |id| {
                icomment(id, "a", "x", 3, "2026-11-18T11:00:00Z")
            }),
        );
    }
    let p = poll(&f, Some(state()));
    let g = gaps(&p);
    assert_eq!(g.len(), 1);
    assert_eq!(
        g[0].id,
        format!("gh:gap:{R}:issue_comments:{}", epoch(NOW).unwrap())
    );
    assert_eq!(g[0].src, mailroom_logic::record::Src::Github);
    assert_eq!(g[0].ts, NOW);
    assert_eq!(g[0].reference, R);
    assert_eq!(g[0].url, "https://github.com/CycleFive/kharon");
    assert!(g[0].title.contains("issue_comments"));
    assert!(g[0].title.contains(R));
    assert!(g[0].tags.is_empty());
    assert_eq!(
        p.records.iter().filter(|r| r.kind == Kind::IssueComment).count(),
        250
    );
}

#[test]
fn event_list_still_full_at_the_page_cap_yields_events_gap() {
    let f = feed();
    for pg in 1..=5u64 {
        let path = if pg == 1 {
            EVENTS.to_string()
        } else {
            format!("{EVENTS}&page={pg}")
        };
        f.on(
            &path,
            &full(101 + (pg - 1) * 50, |id| event(id, "subscribed", "a", "a", "")),
        );
    }
    let p = poll(&f, Some(state()));
    let g = gaps(&p);
    assert_eq!(g.len(), 1);
    assert!(g[0].id.contains(":events:"));
}

#[test]
fn full_list_with_an_already_seen_item_yields_no_gap() {
    let f = feed();
    // id 100 equals the stored watermark: already seen
    f.on(
        ICOMMENTS,
        &full(100, |id| icomment(id, "a", "x", 3, "2026-11-18T11:00:00Z")),
    );
    assert!(gaps(&poll(&f, Some(state()))).is_empty());
}

#[test]
fn first_contact_never_yields_a_gap() {
    let f = feed();
    f.on(
        ICOMMENTS,
        &full(101, |id| icomment(id, "a", "x", 3, "2026-11-18T11:00:00Z")),
    );
    assert!(poll(&f, None).records.is_empty());
}

#[test]
fn each_list_has_its_own_gap_name() {
    let f = feed();
    f.on(ISSUES, &full(6, |n| issue(n, "a", "")));
    f.on(PULLS, &full(6, |n| pull(n, "a", "2026-11-18T09:00:00Z", "")));
    f.on(RCOMMENTS, &full(101, |id| rcomment(id, "a", "x", 3)));
    for pg in 2..=5u64 {
        f.on(
            &format!("{RCOMMENTS}&page={pg}"),
            &full(101 + (pg - 1) * 50, |id| rcomment(id, "a", "x", 3)),
        );
    }
    let p = poll(&f, Some(state()));
    let mut names: Vec<String> = gaps(&p)
        .iter()
        .map(|g| g.id.split(':').nth(3).unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["issues", "pulls", "review_comments"]);
}

const PR_FIELD: &str = r#","pull_request":{"url":"x"}"#;

#[test]
fn issue_list_full_of_pull_requests_is_no_gap() {
    let f = feed();
    let mut st = state();
    st.last_issue_number = 0;
    st.last_pr_number = 60;
    f.on(ISSUES, &full(11, |n| issue(n, "a", PR_FIELD)));
    f.on(PULLS, &full(11, |n| pull(n, "a", "2026-11-18T09:00:00Z", "")));
    let p = poll(&f, Some(st));
    let ids: Vec<_> = gaps(&p).iter().map(|g| g.id.clone()).collect();
    assert!(ids.is_empty(), "{ids:?}");
}

#[test]
fn mixed_issue_list_above_both_watermarks_is_an_issues_gap() {
    let f = feed();
    let mut st = state();
    st.last_issue_number = 5;
    st.last_pr_number = 60;
    f.on(
        ISSUES,
        &full(61, |n| issue(n, "a", if n % 2 == 0 { PR_FIELD } else { "" })),
    );
    let p = poll(&f, Some(st));
    let issue_gaps: Vec<_> = gaps(&p)
        .into_iter()
        .filter(|g| g.id.contains(":issues:"))
        .collect();
    assert_eq!(issue_gaps.len(), 1);
}

fn poll_claimed(f: &FakeFeed, claimed: &[u64]) -> Poll<GithubState> {
    block_on(poll_repo(
        f,
        &selves(),
        R,
        &opts(Some("review:claude"), true),
        Some(state()),
        epoch(NOW).unwrap(),
        claimed,
    ))
    .unwrap()
}

/// An event on item `n` instead of the helper's fixed #3.
fn event_on(n: u64, id: u64, kind: &str) -> String {
    event(id, kind, "alice", "alice", "").replace("\"number\":3", &format!("\"number\":{n}"))
}

#[test]
fn activity_on_a_claimed_item_is_tagged_claimed() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[
            pull(4, "alice", "2026-11-18T11:00:00Z", ""),
            pull(5, "alice", "2026-11-18T11:00:00Z", ""),
        ]),
    );
    f.on(
        REVIEWS_P1,
        &list(&[review(1, "alice", "APPROVED", Some("2026-11-18T11:00:00Z"))]),
    );
    f.on(
        "/repos/CycleFive/kharon/pulls/5/reviews?per_page=100&page=1",
        &list(&[review(2, "alice", "APPROVED", Some("2026-11-18T11:00:00Z"))]),
    );
    f.on(
        ICOMMENTS,
        &list(&[
            icomment(101, "alice", "on four", 4, "2026-11-18T11:00:00Z"),
            icomment(102, "alice", "on five", 5, "2026-11-18T11:00:00Z"),
        ]),
    );
    f.on(
        RCOMMENTS,
        &list(&[
            rcomment(103, "alice", "inline four", 4),
            rcomment(104, "alice", "inline five", 5),
        ]),
    );
    f.on(
        EVENTS,
        &list(&[event_on(4, 105, "closed"), event_on(5, 106, "closed")]),
    );
    let p = poll_claimed(&f, &[4]);
    let mut seen = 0;
    for r in p.records.iter().filter(|r| r.kind != Kind::Pr) {
        seen += 1;
        let claimed = r.tags.iter().any(|t| t == "claimed");
        assert_eq!(
            claimed,
            r.reference == "CycleFive/kharon#4",
            "{} {:?}",
            r.id,
            r.tags
        );
    }
    assert_eq!(seen, 8);
}

#[test]
fn claimed_does_not_displace_other_tags() {
    let f = feed();
    f.on(
        ICOMMENTS,
        &list(&[icomment(
            101,
            "alice",
            "@claudeduet look",
            4,
            "2026-11-18T11:00:00Z",
        )]),
    );
    let p = poll_claimed(&f, &[4]);
    assert_eq!(tags(&p.records[0]), ["routed:mention", "claimed"]);
}

#[test]
fn new_issues_and_pull_requests_are_not_tagged_claimed() {
    let f = feed();
    f.on(PULLS, &list(&[pull(4, "alice", "2026-11-18T09:00:00Z", "")]));
    let mut st = state();
    st.last_pr_number = 3;
    st.last_issue_number = 3;
    f.on(ISSUES, &list(&[issue(4, "alice", "")]));
    let p = block_on(poll_repo(
        &f,
        &selves(),
        R,
        &opts(Some("review:claude"), true),
        Some(st),
        epoch(NOW).unwrap(),
        &[4],
    ))
    .unwrap();
    assert!(p.records.iter().any(|r| r.kind == Kind::Issue));
    assert!(p.records.iter().any(|r| r.kind == Kind::Pr));
    for r in &p.records {
        assert!(!r.tags.iter().any(|t| t == "claimed"), "{} {:?}", r.id, r.tags);
    }
}

/// The same fixture with GitHub reporting `association` for its author.
fn by_association(fixture: &str, association: &str) -> String {
    assert!(fixture.contains(TEAM));
    fixture.replace(TEAM, &format!(r#""author_association":"{association}""#))
}

const MENTION: &str = "@claudeduet look";

/// One poll holding a mention by `login` in every kind of text: an issue, a pull request,
/// an issue comment, a review comment and a review, the last three on someone else's items.
fn mentions_everywhere(login: &str, association: &str, o: &GithubSource) -> Vec<NewRecord> {
    let f = feed();
    let as_them = |fixture: String| list(&[by_association(&fixture, association)]);
    f.on(ISSUES, &as_them(issue(7, login, "").replace("body 7", MENTION)));
    let pr = pull(8, login, "2026-11-18T11:00:00Z", "").replace("pr body 8", MENTION);
    f.on(PULLS, &as_them(pr));
    f.on(
        ICOMMENTS,
        &as_them(icomment(101, login, MENTION, 3, "2026-11-18T11:00:00Z")),
    );
    f.on(RCOMMENTS, &as_them(rcomment(102, login, MENTION, 3)));
    f.on(
        "/repos/CycleFive/kharon/pulls/8/reviews?per_page=100&page=1",
        &as_them(review(1, login, "COMMENTED", Some("2026-11-18T11:00:00Z")).replace("looks good", MENTION)),
    );
    let records = try_poll(&f, o, Some(state())).unwrap().records;
    assert_eq!(records.len(), 5);
    records
}

fn opts_trusting(login: &str) -> GithubSource {
    serde_json::from_str(&format!(
        r#"{{"broker":"B","repos":["{R}"],"labels":{{"org":"CycleFive","tag":"claude","trusted_labelers":["{login}"]}}}}"#
    ))
    .unwrap()
}

#[test]
fn a_mention_by_an_owner_member_or_collaborator_is_routed() {
    for association in ["OWNER", "MEMBER", "COLLABORATOR"] {
        for r in mentions_everywhere("alice", association, &opts(None, true)) {
            assert_eq!(tags(&r), ["routed:mention"], "{association} {}", r.id);
        }
    }
}

#[test]
fn a_mention_by_anyone_else_is_kept_but_not_routed() {
    for association in [
        "CONTRIBUTOR",
        "FIRST_TIME_CONTRIBUTOR",
        "FIRST_TIMER",
        "MANNEQUIN",
        "NONE",
        "",
    ] {
        for r in mentions_everywhere("mallory", association, &opts(None, true)) {
            assert_eq!(tags(&r), ["untrusted-author"], "{association:?} {}", r.id);
            assert_eq!(r.body, MENTION);
        }
    }
}

#[test]
fn a_missing_association_is_untrusted() {
    let f = feed();
    let c = icomment(101, "mallory", MENTION, 3, "2026-11-18T11:00:00Z");
    f.on(ICOMMENTS, &list(&[c.replace(&format!(",{TEAM}"), "")]));
    let p = poll(&f, Some(state()));
    assert_eq!(tags(&p.records[0]), ["untrusted-author"]);
}

#[test]
fn a_listed_login_is_trusted_whatever_its_association() {
    let o = opts_trusting("Other-Agent[bot]");
    for association in ["CONTRIBUTOR", "NONE"] {
        for r in mentions_everywhere("other-agent[bot]", association, &o) {
            assert_eq!(tags(&r), ["routed:mention"], "{association} {}", r.id);
        }
        // The list holds whole logins: a user cannot stand in for the app of that name.
        for r in mentions_everywhere("other-agent", association, &o) {
            assert_eq!(tags(&r), ["untrusted-author"], "{association} {}", r.id);
        }
    }
}

#[test]
fn untrusted_text_on_the_bots_own_item_is_not_mine() {
    let f = feed();
    let theirs = |fixture: String| by_association(&fixture, "NONE");
    with_reviews(
        &f,
        &[theirs(review(
            1,
            "mallory",
            "COMMENTED",
            Some("2026-11-18T11:00:00Z"),
        ))],
    );
    f.on(
        ICOMMENTS,
        &list(&[
            theirs(icomment(101, "mallory", "hi", 4, "2026-11-18T11:00:00Z")),
            theirs(icomment(102, "mallory", MENTION, 4, "2026-11-18T11:00:00Z")),
        ]),
    );
    f.on(RCOMMENTS, &list(&[theirs(rcomment(103, "mallory", "hi", 4))]));
    let p = poll(&f, Some(state()));
    assert_eq!(p.records.len(), 4);
    for r in &p.records {
        assert_eq!(tags(r), ["untrusted-author"], "{}", r.id);
    }
}

#[test]
fn untrusted_text_that_was_not_for_the_agent_stays_untagged() {
    let f = feed();
    let c = icomment(101, "mallory", "hello", 3, "2026-11-18T11:00:00Z");
    f.on(ICOMMENTS, &list(&[by_association(&c, "NONE")]));
    let p = poll(&f, Some(state()));
    assert!(p.records[0].tags.is_empty());
}

#[test]
fn a_rule_cannot_route_untrusted_text() {
    let mut o = opts(None, true);
    o.rules = serde_json::from_str(
        r#"[{"when":{"body_contains":["@second-handle"]},"then":{"tag":"routed:mention"}}]"#,
    )
    .unwrap();
    for (association, want) in [("MEMBER", "routed:mention"), ("NONE", "untrusted-author")] {
        let f = feed();
        let c = icomment(101, "someone", "@second-handle hi", 3, "2026-11-18T11:00:00Z");
        f.on(ICOMMENTS, &list(&[by_association(&c, association)]));
        let records = try_poll(&f, &o, Some(state())).unwrap().records;
        let kept = apply(records, &o.rules, Keep::Tagged);
        assert_eq!(tags(&kept[0]), [want]);
    }
}

#[test]
fn an_untrusted_mention_does_not_wake() {
    let wake: WakeConfig =
        serde_json::from_str(r#"{"tags":["routed:mention","routed:reply","mine"]}"#).unwrap();
    let heads = |association: &str| -> Vec<Head> {
        mentions_everywhere("someone", association, &opts(None, true))
            .into_iter()
            .zip(1..)
            .map(|(r, seq)| Head {
                seq,
                tags: r.tags,
                ingested: 0,
            })
            .collect()
    };
    assert_eq!(wakeable(&heads("MEMBER"), &wake).len(), 5);
    assert!(wakeable(&heads("NONE"), &wake).is_empty());
}

fn extra_selves() -> Selves {
    let extra: Identities =
        serde_json::from_str(r#"{"github":{"ids":["351039827"],"logins":["cycle-five-agent"]}}"#).unwrap();
    Selves::github(&me(), &extra)
}

fn poll_as(f: &FakeFeed, selves: &Selves, prev: Option<GithubState>) -> Poll<GithubState> {
    block_on(poll_repo(
        f,
        selves,
        R,
        &opts(Some("review:claude"), true),
        prev,
        epoch(NOW).unwrap(),
        &[],
    ))
    .unwrap()
}

#[test]
fn an_extra_github_login_is_the_agent_for_skip_self_mine_and_routing() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(
            7,
            "alice",
            r#","assignees":[{"login":"cycle-five-agent"}]"#,
        )]),
    );
    f.on(
        PULLS,
        &list(&[pull(
            8,
            "cycle-five-agent",
            "2026-11-18T09:00:00Z",
            r#","requested_reviewers":[{"id":351039827,"login":"renamed-agent"}]"#,
        )]),
    );
    f.on(
        ICOMMENTS,
        &list(&[icomment(
            101,
            "cycle-five-agent",
            "working",
            8,
            "2026-11-18T11:00:00Z",
        )]),
    );
    let p = poll_as(&f, &extra_selves(), Some(state()));
    // The extra login's own comment is skipped; the issue assigned to it is routed;
    // the pull request it authored is skipped as self, so the review request is not a new PR record.
    assert!(
        p.records.iter().all(|r| r.actor != "cycle-five-agent"),
        "{:?}",
        p.records.iter().map(|r| (&r.id, &r.actor)).collect::<Vec<_>>()
    );
    let issue = p.records.iter().find(|r| r.kind == Kind::Issue).unwrap();
    assert_eq!(tags(issue), ["routed:assigned"]);
}

#[test]
fn a_comment_on_an_item_authored_by_an_extra_login_is_mine() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[pull(4, "cycle-five-agent", "2026-11-18T09:00:00Z", "")]),
    );
    f.on(
        ICOMMENTS,
        &list(&[icomment(101, "alice", "please look", 4, "2026-11-18T11:00:00Z")]),
    );
    let p = poll_as(&f, &extra_selves(), Some(state()));
    assert_eq!(p.records.len(), 1);
    assert_eq!(tags(&p.records[0]), ["mine"]);
}

#[test]
fn a_mention_of_an_extra_github_login_is_routed() {
    let f = feed();
    f.on(
        ICOMMENTS,
        &list(&[icomment(
            101,
            "alice",
            "@cycle-five-agent look",
            3,
            "2026-11-18T11:00:00Z",
        )]),
    );
    let p = poll_as(&f, &extra_selves(), Some(state()));
    assert_eq!(tags(&p.records[0]), ["routed:mention"]);
}

#[test]
fn github_records_carry_the_actor_id() {
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", "").replace(
            r#""user":{"login":"alice"}"#,
            r#""user":{"id":42,"login":"alice"}"#,
        )]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(p.records[0].actor, "alice");
    assert_eq!(p.records[0].actor_id, "42");
}

#[test]
fn a_stranger_whose_user_id_equals_the_github_app_id_is_not_self() {
    // me().id is the broker App ID ("9"), not a user ID. A stranger with that user ID
    // must still be mailed.
    let f = feed();
    f.on(
        ISSUES,
        &list(&[issue(7, "alice", "").replace(
            r#""user":{"login":"alice"}"#,
            r#""user":{"id":9,"login":"alice"}"#,
        )]),
    );
    let p = poll(&f, Some(state()));
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].actor, "alice");
    assert_eq!(p.records[0].actor_id, "9");
}

#[test]
fn a_review_request_for_an_extra_github_account_is_routed() {
    let f = feed();
    f.on(
        PULLS,
        &list(&[pull(
            8,
            "alice",
            "2026-11-18T09:00:00Z",
            r#","requested_reviewers":[{"id":351039827,"login":"renamed-agent"}]"#,
        )]),
    );
    let p = poll_as(&f, &extra_selves(), Some(state()));
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].kind, Kind::Pr);
    assert_eq!(tags(&p.records[0]), ["routed:review"]);
}
