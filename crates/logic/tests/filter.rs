use mailroom_logic::config::{Keep, Rule, Then, When};
use mailroom_logic::filter::{apply, matches};
use mailroom_logic::record::{Kind, NewRecord, Src};

fn rec(kind: Kind, actor: &str, body: &str, tags: &[&str]) -> NewRecord {
    NewRecord {
        src: Src::Discord,
        kind,
        id: "1".into(),
        ts: "2026-01-01T00:00:00Z".into(),
        actor: actor.into(),
        actor_id: String::new(),
        reference: "chan".into(),
        title: String::new(),
        body: body.into(),
        url: String::new(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        untrusted_author: false,
    }
}

fn tag_rule(when: When, tag: &str) -> Rule {
    Rule {
        when,
        then: Then::Tag(tag.into()),
    }
}

#[test]
fn empty_when_matches_everything() {
    assert!(matches(&When::default(), &rec(Kind::Message, "x", "y", &[])));
}

#[test]
fn conditions_are_anded_and_lists_are_ored() {
    let rules = [Rule {
        when: When {
            kind: vec![Kind::Reaction],
            actor_not: vec!["Lothrop".into()],
            ..When::default()
        },
        then: Then::Drop,
    }];
    let input = vec![
        rec(Kind::Reaction, "Nyx", "", &[]),
        rec(Kind::Reaction, "lothrop", "", &[]),
        rec(Kind::Message, "Nyx", "", &[]),
    ];
    let out = apply(input, &rules, Keep::All);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].actor, "lothrop");
    assert_eq!(out[1].kind, Kind::Message);
}

#[test]
fn body_contains_is_case_insensitive_over_title_and_body() {
    let mut r = rec(Kind::Message, "a", "nothing", &[]);
    r.title = "KHARON is here".into();
    let when = When {
        body_contains: vec!["kharon".into()],
        ..When::default()
    };
    assert!(matches(&when, &r));
    let when = When {
        body_contains: vec!["absent".into(), "NOTHING".into()],
        ..When::default()
    };
    assert!(matches(&when, &r));
    let when = When {
        body_contains: vec!["absent".into()],
        ..When::default()
    };
    assert!(!matches(&when, &r));
}

#[test]
fn tag_rule_adds_once_and_later_rule_sees_it() {
    let rules = [
        tag_rule(When::default(), "a"),
        tag_rule(
            When {
                tag: vec!["a".into()],
                ..When::default()
            },
            "b",
        ),
        tag_rule(When::default(), "a"),
    ];
    let out = apply(vec![rec(Kind::Message, "x", "", &[])], &rules, Keep::All);
    assert_eq!(out[0].tags, vec!["a", "b"]);
}

#[test]
fn drop_stops_later_rules() {
    let rules = [
        Rule {
            when: When::default(),
            then: Then::Drop,
        },
        tag_rule(When::default(), "a"),
    ];
    let out = apply(vec![rec(Kind::Message, "x", "", &[])], &rules, Keep::All);
    assert!(out.is_empty());
}

#[test]
fn keep_tagged_removes_untagged_after_rules() {
    let rules = [tag_rule(
        When {
            actor: vec!["NYX".into()],
            ..When::default()
        },
        "hit",
    )];
    let input = vec![
        rec(Kind::Message, "other", "", &[]),
        rec(Kind::Message, "nyx", "", &[]),
        rec(Kind::Message, "pre", "", &["builtin"]),
    ];
    let out = apply(input, &rules, Keep::Tagged);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].actor, "nyx");
    assert_eq!(out[1].actor, "pre");
}

#[test]
fn order_is_preserved() {
    let input: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|a| rec(Kind::Message, a, "", &[]))
        .collect();
    let out = apply(input, &[], Keep::All);
    let actors: Vec<_> = out.iter().map(|r| r.actor.as_str()).collect();
    assert_eq!(actors, ["a", "b", "c"]);
}

#[test]
fn gap_record_bypasses_rules_and_keep() {
    let gap = rec(Kind::Gap, "someone", "", &[]);
    let rules = [Rule {
        when: When {
            kind: vec![Kind::Gap],
            ..When::default()
        },
        then: Then::Drop,
    }];
    let out = apply(vec![gap.clone()], &rules, Keep::Tagged);
    assert_eq!(out, vec![gap.clone()]);
    let by_actor = [Rule {
        when: When {
            actor: vec!["someone".into()],
            ..When::default()
        },
        then: Then::Tag("x".into()),
    }];
    // untouched: not even tagged by a rule
    assert_eq!(apply(vec![gap.clone()], &by_actor, Keep::All), vec![gap]);
}

#[test]
fn a_rule_gives_untrusted_text_no_tag_that_addresses_the_agent() {
    let mut r = rec(Kind::IssueComment, "mallory", "hi", &[]);
    r.untrusted_author = true;
    let any = When::default;
    let rules = [
        tag_rule(any(), "routed:mention"),
        tag_rule(any(), "mine"),
        tag_rule(any(), "routed:anything"),
        tag_rule(any(), "topic"),
    ];
    let out = apply(vec![r], &rules, Keep::Tagged);
    assert_eq!(out[0].tags, ["untrusted-author", "topic"]);
}

#[test]
fn actor_id_matches_the_platform_user_id_not_the_display_name() {
    let mut from_lothrop = rec(Kind::Message, "someone-else", "hi", &[]);
    from_lothrop.actor_id = "111111111111111111".into();
    let mut impostor = rec(Kind::Message, "lothrop", "hi", &[]);
    impostor.actor_id = "222222222222222222".into();
    let rules = [tag_rule(
        When {
            actor_id: vec!["111111111111111111".into()],
            ..When::default()
        },
        "from:lothrop",
    )];
    let out = apply(vec![from_lothrop, impostor], &rules, Keep::All);
    assert_eq!(out[0].tags, ["from:lothrop"]);
    assert!(out[1].tags.is_empty());
}

#[test]
fn actor_id_not_drops_by_platform_user_id() {
    let mut keep = rec(Kind::Reaction, "Nyx", "", &[]);
    keep.actor_id = "1".into();
    let mut drop = rec(Kind::Reaction, "Nyx", "", &[]);
    drop.actor_id = "2".into();
    let rules = [Rule {
        when: When {
            kind: vec![Kind::Reaction],
            actor_id_not: vec!["1".into()],
            ..When::default()
        },
        then: Then::Drop,
    }];
    let out = apply(vec![keep, drop], &rules, Keep::All);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].actor_id, "1");
}
