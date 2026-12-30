//! Integration tests for update restart checkpoints, loss reporting, and normal
//! quit when split panes or the floating HUD are open.
use super::*;
use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore, DraftStoreGlobal};
use gpui::{AnyWindowHandle, Entity, EntityInputHandler, VisualTestContext};
use wings_protocol::core::queue::{QueueEdit, QueuedPrompt};
use wings_protocol::core::types::Attachment;
use wings_shell::split_layout::Area;

fn pane_of(rig: &Rig, stored: &str, cx: &impl gpui::AppContext) -> Entity<Ws> {
    rig.main
        .read_with(cx, |ws, _| {
            let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let view = ws.live.tab_view_ids[stored];
            host.chat(view)
        })
        .unwrap()
}

fn view_by_stored(cx: &TestAppContext, stored: &str) -> u64 {
    cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.chat.stored == stored)
            .unwrap()
            .view_id
    })
}

fn init_stores(rig: &Rig, cx: &mut TestAppContext) {
    let dir = rig.dir.clone();
    cx.update(|cx| {
        cx.set_global(DraftStoreGlobal::for_path(dir.join(DRAFTS_FILE_NAME)));
        crate::unsent_glue::start_at(dir.join("wings-unsent"), cx);
    });
}

fn clear_all(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::unsent_glue::reset_for_test(cx);
        if cx.has_global::<DraftStoreGlobal>() {
            cx.remove_global::<DraftStoreGlobal>();
        }
        if cx.has_global::<WindowTabs>() {
            cx.remove_global::<WindowTabs>();
        }
    });
}

fn resized_two_pane(front: usize) -> (SavedWindow, String) {
    let mut win = divided(saved(&["a", "b"], front, &[]), Edge::Right);
    let mut layout = SplitLayout::restore(win.splits.as_deref().unwrap(), |_| true).unwrap();
    let area = Area {
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 600.0,
    };
    let seams = layout.arrange(area, 1000.0).seams;
    assert_eq!(seams.len(), 1);
    assert!(layout.move_seam(&seams[0], -180.0, area, 1000.0));
    let saved_layout = layout.save();
    assert_ne!(win.splits.as_deref(), Some(saved_layout.as_str()));
    win.splits = Some(saved_layout.clone());
    (win, saved_layout)
}

fn draw_once(v: &mut VisualTestContext) {
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();
}

fn open_hud(rig: &Rig, cx: &mut TestAppContext) -> AnyWindowHandle {
    let before: Vec<_> = cx.update(|cx| cx.windows());
    rig.main
        .update(cx, |ws, w, cx| {
            assert!(crate::hud::toggle(ws, w, cx), "hud must open");
        })
        .unwrap();
    cx.run_until_parked();
    let after: Vec<_> = cx.update(|cx| cx.windows());
    after
        .into_iter()
        .find(|w| !before.iter().any(|b| b.window_id() == w.window_id()))
        .expect("hud window handle")
}

#[gpui::test]
fn update_checkpoint_flushes_split_panes_and_hud_and_restores_layout_sizes_and_front(
    cx: &mut TestAppContext,
) {
    let (window, expected_layout) = resized_two_pane(1);
    let rig = launch(cx, "fin-upd-ckpt-split", vec![window], true);
    init_stores(&rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    draw_once(&mut v);
    let a = pane_of(&rig, "a", &v);
    let b = pane_of(&rig, "b", &v);
    let hud = open_hud(&rig, cx);
    assert_ne!(hud.window_id(), rig.main.window_id());
    let mut vh = VisualTestContext::from_window(hud, cx);

    // Keep fresh text pending in both the back pane (a) and the HUD-leased front pane (b),
    // plus a synchronous checkpoint in the same outer update before `Changed` drains.
    let result = vh.update(|w, cx| {
        a.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "fresh back pane a", w, cx);
            });
        });
        b.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "fresh front hud b", w, cx);
            });
        });
        crate::self_update::checkpoint_for_test(cx)
    });
    assert_eq!(result, Ok(()));

    let drafts = DraftStore::load_from(&rig.dir.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:a"), Some("fresh back pane a"));
    assert_eq!(drafts.get("default:b"), Some("fresh front hud b"));

    let on_disk = &tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY];
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].front, Some(1));
    assert_eq!(arrangement(&on_disk[0]).save(), expected_layout);
    clear_all(cx);
}

#[gpui::test]
fn update_checkpoint_flushes_flat_hud_draft(cx: &mut TestAppContext) {
    let rig = launch(
        cx,
        "fin-upd-ckpt-flat-hud",
        vec![saved(&["a"], 0, &[])],
        true,
    );
    init_stores(&rig, cx);
    sync(cx, rig.main);
    let hud = open_hud(&rig, cx);
    let mut vh = VisualTestContext::from_window(hud, cx);
    let root = rig.main.entity(&vh).unwrap();
    let result = vh.update(|w, cx| {
        root.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "fresh flat hud", w, cx);
            });
        });
        crate::self_update::checkpoint_for_test(cx)
    });
    assert_eq!(result, Ok(()));
    let drafts = DraftStore::load_from(&rig.dir.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:a"), Some("fresh flat hud"));
    clear_all(cx);
}

#[gpui::test]
fn update_checkpoint_keeps_unnamed_new_chat_split_pane(cx: &mut TestAppContext) {
    let (window, _) = resized_two_pane(1);
    let rig = launch(cx, "fin-upd-ckpt-new", vec![window], true);
    init_stores(&rig, cx);
    sync(cx, rig.main);
    // Replace pane b with a brand-new unnamed chat, split beside a.
    cx.update_global::<Pcg, _>(|g, _| g.0.new_tab());
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    draw_once(&mut v);
    let a = pane_of(&rig, "a", &v);
    let front = rig
        .main
        .read_with(&v, |ws, cx| ws.front_pane(cx).expect("front split pane"))
        .unwrap();
    let hud = open_hud(&rig, cx);
    let mut vh = VisualTestContext::from_window(hud, cx);
    let result = vh.update(|w, cx| {
        a.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "back stored", w, cx);
            });
        });
        front.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "brand new split draft", w, cx);
            });
        });
        crate::self_update::checkpoint_for_test(cx)
    });
    assert_eq!(result, Ok(()));
    let drafts = DraftStore::load_from(&rig.dir.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:a"), Some("back stored"));
    let on_disk = &tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY];
    assert!(
        on_disk[0].tabs.iter().any(|t| !t.draft.is_empty()),
        "unnamed new-chat pane must be assigned a draft key and saved: {:?}",
        on_disk[0].tabs
    );
    clear_all(cx);
}

#[gpui::test]
fn normal_quit_flushes_split_panes_and_hud_and_restores_layout_sizes_and_front(
    cx: &mut TestAppContext,
) {
    let (window, expected_layout) = resized_two_pane(1);
    let rig = launch(cx, "fin-quit-split", vec![window], true);
    init_stores(&rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    draw_once(&mut v);
    let a = pane_of(&rig, "a", &v);
    let b = pane_of(&rig, "b", &v);
    let hud = open_hud(&rig, cx);
    let mut vh = VisualTestContext::from_window(hud, cx);
    vh.update(|w, cx| {
        a.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "quit back a", w, cx);
            });
        });
        b.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "quit front hud b", w, cx);
            });
        });
        crate::bootstrap::quit_app(cx);
    });
    let drafts = DraftStore::load_from(&rig.dir.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:a"), Some("quit back a"));
    assert_eq!(drafts.get("default:b"), Some("quit front hud b"));
    let on_disk = &tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY];
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].front, Some(1));
    assert_eq!(arrangement(&on_disk[0]).save(), expected_layout);
    clear_all(cx);
}

#[gpui::test]
fn closing_last_split_window_flushes_pending_pane_drafts(cx: &mut TestAppContext) {
    let (window, expected_layout) = resized_two_pane(1);
    let rig = launch(cx, "fin-close-last-split", vec![window], true);
    init_stores(&rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    draw_once(&mut v);
    let a = pane_of(&rig, "a", &v);
    let b = pane_of(&rig, "b", &v);
    v.update(|w, cx| {
        a.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "x-close a", w, cx);
            });
        });
        b.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "x-close b", w, cx);
            });
        });
        window_closing(w, cx);
        crate::unsent_glue::finish_writes(cx);
    });
    let drafts = DraftStore::load_from(&rig.dir.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:a"), Some("x-close a"));
    assert_eq!(drafts.get("default:b"), Some("x-close b"));
    let on_disk = &tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY];
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].front, Some(1));
    assert_eq!(arrangement(&on_disk[0]).save(), expected_layout);
    clear_all(cx);
}

#[gpui::test]
fn update_losses_blocks_back_pane_work_and_routes_hidden_hud_risks(cx: &mut TestAppContext) {
    let (window, _) = resized_two_pane(1);
    let rig = launch(cx, "fin-upd-losses", vec![window], true);
    init_stores(&rig, cx);
    sync(cx, rig.main);
    cx.update(crate::self_update::open_view_for_test);
    cx.run_until_parked();
    let va = view_by_stored(cx, "a");

    // 1. Unfinished edit of a waiting message in back pane `a` blocks restart.
    cx.update_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter_mut().find(|t| t.view_id == va).unwrap();
        t.queue.entries.push(QueuedPrompt {
            id: "q1".into(),
            text: "queued".into(),
            ..Default::default()
        });
        t.queue.editing = Some(QueueEdit {
            entry_id: "q1".into(),
            prior_draft: "before".into(),
            prior_files: Vec::new(),
        });
    });
    let err = cx
        .update(crate::self_update::losses_for_test)
        .expect_err("back-pane queue edit must block restart");
    assert!(err.contains("waiting message"), "{err}");
    cx.update_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter_mut().find(|t| t.view_id == va).unwrap();
        t.queue.editing = None;
        t.queue.entries.clear();
    });

    // 2. A file being read in back pane `a` blocks restart.
    cx.executor().allow_parking();
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.stage_files(
            va,
            vec![Attachment::Bytes {
                name: "slow.txt".into(),
                data: b"abc".to_vec(),
            }],
            || {},
        );
    });
    let err = cx
        .update(crate::self_update::losses_for_test)
        .expect_err("back-pane file read must block restart");
    assert!(err.contains("attached files"), "{err}");
    // Drain the staged file and clear it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while cx.update_global::<Pcg, _>(|g, _| {
        g.0.poll_files();
        g.0.tabs.iter().any(|t| t.files.reading())
    }) && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // 3. Unsaved file edit + running terminal while HUD hides the owner window:
    // every loss is named, and no prompt targets the hidden owner window.
    rig.main
        .update(cx, |ws, w, cx| {
            crate::right_panel::files::edit::open_dirty_for_test(ws, "/synthetic/notes.rs", w, cx);
            crate::right_panel::terminal::open_fake_live_tab_for_test(ws, w, cx);
        })
        .unwrap();
    let _hud = open_hud(&rig, cx);
    let risks = cx
        .update(crate::self_update::losses_for_test)
        .expect("risks list");
    let flat: Vec<String> = risks.iter().flat_map(|(_, rows)| rows.clone()).collect();
    assert!(
        flat.iter().any(|r| r.contains("Unsaved edits: notes.rs")),
        "{flat:?}"
    );
    assert!(flat.iter().any(|r| r.starts_with("Terminal:")), "{flat:?}");
    assert!(
        risks
            .iter()
            .all(|(target, _)| target.window_id() != rig.main.window_id()),
        "prompt must not target the HUD-hidden owner window: {risks:?}"
    );

    // 4. Normal quit guard also sees the unsaved file edit on a split window
    // and never leaves the HUD hiding its prompt target.
    cx.update(|cx| {
        crate::bootstrap::quit_guard_glue::set_allow_test_prompt(true, cx);
        crate::bootstrap::quit_guard_glue::request_quit(cx);
    });
    cx.run_until_parked();
    let (_, detail) = cx.pending_prompt().expect("quit guard prompt");
    assert!(detail.contains("notes.rs"), "{detail}");
    let hidden = cx.update(crate::hud::owns_any_for_test);
    assert!(
        !hidden,
        "HUD must be dismissed/owner revealed before quit prompt"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    clear_all(cx);
}
