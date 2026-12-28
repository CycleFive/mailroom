//! The upstream-read abstraction shared by the pollers.

use std::fmt;
use std::future::{poll_fn, Future};
use std::pin::pin;
use std::task;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::record::NewRecord;

/// Who the bot is on the upstream service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub login: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeedError {
    Status {
        status: u16,
        message: String,
    },
    Transport(String),
    Decode(String),
    /// No complete answer within this many seconds.
    Timeout(u64),
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedError::Status { status, message } => write!(f, "upstream status {status}: {message}"),
            FeedError::Transport(m) => write!(f, "transport error: {m}"),
            FeedError::Decode(m) => write!(f, "decode error: {m}"),
            FeedError::Timeout(secs) => write!(f, "timed out: no complete answer within {secs} s"),
        }
    }
}

impl std::error::Error for FeedError {}

impl FeedError {
    /// Whether the refusal is about the caller and not about the path that was read, so
    /// that reading another path now would be refused too: rejected credentials, or a rate limit
    /// (which GitHub reports as 429 or as 403 with a message that says so).
    pub fn is_blanket(&self) -> bool {
        match self {
            FeedError::Status {
                status: 401 | 429, ..
            } => true,
            FeedError::Status { status: 403, message } => message.to_lowercase().contains("rate limit"),
            _ => false,
        }
    }
}

/// `read`, or `FeedError::Timeout(secs)` when `deadline` ends first. The caller supplies the
/// timer, since only the Worker has a clock; `secs` is what the error says.
pub async fn within<T>(
    read: impl Future<Output = Result<T, FeedError>>,
    deadline: impl Future<Output = ()>,
    secs: u64,
) -> Result<T, FeedError> {
    let mut read = pin!(read);
    let mut deadline = pin!(deadline);
    poll_fn(|cx| {
        if let task::Poll::Ready(result) = read.as_mut().poll(cx) {
            return task::Poll::Ready(result);
        }
        deadline.as_mut().poll(cx).map(|()| Err(FeedError::Timeout(secs)))
    })
    .await
}

#[allow(async_fn_in_trait)]
pub trait FeedClient {
    /// GET an upstream API path (e.g. "/channels/1/messages"); returns the response body text.
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String, FeedError>;
}

/// GETs `path` and deserializes the body; a body that is not valid JSON for `T` is a
/// `FeedError::Decode` naming the path.
pub async fn get_json<T: DeserializeOwned>(
    feed: &impl FeedClient,
    path: &str,
    query: &[(&str, &str)],
) -> Result<T, FeedError> {
    let body = feed.get(path, query).await?;
    serde_json::from_str(&body).map_err(|e| FeedError::Decode(format!("{path}: {e}")))
}

/// The result of one poll: records to append and the state to persist (only on `Ok`).
pub struct Poll<S> {
    pub records: Vec<NewRecord>,
    pub state: S,
    /// Set when part of the target could not be read. What was read is stored all the same.
    pub problem: Option<Problem>,
}

/// What went wrong in a poll that still has something to store.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    /// Becomes the target's error.
    pub message: String,
    /// The poll was refused part-way, so it does not count as a success of the target.
    pub stopped: bool,
}

#[derive(Debug)]
pub struct PollError(pub String);

impl fmt::Display for PollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PollError {}

impl From<FeedError> for PollError {
    fn from(e: FeedError) -> Self {
        PollError(e.to_string())
    }
}
