//! Unit tests for [`super`] (`live_project_rows`).
use super::featured_models_tests::{fresh_client, fresh_live};
use super::*;
use crate::{install_test_guards, live_project::project_client};
use serde_json::json;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};
use wings_protocol::{api::Connection, chat_items::ScreenTone as OverviewScreenTone, core::*};
use wings_shell::model::ShellState;
fn mk_s(id: &str, t: &str, active_at: f64) -> Session {
    let (id, title, detail, busy) = (id.into(), t.into(), String::new(), false);
    Session {
        id,
        title,
        detail,
        active_at,
        busy,
    }
}
fn mk_p(id: &str, prof: &str, name: &str) -> PortalProject {
    let mut p = PortalProject::default();
    (p.id, p.profile, p.name) = (id.into(), Some(prof.into()), name.into());
    p
}
#[test]
fn format_workspace_branch_and_scalar_helpers() {
    install_test_guards();
    let (f, p) = (format_workspace_branch, parse_leading_f32);
    let nb = ["", " ", "No branch", " no branch "];
    assert!(f(None).is_none() && nb.into_iter().all(|s| f(Some(s)).is_none()));
    assert_eq!(f(Some(" main ")).as_deref(), Some("main"));
    let cw = format_context_window;
    assert!(cw(512) == "512" && cw(128_000) == "128K" && cw(2_000_000) == "2M");
    assert!(format_duration_ms(450) == "450ms" && format_duration_ms(1_550) == "1.6s");
    assert!(format_duration_ms(12_400) == "12s" && format_duration_ms(75_000) == "1m 15s");
    let bad = ["", "n/a", "1.2.3", "-5%", " -42.5 t/s"];
    assert!(bad.into_iter().all(|x| p(x).is_none()) && p(&"9".repeat(40)).is_none());
    assert_eq!(p("42.5 tok/s"), Some(42.5));
    let (mut ch, mut rch) = (Chat::default(), Chat::default());
    let u = ch.push("user", String::new());
    let a = "https://u:pw@gw.example/a.png?token=s1#f";
    let (b, c) = ("/api/b.png?t=2", "https://u:pw@gw.example/c.png?token=s3");
    for (s, l) in [(a, ""), (b, ""), ("icon@2x.png", ""), (c, "cover.png")] {
        let (kind, src, alt) = ("image", s.into(), l.into());
        ch.rows[u].media.push(RowMedia { kind, src, alt });
    }
    let pr = project_rows(&ch.rows, 100);
    let got: Vec<&str> = pr[0].attachments.iter().map(|x| x.label.as_str()).collect();
    let want = "https://gw.example/a.png /api/b.png icon@2x.png cover.png";
    assert_eq!(got.join(" "), want);
    (0..4_000).for_each(|_| _ = rch.push("reasoning", "abcdefghij".into()));
    let rsum = project_rows(&rch.rows, 0)[0].reasoning_summary.clone();
    assert_eq!(rsum.unwrap().len(), 43_999);
}
#[test]
fn project_rows_maps_roles_reasoning_tools_errors_and_streaming() {
    install_test_guards();
    let mut ch = Chat::default();
    let u = ch.push("user", "Inspect repo".into());
    (ch.rows[u].created_at, ch.rows[u].created_at_ms) = (Some(1_000), Some(1_000_000));
    let (kind, src, alt) = ("image", "shot.png".into(), String::new());
    ch.rows[u].media.push(RowMedia { kind, src, alt });
    ch.push("system", "   ".into());
    ch.push("status", "Connected".into());
    ch.push("reasoning", "Step one".into());
    ch.push("thinking", "Step two".into());
    let t1 = ch.push("tool", "ls output".into());
    let r1 = &mut ch.rows[t1];
    (r1.streaming, r1.tool_name, r1.created_at_ms) = (true, "terminal".into(), Some(1_010_000));
    let [t2, t3] = [(); 2].map(|()| ch.push("tool", String::new()));
    let (mut td, mut td3) = (ToolData::default(), ToolData::default());
    (td.name, td.file_path) = ("read_file".into(), Some("src/main.rs".into()));
    (td.is_error, td.duration_ms) = (true, Some(1_250));
    td.outcome = tt::ToolOutcome::Error;
    (td.summary, td.tool_call_id) = ("Exit 1".into(), "call-2".into());
    (td3.name, td3.count_label) = ("clarify".into(), Some("1 item".into()));
    (ch.rows[t2].tool, ch.rows[t3].tool) = (Some(td), Some(td3));
    let a = ch.push("assistant", "Partial reply".into());
    (ch.rows[a].streaming, ch.rows[a].created_at_ms) = (true, Some(1_042_000));
    let e = ch.push("error", String::new());
    ch.rows[e].error_card = Some(ErrorCardData {
        error: "raw words".into(),
        ..ErrorCardData::default()
    });
    let m = project_rows(&ch.rows, 1_060);
    assert!(m.len() == 5 && m[0].role == MessageRole::User && m[0].attachments.len() == 1);
    assert!(m[0].created_at_ms == Some(1_000_000) && m[2].created_at_ms == Some(1_010_000));
    assert!(m[3].created_at_ms == Some(1_042_000) && m[0].attachments[0].is_image);
    assert!(m[1].role == MessageRole::System && m[1].content == "Connected");
    assert!(m[2].role == MessageRole::Assistant && m[2].streaming);
    assert!(m[2].reasoning_summary.as_deref() == Some("Step one\nStep two"));
    let tc = &m[2].tool_calls;
    assert!(tc.len() == 3 && tc[0].status == ToolCallStatus::Running);
    assert!(tc[0].icon_key.as_deref() == Some("terminal") && tc[0].count_label.is_none());
    assert!(tc[1].name == "read_file" && tc[1].status == ToolCallStatus::Error);
    assert!(tc[1].icon_key.as_deref() == Some("file") && tc[1].title == "Read");
    assert!(tc[1].subtitle.as_deref() == Some("main.rs") && tc[1].count_label.is_none());
    assert!(tc[1].duration_label.as_deref() == Some("1.2s") && m[3].streaming);
    assert!(tc[2].count_label.as_deref() == Some("1 item") && m[3].content == "Partial reply");
    let card = m[4].error_card.as_ref().expect("structured error_card");
    assert_eq!(m[4].content, card.body);
    assert_eq!(card.error, "raw words");
    assert!(!card.title.is_empty() && !card.body.contains("raw words"));
}
#[test]
fn project_client_empty_roster_screen_tone_cwd_titles_and_empty_tabs() {
    install_test_guards();
    let (mut c, mut l, mut w) = (fresh_client(), fresh_live(), LoadedWorkspace::empty(None));
    let (mut sh, mut conn) = (ShellState::default(), Connection::default());
    (conn.url, conn.profile) = ("https://gw.example.test/api".into(), "default".into());
    c.connect(conn);
    c.phase = Phase::Online;
    c.agent_screens.insert("default".into(), ScreenTone::Live);
    let t0 = &mut c.tabs[0].chat;
    t0.stored = "sess-1".into();
    (t0.id, t0.cwd) = ("sess-1".into(), Some("/srv/work/wings/".into()));
    c.sessions.push(mk_s("sess-1", "Pushed from list", 100.0));
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(w.host_label == "gw.example.test/api" && w.agents.len() == 1);
    assert!(w.agents[0].card.display_name == "Hermes" && w.agents[0].card.is_bot);
    assert!(w.overview.agent.screen_tone == Some(OverviewScreenTone::Live));
    assert!(w.overview.agent.screen_running && sh.tabs[0].title == "Pushed from list");
    assert!(w.composer.workspace_label.as_deref() == Some("wings"));
    assert!(w.composer.branch_label.is_none());
    let mut cached = SidebarSession::default();
    (cached.id, cached.title) = ("sess-cached".into(), Some("Old title".into()));
    (cached.profile, cached.project_id) = (Some("default".into()), Some("p1".into()));
    let key = ("default".into(), "p1".into());
    l.cached_project_sessions.insert(key, vec![cached]);
    l.cached_projects
        .insert("default".into(), vec![mk_p("p1", "default", "Wings")]);
    let mut tab2 = Tab::new(2);
    (tab2.chat.stored, tab2.chat.title) = ("sess-cached".into(), "Renamed via push".into());
    c.tabs.push(tab2);
    (c.tabs[0].chat.title, c.tabs[0].chat.cwd) = ("Active renamed".into(), Some("   ".into()));
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(sh.tabs[0].title == "Active renamed" && sh.tabs[1].title == "Renamed via push");
    assert!(w.transcript.session_title == "Active renamed");
    assert!(w.sidebar.projects[0].sessions[0].title == "Renamed via push");
    assert!(w.composer.workspace_label.is_none() && w.composer.branch_label.is_none());
    c.tabs.clear();
    c.selected = 0;
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(w.transcript.messages.is_empty() && w.active_session_id.is_none());
}
#[test]
fn project_client_preserves_expanded_state_and_streaming_and_questions() {
    install_test_guards();
    let (mut c, mut l, mut w) = (fresh_client(), fresh_live(), LoadedWorkspace::empty(None));
    let mut sh = ShellState::default();
    c.phase = Phase::Online;
    c.sessions.push(mk_s("s-proj", "In project", 20.0));
    c.sessions.push(mk_s("s-orphan", "Unknown project", 10.0));
    for (sid, pid) in [("s-proj", "p1"), ("s-orphan", "missing-proj")] {
        let ex = SessionExtras {
            project_id: Some(pid.into()),
            ..Default::default()
        };
        c.session_extras.insert(sid.into(), ex);
    }
    l.cached_projects
        .insert("default".into(), vec![mk_p("p1", "default", "Core")]);
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(w.sidebar.projects[0].sessions.len() == 1 && w.sidebar.clusters.len() == 1);
    assert_eq!(w.sidebar.clusters[0].parent.id, "s-orphan");
    w.sidebar.projects[0].expanded = true;
    let ch = &mut c.tabs[0].chat;
    ch.push("user", "Hi".into());
    ch.push("reasoning", "Thinking".into());
    let ti = ch.push("tool", "pwd".into());
    ch.rows[ti].tool_name = "terminal".into();
    let ai = ch.push("assistant", "Hello".into());
    ch.rows[ai].streaming = true;
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(w.sidebar.projects[0].expanded);
    w.transcript.messages[1].reasoning_expanded = true;
    w.transcript.messages[1].tool_calls[0].expanded = true;
    c.tabs[0].chat.rows[ai].text.push_str(" world");
    c.tabs[0].chat.timeline_revision += 1;
    project_client(&c, &mut l, &mut w, &mut sh);
    let ms = &w.transcript.messages;
    assert!(ms.len() == 3 && ms[0].content == "Hi" && ms[2].content == "Hello world");
    assert!(ms[1].reasoning_expanded && ms[1].tool_calls[0].expanded);
    let rev_before = c.tabs[0].chat.timeline_revision;
    let lo = json!({"kind":"command","command":"ls","risk":"low"});
    let hi = json!({"kind":"command","command":"rm -rf /tmp/x","risk":"high"});
    let cl = json!({"question":"Proceed?","choices":["Yes","No"]});
    let ask = &mut c.tabs[0].chat;
    ask.ask(json!("ap-1"), Some(1), true, lo);
    ask.ask(json!("ap-2"), Some(1), true, hi);
    ask.ask(json!("cl-1"), Some(1), false, cl);
    assert_eq!(c.tabs[0].chat.timeline_revision, rev_before);
    let cl_on = |m: &[TranscriptMessage]| m.iter().any(|x| x.clarify.is_some());
    let ap_on = |m: &[TranscriptMessage]| m.iter().any(|x| x.approval.is_some());
    project_client(&c, &mut l, &mut w, &mut sh);
    let ms = &w.transcript.messages;
    let ap: Vec<_> = ms.iter().filter_map(|m| m.approval.as_ref()).collect();
    assert!(ap.len() == 1 && ap[0].details() == "ls" && ap[0].total == 2 && !cl_on(ms));
    c.tabs[0].chat.questions.pop_front();
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(ap_on(&w.transcript.messages) && !cl_on(&w.transcript.messages));
    c.tabs[0].chat.questions.pop_front();
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(!ap_on(&w.transcript.messages) && cl_on(&w.transcript.messages));
    c.tabs[0].chat.questions.clear();
    project_client(&c, &mut l, &mut w, &mut sh);
    assert!(!ap_on(&w.transcript.messages) && !cl_on(&w.transcript.messages));
}
#[test]
fn live_status_bar_metrics_branch_roles_and_stale_empty_projection() {
    install_test_guards();
    use serde_json::from_str as pj;
    let (mut c, mut l, mut w) = (fresh_client(), fresh_live(), LoadedWorkspace::empty(None));
    let (mut sh, mut conn) = (ShellState::default(), Connection::default());
    conn.url = "https://gw.example.test/api".into();
    c.connect(conn);
    c.phase = Phase::Online;
    let (ra, rs) = build_roster_snapshot_for(&c, Some(" conn-1 "));
    let e_id = &build_roster_snapshot_for(&c, Some(" ")).1[0]["connectionId"];
    let l_id = &build_roster_snapshot_for(&fresh_client(), Some("x")).1[0]["connectionId"];
    assert!(ra[0]["connectionId"] == "conn-1" && rs[0]["connectionId"] == "conn-1");
    assert!(e_id == "local" && l_id == "local");
    let t = &mut c.tabs[0];
    (t.chat.id, t.chat.stored) = ("s-live".into(), "s-live".into());
    let (gateway, profile, path) = (String::new(), "default".into(), "/srv/work/demo".into());
    t.draft_directory = Some(ProjectDirectory {
        gateway,
        profile,
        path,
    });
    t.chat.info(&json!({"usage":{"context_used":40_000,"context_max":200_000,"cache_hit_pct":85.0,"avg_tps":42.0,"cache_warm_until":9_999_999_999.0}}));
    for (r, x) in [
        ("tool_call", "call"),
        ("function", "fn"),
        ("divider", "---"),
    ] {
        t.chat.push(r, x.into());
    }
    let (d, cs) = ("default".to_owned(), &mut l.cached_project_sessions);
    let ps = pj(r#"[{"id":"p1","label":"Demo"},{"id":"__no_project__","isNoProject":true},{"id":"/a","isAuto":true}]"#).unwrap();
    let sl = pj(r#"[{"id":"s-live","project_id":"p1","git_branch":"feat/sb"}]"#).unwrap();
    l.cached_projects.insert(d.clone(), ps);
    cs.insert((d.clone(), "p1".into()), sl);
    cs.insert((d, "__no_project__".into()), pj(r#"[{"id":"h"}]"#).unwrap());
    project_client(&c, &mut l, &mut w, &mut sh);
    let sb = &sh.status_bar;
    assert!(w.sidebar.projects.len() == 1 && w.agents[0].card.active_chat_count == 1);
    let b = w.composer.branch_label.as_deref();
    let pl = sb.prompt_cache_label.as_deref();
    assert!(b == Some("feat/sb") && sb.branch.as_deref() == Some("feat/sb"));
    assert!(w.composer.show_status_grip && pl.is_some_and(|s| s.starts_with("Cache live · ")));
    assert!(sb.cwd.as_deref() == Some("/srv/work/demo") && sb.context_used == Some(40_000));
    assert!(sb.context_max == Some(200_000) && sb.context_pct == Some(20.0) && sb.cache_live);
    assert!(sb.cache_hit_pct == Some(85.0) && sb.tokens_per_sec == Some(42.0));
    let ms = &w.transcript.messages;
    assert!(ms.len() == 2 && ms[0].tool_calls.len() == 2 && ms[1].role == MessageRole::System);
    w.transcript.messages.clear();
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(w.transcript.messages.len(), 2);
    c.tabs[0].chat.rows[2].text = "===".into();
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(w.transcript.messages[1].content, "===");
    let cu = json!({"usage":{"cache_warm_until":1.0}});
    c.tabs[0].chat.info(&cu);
    let cold = build_live_status_bar(&c, "h");
    assert!(!cold.cache_live && cold.prompt_cache_label.as_deref() == Some("Cache cold"));
    assert_eq!(cold.cache_miss, None);
    c.tabs[0]
        .chat
        .info(&json!({"usage":{"cache_miss":{"observed":"hit","surprises":2}}}));
    let miss = build_live_status_bar(&c, "h").cache_miss.expect("a count");
    assert_eq!((miss.observed.as_str(), miss.surprises), ("hit", 2));
    let red = build_live_status_bar(&c, "https://u:pw@gw.example.test?token=s");
    assert_eq!(red.host.as_deref(), Some("https://gw.example.test"));
    c.tabs[0].chat.info(&json!({"usage":{"avg_tps":1e40}}));
    assert_eq!(build_live_status_bar(&c, "h").tokens_per_sec, None);
    let empty = build_live_status_bar(&fresh_client(), "h");
    assert!(empty.prompt_cache_label.is_none());
}
#[gpui::test]
fn with_toast_floor_offsets_coding_row(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    use gpui::{Context, IntoElement, Render, Window, div, px, size};
    use wings_shell::{model::*, overlays as ov};
    struct V(bool, usize, bool);
    impl Render for V {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (mut sh, h) = (ShellState::default(), action_handler(|_, _, _| {}));
            sh.push_toast(ToastItem::new("t", "ok", ToastTone::Success));
            let f = with_toast_floor(ShellFrame::new(), self.0, self.1, self.2);
            f.build(&sh, div(), &wings_ui::Theme::dark(), &h)
        }
    }
    let pad = ov::TOAST_FLOOR_GAP + ov::TOAST_REGION_PADDING;
    let mut y = |l, bg, c| {
        let win = cx.open_window(size(px(800.0), px(600.0)), |_, _| V(l, bg, c));
        let mut vx = gpui::VisualTestContext::from_window(win.into(), cx);
        vx.update(|w, a| {
            w.refresh();
            w.draw(a).clear(a);
        });
        600.0 - f32::from(vx.debug_bounds("portal-toast-stack").unwrap().bottom()) - pad
    };
    assert!([y(false, 0, false), y(false, 1, false)] == [123.0, 149.0]);
    assert!([y(false, 0, true), y(false, 1, true)] == [152.0, 178.0]);
    assert!(y(true, 1, true) == wings_shell::status_bar::STATUS_BAR_BAND_HEIGHT);
}
#[test]
fn project_rows_maps_user_reply_to_and_roster_snapshot_explicit_display_name() {
    install_test_guards();
    let mut ch = Chat::default();
    let a0 = ch.push("assistant", "Original answer".into());
    let k0 = ch.rows[a0].key;
    let d0 = k0 + 1_000;
    ch.rows[a0].durable_id = Some(d0);
    let u1 = ch.push("user", "Follow up on assistant".into());
    ch.rows[u1].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "Original answer".into(),
        message_id: None,
        row_id: Some(d0),
    });
    let u2 = ch.push("user", "Ephemeral row key does not match".into());
    ch.rows[u2].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "Earlier user".into(),
        message_id: None,
        row_id: Some(k0),
    });
    let u3 = ch.push("user", "UUID target".into());
    ch.rows[u3].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "UUID quote".into(),
        message_id: Some("uuid-42".into()),
        row_id: Some(k0),
    });
    let u4 = ch.push("user", "Empty target".into());
    ch.rows[u4].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "No id".into(),
        message_id: None,
        row_id: None,
    });
    let a1 = ch.push("assistant", "Assistant ignores reply_to".into());
    ch.rows[a1].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "Ignored".into(),
        message_id: None,
        row_id: Some(k0),
    });
    let u5 = ch.push("user", "Out-of-window durable with stale row key".into());
    ch.rows[u5].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "Old evicted answer".into(),
        message_id: Some(format!("row-{k0}")),
        row_id: Some(d0 + 99),
    });
    let u6 = ch.push("user", "Ephemeral row key only".into());
    ch.rows[u6].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "No durable id".into(),
        message_id: Some(format!("row-{k0}")),
        row_id: None,
    });
    let msgs = project_rows(&ch.rows, 100);
    assert_eq!(
        msgs[1].reply_to,
        Some(ReplyTargetPreview {
            message_id: format!("row-{k0}"),
            author: Some("assistant".into()),
            excerpt: "Original answer".into(),
            unavailable: false,
        })
    );
    assert_eq!(
        msgs[2].reply_to,
        Some(ReplyTargetPreview {
            message_id: format!("history-synthetic-reply-row-{k0}"),
            author: Some("user".into()),
            excerpt: "Earlier user".into(),
            unavailable: true,
        })
    );
    assert_eq!(
        msgs[3].reply_to,
        Some(ReplyTargetPreview {
            message_id: "uuid-42".into(),
            author: Some("assistant".into()),
            excerpt: "UUID quote".into(),
            unavailable: true,
        })
    );
    assert_eq!(
        msgs[4].reply_to,
        Some(ReplyTargetPreview {
            message_id: String::new(),
            author: Some("user".into()),
            excerpt: "No id".into(),
            unavailable: true,
        })
    );
    assert!(msgs[5].reply_to.is_none());
    assert_eq!(
        msgs[6].reply_to,
        Some(ReplyTargetPreview {
            message_id: format!("history-synthetic-reply-row-{}", d0 + 99),
            author: Some("assistant".into()),
            excerpt: "Old evicted answer".into(),
            unavailable: true,
        })
    );
    assert_eq!(
        msgs[7].reply_to,
        Some(ReplyTargetPreview {
            message_id: String::new(),
            author: Some("assistant".into()),
            excerpt: "No durable id".into(),
            unavailable: true,
        })
    );

    let mut auto = RosterAgent::from_name("default".into());
    (auto.display_name, auto.display_name_from_machine) = ("Spark".into(), true);
    let mut explicit = RosterAgent::from_name("ops".into());
    explicit.display_name = "Ops".into();

    let mut remote = fresh_client();
    remote.connect(Connection {
        url: "https://gw.example.test".into(),
        ..Default::default()
    });
    remote.phase = Phase::Online;
    remote.roster_rows = vec![auto.clone(), explicit.clone()];
    let (ra, _) = build_roster_snapshot_for(&remote, Some("spark"));
    assert!(ra[0].get("profileMetadata").is_none());
    assert_eq!(ra[1]["profileMetadata"]["display_name"], "Ops");

    let mut local = fresh_client();
    local.connect(Connection {
        url: "http://127.0.0.1:8642".into(),
        ..Default::default()
    });
    local.phase = Phase::Online;
    local.roster_rows = vec![auto, explicit];
    let (la, _) = build_roster_snapshot_for(&local, Some("local"));
    assert_eq!(la[0]["profileMetadata"]["display_name"], "Spark");
    assert_eq!(la[1]["profileMetadata"]["display_name"], "Ops");
}

#[test]
fn project_rows_interleaves_reasoning_tools_prose_and_maps_tool_image_id() {
    install_test_guards();
    let mut ch = Chat::default();
    ch.push("user", "Check screenshot".into());
    ch.push("reasoning", "First thought".into());
    ch.push("thinking", "Contiguous detail".into());
    let t1 = ch.push("tool", String::new());
    let t1_key = ch.rows[t1].key;
    let mut td1 = ToolData::default();
    (td1.name, td1.tool_call_id) = ("vision_analyze".into(), "vis-1".into());
    td1.detail = "Line one\nLine two".into();
    td1.image_url = Some("  /srv/cache/vision/shot.png  ".into());
    ch.rows[t1].tool = Some(td1);
    let t1b = ch.push("tool", "second tool".into());
    ch.rows[t1b].tool_name = "terminal".into();
    ch.push("reasoning", "Second thought after tool".into());
    let t2 = ch.push("tool", String::new());
    let mut td2 = ToolData::default();
    (td2.name, td2.tool_call_id, td2.image_url) =
        ("vision_analyze".into(), "vis-2".into(), Some("   ".into()));
    ch.rows[t2].tool = Some(td2);
    for (i, bad) in [
        "https://cdn.example.test/x.png",
        "http://cdn.example.test/x.png",
        "file:///srv/cache/x.png",
        "data:image/svg+xml;base64,PHN2Zy8+",
    ]
    .into_iter()
    .enumerate()
    {
        let ti = ch.push("tool", String::new());
        ch.rows[ti].tool = Some(ToolData {
            name: "vision_analyze".into(),
            tool_call_id: format!("vis-bad-{i}"),
            image_url: Some(bad.into()),
            ..ToolData::default()
        });
    }
    let t_data = ch.push("tool", String::new());
    let t_data_key = ch.rows[t_data].key;
    ch.rows[t_data].tool = Some(ToolData {
        name: "vision_analyze".into(),
        tool_call_id: "vis-data".into(),
        image_url: Some("data:image/png;base64,iVBORw0KGgo=".into()),
        ..ToolData::default()
    });
    ch.push("assistant", "Intermediate prose".into());
    ch.push("reasoning", "Third thought after prose".into());
    ch.push("assistant", "More prose".into());
    let t3 = ch.push("tool", "after prose".into());
    ch.rows[t3].tool_name = "terminal".into();
    ch.push("assistant", "Final reply".into());

    let msgs = project_rows(&ch.rows, 200);
    assert_eq!(msgs.len(), 8);
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(
        msgs[1].reasoning_summary.as_deref(),
        Some("First thought\nContiguous detail")
    );
    assert_eq!(msgs[1].tool_calls.len(), 2);
    assert_eq!(
        msgs[1].tool_calls[0].image_attachment_id.as_deref(),
        Some(tool_image_attachment_id(t1_key).as_str())
    );
    assert_eq!(
        msgs[1].tool_calls[0].summary_lines,
        vec!["Line one", "Line two"]
    );
    assert_eq!(msgs[1].tool_calls[1].image_attachment_id, None);
    assert_eq!(
        msgs[2].reasoning_summary.as_deref(),
        Some("Second thought after tool")
    );
    assert_ne!(msgs[1].id, msgs[2].id);
    assert_eq!(msgs[2].tool_calls.len(), 6);
    assert!(
        msgs[2].tool_calls[..5]
            .iter()
            .all(|t| t.image_attachment_id.is_none() && !t.image_loading)
    );
    assert_eq!(
        msgs[2].tool_calls[5].image_attachment_id.as_deref(),
        Some(tool_image_attachment_id(t_data_key).as_str())
    );
    assert!(!msgs[2].tool_calls[5].image_loading);
    assert_eq!(msgs[3].content, "Intermediate prose");
    assert!(msgs[3].tool_calls.is_empty() && msgs[3].reasoning_summary.is_none());
    assert_eq!(
        msgs[4].reasoning_summary.as_deref(),
        Some("Third thought after prose")
    );
    assert_eq!(msgs[5].content, "More prose");
    assert!(msgs[5].tool_calls.is_empty());
    assert_eq!(msgs[6].content, "");
    assert_eq!(msgs[6].tool_calls.len(), 1);
    assert_eq!(msgs[7].content, "Final reply");
}

#[test]
fn project_rows_projects_notice_detail_and_rich_tool_fields_with_bounds() {
    install_test_guards();
    let mut ch = Chat::default();

    let s1 = ch.push("system", "Background job finished".into());
    ch.rows[s1].display_kind = Some("process_complete".into());
    ch.rows[s1].notice_detail = Some("  exit 0\n**literal** output".into());

    let s2 = ch.push("system", "Plain notice".into());
    ch.rows[s2].display_kind = Some("   ".into());
    ch.rows[s2].notice_detail = Some("  \n ".into());

    let t_rich = ch.push("tool", String::new());
    ch.rows[t_rich].tool = Some(ToolData {
        name: "terminal".into(),
        tool_call_id: "call-rich".into(),
        summary: "Ran check".into(),
        detail: (1..=150)
            .map(|n| format!("line-{n}"))
            .collect::<Vec<_>>()
            .join("\n"),
        command: Some("cargo check".into()),
        exit_code: Some(1),
        stdout: Some("ok line".into()),
        stderr: Some("warning: unused".into()),
        inline_diff: Some("@@ -1 +1 @@\n-old\n+new".into()),
        search_hits: vec![SearchHit {
            title: "Docs".into(),
            url: "https://example.test/docs".into(),
            snippet: "Reference text".into(),
        }],
        clarify_qa: vec![("Proceed?".into(), "Yes".into(), false)],
        is_warning: true,
        local_device: true,
        args_json: Some(r#"{"command":"cargo check"}"#.into()),
        result_json: Some(r#"{"exit_code":1}"#.into()),
        ..ToolData::default()
    });

    let t_bytes = ch.push("tool", String::new());
    ch.rows[t_bytes].tool = Some(ToolData {
        name: "read_file".into(),
        tool_call_id: "call-bytes".into(),
        detail: "é".repeat(10_000),
        ..ToolData::default()
    });

    let t_dup = ch.push("tool", String::new());
    ch.rows[t_dup].tool = Some(ToolData {
        name: "terminal".into(),
        tool_call_id: "call-dup".into(),
        summary: "Same text".into(),
        detail: "  Same text  ".into(),
        ..ToolData::default()
    });

    let msgs = project_rows(&ch.rows, 500);
    assert_eq!(msgs[0].role, MessageRole::System);
    assert_eq!(msgs[0].notice_kind.as_deref(), Some("process_complete"));
    assert_eq!(
        msgs[0].notice_detail.as_deref(),
        Some("  exit 0\n**literal** output")
    );
    assert_eq!(msgs[1].role, MessageRole::System);
    assert_eq!(msgs[1].notice_kind, None);
    assert_eq!(msgs[1].notice_detail, None);

    let rich = &msgs[2].tool_calls[0];
    assert_eq!(rich.summary_lines[0], "Ran check");
    assert_eq!(rich.summary_lines[1], "line-1");
    assert_eq!(rich.summary_lines[120], "line-120");
    assert_eq!(rich.summary_lines[121], "…");
    assert_eq!(rich.summary_lines.len(), 122);
    assert_eq!(rich.command.as_deref(), Some("cargo check"));
    assert_eq!(rich.exit_code, Some(1));
    assert_eq!(rich.stdout.as_deref(), Some("ok line"));
    assert_eq!(rich.stderr.as_deref(), Some("warning: unused"));
    assert_eq!(rich.inline_diff.as_deref(), Some("@@ -1 +1 @@\n-old\n+new"));
    assert_eq!(rich.search_hits.len(), 1);
    assert_eq!(rich.search_hits[0].title, "Docs");
    assert_eq!(rich.clarify_qa, vec![("Proceed?".into(), "Yes".into())]);
    assert!(rich.is_warning && rich.local_device);
    assert_eq!(
        rich.args_json.as_deref(),
        Some(r#"{"command":"cargo check"}"#)
    );
    assert_eq!(rich.result_json.as_deref(), Some(r#"{"exit_code":1}"#));

    let bytes_item = &msgs[2].tool_calls[1];
    assert_eq!(bytes_item.summary_lines.len(), 1);
    assert!(bytes_item.summary_lines[0].ends_with('…'));
    assert!(bytes_item.summary_lines[0].len() <= MAX_TOOL_DETAIL_BYTES + '…'.len_utf8());

    let dup_item = &msgs[2].tool_calls[2];
    assert_eq!(dup_item.summary_lines, vec!["Same text"]);
}

#[test]
fn project_client_projects_interactive_tool_cards() {
    install_test_guards();
    let (mut c, mut l, mut w) = (fresh_client(), fresh_live(), LoadedWorkspace::empty(None));
    let mut sh = ShellState::default();
    c.tabs[0].chat.cards.connection_frame(
        &json!({
            "op_id": "op-9",
            "seq": 1,
            "targets": [{"name": "gh", "display": "GitHub", "kind": "plugin", "action": "install", "state": "pending", "description": "Repo tools"}]
        }),
        true,
    );
    project_client(&c, &mut l, &mut w, &mut sh);
    let Some(InteractiveToolCard::Connection(card)) = &w.transcript.active_tool_card else {
        panic!("an operation with no tool row still shows");
    };
    assert_eq!((card.op_id.as_str(), card.targets.len()), ("op-9", 1));
    assert_eq!(card.targets[0].description, "Repo tools");
    c.tabs[0].chat.cards.connection.as_mut().unwrap().settled = true;
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(w.transcript.active_tool_card, None);

    c.tabs[0].chat.cards.setup_beat = Some(wings_protocol::core::tool_cards::SetupBeat {
        id: json!("sb-1"),
        beat: "tour".into(),
        question: "Pick one".into(),
        card: json!({"options": [{"id": "a", "label": "Alpha"}, {"id": "", "label": "Skip"}]}),
        tool_call_id: None,
    });
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(
        w.transcript.active_tool_card,
        Some(InteractiveToolCard::SetupBeat {
            beat: "tour".into(),
            question: "Pick one".into(),
            options: vec![SetupBeatOption {
                id: "a".into(),
                label: "Alpha".into(),
            }],
        })
    );

    c.tabs[0].chat.cards.theme_pick = Some(wings_protocol::core::tool_cards::ThemePick {
        id: json!("tp-1"),
        picker: "accent".into(),
    });
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(
        w.transcript.active_tool_card,
        Some(InteractiveToolCard::ThemePick {
            picker: "accent".into(),
        })
    );

    c.tabs.clear();
    w.transcript.expanded_errors.insert("row-1".into());
    project_client(&c, &mut l, &mut w, &mut sh);
    assert_eq!(w.transcript.active_tool_card, None);
    assert!(w.transcript.expanded_errors.is_empty());
}

#[test]
fn project_rows_renders_browser_exec_step_label_from_args_json() {
    install_test_guards();
    let mut ch = Chat::default();
    let idx = ch.push("tool", String::new());
    ch.rows[idx].tool = Some(ToolData {
        name: "browser_exec".into(),
        args_json: Some(
            r##"{"code":"# Searching docs for gates\nnew_tab('https://example.test')"}"##.into(),
        ),
        ..ToolData::default()
    });
    let sm = ch.push("tool", String::new());
    ch.rows[sm].tool = Some(ToolData {
        name: "skill_manage".into(),
        args_json: Some(r#"{"action":"patch","name":"demo-skill"}"#.into()),
        ..ToolData::default()
    });
    let msgs = project_rows(&ch.rows, 600);
    let calls = &msgs[0].tool_calls;
    assert_eq!(calls[0].title, "Searching docs for gates");
    // Desktop has no words of its own for a skill edit.
    let phrase = (calls[1].title.as_str(), calls[1].subtitle.as_deref());
    assert_eq!(phrase, ("Skill", Some("Manage")));
}

#[test]
fn a_memory_review_row_hides_its_marker() {
    install_test_guards();
    let mut ch = Chat::default();
    ch.push("system", "review:Saved one memory".into());
    assert_eq!(project_rows(&ch.rows, 0)[0].content, "Saved one memory");
}
