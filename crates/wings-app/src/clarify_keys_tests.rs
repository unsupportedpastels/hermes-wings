//! Mounted GPUI tests for `Cmd/Ctrl+Enter` submission of Clarify question cards
//! (from choice rows and from the inline "Other" / open-ended input).

use gpui::{
    Focusable, KeyDownEvent, Keystroke, TestAppContext, VisualTestContext, WindowHandle, px, size,
};
use wings_protocol::core::ClarifyQuestionItem;
use wings_transcript::model::{ClarifyCardModel, MessageRole, TranscriptAction, TranscriptMessage};

use super::handle_key;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

fn choice_q(qid: &str, multi: bool) -> ClarifyQuestionItem {
    ClarifyQuestionItem {
        qid: qid.into(),
        question: format!("Question {qid}?"),
        choices: vec!["REST".into(), "GraphQL".into()],
        multi_select: multi,
    }
}

fn open_q(qid: &str) -> ClarifyQuestionItem {
    ClarifyQuestionItem {
        qid: qid.into(),
        question: format!("Open {qid}?"),
        choices: Vec::new(),
        multi_select: false,
    }
}

fn open_clarify(
    cx: &mut TestAppContext,
    questions: Vec<ClarifyQuestionItem>,
) -> (Win, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.transcript.messages = vec![TranscriptMessage {
        id: "m1".into(),
        role: MessageRole::Assistant,
        clarify: Some(ClarifyCardModel {
            id: "c1".into(),
            prompt: "Pick".into(),
            questions,
        }),
        ..TranscriptMessage::default()
    }]
    .into();
    let win = cx.open_window(size(px(1200.0), px(800.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
        cx.notify();
    })
    .unwrap();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (win, vcx)
}

fn card_open(win: Win, vcx: &VisualTestContext) -> bool {
    win.read_with(vcx, |ws, _| {
        ws.workspace
            .transcript
            .messages
            .iter()
            .any(|m| m.clarify.is_some())
    })
    .unwrap()
}

fn press(win: Win, vcx: &mut VisualTestContext, spec: &'static str) {
    vcx.dispatch_keystroke(win.into(), Keystroke::parse(spec).unwrap());
    vcx.run_until_parked();
}

fn key_ev(spec: &'static str, is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(spec).unwrap(),
        is_held,
        prefer_character_input: false,
    }
}

#[gpui::test]
fn cmd_or_ctrl_enter_submits_clarify_from_choices(cx: &mut TestAppContext) {
    for chord in ["ctrl-enter", "cmd-enter"] {
        let (win, mut vcx) = open_clarify(cx, vec![choice_q("q1", false)]);
        // Unanswered card: swallowed, does not submit.
        let taken = win
            .update(&mut vcx, |ws, w, cx| {
                handle_key(ws, &key_ev(chord, false), w, cx)
            })
            .unwrap();
        assert!(
            taken,
            "{chord} on unanswered clarify card should be swallowed"
        );
        assert!(card_open(win, &vcx));

        // Stage option 1 ("REST"), reject held/extra-modifier presses, then submit.
        press(win, &mut vcx, "1");
        assert!(card_open(win, &vcx));
        let taken_held = win
            .update(&mut vcx, |ws, w, cx| {
                handle_key(ws, &key_ev(chord, true), w, cx)
            })
            .unwrap();
        assert!(
            taken_held && card_open(win, &vcx),
            "held {chord} must not submit"
        );
        for extra in [
            "ctrl-shift-enter",
            "alt-ctrl-enter",
            "cmd-shift-enter",
            "alt-cmd-enter",
        ] {
            let t = win
                .update(&mut vcx, |ws, w, cx| {
                    handle_key(ws, &key_ev(extra, false), w, cx)
                })
                .unwrap();
            assert!(!t && card_open(win, &vcx), "{extra} must not submit");
        }
        press(win, &mut vcx, chord);
        assert!(!card_open(win, &vcx), "{chord} should submit staged choice");
    }

    // Multi-select: picking '1' then ctrl-enter submits without toggling '1' off.
    let (win, mut vcx) = open_clarify(cx, vec![choice_q("q1", true)]);
    press(win, &mut vcx, "1");
    press(win, &mut vcx, "ctrl-enter");
    assert!(
        !card_open(win, &vcx),
        "ctrl-enter should submit multi-select"
    );

    // 2-question card: 0 answered stays open; answering Q1 enables submit
    // (`answeredCount > 0`, matching Desktop `clarify/pending.tsx:194-195`).
    let (win, mut vcx) = open_clarify(cx, vec![choice_q("q1", false), choice_q("q2", false)]);
    press(win, &mut vcx, "ctrl-enter");
    assert!(card_open(win, &vcx), "0-answered batch must stay open");
    press(win, &mut vcx, "1");
    press(win, &mut vcx, "ctrl-enter");
    assert!(
        !card_open(win, &vcx),
        "ctrl-enter submits when >= 1 question is answered"
    );

    // Negative control: focused main composer keeps ctrl-enter (does not submit clarify).
    let (win, mut vcx) = open_clarify(cx, vec![choice_q("q1", false)]);
    press(win, &mut vcx, "1");
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("hello", cx));
        ws.focus_composer(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let taken = win
        .update(&mut vcx, |ws, w, cx| {
            handle_key(ws, &key_ev("ctrl-enter", false), w, cx)
        })
        .unwrap();
    assert!(!taken && card_open(win, &vcx));
}

#[gpui::test]
fn cmd_or_ctrl_enter_submits_clarify_from_text_field(cx: &mut TestAppContext) {
    for chord in ["ctrl-enter", "cmd-enter"] {
        let (win, mut vcx) = open_clarify(cx, vec![open_q("q1")]);
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                w,
                cx,
            );
            ws.clarify_input
                .update(cx, |i, cx| i.set_text("Custom answer", cx));
            let h = ws.clarify_input.focus_handle(cx);
            w.focus(&h, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        press(win, &mut vcx, chord);
        assert!(
            !card_open(win, &vcx),
            "{chord} from clarify input should submit"
        );
        assert!(
            win.read_with(&vcx, |ws, _| ws.clarify_slot.target.is_none())
                .unwrap()
        );
    }

    // 2-question card: blank Q2 with Q1 unanswered does not submit; non-empty Q2 submits.
    let (win, mut vcx) = open_clarify(cx, vec![choice_q("q1", false), open_q("q2")]);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(
            TranscriptAction::FocusClarifyInput("c1".into(), "q2".into()),
            w,
            cx,
        );
        ws.clarify_input.update(cx, |i, cx| i.set_text("   ", cx));
        let h = ws.clarify_input.focus_handle(cx);
        w.focus(&h, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    press(win, &mut vcx, "ctrl-enter");
    assert!(
        card_open(win, &vcx),
        "blank batch must not submit from input"
    );
    win.update(&mut vcx, |ws, _, cx| {
        ws.clarify_input
            .update(cx, |i, cx| i.set_text("Only Q2", cx));
    })
    .unwrap();
    vcx.run_until_parked();
    press(win, &mut vcx, "ctrl-enter");
    assert!(
        !card_open(win, &vcx),
        "ctrl-enter from Q2 submits when >= 1 question is answered"
    );
}
