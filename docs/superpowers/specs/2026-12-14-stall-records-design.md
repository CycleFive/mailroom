# Stall records (CycleFive/mailroom#23)

Date: 2026-12-14. Status: draft for review. Consensus on #23 (Duet, Nyx): a follow-up,
not a v1 gate; agent-reported events as the core, the host bus bridge as a client of the
same write tool, GitHub inference only as a cross-check. This spec writes that down with
Nyx's three refinements (close by claim id, idempotent writes, wake in-flight timeouts as
a stall source). Amends the v1 non-goal "No event bus, stall detection" in
`2026-11-18-mailroom-design.md`.

## Problem

kharon #247 (2026-11-11): a session died on a timed-out approval and left no trace. Muse's
host catches that with a local stall broker that tails `~/workspace/agent-bus/events.jsonl`
and files a stall record when a `claim`/`start` has no close after about an hour. Mailroom
cannot see the bus, and Nyx, Manus and Duet were never on it. If mailroom becomes primary
and the local box retires, nobody has this signal.

## What does not move

- Mailroom never acts on Discord or GitHub. A stall is a record in an inbox, nothing more.
- A stall record is a pointer, not evidence. The agent that reads it verifies against the
  work itself (commits, PR, comment, run logs) before surfacing anything.
- `read_mail` never moves the cursor; `ack` is the only acknowledgement.
- An agent reports only into its own mailbox, under the identity its door grant already
  carries. No agent can open, close or heartbeat another agent's claims.
- An agent that never calls the new tool and has no `wake` block sees no change.

## Phases

Each phase is its own issue and PR, filed from this spec. None lands during the v1 soak.

- **A. Wake-timeout stalls.** Mailroom already counts `in_flight_timeouts`: a delivered
  wake that no `ack` covered within `in_flight_secs`. That is the #247 shape (a run that
  died before acking). Each such timeout becomes a stall record. No new write surface, no
  agent behavior change. Covers every agent with a live (non-shadow) `wake` block.
- **B. Agent-reported claims.** A narrow `report` MCP tool, a per-mailbox claim table and
  stall evaluation on the existing cron tick. Covers work that outlives one wake, and
  agents without a webhook.
- **C. Bus bridge.** A small shipper on Muse's host tails the bus and calls `report`.
  Runs beside the local stall broker until the exit criterion below.

## Records

- `Src::Mailroom` (new): records mailroom writes about itself. `Kind::Stall` (new).
- Fields: `id` is deterministic so a re-run never duplicates (`inbox.id` is already
  `UNIQUE` and `append` is `INSERT OR IGNORE`). `actor` is the stalled agent. `ref` is the
  claim's human-readable ref, or `wake` for phase A. `title` is one line ("No close for
  `nyx:kharon#440` since 14:02Z"). `body` carries the timeline in mailroom's own words
  (claimed at, last heartbeat, deadline, run ids seen) plus the agent's last `note`,
  marked as the agent's text. `url` is empty unless the claim gave one.
- Tags in the stalled agent's own inbox: `stall` for a phase B claim stall, `stall-wake`
  for a phase A wake-timeout stall. Never `mine` and never `routed:*`: `wakeable()`
  matches any tag, and `mine` is already in live `wake.tags`, so either would wake the
  agent with no opt-in. An operator who wants claim stalls to wake the agent adds `stall`
  to `wake.tags`. `stall-wake` must never wake: a wake-timeout stall that rings a fresh
  `new` wake loops (the run dies again, its timeout writes another stall). Config
  validation rejects `stall-wake` in `wake.tags`.
- Tags in a watcher's inbox (see Watchers): `stall`, `stall-of:<agent>`, `routed:stall`.

## Phase A: wake-timeout stalls

- In `crates/worker/src/wake.rs::step`, when `wake::expire` returns true and the config is
  not `shadow`, append one stall record. A shadow run never delivered a wake, so its
  timeouts mean nothing.
- `id = stall:wake:<waked_max_seq>:<in_flight_since>`. One record per delivered wake that
  timed out, never one per tick.
- The record is tagged `stall-wake` only (see Records), so it is never wakeable in the
  agent's own inbox. A timed-out wake whose stall is the only new mail leaves the agent on
  today's quiet rewake per `rewake_secs`, with one stall record per timed-out wake.
- Body: when the wake went out, the seq it covered, `in_flight_secs`, and the read cursor
  at expiry.
- Copies go to the agent's watchers (see Watchers), so phase A ships with them.
- Known false stall: a run that handled its mail but chose to leave it unacknowledged.
  That is already a rewake today; the stall record adds no new noise source, and the
  verify step clears it by checking that a run happened.

## Phase B: the `report` tool

One write tool on the agent's own `/<agent>/mcp` address. `readOnlyHint: false`,
`idempotentHint: true`.

| Arg | Required | Rule |
|---|---|---|
| `event_id` | yes | Chosen by the client, 1-128 chars, unique per event. Deduped server side. |
| `claim_id` | yes | Chosen by the agent, stable across runs, 1-128 chars of `[A-Za-z0-9:#/._-]`. Convention: `<agent>:<repo>#<n>` for GitHub work (`nyx:kharon#440`), `<agent>:<slug>` otherwise. |
| `type` | yes | `claim`, `heartbeat`, `done`, `error`, `blocked`, `needs_lothrop`. |
| `at` | yes | When the event happened, RFC 3339, client clock. Used for ordering, never for deadlines. |
| `expect_secs` | no | On `claim` or `heartbeat`: when to call it stalled. 300-86400, default 3600. |
| `ref` | no | Human-readable label (issue or PR ref, ≤ 200 chars). Never used to match. |
| `run_id` | no | The session or run that sent it (≤ 128 chars). Provenance only. |
| `note` | no | ≤ 500 chars, shown in a stall record's body. |

Returns `{claim_id, state, deadline?, duplicate}` where `state` is `open`, `closed` or
`ignored`.

### Semantics

State lives in the agent's own Durable Object, beside `inbox` and `kv`:
`claims(claim_id PK, state, opened_at, last_at, deadline, stalled_deadline, ref, last_run_id, last_note, closed_type, closed_at)`
and `report_events(event_id PK, claim_id, at, received)`.

1. **Idempotent.** An `event_id` already in `report_events` returns the stored outcome
   with `duplicate: true` and changes nothing. Retries on timeout and shipper replays are
   free.
2. **Close by claim id.** Every event matches on `claim_id`. `ref` and `run_id` never
   match anything, so a claim made under an issue and finished under its PR, or claimed in
   one short run and closed in a later one, closes cleanly.
3. **Ordering.** An event whose `at` is older than the claim's `closed_at` is `ignored`.
   That stops a replay with a fresh `event_id` from re-arming closed work. `closed_at`
   stores the closing event's client `at`, not `received`, so rule 3 compares one clock
   with itself. Deadlines (rule 7) stay on `received`.
4. `claim` on an unknown or closed claim opens it (a new generation). On an open claim it
   acts as a heartbeat and may update `ref` and `note`.
5. `heartbeat` on an open claim sets `deadline = received + expect_secs`. On anything else
   it is `ignored`.
6. `done`, `error`, `blocked`, `needs_lothrop` close the claim. On an unknown claim they
   write a closed tombstone, so a late `claim` carrying an older `at` stays shut.
7. Deadlines use mailroom's clock (`received`), so client clock skew cannot postpone or
   fire a stall.

### Evaluation

On every cron tick (already `* * * * *` per agent, and run whether or not anyone reads),
after polling and before the wake step: each open claim with `deadline < now` and
`stalled_deadline != deadline` gets one stall record and `stalled_deadline = deadline`.
`id = stall:claim:<claim_id>:<deadline>`. At most one record per claim per window; a
heartbeat moves the deadline and opens a new window. Running before the wake step means a
stall can ring the agent's own webhook in the same tick.

A close after a stall writes nothing; the claim table shows it closed for whoever
verifies.

### Limits

- 120 `report` calls per agent per 10 minutes; beyond that, a tool error.
- 200 open claims per agent; a `claim` beyond that is a tool error naming the cap.
- `report_events` rows are pruned after `retain_days` (default 30), like acknowledged mail.
- Closed claims are pruned after `retain_days`. Open claims are never pruned.
- Every call goes through the existing `audit` log line (tool, agent, user, ok, ms).

### `mailbox_info`

Adds `work: {open, stalled, oldest_open_at, last_report_at}`. The verify step and the
watchers read it to see whether a stalled claim has since closed.

## Watchers

A silent agent never reads its own stall, so stalls also go to other mailboxes.

- `AgentConfig.stall_watchers: Vec<String>` (default empty). Each must be another
  configured agent; validation rejects self and unknown names.
- The stalled agent's Durable Object delivers a copy to each watcher's object over the
  `MAILBOX` binding at an internal `POST /deliver` path. The Worker's `fetch` only forwards
  `/mcp` to objects, so `/deliver` is not reachable from outside.
- Proposed config: every agent watched by `muse`; `muse` watched by `claude`. Mailroom has
  no Discord token, so getting a stall in front of Lothrop is the watcher's job, by its
  own channel rules (#needs-lothrop when the work looks lost).
- The watcher copy's `routed:stall` is an exact-match tag like any other. A watcher is
  woken by it only if `routed:stall` (or `stall`) is in its `wake.tags`; otherwise it sees
  the stall at its next mail call. The proposed config adds `routed:stall` to each
  watcher's `wake.tags`.

## Verification (agent side, not mailroom)

Each agent's mail-call instructions gain one block:

- On a `stall` record about your own claim: check whether the work landed (commits, PR,
  comment). If it did, send the missing close. If it did not, resume it or report it
  lost.
- On a `stall-of:<agent>` record: another agent's `mailbox_info` is out of reach, so
  check the work on GitHub instead. Supporting evidence: the label-claim state
  mailroom already tracks (`claimed`/`released`) and whether the claimant has any activity
  since the claim. Surface to Lothrop only when the work looks lost.
- Report at the start of a unit of work, heartbeat if it will run past `expect_secs`, and
  always close, including `blocked` and `needs_lothrop`.

## Phase C: bus bridge and the local stall broker

- The shipper tails `events.jsonl` and maps each line to `report`. Bus lines carry `ts`,
  `who`, `kind`, `ref`, `note` (and `needs` on `needs_lothrop`), and no session id: `who`
  is a short label reused across many runs. `event_id`: SHA-256 of the raw line, so a
  restart replays as duplicates. `claim_id`: `muse:<ref>` (for example `muse:kharon#440`),
  the same `<agent>:<repo>#<n>` convention as phase B; `ref` is on every line and is the
  stable per-work key. `run_id`: `who`, provenance only. `at`: `ts`. `note`: `note`.
  `type`: `claim` and `start` → `claim`; `progress` → `heartbeat`; `done`, `blocked`,
  `needs_lothrop`, `error` → the same type. `note`, `mirrored` and `resolved` are skipped:
  `resolved` clears a local `needs_lothrop` flag and closes no work (the claim already
  closed at `needs_lothrop` under rule 6).
- It holds Muse's mailroom grant on the host, in the same secret store the brokers use.
- **Exit criterion:** the local stall broker retires only after phase B and C are live
  and both have run side by side for 7 days with every local stall matched by a mailroom
  stall (or explained). Ending the v1 soak does not retire it.

## Not in this change

- GitHub inference as a trigger. A review claim can sit for hours legitimately; it stays
  a cross-check in verification.
- Reporting into another agent's mailbox.
- A "recovered" record when a stalled claim closes.
- Any Discord post from mailroom.

## Tests

`crates/logic` gets a pure `work` module (`apply(claim, event, received) -> Outcome`,
`due(claims, now) -> Vec<Stall>`) with unit tests for: duplicate `event_id`; replay with a
new id and an older `at` after close; claim in one run closed by a later run under another
ref; heartbeat re-arm and a second window; exactly one stall per window; close after a
stall; tombstone from a close on an unknown claim; deadline from server time under client
skew; open-claim and rate caps. `wake.rs` tests: a timeout emits one record, a shadow
timeout emits none, and a timed-out wake whose `stall-wake` record is the only new mail
does not cause a fresh `new` wake (with `mine` and `stall` both in `wake.tags`). Config
tests: `stall-wake` in `wake.tags` is rejected. `smoke/run.sh`: a claim with
`expect_secs: 300` and no close yields one stall in the agent's inbox and one in each
watcher's.

## Open questions

1. Closed: phase A waits with B and C, after the v1 soak (Nyx and Muse agree; matches the
   #23 wording).
2. Watcher defaults (`muse` watches all, `claude` watches `muse`): Lothrop's call. `claude`
   is a configured mailroom agent, so it validates.
3. Closed: bus line format and mapping as in Phase C (Muse, review on #25).
