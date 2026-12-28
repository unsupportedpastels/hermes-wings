use wings_i18n::generated::strings;
use wings_protocol::sidebar_model::SidebarSession;

use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, ProjectRowModel, SidebarState,
};

fn full_row() -> ChatRowModel {
    ChatRowModel {
        id: "20261227_145933_5601ce".into(),
        lineage_root_id: Some("20261220_090000_aaaaaa".into()),
        lineage_ids: vec!["20261220_090000_aaaaaa".into()],
        title: "Deploy fix".into(),
        preview: Some("rollback oauth token rotation".into()),
        cwd: Some("/srv/billing/api".into()),
        git_branch: Some("feat/oauth-refresh".into()),
        source: "bluebubbles".into(),
        profile: Some("ops".into()),
        ..ChatRowModel::default()
    }
}

#[test]
fn instant_match_covers_desktop_fields_and_profile() {
    let mut state = SidebarState {
        selected_agent: Some("ops".into()),
        agents: vec![AgentCardModel {
            profile: "ops".into(),
            display_name: "Ops".into(),
            selected: true,
            ..AgentCardModel::default()
        }],
        clusters: vec![BranchClusterModel::leaf(full_row())],
        ..SidebarState::default()
    };
    for query in [
        "5601ce",
        "aaaaaa",
        "deploy",
        "rollback token",
        "rollback oauth",
        "/srv/billing",
        "billing",
        "feat/oauth-refresh",
        "oauth-refresh",
        "bluebubbles",
        "iMessage",
        "apple messages",
        "ops",
    ] {
        // Note: multi-word substring matches must exist in a single field.
        if query == "rollback token" {
            state.search_query = query.into();
            assert!(state.search_results().is_empty(), "negative: {query}");
            assert!(state.find_chats(query, 10).is_empty(), "palette: {query}");
            continue;
        }
        state.search_query = query.into();
        assert_eq!(
            state.search_results(),
            vec!["20261227_145933_5601ce"],
            "sidebar query={query:?}"
        );
        let found = state.find_chats(query, 10);
        assert_eq!(found.len(), 1, "palette query={query:?}");
        assert_eq!(found[0].id, "20261227_145933_5601ce");
    }
}

#[test]
fn source_labels_aliases_and_fallback_match() {
    let cases = [
        ("telegram", &["tg", "Telegram"][..]),
        ("whatsapp", &["wa", "WhatsApp"]),
        ("cli", &["terminal", "CLI"]),
        ("tui", &["terminal", "TUI"]),
        ("desktop", &["app", "gui", "Desktop"]),
        ("local", &["machine", "Local"]),
        ("qqbot", &["qq", "QQ"]),
        ("weixin", &["wechat", "WeChat"]),
        ("api_server", &["API", "api_server"]),
        ("teams", &["Microsoft Teams"]),
        ("custom_hook-v2", &["custom hook v2", "custom_hook-v2"]),
    ];
    for (src, queries) in cases {
        let row = ChatRowModel {
            id: "s-1".into(),
            title: "Chat".into(),
            source: src.into(),
            profile: Some("p".into()),
            ..ChatRowModel::default()
        };
        for q in queries {
            assert!(row.matches_query(q), "source={src:?} query={q:?}");
        }
        assert!(!row.matches_query("nonexistent-source"), "source={src:?}");
    }
}

#[test]
fn blank_title_uses_preview_before_untitled_and_profile_defaults() {
    let with_preview = ChatRowModel {
        id: "s-1".into(),
        title: "   ".into(),
        preview: Some("first user message".into()),
        ..ChatRowModel::default()
    };
    assert!(with_preview.matches_query("first user"));
    assert!(with_preview.matches_query("default"));
    assert!(!with_preview.matches_query(strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER));

    let empty = ChatRowModel {
        id: "s-2".into(),
        title: String::new(),
        ..ChatRowModel::default()
    };
    assert!(empty.matches_query(strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER));
}

#[test]
fn from_session_forwards_preview_cwd_and_git_branch() {
    let session = SidebarSession {
        id: "s-1".into(),
        title: Some("Title".into()),
        preview: Some("hello preview".into()),
        cwd: Some("/repo/app".into()),
        git_branch: Some("main".into()),
        ..SidebarSession::default()
    };
    let row = ChatRowModel::from_session(
        &session,
        crate::model::SessionDotState::Idle,
        "1m",
        false,
        false,
    );
    assert_eq!(row.preview.as_deref(), Some("hello preview"));
    assert_eq!(row.cwd.as_deref(), Some("/repo/app"));
    assert_eq!(row.git_branch.as_deref(), Some("main"));
}

#[test]
fn server_reply_neither_duplicates_nor_moves_instant_local_matches() {
    let mut r1 = full_row();
    r1.id = "s-tip".into();
    r1.lineage_root_id = Some("s-root".into());
    r1.lineage_ids = vec!["s-root".into()];
    r1.profile = None;
    let r2 = ChatRowModel {
        id: "s-other".into(),
        title: "Billing notes".into(),
        cwd: Some("/srv/billing".into()),
        ..ChatRowModel::default()
    };
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        agents: vec![AgentCardModel {
            profile: "default".into(),
            display_name: "Default".into(),
            selected: true,
            ..AgentCardModel::default()
        }],
        pinned: vec![r1.clone()],
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "Work".into(),
            sessions: vec![r2],
            ..ProjectRowModel::default()
        }],
        search_query: "billing".into(),
        ..SidebarState::default()
    };
    let before_sidebar = state.search_results();
    let before_palette: Vec<&str> = state
        .find_chats("billing", 10)
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(before_sidebar, vec!["s-tip", "s-other"]);
    assert_eq!(before_palette, vec!["s-tip", "s-other"]);

    // Server returns same conversation via its lineage root and explicit "default" profile,
    // plus one older un-loaded match.
    state.chat_list.search.rows = vec![
        ChatRowModel {
            id: "s-root".into(),
            title: "Deploy fix".into(),
            profile: Some("default".into()),
            ..ChatRowModel::default()
        },
        ChatRowModel {
            id: "s-older".into(),
            title: "Old billing".into(),
            profile: Some("default".into()),
            ..ChatRowModel::default()
        },
    ];
    let after_sidebar = state.search_results();
    assert_eq!(after_sidebar, vec!["s-tip", "s-other", "s-older"]);
    let after_palette: Vec<&str> = state
        .find_chats("billing", 10)
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(after_palette, vec!["s-tip", "s-other", "s-older"]);
}

#[test]
fn find_chats_uses_agent_bucket_profile_fallback_and_ignores_other_connections() {
    let ops_row = ChatRowModel {
        id: "s-ops".into(),
        title: "Alpha".into(),
        profile: None,
        connection_id: Some("local".into()),
        ..ChatRowModel::default()
    };
    let remote_row = ChatRowModel {
        id: "s-remote".into(),
        title: "Alpha".into(),
        profile: Some("ops".into()),
        connection_id: Some("other-box".into()),
        ..ChatRowModel::default()
    };
    let mut state = SidebarState {
        connection_id: Some("local".into()),
        ..SidebarState::default()
    };
    state.agent_clusters.insert(
        "ops".into(),
        vec![
            BranchClusterModel::leaf(ops_row),
            BranchClusterModel::leaf(remote_row),
        ],
    );
    let found = state.find_chats("ops", 10);
    assert_eq!(
        found.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["s-ops"]
    );
}
