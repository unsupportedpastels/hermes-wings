//! A stacked tab is hidden, not closed. Exercise replacement of a complete
//! editor, not just the interaction of two still-mounted panes.
use super::*;
use gpui::{EntityInputHandler, VisualTestContext};
use wings_transcript::model::TranscriptAction;

#[gpui::test]
fn stacking_keeps_an_inline_edit_and_find_without_reusing_the_editor(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-unfinished", vec![window], true);
    let win = rig.main;
    cx.update_global::<Pcg, _>(|g, _| {
        while let Ok(cmd) = rig.wire.try_recv() {
            if let Command::Rpc {
                id, method, params, ..
            } = cmd
                && method == "session.resume"
            {
                let key = params["session_id"].as_str().unwrap();
                let result = json!({"session_id":format!("rt:{key}"),"stored_session_id":key,
                    "messages":[{"row_id":41,"role":"user","content":"Original"}]});
                g.0.event(Event::Result {
                    id,
                    result: Ok(result),
                });
            }
        }
    });
    sync(cx, win);
    let get = |cx: &TestAppContext| {
        win.read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
            .unwrap()
    };
    let chat = get(cx);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(TranscriptAction::EditMessage(id), w, cx);
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            assert!(ws.prompts.shown.is_some());
            ws.prompts
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, " changed", w, cx));
        })
    });
    v.run_until_parked();
    let edited = chat.read_with(cx, |ws, cx| ws.prompts.input.read(cx).text().to_owned());
    assert!(edited.contains("changed"));
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            crate::workspace::find_glue::open_or_refocus(ws, w, cx);
            ws.find
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, "needle", w, cx));
        })
    });
    v.run_until_parked();
    chat.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.transcript.find.query, "needle")
    });
    act(cx, win, Act::SelectTab("c".into()));
    v.run_until_parked();
    get(cx).read_with(cx, |ws, _| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.prompts.shown.is_none());
    });
    act(cx, win, Act::SelectTab("b".into()));
    v.run_until_parked();
    let back = get(cx);
    assert_ne!(back.entity_id(), chat.entity_id());
    back.read_with(cx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), edited);
        assert!(ws.prompts.shown.is_some());
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert_eq!(ws.find.input.read(cx).text(), "needle");
    });
}
