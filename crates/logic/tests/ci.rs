//! Records for a failed workflow run on the default branch or on a pull request the agent authored.

mod support;

use mailroom_logic::config::GithubSource;
use mailroom_logic::feed::{Identity, Poll, PollError};
use mailroom_logic::github::{poll_repo, GithubState, CI_FAILURE, CI_MASTER_FAILURE};
use mailroom_logic::identity::{Identities, Selves};
use mailroom_logic::record::{Kind, NewRecord};
use mailroom_logic::time::epoch;
use pollster::block_on;
use support::FakeFeed;

const R: &str = "CycleFive/kharon";
const LAST_CHECK: &str = "2026-11-18T10:00:00Z";
const NOW: &str = "2026-11-18T12:00:00Z";
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const ISSUES: &str = "/repos/CycleFive/kharon/issues?state=all&sort=updated&direction=desc&per_page=50";
const PULLS: &str = "/repos/CycleFive/kharon/pulls?state=all&sort=updated&direction=desc&per_page=50";
const ICOMMENTS: &str = "/repos/CycleFive/kharon/issues/comments?sort=created&direction=desc&per_page=50";
const RCOMMENTS: &str = "/repos/CycleFive/kharon/pulls/comments?sort=created&direction=desc&per_page=50";
const EVENTS: &str = "/repos/CycleFive/kharon/issues/events?per_page=50";
const REPO: &str = "/repos/CycleFive/kharon";
const RUNS: &str = "/repos/CycleFive/kharon/actions/runs?per_page=50";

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

fn extra_selves() -> Selves {
    let extra: Identities =
        serde_json::from_str(r#"{"github":{"ids":["351039827"],"logins":["cycle-five-agent"]}}"#).unwrap();
    Selves::github(&me(), &extra)
}

fn opts() -> GithubSource {
    serde_json::from_str(&format!(r#"{{"broker":"B","repos":["{R}"]}}"#)).unwrap()
}

fn ready_state() -> GithubState {
    GithubState {
        last_issue_number: 5,
        last_pr_number: 5,
        last_issue_comment_id: 100,
        last_review_comment_id: 100,
        last_event_id: 100,
        last_check_at: LAST_CHECK.into(),
        heads: Default::default(),
        ci_seen: Default::default(),
        ci_ready: true,
    }
}

fn feed() -> FakeFeed {
    let f = FakeFeed::new();
    for p in [ISSUES, PULLS, ICOMMENTS, RCOMMENTS, EVENTS] {
        f.on(p, "[]");
    }
    f.on(REPO, r#"{"default_branch":"master"}"#);
    f.on(RUNS, r#"{"total_count":0,"workflow_runs":[]}"#);
    f
}

fn try_poll(
    f: &FakeFeed,
    selves: &Selves,
    prev: Option<GithubState>,
) -> Result<Poll<GithubState>, PollError> {
    block_on(poll_repo(f, selves, R, &opts(), prev, epoch(NOW).unwrap(), &[]))
}

fn poll(f: &FakeFeed, prev: Option<GithubState>) -> Poll<GithubState> {
    try_poll(f, &selves(), prev).unwrap()
}

fn pull(n: u64, login: &str, sha: &str) -> String {
    format!(
        r#"{{"number":{n},"title":"PR {n}","html_url":"https://gh/p/{n}","created_at":"2026-11-18T09:00:00Z","updated_at":"2026-11-18T09:00:00Z","user":{{"login":"{login}"}},"author_association":"MEMBER","state":"open","head":{{"ref":"topic","sha":"{sha}"}}}}"#
    )
}

fn run(workflow_id: u64, name: &str, branch: &str, sha: &str, conclusion: &str, extra: &str) -> String {
    format!(
        r#"{{"id":{workflow_id}0,"name":"{name}","workflow_id":{workflow_id},"head_branch":"{branch}","head_sha":"{sha}","event":"push","status":"completed","conclusion":"{conclusion}","html_url":"https://github.com/CycleFive/kharon/actions/runs/{workflow_id}0","updated_at":"2026-11-18T11:30:00Z","actor":{{"id":1,"login":"alice"}},"head_repository":{{"full_name":"{R}"}}{extra}}}"#
    )
}

fn runs(items: &[String]) -> String {
    format!(
        r#"{{"total_count":{},"workflow_runs":[{}]}}"#,
        items.len(),
        items.join(",")
    )
}

fn tags(r: &NewRecord) -> Vec<&str> {
    r.tags.iter().map(String::as_str).collect()
}

fn ci_records(p: &Poll<GithubState>) -> Vec<&NewRecord> {
    p.records.iter().filter(|r| r.kind == Kind::Ci).collect()
}

#[test]
fn first_contact_records_existing_failures_and_mails_none() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let p = poll(&f, None);
    assert!(p.records.is_empty());
    assert!(p.state.ci_ready);
    assert!(p.state.ci_seen.contains(&format!("11:{SHA_A}")));
}

#[test]
fn a_default_branch_failure_is_tagged_ci_master_failure() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let p = poll(&f, Some(ready_state()));
    let recs = ci_records(&p);
    assert_eq!(recs.len(), 1);
    let r = recs[0];
    assert_eq!(r.id, format!("gh:{R}:ci:11:{SHA_A}"));
    assert_eq!(r.reference, format!("{R}@master"));
    assert_eq!(r.title, "CI");
    assert_eq!(r.url, "https://github.com/CycleFive/kharon/actions/runs/110");
    assert_eq!(r.actor, "alice");
    assert_eq!(r.actor_id, "1");
    assert!(r.body.contains(R));
    assert!(r.body.contains("CI"));
    assert!(r.body.contains("master"));
    assert!(r.body.contains(SHA_A));
    assert_eq!(tags(r), [CI_MASTER_FAILURE]);
    assert!(p.state.ci_seen.contains(&format!("11:{SHA_A}")));
}

#[test]
fn default_branch_need_not_be_named_master() {
    let f = feed();
    f.on(REPO, r#"{"default_branch":"main"}"#);
    f.on(RUNS, &runs(&[run(11, "CI", "main", SHA_A, "failure", "")]));
    let p = poll(&f, Some(ready_state()));
    assert_eq!(tags(ci_records(&p)[0]), [CI_MASTER_FAILURE]);
    assert_eq!(ci_records(&p)[0].reference, format!("{R}@main"));
}

#[test]
fn timed_out_and_startup_failure_count_as_failures() {
    let f = feed();
    f.on(
        RUNS,
        &runs(&[
            run(11, "CI", "master", SHA_A, "timed_out", ""),
            run(12, "Lint", "master", SHA_B, "startup_failure", ""),
        ]),
    );
    let p = poll(&f, Some(ready_state()));
    assert_eq!(ci_records(&p).len(), 2);
}

#[test]
fn success_cancelled_and_in_progress_are_ignored() {
    let f = feed();
    f.on(
        RUNS,
        &runs(&[
            run(11, "CI", "master", SHA_A, "success", ""),
            run(12, "CI", "master", SHA_A, "cancelled", ""),
            run(13, "CI", "master", SHA_A, "failure", "")
                .replace(r#""status":"completed""#, r#""status":"in_progress""#),
        ]),
    );
    let p = poll(&f, Some(ready_state()));
    assert!(ci_records(&p).is_empty());
}

#[test]
fn a_failure_on_the_agents_pull_request_is_tagged_ci_failure() {
    let f = feed();
    f.on(PULLS, &format!("[{}]", pull(4, "claudeduet[bot]", SHA_A)));
    f.on(
        RUNS,
        &runs(&[run(
            11,
            "CI",
            "topic",
            SHA_A,
            "failure",
            r#","pull_requests":[{"number":4}]"#,
        )]),
    );
    let mut st = ready_state();
    st.last_pr_number = 4;
    let p = poll(&f, Some(st));
    let recs = ci_records(&p);
    assert_eq!(recs.len(), 1);
    let r = recs[0];
    assert_eq!(r.reference, format!("{R}#4"));
    assert_eq!(tags(r), [CI_FAILURE]);
    assert!(r.body.contains(SHA_A));
    assert_eq!(r.url, "https://github.com/CycleFive/kharon/actions/runs/110");
}

#[test]
fn an_owned_pull_request_is_matched_by_head_sha_when_the_run_lists_none() {
    let f = feed();
    f.on(PULLS, &format!("[{}]", pull(4, "claudeduet[bot]", SHA_A)));
    f.on(RUNS, &runs(&[run(11, "CI", "topic", SHA_A, "failure", "")]));
    let mut st = ready_state();
    st.last_pr_number = 4;
    let p = poll(&f, Some(st));
    assert_eq!(ci_records(&p).len(), 1);
    assert_eq!(tags(ci_records(&p)[0]), [CI_FAILURE]);
}

#[test]
fn a_pull_request_authored_by_an_extra_identity_is_owned() {
    let f = feed();
    f.on(PULLS, &format!("[{}]", pull(4, "cycle-five-agent", SHA_A)));
    f.on(
        RUNS,
        &runs(&[run(
            11,
            "CI",
            "topic",
            SHA_A,
            "failure",
            r#","pull_requests":[{"number":4}]"#,
        )]),
    );
    let mut st = ready_state();
    st.last_pr_number = 4;
    let p = try_poll(&f, &extra_selves(), Some(st)).unwrap();
    assert_eq!(ci_records(&p).len(), 1);
    assert_eq!(tags(ci_records(&p)[0]), [CI_FAILURE]);
}

#[test]
fn a_failure_on_someone_elses_pull_request_is_ignored() {
    let f = feed();
    f.on(PULLS, &format!("[{}]", pull(4, "alice", SHA_A)));
    f.on(
        RUNS,
        &runs(&[run(
            11,
            "CI",
            "topic",
            SHA_A,
            "failure",
            r#","pull_requests":[{"number":4}]"#,
        )]),
    );
    let mut st = ready_state();
    st.last_pr_number = 4;
    let p = poll(&f, Some(st));
    assert!(ci_records(&p).is_empty());
}

#[test]
fn a_failure_on_an_unrelated_branch_is_ignored() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "experiment", SHA_A, "failure", "")]));
    let p = poll(&f, Some(ready_state()));
    assert!(ci_records(&p).is_empty());
}

#[test]
fn a_fork_pull_request_from_a_branch_named_like_the_default_is_not_master() {
    let f = feed();
    f.on(
        RUNS,
        &runs(&[run(
            11,
            "CI",
            "master",
            SHA_A,
            "failure",
            r#","pull_requests":[{"number":9}]"#,
        )
        .replace(r#""event":"push""#, r#""event":"pull_request""#)
        .replace(
            r#""head_repository":{"full_name":"CycleFive/kharon"}"#,
            r#""head_repository":{"full_name":"stranger/kharon"}"#,
        )]),
    );
    let p = poll(&f, Some(ready_state()));
    assert!(ci_records(&p).is_empty(), "{:?}", ci_records(&p));
}

#[test]
fn an_owned_fork_pull_request_from_master_is_still_ci_failure() {
    let f = feed();
    f.on(PULLS, &format!("[{}]", pull(4, "claudeduet[bot]", SHA_A)));
    f.on(
        RUNS,
        &runs(&[run(
            11,
            "CI",
            "master",
            SHA_A,
            "failure",
            r#","pull_requests":[{"number":4}]"#,
        )
        .replace(r#""event":"push""#, r#""event":"pull_request""#)
        .replace(
            r#""head_repository":{"full_name":"CycleFive/kharon"}"#,
            r#""head_repository":{"full_name":"stranger/kharon"}"#,
        )]),
    );
    let mut st = ready_state();
    st.last_pr_number = 4;
    let p = poll(&f, Some(st));
    let recs = ci_records(&p);
    assert_eq!(recs.len(), 1);
    assert_eq!(tags(recs[0]), [CI_FAILURE]);
    assert_eq!(recs[0].reference, format!("{R}#4"));
}

#[test]
fn a_default_branch_run_without_head_repository_is_not_master() {
    let f = feed();
    f.on(
        RUNS,
        &runs(&[run(11, "CI", "master", SHA_A, "failure", "")
            .replace(r#","head_repository":{"full_name":"CycleFive/kharon"}"#, "")]),
    );
    let p = poll(&f, Some(ready_state()));
    assert!(ci_records(&p).is_empty());
}

#[test]
fn head_repository_matches_the_polled_repo_in_any_case() {
    let f = feed();
    f.on(
        RUNS,
        &runs(&[
            run(11, "CI", "master", SHA_A, "failure", "").replace("CycleFive/kharon", "cyclefive/kharon")
        ]),
    );
    let p = poll(&f, Some(ready_state()));
    assert_eq!(tags(ci_records(&p)[0]), [CI_MASTER_FAILURE]);
}

#[test]
fn null_workflow_run_fields_do_not_fail_the_poll() {
    let f = feed();
    f.on(
        ISSUES,
        r#"[{"number":7,"title":"Issue 7","body":"b","html_url":"https://gh/i/7","created_at":"2026-11-18T11:00:00Z","updated_at":"2026-11-18T11:00:00Z","user":{"login":"alice"},"author_association":"MEMBER","state":"open"}]"#,
    );
    f.on(
        RUNS,
        r#"{"total_count":2,"workflow_runs":[
            {"id":1,"name":null,"workflow_id":11,"head_branch":null,"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","event":"push","status":null,"conclusion":"success","html_url":"https://gh/r/1","updated_at":"2026-11-18T11:30:00Z","pull_requests":null,"head_repository":{"full_name":"CycleFive/kharon"}},
            {"id":2,"name":"CI","workflow_id":12,"head_branch":"master","head_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","event":"push","status":"completed","conclusion":"failure","html_url":"https://github.com/CycleFive/kharon/actions/runs/120","updated_at":"2026-11-18T11:30:00Z","actor":{"id":1,"login":"alice"},"pull_requests":[],"head_repository":{"full_name":"CycleFive/kharon"}}
        ]}"#,
    );
    let p = poll(&f, Some(ready_state()));
    assert!(p.records.iter().any(|r| r.kind == Kind::Issue));
    let recs = ci_records(&p);
    assert_eq!(recs.len(), 1);
    assert_eq!(tags(recs[0]), [CI_MASTER_FAILURE]);
    assert!(recs[0].body.contains(SHA_B));
}

#[test]
fn a_second_poll_of_the_same_failure_mails_nothing() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let first = poll(&f, Some(ready_state()));
    assert_eq!(ci_records(&first).len(), 1);
    let second = poll(&f, Some(first.state));
    assert!(ci_records(&second).is_empty());
}

#[test]
fn a_rerun_of_the_same_head_sha_does_not_mail_twice() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let first = poll(&f, Some(ready_state()));
    assert_eq!(ci_records(&first).len(), 1);
    // A rerun is a new run id of the same workflow on the same commit.
    f.on(
        RUNS,
        &runs(&[run(11, "CI", "master", SHA_A, "failure", "").replace(r#""id":110"#, r#""id":111"#)]),
    );
    let second = poll(&f, Some(first.state));
    assert!(ci_records(&second).is_empty());
}

#[test]
fn a_new_head_sha_that_fails_is_mailed() {
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let first = poll(&f, Some(ready_state()));
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_B, "failure", "")]));
    let second = poll(&f, Some(first.state));
    let recs = ci_records(&second);
    assert_eq!(recs.len(), 1);
    assert!(recs[0].body.contains(SHA_B));
}

#[test]
fn missing_actions_permission_does_not_fail_the_poll() {
    let f = feed();
    f.on(
        ISSUES,
        r#"[{"number":7,"title":"Issue 7","body":"b","html_url":"https://gh/i/7","created_at":"2026-11-18T11:00:00Z","updated_at":"2026-11-18T11:00:00Z","user":{"login":"alice"},"author_association":"MEMBER","state":"open"}]"#,
    );
    f.fail(RUNS, 403);
    let p = poll(&f, Some(ready_state()));
    assert_eq!(p.records.len(), 1);
    assert_eq!(p.records[0].kind, Kind::Issue);
    assert!(p.state.ci_ready);
}

#[test]
fn a_missing_workflow_runs_endpoint_does_not_fail_the_poll() {
    let f = feed();
    f.fail(RUNS, 404);
    let p = poll(&f, Some(ready_state()));
    assert!(p.records.is_empty());
    assert!(p.state.ci_ready); // previous ready flag is kept
}

#[test]
fn a_server_error_reading_workflow_runs_fails_the_poll() {
    let f = feed();
    f.fail(RUNS, 502);
    assert!(try_poll(&f, &selves(), Some(ready_state())).is_err());
}

#[test]
fn stored_state_without_ci_fields_still_loads_and_does_not_replay() {
    let old = r#"{"last_issue_number":5,"last_pr_number":5,"last_issue_comment_id":100,"last_review_comment_id":100,"last_event_id":100,"last_check_at":"2026-11-18T10:00:00Z"}"#;
    let old: GithubState = serde_json::from_str(old).unwrap();
    assert!(!old.ci_ready);
    let f = feed();
    f.on(RUNS, &runs(&[run(11, "CI", "master", SHA_A, "failure", "")]));
    let p = poll(&f, Some(old));
    assert!(ci_records(&p).is_empty());
    assert!(p.state.ci_ready);
    assert!(p.state.ci_seen.contains(&format!("11:{SHA_A}")));
}
