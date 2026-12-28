//! Gate 3 domain-parity invariant tests against the synthetic `fixtures/golden-state.json`.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use wings_protocol::chat_items::{
    DisplayStatus, ScreenTone, extract_chat_items, overview_screen_visible,
    overview_show_add_routine, portal_tone,
};
use wings_protocol::link_previews::{
    DetectedLink, GitHubPrPreview, GitHubPrState, LinearIssuePreview, LinearIssueStateType,
    detect_links_in_messages,
};
use wings_protocol::sidebar_model::{
    AgentChatCount, GroupBranchesOptions, PortalProject, SessionDotState, SessionOrdering,
    SidebarFilterOptions, SidebarSession, active_portal_projects, agent_chat_count,
    build_pinned_entries, filter_sidebar_sessions, group_portal_branches, keep_cluster,
    resolve_unread, sort_portal_sessions,
};

fn load_golden() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("golden-state.json");
    let raw = std::fs::read_to_string(&path).expect("read fixtures/golden-state.json");
    serde_json::from_str(&raw).expect("parse golden-state.json")
}

fn collect_message_texts(messages: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for msg in messages {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            if !s.is_empty() {
                out.push(s.to_owned());
            }
        } else if let Some(parts) = msg.get("content").and_then(Value::as_array) {
            for part in parts {
                if let Some(t) = part.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    out.push(t.to_owned());
                }
            }
        }
    }
    out
}

#[test]
fn golden_sidebar_counts_projects_and_pins() {
    let fixture = load_golden();
    let ref_epoch_s = fixture["meta"]["reference_epoch_s"]
        .as_i64()
        .expect("reference_epoch_s");
    let now_ms = ref_epoch_s * 1000;

    let all_sessions: Vec<SidebarSession> =
        serde_json::from_value(fixture["sessions"].clone()).expect("deserialize sessions");
    assert_eq!(all_sessions.len(), 2_949);

    let primary_raw_count = all_sessions
        .iter()
        .filter(|s| s.normalized_profile() == "primary-agent")
        .count();
    assert_eq!(primary_raw_count, 2_946);

    let primary_visible = filter_sidebar_sessions(
        &all_sessions,
        &SidebarFilterOptions {
            profile: Some("primary-agent".into()),
            ..SidebarFilterOptions::default()
        },
    );
    assert_eq!(primary_visible.len(), 138);

    let archived_primary = filter_sidebar_sessions(
        &all_sessions,
        &SidebarFilterOptions {
            profile: Some("primary-agent".into()),
            include_archived: true,
            ..SidebarFilterOptions::default()
        },
    );
    assert_eq!(archived_primary.len(), 1_800);

    let bot_visible = filter_sidebar_sessions(
        &all_sessions,
        &SidebarFilterOptions {
            profile: Some("bot-agent".into()),
            ..SidebarFilterOptions::default()
        },
    );
    assert_eq!(bot_visible.len(), 2);

    let secondary_visible = filter_sidebar_sessions(
        &all_sessions,
        &SidebarFilterOptions {
            profile: Some("secondary-agent".into()),
            ..SidebarFilterOptions::default()
        },
    );
    assert_eq!(secondary_visible.len(), 1);

    let mut usage = HashMap::new();
    usage.insert("primary-agent".into(), 138);
    assert_eq!(
        agent_chat_count("primary-agent", 50, true, &usage),
        AgentChatCount {
            value: 138,
            more: false
        }
    );
    assert_eq!(
        agent_chat_count("primary-agent", 50, true, &HashMap::new()),
        AgentChatCount {
            value: 50,
            more: true
        }
    );

    let projects: Vec<PortalProject> =
        serde_json::from_value(fixture["projects"].clone()).expect("deserialize projects");
    let active_projects =
        active_portal_projects(&projects, &primary_visible, Some("primary-agent"), None);
    assert_eq!(active_projects.len(), 5);
    let counts_by_slug: BTreeMap<String, usize> = active_projects
        .iter()
        .map(|entry| (entry.project.slug.clone(), entry.visible_count))
        .collect();
    let expected: BTreeMap<String, usize> = BTreeMap::from([
        ("alpha-core".into(), 8),
        ("beta-bridge".into(), 10),
        ("delta-tools".into(), 1),
        ("epsilon-ui".into(), 2),
        ("gamma-docs".into(), 8),
    ]);
    assert_eq!(counts_by_slug, expected);

    let dots = HashMap::new();
    let guards = HashMap::new();
    let pinned = build_pinned_entries(&primary_visible, &dots, &guards, now_ms);
    assert_eq!(pinned.len(), 8);
    assert_eq!(pinned.iter().filter(|p| p.is_branch_child).count(), 3);
    assert_eq!(pinned.iter().filter(|p| p.unread).count(), 1);

    let unpinned_unread: Vec<&str> = primary_visible
        .iter()
        .filter(|s| !s.pinned && resolve_unread(s, &dots, None, now_ms, None))
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(unpinned_unread, vec!["chat-unread-top"]);
}

#[test]
fn golden_branch_parent_floats_above_newer_idle_ungrouped() {
    let fixture = load_golden();
    let all_sessions: Vec<SidebarSession> =
        serde_json::from_value(fixture["sessions"].clone()).expect("deserialize sessions");
    let mut visible = filter_sidebar_sessions(
        &all_sessions,
        &SidebarFilterOptions {
            profile: Some("primary-agent".into()),
            ..SidebarFilterOptions::default()
        },
    );
    visible.retain(|s| !s.pinned && s.project_id.is_none());

    let mut dots = HashMap::new();
    for live in fixture["live_sessions"].as_array().expect("live_sessions") {
        if let Some(id) = live["id"].as_str()
            && live["status"].as_str() == Some("working")
        {
            dots.insert(id.to_owned(), SessionDotState::Working);
        }
    }
    assert_eq!(
        dots.get("chat-branch-child-working"),
        Some(&SessionDotState::Working)
    );

    sort_portal_sessions(&mut visible, SessionOrdering::Updated, &dots);
    let clusters = group_portal_branches(&visible, None, &GroupBranchesOptions::default());

    let parent_idx = clusters
        .iter()
        .position(|c| c.parent.id == "chat-branch-parent")
        .expect("chat-branch-parent cluster present");
    assert!(keep_cluster(&clusters[parent_idx], &dots, None));
    assert_eq!(clusters[parent_idx].branches.len(), 2);
    assert_eq!(
        clusters[parent_idx].branches[0].id,
        "chat-branch-child-working"
    );

    for i in 1..=10 {
        let idle_id = format!("chat-ungrouped-{i:03}");
        let idle_idx = clusters
            .iter()
            .position(|c| c.parent.id == idle_id)
            .expect("ungrouped idle cluster");
        assert!(
            parent_idx < idle_idx,
            "chat-branch-parent ({parent_idx}) should float above {idle_id} ({idle_idx})"
        );
    }

    let preserved = group_portal_branches(
        &visible,
        None,
        &GroupBranchesOptions {
            preserve_order: true,
            searching: false,
        },
    );
    let preserved_parent = preserved
        .iter()
        .position(|c| c.parent.id == "chat-branch-parent")
        .expect("preserved parent");
    let preserved_u10 = preserved
        .iter()
        .position(|c| c.parent.id == "chat-ungrouped-010")
        .expect("preserved u10");
    assert!(preserved_parent > preserved_u10);
}

#[test]
fn golden_overview_items_scoping() {
    let fixture = load_golden();
    let many_msgs = fixture["messages"]["chat-many-items"]
        .as_array()
        .expect("chat-many-items messages");
    let many = extract_chat_items("chat-many-items", many_msgs);
    assert_eq!(many.file_count, 6);
    assert_eq!(many.web_count, 30);
    assert_eq!(many.total(), 36);
    assert!(many.show_filter_pills());

    let mut badge_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &many.items {
        *badge_counts.entry(item.badge.clone()).or_insert(0) += 1;
    }
    assert_eq!(badge_counts.get("JSON"), Some(&2));
    assert_eq!(badge_counts.get("PNG"), Some(&2));
    assert_eq!(badge_counts.get("JPG"), Some(&1));
    assert_eq!(badge_counts.get("MD"), Some(&1));
    assert_eq!(badge_counts.get("LINK"), Some(&30));

    let one_msgs = fixture["messages"]["chat-one-item"]
        .as_array()
        .expect("chat-one-item messages");
    let one = extract_chat_items("chat-one-item", one_msgs);
    assert_eq!(one.file_count, 0);
    assert_eq!(one.web_count, 1);
    assert_eq!(one.total(), 1);
    assert_eq!(one.items[0].label, "sample-design-note");
    assert_eq!(one.items[0].badge, "LINK");
    assert!(!one.show_filter_pills());
}

#[test]
fn golden_overview_screen_visibility_and_routine_gate() {
    let fixture = load_golden();
    let primary_status: DisplayStatus =
        serde_json::from_value(fixture["display_status"]["primary-agent"].clone())
            .expect("primary display_status");
    let primary_tone = portal_tone(Some(&primary_status), None, None, false);
    assert_eq!(primary_tone, ScreenTone::Unsupported);
    assert!(!overview_screen_visible(true, Some(primary_tone)));

    let bot_status: DisplayStatus =
        serde_json::from_value(fixture["display_status"]["bot-agent"].clone())
            .expect("bot display_status");
    let bot_tone = portal_tone(Some(&bot_status), None, None, false);
    assert_eq!(bot_tone, ScreenTone::Off);
    assert_eq!(bot_tone.caption(), "Screen is off");
    assert!(overview_screen_visible(true, Some(bot_tone)));
    assert!(!overview_screen_visible(false, Some(bot_tone)));

    let secondary_status: DisplayStatus =
        serde_json::from_value(fixture["display_status"]["secondary-agent"].clone())
            .expect("secondary display_status");
    let secondary_tone = portal_tone(Some(&secondary_status), None, None, false);
    assert_eq!(secondary_tone, ScreenTone::Unsupported);
    assert!(!overview_screen_visible(true, Some(secondary_tone)));

    let conn_id = fixture["meta"]["host"]["connection_id"].as_str();
    assert!(overview_show_add_routine(conn_id, conn_id, false));
    assert!(overview_show_add_routine(None, conn_id, false));
    assert!(!overview_show_add_routine(
        Some("remote-host"),
        conn_id,
        false
    ));
    assert!(!overview_show_add_routine(conn_id, conn_id, true));
}

#[test]
fn golden_chat_rich_link_detection_and_preview_deserialization() {
    let fixture = load_golden();
    let rich_msgs = fixture["messages"]["chat-rich"]
        .as_array()
        .expect("chat-rich messages");
    let mut texts = collect_message_texts(rich_msgs);
    // Append a synthetic fenced Rust snippet to verify false hits inside fences are ignored.
    texts.push(
        "```rust\n// https://github.com/acme/widget-app/pull/999\n// https://linear.app/acme/issue/ENG-999\n```"
            .into(),
    );
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let detected = detect_links_in_messages(refs);

    let keys: Vec<String> = detected
        .iter()
        .map(|link| match link {
            DetectedLink::GitHubPr(pr) => pr.key(),
            DetectedLink::LinearIssue(issue) => issue.key(),
        })
        .collect();
    assert_eq!(
        keys,
        vec!["acme/widget-app#252", "acme/widget-app#261", "acme/ENG-418",]
    );

    let pr_252: GitHubPrPreview =
        serde_json::from_value(fixture["github_prs"]["acme/widget-app#252"].clone())
            .expect("pr 252");
    assert_eq!(pr_252.state, GitHubPrState::Merged);
    assert!(pr_252.is_private);
    assert_eq!(pr_252.additions, Some(733));
    assert_eq!(pr_252.deletions, Some(13));
    assert_eq!(pr_252.author, "dev-one");

    let pr_261: GitHubPrPreview =
        serde_json::from_value(fixture["github_prs"]["acme/widget-app#261"].clone())
            .expect("pr 261");
    assert_eq!(pr_261.state, GitHubPrState::Open);
    assert!(!pr_261.is_private);

    let eng_418: LinearIssuePreview =
        serde_json::from_value(fixture["linear_issues"]["acme/ENG-418"].clone()).expect("ENG-418");
    assert_eq!(eng_418.identifier, "ENG-418");
    assert_eq!(eng_418.state_type, LinearIssueStateType::Started);
    assert_eq!(eng_418.priority_label, "High");
    assert!(!eng_418.description_excerpt.is_empty());
}

#[test]
fn golden_daily_health_check_routine_present_and_enabled() {
    let fixture = load_golden();
    let routines = fixture["routines"].as_array().expect("routines array");
    let primary_enabled: Vec<&Value> = routines
        .iter()
        .filter(|r| {
            r["profile"].as_str() == Some("primary-agent") && r["enabled"].as_bool() == Some(true)
        })
        .collect();
    assert_eq!(primary_enabled.len(), 1);
    assert_eq!(
        primary_enabled[0]["name"].as_str(),
        Some("daily-health-check")
    );
}
