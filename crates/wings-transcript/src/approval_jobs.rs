//! The checkboxes of a card that proposes several scheduled jobs (`ScheduleJobChecklist`,
//! `approval.tsx`).
use gpui::{
    Div, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::{function_signature, strings as s};
use wings_icons::generated::Icon;
use wings_protocol::core::schedule_pick::ApprovalJob;
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;

use crate::approval_card::eid;
use crate::approval_facts_view::ROW_INSET_PX;
use crate::approval_state::{ApprovalCardModel, ApprovalUiAction as Ua};
use crate::model::{ActionHandler, TranscriptAction, on_click_action};

const BOX_PX: f32 = 16.0;

fn tick(on: bool, t: &Theme) -> Div {
    let tile = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(BOX_PX))
        .rounded(px(radius::RADIUS_SM))
        .border_1();
    if on {
        tile.border_color(t.brand())
            .bg(t.brand())
            .child(icon(Icon::Check, 14.0, t.text_on_brand()))
    } else {
        tile.border_color(t.border_strong())
    }
}

fn row(m: &ApprovalCardModel, job: &ApprovalJob, t: &Theme, h: &ActionHandler) -> RevealBar {
    let on = !m.left_out.contains(&job.index);
    let name = if job.name.is_empty() {
        &job.summary
    } else {
        &job.name
    };
    let label = SharedString::from(format!("{}. {name}", job.index));
    let id = eid(&format!("job-{}", job.index), &m.id);
    let group = SharedString::from(id.to_string());
    let selector = format!("approval-job-{}", job.index);
    let face = div()
        .id(id.clone())
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .debug_selector(move || selector)
        .child(tick(on, t))
        .child(div().min_w_0().truncate().child(label.clone()));
    let bar = RevealBar::new(
        (id.clone(), "bar"),
        group,
        div().flex().w_full().min_w_0(),
        t,
    )
    .always_shown();
    if m.waiting {
        return bar.child(face.opacity(t.opacity_disabled()));
    }
    let act = TranscriptAction::ApprovalUi(Ua::ToggleJob(m.id.clone(), job.index));
    let face = face
        .cursor_pointer()
        .on_click(on_click_action(h, act.clone()));
    bar.button(RevealButton::host(id, label, face, on_click_action(h, act)).checkbox(on))
}

/// One checkbox per job and a line with how many are ticked. Nothing for any other card.
pub(crate) fn render_jobs(m: &ApprovalCardModel, t: &Theme, h: &ActionHandler) -> Option<Div> {
    let jobs = &m.facts.jobs;
    if jobs.is_empty() {
        return None;
    }
    let kept = m.kept_jobs();
    let count = match function_signature("assistant.approval.schedule.batchSelected") {
        Some(text) if kept > 0 => {
            let text = text.split_once("=> ").map_or(text, |(_, body)| body);
            text.replace("{kept}", &kept.to_string())
                .replace("{total}", &jobs.len().to_string())
        }
        _ => s::ASSISTANT_APPROVAL_SCHEDULE_BATCH_NONE.to_owned(),
    };
    let rows = jobs.iter().map(|job| row(m, job, t, h));
    Some(
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(4.0))
            .px(px(ROW_INSET_PX))
            .pb(px(6.0))
            .line_height(px(16.0))
            .debug_selector(|| "approval-jobs".to_owned())
            .children(rows)
            .child(
                div()
                    .text_color(t.text_secondary())
                    .when(kept > 0, |el| el.text_color(t.text_tertiary()))
                    .child(count),
            ),
    )
}
