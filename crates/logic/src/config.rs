//! Validated mailroom configuration (the `MAILROOM` var).

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::identity::{
    is_discord_id, is_discord_login, is_github_id, is_github_login, Identities, PlatformIdentities,
};
use crate::record::{Kind, Src};

const MIN_EVERY_SECS: u32 = 60;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_retain_days")]
    pub retain_days: u32,
    pub agents: BTreeMap<String, AgentConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// The service binding of the Discord broker that signs this agent's users in.
    pub signin: String,
    pub sources: Vec<SourceConfig>,
    /// Other GitHub and Discord accounts that count as this agent, besides each source's
    /// broker identity. Used for `skip_self`, `mine`, mentions, replies, assignment and review.
    #[serde(default)]
    pub identities: Identities,
    /// Opt-in wake webhook. Absent, or present with its Worker secrets unbound: no pushes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<WakeConfig>,
}

/// When to POST a wake for this agent. The URL and secrets are Worker secrets, never here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WakeConfig {
    /// Unread records carrying any of these tags are wakeable.
    pub tags: Vec<String>,
    /// Wait this long after the earliest new wakeable record, so a burst becomes one POST.
    #[serde(default = "default_batch_secs")]
    pub batch_secs: u32,
    /// After a delivered wake, hold further new mail this long (held, not dropped).
    #[serde(default = "default_min_interval_secs")]
    pub min_interval_secs: u32,
    /// Wake again when the covered mail is still unacknowledged this long after the last wake.
    #[serde(default = "default_rewake_secs")]
    pub rewake_secs: u32,
    /// Allowed hours in `tz`: `start <= hour < end` (wrapping past midnight). Equal values: all hours.
    #[serde(default)]
    pub allowed_start_hour: u32,
    #[serde(default)]
    pub allowed_end_hour: u32,
    /// IANA time zone for the allowed hours.
    #[serde(default = "default_tz")]
    pub tz: String,
    /// A new record carrying every tag of one list wakes outside the allowed hours.
    #[serde(default)]
    pub anytime_require: Vec<Vec<String>>,
    /// After a delivered wake, ring no more until an `ack` covers what it announced, or until
    /// this long has passed, whichever comes first. A run that is still reading picks new mail up
    /// itself; the timeout is for a run that died. Never longer than `rewake_secs`. `0` turns
    /// the guard off.
    #[serde(default = "default_in_flight_secs")]
    pub in_flight_secs: u32,
    /// Decide and record as usual, log the decision, but never POST.
    #[serde(default)]
    pub shadow: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceConfig {
    Discord(DiscordSource),
    Github(GithubSource),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscordSource {
    pub broker: String,
    #[serde(default = "default_discord_every")]
    pub every_secs: u32,
    pub channels: Vec<String>,
    #[serde(default = "default_true")]
    pub reactions: bool,
    #[serde(default = "default_true")]
    pub skip_self: bool,
    #[serde(default)]
    pub keep: Keep,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubSource {
    pub broker: String,
    #[serde(default = "default_github_every")]
    pub every_secs: u32,
    #[serde(default)]
    pub repos: Vec<String>,
    /// Also search a whole organisation for items labelled `assigned:<tag>` / `review:<tag>`.
    #[serde(default)]
    pub labels: Option<LabelRouting>,
    #[serde(default)]
    pub review_label: Option<String>,
    #[serde(default = "default_true")]
    pub skip_self: bool,
    #[serde(default)]
    pub keep: Keep,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LabelRouting {
    /// The GitHub organisation to search.
    pub org: String,
    /// The tag in `assigned:<tag>` and `review:<tag>`.
    pub tag: String,
    /// Logins whose labels count whatever access GitHub reports for them: the way to let
    /// an app's bot (`name[bot]`), which GitHub gives no role, hand work to this mailbox.
    /// Text by these logins may also address the agent, whatever GitHub reports for its author.
    #[serde(default)]
    pub trusted_labelers: Vec<String>,
}

impl LabelRouting {
    pub fn assigned(&self) -> String {
        format!("assigned:{}", self.tag)
    }

    pub fn review(&self) -> String {
        format!("review:{}", self.tag)
    }

    /// Whether `login` is on the list, whole and in any case.
    pub fn trusts(&self, login: &str) -> bool {
        self.trusted_labelers
            .iter()
            .any(|t| t.eq_ignore_ascii_case(login))
    }
}

/// What a GitHub target key of a source names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GithubTarget<'a> {
    /// "owner/name", polled by `poll_repo`.
    Repo(&'a str),
    /// The labels block, polled by `poll_claims`.
    Labels(&'a LabelRouting),
}

impl GithubSource {
    /// What `key` names in this source, or `None` when it is none of its targets.
    pub fn target(&self, key: &str) -> Option<GithubTarget<'_>> {
        if let Some(l) = &self.labels {
            if Some(key) == self.labels_key().as_deref() {
                return Some(GithubTarget::Labels(l));
            }
        }
        self.repos
            .iter()
            .find(|r| key == format!("github:{}:{r}", self.broker))
            .map(|r| GithubTarget::Repo(r.as_str()))
    }

    /// "github:<broker>:labels:<org>" when `labels` is set.
    pub fn labels_key(&self) -> Option<String> {
        self.labels
            .as_ref()
            .map(|l| format!("github:{}:labels:{}", self.broker, l.org))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    #[default]
    All,
    Tagged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub when: When,
    pub then: Then,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct When {
    pub kind: Vec<Kind>,
    pub actor: Vec<String>,
    pub actor_not: Vec<String>,
    /// Platform user IDs. Matches `record.actor_id` exactly.
    pub actor_id: Vec<String>,
    pub actor_id_not: Vec<String>,
    #[serde(rename = "ref")]
    pub reference: Vec<String>,
    pub tag: Vec<String>,
    pub body_contains: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Then {
    Drop,
    Tag(String),
}

fn default_retain_days() -> u32 {
    30
}
fn default_discord_every() -> u32 {
    120
}
fn default_github_every() -> u32 {
    300
}
fn default_true() -> bool {
    true
}
fn default_batch_secs() -> u32 {
    90
}
fn default_min_interval_secs() -> u32 {
    600
}
fn default_rewake_secs() -> u32 {
    7200
}
fn default_in_flight_secs() -> u32 {
    2700
}
fn default_tz() -> String {
    "UTC".into()
}

/// A configuration problem; `Display` prints the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// Deserializes, then validates.
    pub fn parse(json: &str) -> Result<Config, ConfigError> {
        let config: Config =
            serde_json::from_str(json).map_err(|e| ConfigError(format!("invalid config: {e}")))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.agents.is_empty() {
            return Err(ConfigError("agents: must not be empty".into()));
        }
        for (name, agent) in &self.agents {
            let valid_name = (1..=32).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !valid_name {
                return Err(ConfigError(format!(
                    "agent {name:?}: name must be 1-32 chars of a-z, 0-9, '-'"
                )));
            }
            if !is_binding_name(&agent.signin) {
                return Err(ConfigError(format!(
                    "agent {name:?}: signin: {:?} must be non-empty and only A-Z, 0-9, '_'",
                    agent.signin
                )));
            }
            validate_identities(name, &agent.identities)?;
            if let Some(wake) = &agent.wake {
                validate_wake(name, wake)?;
            }
            let mut keys = BTreeSet::new();
            for (i, source) in agent.sources.iter().enumerate() {
                validate_source(name, i, source)?;
                for key in source.target_keys() {
                    if !keys.insert(key.clone()) {
                        return Err(ConfigError(format!(
                            "agent {name:?} source {i}: duplicate target {key}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// A service binding name: non-empty, only `A-Z`, `0-9`, `_`.
fn is_binding_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn validate_identities(agent: &str, identities: &Identities) -> Result<(), ConfigError> {
    validate_platform(agent, "github", &identities.github, is_github_id, is_github_login)?;
    validate_platform(
        agent,
        "discord",
        &identities.discord,
        is_discord_id,
        is_discord_login,
    )?;
    Ok(())
}

fn validate_platform(
    agent: &str,
    platform: &str,
    ids: &PlatformIdentities,
    id_ok: fn(&str) -> bool,
    login_ok: fn(&str) -> bool,
) -> Result<(), ConfigError> {
    let fail = |field: &str, msg: String| {
        Err(ConfigError(format!(
            "agent {agent:?}: identities.{platform}.{field}: {msg}"
        )))
    };
    let mut seen_ids = BTreeSet::new();
    for id in &ids.ids {
        if !id_ok(id) {
            return fail("ids", format!("{id:?} is not a valid {platform} user ID"));
        }
        if !seen_ids.insert(id) {
            return fail("ids", format!("duplicate {id:?}"));
        }
    }
    let mut seen_logins = BTreeSet::new();
    for login in &ids.logins {
        if !login_ok(login) {
            return fail("logins", format!("{login:?} is not a valid {platform} login"));
        }
        if !seen_logins.insert(login.to_ascii_lowercase()) {
            return fail("logins", format!("duplicate {login:?}"));
        }
    }
    Ok(())
}

fn validate_wake(agent: &str, wake: &WakeConfig) -> Result<(), ConfigError> {
    let fail = |field: &str, msg: String| Err(ConfigError(format!("agent {agent:?}: wake.{field}: {msg}")));
    if wake.tags.is_empty() {
        return fail("tags", "must not be empty".into());
    }
    if wake.tags.iter().any(String::is_empty) {
        return fail("tags", "a tag must not be empty".into());
    }
    if wake.min_interval_secs < MIN_EVERY_SECS {
        return fail(
            "min_interval_secs",
            format!(
                "{} is below the minimum of {MIN_EVERY_SECS}",
                wake.min_interval_secs
            ),
        );
    }
    if wake.in_flight_secs != 0 && wake.in_flight_secs < MIN_EVERY_SECS {
        return fail(
            "in_flight_secs",
            format!(
                "{} is below the minimum of {MIN_EVERY_SECS} (0 turns the guard off)",
                wake.in_flight_secs
            ),
        );
    }
    if wake.rewake_secs < MIN_EVERY_SECS {
        return fail(
            "rewake_secs",
            format!("{} is below the minimum of {MIN_EVERY_SECS}", wake.rewake_secs),
        );
    }
    for (field, hour) in [
        ("allowed_start_hour", wake.allowed_start_hour),
        ("allowed_end_hour", wake.allowed_end_hour),
    ] {
        if hour > 23 {
            return fail(field, format!("{hour} must be 0-23"));
        }
    }
    if wake.tz.parse::<chrono_tz::Tz>().is_err() {
        return fail("tz", format!("{:?} is not an IANA time zone", wake.tz));
    }
    if wake
        .anytime_require
        .iter()
        .any(|all| all.is_empty() || all.iter().any(String::is_empty))
    {
        return fail(
            "anytime_require",
            "each list must hold one or more non-empty tags".into(),
        );
    }
    Ok(())
}

fn validate_source(agent: &str, index: usize, source: &SourceConfig) -> Result<(), ConfigError> {
    let at = format!("agent {agent:?} source {index}");
    let fail = |field: &str, msg: String| Err(ConfigError(format!("{at}: {field}: {msg}")));

    let broker = source.broker();
    if !is_binding_name(broker) {
        return fail(
            "broker",
            format!("{broker:?} must be non-empty and only A-Z, 0-9, '_'"),
        );
    }
    if source.every_secs() < MIN_EVERY_SECS {
        return fail(
            "every_secs",
            format!("{} is below the minimum of {MIN_EVERY_SECS}", source.every_secs()),
        );
    }

    let mut seen = BTreeSet::new();
    match source {
        SourceConfig::Discord(d) => {
            if d.channels.is_empty() {
                return fail("channels", "must not be empty".into());
            }
            for c in &d.channels {
                if !(5..=25).contains(&c.len()) || !c.bytes().all(|b| b.is_ascii_digit()) {
                    return fail("channels", format!("{c:?} must be 5-25 ASCII digits"));
                }
                if !seen.insert(c) {
                    return fail("channels", format!("duplicate {c:?}"));
                }
            }
        }
        SourceConfig::Github(g) => {
            if g.repos.is_empty() && g.labels.is_none() {
                return fail("repos", "must not be empty unless labels is set".into());
            }
            if let Some(l) = &g.labels {
                let org_ok = (1..=39).contains(&l.org.len())
                    && l.org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                if !org_ok {
                    return fail(
                        "labels.org",
                        format!("{:?} must be 1-39 chars of A-Z, a-z, 0-9, '-'", l.org),
                    );
                }
                let tag_ok = (1..=32).contains(&l.tag.len())
                    && l.tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                if !tag_ok {
                    return fail(
                        "labels.tag",
                        format!("{:?} must be 1-32 chars of a-z, 0-9, '-'", l.tag),
                    );
                }
                let mut listed = BTreeSet::new();
                for login in &l.trusted_labelers {
                    // A GitHub login, optionally an app's bot user: "name" or "name[bot]".
                    let name = login.strip_suffix("[bot]").unwrap_or(login);
                    let login_ok = (1..=39).contains(&name.len())
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                    if !login_ok {
                        return fail(
                            "labels.trusted_labelers",
                            format!("{login:?} must be a GitHub login, optionally ending in [bot]"),
                        );
                    }
                    if !listed.insert(login.to_ascii_lowercase()) {
                        return fail("labels.trusted_labelers", format!("duplicate {login:?}"));
                    }
                }
            }
            for r in &g.repos {
                let ok = matches!(r.split_once('/'), Some((o, n)) if !o.is_empty() && !n.is_empty() && !n.contains('/'));
                if !ok {
                    return fail("repos", format!("{r:?} must be owner/name"));
                }
                if !seen.insert(r) {
                    return fail("repos", format!("duplicate {r:?}"));
                }
            }
            if g.review_label.as_deref() == Some("") {
                return fail("review_label", "must not be empty".into());
            }
            // The per-repo poll tags `review_label` without asking who applied it.
            if let (Some(rl), Some(l)) = (&g.review_label, &g.labels) {
                if rl.eq_ignore_ascii_case(&l.assigned()) || rl.eq_ignore_ascii_case(&l.review()) {
                    return fail(
                        "review_label",
                        "must not be one of the labels.tag names; labels already route it, with a trust check"
                            .into(),
                    );
                }
            }
        }
    }
    for rule in source.rules() {
        if rule.then == Then::Tag(String::new()) {
            return fail("rules", "tag must not be empty".into());
        }
    }
    Ok(())
}

impl SourceConfig {
    pub fn broker(&self) -> &str {
        match self {
            SourceConfig::Discord(d) => &d.broker,
            SourceConfig::Github(g) => &g.broker,
        }
    }

    pub fn every_secs(&self) -> u32 {
        match self {
            SourceConfig::Discord(d) => d.every_secs,
            SourceConfig::Github(g) => g.every_secs,
        }
    }

    pub fn src(&self) -> Src {
        match self {
            SourceConfig::Discord(_) => Src::Discord,
            SourceConfig::Github(_) => Src::Github,
        }
    }

    pub fn keep(&self) -> Keep {
        match self {
            SourceConfig::Discord(d) => d.keep,
            SourceConfig::Github(g) => g.keep,
        }
    }

    pub fn rules(&self) -> &[Rule] {
        match self {
            SourceConfig::Discord(d) => &d.rules,
            SourceConfig::Github(g) => &g.rules,
        }
    }

    /// "discord:<broker>:<channel>" or "github:<broker>:<owner>/<repo>", in config order;
    /// a GitHub source with `labels` ends with "github:<broker>:labels:<org>".
    pub fn target_keys(&self) -> Vec<String> {
        match self {
            SourceConfig::Discord(d) => d
                .channels
                .iter()
                .map(|c| format!("discord:{}:{c}", d.broker))
                .collect(),
            SourceConfig::Github(g) => g
                .repos
                .iter()
                .map(|r| format!("github:{}:{r}", g.broker))
                .chain(g.labels_key())
                .collect(),
        }
    }
}
