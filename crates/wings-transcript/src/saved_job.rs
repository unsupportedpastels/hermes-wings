//! "Saved “Rent” · Undo" under a reply whose jobs were saved without asking
//! (`CronUndoOnReply`, `tool/cron-undo.tsx`).
use gpui::{Div, ElementId, InteractiveElement, ParentElement, SharedString, Styled, div};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;

use crate::approval_facts_view::fill;
use crate::model::{ActionHandler, TranscriptAction, TranscriptMessage, on_click_action};

/// What is known about a job that can be undone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JobState {
    /// Nobody asked yet whether it still exists.
    #[default]
    Unknown,
    /// It exists, as far as is known.
    Saved,
    Removing,
    /// The user removed it here.
    Removed,
    Failed,
    /// It was removed somewhere else, so there is nothing to undo.
    Gone,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SavedJobItem {
    pub id: String,
    pub name: String,
    pub state: JobState,
}

fn undo(prefix: &str, job: &SavedJobItem, t: &Theme, h: &ActionHandler) -> Div {
    let label = match job.state {
        JobState::Failed => s::ASSISTANT_APPROVAL_SCHEDULE_UNDO_FAILED,
        _ => s::ASSISTANT_APPROVAL_SCHEDULE_UNDO,
    };
    let base = div()
        .flex()
        .items_center()
        .h(px(20.0))
        .px(px(6.0))
        .rounded(px(radius::RADIUS_MD))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(t.text_primary());
    if job.state == JobState::Removing {
        return base.opacity(t.opacity_disabled()).child(label);
    }
    let (fill, id) = (
        t.control_hover(),
        ElementId::Name(format!("{prefix}-undo-{}", job.id).into()),
    );
    let face = base
        .cursor_pointer()
        .hover(move |st| st.bg(fill))
        .debug_selector(|| "cron-undo".to_owned())
        .child(label);
    let name = SharedString::from(format!("{label}: {}", job.name));
    let act = TranscriptAction::UndoJob(job.id.clone());
    let button = RevealButton::new(id.clone(), name, face, on_click_action(h, act));
    let group = SharedString::from(id.to_string());
    div().child(
        RevealBar::new((id, "bar"), group, div().flex(), t)
            .always_shown()
            .button(button),
    )
}

/// The line, or nothing when no job is left to speak of.
pub(crate) fn render_saved_jobs(
    prefix: &str,
    msg: &TranscriptMessage,
    t: &Theme,
    h: &ActionHandler,
) -> Option<Div> {
    let jobs = msg.saved_jobs.iter();
    let mut shown = jobs.filter(|job| job.state != JobState::Gone).peekable();
    shown.peek()?;
    // Whether a job still exists is read once, when its line is first on screen.
    let ask = msg.saved_jobs.iter().any(|j| j.state == JobState::Unknown);
    let (handler, id) = (ActionHandler::clone(h), msg.id.clone());
    let items = shown.map(|job| {
        let item = div().flex().items_center().gap(px(4.0));
        let item = match job.name.trim() {
            "" => item,
            name => item.child(SharedString::from(fill(
                "assistant.approval.schedule.savedJob",
                name,
            ))),
        };
        if job.state == JobState::Removed {
            item.child(s::ASSISTANT_APPROVAL_SCHEDULE_UNDONE)
        } else {
            item.child(undo(prefix, job, t, h))
        }
    });
    let line = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .pt(px(4.0))
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(20.0))
        .text_color(t.text_tertiary())
        .debug_selector(|| "cron-undo-reply".to_owned())
        .children(items);
    if !ask {
        return Some(line);
    }
    Some(line.on_children_prepainted(move |children, window, cx| {
        let view = window.content_mask().bounds;
        if children.iter().any(|b| view.intersects(b)) {
            let (handler, id) = (ActionHandler::clone(&handler), id.clone());
            window.defer(cx, move |window, cx| {
                handler(TranscriptAction::JobsShown(id), window, cx);
            });
        }
    }))
}
