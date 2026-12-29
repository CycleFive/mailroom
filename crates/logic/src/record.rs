//! Inbox record types.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Src {
    Discord,
    Github,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Message,
    Reaction,
    Gap,
    Issue,
    Pr,
    IssueComment,
    ReviewComment,
    Review,
    Event,
    /// A failed workflow run on the default branch or on a pull request the agent authored.
    Ci,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NewRecord {
    pub src: Src,
    pub kind: Kind,
    pub id: String,
    pub ts: String,
    pub actor: String,
    /// Platform user ID of the actor: a Discord snowflake or a GitHub numeric ID, as a string.
    /// Empty when the upstream item names nobody (a gap, a release note, a failed read).
    #[serde(default)]
    pub actor_id: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub title: String,
    pub body: String,
    pub url: String,
    pub tags: Vec<String>,
    /// The text was written by someone who is not trusted, so no tag may address the agent
    /// with it. Only read while filtering: it is neither stored nor shown.
    #[serde(skip)]
    pub untrusted_author: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Record {
    pub seq: i64,
    pub ts_ingest: String,
    #[serde(flatten)]
    pub new: NewRecord,
}

/// Stands in for the tags that address the agent (see [`addresses`]) on text whose author is
/// not trusted. The record is kept, but it does not call for attention.
pub const UNTRUSTED_AUTHOR: &str = "untrusted-author";

/// Whether `tag` tells the agent that a record is for it: any `routed:` tag, and `mine`.
pub fn addresses(tag: &str) -> bool {
    tag.starts_with("routed:") || tag == "mine"
}

/// At most `max` chars; when cut, `suffix` is appended after the cut.
pub fn truncate(text: &str, max: usize, suffix: &str) -> String {
    match text.char_indices().nth(max) {
        None => text.to_string(),
        Some((byte, _)) => format!("{}{}", &text[..byte], suffix),
    }
}
