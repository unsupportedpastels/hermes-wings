//! Integration tests for update restart checkpoints, loss reporting, and normal
//! quit when split panes or the floating HUD are open.
use super::*;
use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore, DraftStoreGlobal};
use gpui::{AnyWindowHandle, Entity, EntityInputHandler, VisualTestContext};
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
