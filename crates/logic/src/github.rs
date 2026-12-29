//! Polls one GitHub repository: new issues, pull requests, comments, reviews and events.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::{GithubSource, LabelRouting};
use crate::feed::{get_json, FeedClient, FeedError, Poll, PollError};
use crate::identity::Selves;
use crate::record::{truncate, Kind, NewRecord, Src, UNTRUSTED_AUTHOR};
use crate::time::{epoch, iso};

const PER_PAGE: &str = "50";
/// A list response with this many items may have more behind it.
const PER_PAGE_N: usize = 50;
/// The id-ordered lists (comments, review comments, events) are read at most this many
/// pages per poll while every item read so far is new.
const LIST_MAX_PAGES: usize = 5;
const REVIEWS_PER_PAGE: &str = "100";
const REVIEWS_PER_PAGE_N: usize = 100;
/// Reviews are paged (oldest first) at most this many times per pull request.
const REVIEWS_MAX_PAGES: usize = 10;
const BODY_MAX: usize = 600;
const BODY_SUFFIX: &str = " [...]";
/// `last_check_at` is stored this many seconds early so nothing falls between polls.
const OVERLAP_SECS: i64 = 60;
/// The branch's latest pushes read to tell who moved a head.
const PUSHES: &str = "30";
/// A pull request's head commit changed: earlier verdicts do not cover the new one.
pub const HEAD_TAG: &str = "routed:head";
/// A workflow run failed on the repository's default branch.
pub const CI_MASTER_FAILURE: &str = "ci:master-failure";
/// A workflow run failed on a pull request the agent authored.
pub const CI_FAILURE: &str = "ci:failure";
/// Recent workflow runs read per poll.
const CI_RUNS: &str = "50";
/// Conclusions treated as a failed run.
const CI_FAILED: [&str; 3] = ["failure", "timed_out", "startup_failure"];
const EVENT_KINDS: [&str; 6] = [
    "assigned",
    "labeled",
    "review_requested",
    "closed",
    "merged",
    "reopened",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GithubState {
    pub last_issue_number: u64,
    pub last_pr_number: u64,
    pub last_issue_comment_id: u64,
    pub last_review_comment_id: u64,
    pub last_event_id: u64,
    /// ISO time of the last successful poll, stored 60 s early.
    pub last_check_at: String,
    /// The last seen head commit of each open pull request, by number.
    #[serde(default)]
    pub heads: BTreeMap<u64, String>,
    /// Failed workflow keys already recorded (`{workflow_id}:{head_sha}`), so a rerun
    /// of the same commit does not mail twice.
    #[serde(default)]
    pub ci_seen: BTreeSet<String>,
    /// False until the first successful read of workflow runs. The first such read
    /// records the failures already there and mails none of them.
    #[serde(default)]
    pub ci_ready: bool,
}

#[derive(Clone, Deserialize, Default)]
pub(crate) struct User {
    /// GitHub's numeric user ID. Absent on some fixtures; then matching falls back to login.
    #[serde(default, deserialize_with = "id_string")]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) login: String,
}

/// A JSON string, or empty when the field is missing or null.
fn null_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// A JSON array, or empty when the field is missing or null.
fn null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// GitHub IDs arrive as numbers; Discord-style strings are accepted too.
fn id_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Num(u64),
        Str(String),
    }
    Ok(match Option::<Id>::deserialize(deserializer)? {
        Some(Id::Num(n)) => n.to_string(),
        Some(Id::Str(s)) => s,
        None => String::new(),
    })
}

#[derive(Deserialize)]
pub(crate) struct Label {
    #[serde(default)]
    pub(crate) name: String,
}

/// The head of a pull request.
#[derive(Deserialize)]
pub(crate) struct Head {
    #[serde(default)]
    pub(crate) sha: String,
    #[serde(default, rename = "ref")]
    branch: String,
    /// The repository of the branch: another one for a fork, null when that is gone.
    #[serde(default)]
    repo: Option<HeadRepo>,
}

#[derive(Deserialize)]
struct HeadRepo {
    #[serde(default)]
    full_name: String,
}

/// An entry of a repository's activity: one push to a branch.
#[derive(Deserialize)]
struct Push {
    id: u64,
    #[serde(default)]
    before: String,
    #[serde(default)]
    after: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    actor: Option<User>,
}

/// `GET /repos/{repo}`: only the default branch is needed.
#[derive(Deserialize)]
struct RepoInfo {
    #[serde(default)]
    default_branch: String,
}

/// `GET /repos/{repo}/actions/runs`.
#[derive(Deserialize)]
struct WorkflowRuns {
    #[serde(default)]
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Deserialize)]
struct WorkflowRun {
    /// GitHub marks these nullable; a null must not fail the whole repo poll.
    #[serde(default, deserialize_with = "null_string")]
    name: String,
    #[serde(default)]
    workflow_id: u64,
    #[serde(default, deserialize_with = "null_string")]
    head_branch: String,
    #[serde(default)]
    head_sha: String,
    #[serde(default, deserialize_with = "null_string")]
    event: String,
    #[serde(default, deserialize_with = "null_string")]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    actor: Option<User>,
    #[serde(default)]
    head_repository: Option<RunHeadRepo>,
    #[serde(default, deserialize_with = "null_vec")]
    pull_requests: Vec<RunPull>,
}

/// The repository a workflow run's head commit belongs to. Absent or another repo
/// means the run is not a default-branch failure of the polled repository.
#[derive(Deserialize)]
struct RunHeadRepo {
    #[serde(default, deserialize_with = "null_string")]
    full_name: String,
}

#[derive(Deserialize)]
struct RunPull {
    number: u64,
}

/// An entry of `/issues` or `/pulls`; the fields not present on one are defaulted.
#[derive(Deserialize)]
struct Item {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    user: User,
    #[serde(default)]
    author_association: String,
    #[serde(default)]
    assignees: Vec<User>,
    #[serde(default)]
    labels: Vec<Label>,
    #[serde(default)]
    requested_reviewers: Vec<User>,
    #[serde(default)]
    pull_request: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    head: Option<Head>,
}

#[derive(Deserialize)]
pub(crate) struct Comment {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) body: Option<String>,
    #[serde(default)]
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) issue_url: String,
    #[serde(default)]
    pub(crate) pull_request_url: String,
    #[serde(default)]
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) user: User,
    #[serde(default)]
    pub(crate) author_association: String,
}

#[derive(Deserialize)]
pub(crate) struct Review {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) body: Option<String>,
    #[serde(default)]
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) submitted_at: Option<String>,
    #[serde(default)]
    pub(crate) user: User,
    #[serde(default)]
    pub(crate) author_association: String,
}

#[derive(Deserialize)]
struct EventIssue {
    number: u64,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    user: User,
}

#[derive(Deserialize)]
pub(crate) struct Event {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) event: String,
    #[serde(default)]
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) actor: Option<User>,
    #[serde(default)]
    pub(crate) assignee: Option<User>,
    #[serde(default)]
    pub(crate) label: Option<Label>,
    #[serde(default)]
    pub(crate) requested_reviewer: Option<User>,
    #[serde(default)]
    issue: Option<EventIssue>,
}

/// The number after the last `/` of an API URL.
fn trailing_number(url: &str) -> Option<u64> {
    url.rsplit('/').next()?.parse().ok()
}

pub(crate) fn excerpt(body: &Option<String>) -> String {
    truncate(body.as_deref().unwrap_or("").trim(), BODY_MAX, BODY_SUFFIX)
}

/// Whether `candidate` is strictly later than `reference`; unparsable means not newer.
pub(crate) fn newer(candidate: &str, reference: &str) -> bool {
    matches!((epoch(candidate), epoch(reference)), (Some(c), Some(r)) if c > r)
}

pub(crate) struct Ctx<'a> {
    pub(crate) repo: &'a str,
    selves: Selves,
    skip_self: bool,
    mentions: Vec<String>,
    review_label: Option<&'a str>,
    labels: Option<&'a LabelRouting>,
    pub(crate) mine_numbers: Vec<u64>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(repo: &'a str, selves: Selves, opts: &'a GithubSource, mine_numbers: Vec<u64>) -> Self {
        let mentions = selves.github_mentions();
        Ctx {
            repo,
            selves,
            skip_self: opts.skip_self,
            mentions,
            review_label: opts.review_label.as_deref(),
            labels: opts.labels.as_ref(),
            mine_numbers,
        }
    }

    /// Whether `user` is one of the agent's GitHub accounts.
    pub(crate) fn is_self(&self, user: &User) -> bool {
        self.selves.is_user(&user.id, &user.login)
    }

    /// Whether nothing by this user is to be mailed (the agent's own doing, with `skip_self`).
    pub(crate) fn skips_user(&self, user: &User) -> bool {
        self.skip_self && self.is_self(user)
    }

    /// Whether text by `login` may address the agent: GitHub reports the author as an owner,
    /// member or collaborator, or the login is on the source's own list. A contributor is not
    /// enough, since one merged pull request makes anyone that. A missing association is
    /// untrusted.
    fn trusts(&self, login: &str, association: &str) -> bool {
        matches!(association, "OWNER" | "MEMBER" | "COLLABORATOR")
            || self.labels.is_some_and(|l| l.trusts(login))
    }

    /// Adds the tags that text by `login` earns: `mine` when it is on the agent's own item,
    /// `routed:mention` when it names the agent. From an untrusted author it earns
    /// `untrusted-author` in their place.
    fn address(&self, r: &mut NewRecord, login: &str, association: &str, body: &Option<String>, mine: bool) {
        let mention = self.mentions_me(body);
        r.untrusted_author = !self.trusts(login, association);
        if r.untrusted_author {
            if mine || mention {
                r.tags.push(UNTRUSTED_AUTHOR.to_string());
            }
            return;
        }
        if mine {
            r.tags.push("mine".to_string());
        }
        if mention {
            r.tags.push("routed:mention".to_string());
        }
    }

    fn mentions_me(&self, body: &Option<String>) -> bool {
        body.as_deref().is_some_and(|b| {
            let haystack = b.to_lowercase();
            self.mentions.iter().any(|m| haystack.contains(m))
        })
    }

    fn has_review_label(&self, name: &str) -> bool {
        self.review_label == Some(name)
    }

    pub(crate) fn record(
        &self,
        kind: Kind,
        id: String,
        ts: &str,
        actor: &str,
        actor_id: &str,
        number: u64,
    ) -> NewRecord {
        NewRecord {
            src: Src::Github,
            kind,
            id: format!("gh:{}:{id}", self.repo),
            ts: ts.to_string(),
            actor: actor.to_string(),
            actor_id: actor_id.to_string(),
            reference: format!("{}#{number}", self.repo),
            title: String::new(),
            body: String::new(),
            url: String::new(),
            tags: Vec::new(),
            untrusted_author: false,
        }
    }
}

/// The record for an issue comment on item `number`.
pub(crate) fn issue_comment_record(ctx: &Ctx, c: &Comment, number: u64) -> NewRecord {
    let mut r = ctx.record(
        Kind::IssueComment,
        format!("issue_comment:{}", c.id),
        &c.created_at,
        &c.user.login,
        &c.user.id,
        number,
    );
    r.body = excerpt(&c.body);
    r.url = c.html_url.clone();
    let mine = ctx.mine_numbers.contains(&number);
    ctx.address(&mut r, &c.user.login, &c.author_association, &c.body, mine);
    r
}

/// The record for a review comment on pull request `number`.
pub(crate) fn review_comment_record(ctx: &Ctx, c: &Comment, number: u64) -> NewRecord {
    let mut r = ctx.record(
        Kind::ReviewComment,
        format!("review_comment:{}", c.id),
        &c.created_at,
        &c.user.login,
        &c.user.id,
        number,
    );
    r.body = excerpt(&c.body);
    r.url = c.html_url.clone();
    let mine = ctx.mine_numbers.contains(&number);
    ctx.address(&mut r, &c.user.login, &c.author_association, &c.body, mine);
    r
}

/// The record for a review (submitted at `submitted`) of pull request `number` by `author`.
pub(crate) fn review_record(ctx: &Ctx, v: &Review, submitted: &str, number: u64, author: &User) -> NewRecord {
    let mut r = ctx.record(
        Kind::Review,
        format!("review:{}", v.id),
        submitted,
        &v.user.login,
        &v.user.id,
        number,
    );
    r.title = v.state.clone();
    r.body = excerpt(&v.body);
    r.url = v.html_url.clone();
    let mine = ctx.is_self(author);
    ctx.address(&mut r, &v.user.login, &v.author_association, &v.body, mine);
    r
}

impl Event {
    pub(crate) fn actor_login(&self) -> &str {
        self.actor.as_ref().map_or("", |a| a.login.as_str())
    }

    pub(crate) fn actor_id(&self) -> &str {
        self.actor.as_ref().map_or("", |a| a.id.as_str())
    }

    pub(crate) fn actor_user(&self) -> User {
        self.actor.clone().unwrap_or_default()
    }
}

/// The record for an event on item `number` (at `url`, opened by `author`); `None` for
/// event kinds that are not mailed.
pub(crate) fn event_record(ctx: &Ctx, e: &Event, number: u64, url: &str, author: &User) -> Option<NewRecord> {
    if !EVENT_KINDS.contains(&e.event.as_str()) {
        return None;
    }
    let actor = e.actor_login();
    let named = |u: &Option<User>| u.as_ref().map_or(String::new(), |u| u.login.clone());
    let title = match e.event.as_str() {
        "assigned" => format!("assigned {}", named(&e.assignee)),
        "labeled" => format!("labeled {}", e.label.as_ref().map_or("", |l| l.name.as_str())),
        "review_requested" => format!("review_requested {}", named(&e.requested_reviewer)),
        other => other.to_string(),
    };
    let mut r = ctx.record(
        Kind::Event,
        format!("event:{}", e.id),
        &e.created_at,
        actor,
        e.actor_id(),
        number,
    );
    r.title = title;
    r.url = url.to_string();
    let routed_assigned = e.event == "assigned" && e.assignee.as_ref().is_some_and(|a| ctx.is_self(a));
    let routed_review = match e.event.as_str() {
        "labeled" => e.label.as_ref().is_some_and(|l| ctx.has_review_label(&l.name)),
        "review_requested" => e.requested_reviewer.as_ref().is_some_and(|u| ctx.is_self(u)),
        _ => false,
    };
    if routed_assigned {
        r.tags.push("routed:assigned".to_string());
    }
    if routed_review {
        r.tags.push("routed:review".to_string());
    }
    if ctx.is_self(author) {
        r.tags.push("mine".to_string());
    }
    Some(r)
}

/// The record that the head of pull request `number` (at `url`) moved from `old` to where
/// `head` is now, with who pushed; `None` when only the bot itself did and that is skipped.
/// GitHub's pull request does not say who pushed, so the branch's pushes are read. When they
/// cannot be, or do not show this move (a fork's branch), the record names nobody: it is
/// better mailed than lost.
pub(crate) async fn head_record(
    feed: &impl FeedClient,
    ctx: &Ctx<'_>,
    number: u64,
    url: &str,
    old: &str,
    head: &Head,
    updated_at: &str,
) -> Option<NewRecord> {
    let ours = head
        .repo
        .as_ref()
        .is_some_and(|r| r.full_name.eq_ignore_ascii_case(ctx.repo));
    let pushes: Vec<Push> = if ours && !head.branch.is_empty() {
        get_json(
            feed,
            &format!("/repos/{}/activity", ctx.repo),
            &[
                ("ref", &format!("refs/heads/{}", head.branch)),
                ("per_page", PUSHES),
            ],
        )
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    // Newest first: the push that made the new head, back to the one that left the old head.
    let mut span: Vec<&Push> = Vec::new();
    for p in pushes.iter().skip_while(|p| p.after != head.sha) {
        if p.after == old {
            break;
        }
        span.push(p);
        if p.before == old {
            break;
        }
    }
    let user = |p: &Push| p.actor.clone().unwrap_or_default();
    let push = match span.iter().find(|p| !ctx.skips_user(&user(p))) {
        Some(p) => Some(*p),
        None if span.is_empty() => None,
        None => return None,
    };
    let (id, ts, actor, actor_id) = match push {
        Some(p) if !p.timestamp.is_empty() => {
            let u = user(p);
            (p.id.to_string(), p.timestamp.as_str(), u.login, u.id)
        }
        _ => (old.to_string(), updated_at, String::new(), String::new()),
    };
    let mut r = ctx.record(
        Kind::Event,
        format!("head:{number}:{}:{id}", head.sha),
        ts,
        &actor,
        &actor_id,
        number,
    );
    r.title = format!("head moved to {}", truncate(&head.sha, 7, ""));
    r.body = format!(
        "{old} -> {}. Verdicts on the old commit do not cover the new one.",
        head.sha
    );
    r.url = url.to_string();
    r.tags.push(HEAD_TAG.to_string());
    if ctx.mine_numbers.contains(&number) {
        r.tags.push("mine".to_string());
    }
    Some(r)
}

/// Whether a Feed refusal means workflow runs cannot be read (missing permission or
/// an older broker), as opposed to a transient failure of the whole poll.
fn ci_unavailable(err: &FeedError) -> bool {
    matches!(
        err,
        FeedError::Status {
            status: 403 | 404,
            ..
        }
    )
}

fn ci_key(run: &WorkflowRun) -> String {
    format!("{}:{}", run.workflow_id, run.head_sha)
}

fn run_failed(run: &WorkflowRun) -> bool {
    run.status == "completed"
        && run.conclusion.as_deref().is_some_and(|c| CI_FAILED.contains(&c))
        && !run.head_sha.is_empty()
}

/// The owned pull request this run belongs to, if any: listed on the run, or sharing its head SHA.
fn owned_pr_for_run(run: &WorkflowRun, owned: &[&Item]) -> Option<u64> {
    for pr in owned {
        if run.pull_requests.iter().any(|p| p.number == pr.number) {
            return Some(pr.number);
        }
    }
    for pr in owned {
        if let Some(head) = pr.head.as_ref() {
            if !head.sha.is_empty() && head.sha == run.head_sha {
                return Some(pr.number);
            }
        }
    }
    None
}

/// Whether this run is a failure of the polled repository's default branch.
/// A pull-request run's `head_branch` is the branch in the head repository, so a
/// fork whose branch is named like the default must not count. `head_repository`
/// must name the polled repo; a missing one is not default.
fn on_default_branch(run: &WorkflowRun, repo: &str, default_branch: &str) -> bool {
    if default_branch.is_empty() || run.head_branch != default_branch {
        return false;
    }
    if matches!(run.event.as_str(), "pull_request" | "pull_request_target") {
        return false;
    }
    run.head_repository
        .as_ref()
        .is_some_and(|h| !h.full_name.is_empty() && h.full_name.eq_ignore_ascii_case(repo))
}

fn ci_record(ctx: &Ctx<'_>, run: &WorkflowRun, default_branch: &str, owned: &[&Item]) -> Option<NewRecord> {
    if !run_failed(run) {
        return None;
    }
    let owned_number = owned_pr_for_run(run, owned);
    let on_default = on_default_branch(run, ctx.repo, default_branch);
    let (tag, reference) = if on_default {
        (CI_MASTER_FAILURE, format!("{}@{}", ctx.repo, default_branch))
    } else {
        let number = owned_number?;
        (CI_FAILURE, format!("{}#{number}", ctx.repo))
    };
    let actor = run.actor.clone().unwrap_or_default();
    let conclusion = run.conclusion.as_deref().unwrap_or("failure");
    let mut r = ctx.record(
        Kind::Ci,
        format!("ci:{}", ci_key(run)),
        &run.updated_at,
        &actor.login,
        &actor.id,
        owned_number.unwrap_or(0),
    );
    r.reference = reference;
    r.title = if run.name.is_empty() {
        format!("workflow {}", run.workflow_id)
    } else {
        run.name.clone()
    };
    r.body = format!(
        "{} {} on {} ({}) at {}",
        ctx.repo,
        r.title,
        if on_default {
            default_branch
        } else {
            run.head_branch.as_str()
        },
        conclusion,
        run.head_sha
    );
    r.url = run.html_url.clone();
    r.tags.push(tag.to_string());
    Some(r)
}

/// Reads recent workflow runs and returns new CI failure records plus the CI state to store.
/// A 403 or 404 leaves the previous CI state untouched and does not fail the poll.
async fn poll_ci(
    feed: &impl FeedClient,
    ctx: &Ctx<'_>,
    pulls: &[Item],
    prev_seen: &BTreeSet<String>,
    prev_ready: bool,
) -> Result<(Vec<NewRecord>, BTreeSet<String>, bool), PollError> {
    let repo = match get_json::<RepoInfo>(feed, &format!("/repos/{}", ctx.repo), &[]).await {
        Ok(info) => info,
        Err(e) if ci_unavailable(&e) => {
            return Ok((Vec::new(), prev_seen.clone(), prev_ready));
        }
        Err(e) => return Err(e.into()),
    };
    let runs = match get_json::<WorkflowRuns>(
        feed,
        &format!("/repos/{}/actions/runs", ctx.repo),
        &[("per_page", CI_RUNS)],
    )
    .await
    {
        Ok(list) => list.workflow_runs,
        Err(e) if ci_unavailable(&e) => {
            return Ok((Vec::new(), prev_seen.clone(), prev_ready));
        }
        Err(e) => return Err(e.into()),
    };

    let owned: Vec<&Item> = pulls.iter().filter(|p| ctx.is_self(&p.user)).collect();

    let mut seen = prev_seen.clone();
    let mut records = Vec::new();
    for run in &runs {
        let Some(record) = ci_record(ctx, run, &repo.default_branch, &owned) else {
            continue;
        };
        let key = ci_key(run);
        if !prev_ready {
            seen.insert(key);
            continue;
        }
        if seen.insert(key) {
            records.push(record);
        }
    }
    Ok((records, seen, true))
}

/// A `gap` record: `list` of `repo` may have skipped items.
pub(crate) fn gap_record(repo: &str, list: &str, now_epoch: i64) -> NewRecord {
    NewRecord {
        src: Src::Github,
        kind: Kind::Gap,
        id: format!("gh:gap:{repo}:{list}:{now_epoch}"),
        ts: iso(now_epoch),
        actor: String::new(),
        actor_id: String::new(),
        reference: repo.to_string(),
        title: format!("{list} of {repo} may have skipped items"),
        body: format!(
            "The {list} list of {repo} grew past what one poll can read, so items may be missing. Look at the repo directly."
        ),
        url: format!("https://github.com/{repo}"),
        tags: Vec::new(),
        untrusted_author: false,
    }
}

/// Whether a list is full and every item is newer than its watermark.
fn overflowed(len: usize, ids: impl Iterator<Item = u64>, watermark: u64) -> bool {
    len == PER_PAGE_N && ids.into_iter().all(|id| id > watermark)
}

/// Reads one id-ordered list (newest first) past its first page: page 1, then older pages
/// while the page just read was full and every item on it is newer than `watermark`. The
/// flag says the page cap was reached with the list still full and new: items below the
/// last page read were not seen, and the caller reports the gap. With `deep` false
/// (first contact) one page is read and nothing is paged.
async fn fetch_list<T: serde::de::DeserializeOwned>(
    feed: &impl FeedClient,
    path: &str,
    lead: &[(&str, &str)],
    watermark: u64,
    deep: bool,
    id_of: fn(&T) -> u64,
) -> Result<(Vec<T>, bool), PollError> {
    let mut all: Vec<T> = get_json(feed, path, lead).await?;
    let mut full_and_new = all.len() == PER_PAGE_N && all.iter().all(|x| id_of(x) > watermark);
    let mut page = 1;
    while deep && full_and_new {
        if page == LIST_MAX_PAGES {
            return Ok((all, true));
        }
        page += 1;
        let page_s = page.to_string();
        let mut query = lead.to_vec();
        query.push(("page", &page_s));
        let batch: Vec<T> = get_json(feed, path, &query).await?;
        full_and_new = batch.len() == PER_PAGE_N && batch.iter().all(|x| id_of(x) > watermark);
        all.extend(batch);
    }
    Ok((all, false))
}

/// Tags activity (comments, reviews, events) on claimed items `claimed`, after its other tags.
fn tag_claimed(records: &mut [NewRecord], claimed: &[u64]) {
    if claimed.is_empty() {
        return;
    }
    for r in records.iter_mut() {
        if !matches!(
            r.kind,
            Kind::IssueComment | Kind::ReviewComment | Kind::Review | Kind::Event
        ) {
            continue;
        }
        let number = r
            .reference
            .rsplit_once('#')
            .and_then(|(_, n)| n.parse::<u64>().ok());
        if number.is_some_and(|n| claimed.contains(&n)) && !r.tags.iter().any(|t| t == "claimed") {
            r.tags.push("claimed".to_string());
        }
    }
}

pub async fn poll_repo(
    feed: &impl FeedClient,
    selves: &Selves,
    repo: &str,
    opts: &GithubSource,
    prev: Option<GithubState>,
    now_epoch: i64,
    claimed: &[u64],
) -> Result<Poll<GithubState>, PollError> {
    let base = format!("/repos/{repo}");
    let issues: Vec<Item> = get_json(
        feed,
        &format!("{base}/issues"),
        &[
            ("state", "all"),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", PER_PAGE),
        ],
    )
    .await?;
    let pulls: Vec<Item> = get_json(
        feed,
        &format!("{base}/pulls"),
        &[
            ("state", "all"),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", PER_PAGE),
        ],
    )
    .await?;
    // The id-ordered lists are read past page 1 while everything read so far is new, so
    // a burst larger than one page between polls is read whole instead of being lost
    // behind the advanced watermarks. First contact reads one page of each.
    let deep = prev.is_some();
    let (ic_watermark, rc_watermark, ev_watermark) = match &prev {
        Some(p) => (p.last_issue_comment_id, p.last_review_comment_id, p.last_event_id),
        None => (0, 0, 0),
    };
    let (issue_comments, ic_cut) = fetch_list(
        feed,
        &format!("{base}/issues/comments"),
        &[("sort", "created"), ("direction", "desc"), ("per_page", PER_PAGE)],
        ic_watermark,
        deep,
        |c: &Comment| c.id,
    )
    .await?;
    let (review_comments, rc_cut) = fetch_list(
        feed,
        &format!("{base}/pulls/comments"),
        &[("sort", "created"), ("direction", "desc"), ("per_page", PER_PAGE)],
        rc_watermark,
        deep,
        |c: &Comment| c.id,
    )
    .await?;
    let (events, ev_cut) = fetch_list(
        feed,
        &format!("{base}/issues/events"),
        &[("per_page", PER_PAGE)],
        ev_watermark,
        deep,
        |e: &Event| e.id,
    )
    .await?;

    // Overflow is judged on the raw list, which includes pull requests.
    let issues_len = issues.len();
    let issue_numbers: Vec<u64> = issues.iter().map(|i| i.number).collect();
    // Pull requests also appear in the issue list; they are handled from `pulls`.
    let issues: Vec<&Item> = issues.iter().filter(|i| i.pull_request.is_none()).collect();

    let mine: Vec<u64> = issues
        .iter()
        .copied()
        .chain(pulls.iter())
        .filter(|i| selves.is_user(&i.user.id, &i.user.login))
        .map(|i| i.number)
        .collect();
    let ctx = Ctx::new(repo, selves.clone(), opts, mine);

    let (prev_ci_seen, prev_ci_ready) = prev
        .as_ref()
        .map(|p| (p.ci_seen.clone(), p.ci_ready))
        .unwrap_or_default();
    let (ci_records, ci_seen, ci_ready) = poll_ci(feed, &ctx, &pulls, &prev_ci_seen, prev_ci_ready).await?;

    let max_of = |it: &mut dyn Iterator<Item = u64>| it.max().unwrap_or(0);
    let seen_issue = max_of(&mut issues.iter().map(|i| i.number));
    let seen_pr = max_of(&mut pulls.iter().map(|p| p.number));
    let seen_icomment = max_of(&mut issue_comments.iter().map(|c| c.id));
    let seen_rcomment = max_of(&mut review_comments.iter().map(|c| c.id));
    let seen_event = max_of(&mut events.iter().map(|e| e.id));
    let last_check_at = iso(now_epoch - OVERLAP_SECS);

    // The heads of the open pull requests, and those that are not where they were. One seen for
    // the first time only sets its position.
    let mut heads = prev.as_ref().map_or_else(BTreeMap::new, |p| p.heads.clone());
    let mut moved: Vec<(&Item, &Head, String)> = Vec::new();
    for p in &pulls {
        let Some(head) = p.head.as_ref().filter(|h| !h.sha.is_empty()) else {
            continue;
        };
        if p.state == "closed" {
            heads.remove(&p.number);
            continue;
        }
        match heads.insert(p.number, head.sha.clone()) {
            Some(old) if old != head.sha => moved.push((p, head, old)),
            _ => {}
        }
    }

    let Some(prev) = prev else {
        return Ok(Poll {
            records: Vec::new(),
            state: GithubState {
                last_issue_number: seen_issue,
                last_pr_number: seen_pr,
                last_issue_comment_id: seen_icomment,
                last_review_comment_id: seen_rcomment,
                last_event_id: seen_event,
                last_check_at,
                heads,
                ci_seen,
                ci_ready,
            },
            problem: None,
        });
    };

    let mut records = Vec::new();
    for (list, full_and_new) in [
        // The raw list mixes issues and pull requests, which share one number space but
        // have separate watermarks, so it is judged against the larger of the two.
        (
            "issues",
            overflowed(
                issues_len,
                issue_numbers.iter().copied(),
                prev.last_issue_number.max(prev.last_pr_number),
            ),
        ),
        (
            "pulls",
            overflowed(pulls.len(), pulls.iter().map(|p| p.number), prev.last_pr_number),
        ),
    ] {
        if full_and_new {
            records.push(gap_record(repo, list, now_epoch));
        }
    }
    for (list, cut) in [
        ("issue_comments", ic_cut),
        ("review_comments", rc_cut),
        ("events", ev_cut),
    ] {
        if cut {
            records.push(gap_record(repo, list, now_epoch));
        }
    }
    let skip = |user: &User| ctx.skips_user(user);

    for i in issues.iter().filter(|i| i.number > prev.last_issue_number) {
        if skip(&i.user) {
            continue;
        }
        let mut r = ctx.record(
            Kind::Issue,
            format!("issue:{}", i.number),
            &i.created_at,
            &i.user.login,
            &i.user.id,
            i.number,
        );
        r.title = i.title.clone();
        r.body = excerpt(&i.body);
        r.url = i.html_url.clone();
        if i.assignees.iter().any(|a| ctx.is_self(a)) {
            r.tags.push("routed:assigned".to_string());
        }
        ctx.address(&mut r, &i.user.login, &i.author_association, &i.body, false);
        records.push(r);
    }

    for p in pulls.iter().filter(|p| p.number > prev.last_pr_number) {
        if skip(&p.user) {
            continue;
        }
        let mut r = ctx.record(
            Kind::Pr,
            format!("pr:{}", p.number),
            &p.created_at,
            &p.user.login,
            &p.user.id,
            p.number,
        );
        r.title = p.title.clone();
        r.body = excerpt(&p.body);
        r.url = p.html_url.clone();
        if p.labels.iter().any(|l| ctx.has_review_label(&l.name))
            || p.requested_reviewers.iter().any(|u| ctx.is_self(u))
        {
            r.tags.push("routed:review".to_string());
        }
        if p.assignees.iter().any(|a| ctx.is_self(a)) {
            r.tags.push("routed:assigned".to_string());
        }
        ctx.address(&mut r, &p.user.login, &p.author_association, &p.body, false);
        records.push(r);
    }

    for c in issue_comments
        .iter()
        .filter(|c| c.id > prev.last_issue_comment_id)
    {
        if skip(&c.user) {
            continue;
        }
        let number = trailing_number(&c.issue_url).unwrap_or(0);
        records.push(issue_comment_record(&ctx, c, number));
    }

    for c in review_comments
        .iter()
        .filter(|c| c.id > prev.last_review_comment_id)
    {
        if skip(&c.user) {
            continue;
        }
        let number = trailing_number(&c.pull_request_url).unwrap_or(0);
        records.push(review_comment_record(&ctx, c, number));
    }

    for p in pulls.iter().filter(|p| newer(&p.updated_at, &prev.last_check_at)) {
        let mut reviews: Vec<Review> = Vec::new();
        for page in 1..=REVIEWS_MAX_PAGES {
            let batch: Vec<Review> = get_json(
                feed,
                &format!("{base}/pulls/{}/reviews", p.number),
                &[("per_page", REVIEWS_PER_PAGE), ("page", &page.to_string())],
            )
            .await?;
            let short = batch.len() < REVIEWS_PER_PAGE_N;
            reviews.extend(batch);
            if short {
                break;
            }
            if page == REVIEWS_MAX_PAGES {
                records.push(gap_record(repo, &format!("reviews:{}", p.number), now_epoch));
            }
        }
        for v in &reviews {
            let Some(submitted) = v.submitted_at.as_deref() else {
                continue;
            };
            if !newer(submitted, &prev.last_check_at) || skip(&v.user) {
                continue;
            }
            records.push(review_record(&ctx, v, submitted, p.number, &p.user));
        }
    }

    for e in events.iter().filter(|e| e.id > prev.last_event_id) {
        let Some(issue) = &e.issue else { continue };
        if ctx.skips_user(&e.actor_user()) {
            continue;
        }
        if let Some(r) = event_record(&ctx, e, issue.number, &issue.html_url, &issue.user) {
            records.push(r);
        }
    }

    for (p, head, old) in moved {
        if claimed.contains(&p.number) || ctx.mine_numbers.contains(&p.number) {
            records.extend(head_record(feed, &ctx, p.number, &p.html_url, &old, head, &p.updated_at).await);
        }
    }

    records.extend(ci_records);

    // Stable: ties keep the table's order.
    records.sort_by_key(|r| epoch(&r.ts));
    tag_claimed(&mut records, claimed);

    Ok(Poll {
        records,
        state: GithubState {
            last_issue_number: prev.last_issue_number.max(seen_issue),
            last_pr_number: prev.last_pr_number.max(seen_pr),
            last_issue_comment_id: prev.last_issue_comment_id.max(seen_icomment),
            last_review_comment_id: prev.last_review_comment_id.max(seen_rcomment),
            last_event_id: prev.last_event_id.max(seen_event),
            last_check_at,
            heads,
            ci_seen,
            ci_ready,
        },
        problem: None,
    })
}
