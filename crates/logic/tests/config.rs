use mailroom_logic::config::*;

const GOOD: &str = r#"{
  "retain_days": 30,
  "agents": {
    "claude": {
      "signin": "DISCORD_CLAUDE",
      "sources": [
        { "type": "discord", "broker": "DISCORD_CLAUDE", "every_secs": 120,
          "channels": ["1566796119839875999"],
          "reactions": true, "skip_self": true, "keep": "all",
          "rules": [
            { "when": { "kind": ["reaction"], "actor_not": ["Lothrop"] }, "then": "drop" },
            { "when": { "body_contains": ["kharon"] }, "then": { "tag": "kharon" } }
          ] },
        { "type": "github", "broker": "GITHUB", "every_secs": 300,
          "repos": ["CycleFive/kharon"], "review_label": "review:claude",
          "skip_self": true, "keep": "tagged", "rules": [] }
      ]
    },
    "manus": { "signin": "DISCORD_MANUS", "sources": [
      { "type": "discord", "broker": "DISCORD_MANUS", "channels": ["1566796119839875999"] }
    ] }
  }
}"#;

fn with_source(src: &str) -> String {
    format!(r#"{{"agents":{{"claude":{{"signin":"DISCORD_CLAUDE","sources":[{src}]}}}}}}"#)
}

fn err(json: &str) -> String {
    Config::parse(json).unwrap_err().to_string()
}

#[test]
fn parses_spec_example_with_defaults() {
    let c = Config::parse(GOOD).unwrap();
    assert_eq!(c.retain_days, 30);
    let SourceConfig::Discord(d) = &c.agents["claude"].sources[0] else {
        panic!()
    };
    assert_eq!(
        (d.every_secs, d.reactions, d.skip_self, d.keep),
        (120, true, true, Keep::All)
    );
    assert_eq!(d.rules[0].then, Then::Drop);
    assert_eq!(d.rules[1].then, Then::Tag("kharon".into()));
    assert_eq!(
        c.agents["claude"].sources[0].target_keys(),
        vec!["discord:DISCORD_CLAUDE:1566796119839875999"]
    );
    assert_eq!(
        c.agents["claude"].sources[1].target_keys(),
        vec!["github:GITHUB:CycleFive/kharon"]
    );
}

#[test]
fn minimal_discord_source_gets_defaults() {
    let c = Config::parse(&with_source(
        r#"{"type":"discord","broker":"B","channels":["12345"]}"#,
    ))
    .unwrap();
    assert_eq!(c.retain_days, 30);
    let s = &c.agents["claude"].sources[0];
    let SourceConfig::Discord(d) = s else { panic!() };
    assert_eq!(
        (d.every_secs, d.reactions, d.skip_self, d.keep),
        (120, true, true, Keep::All)
    );
    assert!(d.rules.is_empty());
    assert_eq!(
        (s.broker(), s.every_secs(), s.src(), s.keep()),
        ("B", 120, mailroom_logic::record::Src::Discord, Keep::All)
    );
    assert!(s.rules().is_empty());
}

#[test]
fn minimal_github_source_gets_defaults() {
    let c = Config::parse(&with_source(r#"{"type":"github","broker":"G","repos":["a/b"]}"#)).unwrap();
    assert_eq!(c.agents["claude"].sources[0].every_secs(), 300);
}

#[test]
fn rejects_unknown_field() {
    let e = err(&with_source(
        r#"{"type":"discord","broker":"B","chanels":["12345"]}"#,
    ));
    assert!(e.contains("chanels"), "{e}");
}

#[test]
fn rejects_bad_agent_name() {
    let e = err(r#"{"agents":{"Claude":{"signin":"DISCORD_CLAUDE","sources":[]}}}"#);
    assert!(e.contains("Claude"), "{e}");
}

#[test]
fn rejects_short_interval() {
    let e = err(&with_source(
        r#"{"type":"discord","broker":"B","every_secs":30,"channels":["12345"]}"#,
    ));
    assert!(e.contains("every_secs") && e.contains("claude"), "{e}");
}

#[test]
fn rejects_non_numeric_channel() {
    let e = err(&with_source(
        r#"{"type":"discord","broker":"B","channels":["general"]}"#,
    ));
    assert!(e.contains("general"), "{e}");
}

#[test]
fn rejects_bad_repo() {
    for repo in ["kharon", "a/b/c", "/b", "a/"] {
        let e = err(&with_source(&format!(
            r#"{{"type":"github","broker":"G","repos":["{repo}"]}}"#
        )));
        assert!(e.contains(repo), "{e}");
    }
}

#[test]
fn rejects_duplicate_target() {
    let e = err(&with_source(
        r#"{"type":"discord","broker":"B","channels":["12345","12345"]}"#,
    ));
    assert!(e.contains("12345"), "{e}");
    assert!(Config::parse(&with_source(
        r#"{"type":"github","broker":"G","repos":["a/b","a/b"]}"#
    ))
    .is_err());
}

#[test]
fn rejects_empty_agents() {
    assert!(Config::parse(r#"{"agents":{}}"#).is_err());
}

#[test]
fn rejects_bad_broker_and_empty_tag_and_label() {
    assert!(Config::parse(&with_source(
        r#"{"type":"discord","broker":"bad-name","channels":["12345"]}"#
    ))
    .is_err());
    assert!(Config::parse(&with_source(
        r#"{"type":"discord","broker":"","channels":["12345"]}"#
    ))
    .is_err());
    assert!(Config::parse(&with_source(
        r#"{"type":"discord","broker":"B","channels":["12345"],"rules":[{"when":{},"then":{"tag":""}}]}"#
    ))
    .is_err());
    assert!(Config::parse(&with_source(
        r#"{"type":"github","broker":"G","repos":["a/b"],"review_label":""}"#
    ))
    .is_err());
}

#[test]
fn then_serializes_as_spec() {
    assert_eq!(serde_json::to_string(&Then::Drop).unwrap(), r#""drop""#);
    assert_eq!(
        serde_json::to_string(&Then::Tag("x".into())).unwrap(),
        r#"{"tag":"x"}"#
    );
}

#[test]
fn parses_signin() {
    let c = Config::parse(GOOD).unwrap();
    assert_eq!(c.agents["claude"].signin, "DISCORD_CLAUDE");
    assert_eq!(c.agents["manus"].signin, "DISCORD_MANUS");
}

#[test]
fn rejects_missing_signin() {
    let e =
        err(r#"{"agents":{"claude":{"sources":[{"type":"discord","broker":"B","channels":["12345"]}]}}}"#);
    assert!(e.contains("signin"), "{e}");
}

#[test]
fn rejects_bad_signin() {
    for signin in ["", "discord-claude"] {
        let e = err(&format!(
            r#"{{"agents":{{"claude":{{"signin":"{signin}","sources":[{{"type":"discord","broker":"B","channels":["12345"]}}]}}}}}}"#
        ));
        assert!(e.contains("claude") && e.contains("signin"), "{e}");
    }
}

fn github(extra: &str) -> String {
    with_source(&format!(r#"{{"type":"github","broker":"G",{extra}}}"#))
}

fn github_source(c: &Config) -> &GithubSource {
    let SourceConfig::Github(g) = &c.agents["claude"].sources[0] else {
        panic!()
    };
    g
}

#[test]
fn labels_block_parses_and_names_its_labels() {
    let c = Config::parse(&github(
        r#""repos":["o/a"],"labels":{"org":"CycleFive","tag":"claude"}"#,
    ))
    .unwrap();
    let l = github_source(&c).labels.as_ref().unwrap();
    assert_eq!(l.assigned(), "assigned:claude");
    assert_eq!(l.review(), "review:claude");
}

#[test]
fn labels_adds_one_target_after_the_repos() {
    let c = Config::parse(&github(
        r#""repos":["o/a","o/b"],"labels":{"org":"CycleFive","tag":"claude"}"#,
    ))
    .unwrap();
    assert_eq!(
        c.agents["claude"].sources[0].target_keys(),
        vec!["github:G:o/a", "github:G:o/b", "github:G:labels:CycleFive"]
    );
    assert_eq!(
        github_source(&c).labels_key().as_deref(),
        Some("github:G:labels:CycleFive")
    );
}

#[test]
fn a_source_with_labels_may_have_no_repos() {
    let c = Config::parse(&github(r#""labels":{"org":"CycleFive","tag":"claude"}"#)).unwrap();
    assert_eq!(
        c.agents["claude"].sources[0].target_keys(),
        vec!["github:G:labels:CycleFive"]
    );
}

#[test]
fn a_github_source_needs_repos_or_labels() {
    assert!(err(&github(r#""repos":[]"#)).contains("repos: must not be empty unless labels is set"));
    assert!(err(&with_source(r#"{"type":"github","broker":"G"}"#))
        .contains("repos: must not be empty unless labels is set"));
}

#[test]
fn labels_org_and_tag_are_checked() {
    for org in ["", "has space"] {
        let e = err(&github(&format!(r#""labels":{{"org":"{org}","tag":"claude"}}"#)));
        assert!(e.contains("labels.org"), "{e}");
    }
    for tag in ["Upper", ""] {
        let e = err(&github(&format!(r#""labels":{{"org":"o","tag":"{tag}"}}"#)));
        assert!(e.contains("labels.tag"), "{e}");
    }
}

#[test]
fn labels_rejects_unknown_keys() {
    assert!(Config::parse(&github(r#""labels":{"org":"o","tag":"t","extra":1}"#)).is_err());
}

#[test]
fn a_source_without_labels_is_unchanged() {
    let c = Config::parse(&github(r#""repos":["o/a"]"#)).unwrap();
    assert_eq!(github_source(&c).labels_key(), None);
    assert_eq!(c.agents["claude"].sources[0].target_keys(), vec!["github:G:o/a"]);
}

#[test]
fn a_review_label_that_is_one_of_the_label_names_is_rejected() {
    for review_label in [
        "review:claude",
        "assigned:claude",
        "Review:Claude",
        "ASSIGNED:CLAUDE",
    ] {
        let e = err(&github(&format!(
            r#""repos":["o/a"],"labels":{{"org":"o","tag":"claude"}},"review_label":"{review_label}""#
        )));
        assert!(
            e.contains("review_label: must not be one of the labels.tag names; labels already route it, with a trust check"),
            "{e}"
        );
    }
    // An unrelated name, or no labels block, is fine.
    assert!(Config::parse(&github(
        r#""repos":["o/a"],"labels":{"org":"o","tag":"claude"},"review_label":"needs-review""#
    ))
    .is_ok());
    assert!(Config::parse(&github(r#""repos":["o/a"],"review_label":"review:claude""#)).is_ok());
}

fn two_sources(a: &str, b: &str) -> String {
    with_source(&format!(
        r#"{{"type":"github","broker":"G",{a}}},{{"type":"github","broker":"G",{b}}}"#
    ))
}

#[test]
fn a_target_key_may_come_from_only_one_source() {
    let e = err(&two_sources(r#""repos":["o/a"]"#, r#""repos":["o/b","o/a"]"#));
    assert!(e.contains("duplicate target github:G:o/a"), "{e}");
    let e = err(&two_sources(
        r#""labels":{"org":"o","tag":"claude"}"#,
        r#""labels":{"org":"o","tag":"other"}"#,
    ));
    assert!(e.contains("duplicate target github:G:labels:o"), "{e}");
    // The same repository under another broker, or another organisation, is another target.
    assert!(Config::parse(&with_source(
        r#"{"type":"github","broker":"G","repos":["o/a"]},{"type":"github","broker":"H","repos":["o/a"]}"#
    ))
    .is_ok());
    assert!(Config::parse(&two_sources(
        r#""labels":{"org":"o","tag":"claude"}"#,
        r#""labels":{"org":"p","tag":"claude"}"#
    ))
    .is_ok());
}

#[test]
fn target_finds_what_a_key_names() {
    let c = Config::parse(&github(
        r#""repos":["o/a","o/b"],"labels":{"org":"CycleFive","tag":"claude"}"#,
    ))
    .unwrap();
    let g = github_source(&c);
    assert_eq!(g.target("github:G:o/b"), Some(GithubTarget::Repo("o/b")));
    let Some(GithubTarget::Labels(l)) = g.target("github:G:labels:CycleFive") else {
        panic!()
    };
    assert_eq!(l.tag, "claude");
    assert_eq!(g.target("github:G:o/c"), None);
    assert_eq!(g.target("github:H:o/a"), None);
    assert_eq!(g.target("discord:G:o/a"), None);
}

#[test]
fn target_works_for_a_source_without_repos() {
    let c = Config::parse(&github(
        r#""repos":[],"labels":{"org":"CycleFive","tag":"claude"}"#,
    ))
    .unwrap();
    let g = github_source(&c);
    assert!(matches!(
        g.target("github:G:labels:CycleFive"),
        Some(GithubTarget::Labels(_))
    ));
    assert_eq!(g.target("github:G:o/a"), None);
}

#[test]
fn trusted_labelers_default_to_none() {
    let c = Config::parse(&github(r#""labels":{"org":"o","tag":"t"}"#)).unwrap();
    let l = github_source(&c).labels.clone().unwrap();
    assert!(l.trusted_labelers.is_empty());
    assert!(!l.trusts("cycle-five-muse[bot]"));
}

#[test]
fn trusted_labelers_match_a_whole_login_in_any_case() {
    let c = Config::parse(&github(
        r#""labels":{"org":"o","tag":"t","trusted_labelers":["cycle-five-muse[bot]","some-person"]}"#,
    ))
    .unwrap();
    let l = github_source(&c).labels.clone().unwrap();
    assert!(l.trusts("cycle-five-muse[bot]"));
    assert!(l.trusts("Cycle-Five-Muse[bot]"));
    assert!(l.trusts("some-person"));
    assert!(!l.trusts("cycle-five-muse"));
    assert!(!l.trusts("cycle-five-muse[bot]x"));
    assert!(!l.trusts(""));
}

#[test]
fn trusted_labelers_accept_a_login_and_a_bot_login() {
    let longest = "a".repeat(39);
    let c = Config::parse(&github(&format!(
        r#""labels":{{"org":"o","tag":"t","trusted_labelers":["a[bot]","b","{longest}","{longest}[bot]"]}}"#
    )))
    .unwrap();
    assert_eq!(
        github_source(&c).labels.clone().unwrap().trusted_labelers.len(),
        4
    );
}

#[test]
fn trusted_labelers_are_checked() {
    let forty = "a".repeat(40);
    for bad in [
        "",
        "has space",
        "x[bot]y",
        "a/b",
        "[bot]",
        "name[BOT]",
        "a[bot][bot]",
        "trailing[bot] ",
        "\u{e9}",
        "\u{540d}[bot]",
        forty.as_str(),
    ] {
        let e = err(&github(&format!(
            r#""labels":{{"org":"o","tag":"t","trusted_labelers":["{bad}"]}}"#
        )));
        assert!(e.contains("labels.trusted_labelers"), "{bad:?}: {e}");
    }
    let e = err(&github(
        r#""labels":{"org":"o","tag":"t","trusted_labelers":["a-bot[bot]","A-Bot[bot]"]}"#,
    ));
    assert!(
        e.contains("labels.trusted_labelers") && e.contains("duplicate"),
        "{e}"
    );
}

// ---------- wake ----------

fn with_wake(wake: &str) -> String {
    format!(
        r#"{{"agents":{{"nyx":{{"signin":"DISCORD_NYX","sources":[
            {{ "type": "github", "broker": "GITHUB_NYX", "repos": ["CycleFive/kharon"] }}
        ],"wake":{wake}}}}}}}"#
    )
}

#[test]
fn wake_is_optional_and_absent_by_default() {
    let c = Config::parse(GOOD).unwrap();
    assert!(c.agents.values().all(|a| a.wake.is_none()));
}

#[test]
fn wake_gets_defaults() {
    let c = Config::parse(&with_wake(r#"{ "tags": ["routed:review"] }"#)).unwrap();
    let w = c.agents["nyx"].wake.as_ref().unwrap();
    assert_eq!(w.tags, vec!["routed:review"]);
    assert_eq!(
        (w.batch_secs, w.min_interval_secs, w.rewake_secs),
        (90, 600, 7200)
    );
    assert_eq!(w.in_flight_secs, 2700);
    assert_eq!((w.allowed_start_hour, w.allowed_end_hour), (0, 0));
    assert_eq!(w.tz, "UTC");
    assert!(w.anytime_require.is_empty());
    assert!(!w.shadow);
}

#[test]
fn wake_full_block_parses() {
    let c = Config::parse(&with_wake(
        r#"{ "tags": ["routed:mention", "mine"], "batch_secs": 90, "min_interval_secs": 3600,
             "rewake_secs": 7200, "in_flight_secs": 1800, "allowed_start_hour": 8, "allowed_end_hour": 23,
             "tz": "America/New_York", "anytime_require": [["from:lothrop", "routed:mention"]],
             "shadow": true }"#,
    ))
    .unwrap();
    let w = c.agents["nyx"].wake.as_ref().unwrap();
    assert_eq!(w.anytime_require, vec![vec!["from:lothrop", "routed:mention"]]);
    assert_eq!(w.in_flight_secs, 1800);
    assert!(w.shadow);
}

#[test]
fn wake_in_flight_guard_can_be_turned_off() {
    let c = Config::parse(&with_wake(r#"{ "tags": ["mine"], "in_flight_secs": 0 }"#)).unwrap();
    assert_eq!(c.agents["nyx"].wake.as_ref().unwrap().in_flight_secs, 0);
}

#[test]
fn wake_rejects_bad_values() {
    for (wake, want) in [
        (r#"{ "tags": [] }"#, "wake.tags: must not be empty"),
        (r#"{ "tags": [""] }"#, "wake.tags: a tag must not be empty"),
        (
            r#"{ "tags": ["mine"], "min_interval_secs": 10 }"#,
            "wake.min_interval_secs",
        ),
        (r#"{ "tags": ["mine"], "rewake_secs": 0 }"#, "wake.rewake_secs"),
        (
            r#"{ "tags": ["mine"], "in_flight_secs": 30 }"#,
            "wake.in_flight_secs",
        ),
        (
            r#"{ "tags": ["mine"], "allowed_end_hour": 24 }"#,
            "wake.allowed_end_hour: 24 must be 0-23",
        ),
        (r#"{ "tags": ["mine"], "tz": "Mars/Olympus" }"#, "wake.tz"),
        (
            r#"{ "tags": ["mine"], "anytime_require": [[]] }"#,
            "wake.anytime_require",
        ),
    ] {
        let e = err(&with_wake(wake));
        assert!(e.contains(want), "{wake}: {e}");
    }
}

#[test]
fn identities_default_to_none() {
    let c = Config::parse(GOOD).unwrap();
    assert!(c.agents["claude"].identities.github.ids.is_empty());
    assert!(c.agents["claude"].identities.github.logins.is_empty());
    assert!(c.agents["claude"].identities.discord.ids.is_empty());
}

#[test]
fn identities_accept_github_and_discord_ids_and_logins() {
    let json = r#"{
      "agents": {
        "nyx": {
          "signin": "DISCORD_NYX",
          "identities": {
            "github": { "ids": ["351039827"], "logins": ["cycle-five-agent", "cycle-five-nyx[bot]"] },
            "discord": { "ids": ["111111111111111111"], "logins": ["nyx.agent"] }
          },
          "sources": [{ "type": "discord", "broker": "DISCORD_NYX", "channels": ["12345"] }]
        }
      }
    }"#;
    let c = Config::parse(json).unwrap();
    let ids = &c.agents["nyx"].identities;
    assert_eq!(ids.github.ids, ["351039827"]);
    assert_eq!(ids.github.logins, ["cycle-five-agent", "cycle-five-nyx[bot]"]);
    assert_eq!(ids.discord.ids, ["111111111111111111"]);
    assert_eq!(ids.discord.logins, ["nyx.agent"]);
}

#[test]
fn identities_are_checked() {
    let with = |identities: &str| {
        format!(
            r#"{{"agents":{{"nyx":{{"signin":"DISCORD_NYX","identities":{identities},"sources":[{{"type":"discord","broker":"DISCORD_NYX","channels":["12345"]}}]}}}}}}"#
        )
    };
    for (identities, want) in [
        (r#"{"github":{"ids":["abc"]}}"#, "identities.github.ids"),
        (r#"{"github":{"ids":["1","1"]}}"#, "duplicate"),
        (
            r#"{"github":{"logins":["has space"]}}"#,
            "identities.github.logins",
        ),
        (
            r#"{"github":{"logins":["cycle-five-agent","Cycle-Five-Agent"]}}"#,
            "duplicate",
        ),
        (r#"{"discord":{"ids":["1"]}}"#, "identities.discord.ids"),
        (r#"{"discord":{"logins":["x"]}}"#, "identities.discord.logins"),
        (r#"{"github":{"ids":["1"],"extra":true}}"#, "unknown field"),
    ] {
        let e = err(&with(identities));
        assert!(e.contains(want), "{identities}: {e}");
    }
}

#[test]
fn wake_rejects_unknown_fields_including_secrets() {
    // The URL and secret are Worker secrets: a config that tries to carry them fails closed.
    let e = err(&with_wake(
        r#"{ "tags": ["mine"], "url": "https://example.invalid/hook" }"#,
    ));
    assert!(e.contains("unknown field"), "{e}");
}
