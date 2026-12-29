//! Who counts as one agent, across platforms and accounts.
//!
//! Each source already learns the broker's own identity (`GET /identity`). An agent may
//! also act as other GitHub or Discord accounts; those are listed on the agent and
//! resolved here together with the broker identity, so routing and `skip_self` treat
//! any of them as the same agent.
//!
//! The GitHub broker's `id` is the GitHub App ID, not the bot's user ID, so GitHub
//! takes only the broker login. The Discord broker's `id` is the bot user ID, so
//! Discord takes only that ID. Configured extra IDs and logins are added on both
//! platforms. Matching prefers a listed user ID and falls back to a listed login.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::feed::Identity;

/// Extra accounts of an agent, beyond each source's broker identity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Identities {
    #[serde(default)]
    pub github: PlatformIdentities,
    #[serde(default)]
    pub discord: PlatformIdentities,
}

/// IDs and logins of one platform that belong to the agent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlatformIdentities {
    /// Platform user IDs (GitHub numeric IDs or Discord snowflakes), as strings.
    #[serde(default)]
    pub ids: Vec<String>,
    /// GitHub logins (`name` or `name[bot]`) or Discord usernames.
    #[serde(default)]
    pub logins: Vec<String>,
}

/// The resolved accounts of one agent on one platform: the broker identity plus extras.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selves {
    ids: BTreeSet<String>,
    /// Lowercased, so GitHub logins match in any case.
    logins: BTreeSet<String>,
}

impl Selves {
    /// GitHub accounts: the broker bot login, plus `extra.github`.
    /// The broker `id` is the App ID and is not a user ID.
    pub fn github(me: &Identity, extra: &Identities) -> Self {
        let mut selves = Self::default();
        selves.add_login(&me.login);
        selves.add_extra(&extra.github);
        selves
    }

    /// Discord accounts: the broker bot user ID, plus `extra.discord`.
    /// The broker username is not used: master matched Discord by ID only.
    pub fn discord(me: &Identity, extra: &Identities) -> Self {
        let mut selves = Self::default();
        selves.add_id(&me.id);
        selves.add_extra(&extra.discord);
        selves
    }

    fn add_extra(&mut self, extra: &PlatformIdentities) {
        for id in &extra.ids {
            self.add_id(id);
        }
        for login in &extra.logins {
            self.add_login(login);
        }
    }

    fn add_id(&mut self, id: &str) {
        if !id.is_empty() {
            self.ids.insert(id.to_string());
        }
    }

    fn add_login(&mut self, login: &str) {
        if !login.is_empty() {
            self.logins.insert(login.to_ascii_lowercase());
        }
    }

    /// Whether this platform user is the agent. An ID match wins; a login match covers
    /// fixtures and events that omit the ID.
    pub fn is_user(&self, id: &str, login: &str) -> bool {
        (!id.is_empty() && self.ids.contains(id))
            || (!login.is_empty() && self.logins.contains(&login.to_ascii_lowercase()))
    }

    /// `@login` needles that address the agent on GitHub, including the slug of a `[bot]` login.
    pub fn github_mentions(&self) -> Vec<String> {
        let mut needles = Vec::new();
        for login in &self.logins {
            needles.push(format!("@{login}"));
            if let Some(slug) = login.strip_suffix("[bot]") {
                if !slug.is_empty() {
                    needles.push(format!("@{slug}"));
                }
            }
        }
        needles.sort();
        needles.dedup();
        needles
    }
}

/// A GitHub user ID: 1-20 ASCII digits.
pub fn is_github_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// A Discord snowflake: 5-25 ASCII digits, as elsewhere in the config.
pub fn is_discord_id(id: &str) -> bool {
    (5..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// A GitHub login, optionally an app's bot user: `name` or `name[bot]`.
pub fn is_github_login(login: &str) -> bool {
    let name = login.strip_suffix("[bot]").unwrap_or(login);
    (1..=39).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A Discord username: 2-32 characters of `A-Z`, `a-z`, `0-9`, `_`, `.`.
pub fn is_discord_login(login: &str) -> bool {
    (2..=32).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
}
