//! Polls an organisation for work handed to the mailbox by label.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::config::{GithubSource, LabelRouting};
use crate::feed::{get_json, FeedClient, FeedError, Poll, PollError, Problem};
use crate::github::{
    event_record, gap_record, head_record, issue_comment_record, review_comment_record, review_record,
    Comment, Ctx, Event, Head, Label, Review, User,
};
use crate::identity::Selves;
use crate::record::{truncate, Kind, NewRecord, Src};
use crate::time::{epoch, iso};

const PER_PAGE: &str = "100";
const PER_PAGE_N: usize = 100;
/// Events, comments and reviews are paged (oldest first) at most this many times per item.
const MAX_PAGES: usize = 10;
/// New or changed items read per poll; the rest wait for the next poll.
const MAX_READ: usize = 20;
/// Vanished claims looked up per poll.
const MAX_LOOKUPS: usize = 20;
/// Requests after the search; once this many are made no further item is started.
const MAX_REQUESTS: usize = 60;
/// Items that may fail in one poll; after that many no further item is started, so an outage
/// costs a few requests (and a few deadlines), not one per item.
const MAX_FAILURES: usize = 3;
/// Polls in a row an item may fail before it is reported as failed and tried less often.
const FAILED_AFTER: u32 = 3;
/// A failed item is tried again after this long, doubling up to the longest wait.
const RETRY_SECS: i64 = 600;
const RETRY_MAX_SECS: i64 = 3600;
/// Failing items named in the target's error; the rest are counted.
const PROBLEM_ITEMS: usize = 3;
const ERROR_MAX: usize = 200;

/// Items this mailbox is tracking, keyed "<owner>/<repo>#<number>".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClaimsState {
    pub claims: BTreeMap<String, Claim>,
    /// Items that were read and are not claims: key -> the `updated_at` they were skipped at.
    #[serde(default)]
    pub skipped: BTreeMap<String, String>,
    /// Items whose latest read failed. What is stored of them otherwise is as it was before.
    #[serde(default)]
    pub failing: BTreeMap<String, Failure>,
}

/// How long an item has been failing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    /// Polls in a row that tried the item and failed.
    pub polls: u32,
    /// When the first of them ran.
    pub since: String,
    /// The latest error.
    pub error: String,
    /// Epoch seconds before which the item is not tried again.
    pub retry_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub is_pr: bool,
    pub title: String,
    pub url: String,
    /// The item's `updated_at` when it was last read; a different value means "read it again".
    pub updated_at: String,
    /// Activity created after this instant has not been mailed yet.
    pub since: String,
    /// Label name -> the latest `labeled` event handled for it.
    pub label_events: BTreeMap<String, LabelEvent>,
    /// True when a label that counts has a trusted labeler.
    pub trusted: bool,
    /// Id of the latest `reopened` event after the claim's latest label event; 0 when none.
    #[serde(default)]
    pub reopened_event: u64,
    /// The last seen head commit of a pull request that only this poll follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// The latest `labeled` event handled for one label, and whether its labeler was trusted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelEvent {
    pub id: u64,
    pub trusted: bool,
}

impl ClaimsState {
    /// Numbers of the trusted claims in `repo` ("owner/name").
    pub fn claimed_numbers(&self, repo: &str) -> Vec<u64> {
        self.claims
            .iter()
            .filter(|(_, c)| c.trusted)
            .filter_map(|(key, _)| {
                let (r, n) = key.rsplit_once('#')?;
                r.eq_ignore_ascii_case(repo).then(|| n.parse().ok()).flatten()
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    incomplete_results: bool,
    #[serde(default)]
    items: Vec<Found>,
}

/// An item in the search reply.
#[derive(Deserialize)]
struct Found {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    repository_url: String,
    #[serde(default)]
    labels: Vec<Label>,
    #[serde(default)]
    user: User,
    #[serde(default)]
    pull_request: Option<IgnoredAny>,
}

/// An item read on its own.
#[derive(Deserialize)]
struct Looked {
    #[serde(default)]
    state: String,
    /// A transferred or renamed item is answered under its new repository.
    #[serde(default)]
    repository_url: String,
    #[serde(default)]
    labels: Vec<Label>,
}

/// A pull request read on its own.
#[derive(Deserialize)]
struct Pull {
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    head: Option<Head>,
}

#[derive(Deserialize)]
struct Permission {
    #[serde(default)]
    permission: String,
    #[serde(default)]
    role_name: String,
}

fn bad_status(e: &FeedError, codes: &[u16]) -> bool {
    matches!(e, FeedError::Status { status, .. } if codes.contains(status))
}

/// Whether `login` may hand work out in `repo`: it is on the source's own list, or GitHub
/// reports triage access or more. A bot that is not listed and a missing user are not trusted.
async fn trusted_labeler(
    feed: &impl FeedClient,
    routing: &LabelRouting,
    repo: &str,
    login: &str,
) -> Result<bool, FeedError> {
    if routing.trusts(login) {
        return Ok(true);
    }
    if login.is_empty() || !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Ok(false);
    }
    match get_json::<Permission>(
        feed,
        &format!("/repos/{repo}/collaborators/{login}/permission"),
        &[],
    )
    .await
    {
        Ok(p) => Ok(matches!(p.permission.as_str(), "admin" | "write")
            || matches!(p.role_name.as_str(), "admin" | "maintain" | "write" | "triage")),
        Err(e) if bad_status(&e, &[404]) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Every page (at most `MAX_PAGES`) of a list that is paged with `per_page` and `page`,
/// after the `lead` query parameters. The flag says the last page was still full.
async fn paged<T: serde::de::DeserializeOwned>(
    feed: &impl FeedClient,
    path: &str,
    lead: &[(&str, &str)],
) -> Result<(Vec<T>, bool), FeedError> {
    let mut all = Vec::new();
    for page in 1..=MAX_PAGES {
        let page = page.to_string();
        let mut query = lead.to_vec();
        query.push(("per_page", PER_PAGE));
        query.push(("page", &page));
        let batch: Vec<T> = get_json(feed, path, &query).await?;
        let full = batch.len() >= PER_PAGE_N;
        all.extend(batch);
        if !full {
            return Ok((all, false));
        }
    }
    Ok((all, true))
}

/// Counts the requests made through it.
struct Counting<'a, F> {
    inner: &'a F,
    used: Cell<usize>,
}

impl<F> Counting<'_, F> {
    fn over_budget(&self) -> bool {
        self.used.get() >= MAX_REQUESTS
    }
}

impl<F: FeedClient> FeedClient for Counting<'_, F> {
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String, FeedError> {
        self.used.set(self.used.get() + 1);
        self.inner.get(path, query).await
    }
}

fn claimed(mut r: NewRecord) -> NewRecord {
    r.tags.push("claimed".to_string());
    r
}

fn by_age<'a>(a: (&str, &'a str), b: (&str, &'a str)) -> std::cmp::Ordering {
    (epoch(a.0), a.1).cmp(&(epoch(b.0), b.1))
}

/// Whether `candidate` is at or after `reference`.
fn at_or_after(candidate: &str, reference: &str) -> bool {
    matches!((epoch(candidate), epoch(reference)), (Some(c), Some(r)) if c >= r)
}

/// A `gap` record for one list of one item.
fn item_gap(repo: &str, n: u64, list: &str, title: String, stamp: &str, now_epoch: i64) -> NewRecord {
    NewRecord {
        src: Src::Github,
        kind: Kind::Gap,
        id: format!("gh:gap:{list}:{repo}#{n}:{stamp}"),
        ts: iso(now_epoch),
        actor: String::new(),
        actor_id: String::new(),
        reference: format!("{repo}#{n}"),
        title,
        body: format!(
            "The {list} of {repo}#{n} grew past what one poll can read. Look at the item directly."
        ),
        url: format!("https://github.com/{repo}/issues/{n}"),
        tags: Vec::new(),
        untrusted_author: false,
    }
}

/// The closing note for `claim` (of `repo#number`); its id follows the claim's latest label
/// event (and reopen).
fn closing_note(repo: &str, number: &str, key: &str, claim: &Claim, why: &str, now_epoch: i64) -> NewRecord {
    let latest = claim.label_events.values().map(|l| l.id).max().unwrap_or(0);
    NewRecord {
        src: Src::Github,
        kind: Kind::Event,
        id: match claim.reopened_event {
            0 => format!("gh:{repo}:release:{number}:{latest}"),
            r => format!("gh:{repo}:release:{number}:{latest}:{r}"),
        },
        ts: iso(now_epoch),
        actor: String::new(),
        actor_id: String::new(),
        reference: key.to_string(),
        title: format!("released: {why}"),
        body: claim.title.clone(),
        url: claim.url.clone(),
        tags: vec!["released".to_string()],
        untrusted_author: false,
    }
}

impl ClaimsState {
    /// Notes that reading `key` (at `url`) failed with `error`. The record is the report that
    /// the item has now failed `FAILED_AFTER` polls in a row, written once per run of failures.
    fn note_failure(&mut self, key: &str, url: &str, error: &FeedError, now_epoch: i64) -> Option<NewRecord> {
        let (repo, number) = key.rsplit_once('#')?;
        let f = self.failing.entry(key.to_string()).or_insert_with(|| Failure {
            polls: 0,
            since: iso(now_epoch),
            error: String::new(),
            retry_at: 0,
        });
        f.polls = f.polls.saturating_add(1);
        f.error = truncate(&error.to_string(), ERROR_MAX, "");
        f.retry_at = match f.polls.checked_sub(FAILED_AFTER) {
            None => now_epoch,
            Some(n) => now_epoch + (RETRY_SECS << n.min(8)).min(RETRY_MAX_SECS),
        };
        (f.polls == FAILED_AFTER).then(|| NewRecord {
            src: Src::Github,
            kind: Kind::Event,
            id: format!("gh:{repo}:failed:{number}:{}", f.since),
            ts: iso(now_epoch),
            actor: String::new(),
            actor_id: String::new(),
            reference: key.to_string(),
            title: format!("failed: could not be read {} polls in a row", f.polls),
            body: format!(
                "{}. It is still tried, less often. Until that works its news is missing here, so look at the item directly.",
                f.error
            ),
            url: url.to_string(),
            tags: vec!["failed".to_string()],
            untrusted_author: false,
        })
    }

    /// Whether `key` failed so often that it is not to be tried yet.
    fn waits(&self, key: &str, now_epoch: i64) -> bool {
        self.failing.get(key).is_some_and(|f| f.retry_at > now_epoch)
    }

    /// The target's error: why the poll stopped early, if it did, and the items that fail.
    fn problem(&self, stopped: Option<FeedError>, nothing_read: bool) -> Option<Problem> {
        let mut parts = Vec::new();
        if let Some(e) = &stopped {
            let e = truncate(&e.to_string(), ERROR_MAX, "");
            parts.push(format!("stopped early, the rest waits for the next poll: {e}"));
        }
        if !self.failing.is_empty() {
            let mut worst: Vec<(&String, &Failure)> = self.failing.iter().collect();
            worst.sort_by_key(|(_, f)| std::cmp::Reverse(f.polls));
            let named: Vec<String> = worst
                .iter()
                .take(PROBLEM_ITEMS)
                .map(|(k, f)| {
                    let state = if f.polls >= FAILED_AFTER {
                        "failed"
                    } else {
                        "failing"
                    };
                    format!("{k} {state}, {} in a row since {}: {}", f.polls, f.since, f.error)
                })
                .collect();
            let more = match worst.len().saturating_sub(PROBLEM_ITEMS) {
                0 => String::new(),
                n => format!("; and {n} more"),
            };
            parts.push(format!("items not read: {}{more}", named.join("; ")));
        }
        (!parts.is_empty()).then(|| Problem {
            message: parts.join("; "),
            stopped: stopped.is_some() || nothing_read,
        })
    }
}

/// An item that may count, with the labels it carries: each is its configured name and the
/// name the item shows (any case).
struct Counted<'a> {
    key: String,
    repo: &'a str,
    item: &'a Found,
    labels: Vec<(&'a str, &'a str)>,
}

/// What one poll has done so far.
struct Round {
    state: ClaimsState,
    records: Vec<NewRecord>,
    /// Items read or looked up, and items that could not be.
    successes: usize,
    failures: usize,
    /// The refusal that ended the poll early.
    stopped: Option<FeedError>,
}

impl Round {
    /// Whether no further item is to be started.
    fn over(&self) -> bool {
        self.stopped.is_some() || self.failures >= MAX_FAILURES
    }
}

/// One poll of a source's labels target. `opts.labels` must be set (else a `PollError`).
pub async fn poll_claims(
    feed: &impl FeedClient,
    selves: &Selves,
    opts: &GithubSource,
    prev: Option<ClaimsState>,
    now_epoch: i64,
) -> Result<Poll<ClaimsState>, PollError> {
    let routing = opts
        .labels
        .as_ref()
        .ok_or_else(|| PollError("the source has no labels block".to_string()))?;
    let (assigned, review) = (routing.assigned(), routing.review());
    let org = routing.org.as_str();
    let q = format!("org:{org} is:open label:\"{assigned}\",\"{review}\"");
    let found: Search = get_json(
        feed,
        "/search/issues",
        &[
            ("q", &q),
            ("sort", "updated"),
            ("order", "desc"),
            ("per_page", PER_PAGE),
        ],
    )
    .await?;
    // From here on every request counts against the poll's budget.
    let feed = Counting {
        inner: feed,
        used: Cell::new(0),
    };
    let feed = &feed;

    let prev = prev.unwrap_or_default();
    let mut round = Round {
        state: prev.clone(),
        records: Vec::new(),
        successes: 0,
        failures: 0,
        stopped: None,
    };
    if found.total_count > found.items.len() as u64 {
        round.records.push(NewRecord {
            src: Src::Github,
            kind: Kind::Gap,
            id: format!("gh:gap:labels:{org}:{now_epoch}"),
            ts: iso(now_epoch),
            actor: String::new(),
            actor_id: String::new(),
            reference: org.to_string(),
            title: format!("labelled items of {org} may have skipped items"),
            body: format!(
                "More items of {org} carry the labels than one poll reads, so some may be missing. Search for them directly."
            ),
            url: format!("https://github.com/{org}"),
            tags: Vec::new(),
            untrusted_author: false,
        });
    }

    // The items that may count: open (the search says so), and carrying a label that applies.
    let mut counted: Vec<Counted> = Vec::new();
    for item in &found.items {
        let Some((_, repo)) = item.repository_url.split_once("/repos/") else {
            continue;
        };
        let shown = |name: &str| {
            item.labels
                .iter()
                .find(|l| l.name.eq_ignore_ascii_case(name))
                .map(|l| l.name.as_str())
        };
        let mut labels = Vec::new();
        if let Some(on) = shown(&assigned) {
            labels.push((assigned.as_str(), on));
        }
        if let Some(on) = shown(&review) {
            labels.push((review.as_str(), on));
        }
        if !labels.is_empty() {
            counted.push(Counted {
                key: format!("{repo}#{}", item.number),
                repo,
                item,
                labels,
            });
        }
    }
    let counted_keys: BTreeSet<&str> = counted.iter().map(|c| c.key.as_str()).collect();

    let mut to_read: Vec<&Counted> = counted
        .iter()
        .filter(|c| match round.state.claims.get(&c.key) {
            Some(k) => k.updated_at != c.item.updated_at,
            None => round.state.skipped.get(&c.key) != Some(&c.item.updated_at),
        })
        .collect();
    let changed: BTreeSet<&str> = to_read.iter().map(|c| c.key.as_str()).collect();
    to_read.retain(|c| !round.state.waits(&c.key, now_epoch));
    // The items that failed last time come last, so they cannot crowd out the others.
    to_read.sort_by(|a, b| {
        let failing = |c: &Counted| round.state.failing.contains_key(&c.key);
        failing(a)
            .cmp(&failing(b))
            .then_with(|| by_age((&a.item.updated_at, &a.key), (&b.item.updated_at, &b.key)))
    });
    to_read.truncate(MAX_READ);

    let mut reader = Reader {
        feed,
        selves,
        opts,
        routing,
        now_epoch,
        trust: BTreeMap::new(),
    };
    for c in to_read {
        // What was not reached waits for the next poll, its stored state untouched.
        if feed.over_budget() || round.over() {
            break;
        }
        let mut news = Vec::new();
        match reader.read(c, round.state.claims.get(&c.key), &mut news).await {
            Ok(Some(claim)) => {
                round.state.claims.insert(c.key.clone(), claim);
                round.state.skipped.remove(&c.key);
            }
            Ok(None) => {
                if !round.state.claims.contains_key(&c.key) {
                    round
                        .state
                        .skipped
                        .insert(c.key.clone(), c.item.updated_at.clone());
                }
            }
            Err(e) if e.is_blanket() => {
                round.stopped = Some(e);
                break;
            }
            // Nothing of what was read is used: the item is as it was before, and read again.
            Err(e) => {
                round.failures += 1;
                let failed = round.state.note_failure(&c.key, &c.item.html_url, &e, now_epoch);
                round.records.extend(failed);
                continue;
            }
        }
        round.successes += 1;
        round.state.failing.remove(&c.key);
        round.records.append(&mut news);
    }
    settle_unlisted(&mut round, feed, routing, &found, &counted_keys, &prev, now_epoch).await;
    let Round {
        mut state,
        mut records,
        successes,
        failures,
        stopped,
    } = round;

    // A failure is remembered while the item still waits to be read or looked up.
    let ClaimsState { claims, failing, .. } = &mut state;
    failing.retain(|k, _| {
        if counted_keys.contains(k.as_str()) {
            changed.contains(k.as_str())
        } else {
            claims.contains_key(k) || found.incomplete_results
        }
    });

    // Stable: ties keep the order they were written in.
    records.sort_by_key(|r| epoch(&r.ts));
    let problem = state.problem(stopped, successes == 0 && failures >= MAX_FAILURES);
    Ok(Poll {
        records,
        state,
        problem,
    })
}

/// Reads one item at a time, remembering whose labels are trusted.
struct Reader<'a, F> {
    feed: &'a F,
    selves: &'a Selves,
    opts: &'a GithubSource,
    routing: &'a LabelRouting,
    now_epoch: i64,
    /// (repository, login) -> whether that login may hand work out there.
    trust: BTreeMap<(String, String), bool>,
}

impl<F: FeedClient> Reader<'_, F> {
    /// Reads `c` and adds what is new to `records`. `None`: it is not a claim, or nothing can be
    /// decided about it, and what is stored of it (`prior`) stays. On `Err` the records are
    /// not to be used.
    async fn read(
        &mut self,
        c: &Counted<'_>,
        prior: Option<&Claim>,
        records: &mut Vec<NewRecord>,
    ) -> Result<Option<Claim>, FeedError> {
        let (repo, item, n, now_epoch) = (c.repo, c.item, c.item.number, self.now_epoch);
        let (feed, selves, opts, routing) = (self.feed, self.selves, self.opts, self.routing);
        let (assigned, review) = (routing.assigned(), routing.review());
        let (evs, cut) = paged::<Event>(feed, &format!("/repos/{repo}/issues/{n}/events"), &[]).await?;
        if cut {
            // The list is oldest first: the newest events are missing, so nothing is decided.
            records.push(item_gap(
                repo,
                n,
                "events",
                format!("events of {repo}#{n} are too many to read"),
                &item.updated_at,
                now_epoch,
            ));
            return Ok(None);
        }
        let (is_new, was_trusted) = (prior.is_none(), prior.is_some_and(|p| p.trusted));
        let mut claim = prior.cloned().unwrap_or_else(|| Claim {
            is_pr: item.pull_request.is_some(),
            title: String::new(),
            url: String::new(),
            updated_at: String::new(),
            since: String::new(),
            label_events: BTreeMap::new(),
            trusted: false,
            reopened_event: 0,
            head: None,
        });
        claim.title = item.title.clone();
        claim.url = item.html_url.clone();

        // A label counts when its latest `labeled` event is not followed by an `unlabeled` one.
        let named = |e: &Event, kind: &str, name: &str| {
            e.event == kind
                && e.label
                    .as_ref()
                    .is_some_and(|l| l.name.eq_ignore_ascii_case(name))
        };
        // The labels the events say are on: the newest `labeled` event, not cancelled.
        let mut by_events: Vec<(&str, &Event)> = Vec::new();
        for cfg in [assigned.as_str(), review.as_str()] {
            let Some(on) = evs
                .iter()
                .filter(|e| named(e, "labeled", cfg))
                .max_by_key(|e| e.id)
            else {
                continue;
            };
            if evs.iter().any(|e| named(e, "unlabeled", cfg) && e.id > on.id) {
                continue;
            }
            by_events.push((cfg, on));
        }
        // They count only if the label is on the item. When the events say a label is on and
        // the search does not list it, the item itself decides (one lookup per item).
        let listed = |cfg: &str| c.labels.iter().any(|(l, _)| *l == cfg);
        let looked: Option<Looked> = if by_events.iter().any(|(cfg, _)| !listed(cfg)) {
            match get_json::<Looked>(feed, &format!("/repos/{repo}/issues/{n}"), &[]).await {
                Ok(l) => Some(l),
                Err(e) if bad_status(&e, &[404, 410]) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let on_item = |cfg: &str| match &looked {
            Some(l) => l.labels.iter().any(|x| x.name.eq_ignore_ascii_case(cfg)),
            None => listed(cfg),
        };
        let live: Vec<(&str, &Event)> = by_events.into_iter().filter(|(cfg, _)| on_item(cfg)).collect();
        if live.is_empty() && is_new {
            // Not a claim (yet): nothing is stored, and it is not read again until it changes.
            return Ok(None);
        }

        let ctx = Ctx::new(
            repo,
            selves.clone(),
            opts,
            if selves.is_user(&item.user.id, &item.user.login) {
                vec![n]
            } else {
                Vec::new()
            },
        );

        // Label events not handled yet: one claim record per label.
        let mut trusted_at: Vec<&str> = Vec::new();
        let mut reopens_used: BTreeSet<u64> = BTreeSet::new();
        for (cfg, e) in &live {
            if e.id <= claim.label_events.get(*cfg).map_or(0, |l| l.id) {
                continue;
            }
            let actor = e.actor_login();
            let actor_user = e.actor_user();
            let slot = (repo.to_string(), actor.to_string());
            let ok = match self.trust.get(&slot) {
                Some(ok) => *ok,
                None => {
                    let ok = trusted_labeler(feed, routing, repo, actor).await?;
                    self.trust.insert(slot, ok);
                    ok
                }
            };
            claim.label_events.insert(
                (*cfg).to_string(),
                LabelEvent {
                    id: e.id,
                    trusted: ok,
                },
            );
            // An item reopened after the label went on is handed over again, under its own id.
            let reopen = evs
                .iter()
                .filter(|r| r.event == "reopened" && r.id > e.id)
                .max_by_key(|r| r.id);
            let (id, ts) = match reopen {
                Some(r) => {
                    reopens_used.insert(r.id);
                    (format!("claim:{}:{}", e.id, r.id), r.created_at.as_str())
                }
                None => (format!("claim:{}", e.id), e.created_at.as_str()),
            };
            if ok {
                trusted_at.push(ts);
            }
            if ctx.skips_user(&actor_user) {
                continue;
            }
            let shown = e.label.as_ref().map_or("", |l| l.name.as_str());
            let mut r = ctx.record(Kind::Event, id, ts, actor, e.actor_id(), n);
            r.title = format!("labeled {shown}");
            r.body = item.title.clone();
            r.url = item.html_url.clone();
            let routed = if *cfg == review {
                "routed:review"
            } else {
                "routed:assigned"
            };
            r.tags
                .push(if ok { routed } else { "untrusted-label" }.to_string());
            records.push(r);
        }
        // Only labels that count are kept: one that comes back needs a new event.
        claim
            .label_events
            .retain(|name, _| live.iter().any(|(cfg, _)| cfg == name));
        let latest_label = claim.label_events.values().map(|l| l.id).max().unwrap_or(0);
        claim.reopened_event = evs
            .iter()
            .filter(|r| r.event == "reopened" && r.id > latest_label)
            .map(|r| r.id)
            .max()
            .unwrap_or(0);

        // Trust is per label: a claim is trusted while a label that counts has a trusted labeler.
        claim.trusted = live
            .iter()
            .any(|(cfg, _)| claim.label_events.get(*cfg).is_some_and(|l| l.trusted));
        if was_trusted && !claim.trusted {
            if let Some(p) = prior {
                records.push(closing_note(
                    repo,
                    &n.to_string(),
                    &c.key,
                    p,
                    "label removed",
                    now_epoch,
                ));
            }
        }

        // What happened on a trusted claim, unless the per-repo poll carries it. The poll in
        // which a claim becomes trusted reads it once either way.
        let turned = claim.trusted && !was_trusted;
        // The reopen behind a claim record was mailed with it.
        let behind_reopen = prior.map_or(0, |p| p.reopened_event);
        let watched = opts.repos.iter().any(|r| r.eq_ignore_ascii_case(repo));
        if claim.trusted && (turned || !watched) {
            let since = if turned {
                trusted_at
                    .iter()
                    .min_by_key(|t| epoch(t))
                    .map_or_else(|| item.updated_at.clone(), |t| (*t).to_string())
            } else {
                claim.since.clone()
            };
            for e in evs.iter().filter(|e| at_or_after(&e.created_at, &since)) {
                let own_label = named(e, "labeled", &assigned) || named(e, "labeled", &review);
                if own_label
                    || reopens_used.contains(&e.id)
                    || e.id == behind_reopen
                    || ctx.skips_user(&e.actor_user())
                {
                    continue;
                }
                if let Some(r) = event_record(&ctx, e, n, &item.html_url, &item.user) {
                    records.push(claimed(r));
                }
            }
            let (comments, cut) = paged::<Comment>(
                feed,
                &format!("/repos/{repo}/issues/{n}/comments"),
                &[("since", &since)],
            )
            .await?;
            if cut {
                records.push(item_gap(
                    repo,
                    n,
                    "comments",
                    format!("comments of {repo}#{n} may have skipped items"),
                    &now_epoch.to_string(),
                    now_epoch,
                ));
            }
            for cm in comments
                .iter()
                .filter(|cm| at_or_after(&cm.created_at, &since) && !ctx.skips_user(&cm.user))
            {
                records.push(claimed(issue_comment_record(&ctx, cm, n)));
            }
            if item.pull_request.is_some() {
                // In a watched repository the per-repo poll sees the head.
                if !watched {
                    let pull: Pull = get_json(feed, &format!("/repos/{repo}/pulls/{n}"), &[]).await?;
                    if let Some(head) = pull.head.filter(|h| !h.sha.is_empty()) {
                        // What the claim was handed over at is where it starts.
                        let old = claim.head.replace(head.sha.clone()).filter(|_| !turned);
                        if let Some(old) = old.filter(|old| *old != head.sha) {
                            let url = &item.html_url;
                            let r = head_record(feed, &ctx, n, url, &old, &head, &pull.updated_at).await;
                            records.extend(r.map(claimed));
                        }
                    }
                }
                let (rcs, cut) = paged::<Comment>(
                    feed,
                    &format!("/repos/{repo}/pulls/{n}/comments"),
                    &[("since", &since)],
                )
                .await?;
                if cut {
                    records.push(item_gap(
                        repo,
                        n,
                        "review-comments",
                        format!("review comments of {repo}#{n} may have skipped items"),
                        &now_epoch.to_string(),
                        now_epoch,
                    ));
                }
                for cm in rcs
                    .iter()
                    .filter(|cm| at_or_after(&cm.created_at, &since) && !ctx.skips_user(&cm.user))
                {
                    records.push(claimed(review_comment_record(&ctx, cm, n)));
                }
                let (reviews, cut) =
                    paged::<Review>(feed, &format!("/repos/{repo}/pulls/{n}/reviews"), &[]).await?;
                if cut {
                    records.push(gap_record(repo, &format!("reviews:{n}"), now_epoch));
                }
                for v in &reviews {
                    let Some(submitted) = v.submitted_at.as_deref() else {
                        continue;
                    };
                    if at_or_after(submitted, &since) && !ctx.skips_user(&v.user) {
                        records.push(claimed(review_record(&ctx, v, submitted, n, &item.user)));
                    }
                }
            }
        }

        claim.updated_at = item.updated_at.clone();
        claim.since = item.updated_at.clone();
        Ok(Some(claim))
    }
}

/// Looks after what the search does not list: forgets the items that were skipped, and looks up
/// the claims.
async fn settle_unlisted<F: FeedClient>(
    round: &mut Round,
    feed: &Counting<'_, F>,
    routing: &LabelRouting,
    found: &Search,
    counted_keys: &BTreeSet<&str>,
    prev: &ClaimsState,
    now_epoch: i64,
) {
    let (assigned, review) = (routing.assigned(), routing.review());
    if !found.incomplete_results {
        let listed: BTreeSet<String> = found
            .items
            .iter()
            .filter_map(|i| {
                let (_, repo) = i.repository_url.split_once("/repos/")?;
                Some(format!("{repo}#{}", i.number))
            })
            .collect();
        round.state.skipped.retain(|k, _| listed.contains(k));
    }

    // Claims the search no longer returns: closed, unlabelled, moved or gone, or the search lagged.
    if !found.incomplete_results && round.stopped.is_none() {
        let mut vanished: Vec<(&String, &Claim)> = prev
            .claims
            .iter()
            .filter(|(k, _)| !counted_keys.contains(k.as_str()) && !round.state.waits(k, now_epoch))
            .collect();
        vanished.sort_by(|a, b| {
            let failing = |k: &String| round.state.failing.contains_key(k);
            failing(a.0)
                .cmp(&failing(b.0))
                .then_with(|| by_age((&a.1.updated_at, a.0), (&b.1.updated_at, b.0)))
        });
        vanished.truncate(MAX_LOOKUPS);
        for (key, claim) in vanished {
            if feed.over_budget() || round.over() {
                break;
            }
            let Some((repo, number)) = key.rsplit_once('#') else {
                continue;
            };
            let why = match get_json::<Looked>(feed, &format!("/repos/{repo}/issues/{number}"), &[]).await {
                Ok(l) => {
                    let has = |name: &str| l.labels.iter().any(|x| x.name.eq_ignore_ascii_case(name));
                    let counts = has(&assigned) || has(&review);
                    // A transferred or renamed item answers under its new repository.
                    let here = l
                        .repository_url
                        .split_once("/repos/")
                        .is_none_or(|(_, r)| r.eq_ignore_ascii_case(repo));
                    if !here {
                        "gone"
                    } else if l.state != "open" {
                        "closed"
                    } else if !counts {
                        "label removed"
                    } else {
                        round.successes += 1;
                        round.state.failing.remove(key);
                        continue;
                    }
                }
                Err(e) if bad_status(&e, &[404, 410]) => "gone",
                Err(e) if e.is_blanket() => {
                    round.stopped = Some(e);
                    break;
                }
                Err(e) => {
                    round.failures += 1;
                    let failed = round.state.note_failure(key, &claim.url, &e, now_epoch);
                    // An untrusted claim is not followed, so there is no news to miss.
                    round.records.extend(failed.filter(|_| claim.trusted));
                    continue;
                }
            };
            round.successes += 1;
            round.state.claims.remove(key);
            round.state.failing.remove(key);
            if claim.trusted {
                round
                    .records
                    .push(closing_note(repo, number, key, claim, why, now_epoch));
            }
        }
    }
}
