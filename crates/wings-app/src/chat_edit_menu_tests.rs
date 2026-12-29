//! Native Edit menu actions bubble to the window even with a split body.
use super::*;
use crate::bootstrap::{Copy, Paste, SelectAll};
use gpui::{ClipboardItem, VisualTestContext};
use wings_transcript::model::TranscriptAction;

#[gpui::test]
fn edit_menu_operates_on_the_visible_transcript_and_editor(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-edit-menu");
    cx.update(crate::bootstrap::install_app_menus);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let chat = rig
        .main
        .update(cx, |ws, w, cx| {
            let chat = ws.front_pane(cx).unwrap();
            chat.update(cx, |leaf, cx| {
                leaf.handle_transcript_action_in(TranscriptAction::FocusTranscript, w, cx)
            });
            chat
        })
        .unwrap();
    cx.run_until_parked();
    v.write_to_clipboard(ClipboardItem::new_string("before".into()));
    v.dispatch_action(SelectAll);
    v.run_until_parked();
    chat.read_with(cx, |leaf, _| {
        assert!(
            leaf.workspace.transcript.selection.has_selection(),
            "Select All did not select the visible transcript"
        )
    });
    v.dispatch_action(Copy);
    v.run_until_parked();
    assert!(
        v.read(|cx| cx.read_from_clipboard().unwrap().text().unwrap())
            .contains("Start")
    );
    v.write_to_clipboard(ClipboardItem::new_string("only here".into()));
    v.dispatch_action(Paste);
    v.run_until_parked();
    chat.read_with(cx, |leaf, cx| {
        assert_eq!(leaf.composer_input.read(cx).text(), "only here")
    });
    rig.main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let other = host.chat(root.live.tab_view_ids["a"]);
            assert_eq!(other.read(cx).composer_input.read(cx).text(), "");
            assert!(
                !other
                    .read(cx)
                    .workspace
                    .transcript
                    .selection
                    .has_selection()
            );
        })
        .unwrap();
}

#[gpui::test]
fn paste_cannot_fall_through_to_the_hidden_editor_during_a_reconnect(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-paste-epoch");
    cx.update(crate::bootstrap::install_app_menus);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    rig.main
        .update(cx, |ws, w, cx| w.focus(&ws.focus, cx))
        .unwrap();
    v.run_until_parked();
    v.write_to_clipboard(ClipboardItem::new_string("old paste".into()));
    cx.update_global::<Pcg, _>(|g, _| g.0.sidebar_epoch = Default::default());
    v.dispatch_action(Paste);
    v.run_until_parked();
    rig.main
        .read_with(cx, |root, cx| {
            assert!(
                root.composer_input.read(cx).text().is_empty(),
                "pasted into the unmounted window input"
            );
            assert!(cx.global::<Pcg>().0.tabs.iter().all(|t| t.draft.is_empty()));
        })
        .unwrap();
}

#[gpui::test]
fn stale_front_does_not_accept_window_key_fallbacks(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-input-fallback");
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    rig.main
        .update(cx, |ws, w, cx| w.focus(&ws.focus, cx))
        .unwrap();
    v.run_until_parked();
    v.write_to_clipboard(ClipboardItem::new_string("held shortcut".into()));
    cx.update_global::<Pcg, _>(|g, _| g.0.sidebar_epoch = Default::default());
    let os = v.update(|_, cx| cx.platform_info().os);
    v.dispatch_keystroke(
        rig.main.into(),
        gpui::Keystroke::parse_with_os("secondary-v", os).unwrap(),
    );
    v.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            assert!(
                ws.composer_input.read(cx).text().is_empty(),
                "key fell through to the hidden editor"
            );
            assert!(cx.global::<Pcg>().0.tabs.iter().all(|t| t.draft.is_empty()));
        })
        .unwrap();
}
