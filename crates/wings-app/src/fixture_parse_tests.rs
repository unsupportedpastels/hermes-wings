use super::*;
use crate::fixture_loader::LoadedWorkspace;
use serde_json::json;
fn golden() -> LoadedWorkspace {
    let d = env!("CARGO_MANIFEST_DIR");
    LoadedWorkspace::load_from_path(format!("{d}/../../fixtures/golden-state.json").as_ref())
        .unwrap()
}
#[test]
fn user_attachments_require_metadata_custom_attachment_refs() {
    crate::install_test_guards();
    let msgs = vec![
        json!({
            "id": 1,
            "role": "user",
            "content": [
                {"type": "text", "text": "See snapshot"},
                {"type": "image_url", "image_url": {"url": "/api/media?path=before-fix.png"}, "metadata": {"filename": "before-fix.png"}}
            ]
        }),
        json!({"id": 2, "role": "user", "content": "With refs", "metadata": {"custom": {"attachmentRefs": ["@image:/tmp/shot.png", "@file:`/tmp/brief.pdf`"]}}}),
        json!({"id": 3, "role": "user", "content": "Invalid refs", "metadata": {"custom": {"attachmentRefs": ["@image:/tmp/shot.png", 42]}}}),
        json!({"id": 4, "role": "assistant", "content": [{"type": "image_url", "image_url": {"url": "/api/media?path=out.png"}, "metadata": {"filename": "out.png"}}]}),
    ];
    let parsed = convert_messages(&msgs, None, 1_797_552_000);
    assert!(parsed[0].content == "See snapshot" && parsed[0].attachments.is_empty());
    let a = &parsed[1].attachments;
    assert!(a.len() == 2 && a[0].label == "shot.png" && a[0].is_image);
    assert!(a[1].label == "brief.pdf" && a[1].badge.as_deref() == Some("PDF") && !a[1].is_image);
    assert!(parsed[2].attachments.is_empty() && parsed[3].attachments.len() == 1);
    assert_eq!(parsed[3].attachments[0].label, "out.png");
}
#[test]
fn pinned_rows_populate_agent_label_for_idle_profiles() {
    crate::install_test_guards();
    let root = json!({
        "agents": [{"name": "primary-agent", "is_default": true}, {"name": "default"}],
        "sessions": [
            {"id": "p1", "profile": "primary-agent", "title": "Idle", "pinned": true, "started_at": 1_797_550_200, "source": "desktop"},
            {"id": "p2", "profile": "primary-agent", "title": "Live", "pinned": true, "started_at": 1_797_550_200, "source": "desktop"},
            {"id": "p3", "profile": "default", "title": "Def", "pinned": true, "started_at": 1_797_550_200, "source": "desktop"}
        ],
        "live_sessions": [{"id": "p2", "status": "working"}]
    });
    let ws = LoadedWorkspace::from_value(&root).expect("load synthetic fixture");
    let primary = ws.agent("primary-agent").expect("primary-agent");
    let p1 = primary.pinned.iter().find(|r| r.id == "p1").expect("p1");
    let p2 = primary.pinned.iter().find(|r| r.id == "p2").expect("p2");
    assert_eq!(p1.agent_label.as_deref(), Some("primary-agent"));
    assert_eq!(p2.agent_label, None);
    let def = ws.agent("default").expect("default");
    assert_eq!(def.pinned[0].agent_label.as_deref(), Some("Hermes"));
}
#[test]
fn parse_models_featured_active_and_cap_and_idle_workspace() {
    crate::install_test_guards();
    let mut r = json!({"models": {"model": "a", "provider": "p", "providers": [{"slug": "p", "models": ["a", "b", "c"], "featured_models": ["a", "b"]}]}});
    let (_, l, sp) = parse_models(&r);
    let id_of = |l: &[ModelOption]| l.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
    assert!(id_of(&l) == ["a", "b"] && l.iter().all(|m| m.badge.is_none()));
    assert!(sp.contains_key("c"));
    r["models"]["model"] = json!("c");
    let (_, l, _) = parse_models(&r);
    assert!(id_of(&l) == ["a", "b", "c"] && l[2].is_selected && !l[0].is_selected);
    let many: Vec<String> = (0..55).map(|i| format!("m{i}")).collect();
    let mut c = json!({"models":{"model":"m0","providers":[{"slug":"p","models":many}]}});
    assert_eq!(parse_models(&c).1.len(), DEFAULT_VISIBLE_PER_PROVIDER);
    c["models"]["model"] = json!("m52");
    let (_, l, sp) = parse_models(&c);
    assert!(l.len() == 51 && sp.len() == 55 && l[50].id == "m52");
    let fx = json!({"agents": [{"name": "a", "is_default": true}], "sessions": [{"id": "s1", "profile": "a", "cwd": "/srv/workspaces/home", "source": "desktop"}, {"id": "s2", "profile": "a", "project_id": "p", "cwd": "/srv/workspaces/p", "git_branch": "main", "source": "desktop"}]});
    let mut ws = LoadedWorkspace::from_value(&fx).expect("load");
    fn st(w: &LoadedWorkspace) -> (Option<&str>, Option<&str>, bool) {
        let c = &w.composer;
        (
            c.workspace_label.as_deref(),
            c.branch_label.as_deref(),
            c.show_status_grip,
        )
    }
    assert_eq!(st(&ws), (Some("home"), None, false));
    ws.select_session(Some("s1"), None);
    assert_eq!(st(&ws), (Some("home"), None, false));
    ws.composer.scrolled_up = true;
    ws.select_session(Some("s2"), None);
    assert!(st(&ws) == (Some("p"), Some("main"), true) && !ws.composer.scrolled_up);
    ws.select_session(None, None);
    assert_eq!(st(&ws), (Some("home"), None, false));
    let cfg =
        json!({"config": {"cwd": "/srv/workspaces/x"}, "agents": [{"name": "a"}], "sessions": []});
    let wc = LoadedWorkspace::from_value(&cfg).expect("cfg");
    assert_eq!(wc.composer.workspace_label.as_deref(), Some("x"));
    assert_eq!(LoadedWorkspace::empty(None).composer.workspace_label, None);
    let g = golden();
    assert!(id_of(&g.available_models) == ["mock-reasoning-pro", "mock-fast-mini"]);
    assert_eq!(g.composer.workspace_label.as_deref(), Some("home"));
    assert_eq!(g.composer.branch_label, None);
}
#[test]
fn parse_background_task_count_and_composer_tray_wiring() {
    crate::install_test_guards();
    let f = parse_background_task_counts;
    let map = |xs: &[(&str, usize)]| xs.iter().map(|(k, v)| ((*k).into(), *v)).collect();
    assert_eq!(f(&json!({})), HashMap::new());
    let r = json!({"live_work_roster": [{"session_id": "s1", "background": 1}, {"session_id": "s2", "background": 2}, {"session_id": "s2", "background": 1}, {"session_id": "s3", "background": 0}, {"background": 4}]});
    assert_eq!(f(&r), map(&[("s1", 1), ("s2", 3)]));
    let p = json!({"processes": [{"id": "index-compact-01", "session_id": "chat-bg-job", "status": "running"}, {"id": "p1", "session_id": "s1", "status": "running"}, {"id": "p2", "session_id": "s1", "status": "exited"}, {"id": "p3", "session_id": "s1", "status": "failed"}, {"id": "p4", "session_id": "s1"}, {"id": "p5", "status": "running"}, {"id": "p6", "session_id": "", "status": "running"}], "live_work_roster": [{"session_id": "s1", "background": 5}]});
    assert_eq!(f(&p), map(&[("chat-bg-job", 1), ("s1", 2)]));
    let e = json!({"processes": [], "live_work_roster": [{"session_id": "s1", "background": 2}]});
    assert_eq!(f(&e), HashMap::new());
    let is_bg = |w: &LoadedWorkspace, n| {
        w.composer.background_task_count == n && w.composer.show_status_grip == (n > 0)
    };
    let mut g = golden();
    assert!(is_bg(&LoadedWorkspace::empty(None), 0) && is_bg(&g, 0));
    for s in "chat-rich bot-chat-001 chat-bg-job missing chat-rich".split(' ') {
        g.select_session(Some(s), None);
        assert!(is_bg(&g, usize::from(s == "chat-bg-job")), "{s}");
    }
    g.select_session(None, None);
    let syn = json!({"agents": [{"name": "a", "is_default": true}], "sessions": [{"id": "chat-rich", "profile": "a", "source": "desktop"}, {"id": "chat-bg-job", "profile": "a", "source": "desktop"}], "processes": [{"id": "index-compact-01", "session_id": "chat-bg-job", "status": "running"}]});
    let mut sw = LoadedWorkspace::from_value(&syn).expect("syn");
    for s in ["chat-rich", "chat-bg-job"] {
        sw.select_session(Some(s), None);
        assert!(is_bg(&sw, usize::from(s == "chat-bg-job")), "{s}");
    }
    assert!(is_bg(&g, 0) && g.sessions["chat-rich"].started_at == Some(1_797_550_200));
}
#[test]
fn golden_needs_you_populates_apr_rich_001_and_scopes_to_session() {
    crate::install_test_guards();
    use wings_overview::model::NeedsYouItem;
    assert!(LoadedWorkspace::empty(None).overview.needs_you.is_empty());
    let mut ws = golden();
    assert!(ws.overview.needs_you.is_empty() && !ws.overview.shows_needs_you());
    let expected = NeedsYouItem {
        id: "apr_rich_001".to_owned(),
        kind: "approval".to_owned(),
        title: "Run synthetic workspace unit tests to verify filter changes.".to_owned(),
        subtitle: Some("cargo test --workspace".to_owned()),
        session_id: "chat-rich".to_owned(),
    };
    ws.select_session(Some("chat-rich"), None);
    assert!(ws.overview.shows_needs_you() && ws.overview.needs_you == vec![expected.clone()]);
    assert_eq!(ws.overview.needs_you[0].display_title(), expected.title);
    // Selecting the same agent preserves active-session needs_you; switching away clears it.
    assert!(
        ws.select_agent("primary-agent", None) && ws.overview.needs_you == vec![expected.clone()]
    );
    assert!(ws.select_agent("bot-agent", None) && ws.overview.needs_you.is_empty());
    // Other sessions on primary-agent and bot-agent stay empty.
    for sid in "chat-one-item chat-many-items bot-chat-001 missing-session".split(' ') {
        ws.select_session(Some(sid), None);
        assert!(ws.overview.needs_you.is_empty(), "expected empty for {sid}");
    }
    ws.select_session(Some("chat-rich"), None);
    assert_eq!(ws.overview.needs_you, vec![expected]);
    ws.select_session(None, None);
    assert!(ws.overview.needs_you.is_empty());
}
#[test]
fn needs_you_label_precedence_prompt_kinds_and_unscoped() {
    crate::install_test_guards();
    use crate::state_presets::{needs_you_for_session, parse_fixture_needs_you};
    let root = json!({
        "pending_approvals": {
            "s-target-path": {"request_id": "a1", "target": {"path": "/srv/out"}, "description": "desc"},
            "s-target-host": {"request_id": "a2", "target": {"host": "api.example.test"}, "description": "desc"},
            "s-access": {"request_id": "a3", "kind": "access", "path": "/srv/data", "command": "ls"},
            "s-network": {"request_id": "a4", "kind": "network", "host": "docs.example.test", "risk": "low"},
            "s-desc": {"request_id": "a5", "description": "  Run checks  ", "command": "cargo test", "risk": "low"},
            "s-cmd": {"request_id": "a6", "description": "   ", "command": "  cargo check  ", "risk": "medium"},
            "s-risk": {"request_id": "a7", "risk": "high"},
            "s-fallback": {"request_id": "a8"},
            "": {"request_id": "a-global", "description": "Install screen service"}
        },
        "pending_clarifies": {
            "s-desc": {"request_id": "c1", "questions": [{"question": "Pick target?"}]},
            "s-cmd": {"request_id": "c2", "question": "Canonical single?"},
            "s-risk": {"request_id": "c3", "questions": []}
        },
        "pending_sudo": {
            "s-desc": {"request_id": "u1", "description": "Unlock daemon", "command": "sudo systemctl start"},
            "s-cmd": {"request_id": "u2", "command": "sudo apt update"},
            "s-risk": {"request_id": "u3"}
        },
        "pending_secrets": {
            "s-desc": {"request_id": "k1", "prompt": "Enter API key", "env_var": "API_KEY"},
            "s-cmd": {"request_id": "k2", "envVar": "TOKEN_VAL"}
        }
    });
    let parsed = parse_fixture_needs_you(&root);
    let title_of = |sid: &str| parsed[sid][0].title.as_str();
    assert!(
        title_of("s-target-path") == "/srv/out" && title_of("s-target-host") == "api.example.test"
    );
    assert!(title_of("s-access") == "/srv/data" && title_of("s-network") == "docs.example.test");
    assert!(title_of("s-desc") == "Run checks" && title_of("s-cmd") == "cargo check");
    assert_eq!(parsed["s-desc"][0].subtitle.as_deref(), Some("cargo test"));
    assert!(title_of("s-risk") == "high" && title_of("s-fallback") == "Approval needed");
    // Order within a session: approval, clarify, sudo, secret; followed by unscoped `""`.
    let s_desc = needs_you_for_session(&parsed, Some("s-desc"));
    let summary: Vec<(&str, &str, &str)> = s_desc
        .iter()
        .map(|i| (i.kind.as_str(), i.id.as_str(), i.title.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("approval", "a5", "Run checks"),
            ("clarify", "c1", "Pick target?"),
            ("sudo", "u1", "Unlock daemon"),
            ("secret", "k1", "Enter API key"),
            ("approval", "a-global", "Install screen service"),
        ]
    );
    let (sc, sr) = (&parsed["s-cmd"], &parsed["s-risk"]);
    assert!(sc[1].title == "Canonical single?" && sc[2].title == "sudo apt update");
    assert!(sc[3].title == "TOKEN_VAL" && sr[1].title == "A question needs your answer");
    assert_eq!(sr[2].title, "Administrator password");
    // Deduplicates matching (kind, id) between active session and unscoped `""`.
    let dedup = parse_fixture_needs_you(&json!({
        "pending_approvals": {
            "s1": {"request_id": "dup", "description": "Session copy"},
            "": {"request_id": "dup", "description": "Global copy"}
        }
    }));
    let resolved = needs_you_for_session(&dedup, Some("s1"));
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].title, "Session copy");
}
#[test]
fn state_presets_match_ref_baseline_needs_you_matrix() {
    crate::install_test_guards();
    use crate::state_presets::{STATE_PRESET_IDS, apply_state_preset};
    use wings_ui::{Theme, ThemeMode};
    let mut ws = golden();
    let mut theme = Theme::dark();
    let mut shell = ws.initial_shell_state(ThemeMode::Dark);
    let with_approval: Vec<_> = "transcript-rich-dark transcript-rich-light \
        transcript-pr-hover-open transcript-linear-hover-open transcript-tool-row-expanded \
        composer-focused-attachments composer-effort-picker-open-dark \
        composer-effort-picker-open-light composer-model-picker-open-dark \
        composer-model-picker-open-light composer-more-menu-open command-palette-open \
        toast-visible light-mode-full-chat narrow-width-chat"
        .split_whitespace()
        .collect();
    let (ow, oe) = (
        [
            "composer-more-menu-open",
            "light-mode-full-chat",
            "narrow-width-chat",
        ],
        "overview-plain-agent-1-item overview-plain-agent-36-items overview-bot-agent-screen-off",
    );
    let overview_empty: Vec<_> = oe.split_whitespace().collect();
    for id in STATE_PRESET_IDS {
        assert!(apply_state_preset(&mut ws, &mut theme, &mut shell, id));
        let ny = &ws.overview.needs_you;
        if ow.contains(&id) {
            assert!(shell.overview_open, "{id} should have overview open");
        } else if overview_empty.contains(&id) {
            assert!(shell.overview_open && ny.is_empty(), "{id}");
        }
        if with_approval.contains(&id) {
            let want = "Run synthetic workspace unit tests to verify filter changes.";
            assert!(
                ny.len() == 1 && ny[0].id == "apr_rich_001" && ny[0].kind == "approval",
                "{id}"
            );
            assert!(
                ny[0].title == want && ny[0].session_id == "chat-rich",
                "{id}"
            );
        } else if id == "transcript-clarify-card" {
            let q = "Which layer should enforce the visibility filter?";
            assert!(
                ny.len() == 1 && ny[0].id == "clr_rich_001" && ny[0].kind == "clarify",
                "{id}"
            );
            assert_eq!(ny[0].title, q);
        } else {
            assert!(ny.is_empty(), "{id} should be empty");
        }
    }
}
#[test]
fn live_project_collects_active_tab_needs_you_for_profile() {
    crate::install_test_guards();
    use crate::{live_client::LiveState, live_project::project_client};
    use crate::{state_presets::collect_client_needs_you, upstream::GatewayPortalUpstream};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::{Client, Tab};
    use wings_shell::model::ShellState;
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = ShellState::default();
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.overview.needs_you.is_empty());
    client.tabs[0].chat.stored = "chat-rich".to_owned();
    client.tabs[0].chat.ask(
        json!(99),
        None,
        true,
        json!({
            "request_id": "apr_rich_001",
            "command": "cargo test --workspace",
            "description": "Run synthetic workspace unit tests to verify filter changes.",
            "risk": "low"
        }),
    );
    // Refreshes even without bumping timeline_revision or approval_revision.
    project_client(&client, &mut live, &mut ws, &mut shell);
    let ny = &ws.overview.needs_you;
    let n0 = &ny[0];
    assert!(ny.len() == 1 && n0.id == "apr_rich_001" && n0.kind == "approval");
    assert_eq!(
        n0.title,
        "Run synthetic workspace unit tests to verify filter changes."
    );
    assert!(
        n0.subtitle.as_deref() == Some("cargo test --workspace") && n0.session_id == "chat-rich"
    );
    assert!(collect_client_needs_you(&client, "bot-agent").is_empty());
    // Switching to another tab on the same profile does not leak chat-rich's approval.
    let mut other = Tab::new(1);
    other.chat.stored = "chat-one-item".to_owned();
    client.tabs.push(other);
    client.selected = 1;
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.overview.needs_you.is_empty());
    // Approval precedes clarify; only the head approval is emitted (matching prompts.ts queue[0]).
    let t1 = &mut client.tabs[1].chat;
    t1.ask(
        json!("clr_001"),
        Some(1),
        false,
        json!({"prompt_id": "clr_001", "question": "Proceed with deploy?"}),
    );
    t1.ask(
        json!("apr_002"),
        None,
        true,
        json!({"kind": "network", "host": "api.example.test"}),
    );
    t1.ask(
        json!("apr_003"),
        None,
        true,
        json!({"description": "Queued second approval"}),
    );
    project_client(&client, &mut live, &mut ws, &mut shell);
    let summary: Vec<_> = ws
        .overview
        .needs_you
        .iter()
        .map(|i| (&*i.kind, &*i.id, &*i.title))
        .collect();
    let want = vec![
        ("approval", "apr_002", "api.example.test"),
        ("clarify", "clr_001", "Proceed with deploy?"),
    ];
    assert_eq!(summary, want);
    client.tabs.clear();
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.overview.needs_you.is_empty());
}
#[test]
fn sidebar_agent_maps_populate_non_selected_and_keep_active_mutable() {
    crate::install_test_guards();
    use crate::state_presets::apply_state_preset;
    use wings_sidebar::model::SidebarAction;
    use wings_ui::{Theme, ThemeMode};
    let mut ws = golden();
    // Primary agent stays on `projects`/`clusters`; non-selected agents fill `agent_*` maps.
    assert!(!ws.sidebar.agent_projects.contains_key("primary-agent"));
    assert!(!ws.sidebar.agent_clusters.contains_key("primary-agent"));
    let bot = &ws.sidebar.agent_clusters["bot-agent"];
    let bot_titles: Vec<_> = bot.iter().map(|c| c.parent.title.as_str()).collect();
    assert_eq!(
        bot_titles,
        vec!["Screen status check", "Browser smoke queue"]
    );
    assert_eq!(
        ws.sidebar.visible_clusters_for("bot-agent", false).0.len(),
        2
    );
    // Expanding alpha-core via ToggleProject or preset still works cleanly.
    let (mut theme, mut shell) = (Theme::dark(), ws.initial_shell_state(ThemeMode::Dark));
    let id = "sidebar-project-expanded-dark";
    assert!(apply_state_preset(&mut ws, &mut theme, &mut shell, id));
    let visible_projects = ws.sidebar.visible_projects_for("primary-agent", true);
    let (pid, p0) = (visible_projects[0].id.clone(), &visible_projects[0]);
    assert!(p0.expanded && p0.name == "alpha-core");
    assert!(ws.sidebar.apply(SidebarAction::ToggleProject(pid)));
    assert!(!ws.sidebar.visible_projects_for("primary-agent", true)[0].expanded);
    // Switching active agent to bot-agent exposes primary-agent's projects inline.
    assert!(ws.select_agent("bot-agent", Some(&mut shell)));
    assert!(!ws.sidebar.agent_clusters.contains_key("bot-agent"));
    assert_eq!(
        ws.sidebar
            .visible_projects_for("primary-agent", false)
            .len(),
        5
    );
}
#[test]
fn idle_status_bar_cwd_mode_label_and_live_approval_mode() {
    crate::install_test_guards();
    use crate::live_project_rows::build_live_status_bar;
    use wings_protocol::core::Phase;
    use wings_ui::ThemeMode;
    let ws = golden();
    let sb = ws.initial_shell_state(ThemeMode::Dark).status_bar;
    assert!(sb.cwd.as_deref() == Some("/srv/workspaces/home") && !sb.approvals_off);
    assert_eq!(sb.mode_label.as_deref(), Some("Manual"));
    let rich = ws.build_status_bar(Some("chat-rich"));
    assert!(rich.cwd.as_deref() == Some("/srv/workspaces/home"));
    assert_eq!(rich.mode_label.as_deref(), Some("Manual"));
    let mut client = live_client();
    // Offline/unread: never fabricate an approval mode before read.
    assert_eq!(build_live_status_bar(&client, "h").mode_label, None);
    client.phase = Phase::Online;
    assert!(build_live_status_bar(&client, "h").approvals_unread);
    client.approval_mode = Some("Manual");
    let manual = build_live_status_bar(&client, "h");
    assert!(manual.mode_label.as_deref() == Some("Manual") && !manual.approvals_off);
    client.approval_mode = Some("Off");
    let off = build_live_status_bar(&client, "h");
    assert!(off.mode_label.as_deref() == Some("Off") && off.approvals_off);
}
#[test]
fn toast_floor_height_and_toast_visible_preset() {
    crate::install_test_guards();
    use crate::live_project_rows::docked_toast_floor_height;
    use crate::state_presets::apply_state_preset;
    use wings_shell::model::ToastTone;
    use wings_ui::{Theme, ThemeMode};
    let f = docked_toast_floor_height;
    assert!(f(true, 0, false).is_none() && f(true, 2, true).is_none());
    assert!(f(false, 0, false) == Some(123.0) && f(false, 1, false) == Some(149.0));
    assert!(f(false, 0, true) == Some(152.0) && f(false, 1, true) == Some(178.0));
    let (mut ws, mut theme) = (golden(), Theme::dark());
    let mut sh = ws.initial_shell_state(ThemeMode::Dark);
    assert!(apply_state_preset(
        &mut ws,
        &mut theme,
        &mut sh,
        "toast-visible"
    ));
    assert!(ws.composer.background_task_count == 0 && sh.toasts.len() == 1);
    assert!(sh.toasts[0].tone == ToastTone::Success && sh.toasts[0].title == "Copied");
    assert_eq!(
        sh.toasts[0].message.as_deref(),
        Some("/srv/workspaces/alpha-core")
    );
}
#[test]
fn overview_status_label_priority_matches_offline_needs_you_working_ready() {
    crate::install_test_guards();
    use crate::{live_client::LiveState, live_project::project_client};
    use crate::{live_project_rows::overview_status_label as f, upstream::GatewayPortalUpstream};
    use wings_protocol::core::{Client, Phase, Tab};
    use wings_protocol::sidebar_model::SessionDotState::*;
    let (ny, bg, st) = ("Needs you", "Running in background", "Still working");
    let ok = |r, n, d, g, w| f(r, n, d, g) == w;
    assert!(ok(false, true, NeedsInput, true, "Offline") && ok(true, true, Working, true, ny));
    assert!(ok(true, false, NeedsInput, true, ny) && ok(true, false, Working, true, "Working"));
    assert!(ok(true, false, Stalled, true, st) && ok(true, false, Background, false, bg));
    assert!(ok(true, false, Delegating, false, bg) && ok(true, false, Idle, true, bg));
    assert!(ok(true, false, Idle, false, "Ready"));
    let mut lw = LoadedWorkspace::empty(None);
    assert!(lw.overview.agent.status_label == "Offline" && !lw.overview.agent.is_busy);
    let mut ws = golden();
    assert!(ws.overview.agent.status_label == "Ready" && !ws.overview.agent.is_busy);
    // Golden mirrors `mock_gateway.mjs:3282-3297` per-session `process.list` (`ref28-w48`).
    let mut sel = |s, l, b| {
        ws.select_session(s, None);
        let a = &ws.overview.agent;
        assert!(a.status_label == l && a.is_busy == b, "{s:?}: {a:?}");
    };
    sel(Some("chat-rich"), ny, false);
    sel(Some("chat-branch-child-working"), "Working", true);
    sel(Some("chat-bg-job"), bg, true);
    for s in "chat-many-items chat-one-item bot-chat-001".split(' ') {
        sel(Some(s), "Ready", false);
    }
    sel(None, "Ready", false);
    let q = json!({"agents":[{"name":"a","is_default":true}],"sessions":[{"id":"s1","profile":"a","source":"desktop"}]});
    let mut quiet = LoadedWorkspace::from_value(&q).expect("quiet");
    quiet.select_session(Some("s1"), None);
    assert!(quiet.overview.agent.status_label == "Ready" && !quiet.overview.agent.is_busy);
    let (mut c, mut sh) = (live_client(), Default::default());
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let mut step = |c: &Client, w: &str| {
        project_client(c, &mut live, &mut lw, &mut sh);
        assert_eq!(lw.overview.agent.status_label, w);
    };
    step(&c, "Offline");
    (c.phase, c.tabs[0].chat.stored) = (Phase::Online, "s1".into());
    step(&c, "Ready");
    let r = json!({"processes":[{"id":"p1","status":"running"}]});
    let e = json!({"processes":[]});
    c.tabs[0].chat.status_stack.apply_process_list(&r);
    step(&c, bg);
    c.tabs[0].chat.busy = true;
    step(&c, "Working");
    let mut s2 = Tab::new(1);
    (s2.chat.stored, s2.chat.busy, c.tabs[0].chat.busy) = ("s2".into(), true, false);
    c.tabs.push(s2);
    c.tabs[0].chat.status_stack.apply_process_list(&e);
    step(&c, "Ready");
    c.live_work_roster.entry("s1".into()).or_default().subagents = 1;
    step(&c, bg);
    let t = &mut c.tabs[0].chat;
    t.ask(json!("a1"), None, true, json!({"command":"ls"}));
    step(&c, ny);
}
fn live_client() -> wings_protocol::core::Client {
    wings_protocol::core::Client::new(tokio::sync::mpsc::unbounded_channel().0)
}
#[test]
fn agent_projects_expand_state_persists_across_sync_and_live_project() {
    crate::install_test_guards();
    use crate::{live_client::LiveState, live_project::project_client};
    use crate::{live_project_rows::sync_sidebar_agent_maps, upstream::GatewayPortalUpstream};
    use wings_protocol::{core::Phase, core::mentions::RosterAgent, sidebar_model::PortalProject};
    use wings_sidebar::model::{ProjectRowModel, SidebarAction, SidebarState};
    let base = LoadedWorkspace::empty(None).agents[0].clone();
    let mk = |p: &str| {
        let (mut a, mut pr) = (base.clone(), ProjectRowModel::default());
        (a.card.profile, pr.id, pr.name) = (p.into(), "p-shared".into(), "Shared".into());
        a.projects = vec![pr];
        a
    };
    let agents = [mk("default"), mk("bot"), mk("ops")];
    let mut sb = SidebarState::default();
    sync_sidebar_agent_maps(&mut sb, &agents, "default");
    sb.agent_projects.get_mut("bot").unwrap()[0].expanded = true;
    sync_sidebar_agent_maps(&mut sb, &agents, "default");
    assert!(sb.agent_projects["bot"][0].expanded && !sb.agent_projects["ops"][0].expanded);
    let mut c = live_client();
    let mut l = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut w, mut sh) = (LoadedWorkspace::empty(None), Default::default());
    let ra = |s: &str| RosterAgent::from_name(s.into());
    let tog = SidebarAction::ToggleProject;
    (c.phase, c.roster_rows) = (Phase::Online, vec![ra("default"), ra("bot")]);
    let mut pp = PortalProject::default();
    (pp.id, pp.profile, pp.name) = ("p-bot".into(), Some("bot".into()), "BotProj".into());
    l.cached_projects.insert("bot".into(), vec![pp]);
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(!w.sidebar.agent_projects["bot"][0].expanded);
    assert!(w.sidebar.apply(tog("p-bot".into())));
    project_client(&c, &mut l, &mut w, &mut sh);
    let b = &w.sidebar.agent_projects["bot"][0];
    assert!(b.expanded && w.agent("bot").unwrap().projects[0].expanded);
    assert!(w.sidebar.apply(tog("p-bot".into())));
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(!w.sidebar.agent_projects["bot"][0].expanded);
}
#[test]
fn build_roster_snapshot_matches_desktop_roster_shape() {
    crate::install_test_guards();
    use crate::live_project_rows::build_roster_snapshot as snap;
    use wings_protocol::{api::Connection, core::Phase, core::mentions::RosterAgent};
    let mut c = live_client();
    let (a, s) = snap(&c);
    let loc =
        |r| json!([{"connectionId":"local","label":"This device","kind":"local","reachable":r}]);
    assert!(a == json!([]) && s == loc(false));
    c.phase = Phase::Online;
    let (a, s) = snap(&c);
    let def = json!([{"connectionId":"local","connectionKind":"local","connectionLabel":"This device","profile":"default","targetProfile":"default","handle":"default","reachable":true}]);
    assert!(s == loc(true) && a == def);
    c.phase = Phase::Setup;
    let mut conn = Connection::default();
    (conn.url, conn.profile) = ("https://gw.example.test/api/".into(), "default".into());
    c.connect(conn);
    c.phase = Phase::Online;
    let ra = |n: &str| RosterAgent::from_name(n.into());
    let mut p0 = ra("default");
    (p0.display_name, p0.ui_title) = ("Hermes".into(), "Primary".into());
    c.roster_rows = vec![p0, ra("atlas"), ra("atlas"), ra("  ")];
    let (a, s) = snap(&c);
    let (xs, url) = (a.as_array().unwrap(), "https://gw.example.test/api");
    let ws = json!({"connectionId":"local","label":url,"kind":"remote","reachable":true});
    assert!(xs.len() == 2 && s[0] == ws);
    assert!(xs[0]["connectionKind"] == "remote" && xs[0]["connectionLabel"] == url);
    assert!(xs[0]["profileMetadata"] == json!({"display_name":"Hermes","title":"Primary"}));
    assert!(xs[1]["profile"] == "atlas" && xs[1]["handle"] == "atlas");
    assert!(xs[1].get("profileMetadata").is_none());
    (c.phase, c.recovery.reason) = (Phase::Lost, "dial failed".into());
    let (_, s) = snap(&c);
    assert!(s[0]["reachable"] == false && s[0]["error"] == "dial failed");
}
#[test]
fn live_extra_palette_commands_and_explicit_online_overview_status() {
    crate::install_test_guards();
    use crate::fixture_loader::live_extra_palette_commands as extra;
    use crate::upstream::GatewayPortalUpstream;
    use crate::{live_client::LiveState, live_project::project_client};
    use wings_protocol::core::Phase;
    let (off, on) = (extra(false), extra(true));
    assert!(off.len() == 7 && on.len() == 8 && off.iter().all(|c| c.id != "cmd:disconnect"));
    let got: Vec<_> = on.iter().map(|c| (&*c.id, &*c.label)).collect();
    let want = [
        ("cmd:connect", "Connect to server…"),
        ("cmd:disconnect", "Disconnect"),
        ("cmd:connections", "Connection settings"),
        ("cmd:rename-server", "Set server display name…"),
        ("cmd:toggle-theme", "Toggle light / dark mode"),
        ("cmd:skin-portal", "Skin: Portal"),
        ("cmd:skin-noir", "Skin: Noir"),
        ("cmd:skin-mono", "Skin: Mono"),
    ];
    let mut w = LoadedWorkspace::empty(None);
    let defs = w.default_commands();
    let new = defs.iter().find(|c| c.id == "new-chat").unwrap();
    assert!(got == want && base_commands().len() == 10 && new.label == "New chat");
    assert!(defs.iter().all(|c| !c.id.starts_with("cmd:")));
    let (mut c, mut sh) = (live_client(), Default::default());
    let mut l = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    w.overview.agent.status_label = "Hors ligne".into();
    w.sync_overview_status();
    assert_eq!(w.overview.agent.status_label, "Offline");
    w.is_online = true;
    w.sync_overview_status();
    assert_eq!(w.overview.agent.status_label, "Ready");
    c.phase = Phase::Connecting;
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(!w.is_online && w.overview.agent.status_label == "Offline");
}
#[test]
fn fixture_git_strip_hidden_outside_git_repos_and_shown_in_repos() {
    crate::install_test_guards();
    use crate::state_presets::{STATE_PRESET_IDS, apply_state_preset as apply};
    use wings_ui::{Theme, ThemeMode};
    let (mut ws, mut theme) = (golden(), Theme::dark());
    let mut sh = ws.initial_shell_state(ThemeMode::Dark);
    let no_br = |w: &LoadedWorkspace, s: &wings_shell::model::ShellState| {
        w.composer.branch_label.is_none() && s.status_bar.branch.is_none()
    };
    for id in STATE_PRESET_IDS {
        assert!(
            apply(&mut ws, &mut theme, &mut sh, id) && no_br(&ws, &sh),
            "{id}"
        );
    }
    let nr = [
        (Some("chat-rich"), "home"),
        (Some("chat-many-items"), "home"),
        (Some("chat-one-item"), "home"),
        (Some("bot-chat-001"), "bot-home"),
        (None, "home"),
    ];
    for (sid, tail) in nr {
        ws.select_session(sid, Some(&mut sh));
        assert!(
            ws.composer.workspace_label.as_deref() == Some(tail) && no_br(&ws, &sh),
            "{sid:?}"
        );
    }
    assert_eq!(sh.status_bar.cwd.as_deref(), Some("/srv/workspaces/home"));
    ws.select_session(Some("chat-alpha-core-03"), Some(&mut sh));
    let cp = &ws.composer;
    assert!(
        cp.workspace_label.as_deref() == Some("alpha-core")
            && cp.branch_label.as_deref() == Some("main")
    );
    let _ = ws.branch_session(Some("chat-alpha-core-03"), None, Some(&mut sh));
    assert_eq!(ws.composer.branch_label.as_deref(), Some("main"));
    ws.select_session(Some("chat-rich"), Some(&mut sh));
    assert!(ws.composer.branch_label.is_none());
    let _ = ws.branch_session(Some("chat-rich"), None, Some(&mut sh));
    assert!(ws.composer.branch_label.is_none());
    let fx = json!({"agents": [{"name": "a", "is_default": true}], "sessions": [
        {"id": "null-root", "cwd": "/srv/workspaces/notes", "project_id": "p", "git_repo_root": null, "git_branch": "stale"},
        {"id": "blank-root", "cwd": "/srv/workspaces/r", "git_repo_root": "  ", "git_branch": "stale"},
        {"id": "detached", "cwd": "/srv/workspaces/repo", "project_id": "", "git_repo_root": "/srv/workspaces/repo", "git_branch": "feat/ok"},
        {"id": "blank-cwd", "cwd": "  ", "git_repo_root": "/srv/workspaces/repo", "git_branch": "stale"},
        {"id": "loose-home", "cwd": "/srv/workspaces/home", "git_branch": "stale"},
        {"id": "dup-ok", "cwd": "/srv/workspaces/repo", "git_repo_root": null, "git_branch": "stale"},
        {"id": "dup-ok", "cwd": "/srv/workspaces/repo", "git_repo_root": "/srv/workspaces/repo", "git_branch": "main"},
        {"id": "dup-no", "cwd": "/srv/workspaces/repo", "git_repo_root": "/srv/workspaces/repo", "git_branch": "main"},
        {"id": "dup-no", "cwd": "/srv/workspaces/repo", "git_repo_root": null, "git_branch": "stale"}
    ]});
    let mut syn = LoadedWorkspace::from_value(&fx).expect("syn");
    for pair in "null-root: blank-root: detached:feat/ok blank-cwd: loose-home: dup-ok:main dup-no:"
        .split(' ')
    {
        let (sid, raw) = pair.split_once(':').unwrap();
        syn.select_session(Some(sid), None);
        assert_eq!(
            syn.composer.branch_label.as_deref(),
            (!raw.is_empty()).then_some(raw),
            "{sid}"
        );
    }
}
#[test]
fn load_from_path_enforces_regular_file_and_size_cap() {
    crate::install_test_guards();
    use crate::fixture_loader::MAX_FIXTURE_BYTES;
    use std::{fs, path::Path, time::SystemTime as T};
    let ns = T::now().duration_since(T::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("wings-fx-{}-{ns}", std::process::id()));
    let real = dir.join("real");
    fs::create_dir_all(&real).unwrap();
    let (ok, bad, big) = (real.join("o"), real.join("b"), real.join("g"));
    fs::write(&ok, r#"{"agents":[],"sessions":[]}"#).unwrap();
    fs::write(&bad, [0xff, 0xfe]).unwrap();
    let f = fs::File::create(&big).unwrap();
    f.set_len(MAX_FIXTURE_BYTES + 1).unwrap();
    let load = LoadedWorkspace::load_from_path;
    assert!(load(&ok).is_ok() && load(Path::new("../../fixtures/golden-state.json")).is_ok());
    assert!(load(&real).unwrap_err().contains("not a regular file"));
    assert!(load(&big).unwrap_err().contains("exceeds"));
    let e = load(&bad).unwrap_err();
    assert!(e.contains("failed to read fixture") && e.contains("utf-8"));
    #[cfg(unix)]
    {
        let (via, ln, p) = (dir.join("v"), dir.join("l"), real.join("p"));
        std::os::unix::fs::symlink(&real, &via).unwrap();
        std::os::unix::fs::symlink(&ok, &ln).unwrap();
        let st = std::process::Command::new("mkfifo")
            .arg(&p)
            .status()
            .unwrap();
        assert!(st.success() && load(&via.join("o")).is_ok());
        assert!(load(&ln).unwrap_err().contains("not a regular file"));
        assert!(load(&p).unwrap_err().contains("not a regular file"));
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn fixture_preview_relative_times_and_fallback() {
    crate::install_test_guards();
    let ws = golden();
    let t = &ws.transcript;
    let pr = |k| &t.lookup_pr_preview(k).unwrap().updated_at;
    let lin = t.lookup_linear_preview("acme/ENG-418").unwrap();
    assert_eq!(pr("acme/widget-app#252"), "3 hr. ago");
    assert_eq!(pr("acme/widget-app#261"), "45 min. ago");
    assert_eq!(lin.updated_at, "2 hr. ago");
    let raw = json!({"github_prs":{"k":{"owner":"o","repo":"r","number":1,"state":"open","title":"t","updatedAt":"custom"}},"linear_issues":{"k":{"identifier":"I-1","title":"t","stateType":"started","updatedAt":"3 hr. ago"}}});
    assert_eq!(parse_pr_previews(&raw, 0)["k"].updated_at, "custom");
    assert_eq!(parse_linear_previews(&raw, 0)["k"].updated_at, "3 hr. ago");
    let clr = parse_tool_call(&json!({"function": {"name": "clarify"}}), 0);
    assert!(clr.title == "Asked a question" && clr.count_label.is_none());
    let mut rich = ws;
    rich.select_session(Some("chat-rich"), None);
    let tc = |id| {
        let mut it = rich.transcript.messages.iter().flat_map(|m| &m.tool_calls);
        it.find(|t| t.id == id)?.count_label.as_deref()
    };
    assert!(tc("call_rich_clarify_2") == Some("1 item") && tc("call_rich_read_1").is_none());
    let a1 = r#"{"answers":[{"id":"a"}]}"#;
    let a2 = r#"{"answers":[{"id":"a"},{"id":"b"}]}"#;
    let spec = json!({"id":"c","function":{"name":"clarify"}});
    for (body, err, want) in [
        (json!(a2), false, Some("2 items")),
        (json!(r#"{"answers":[]}"#), false, None),
        (json!(a1), true, None),
        (json!("Found 3 items"), false, None),
        (json!({"answers": [{"id": "a"}]}), false, Some("1 item")),
    ] {
        let mut ms = [TranscriptMessage::default()];
        ms[0].tool_calls.push(parse_tool_call(&spec, 0));
        let ev = json!({"tool_call_id":"c","content":body,"is_error":err});
        fold_tool_result(&mut ms, &ev);
        assert_eq!(ms[0].tool_calls[0].count_label.as_deref(), want);
    }
}
#[gpui::test]
fn tool_card_mounts_count_label_only_when_done_and_non_empty(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    use ToolCallStatus as S;
    use gpui::{Context, IntoElement, Render, Window, px, size};
    struct V(ToolCallItem);
    impl Render for V {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let th = wings_ui::Theme::dark();
            wings_transcript::cards::render_tool_card(&self.0, &th, |_, _, _| {})
        }
    }
    let mut shown = |st, count: Option<&str>, exp| {
        let mut it = ToolCallItem::default();
        (it.id, it.name, it.title) = ("c".into(), "clarify".into(), "Asked a question".into());
        (it.count_label, it.status, it.expanded) = (count.map(str::to_owned), st, exp);
        let win = cx.open_window(size(px(400.0), px(120.0)), |_, _| V(it));
        let mut vx = gpui::VisualTestContext::from_window(win.into(), cx);
        vx.update(|w, a| (w.refresh(), w.draw(a).clear(a)));
        vx.debug_bounds("transcript-tool-count").is_some()
    };
    assert!(shown(S::Done, Some("1 item"), false) && shown(S::Done, Some("1 item"), true));
    assert!(!shown(S::Running, Some("1 item"), false) && !shown(S::Error, Some("1 item"), false));
    assert!(!shown(S::Done, Some("  "), false) && !shown(S::Done, None, false));
}
