use std::cell::RefCell;
use std::rc::Rc;

use gpui::{VisualTestContext as Vcx, point, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_i18n::generated::strings as s;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::http_proxy::{MAX_PROXY_BODY_BYTES, ProxyError, ProxyResponse};
use wings_shell::model::ToastTone as TT;
use wings_shell::tab_bar::CMD_VIEW_TERMINAL;
use wings_sidebar::model::{ChatRowModel, SessionMenuOwner, SidebarAction as SA};

use super::super::archive_undo::tests::{self as ht, MockServer, Reply, SNAP_JSON};
use super::tests::{open_ws, seed_project_with_path, take_all_rpcs, wait_toast};
use super::*;
use crate::export_unopened_glue::{
    AMBIGUOUS_SESSION_OWNER, ExportTarget, active_claim_count, export_unopened_session_target,
    export_unopened_session_with, fetch_unopened_export_markdown_with,
};
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::ConnectionMode as CM;
use crate::workspace::draft_store::displayed_view_id;

fn pinned_row(id: &str, profile: &str, title: &str, conn: Option<&str>) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        pinned: true,
        profile: Some(profile.into()),
        connection_id: conn.map(str::to_owned),
        ..Default::default()
    }
}

fn json_resp(body: &str) -> ProxyResponse {
    ProxyResponse {
        status: 200,
        content_type: "application/json".into(),
        extra_headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

#[gpui::test]
fn m1_equal_session_ids_require_matching_profile_and_reject_ambiguity(
    cx: &mut gpui::TestAppContext,
) {
    let srv = MockServer::start(vec![Reply::new(
        "200 OK",
        r#"{"messages":[{"role":"user","content":"From beta"}]}"#,
    )]);
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let mut alpha_tab = Tab::new(11);
    alpha_tab.profile = "alpha".into();
    (alpha_tab.chat.stored, alpha_tab.chat.id) = ("shared-x".into(), "shared-x".into());
    cli.tabs = vec![alpha_tab];
    cli.selected = 0;

    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();

    let delivered: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let d_beta = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, w, cx| {
        ws.live.connection_generation = 1;
        ws.workspace.active_profile = "alpha".into();
        ws.workspace.active_session_id = Some("shared-x".into());
        ws.workspace.sidebar.pinned = vec![
            pinned_row("shared-x", "alpha", "Alpha X", None),
            pinned_row("shared-x", "beta", "Beta X", None),
        ];
        ht::bind_http(ws, &srv.url, "tok-m1");

        // Bare export without explicit owner is rejected as ambiguous (no HTTP request).
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::ExportSession("shared-x".into()), w, cx);
        let t = ws.shell.toasts.last().expect("ambiguity toast");
        assert_eq!(t.title, s::DESKTOP_SESSION_EXPORT_FAILED);
        assert_eq!(t.message.as_deref(), Some(AMBIGUOUS_SESSION_OWNER));
        assert_eq!(t.tone, TT::Warning);

        // Explicit beta owner via ExportTarget selects beta instead of first pin (alpha).
        ws.shell.toasts.clear();
        export_unopened_session_target(
            ws,
            ExportTarget {
                sid: "shared-x".into(),
                title: "Beta X".into(),
                owner: Some(SessionMenuOwner {
                    profile: Some("beta".into()),
                    connection_id: None,
                }),
            },
            1024 * 1024,
            move |_, title, _, md, _| d_beta.borrow_mut().push((title, md)),
            cx,
        );
    })
    .unwrap();
    let req = srv.next_req();
    assert_eq!(
        req.target,
        "/api/sessions/shared-x/messages?limit=500&offset=0&order=oldest&include_compacted=true&profile=beta"
    );
    ht::wait_until(&mut vcx, |_| delivered.borrow().len() == 1);
    assert_eq!(delivered.borrow()[0].0, "Beta X");
    assert!(delivered.borrow()[0].1.contains("From beta"));

    // Bare reload is rejected; explicit beta reload does NOT touch open alpha tab!
    let _ = take_all_rpcs(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::ReloadSession("shared-x".into()), w, cx);
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some(AMBIGUOUS_SESSION_OWNER)
        );
        // Open owned context menu for beta, then invoke ReloadSession -> inherits beta owner.
        let owner = SessionMenuOwner::from_row(&ws.workspace.sidebar.pinned[1]);
        ws.handle_sidebar_action(
            owner.open_menu("shared-x", true, point(px(12.0), px(24.0))),
            w,
            cx,
        );
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(SA::ReloadSession("shared-x".into()), w, cx);
    })
    .unwrap();
    let rpcs = take_all_rpcs(&mut rx);
    assert!(
        rpcs.iter().all(|(m, _)| m != "session.resume"),
        "alpha tab must not be resumed when reloading beta/shared-x: {rpcs:?}"
    );
    // Remote connection_id mismatch also must not resume local tab.
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(
            SA::ReloadSessionOwned(
                "shared-x".into(),
                SessionMenuOwner {
                    profile: Some("alpha".into()),
                    connection_id: Some("remote-node".into()),
                },
            ),
            w,
            cx,
        );
        assert_eq!(ws.shell.toasts.last().unwrap().title, s::ZONES_RELOAD);
    })
    .unwrap();
    assert!(
        take_all_rpcs(&mut rx)
            .iter()
            .all(|(m, _)| m != "session.resume")
    );
    // Active transcript belonging to alpha must not be exported when owner is beta.
    win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = CM::Fixture;
        ws.shell.toasts.clear();
        ws.handle_sidebar_action(
            SA::ExportSessionOwned(
                "shared-x".into(),
                SessionMenuOwner {
                    profile: Some("beta".into()),
                    connection_id: None,
                },
            ),
            w,
            cx,
        );
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some("Open this chat before exporting it.")
        );
    })
    .unwrap();
    srv.finish();
}

#[gpui::test]
fn m2_reload_keeps_pinned_window_on_b_while_global_stays_on_a(cx: &mut gpui::TestAppContext) {
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let mut a = Tab::new(10);
    a.profile = "default".into();
    (a.chat.stored, a.chat.id, a.draft) = ("sess-a".into(), "sess-a".into(), "draft-a".into());
    let mut b = Tab::new(20);
    b.profile = "default".into();
    (b.chat.stored, b.chat.id, b.draft) = ("sess-b".into(), "sess-b".into(), "draft-b".into());
    let mut c = Tab::new(30);
    c.profile = "default".into();
    (c.chat.stored, c.chat.id, c.draft) = ("sess-c".into(), "sess-c".into(), "draft-c".into());
    cli.tabs = vec![a, b, c];
    cli.selected = 1; // Project B first.

    let win_b = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win_b.into(), cx);
    win_b
        .update(&mut vcx, |ws, w, cx| {
            ws.sync_live_after(w, cx);
            ws.live.multi_window_pinned = true;
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
            assert_eq!(ws.workspace.composer.text, "draft-b");
        })
        .unwrap();
    // Another window switches global client selection to A (index 0).
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0));
    let _ = take_all_rpcs(&mut rx);

    // Reload B from pinned window B.
    win_b
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SA::ReloadSession("sess-b".into()), w, cx);
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
            assert_eq!(ws.workspace.composer.text, "draft-b");
            assert_eq!(displayed_view_id(ws), Some(20));
            assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
        })
        .unwrap();
    assert_eq!(vcx.read(|cx| cx.global::<Pcg>().0.selected), 0);
    let rpcs_b = take_all_rpcs(&mut rx);
    assert!(
        rpcs_b
            .iter()
            .any(|(m, p)| m == "session.resume" && p["session_id"] == "sess-b"),
        "expected session.resume for sess-b, got {rpcs_b:?}"
    );

    // Reload third open tab C from pinned window B: B stays on B, global stays on A.
    win_b
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SA::ReloadSession("sess-c".into()), w, cx);
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
            assert_eq!(ws.workspace.composer.text, "draft-b");
            assert_eq!(displayed_view_id(ws), Some(20));
        })
        .unwrap();
    assert_eq!(vcx.read(|cx| cx.global::<Pcg>().0.selected), 0);
    let rpcs_c = take_all_rpcs(&mut rx);
    assert!(
        rpcs_c
            .iter()
            .any(|(m, p)| m == "session.resume" && p["session_id"] == "sess-c"),
        "expected session.resume for sess-c, got {rpcs_c:?}"
    );
}

#[test]
fn m3_export_honors_has_more_on_short_page_and_fails_on_non_progress() {
    let mut seen_queries = Vec::new();
    let mut step = 0usize;
    let (_, md) = fetch_unopened_export_markdown_with(
        "default",
        None,
        "s-short",
        "Short",
        1024 * 1024,
        "",
        |req| {
            seen_queries.push(req.query.clone().unwrap_or_default());
            step += 1;
            match step {
                1 => Ok(json_resp(
                    r#"{"messages":[{"role":"user","content":"A"},{"role":"assistant","content":"B"}],"pagination":{"limit":120,"has_more":true}}"#,
                )),
                _ => Ok(json_resp(
                    r#"{"messages":[{"role":"user","content":"C"}],"pagination":{"limit":120,"has_more":false}}"#,
                )),
            }
        },
    )
    .expect("short page with has_more=true should continue");
    assert_eq!(seen_queries.len(), 2);
    assert!(seen_queries[0].contains("offset=0"));
    assert!(seen_queries[1].contains("offset=2"));
    assert!(md.contains("A") && md.contains("B") && md.contains("C"));

    // Non-progressing page with explicit has_more=true returns explicit error.
    let err = fetch_unopened_export_markdown_with(
        "default",
        None,
        "s-stall",
        "Stall",
        1024 * 1024,
        "",
        |_| {
            Ok(json_resp(
                r#"{"messages":[],"pagination":{"limit":120,"has_more":true}}"#,
            ))
        },
    )
    .unwrap_err();
    assert!(err.contains("did not advance"), "got {err}");

    // Without has_more, short page stops cleanly via length heuristic.
    let mut calls = 0usize;
    let _ = fetch_unopened_export_markdown_with(
        "default",
        None,
        "s-noflag",
        "NoFlag",
        1024 * 1024,
        "",
        |_| {
            calls += 1;
            Ok(json_resp(
                r#"{"messages":[{"role":"user","content":"Only"}],"pagination":{"limit":120}}"#,
            ))
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
}

#[gpui::test]
fn m4_oversized_page_retries_with_halved_limit_and_fails_at_one(cx: &mut gpui::TestAppContext) {
    // Halving down to 1 and failing when even limit=1 is too large.
    let mut limits = Vec::new();
    let err = fetch_unopened_export_markdown_with(
        "default",
        None,
        "s-huge",
        "Huge",
        crate::export_unopened_glue::MAX_EXPORT_BYTES,
        "",
        |req| {
            let q = req.query.as_deref().unwrap_or("");
            assert!(q.contains("offset=0"), "offset drifted: {q}");
            let lim: usize = q
                .split('&')
                .find_map(|p| p.strip_prefix("limit="))
                .and_then(|v| v.parse().ok())
                .unwrap();
            limits.push(lim);
            Err(ProxyError::InvalidResponse("response body too large"))
        },
    )
    .unwrap_err();
    assert_eq!(limits, vec![500, 250, 125, 62, 31, 15, 7, 3, 1]);
    assert!(err.contains("size limit"), "got {err}");

    // End-to-end through real HttpProxyClient exceeding 4 MiB on limit=500, succeeding at 250.
    let oversized = format!(
        r#"{{"messages":[{{"role":"user","content":"{}"}}]}}"#,
        "x".repeat(MAX_PROXY_BODY_BYTES)
    );
    let srv = MockServer::start(vec![
        Reply::new("200 OK", oversized),
        Reply::new(
            "200 OK",
            r#"{"messages":[{"role":"user","content":"Part1"}],"pagination":{"limit":250,"has_more":true}}"#,
        ),
        Reply::new(
            "200 OK",
            r#"{"messages":[{"role":"assistant","content":"Part2"}],"pagination":{"limit":250,"has_more":false}}"#,
        ),
    ]);
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    let delivered: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let d = Rc::clone(&delivered);
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.connection_generation = 1;
        ht::bind_http(ws, &srv.url, "tok-m4");
        export_unopened_session_with(
            ws,
            "s-4mb".into(),
            "Big".into(),
            crate::export_unopened_glue::MAX_EXPORT_BYTES,
            move |_, _, _, md, _| d.borrow_mut().push(md),
            cx,
        );
    })
    .unwrap();
    let r1 = srv.next_req();
    let r2 = srv.next_req();
    let r3 = srv.next_req();
    assert!(r1.target.contains("limit=500&offset=0"), "{}", r1.target);
    assert!(r2.target.contains("limit=250&offset=0"), "{}", r2.target);
    assert!(r3.target.contains("limit=250&offset=1"), "{}", r3.target);
    ht::wait_until(&mut vcx, |_| delivered.borrow().len() == 1);
    assert!(delivered.borrow()[0].contains("Part1"));
    assert!(delivered.borrow()[0].contains("Part2"));
    srv.finish();
}

#[gpui::test]
fn m5_unrelated_422_does_not_trigger_move_session_workspace(cx: &mut gpui::TestAppContext) {
    // Rejections naming unrelated fields (especially expected_revision) must return Err.
    for (status, body) in [
        (
            422,
            br#"{"detail":"extra_forbidden: expected_revision"}"#.as_slice(),
        ),
        (
            422,
            br#"{"detail":[{"type":"extra_forbidden","loc":["body","expected_revision"],"msg":"Extra inputs are not permitted"}]}"#.as_slice(),
        ),
        (
            422,
            br#"{"detail":[{"type":"extra_forbidden","loc":["body","project_membership"]},{"type":"missing","loc":["body","expected_revision"]}]}"#.as_slice(),
        ),
        (
            422,
            br#"{"detail":"unknown field 'other_field'"}"#.as_slice(),
        ),
        (
            400,
            br#"{"error":"invalid_params","field":"expected_revision"}"#.as_slice(),
        ),
    ] {
        assert!(
            matches!(
                classify_patch_response(status, body),
                Err(SessionMutationError::Failed(_))
            ),
            "expected Failed for status={status} body={}",
            String::from_utf8_lossy(body)
        );
    }
    // Pydantic 422 targeting project_membership still classifies as Unsupported.
    assert!(matches!(
        classify_patch_response(
            422,
            br#"{"detail":[{"type":"extra_forbidden","loc":["body","project_membership"],"msg":"Extra inputs are not permitted"}]}"#
        ),
        Ok(MovePatchOutcome::Unsupported(_))
    ));

    let srv = MockServer::start(vec![
        Reply::new("200 OK", SNAP_JSON),
        Reply::new(
            "422 Unprocessable Entity",
            r#"{"detail":[{"type":"extra_forbidden","loc":["body","expected_revision"],"msg":"Extra inputs are not permitted"}]}"#,
        ),
    ]);
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, _, cx| {
        seed_project_with_path(ws, "p-1", "Alpha", Some("/tmp/alpha-repo"));
        ws.live.connection_generation = 1;
        ht::bind_http(ws, &srv.url, "tok-m5");
        ws.move_session_to_project_live("s-rev".into(), Some("p-1".into()), cx);
    })
    .unwrap();
    srv.skip_pair();
    wait_toast(&mut vcx, win);
    assert!(
        take_all_rpcs(&mut rx)
            .iter()
            .all(|(m, _)| m != "session.resume")
    );
    srv.finish();
}

#[gpui::test]
fn m7_view_terminal_requires_usable_local_session(cx: &mut gpui::TestAppContext) {
    let win = open_ws(cx, Lw::empty(None), CM::Connected, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    let has_term = |ws: &crate::workspace::WingsWorkspace| {
        ws.shell.commands.iter().any(|c| c.id == CMD_VIEW_TERMINAL)
    };
    win.update(&mut vcx, |ws, _, _| {
        ht::bind_http(ws, "http://127.0.0.1:8787", "tok");
        for bad in [None, Some(""), Some("   "), Some(".."), Some("__new__:1")] {
            ws.workspace.active_session_id = bad.map(str::to_owned);
            sync_view_menu_commands_with(ws, true, |_, _| true);
            assert!(!has_term(ws), "should omit terminal for {bad:?}");
        }
        ws.workspace.active_session_id = Some("s-local".into());
        sync_view_menu_commands_with(ws, true, |_, _| true);
        assert!(has_term(ws));
        // Clearing active session removes the stale command on refresh.
        ws.workspace.active_session_id = None;
        sync_view_menu_commands_with(ws, true, |_, _| true);
        assert!(!has_term(ws));
    })
    .unwrap();
}

#[gpui::test]
fn m9_two_windows_concurrent_exports_do_not_erase_each_others_claim(cx: &mut gpui::TestAppContext) {
    let (gate_x, rel_x) = Reply::gated("200 OK", r#"{"messages":[{"role":"user","content":"X"}]}"#);
    let (gate_y, rel_y) = Reply::gated("200 OK", r#"{"messages":[{"role":"user","content":"Y"}]}"#);
    let srv_x = MockServer::start(vec![gate_x]);
    let srv_y = MockServer::start(vec![gate_y]);

    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win_a = open_ws(cx, Lw::empty(None), CM::Connected, Some(cli));
    let win_b = cx.add_window(|_, cx| {
        crate::workspace::WingsWorkspace::from_loaded(
            Lw::empty(None),
            CM::Connected,
            crate::RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = Vcx::from_window(win_a.into(), cx);
    vcx.background_executor.allow_parking();

    win_a
        .update(&mut vcx, |ws, _, cx| {
            ws.live.connection_generation = 3;
            ht::bind_http(ws, &srv_x.url, "tok-a");
            export_unopened_session_with(
                ws,
                "s-x".into(),
                "X".into(),
                1024,
                |_, _, _, _, _| {},
                cx,
            );
        })
        .unwrap();
    let _ = srv_x.next_req();
    assert_eq!(vcx.read(active_claim_count), 1);

    win_b
        .update(&mut vcx, |ws, _, cx| {
            ws.live.connection_generation = 0;
            ht::bind_http(ws, &srv_y.url, "tok-b");
            export_unopened_session_with(
                ws,
                "s-y".into(),
                "Y".into(),
                1024,
                |_, _, _, _, _| {},
                cx,
            );
            // Cross-window duplicate export of s-x must be deduped.
            export_unopened_session_with(
                ws,
                "s-x".into(),
                "X".into(),
                1024,
                |_, _, _, _, _| {},
                cx,
            );
        })
        .unwrap();
    let _ = srv_y.next_req();
    assert_eq!(vcx.read(active_claim_count), 2);

    // Same-window duplicate export of s-x while in flight must remain deduped.
    win_a
        .update(&mut vcx, |ws, _, cx| {
            export_unopened_session_with(
                ws,
                "s-x".into(),
                "X".into(),
                1024,
                |_, _, _, _, _| {},
                cx,
            );
        })
        .unwrap();
    assert_eq!(vcx.read(active_claim_count), 2);

    rel_y.send(()).unwrap();
    ht::wait_until(&mut vcx, |c| c.read(active_claim_count) == 1);
    rel_x.send(()).unwrap();
    ht::wait_until(&mut vcx, |c| c.read(active_claim_count) == 0);
    srv_x.finish();
    srv_y.finish();
}

#[test]
fn parse_export_messages_filters_hidden_model_only_tool_and_empty_rows() {
    use wings_transcript::model::MessageRole;

    let rows = vec![
        serde_json::json!({"role": "user", "content": "Hello"}),
        serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{"id": "t1"}]}),
        serde_json::json!({"role": "tool", "content": "tool output"}),
        serde_json::json!({"role": "assistant", "content": "raw", "display_content": "Shown"}),
        serde_json::json!({"role": "assistant", "content": [{"type": "text", "text": "Part A"}, {"type": "text", "text": "Part B"}]}),
        serde_json::json!({"role": "user", "content": "hidden", "display_kind": "hidden"}),
        serde_json::json!({"role": "system", "content": "internal", "model_only": true}),
        serde_json::json!({"role": "system", "content": "Notice"}),
    ];
    let parsed = crate::export_unopened_glue::parse_export_messages(&rows);
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].role, MessageRole::User);
    assert_eq!(parsed[0].content, "Hello");
    assert_eq!(parsed[1].role, MessageRole::Assistant);
    assert_eq!(parsed[1].content, "Shown");
    assert_eq!(parsed[2].content, "Part A\nPart B");
    assert_eq!(parsed[3].role, MessageRole::System);
    assert_eq!(parsed[3].content, "Notice");
}
