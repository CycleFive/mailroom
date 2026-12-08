//! The opt-in wake webhook, run at the end of every tick of an agent's Mailbox.
//!
//! The URL and the HMAC secret are Worker secrets (`WAKE_URL_<AGENT>`, `WAKE_HMAC_<AGENT>`,
//! optionally `WAKE_AUTH_<AGENT>`). They are read here and used only to build the request:
//! nothing in this file logs, stores or returns them, and errors that could carry the URL
//! are reduced to a status class.

use std::time::Duration;

use futures_util::future::{select, Either};
use mailroom_logic::config::WakeConfig;
use mailroom_logic::mcp::WakeInfo;
use mailroom_logic::time::iso;
use mailroom_logic::wake::{self, Decision, WakeState, SIGNATURE_HEADER, TIMESTAMP_HEADER};
use serde::Serialize;
use worker::wasm_bindgen::JsValue;
use worker::*;

use crate::store;

const STATE_KEY: &str = "wake";
const POST_TIMEOUT_SECS: u64 = 15;

/// The webhook's secrets, when both required ones are bound.
struct Hook {
    url: String,
    hmac: String,
    auth: Option<String>,
}

fn secret(env: &Env, name: &str) -> Option<String> {
    env.secret(name)
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

fn hook(env: &Env, agent: &str) -> Option<Hook> {
    let (url, hmac, auth) = wake::secret_names(agent);
    Some(Hook {
        url: secret(env, &url)?,
        hmac: secret(env, &hmac)?,
        auth: secret(env, &auth),
    })
}

#[derive(Serialize)]
struct WakeLog<'a> {
    event: &'static str,
    agent: &'a str,
    reason: &'a str,
    posted: bool,
    shadow: bool,
    status: Option<&'a str>,
    ms: u64,
}

fn log_line<T: Serialize>(line: &T) {
    if let Ok(text) = serde_json::to_string(line) {
        console_log!("{text}");
    }
}

/// POSTs `body`; the HTTP status, or `None` when no answer came in time. Never surfaces the URL.
async fn post(hook: &Hook, body: &str, now: i64) -> Option<u16> {
    let headers = Headers::new();
    headers.set("content-type", "application/json").ok()?;
    headers.set(TIMESTAMP_HEADER, &now.to_string()).ok()?;
    headers
        .set(SIGNATURE_HEADER, &wake::sign(hook.hmac.as_bytes(), now, body))
        .ok()?;
    if let Some(auth) = &hook.auth {
        headers.set("authorization", &format!("Bearer {auth}")).ok()?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(body)));
    let request = Request::new_with_init(&hook.url, &init).ok()?;
    let fetch = Fetch::Request(request);
    let send = Box::pin(fetch.send());
    let timeout = Box::pin(Delay::from(Duration::from_secs(POST_TIMEOUT_SECS)));
    let status = match select(send, timeout).await {
        Either::Left((Ok(response), _)) => Some(response.status_code()),
        _ => None,
    };
    status
}

/// Decides, POSTs when due, and records the outcome. A failed or skipped POST changes
/// nothing but the wake state: the inbox and the read cursor are never touched.
pub async fn step(env: &Env, sql: &SqlStorage, agent: &str, config: &WakeConfig, now: i64) -> Result<()> {
    let mut state: WakeState = store::get_json(sql, STATE_KEY)?.unwrap_or_default();
    // The read cursor is the truth: if it already covers what the last wake announced, the
    // wake is handled even when its ack never cleared the flag (an ack that landed while this
    // tick was posting, or a run that found nothing new to ack).
    wake::acked(&mut state, store::cursor(sql)?);
    // A guard that ran out without an ack: the run died or never acked. Count it and carry on.
    wake::expire(&mut state, now, config);
    let previous_reason = state.last_reason.clone();
    let hook = hook(env, agent);
    let heads = store::unread_heads(sql)?;
    let decision = if hook.is_none() && !config.shadow {
        Decision::Hold("webhook secrets not bound")
    } else {
        wake::decide(&heads, &state, now, config)
    };
    state.last_check = Some(iso(now));
    state.last_reason = Some(decision.reason().to_string());

    let mut posted = false;
    let started = Date::now().as_millis();
    if let Decision::Wake(why) = decision {
        let (body, covered) = wake::body(
            agent,
            &heads,
            store::unread_by_tag(sql)?,
            store::last_seq(sql)?,
            why,
            config,
        );
        let text = serde_json::to_string(&body).map_err(|e| Error::RustError(e.to_string()))?;
        let status = match (&hook, config.shadow) {
            (Some(hook), false) => {
                posted = true;
                post(hook, &text, now).await
            }
            _ => None,
        };
        wake::record(&mut state, status, config.shadow, covered, now);
    }
    store::put_json(sql, STATE_KEY, &state)?;

    if posted
        || config.shadow && matches!(decision, Decision::Wake(_))
        || previous_reason != state.last_reason
    {
        log_line(&WakeLog {
            event: "wake",
            agent,
            reason: decision.reason(),
            posted,
            shadow: config.shadow,
            status: matches!(decision, Decision::Wake(_))
                .then_some(state.last_status.as_deref())
                .flatten(),
            ms: Date::now().as_millis().saturating_sub(started),
        });
    }
    Ok(())
}

/// An `ack` up to `seq` reached the mailbox: ends the in-flight wake when it covers what that
/// wake announced. Best effort by design: the ack itself has already moved the cursor, and
/// a flag that is not cleared here still ends by its timeout.
pub fn acked(sql: &SqlStorage, seq: i64) {
    let result = (|| -> Result<()> {
        let Some(mut state) = store::get_json::<WakeState>(sql, STATE_KEY)? else {
            return Ok(());
        };
        if wake::acked(&mut state, seq) {
            store::put_json(sql, STATE_KEY, &state)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        console_error!("wake ack: {e}");
    }
}

/// The operator's view of the webhook for `mailbox_info`; never the URL or a secret.
pub fn info(env: &Env, sql: &SqlStorage, agent: &str, config: &WakeConfig, now: i64) -> Result<WakeInfo> {
    let state: WakeState = store::get_json(sql, STATE_KEY)?.unwrap_or_default();
    let in_flight_since = wake::in_flight(&state, now, config).then(|| iso(state.in_flight_since));
    Ok(WakeInfo {
        configured: hook(env, agent).is_some(),
        shadow: config.shadow,
        last_check: state.last_check,
        last_reason: state.last_reason,
        last_wake: state.last_wake_at,
        last_status: state.last_status,
        waked_max_seq: state.waked_max_seq,
        failures: state.failures,
        next_try: (state.next_try != 0).then(|| iso(state.next_try)),
        wakes: state.wakes,
        in_flight_since,
        in_flight_timeouts: state.in_flight_timeouts,
    })
}
