use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{SoundsGlobal, register_globals};
use crate::workspace::sounds_glue::{
    SoundsTracker, TabRunSnapshot, build_branch_mutate_params, parse_branched_session_id,
    parse_resume_fence, start_branch_unopened,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext};
use std::fs;
use std::sync::atomic::AtomicUsize;
use tokio::sync::mpsc;
use wings_platform::audio_out::{AudioSink, Pcm};
use wings_platform::completion_sound::Sounds;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase, Tab};
use wings_sidebar::model::SidebarAction;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wings-drafts-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn file(&self) -> PathBuf {
        self.0.join(DRAFTS_FILE_NAME)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn draft_store_round_trip_atomic_overwrite_and_remove() {
    let tmp = TempDir::new("roundtrip");
    let path = tmp.file();
    let mut store = DraftStore::default();
    assert!(store.set("default:s1", "hello world"));
    assert!(store.set("default:s2", "  keep padding  "));
    assert!(!store.set("default:s2", "  keep padding  "));
    assert!(!store.set("default:missing", "   "));
    store.save_to(&path).expect("save initial");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let loaded = DraftStore::load_from(&path);
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded.get("default:s1"), Some("hello world"));
    assert_eq!(loaded.get("default:s2"), Some("  keep padding  "));

    // Overwrite atomically and remove s1 (both explicit remove and blank set).
    let mut updated = loaded;
    assert!(updated.set("default:s1", ""));
    assert!(updated.set("default:s2", "updated text"));
    assert!(updated.remove("default:s2"));
    assert!(updated.is_empty());
    updated.save_to(&path).expect("save overwrite");

    let reloaded = DraftStore::load_from(&path);
    assert!(reloaded.is_empty());
    assert_eq!(reloaded.get("default:s1"), None);
    assert_eq!(reloaded.get("default:s2"), None);
}

#[test]
fn draft_store_keeps_64_whole_drafts() {
    let mut store = DraftStore::default();
    for i in 0..MAX_DRAFT_ENTRIES {
        assert!(store.set(&format!("default:s{i}"), &format!("draft-{i}")));
    }
    // Touch s0 so s1 becomes the oldest updated entry.
    assert!(store.set("default:s0", "refreshed-0"));
    assert!(store.set("default:s64", "draft-64"));
    assert!(store.set("default:s65", "draft-65"));
    assert_eq!(store.len(), MAX_DRAFT_ENTRIES);
    assert_eq!(store.get("default:s0"), Some("refreshed-0"));
    assert_eq!(store.get("default:s1"), None);
    assert_eq!(store.get("default:s2"), None);
    assert_eq!(store.get("default:s3"), Some("draft-3"));
    assert_eq!(store.get("default:s65"), Some("draft-65"));

    // A draft over the limit is not saved at all; one at the limit is saved whole.
    assert!(!store.set("default:big", &"a".repeat(MAX_DRAFT_BYTES + 1)));
    assert_eq!(store.get("default:big"), None);
    let exact = "x".repeat(MAX_DRAFT_BYTES);
    assert!(store.set("default:exact", &exact));
    assert!(store.get("default:exact") == Some(exact.as_str()));
    assert!(!store.set("", "nope"));
    assert!(!store.set("bad\0key", "nope"));

    let tmp = TempDir::new("cap");
    let path = tmp.file();
    store.save_to(&path).expect("save bounded");
    let loaded = DraftStore::load_from(&path);
    assert_eq!(loaded.len(), MAX_DRAFT_ENTRIES);
    assert_eq!(
        loaded.get("default:exact").map(str::len),
        Some(MAX_DRAFT_BYTES)
    );
}

#[test]
fn draft_store_skips_disk_io_under_preset_or_denied_keychain() {
    install_test_guards();
    assert!(!io_allowed(None));
    assert!(!io_allowed(Some("empty-landing")));
    let mut called = false;
    let p = default_path_with(None, || {
        called = true;
        Some(PathBuf::from("/nonexistent/should-not-run"))
    });
    assert!(p.is_none());
    assert!(!called);
    assert!(default_path(None).is_none());
    assert!(default_path(Some("chat-active")).is_none());
}

fn open_ws(
    cx: &mut TestAppContext,
    state_preset: Option<&str>,
) -> (
    gpui::WindowHandle<WingsWorkspace>,
    VisualTestContext,
    mpsc::UnboundedReceiver<Command>,
) {
    install_test_guards();
    let opts = RuntimeOptions {
        state_preset: state_preset.map(str::to_owned),
        ..Default::default()
    };
    let (tx, rx) = mpsc::unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut t1 = Tab::new(1);
        t1.chat.stored = "sess-1".into();
        t1.chat.id = "sess-1".into();
        let mut t2 = Tab::new(2);
        t2.chat.stored = "sess-2".into();
        t2.chat.id = "sess-2".into();
        client.tabs = vec![t1, t2];
        client.selected = 0;
        cx.set_global(Pcg(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    (win, VisualTestContext::from_window(win.into(), cx), rx)
}

#[gpui::test]
fn draft_store_restores_on_switch_persists_and_clears_on_submit_or_preset(cx: &mut TestAppContext) {
    let tmp = TempDir::new("gpui");
    let path = tmp.file();
    let mut seed = DraftStore::default();
    seed.set("default:sess-1", "restored-one");
    seed.save_to(&path).expect("seed");

    let (win, mut vcx, _rx) = open_ws(cx, None);
    win.update(&mut vcx, |ws, _, cx| {
        cx.set_global(DraftStoreGlobal::for_path(path.clone()));
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "restored-one");
        assert_eq!(ws.composer_input.read(cx).text(), "restored-one");
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "restored-one");

        // Switch to sess-2, edit, flush immediately.
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1);
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "");
        ws.workspace.composer.text = "unsent-two".into();
        ws.flush_live_draft_now(cx);

        // Submit/clear sess-2 removes its persisted draft.
        ws.set_live_draft_snapshot(Some(2), String::new(), cx);
        // Edit sess-1 to a new draft and flush immediately.
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
        ws.sync_live_draft(cx);
        ws.workspace.composer.text = "edited-one".into();
        ws.flush_live_draft_now(cx);
    })
    .expect("update");
    vcx.run_until_parked();

    let on_disk = DraftStore::load_from(&path);
    assert_eq!(on_disk.get("default:sess-1"), Some("edited-one"));
    assert_eq!(on_disk.get("default:sess-2"), None);

    // Preset mode skips both restore and write even when a DraftStoreGlobal exists.
    let preset_tmp = TempDir::new("preset");
    let preset_path = preset_tmp.file();
    let mut pseed = DraftStore::default();
    pseed.set("default:sess-1", "must-not-load");
    pseed.save_to(&preset_path).expect("seed preset");
    let (pwin, mut pvcx, _prx) = open_ws(cx, Some("empty-landing"));
    pwin.update(&mut pvcx, |ws, _, cx| {
        cx.set_global(DraftStoreGlobal::for_path(preset_path.clone()));
        ws.workspace.composer.text.clear();
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "");
        ws.workspace.composer.text = "must-not-save".into();
        ws.flush_live_draft_now(cx);
    })
    .expect("preset update");
    pvcx.run_until_parked();
    assert_eq!(
        DraftStore::load_from(&preset_path).get("default:sess-1"),
        Some("must-not-load")
    );
}

#[test]
fn sounds_tracker_fires_strictly_on_running_true_to_false() {
    let mut tracker = SoundsTracker::default();
    let snap = |view_id, binding, sid: &str, running, count| TabRunSnapshot {
        view_id,
        binding: crate::workspace::sounds_glue::ObservationKey::Local(binding),
        session_id: sid.into(),
        running,
        settled_assistant_count: count,
        has_error: false,
    };

    // Initial connect with idle settled tab or already-running tab never chimes.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", false, 1)])
            .is_empty()
    );
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", true, 0)])
            .is_empty()
    );
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", true, 0)])
            .is_empty()
    );

    // Transition true -> false with streaming-only (unsettled) assistant does not chime.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", false, 0)])
            .is_empty()
    );

    // Transition true -> false with settled assistant chimes strictly once.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", true, 0)])
            .is_empty()
    );
    assert_eq!(
        tracker.observe(1, true, &[snap(1, 1, "s1", false, 1)]),
        vec!["s1".to_owned()]
    );
    // Repeated idle ticks do not chime again.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", false, 1)])
            .is_empty()
    );
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", false, 1)])
            .is_empty()
    );

    // In-place session switch (same view_id, new session_id/binding) does not chime.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 1, "s1", true, 0)])
            .is_empty()
    );
    assert!(
        tracker
            .observe(1, true, &[snap(1, 2, "s2", false, 1)])
            .is_empty()
    );

    // Disconnect/reconnect or connection_generation change while running does not chime.
    assert!(
        tracker
            .observe(1, true, &[snap(1, 2, "s2", true, 0)])
            .is_empty()
    );
    assert!(tracker.observe(1, false, &[]).is_empty());
    assert!(
        tracker
            .observe(2, true, &[snap(1, 2, "s2", false, 1)])
            .is_empty()
    );
}

#[test]
fn sounds_tracker_skips_chime_on_turn_two_abort_or_error() {
    let mut tracker = SoundsTracker::default();
    let snap = |running, count, has_error| TabRunSnapshot {
        view_id: 1,
        binding: crate::workspace::sounds_glue::ObservationKey::Local(1),
        session_id: "s1".into(),
        running,
        settled_assistant_count: count,
        has_error,
    };
    // Turn 1 completes normally.
    assert!(tracker.observe(1, true, &[snap(true, 0, false)]).is_empty());
    assert_eq!(
        tracker.observe(1, true, &[snap(false, 1, false)]),
        vec!["s1".to_owned()]
    );
    // Turn 2 starts with 1 prior assistant row, then aborts with no new settled row.
    assert!(tracker.observe(1, true, &[snap(true, 1, false)]).is_empty());
    assert!(tracker.observe(1, true, &[snap(true, 1, false)]).is_empty());
    assert!(
        tracker
            .observe(1, true, &[snap(false, 1, false)])
            .is_empty()
    );
    // Turn 2 retries and ends with an error even though settled count increased.
    assert!(tracker.observe(1, true, &[snap(true, 1, false)]).is_empty());
    assert!(tracker.observe(1, true, &[snap(false, 2, true)]).is_empty());
    // Turn 3 succeeds cleanly with a new settled assistant row and no error.
    assert!(tracker.observe(1, true, &[snap(true, 2, false)]).is_empty());
    assert_eq!(
        tracker.observe(1, true, &[snap(false, 3, false)]),
        vec!["s1".to_owned()]
    );
    let mut tab = Tab::new(7);
    tab.error = "upstream failed".into();
    let from_tab = TabRunSnapshot::from_tab(&tab);
    assert!(from_tab.has_error);
    assert_eq!(from_tab.settled_assistant_count, 0);
}

struct CountingSink(Arc<AtomicUsize>);

impl AudioSink for CountingSink {
    fn play(&mut self, _pcm: Pcm) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed);
        true
    }
    fn stop(&mut self) {}
}

#[gpui::test]
fn sounds_on_sync_stays_silent_when_isolated_and_branch_unopened_runs_canonical_rpc(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open_ws(cx, None);
    let plays = Arc::new(AtomicUsize::new(0));
    let plays_ref = Arc::clone(&plays);
    win.update(&mut vcx, |ws, w, cx| {
        cx.set_global(SoundsGlobal(Sounds::with_sink(Some(Box::new(
            CountingSink(plays_ref),
        )))));
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        crate::workspace::sounds_glue::on_sync(ws, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].chat.busy = false;
            g.0.tabs[0].chat.receive(&json!({
                "type": "message.complete",
                "payload": { "text": "done" }
            }));
        });
        crate::workspace::sounds_glue::on_sync(ws, cx);
        assert_eq!(plays.load(Ordering::Relaxed), 0);

        // Isolated SidebarAction::BranchSession on unopened session emits no RPC.
        ws.handle_sidebar_action(SidebarAction::BranchSession("sess-remote".into()), w, cx);
        assert!(rx.try_recv().is_err());
        assert_eq!(ws.shell.toasts.last().expect("toast").title, "Branch chat");

        // Direct start_branch_unopened runs resume -> mutate(branch) -> detach -> open_in_new_tab.
        start_branch_unopened(ws, "default".into(), "sess-remote".into(), w, cx);
    })
    .expect("start branch");

    let (resume_id, resume_params) = match rx.try_recv().expect("resume cmd") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.resume");
            (id, params)
        }
        _ => panic!("expected Rpc"),
    };
    assert_eq!(resume_params["session_id"], "sess-remote");
    assert_eq!(resume_params["omit_messages"], true);

    win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Ok(json!({
                    "session_id": "owner-remote",
                    "revision": 7,
                    "execution_generation": 2,
                    "subscription_id": "sub-99"
                })),
            });
        });
    })
    .expect("deliver resume");
    vcx.run_until_parked();

    let (mutate_id, mutate_params) = match rx.try_recv().expect("mutate cmd") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "session.mutate");
            (id, params)
        }
        _ => panic!("expected Rpc"),
    };
    assert_eq!(mutate_params["session_id"], "owner-remote");
    assert_eq!(mutate_params["operation"], "branch");
    assert_eq!(mutate_params["expected_revision"], 7);
    assert_eq!(mutate_params["expected_generation"], 2);

    win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: mutate_id,
                result: Ok(json!({
                    "session_id": "owner-remote",
                    "operation": "branch",
                    "revision": 8,
                    "branched_session_id": "child-42"
                })),
            });
        });
    })
    .expect("deliver mutate");
    vcx.run_until_parked();

    let mut saw_detach = false;
    let mut saw_open_child = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd {
            if method == "session.detach" && params["subscription_id"] == "sub-99" {
                saw_detach = true;
            }
            if method == "session.resume" && params["session_id"] == "child-42" {
                saw_open_child = true;
            }
        }
    }
    assert!(saw_detach, "expected session.detach for unopened parent");
    assert!(saw_open_child, "expected child-42 to open");

    // Stale connection_generation drops an in-flight unopened branch reply.
    win.update(&mut vcx, |ws, w, cx| {
        start_branch_unopened(ws, "default".into(), "sess-stale".into(), w, cx);
        ws.live.connection_generation += 1;
    })
    .expect("start stale branch");
    let stale_id = match rx.try_recv().expect("stale resume") {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "session.resume");
            id
        }
        _ => panic!("expected Rpc"),
    };
    win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: stale_id,
                result: Ok(json!({ "session_id": "sess-stale", "revision": 1 })),
            });
        });
    })
    .expect("deliver stale resume");
    vcx.run_until_parked();
    assert!(
        rx.try_recv().is_err(),
        "stale branch must not send session.mutate"
    );

    // Pure parser edge cases.
    assert!(parse_resume_fence(&json!({ "session_id": "s" }), "s").is_err());
    let fence = parse_resume_fence(&json!({ "session_id": "s", "revision": 3 }), "s").unwrap();
    let built = build_branch_mutate_params(&fence, "req-1");
    assert!(built.get("expected_generation").is_none());
    assert_eq!(
        parse_branched_session_id(&json!({ "branched_session_id": "s" }), "s", "s"),
        None
    );
    assert_eq!(parse_branched_session_id(&json!({}), "s", "s"), None);
}

#[gpui::test]
fn archive_undo_keeps_the_unsent_draft_but_delete_clears_it(cx: &mut TestAppContext) {
    use crate::workspace_actions::session_actions::archive_undo::tests::{
        MockServer, Reply, SNAP_JSON, bind_http, wait_until,
    };
    let dir = TempDir::new("archive");
    let (win, mut v, _rx) = open_ws(cx, None);
    let srv = MockServer::start(
        [SNAP_JSON, r#"{"ok":true}"#, SNAP_JSON, r#"{"ok":true}"#]
            .map(|body| Reply::new("200 OK", body))
            .into(),
    );
    win.update(&mut v, |ws, w, cx| {
        cx.set_global(DraftStoreGlobal::for_path(dir.file()));
        bind_http(ws, &srv.url, "synthetic");
        ws.sync_live_draft(cx);
        ws.workspace.composer.text = "unsent message".into();
        ws.flush_live_draft_now(cx);
        assert_eq!(
            saved("default:sess-1", cx).as_deref(),
            Some("unsent message")
        );
        ws.handle_sidebar_action(SidebarAction::ArchiveSession("sess-1".into()), w, cx);
    })
    .unwrap();
    srv.expect_default_patch("sess-1", true);
    wait_until(&mut v, |v| {
        win.read_with(v, |ws, _| {
            ws.shell
                .toasts
                .iter()
                .any(|t| t.action_label.as_deref() == Some("Undo"))
        })
        .unwrap()
    });
    let toast = win
        .read_with(&v, |ws, _| ws.shell.toasts.last().unwrap().id.clone())
        .unwrap();
    let at = v
        .debug_bounds(format!("portal-toast-action-{toast}").leak())
        .unwrap()
        .center();
    v.simulate_click(at, gpui::Modifiers::none());
    srv.expect_default_patch("sess-1", false);
    wait_until(&mut v, |v| {
        win.read_with(v, |ws, _| {
            ws.shell.toasts.iter().any(|t| t.title == "Restored")
        })
        .unwrap()
    });
    srv.finish();
    v.update(|_, cx| {
        assert_eq!(
            saved("default:sess-1", cx).as_deref(),
            Some("unsent message")
        );
        crate::unsent_glue::finish_writes(cx);
    });
    // Reopen with a fresh client so no in-memory tab can supply the message.
    let (win, mut v, _rx) = open_ws(cx, None);
    win.update(&mut v, |ws, _, cx| {
        cx.set_global(DraftStoreGlobal::for_path(dir.file()));
        ws.sync_live_draft(cx);
        assert_eq!(ws.composer_input.read(cx).text(), "unsent message");
        ws.apply_live_session_delete("default", "sess-1", cx);
        assert_eq!(saved("default:sess-1", cx), None);
    })
    .unwrap();
}
