use super::*;

fn row(id: &str, ts: f64) -> SidebarSession {
    SidebarSession {
        id: id.into(),
        profile: Some("primary-agent".into()),
        source: "desktop".into(),
        last_active: Some(ts),
        started_at: ts - 60.0,
        message_count: 2,
        ..Default::default()
    }
}

#[test]
fn counts_projects_and_pins() {
    let usage = HashMap::from([("primary-agent".into(), 138)]);
    assert_eq!(
        agent_chat_count("primary-agent", 50, true, &usage),
        AgentChatCount {
            value: 138,
            more: false,
        }
    );
    assert_eq!(
        agent_chat_count("primary-agent", 142, false, &usage).value,
        142
    );
    let trunc = agent_chat_count("other", 73, true, &usage);
    assert_eq!(trunc.value, 50);
    assert!(trunc.more);
    assert_eq!(agent_chat_count("other", 12, true, &usage).value, 12);

    let p1 = PortalProject {
        id: "p1".into(),
        profile: Some("primary-agent".into()),
        slug: "alpha".into(),
        name: "alpha".into(),
        ..Default::default()
    };
    let p2 = PortalProject {
        id: "p2".into(),
        profile: Some("primary-agent".into()),
        archived: true,
        ..Default::default()
    };
    let mut rows = [row("s1", 10.0), row("s2", 9.0), row("s3", 8.0)];
    for r in &mut rows {
        r.project_id = Some("p1".into());
    }
    rows[1].pinned = true;
    rows[2].archived = true;
    let active = active_portal_projects(&[p1, p2], &rows, Some("primary-agent"), None);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].visible_count, 1);

    let pinned = build_pinned_entries(&rows, &HashMap::new(), &HashMap::new(), 1_000);
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].session.id, "s2");
    assert_eq!(pinned[0].source, "desktop");
    assert!(!pinned[0].is_branch_child);
}

#[test]
fn branch_grouping_keep_and_unread() {
    let parent = row("p", 100.0);
    let idle = row("i", 500.0);
    let mut child = row("c", 900.0);
    child.branched_from = Some("p".into());
    let mut list = vec![parent, idle, child];
    let mut dots = HashMap::new();
    sort_portal_sessions(&mut list, SessionOrdering::Updated, &dots);

    let floated = group_portal_branches(&list, None, &GroupBranchesOptions::default());
    assert_eq!(floated[0].parent.id, "p");
    assert!(!keep_cluster(&floated[0], &dots, None));
    dots.insert("c".into(), SessionDotState::Working);
    assert!(keep_cluster(&floated[0], &dots, None));

    let opt = GroupBranchesOptions {
        preserve_order: true,
        searching: false,
    };
    assert_eq!(group_portal_branches(&list, None, &opt)[0].parent.id, "i");
    assert!(!SessionDotState::NeedsInput.shows_running_arc());
    assert!(SessionDotState::NeedsInput.has_live_turn());
    assert_eq!(branch_depth_attr(0), None);
    assert_eq!(branch_depth_attr(7), Some(MAX_BRANCH_INDENT_DEPTH));

    let mut u = row("u", 10.0);
    u.unread = true;
    dots.insert("u".into(), SessionDotState::Idle);
    assert!(!resolve_unread(&u, &dots, None, 1_000, None));
    dots.insert("u".into(), SessionDotState::Unread);
    assert!(resolve_unread(&u, &dots, None, 1_000, None));
    dots.remove("u");
    let guard = UnreadWrite {
        at_ms: 900,
        value: false,
        pending: false,
        owner: None,
    };
    assert!(!resolve_unread(&u, &dots, Some(&guard), 1_000, None));
    assert!(resolve_unread(
        &u,
        &dots,
        Some(&guard),
        1_000 + UNREAD_WRITE_GUARD_MS,
        None,
    ));
}

#[test]
fn excludes_auto_and_home_projects_from_projects_tree_and_keeps_empty_explicit() {
    let raw = serde_json::json!([
        {"id": "__no_project__", "label": "Home", "isNoProject": true, "sessionCount": 12},
        {"id": "/srv/work/auto-repo", "label": "auto-repo", "isAuto": true, "sessionCount": 3},
        {"id": "/srv/work/empty-scan", "label": "empty-scan", "isAuto": true, "sessionCount": 0},
        {"id": "p_1", "label": "Explicit One", "path": "/srv/work/one", "sessionCount": 8, "sessionIds": ["s1", "s2", "s3"]},
        {"id": "p_empty", "label": "Explicit Empty", "sessionCount": 0, "sessionIds": []},
        {"id": "p_arch", "label": "Archived", "archived": true, "sessionCount": 4},
        {"id": "__no_project__", "label": "HomeWithoutFlag", "sessionCount": 1}
    ]);
    let projects: Vec<PortalProject> = serde_json::from_value(raw).expect("parse tree nodes");
    let mut s1 = SidebarSession {
        id: "s1".into(),
        pinned: true,
        ..Default::default()
    };
    let mut s2 = SidebarSession {
        id: "s2".into(),
        project_id: Some(String::new()),
        ..Default::default()
    };
    let mut s3 = SidebarSession {
        id: "s3".into(),
        ..Default::default()
    };
    s1.profile = Some("default".into());
    s2.profile = Some("default".into());
    s3.profile = Some("default".into());

    let active = active_portal_projects(&projects, &[s1, s2, s3], Some("default"), None);
    let ids: Vec<&str> = active.iter().map(|a| a.project.id.as_str()).collect();
    assert_eq!(ids, vec!["p_1", "p_empty"]);
    assert_eq!(active[0].project.name, "Explicit One");
    // 8 backend - 1 pinned (s1) - 1 detached (s2) = 6.
    assert_eq!(active[0].visible_count, 6);
    assert_eq!(active[1].visible_count, 0);
}

#[test]
fn deserializes_nullable_and_integer_session_fields_and_merges_without_non_explicit() {
    let raw = serde_json::json!({
        "id": "s-rich",
        "title": "Rich row",
        "source": null,
        "started_at": null,
        "last_active": 500.0,
        "message_count": null,
        "is_active": null,
        "running": null,
        "pinned": 1,
        "unread": null,
        "archived": 0,
        "hidden": null,
        "is_internal_child": null,
        "provisional": null,
        "project_id": "p_1",
        "parent_session_id": "s-parent",
        "cwd": "/srv/work/one",
        "git_branch": "feat/live"
    });
    let rich: SidebarSession = serde_json::from_value(raw).expect("deserialize nullable row");
    assert!(rich.pinned && !rich.archived && !rich.unread);
    assert_eq!(rich.git_branch.as_deref(), Some("feat/live"));

    let compact = SidebarSession {
        id: "s-rich".into(),
        profile: Some("default".into()),
        last_active: Some(100.0),
        ..Default::default()
    };
    let detached = SidebarSession {
        id: "s-detached".into(),
        profile: Some("default".into()),
        project_id: Some(String::new()),
        ..Default::default()
    };
    let from_tree = SidebarSession {
        id: "s-tree".into(),
        profile: Some("default".into()),
        ..Default::default()
    };
    let mut core = vec![compact, detached, from_tree];
    let projects = vec![
        PortalProject {
            id: NO_PROJECT_ID.into(),
            is_no_project: true,
            ..Default::default()
        },
        PortalProject {
            id: "/srv/auto".into(),
            is_auto: true,
            ..Default::default()
        },
        PortalProject {
            id: "p_1".into(),
            session_ids: vec!["s-detached".into(), "s-tree".into()],
            ..Default::default()
        },
    ];
    let mut cached = HashMap::new();
    cached.insert(
        ("default".into(), NO_PROJECT_ID.into()),
        vec![row("s-home-only", 900.0)],
    );
    cached.insert(
        ("default".into(), "/srv/auto".into()),
        vec![row("s-auto-only", 900.0)],
    );
    cached.insert(("default".into(), "p_1".into()), vec![rich]);

    merge_explicit_project_sessions(&mut core, &projects, &cached, "default", |_| {});
    let ids: Vec<&str> = core.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["s-rich", "s-detached", "s-tree"]);
    assert_eq!(core[0].project_id.as_deref(), Some("p_1"));
    assert_eq!(core[0].parent_session_id.as_deref(), Some("s-parent"));
    assert_eq!(core[0].last_active, Some(500.0));
    assert!(core[0].pinned);
    assert_eq!(core[0].git_branch.as_deref(), Some("feat/live"));
    // Explicit detach sentinel "" is preserved.
    assert_eq!(core[1].project_id.as_deref(), Some(""));
    // Absent project_id is backfilled from explicit project's sessionIds.
    assert_eq!(core[2].project_id.as_deref(), Some("p_1"));
}

#[test]
fn turn_activity_ordering_ties_drafts_archived_and_project_page() {
    let mut a = row("a", 100.0);
    a.started_at = 50.0;
    let mut b = row("b", 90.0);
    b.started_at = 60.0;
    let mut draft = row("d", 1.0);
    draft.provisional = true;
    let mut arch = row("z", 9_999.0);
    arch.archived = true;
    let mut list = vec![b.clone(), arch.clone(), a.clone(), draft.clone()];
    let listed: HashSet<String> = [a.row_key(), b.row_key()].into_iter().collect();
    let mut tracker = TurnActivityTracker::default();
    let sigs = [LiveTurnSignal {
        session_id: "b",
        admission_id: Some("adm-1"),
        turn_started_at: Some(90.0),
        send_activity: None,
    }];
    assert!(tracker.reconcile(&list, &listed, &sigs).is_empty());
    // Tool write advances b.last_active to 500, but its pinned turn rank stays at 90.
    list[0].last_active = Some(500.0);
    let turns = tracker.reconcile(&list, &listed, &sigs);
    sort_portal_sessions_with_turns(&mut list, SessionOrdering::Updated, &HashMap::new(), &turns);
    let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["d", "a", "b", "z"]);

    // New admission unpins and advances rank to send_activity.
    let next_sigs = [LiveTurnSignal {
        session_id: "b",
        admission_id: Some("adm-2"),
        turn_started_at: Some(600.0),
        send_activity: Some(600.0),
    }];
    let next_turns = tracker.reconcile(&list, &listed, &next_sigs);
    sort_portal_sessions_with_turns(
        &mut list,
        SessionOrdering::Updated,
        &HashMap::new(),
        &next_turns,
    );
    let ids2: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids2, vec!["d", "b", "a", "z"]);

    // Tie-break: started_at desc, then durable pin_id asc.
    let mut t1 = row("tip-z", 200.0);
    t1.started_at = 100.0;
    t1.lineage_root_id = Some("root-a".into());
    let mut t2 = row("tip-a", 200.0);
    t2.started_at = 100.0;
    t2.lineage_root_id = Some("root-b".into());
    let mut t3 = row("newer-start", 200.0);
    t3.started_at = 150.0;
    let mut tied = vec![t2, t1, t3];
    sort_portal_sessions(&mut tied, SessionOrdering::Updated, &HashMap::new());
    let tied_ids: Vec<&str> = tied.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(tied_ids, vec!["newer-start", "tip-z", "tip-a"]);

    // Paged project chat stays behind main while its turn runs, even if copied into listed.
    let mut paged = row("pg", 10.0);
    let main_row = row("mn", 50.0);
    let only_main: HashSet<String> = [main_row.row_key()].into_iter().collect();
    let mut tr = TurnActivityTracker::default();
    let ps = [LiveTurnSignal {
        session_id: "pg",
        admission_id: Some("p1"),
        turn_started_at: Some(10.0),
        send_activity: None,
    }];
    let _ = tr.reconcile(&[main_row.clone(), paged.clone()], &only_main, &ps);
    paged.last_active = Some(999.0);
    let both: HashSet<String> = [main_row.row_key(), paged.row_key()].into_iter().collect();
    let pt = tr.reconcile(&[main_row.clone(), paged.clone()], &both, &ps);
    let ordered = order_project_page(vec![paged, main_row], &both, &pt);
    assert_eq!(
        ordered.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec!["mn", "pg"]
    );

    // Non-finite timestamps safely normalize to 0.0.
    let mut bad = row("nan", f64::NAN);
    bad.started_at = f64::INFINITY;
    assert_eq!(bad.recency(), 0.0);
}

#[test]
fn local_pin_owner_keys_and_search_scope_filtering() {
    use crate::fleet_roster::{RosterProfileInput, RosterSourceInput, build_fleet_roster};

    assert_eq!(normalize_pin_connection_id(None), "local");
    assert_eq!(normalize_pin_connection_id(Some("  ")), "local");
    assert_eq!(normalize_pin_connection_id(Some("local")), "local");
    assert_eq!(normalize_pin_connection_id(Some(" studio ")), "studio");
    assert_eq!(session_owner_connection(None, Some("spark")), "spark");
    assert_eq!(
        session_owner_connection(Some("local"), Some("spark")),
        "local"
    );
    assert_eq!(session_owner_connection(None, None), "local");

    let mut bare = row("tip", 10.0);
    bare.lineage_root_id = Some("root-1".into());
    bare.profile = None;
    let mut explicit = bare.clone();
    explicit.connection_id = Some("local".into());
    assert_eq!(bare.pin_owner_key(), "local::default::root-1");
    assert_eq!(explicit.pin_owner_key(), bare.pin_owner_key());
    assert_eq!(pin_intent_key(None, None, "root-1"), bare.pin_owner_key());
    assert_eq!(
        pin_intent_key(Some("spark"), Some("ops"), "s1"),
        "spark::ops::s1"
    );

    bare.pinned = true;
    let mut guards = HashMap::new();
    guards.insert(
        bare.pin_owner_key(),
        UnreadWrite {
            at_ms: 900,
            value: true,
            pending: false,
            owner: Some("local::default".into()),
        },
    );
    let pins = build_pinned_entries(&[bare], &HashMap::new(), &guards, 1_000);
    assert_eq!(pins[0].connection_id.as_deref(), Some("local"));
    assert!(pins[0].unread);

    let mut ok_src = RosterSourceInput {
        connection_id: "local".into(),
        connection_kind: "local".into(),
        reachable: true,
        profiles: vec![RosterProfileInput {
            profile: "alias".into(),
            target_profile: Some("real-target".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    ok_src
        .profiles
        .push(RosterProfileInput::from_profile("default"));
    let off = RosterSourceInput {
        connection_id: "off".into(),
        connection_kind: "remote".into(),
        reachable: false,
        profiles: vec![RosterProfileInput::from_profile("p-off")],
        ..Default::default()
    };
    let signed_out = RosterSourceInput {
        connection_id: "so".into(),
        connection_kind: "cloud".into(),
        reachable: true,
        needs_sign_in: true,
        profiles: vec![RosterProfileInput::from_profile("p-so")],
        ..Default::default()
    };
    let deferred = RosterSourceInput {
        connection_id: "def".into(),
        connection_kind: "ssh".into(),
        reachable: false,
        deferred: true,
        profiles: vec![RosterProfileInput::from_profile("p-def")],
        ..Default::default()
    };
    let live_rem = RosterSourceInput {
        connection_id: "rem".into(),
        connection_kind: "remote".into(),
        reachable: true,
        profiles: vec![RosterProfileInput {
            profile: "ops".into(),
            target_profile: Some("ops-backend".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let roster = build_fleet_roster(&[ok_src, off, signed_out, deferred, live_rem], "local");
    let scopes = searchable_session_scopes(&roster, None, Some("local"), &["alias", "default"]);
    let pairs: Vec<(Option<&str>, &str)> = scopes
        .iter()
        .map(|s| (s.connection_id.as_deref(), s.profile.as_str()))
        .collect();
    // Ambient local scopes dedup against explicit "local" roster agents; alias maps to target.
    assert_eq!(
        pairs,
        vec![
            (None, "real-target"),
            (None, "default"),
            (Some("rem"), "ops-backend")
        ]
    );
    assert!(!all_search_scopes_failed(0, 0));
    assert!(!all_search_scopes_failed(3, 2));
    assert!(all_search_scopes_failed(3, 3));
}

#[test]
fn project_cwd_matching_deepest_root_windows_case_and_nfc() {
    let raw = serde_json::json!([
        {
            "id": "parent",
            "path": "/srv/work",
            "folders": ["/srv/work"],
            "repos": [
                {"path": "/srv/work/sub/repo", "groups": [{"path": "/srv/worktrees/sub-wt"}]},
                {"path": "/srv/elsewhere/filed-only", "groups": [{"path": "/srv/elsewhere/filed-only"}]}
            ]
        },
        {
            "id": "nested",
            "path": "/srv/work/sub",
            "folders": ["/srv/work/sub"],
            "repos": [{"path": "/srv/work/sub/repo", "groups": []}]
        },
        {
            "id": "cafe-nfc",
            "path": "/srv/caf\u{00e9}",
            "folders": ["/srv/caf\u{00e9}/", "/srv/hangul/\u{d55c}\u{ae00}"]
        },
        {
            "id": "win",
            "path": "C:\\Work\\App\\",
            "folders": ["C:\\Work\\App\\"]
        },
        {
            "id": "legacy-no-folders",
            "path": null,
            "repos": [{"path": "/srv/legacy/repo", "groups": []}]
        }
    ]);
    let projects: Vec<PortalProject> = serde_json::from_value(raw).expect("parse projects");
    assert_eq!(
        project_for_cwd(&projects, "/srv/work/sub/repo/src").map(|p| p.id.as_str()),
        Some("nested")
    );
    // Linked worktree outside parent ranks by its owning declared folder (/srv/work).
    assert_eq!(
        project_for_cwd(&projects, "/srv/worktrees/sub-wt/pkg").map(|p| p.id.as_str()),
        Some("parent")
    );
    // Repo not under any declared folder (filed-only chat) does not claim cwd.
    assert_eq!(
        project_for_cwd(&projects, "/srv/elsewhere/filed-only/file.rs"),
        None
    );
    // NFD spelling (macOS APFS) matches NFC declared folder; Hangul Jamo matches syllable.
    assert_eq!(
        project_for_cwd(&projects, "/srv/cafe\u{0301}/docs").map(|p| p.id.as_str()),
        Some("cafe-nfc")
    );
    assert_eq!(
        project_for_cwd(
            &projects,
            "/srv/hangul/\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}"
        )
        .map(|p| p.id.as_str()),
        Some("cafe-nfc")
    );
    // Singleton canonical decomposition (Angstrom U+212B -> U+00C5) matches.
    assert!(is_path_under(
        "/srv/\u{00c5}ngstrom",
        "/srv/\u{212b}ngstrom/sub"
    ));
    // POSIX stays case-sensitive; Windows folds case and separators.
    assert!(!is_path_under("/srv/Work", "/srv/work"));
    assert_eq!(
        project_for_cwd(&projects, "c:/work/app/src").map(|p| p.id.as_str()),
        Some("win")
    );
    assert!(is_windows_path("\\\\server\\share"));
    assert!(is_windows_path("//server/share"));
    assert!(!is_windows_path("/srv/work"));
    // Absent `folders` (legacy/auto) keeps all repo/lane paths.
    assert_eq!(
        project_for_cwd(&projects, "/srv/legacy/repo").map(|p| p.id.as_str()),
        Some("legacy-no-folders")
    );
    assert_eq!(path_depth("/srv/work///"), 2);
    assert!(!is_path_under("/", "/srv/work"));
    assert_eq!(project_for_cwd(&projects, "   "), None);
}

#[test]
fn fleet_roster_cloud_detection_and_inline_secret_redaction() {
    use crate::fleet_roster::{
        CLOUD_MACHINE_TOOLTIP, FleetRosterSource, RosterSourceInput, build_fleet_roster,
        is_cloud_machine_row, is_hermes_cloud_url,
    };

    assert_eq!(CLOUD_MACHINE_TOOLTIP, "Hermes Cloud Machine");
    assert!(is_hermes_cloud_url("https://demo.agents.nousresearch.com"));
    assert!(is_hermes_cloud_url(
        "https://DEMO.agents.staging-nousresearch.com:443/"
    ));
    assert!(!is_hermes_cloud_url("https://agents.nousresearch.com"));
    assert!(!is_hermes_cloud_url("https://evil-nousresearch.com"));
    assert!(!is_hermes_cloud_url("not a url"));
    assert!(is_cloud_machine_row("cloud", None, None, None));
    assert!(is_cloud_machine_row(
        "remote",
        Some("https://a.agents.nousresearch.com"),
        None,
        None
    ));
    assert!(is_cloud_machine_row(
        "remote",
        None,
        Some("acct"),
        Some("mach")
    ));
    assert!(!is_cloud_machine_row("remote", None, Some("acct"), None));
    assert!(!is_cloud_machine_row(
        "remote",
        Some("https://gw.example.test"),
        None,
        None
    ));

    let mut s = FleetRosterSource {
        kind: "cloud".into(),
        reachable: true,
        ..Default::default()
    };
    assert!(s.is_cloud() && s.is_searchable());
    s.needs_sign_in = true;
    assert!(!s.is_searchable());
    s.needs_sign_in = false;
    s.error = Some("connect-on-demand".into());
    assert!(!s.is_searchable());

    let bad = RosterSourceInput {
        connection_id: "r".into(),
        connection_kind: "remote".into(),
        connection_label: "Remote".into(),
        error: Some(
            r#"fail {"error":"bad","token":"tokJson9","x-hermes-session-token":"hstVal7"} a=1&client_secret=csVal8;ticket=tktVal3 Authorization: Token tokScheme4"#.into(),
        ),
        ..Default::default()
    };
    let out = build_fleet_roster(&[bad], "local").sources[0]
        .error
        .clone()
        .unwrap();
    for leak in ["tokJson9", "hstVal7", "csVal8", "tktVal3", "tokScheme4"] {
        assert!(!out.contains(leak), "leaked {leak} in {out}");
    }
    assert!(out.contains("Authorization: Token [redacted]"));
    let combo = RosterSourceInput {
        connection_id: "r2".into(),
        connection_kind: "remote".into(),
        connection_label: "R2".into(),
        error: Some(
            r#"{"url":"https://usr:pwd9@gw.example.test/api?t=q9","token":"tokCombo5"}"#.into(),
        ),
        ..Default::default()
    };
    let out2 = build_fleet_roster(&[combo], "local").sources[0]
        .error
        .clone()
        .unwrap();
    for leak in ["usr", "pwd9", "q9", "tokCombo5"] {
        assert!(!out2.contains(leak), "leaked {leak} in {out2}");
    }
}

#[test]
fn deserializes_project_folders_strings_objects_mixed_empty_and_rejects_invalid() {
    let parse = |raw: serde_json::Value| serde_json::from_value::<PortalProject>(raw);

    assert_eq!(
        parse(serde_json::json!({"id": "absent"})).unwrap().folders,
        None
    );
    assert_eq!(
        parse(serde_json::json!({"id": "null", "folders": null}))
            .unwrap()
            .folders,
        None
    );
    assert_eq!(
        parse(serde_json::json!({"id": "empty", "folders": []}))
            .unwrap()
            .folders,
        Some(Vec::new())
    );
    assert_eq!(
        parse(serde_json::json!({"id": "strings", "folders": ["/a", "/b"]}))
            .unwrap()
            .folders,
        Some(vec!["/a".into(), "/b".into()])
    );
    let from_obj = parse(serde_json::json!({
        "id": "objects",
        "folders": [
            {"path": "/a", "label": "A", "is_primary": true, "added_at": 1}
        ]
    }))
    .unwrap();
    assert_eq!(from_obj.folders, Some(vec!["/a".into()]));
    // Serialization stays `Option<Vec<String>>` and round-trips cleanly.
    let serialized = serde_json::to_value(&from_obj).unwrap();
    assert_eq!(serialized["folders"], serde_json::json!(["/a"]));
    assert_eq!(parse(serialized).unwrap().folders, Some(vec!["/a".into()]));

    let mixed = parse(serde_json::json!({
        "id": "mixed",
        "folders": [
            {"path": "/a", "label": null, "is_primary": false, "added_at": 0},
            "/b",
            {"path": "  "},
            ""
        ]
    }))
    .unwrap();
    assert_eq!(
        mixed.folders,
        Some(vec!["/a".into(), "/b".into(), "  ".into(), String::new()])
    );
    assert_eq!(
        project_for_cwd(&[mixed], "/b/src").map(|p| p.id.as_str()),
        Some("mixed")
    );

    for bad in [
        serde_json::json!({"id": "int", "folders": [42]}),
        serde_json::json!({"id": "bool", "folders": [true]}),
        serde_json::json!({"id": "null-entry", "folders": [null]}),
        serde_json::json!({"id": "missing-path", "folders": [{"label": "A"}]}),
        serde_json::json!({"id": "null-path", "folders": [{"path": null}]}),
        serde_json::json!({"id": "not-array", "folders": "/a"}),
    ] {
        assert!(parse(bad.clone()).is_err(), "expected error for {bad}");
    }
}

#[test]
fn lifts_folded_unread_rejects_non_finite_and_overflowing_timestamps() {
    let now = 1_700_000_000_000.0;
    for (secs, ms) in [
        (f64::NAN, now),
        (f64::INFINITY, now),
        (f64::NEG_INFINITY, now),
        (0.0, f64::NAN),
        (100.0, f64::INFINITY),
        (100.0, f64::NEG_INFINITY),
        (f64::MAX, now),
        (1e307, -f64::MAX),
    ] {
        assert!(!lifts_folded_unread(secs, ms), "accepted ({secs}, {ms})");
    }
    assert!(lifts_folded_unread(0.0, now));
    assert!(lifts_folded_unread(
        (now - FOLDED_UNREAD_MAX_AGE_MS) / 1000.0,
        now
    ));
    assert!(!lifts_folded_unread(
        (now - FOLDED_UNREAD_MAX_AGE_MS - 1_000.0) / 1000.0,
        now
    ));
}

#[test]
fn padded_project_ids_match_trimmed_lookups_and_nfc_stays_stable_at_scale() {
    let auto_proj = PortalProject {
        id: " /srv/auto ".into(),
        is_auto: true,
        ..Default::default()
    };
    let explicit_proj = PortalProject {
        id: " p_pad ".into(),
        profile: Some("default".into()),
        session_ids: vec!["s_tree".into()],
        ..Default::default()
    };
    let mut core = Vec::new();
    let mut cached = HashMap::new();
    cached.insert(
        ("default".into(), " /srv/auto ".into()),
        vec![row("s_auto", 10.0)],
    );
    cached.insert(
        ("default".into(), "p_pad".into()),
        vec![row("s_explicit", 20.0)],
    );
    merge_explicit_project_sessions(
        &mut core,
        &[auto_proj.clone(), explicit_proj.clone()],
        &cached,
        "default",
        |_| {},
    );
    assert_eq!(
        core.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec!["s_explicit"]
    );

    let mut s_pad = SidebarSession {
        id: "s_pad".into(),
        profile: Some("default".into()),
        project_id: Some(" p_pad ".into()),
        ..Default::default()
    };
    let active = active_portal_projects(
        &[auto_proj, explicit_proj.clone()],
        &[s_pad.clone()],
        Some("default"),
        None,
    );
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].visible_count, 1);
    s_pad.pinned = true;
    let with_count = PortalProject {
        session_count: Some(3),
        session_ids: vec!["s_pad".into()],
        ..explicit_proj
    };
    let active2 = active_portal_projects(&[with_count], &[s_pad], Some("default"), None);
    assert_eq!(active2[0].visible_count, 2);

    // Distinct CCC values (230 vs 220) reorder canonically in O(n log n) while keeping equal CCC stable.
    let n = 8_000usize;
    let reversed = format!("/p/a{}{}", "\u{0301}".repeat(n), "\u{0316}".repeat(n));
    let canonical = format!("/p/a{}{}", "\u{0316}".repeat(n), "\u{0301}".repeat(n));
    assert!(is_path_under(&canonical, &reversed));
    // U+0300 (ccc 230) and U+0302 (ccc 230) must keep original relative order.
    assert!(is_path_under(
        "/p/x\u{0316}\u{0300}\u{0302}",
        "/p/x\u{0300}\u{0316}\u{0302}"
    ));
    assert!(!is_path_under(
        "/p/x\u{0316}\u{0302}\u{0300}",
        "/p/x\u{0300}\u{0316}\u{0302}"
    ));
}

#[test]
fn portal_project_deserializes_optional_icon_and_color() {
    let parse = |raw: serde_json::Value| serde_json::from_value::<PortalProject>(raw).unwrap();
    let sample_color = format!("#{}", "5e6ad2");
    let present = parse(serde_json::json!({
        "id": "proj-alpha-core",
        "icon": "code",
        "color": sample_color,
    }));
    assert_eq!(present.icon.as_deref(), Some("code"));
    assert_eq!(present.color.as_deref(), Some(sample_color.as_str()));
    let encoded = serde_json::to_value(&present).unwrap();
    assert_eq!(encoded["icon"], "code");
    assert_eq!(encoded["color"], sample_color);

    let absent = parse(serde_json::json!({"id": "proj-plain"}));
    assert_eq!((absent.icon, absent.color), (None, None));
    let absent_json = serde_json::to_value(PortalProject::default()).unwrap();
    assert!(absent_json.get("icon").is_none() && absent_json.get("color").is_none());

    let nulled = parse(serde_json::json!({"id": "proj-null", "icon": null, "color": null}));
    assert_eq!((nulled.icon, nulled.color), (None, None));
    let empty = parse(serde_json::json!({"id": "proj-empty", "icon": "", "color": " "}));
    assert_eq!(empty.icon.as_deref(), Some(""));
    assert_eq!(empty.color.as_deref(), Some(" "));
}
