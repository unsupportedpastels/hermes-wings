//! Text with line breaks must not make a one-line row taller.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div,
};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use wings_protocol::core::schedule_pick::ApprovalJob;

use crate::approval_state::ApprovalCardModel;
use crate::chat_cards::{ChangedFile, append_files};
use crate::fork_mark::ForkMark;
use crate::model::{ActionHandler, TranscriptMessage, TranscriptState};

fn act() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

const ONE: &str = "Read the notes";
const BROKEN: &str = "\nRead the notes\r\n\tand write\nthe answer\n";

type Build = Rc<dyn Fn(&str) -> AnyElement>;

struct Stage(Build, &'static str);

impl Render for Stage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let row = div().w(px(300.0)).debug_selector(|| "stage".to_owned());
        div().size_full().child(row.child((self.0)(self.1)))
    }
}

fn height(cx: &mut TestAppContext, build: &Build, text: &'static str, of: &'static str) -> f32 {
    let build = build.clone();
    let window = cx.add_window(|_, _| Stage(build, text));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    design(vcx.debug_bounds(of).expect(of).size.height)
}

#[gpui::test]
fn line_breaks_do_not_make_a_row_taller(cx: &mut TestAppContext) {
    let theme = Theme::dark();
    let rows: Vec<(&str, Build)> = vec![
        (
            "scheduled job",
            Rc::new(move |t: &str| {
                let mut m = ApprovalCardModel::default();
                m.facts.jobs = vec![ApprovalJob {
                    index: 1,
                    name: t.into(),
                    summary: String::new(),
                }];
                crate::approval_jobs::render_jobs(&m, &theme, &act())
                    .expect("jobs")
                    .into_any_element()
            }),
        ),
        (
            "branched from",
            Rc::new(move |t: &str| {
                let fork = ForkMark {
                    parent_id: "a".into(),
                    title: t.into(),
                    above: true,
                };
                let m = TranscriptMessage {
                    fork: Some(fork),
                    ..TranscriptMessage::default()
                };
                crate::fork_mark::around(&m, div(), &theme, &act()).into_any_element()
            }),
        ),
        (
            "background notice",
            Rc::new(move |t: &str| {
                let m = TranscriptMessage {
                    content: t.into(),
                    notice_detail: Some("done".into()),
                    ..TranscriptMessage::default()
                };
                crate::cards::render_system_message(
                    "m",
                    &m,
                    &TranscriptState::default(),
                    &theme,
                    &act(),
                )
                .into_any_element()
            }),
        ),
        (
            "delegated task",
            Rc::new(move |t: &str| {
                let row = crate::delegate_card::DelegateCardRow {
                    goal: t.into(),
                    ..Default::default()
                };
                let tool = crate::model::ToolCallItem::default();
                crate::delegate_card::build_task_row(&tool, &row, &theme, &act()).into_any_element()
            }),
        ),
        (
            "tool progress",
            Rc::new(move |t: &str| {
                crate::tool_item::render_progress_label("a", t, &theme).into_any_element()
            }),
        ),
        (
            "changed file",
            Rc::new(move |t: &str| {
                let file = ChangedFile {
                    path: t.into(),
                    added: 1,
                    removed: 0,
                };
                let m = TranscriptMessage {
                    changed_files: vec![file],
                    ..TranscriptMessage::default()
                };
                append_files(
                    div(),
                    "m",
                    &m,
                    false,
                    &TranscriptState::default(),
                    &theme,
                    &act(),
                )
                .into_any_element()
            }),
        ),
        (
            "image chip",
            Rc::new(move |t: &str| {
                crate::markdown::ext::render_image_chip(
                    "m",
                    t,
                    "https://example.com/a.png",
                    &theme,
                    &act(),
                )
                .into_any_element()
            }),
        ),
    ];
    let mut taller = Vec::new();
    for (name, build) in rows {
        let one = height(cx, &build, ONE, "stage");
        assert!(one > 0.0, "{name}");
        let broken = height(cx, &build, BROKEN, "stage");
        if broken != one {
            taller.push((name, one, broken));
        }
    }
    assert!(taller.is_empty(), "{taller:?}");
}
