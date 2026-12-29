//! Keep code Copy and Reply on the displayed chat, even while the old frame is interactive.
use std::cell::Cell;

use gpui::{
    App, Context, Div, EntityId, Global, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement,
    Styled, Window, canvas,
};
use wings_transcript::model::TranscriptAction::{self, CopyCode, ReplyTo};

use super::WingsWorkspace;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Owner {
    view: Option<u64>,
    activation: EntityId,
}

// One left pointer. Keep only IDs, never a workspace or a copy of the code.
#[derive(Default)]
struct Press {
    down: Cell<Option<Owner>>,
    cancelled: Cell<Option<Owner>>,
}

impl Global for Press {}

impl Owner {
    pub(super) fn of(ws: &WingsWorkspace) -> Self {
        // Projection can precede the editor handoff. Conversely the editor is
        // replaced even on an A → B → A round trip with no intervening draw.
        Self {
            view: ws
                .live
                .last_timeline_rev
                .map(|r| r.0)
                .or_else(|| crate::workspace::draft_store::displayed_view_id(ws)),
            activation: ws.composer_input.entity_id(),
        }
    }

    pub(super) fn bind(
        self,
        cx: &Context<WingsWorkspace>,
    ) -> impl Fn(TranscriptAction, &mut Window, &mut App) + 'static + use<> {
        let weak = cx.weak_entity();
        move |action, window, cx| {
            let _ = weak.update(cx, |ws, cx| {
                if matches!(
                    action,
                    CopyCode(_) | ReplyTo(_) | TranscriptAction::OpenReview(_)
                ) && (self != Self::of(ws)
                    || cx
                        .try_global::<Press>()
                        .is_some_and(|p| p.cancelled.get() == Some(self)))
                {
                    return;
                }
                ws.handle_transcript_action_in(action, window, cx);
            });
        }
    }

    // A warm reopen can paint the same row ID. GPUI then calls the *new*
    // listener, so compare the two rendered owners during mouse-up capture.
    // Listen on the window because the pinned prompt (`block_mouse_except_scroll`)
    // and deferred menus (`occlude`) clear `hitbox.is_hovered` on the transcript
    // behind them, which would skip `Div::capture_any_mouse_*`.
    // Reject only CopyCode, ReplyTo and OpenReview in this dispatch, never other buttons or later keys.
    pub(super) fn track(self, transcript: Div) -> Div {
        transcript.child(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                        if phase.capture() && event.button == MouseButton::Left {
                            if !cx.has_global::<Press>() {
                                cx.set_global(Press::default());
                            }
                            cx.global::<Press>().down.set(Some(self));
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase.capture()
                            && event.button == MouseButton::Left
                            && let Some(press) = cx.try_global::<Press>()
                            && press.down.take().is_some_and(|start| start != self)
                        {
                            press.cancelled.set(Some(self));
                            cx.defer(|cx| cx.global::<Press>().cancelled.set(None));
                        }
                    });
                },
            )
            .size_0()
            .flex_none(),
        )
    }
}
