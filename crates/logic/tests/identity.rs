use mailroom_logic::feed::Identity;
use mailroom_logic::identity::{Identities, Selves};

fn me() -> Identity {
    Identity {
        id: "9".into(),
        login: "cycle-five-nyx[bot]".into(),
        name: "Nyx".into(),
    }
}

fn extra() -> Identities {
    serde_json::from_str(
        r#"{
          "github": { "ids": ["351039827"], "logins": ["cycle-five-agent"] },
          "discord": { "ids": ["111111111111111111"], "logins": ["nyx.agent"] }
        }"#,
    )
    .unwrap()
}

#[test]
fn github_matches_the_broker_bot_and_every_listed_account() {
    let selves = Selves::github(&me(), &extra());
    assert!(selves.is_user("", "cycle-five-nyx[bot]"));
    assert!(selves.is_user("", "Cycle-Five-Nyx[bot]"));
    assert!(selves.is_user("351039827", "someone-else"));
    assert!(selves.is_user("", "cycle-five-agent"));
    assert!(selves.is_user("351039827", ""));
    assert!(!selves.is_user("1", "alice"));
    assert!(!selves.is_user("", "cycle-five-muse[bot]"));
}

#[test]
fn github_broker_id_is_the_app_id_not_a_user_id() {
    // `/identity` on the GitHub broker returns GET /app's id, which is not the bot user.
    let selves = Selves::github(&me(), &Identities::default());
    assert!(!selves.is_user("9", "alice"));
    assert!(selves.is_user("9", "cycle-five-nyx[bot]"));
    assert!(selves.is_user("", "cycle-five-nyx[bot]"));
}

#[test]
fn discord_matches_the_broker_bot_and_every_listed_account() {
    let me = Identity {
        id: "42".into(),
        login: "bot".into(),
        name: "Bot".into(),
    };
    let selves = Selves::discord(&me, &extra());
    assert!(selves.is_user("42", "bot"));
    assert!(selves.is_user("111111111111111111", "other"));
    assert!(selves.is_user("", "Nyx.Agent"));
    assert!(!selves.is_user("1", "alice"));
}

#[test]
fn discord_broker_username_is_not_the_agent() {
    let me = Identity {
        id: "42".into(),
        login: "bot".into(),
        name: "Bot".into(),
    };
    let selves = Selves::discord(&me, &Identities::default());
    assert!(selves.is_user("42", "other"));
    assert!(!selves.is_user("99", "bot"));
    assert!(!selves.is_user("99", "Bot"));
}

#[test]
fn github_mentions_include_bot_slugs_and_extra_logins() {
    let selves = Selves::github(&me(), &extra());
    let mentions = selves.github_mentions();
    assert!(mentions.contains(&"@cycle-five-nyx[bot]".into()));
    assert!(mentions.contains(&"@cycle-five-nyx".into()));
    assert!(mentions.contains(&"@cycle-five-agent".into()));
}
