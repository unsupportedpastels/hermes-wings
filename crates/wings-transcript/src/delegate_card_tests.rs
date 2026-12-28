use std::rc::Rc;

use gpui::{
    Context, FlexDirection, IntoElement, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, px, size,
};
use wings_i18n::generated::{format_plural, strings};
use wings_protocol::core::subagents::DelegateRowStatus;
use wings_tokens::generated::colors::PORTAL_TEXT_DANGER;
use wings_ui::Theme;

use super::{
    DelegateCardRow, DelegateCardStatus, activity_lines, build_task_row, delegate_open_action,
    progress_text, render_delegate_card_group, render_delegate_cards, task_meta,
};
use crate::model::{ActionHandler, MessageRole, ToolCallItem, TranscriptAction, TranscriptMessage};
use crate::model::{ToolCallStatus, TranscriptState};
use crate::turn_work::summary_label;
use crate::view::render_transcript;
use crate::widgets::format_scroll_to_bottom_label;
use crate::work_runs::work_runs;

fn sample_row(id: &str, status: DelegateCardStatus) -> DelegateCardRow {
    DelegateCardRow {
        id: id.to_owned(),
        goal: format!("Investigate task {id}"),
        model: Some("anthropic/claude-opus-4-6".to_owned()),
        session_id: Some(format!("sess-{id}")),
        status,
        elapsed_secs: status.is_live().then_some(17),
        duration_ms: (!status.is_live()).then_some(12_400),
        activity: Vec::new(),
        refused: false,
    }
}

fn spawn(rows: Vec<DelegateCardRow>) -> ToolCallItem {
    ToolCallItem {
        id: "tc-1".into(),
        tool_call_id: "call_1".into(),
        name: "delegate_task".into(),
        delegate_rows: rows,
        ..Default::default()
    }
}

#[test]
fn tasks_stack_on_the_block_gap_without_a_card() {
    let done = sample_row("b", DelegateCardStatus::Done);
    let tool = spawn(vec![sample_row("a", DelegateCardStatus::Running), done]);
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut group = render_delegate_card_group(&tool, &theme, &handler);
        let style = group.style();
        assert_eq!(style.flex_direction, Some(FlexDirection::Column));
        let gap = Some(px(8.0).into());
        assert_eq!(style.gap.height, gap);
        assert_eq!(style.max_size.width, None);
        let mut task = build_task_row(&tool, &tool.delegate_rows[0], &theme, &handler);
        assert!(task.style().border_color.is_none() && task.style().background.is_none());
        let _ = render_delegate_cards(&tool, &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn a_call_with_several_tasks_says_how_far_they_are() {
    use DelegateCardStatus::{Dispatched, Done, Failed, Interrupted, Queued, Running};
    let line = |all: &[DelegateCardStatus]| {
        let rows: Vec<_> = all.iter().map(|s| sample_row("a", *s)).collect();
        progress_text(&rows)
    };
    assert_eq!(line(&[Running]), None);
    // A failed task is over; a stopped one is counted apart.
    let mixed = [
        Done,
        Failed,
        Done,
        Running,
        Running,
        Queued,
        Dispatched,
        Interrupted,
    ];
    let want = "3 of 8 done \u{b7} 2 running \u{b7} 2 waiting \u{b7} 1 cancelled";
    assert_eq!(line(&mixed).as_deref(), Some(want));
    assert_eq!(line(&[Done, Done]).as_deref(), Some("2 of 2 done"));
}

#[test]
fn a_task_opens_its_session_only_when_it_has_one() {
    let mut row = sample_row("open", DelegateCardStatus::Done);
    for (sid, want) in [
        (Some("sess-open"), Some("sess-open")),
        (Some("  sess-trimmed  "), Some("sess-trimmed")),
        (Some("   "), None),
        (None, None),
    ] {
        row.session_id = sid.map(str::to_owned);
        let want = want.map(|s| TranscriptAction::OpenSession(s.into()));
        assert_eq!(delegate_open_action(&row), want);
    }
}

#[test]
fn every_status_reads_in_desktops_words_and_colors() {
    use DelegateCardStatus as S;
    use DelegateRowStatus as P;
    for theme in [Theme::dark(), Theme::light()] {
        let (quiet, bad) = (
            theme.text_tertiary(),
            theme.token_color("portal-text-danger", PORTAL_TEXT_DANGER),
        );
        for (proto, card, live, label, ink) in [
            (P::Queued, S::Queued, false, "Queued", quiet),
            (P::Running, S::Running, true, "Checking", quiet),
            (
                P::Completed,
                S::Done,
                false,
                "Complete",
                theme.status_success(),
            ),
            (P::Failed, S::Failed, false, "Failed", bad),
            (P::Interrupted, S::Interrupted, false, "Failed", bad),
            (P::Dispatched, S::Dispatched, false, "Dispatched", quiet),
        ] {
            assert_eq!((S::from(proto), P::from(card)), (card, proto));
            assert_eq!((card.is_live(), card.status_label()), (live, label));
            assert_eq!(card.ink(&theme), ink);
        }
    }
}

struct Card(ToolCallItem);

impl Render for Card {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let card = render_delegate_cards(&self.0, &Theme::dark(), |_, _, _| {});
        div().size_full().child(card)
    }
}

#[gpui::test]
fn a_refused_task_shows_its_reason_and_opens_no_child(cx: &mut TestAppContext) {
    let refused = || DelegateCardRow {
        activity: vec!["no route".into()],
        refused: true,
        ..sample_row("r", DelegateCardStatus::Failed)
    };
    assert_eq!(delegate_open_action(&refused()), None);
    assert_eq!(task_meta(&refused()), ("Failed", None));
    let stopped = sample_row("s", DelegateCardStatus::Interrupted);
    let done = || sample_row("d", DelegateCardStatus::Done);
    let line = progress_text(&[done(), refused(), stopped]);
    let want = "2 of 3 done \u{b7} 1 cancelled";
    assert_eq!(line.as_deref(), Some(want));

    let mut drawn = |rows: Vec<DelegateCardRow>| {
        let mut tool = spawn(rows);
        tool.open_tasks = vec!["r".into()];
        let win = cx.open_window(size(px(500.0), px(300.0)), |_, _| Card(tool));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        let height = vcx
            .debug_bounds("transcript-delegate-task")
            .map(|b| b.size.height);
        let mut has = |name| vcx.debug_bounds(name).is_some();
        let shown = (
            has("transcript-delegate-progress"),
            has("transcript-delegate-open"),
        );
        (shown, height.expect("a task"))
    };
    let (shown, folded) = drawn(vec![done()]);
    assert_eq!(shown, (false, true));
    let (shown, open) = drawn(vec![refused()]);
    assert_eq!(shown, (false, false));
    assert!(open > folded, "the reason takes a line of its own");
    assert_eq!(drawn(vec![refused(), refused()]).0, (true, false));
}

#[test]
fn a_finished_tasks_length_moves_under_its_activity() {
    let mut row = sample_row("d", DelegateCardStatus::Done);
    assert_eq!(task_meta(&row), ("Complete", Some("12s".to_owned())));
    row.activity = vec!["Reading files".into(), "  ".into(), " Checking ".into()];
    assert_eq!(activity_lines(&row), ["Reading files", "Checking"]);
    assert_eq!(task_meta(&row), ("Complete", None));
}

#[test]
fn a_task_opens_and_folds_by_its_own_id() {
    let mut state = TranscriptState {
        messages: vec![TranscriptMessage {
            tool_calls: vec![spawn(vec![sample_row("a", DelegateCardStatus::Done)])],
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    };
    let toggle = TranscriptAction::ToggleTask("tc-1".into(), "a".into());
    assert!(state.apply_action(&toggle));
    assert_eq!(state.messages[0].tool_calls[0].open_tasks, ["a"]);
    assert!(state.apply_action(&toggle));
    assert!(state.messages[0].tool_calls[0].open_tasks.is_empty());
}

#[test]
fn a_turn_of_only_tasks_is_summed_up_by_them() {
    let work = |rows| TranscriptMessage {
        id: "a1".into(),
        role: MessageRole::Assistant,
        content: "Done.".into(),
        tool_calls: vec![spawn(rows)],
        ..Default::default()
    };
    let done = || sample_row("a", DelegateCardStatus::Done);
    let failed = sample_row("b", DelegateCardStatus::Failed);
    let label = |m: TranscriptMessage| summary_label(m.tool_calls.iter(), Some(9)).0.to_string();
    assert_eq!(label(work(vec![done()])), "1 task complete");
    assert_eq!(label(work(vec![done(), done()])), "2 tasks complete");
    assert_eq!(label(work(vec![done(), failed])), "1 of 2 tasks complete");
    let msgs = [work(vec![done()])];
    assert_eq!(work_runs(&msgs).len(), 1);
    let mut running = work(vec![done()]);
    running.tool_calls[0].status = ToolCallStatus::Running;
    assert!(work_runs(&[running]).is_empty());
    let state = TranscriptState {
        messages: msgs.to_vec().into(),
        ..Default::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn scroll_to_bottom_label_counts_new_messages() {
    let plain = strings::ASSISTANT_THREAD_SCROLL_TO_BOTTOM;
    assert_eq!(format_scroll_to_bottom_label(None), plain);
    assert_eq!(format_scroll_to_bottom_label(Some(0)), plain);
    for n in [1, 9] {
        let want = format_plural("sidebar.messageCount", n).expect("plural");
        assert_eq!(format_scroll_to_bottom_label(Some(n)).as_ref(), want);
    }
}
