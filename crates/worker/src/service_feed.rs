//! `FeedClient` over a service binding to a broker's `Feed` entrypoint.

use std::time::Duration;

use mailroom_logic::feed::{within, FeedClient, FeedError, Identity};
use mailroom_logic::record::truncate;
use serde::Deserialize;
use worker::web_sys;
use worker::{AbortController, Delay, Fetcher, Request};

/// GitHub ends any request of its own after 10 s, and a broker may first have to fetch a
/// token or repeat a refused request.
pub(crate) const READ_TIMEOUT_SECS: u64 = 20;

pub struct ServiceFeed {
    pub fetcher: Fetcher,
    /// The deadline of each read, from sending the request to the last byte of the answer.
    pub timeout_secs: u64,
}

#[derive(Deserialize)]
struct ErrorBody {
    error: Option<String>,
}

/// The `error` text of a Feed error body, if the body is one.
pub(crate) fn error_message(body: &str) -> Option<String> {
    serde_json::from_str::<ErrorBody>(body).ok().and_then(|b| b.error)
}

/// Percent-encodes every byte outside the unreserved set.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Sends one request to a broker and reads the whole answer (status and body) within
/// `timeout_secs`. A request that runs out of time is aborted, so it is not left open.
pub(crate) async fn exchange(
    fetcher: &Fetcher,
    url: &str,
    init: web_sys::RequestInit,
    timeout_secs: u64,
) -> Result<(u16, String), FeedError> {
    let transport = |e: worker::Error| FeedError::Transport(e.to_string());
    let abort = AbortController::default();
    init.set_signal(Some(&abort.signal()));
    let request = web_sys::Request::new_with_str_and_init(url, &init).map_err(|e| transport(e.into()))?;
    let answer = async {
        let mut response = fetcher
            .fetch_request(Request::from(request))
            .await
            .map_err(transport)?;
        let body = response.text().await.map_err(transport)?;
        Ok((response.status_code(), body))
    };
    let deadline = Delay::from(Duration::from_secs(timeout_secs));
    let result = within(answer, deadline, timeout_secs).await;
    if matches!(result, Err(FeedError::Timeout(_))) {
        abort.abort();
    }
    result
}

impl ServiceFeed {
    async fn read(&self, url: &str) -> Result<String, FeedError> {
        let (status, body) =
            exchange(&self.fetcher, url, web_sys::RequestInit::new(), self.timeout_secs).await?;
        if status >= 400 {
            let message = error_message(&body).unwrap_or_else(|| truncate(&body, 200, ""));
            return Err(FeedError::Status { status, message });
        }
        Ok(body)
    }

    pub async fn identity(&self) -> Result<Identity, FeedError> {
        let body = self.read("https://feed/identity").await?;
        serde_json::from_str(&body).map_err(|e| FeedError::Decode(format!("/identity: {e}")))
    }
}

impl FeedClient for ServiceFeed {
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String, FeedError> {
        let mut url = format!("https://feed/api{path}");
        for (i, (key, value)) in query.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(&format!("{}={}", encode(key), encode(value)));
        }
        self.read(&url).await
    }
}
