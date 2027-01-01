use std::collections::HashSet;

use flock_core::{PeerEndpoint, PeerProfile, Room, default_peers};
use flock_hub::handoff::{
    BodyPhase, BudgetExceeded, BudgetLimits, BudgetUsage, HandoffKey, RoomContext, evaluate_budget,
    extract_mentions, resolve_candidates,
};

#[test]
fn only_final_text_yields_mentions_in_source_order_with_original_byte_ranges() {
    let body = "请（@Dev-1），@小王！\r\n@Dev-1, @qa_bot.";
    assert!(extract_mentions(body, BodyPhase::Streaming).is_empty());
    let mentions = extract_mentions(body, BodyPhase::Final);
    assert_eq!(
        mentions.iter().map(|m| m.token).collect::<Vec<_>>(),
        ["Dev-1", "小王", "Dev-1", "qa_bot"]
    );
    for mention in mentions {
        assert_eq!(&body[mention.span], format!("@{}", mention.token));
    }
}

fn tokens(body: &str) -> Vec<&str> {
    extract_mentions(body, BodyPhase::Final)
        .into_iter()
        .map(|mention| mention.token)
        .collect()
}

#[test]
fn opaque_blocks_and_inline_code_cannot_add_targets() {
    for (body, expected) in [
        ("@a\n  ````rust\n@b\n```\n@c\n````\n@d", vec!["a", "d"]),
        ("~~~txt\r\n@b\r\n```\r\n@c\r\n~~~~\r\n@d", vec!["d"]),
        ("@a\n```\n@b\n``` more\n@c", vec!["a"]),
        ("@a `@b` ``@c ` @d\n@e`` @f", vec!["a", "f"]),
        ("@a `@b\n@c", vec!["a"]),
        ("   > @a\n>> @b\n> ```\n@c", vec!["c"]),
    ] {
        assert_eq!(tokens(body), expected, "{body:?}");
    }
}

#[test]
fn addresses_paths_and_invalid_words_do_not_yield_partial_mentions() {
    for hidden in [
        "src/@dev.rs ./@dev ../@dev ~/dir/@dev /tmp/@dev @dev/log",
        r"C:\work\@dev .\@dev @dev\src C:@dev",
        "https://example.org/@dev https://host/?next=@dev https://x/#@dev",
        "www.example.org/@dev https://x/(@dev) [label](@dev/path) mailto:@dev",
        "me+tag@dev.org 名字@dev @dev@example.org user@@dev",
        r"\@dev @@dev @ @dev+extra @dev:remote @dev%20more @dev#section",
    ] {
        let text = format!("@first {hidden} @last");
        assert_eq!(tokens(&text), ["first", "last"], "{hidden:?}");
    }
    assert_eq!(
        tokens("请看：@one，@two、@team.qa。 (@three), @four: @five!"),
        ["one", "two", "team.qa", "three", "four", "five"]
    );
}

#[test]
fn nested_markdown_and_escaped_backticks_do_not_expose_private_text() {
    let body = "- > @quoted\n1. ~~~rust\n   @code\n   ~~~\n@visible";
    assert_eq!(tokens(body), ["visible"]);
    assert_eq!(tokens(r"\` literal `@hidden` @visible"), ["visible"]);
}

fn room(members: &[&str]) -> Room {
    Room {
        id: "room".into(),
        title: String::new(),
        archived: false,
        created_at: 0,
        updated_at: 0,
        goal_id: None,
        cloud_opt_in_peers: Vec::new(),
        members: members.iter().map(|id| id.to_string()).collect(),
        default_cwd: None,
        worktree_id: None,
        peer_sessions: Default::default(),
        peer_models: Default::default(),
        summary: None,
        summary_rev: 0,
        authority_hub_id: None,
        authority_epoch: 0,
    }
}

fn targets(body: &str, context: &RoomContext<'_>) -> Vec<String> {
    resolve_candidates(&extract_mentions(body, BodyPhase::Final), context)
        .into_iter()
        .map(|candidate| candidate.peer_id)
        .collect()
}

#[test]
fn aliases_resolve_to_canonical_room_members_in_first_mention_order() {
    let context = RoomContext {
        room: &room(&["antigravity", "dsh", "chatgpt"]),
        peers: &default_peers(),
        sender_id: "antigravity",
        paused_ids: &HashSet::new(),
        mapped_remote_ids: &HashSet::new(),
    };
    assert_eq!(
        targets("@CODEX @dsh @chatgpt @codex @DSH @unknown", &context),
        ["chatgpt", "dsh"]
    );
}

fn peer(id: &str, aliases: &[&str]) -> PeerProfile {
    PeerProfile {
        id: id.to_string(),
        display_name: id.to_string(),
        aliases: aliases.iter().map(|s| s.to_string()).collect(),
        harness_kind: flock_core::HarnessKind::Antigravity,
        capabilities: Vec::new(),
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: Default::default(),
    }
}

#[test]
fn ambiguous_names_stay_ambiguous_when_one_owner_is_paused() {
    let peers = [
        peer("a", &["shared", "b", "solo", "SOLO"]),
        peer("b", &["SHARED", "sleep"]),
        peer("outside", &["solo"]),
    ];
    let mut context = RoomContext {
        room: &room(&["a", "b", "sender"]),
        peers: &peers,
        sender_id: "sender",
        paused_ids: &HashSet::new(),
        mapped_remote_ids: &HashSet::new(),
    };
    assert!(targets("@shared @b", &context).is_empty());
    let paused = HashSet::from(["b".to_string()]);
    context.paused_ids = &paused;
    assert!(targets("@shared @b @sleep", &context).is_empty());
    assert_eq!(targets("@solo", &context), ["a"]);
}

#[test]
fn self_broadcasts_and_ineligible_seats_are_excluded_even_by_alias() {
    let mut blocked = peer("blocked", &["closed"]);
    blocked.permissions.can_be_called = false;
    let peers = [
        peer("sender", &["me"]),
        peer("outside", &["outsider"]),
        peer("local", &["everyone", "all", "human"]),
        peer("everyone", &["broadcast"]),
        blocked,
    ];
    let context = RoomContext {
        room: &room(&["sender", "local", "blocked", "missing", "everyone"]),
        peers: &peers,
        sender_id: "sender",
        paused_ids: &HashSet::new(),
        mapped_remote_ids: &HashSet::new(),
    };
    assert!(targets(
        "@sender @me @EVERYONE @broadcast @all @human @blocked @closed @outside @outsider @missing",
        &context
    ).is_empty());
    assert_eq!(targets("@local", &context), ["local"]);
}

#[test]
fn non_local_seats_require_an_explicit_canonical_mapping() {
    let mut remote = peer("relay", &["east"]);
    remote.endpoint = PeerEndpoint::Remote {
        url: "https://example.org".into(),
        auth_ref: None,
        remote_hub_id: Some("east-hub".into()),
        remote_peer_id: Some("dev".into()),
        remote_harness_kind: None,
    };
    let mut cloud = peer("poll", &[]);
    cloud.endpoint = PeerEndpoint::CloudPull {
        node_id: None,
        token_id: None,
    };
    let mut context = RoomContext {
        room: &room(&["relay", "poll", "dev", "sender"]),
        peers: &[remote, cloud, peer("dev", &[])],
        sender_id: "sender",
        paused_ids: &HashSet::from(["dev".to_string()]),
        mapped_remote_ids: &HashSet::from(["east".to_string(), "dev".to_string()]),
    };
    assert!(targets("@east @relay @poll", &context).is_empty());
    let mapped = HashSet::from(["relay".to_string(), "poll".to_string()]);
    context.mapped_remote_ids = &mapped;
    assert_eq!(targets("@east @poll @relay", &context), ["relay", "poll"]);
}

#[test]
fn tool_and_body_share_a_key_only_for_the_same_room_turn_target_and_purpose() {
    let context = RoomContext {
        room: &room(&["antigravity", "chatgpt"]),
        peers: &default_peers(),
        sender_id: "antigravity",
        paused_ids: &HashSet::new(),
        mapped_remote_ids: &HashSet::new(),
    };
    let turn = (context.room.id.as_str(), "t1");
    let tool = HandoffKey::new(turn, "chatgpt", "review");
    let body = HandoffKey::new(turn, &targets("@codex", &context)[0], "review");
    let mut keys = HashSet::from([tool]);
    assert!(!keys.insert(body));
    assert!(keys.insert(HandoffKey::new(("elsewhere", "t1"), "chatgpt", "review")));
    assert!(keys.insert(HandoffKey::new(("room", "t2"), "chatgpt", "review")));
    assert!(keys.insert(HandoffKey::new(turn, "dsh", "review")));
    assert!(keys.insert(HandoffKey::new(turn, "chatgpt", "fix")));
    assert_ne!(
        HandoffKey::new(("a:b", "c"), "d", "e"),
        HandoffKey::new(("a", "b:c"), "d", "e")
    );
}

#[test]
fn every_budget_dimension_must_be_strictly_below_its_own_limit() {
    let limits = BudgetLimits {
        max_depth: 2,
        max_hops: 3,
        max_elapsed_ms: 500,
        max_active_turns: 4,
        max_member_concurrency: 5,
    };
    let ok = BudgetUsage {
        depth: 1,
        hops: 2,
        elapsed_ms: 499,
        active_turns: 3,
        member_in_flight: 4,
    };
    assert_eq!(evaluate_budget(&limits, &ok), Ok(()));
    for over in [0, 1] {
        for (usage, reason) in [
            (
                BudgetUsage {
                    depth: 2 + over,
                    ..ok
                },
                BudgetExceeded::Depth,
            ),
            (
                BudgetUsage {
                    hops: 3 + over,
                    ..ok
                },
                BudgetExceeded::Hops,
            ),
            (
                BudgetUsage {
                    elapsed_ms: 500 + u64::from(over),
                    ..ok
                },
                BudgetExceeded::Elapsed,
            ),
            (
                BudgetUsage {
                    active_turns: 4 + over,
                    ..ok
                },
                BudgetExceeded::ActiveTurns,
            ),
            (
                BudgetUsage {
                    member_in_flight: 5 + over,
                    ..ok
                },
                BudgetExceeded::MemberConcurrency,
            ),
        ] {
            assert_eq!(evaluate_budget(&limits, &usage), Err(reason));
        }
    }
}

const MAX_LIMITS: BudgetLimits = BudgetLimits {
    max_depth: u32::MAX,
    max_hops: u32::MAX,
    max_elapsed_ms: u64::MAX,
    max_active_turns: u32::MAX,
    max_member_concurrency: u32::MAX,
};

#[test]
fn a_zero_limit_never_admits_even_an_unused_request() {
    for (limits, reason) in [
        (
            BudgetLimits {
                max_depth: 0,
                ..MAX_LIMITS
            },
            BudgetExceeded::Depth,
        ),
        (
            BudgetLimits {
                max_hops: 0,
                ..MAX_LIMITS
            },
            BudgetExceeded::Hops,
        ),
        (
            BudgetLimits {
                max_elapsed_ms: 0,
                ..MAX_LIMITS
            },
            BudgetExceeded::Elapsed,
        ),
        (
            BudgetLimits {
                max_active_turns: 0,
                ..MAX_LIMITS
            },
            BudgetExceeded::ActiveTurns,
        ),
        (
            BudgetLimits {
                max_member_concurrency: 0,
                ..MAX_LIMITS
            },
            BudgetExceeded::MemberConcurrency,
        ),
    ] {
        assert_eq!(
            evaluate_budget(&limits, &BudgetUsage::default()),
            Err(reason)
        );
    }
}

#[test]
fn full_counters_do_not_overflow_and_the_first_exhausted_dimension_wins() {
    let mut usage = BudgetUsage {
        depth: u32::MAX,
        hops: u32::MAX,
        elapsed_ms: u64::MAX,
        active_turns: u32::MAX,
        member_in_flight: u32::MAX,
    };
    let check = |usage: &BudgetUsage| evaluate_budget(&MAX_LIMITS, usage);
    assert_eq!(check(&usage), Err(BudgetExceeded::Depth));
    assert_eq!(check(&usage), Err(BudgetExceeded::Depth));
    usage.depth -= 1;
    assert_eq!(check(&usage), Err(BudgetExceeded::Hops));
    usage.hops -= 1;
    assert_eq!(check(&usage), Err(BudgetExceeded::Elapsed));
    usage.elapsed_ms -= 1;
    assert_eq!(check(&usage), Err(BudgetExceeded::ActiveTurns));
    usage.active_turns -= 1;
    assert_eq!(check(&usage), Err(BudgetExceeded::MemberConcurrency));
    usage.member_in_flight -= 1;
    assert_eq!(check(&usage), Ok(()));
}
