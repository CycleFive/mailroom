//! Records for a pull request whose head commit moved.

mod support;

use mailroom_logic::claims::{poll_claims, ClaimsState};
use mailroom_logic::config::{GithubSource, Keep};
use mailroom_logic::feed::{Identity, Poll};
use mailroom_logic::filter::apply;
use mailroom_logic::github::{poll_repo, GithubState};
use mailroom_logic::identity::{Identities, Selves};
use mailroom_logic::record::{Kind, NewRecord};
use mailroom_logic::time::epoch;
use pollster::block_on;
use support::FakeFeed;

const R: &str = "CycleFive/kharon";
const NOW: &str = "2026-12-28T12:00:00Z";
/// When the pull request was last updated: before the stored check, so its reviews are not read.
const OLD_UPDATE: &str = "2026-12-28T09:00:00Z";
const PUSHED: &str = "2026-12-28T11:58:00Z";
const ACTIVITY: &str = "/repos/CycleFive/kharon/activity?ref=refs/heads/topic&per_page=30";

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

/// Open pull request 4 by `author`, its head at `sha` on branch `topic` of `head_repo`.
fn pull_of(author: &str, sha: &str, state: &str, head_repo: &str) -> String {
    format!(
        r#"{{"number":4,"title":"PR 4","html_url":"https://gh/p/4","state":"{state}","created_at":"{OLD_UPDATE}","updated_at":"{OLD_UPDATE}","user":{{"login":"{author}"}},"author_association":"MEMBER","head":{{"ref":"topic","sha":"{sha}","repo":{head_repo}}}}}"#
    )
}

fn here() -> String {
    format!(r#"{{"full_name":"{R}"}}"#)
}

fn push(id: u64, before: &str, after: &str, actor: &str) -> String {
    format!(
        r#"{{"id":{id},"before":"{before}","after":"{after}","timestamp":"{PUSHED}","activity_type":"push","actor":{{"login":"{actor}"}}}}"#
    )
}

fn pushes(f: &FakeFeed, newest_first: &[String]) {
    f.on(ACTIVITY, &format!("[{}]", newest_first.join(",")));
}

fn ids(rs: &[NewRecord]) -> Vec<&str> {
    rs.iter().map(|r| r.id.as_str()).collect()
}

fn tags(r: &NewRecord) -> Vec<&str> {
    r.tags.iter().map(String::as_str).collect()
}

// ---------- a watched repository ----------

/// Polls the repository with `pulls` as its pull requests and nothing else in it.
fn poll(f: &FakeFeed, pulls: &[String], prev: Option<GithubState>, claimed: &[u64]) -> Poll<GithubState> {
    let base = format!("/repos/{R}");
    for list in [
        "issues?state=all&sort=updated&direction=desc&per_page=50",
        "issues/comments?sort=created&direction=desc&per_page=50",
        "pulls/comments?sort=created&direction=desc&per_page=50",
        "issues/events?per_page=50",
    ] {
        f.on(&format!("{base}/{list}"), "[]");
    }
    f.on(
        &format!("{base}/pulls?state=all&sort=updated&direction=desc&per_page=50"),
        &format!("[{}]", pulls.join(",")),
    );
    f.on(&base, r#"{"default_branch":"master"}"#);
    f.on(
        &format!("{base}/actions/runs?per_page=50"),
        r#"{"total_count":0,"workflow_runs":[]}"#,
    );
    let opts: GithubSource = serde_json::from_str(&format!(r#"{{"broker":"B","repos":["{R}"]}}"#)).unwrap();
    block_on(poll_repo(
        f,
        &selves(),
        R,
        &opts,
        prev,
        epoch(NOW).unwrap(),
        claimed,
    ))
    .unwrap()
}

/// The state after a poll that saw pull request 4 by `author` at `a1`.
fn seen_at_a1(author: &str) -> GithubState {
    let p = poll(
        &FakeFeed::strict(),
        &[pull_of(author, "a1", "open", &here())],
        None,
        &[],
    );
    assert!(p.records.is_empty());
    assert_eq!(p.state.heads[&4], "a1");
    p.state
}

/// Pull request 4 by `author` goes from `a1` to `b2222222222`, pushed as `log` says.
fn moved(author: &str, claimed: &[u64], log: &[String]) -> Poll<GithubState> {
    let f = FakeFeed::strict();
    pushes(&f, log);
    let now = pull_of(author, "b2222222222", "open", &here());
    let p = poll(&f, &[now], Some(seen_at_a1(author)), claimed);
    assert_eq!(p.state.heads[&4], "b2222222222");
    p
}

#[test]
fn a_new_head_on_a_claimed_pull_request_is_routed() {
    let p = moved("someone", &[4], &[push(70, "a1", "b2222222222", "someone")]);
    assert_eq!(p.records.len(), 1);
    let r = &p.records[0];
    assert_eq!(r.kind, Kind::Event);
    assert_eq!(r.id, "gh:CycleFive/kharon:head:4:b2222222222:70");
    assert_eq!((r.actor.as_str(), r.ts.as_str()), ("someone", PUSHED));
    assert_eq!(r.reference, "CycleFive/kharon#4");
    assert_eq!(r.title, "head moved to b222222");
    assert!(r.body.starts_with("a1 -> b2222222222."), "{}", r.body);
    assert_eq!(r.url, "https://gh/p/4");
    assert_eq!(tags(r), ["routed:head", "claimed"]);
    // It survives a mailbox that keeps tagged records only.
    assert_eq!(apply(p.records, &[], Keep::Tagged).len(), 1);
}

#[test]
fn a_new_head_on_the_agents_own_pull_request_is_routed_as_mine() {
    let p = moved(
        "claudeduet[bot]",
        &[],
        &[push(70, "a1", "b2222222222", "lothrop")],
    );
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].actor, "lothrop");
    assert_eq!(tags(&p.records[0]), ["routed:head", "mine"]);
}

#[test]
fn a_new_head_on_any_other_pull_request_is_not_mailed() {
    let f = FakeFeed::strict();
    let now = pull_of("someone", "b2", "open", &here());
    let p = poll(&f, &[now], Some(seen_at_a1("someone")), &[]);
    assert!(p.records.is_empty(), "{:?}", ids(&p.records));
    assert!(!f.calls().iter().any(|c| c.contains("/activity")));
    // But it is known, so a claim made later starts from the right commit.
    assert_eq!(p.state.heads[&4], "b2");
}

#[test]
fn the_agents_own_push_is_not_mailed() {
    let p = moved(
        "claudeduet[bot]",
        &[4],
        &[push(70, "a1", "b2222222222", "claudeduet[bot]")],
    );
    assert!(p.records.is_empty(), "{:?}", ids(&p.records));
}

#[test]
fn anothers_push_under_the_agents_own_is_still_mailed() {
    // Two pushes between polls: someone else's, then the agent's on top.
    let p = moved(
        "claudeduet[bot]",
        &[],
        &[
            push(71, "c3", "b2222222222", "claudeduet[bot]"),
            push(70, "a1", "c3", "lothrop"),
            push(69, "00", "a1", "mallory"),
        ],
    );
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].actor, "lothrop");
    // Pushes up to the old head are not part of the move.
    let p = moved(
        "claudeduet[bot]",
        &[],
        &[
            push(71, "a1", "b2222222222", "claudeduet[bot]"),
            push(69, "00", "a1", "mallory"),
        ],
    );
    assert!(p.records.is_empty(), "{:?}", ids(&p.records));
}

#[test]
fn a_move_nobody_can_be_named_for_is_mailed_without_a_name() {
    let expect = |p: Poll<GithubState>, why: &str| {
        assert_eq!(p.records.len(), 1, "{why}");
        let r = &p.records[0];
        assert_eq!(r.id, "gh:CycleFive/kharon:head:4:b2:a1", "{why}");
        assert_eq!((r.actor.as_str(), r.ts.as_str()), ("", OLD_UPDATE), "{why}");
        assert_eq!(tags(r), ["routed:head", "claimed"], "{why}");
    };
    // The list cannot be read.
    let f = FakeFeed::strict();
    f.fail(ACTIVITY, 403);
    let now = pull_of("someone", "b2", "open", &here());
    expect(poll(&f, &[now], Some(seen_at_a1("someone")), &[4]), "refused");
    // It does not show the move yet.
    let f = FakeFeed::strict();
    pushes(&f, &[push(69, "00", "a1", "mallory")]);
    let now = pull_of("someone", "b2", "open", &here());
    expect(poll(&f, &[now], Some(seen_at_a1("someone")), &[4]), "not listed");
    // The branch is a fork's, or its repository is gone: this repository's pushes say nothing.
    for head_repo in [r#"{"full_name":"else/kharon"}"#, "null"] {
        let f = FakeFeed::strict();
        let now = pull_of("someone", "b2", "open", head_repo);
        expect(poll(&f, &[now], Some(seen_at_a1("someone")), &[4]), head_repo);
        assert!(!f.calls().iter().any(|c| c.contains("/activity")));
    }
}

#[test]
fn a_head_that_stays_is_mailed_once() {
    let p = moved("someone", &[4], &[push(70, "a1", "b2222222222", "someone")]);
    let same = pull_of("someone", "b2222222222", "open", &here());
    let again = poll(&FakeFeed::strict(), &[same], Some(p.state), &[4]);
    assert!(again.records.is_empty());
}

#[test]
fn a_closed_pull_request_is_forgotten() {
    let f = FakeFeed::strict();
    let closed = pull_of("someone", "b2", "closed", &here());
    let p = poll(&f, &[closed], Some(seen_at_a1("someone")), &[4]);
    assert!(p.records.is_empty() && p.state.heads.is_empty());
}

#[test]
fn a_pull_request_that_leaves_the_list_keeps_its_head() {
    let p = poll(&FakeFeed::strict(), &[], Some(seen_at_a1("someone")), &[4]);
    assert_eq!(p.state.heads[&4], "a1");
}

#[test]
fn state_stored_before_heads_were_tracked_mails_no_move() {
    let old = r#"{"last_issue_number":5,"last_pr_number":5,"last_issue_comment_id":1,"last_review_comment_id":1,"last_event_id":1,"last_check_at":"2026-12-28T11:00:00Z"}"#;
    let old: GithubState = serde_json::from_str(old).unwrap();
    let now = pull_of("someone", "b2", "open", &here());
    let p = poll(&FakeFeed::strict(), &[now], Some(old), &[4]);
    assert!(p.records.is_empty());
    assert_eq!(p.state.heads[&4], "b2");
}

// ---------- a repository only the labels target follows ----------

/// A poll of the labels target: pull request 4, labelled `review:claude`, updated at `updated`.
fn poll_labels(f: &FakeFeed, updated: &str, since: &str, prev: Option<ClaimsState>) -> Poll<ClaimsState> {
    let label = "2026-12-28T09:30:00Z";
    f.on(
        "/search/issues?q=org:CycleFive is:open label:\"assigned:claude\",\"review:claude\"&sort=updated&order=desc&per_page=100",
        &format!(
            r#"{{"total_count":1,"items":[{{"number":4,"title":"PR 4","html_url":"https://gh/p/4","updated_at":"{updated}","repository_url":"https://api.github.com/repos/{R}","labels":[{{"name":"review:claude"}}],"user":{{"login":"someone"}},"pull_request":{{}}}}]}}"#
        ),
    );
    f.on(
        &format!("/repos/{R}/issues/4/events?per_page=100&page=1"),
        &format!(
            r#"[{{"id":5,"event":"labeled","created_at":"{label}","actor":{{"login":"lothrop"}},"label":{{"name":"review:claude"}}}}]"#
        ),
    );
    f.on(
        &format!("/repos/{R}/collaborators/lothrop/permission"),
        r#"{"permission":"admin"}"#,
    );
    for list in ["issues/4/comments", "pulls/4/comments"] {
        f.on(
            &format!("/repos/{R}/{list}?since={since}&per_page=100&page=1"),
            "[]",
        );
    }
    f.on(&format!("/repos/{R}/pulls/4/reviews?per_page=100&page=1"), "[]");
    let opts: GithubSource =
        serde_json::from_str(r#"{"broker":"B","labels":{"org":"CycleFive","tag":"claude"}}"#).unwrap();
    block_on(poll_claims(f, &selves(), &opts, prev, epoch(NOW).unwrap())).unwrap()
}

#[test]
fn a_new_head_in_an_unwatched_repository_is_routed_too() {
    let f = FakeFeed::strict();
    let at = |sha: &str| {
        f.on(
            &format!("/repos/{R}/pulls/4"),
            &pull_of("someone", sha, "open", &here()),
        )
    };
    let (first, second, third) = (
        "2026-12-28T10:00:00Z",
        "2026-12-28T11:00:00Z",
        "2026-12-28T11:30:00Z",
    );
    at("a1");
    let p = poll_labels(&f, first, "2026-12-28T09:30:00Z", None);
    // The hand-over itself, at the head it has.
    assert_eq!(p.records.len(), 1);
    assert_eq!(tags(&p.records[0]), ["routed:review"]);
    let key = format!("{R}#4");
    assert_eq!(p.state.claims[&key].head.as_deref(), Some("a1"));

    at("b2");
    pushes(&f, &[push(70, "a1", "b2", "someone")]);
    let p = poll_labels(&f, second, first, Some(p.state));
    assert_eq!(ids(&p.records), ["gh:CycleFive/kharon:head:4:b2:70"]);
    assert_eq!(tags(&p.records[0]), ["routed:head", "claimed"]);

    // Updated, but not pushed to.
    let p = poll_labels(&f, third, second, Some(p.state));
    assert!(p.records.is_empty(), "{:?}", ids(&p.records));
    assert_eq!(p.state.claims[&key].head.as_deref(), Some("b2"));
}

#[test]
fn claims_stored_before_heads_were_tracked_still_load() {
    let old = r#"{"claims":{"a/b#1":{"is_pr":true,"title":"","url":"","updated_at":"","since":"","label_events":{},"trusted":true}}}"#;
    let old: ClaimsState = serde_json::from_str(old).unwrap();
    assert_eq!(old.claims["a/b#1"].head, None);
}
