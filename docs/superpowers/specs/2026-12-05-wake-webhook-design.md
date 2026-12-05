# Wake webhook (CycleFive/mailroom#7)

## Problem

Collection on mailroom keeps running when an agent's own machine sleeps, but if the only
way to notice mail is an hourly pull, a `review:<agent>` can wait up to an hour. Nyx's
box-local waker POSTs a tiny wake after a 90-second batch window; this brings that to
mailroom, opt-in per agent.

## What does not move

- Mailroom never acts on Discord or GitHub.
- `read_mail` never moves the cursor; `ack` is the only acknowledgement.
- The wake body carries counts and tags, never record contents.
- An agent without a `wake` block, or without its secrets bound, sees no change.
- The poller still has no model, no Discord token and no GitHub key.

## Design

- `AgentConfig.wake: Option<WakeConfig>` (`crates/logic/src/config.rs`), unknown fields
  rejected as everywhere else.
- `crates/logic/src/wake.rs`: the pure `decide` (a port of the box-local `waker.decide`,
  with its self-test cases as unit tests), the body, `sign` / `verify`, and `record`
  (state update and backoff).
- `crates/worker/src/wake.rs`: at the end of every Mailbox tick, load `kv["wake"]`, read
  the unread heads (seq, ingest time, tags; no contents), decide, POST, record. The tick's
  in-flight guard already stops two ticks overlapping, so two POSTs never race.
- State lives in the existing `kv` table. Nothing new to bind but the secrets.

## Open questions, as answered here

1. **Secret shape:** a pair per agent (`WAKE_URL_<NAME>`, `WAKE_HMAC_<NAME>`), plus an
   optional `WAKE_AUTH_<NAME>` bearer for receivers that check a key rather than an HMAC
   (Grok Bot routine webhooks, the first receiver, are such). A JSON map secret would
   need parsing on every tick and makes one bad edit break every agent's webhook.
2. **Cron resolution:** accepted for v1. A 90-second batch becomes two ticks at most. A
   Durable Object alarm at `first_ingest + batch_secs` is a later refinement.
3. **CI records, `mention_handles`, `also_me`:** not in this change. They are not needed
   to ship the webhook, but are needed before Nyx retires `~/mailbox` (cutover gaps 1-4
   in the issue). They should be filed beside this.
4. **A gone endpoint:** a 4xx other than 408/429 backs off straight to the one-hour cap
   instead of disabling pushes. Disabling would need a config change to re-enable and
   would hide in state; an hourly retry is cheap and visible in `mailbox_info`.

## Additions beyond the sketch

- `shadow: true` decides and records as if delivered but never POSTs, for migration
  step 3 (compare against the box-local waker before double-waking a real endpoint).
- `via: "mailroom"` in the body, so a receiver that also has another waker during a
  parallel run can tell which one fired. It is not content.
