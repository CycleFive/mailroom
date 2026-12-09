//! The opt-in wake webhook: the pure decision, the body and its signature.
//!
//! Mailroom still never acts on Discord or GitHub, and pulling `read_mail` stays the
//! authoritative way to see mail. A wake only says "look now": it carries counts and tags,
//! never record contents, and a missed or failed wake loses nothing because the records stay
//! in the inbox until the agent acknowledges them.

use std::collections::BTreeMap;

use chrono::{DateTime, Timelike, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::WakeConfig;

/// First retry after a failed POST.
pub const BACKOFF_START_SECS: i64 = 300;
/// The longest wait between retries.
pub const BACKOFF_CAP_SECS: i64 = 3600;
/// Header carrying the epoch seconds that were signed.
pub const TIMESTAMP_HEADER: &str = "x-mailroom-timestamp";
/// Header carrying `sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>`.
pub const SIGNATURE_HEADER: &str = "x-mailroom-signature";
/// How far a reference verifier lets the timestamp drift from its own clock.
pub const MAX_SKEW_SECS: i64 = 300;

/// An unread record as the decider sees it: no contents.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub seq: i64,
    pub tags: Vec<String>,
    /// Epoch seconds the record was stored.
    pub ingested: i64,
}

/// What the mailbox remembers between ticks, in `kv["wake"]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeState {
    /// Epoch seconds of the last delivered wake; 0 when never.
    pub last_wake: i64,
    /// The highest wakeable seq a delivered wake covered.
    pub waked_max_seq: i64,
    /// Epoch seconds a delivered wake went out and no `ack` has covered it since; 0 when no wake
    /// is in flight. While it is younger than the guard's timeout, nothing rings.
    pub in_flight_since: i64,
    /// Guards that ran out without an ack, ever: a run that died, or one that never acked.
    pub in_flight_timeouts: u64,
    /// No POST before this (epoch seconds) after a failure; 0 when not backing off.
    pub next_try: i64,
    /// Failed POSTs in a row.
    pub failures: u32,
    /// Delivered wakes, ever.
    pub wakes: u64,
    pub last_check: Option<String>,
    pub last_reason: Option<String>,
    pub last_wake_at: Option<String>,
    /// `2xx`, `4xx`, `5xx`, `error` (no answer), or `shadow`; never the URL or a body.
    pub last_status: Option<String>,
    pub last_error_at: Option<String>,
}

/// Why a wake is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Wakeable mail no delivered wake has covered yet.
    New,
    /// The covered mail is still unacknowledged after `rewake_secs`.
    Rewake,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::New => "new",
            Why::Rewake => "rewake",
        }
    }
}

/// The outcome of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Wake(Why),
    Hold(&'static str),
}

impl Decision {
    pub fn reason(&self) -> &'static str {
        match self {
            Decision::Wake(why) => why.as_str(),
            Decision::Hold(reason) => reason,
        }
    }
}

/// Unread records whose tags meet `wake.tags`.
pub fn wakeable<'a>(heads: &'a [Head], wake: &WakeConfig) -> Vec<&'a Head> {
    heads
        .iter()
        .filter(|h| h.tags.iter().any(|t| wake.tags.contains(t)))
        .collect()
}

/// Whether `now` (epoch seconds) is inside the allowed hours in `wake.tz`. `0`/`0` is all hours.
pub fn in_hours(now: i64, wake: &WakeConfig) -> bool {
    let (start, end) = (wake.allowed_start_hour, wake.allowed_end_hour);
    if start == end {
        return true;
    }
    let tz: chrono_tz::Tz = wake.tz.parse().unwrap_or(chrono_tz::UTC);
    let hour = DateTime::<Utc>::from_timestamp(now, 0)
        .unwrap_or_default()
        .with_timezone(&tz)
        .hour();
    if start < end {
        start <= hour && hour < end
    } else {
        hour >= start || hour < end
    }
}

/// Whether a record carries every tag of one `anytime_require` list.
fn anytime(head: &Head, wake: &WakeConfig) -> bool {
    wake.anytime_require
        .iter()
        .any(|all| !all.is_empty() && all.iter().all(|t| head.tags.contains(t)))
}

/// How long a wake stays in flight: `in_flight_secs`, capped at `rewake_secs` so the guard can
/// never hold back a rewake. `0` when the guard is off.
pub fn in_flight_limit(wake: &WakeConfig) -> i64 {
    i64::from(wake.in_flight_secs.min(wake.rewake_secs))
}

/// Whether a wake is in flight at `now`: one was delivered, no ack has covered it, and the
/// timeout has not run out.
pub fn in_flight(state: &WakeState, now: i64, wake: &WakeConfig) -> bool {
    let limit = in_flight_limit(wake);
    limit > 0 && state.in_flight_since != 0 && now < state.in_flight_since + limit
}

/// An `ack` up to `seq` arrived, or the read cursor stands at `seq`. It ends the in-flight wake
/// when it reaches the highest seq that wake covered (`waked_max_seq`): the agent has seen what
/// it was told about. A smaller seq leaves the flag, because the wake's mail is still unread.
/// Every tick also calls this with the cursor, so a flag whose ack was lost (overwritten by a
/// tick that was mid-POST, or never sent because nothing new needed acking) still clears.
/// Returns whether it changed.
pub fn acked(state: &mut WakeState, seq: i64) -> bool {
    if state.in_flight_since != 0 && seq >= state.waked_max_seq {
        state.in_flight_since = 0;
        return true;
    }
    false
}

/// Clears a flag whose timeout has run out and counts it. Returns whether it counted one.
/// With the guard off the flag is cleared without counting: nothing ran out.
pub fn expire(state: &mut WakeState, now: i64, wake: &WakeConfig) -> bool {
    if state.in_flight_since == 0 || in_flight(state, now, wake) {
        return false;
    }
    state.in_flight_since = 0;
    if in_flight_limit(wake) == 0 {
        return false;
    }
    state.in_flight_timeouts += 1;
    true
}

/// The pure decision: `heads` are the unread records (past the cursor), oldest first.
pub fn decide(heads: &[Head], state: &WakeState, now: i64, wake: &WakeConfig) -> Decision {
    let wakeable = wakeable(heads, wake);
    if wakeable.is_empty() {
        return Decision::Hold("nothing routed");
    }
    if now < state.next_try {
        return Decision::Hold("backoff after failed POST");
    }
    if in_flight(state, now, wake) {
        return Decision::Hold("wake in flight");
    }
    let fresh: Vec<&&Head> = wakeable.iter().filter(|h| h.seq > state.waked_max_seq).collect();
    if let Some(first) = fresh.iter().map(|h| h.ingested).min() {
        let urgent = fresh.iter().any(|h| anytime(h, wake));
        if now < first + i64::from(wake.batch_secs) {
            return Decision::Hold("batching");
        }
        if state.last_wake != 0 && now < state.last_wake + i64::from(wake.min_interval_secs) {
            return Decision::Hold("min interval");
        }
        if !(urgent || in_hours(now, wake)) {
            return Decision::Hold("quiet hours (queued)");
        }
        return Decision::Wake(Why::New);
    }
    if now - state.last_wake >= i64::from(wake.rewake_secs) {
        if !in_hours(now, wake) {
            return Decision::Hold("quiet hours (rewake queued)");
        }
        return Decision::Wake(Why::Rewake);
    }
    Decision::Hold("already woken for these")
}

/// The POST body: counts and tags only.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WakeBody<'a> {
    pub mailbox: &'a str,
    pub unread: i64,
    pub by_tag: BTreeMap<String, i64>,
    pub routed: usize,
    pub why: Why,
    pub last_seq: i64,
    /// Always `"mailroom"`, so a receiver that also has another waker can tell them apart.
    pub via: &'static str,
}

/// The body for a wake, and the highest wakeable seq it covers (what a 2xx records).
pub fn body<'a>(
    mailbox: &'a str,
    heads: &[Head],
    by_tag: BTreeMap<String, i64>,
    last_seq: i64,
    why: Why,
    wake: &WakeConfig,
) -> (WakeBody<'a>, i64) {
    let wakeable = wakeable(heads, wake);
    let covered = wakeable.iter().map(|h| h.seq).max().unwrap_or(0);
    (
        WakeBody {
            mailbox,
            unread: heads.len() as i64,
            by_tag,
            routed: wakeable.len(),
            why,
            last_seq,
            via: "mailroom",
        },
        covered,
    )
}

/// `sha256=<hex>` of HMAC-SHA256(secret, "{timestamp}.{body}").
pub fn sign(secret: &[u8], timestamp: i64, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes a key of any length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256=");
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Why a reference verifier refused a wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    BadTimestamp,
    Skew,
    BadSignature,
}

/// A reference receiver check: the timestamp must parse and be within [`MAX_SKEW_SECS`] of
/// `now`, and the signature must match in constant time.
pub fn verify(
    secret: &[u8],
    timestamp: &str,
    signature: &str,
    body: &str,
    now: i64,
) -> Result<(), VerifyError> {
    let ts: i64 = timestamp.trim().parse().map_err(|_| VerifyError::BadTimestamp)?;
    if (now - ts).abs() > MAX_SKEW_SECS {
        return Err(VerifyError::Skew);
    }
    let want = sign(secret, ts, body);
    let (a, b) = (want.as_bytes(), signature.trim().as_bytes());
    if a.len() != b.len() || a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) != 0 {
        return Err(VerifyError::BadSignature);
    }
    Ok(())
}

/// An HTTP status as the class recorded in state and `mailbox_info`.
pub fn status_class(status: Option<u16>) -> &'static str {
    match status {
        Some(200..=299) => "2xx",
        Some(300..=399) => "3xx",
        Some(400..=499) => "4xx",
        Some(500..=599) => "5xx",
        Some(_) => "other",
        None => "error",
    }
}

/// Updates `state` after a POST attempt (or a shadow run) for a wake covering up to `covered`.
/// `status` is the HTTP status, `None` when no answer came. Only a 2xx (or shadow) advances
/// the delivery cursor; anything else backs off and keeps it, so delivery is at-least-once.
pub fn record(state: &mut WakeState, status: Option<u16>, shadow: bool, covered: i64, now: i64) {
    if shadow || matches!(status, Some(200..=299)) {
        state.last_wake = now;
        state.last_wake_at = Some(crate::time::iso(now));
        state.waked_max_seq = state.waked_max_seq.max(covered);
        state.in_flight_since = now;
        state.next_try = 0;
        state.failures = 0;
        state.wakes += 1;
        state.last_status = Some(if shadow { "shadow" } else { "2xx" }.to_string());
        return;
    }
    state.failures = state.failures.saturating_add(1);
    // A 4xx other than 408/429 will not fix itself: wait the longest interval before asking again.
    let permanent = matches!(status, Some(400..=499)) && !matches!(status, Some(408 | 429));
    let wait = if permanent {
        BACKOFF_CAP_SECS
    } else {
        let doublings = state.failures.saturating_sub(1).min(16);
        (BACKOFF_START_SECS << doublings).min(BACKOFF_CAP_SECS)
    };
    state.next_try = now + wait;
    state.last_status = Some(status_class(status).to_string());
    state.last_error_at = Some(crate::time::iso(now));
}

/// Worker secret names for an agent: `WAKE_URL_<NAME>`, `WAKE_HMAC_<NAME>` and the optional
/// `WAKE_AUTH_<NAME>`, where `<NAME>` is the agent name upper-cased with `-` as `_`.
pub fn secret_names(agent: &str) -> (String, String, String) {
    let name: String = agent
        .chars()
        .map(|c| if c == '-' { '_' } else { c.to_ascii_uppercase() })
        .collect();
    (
        format!("WAKE_URL_{name}"),
        format!("WAKE_HMAC_{name}"),
        format!("WAKE_AUTH_{name}"),
    )
}
