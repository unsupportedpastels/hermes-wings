//! A prompt's absolute overlay and a reply's fixed-height footer reserve space even
//! when their whole hover group is clipped. Only defer the first mount: once a slot
//! has entered the clip or its reaction picker is open, lay it out inline in the
//! parent's layout tree so focus/hover state and fractional-DPR snapping stay
//! identical to an un-deferred bar.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, SharedString, Style, Window, relative,
};
use wings_protocol::core::reactions::MessageReactions;
use wings_ui::Theme;
use wings_ui::reveal::{RevealBar, arm_scroll_gate};
use wings_ui::scale::px;

use super::ASSISTANT_ACTION_BAR_HEIGHT_PX;
use crate::model::{ActionHandler, MessageRole, TranscriptMessage};
use crate::prompt_bar::Beside;
use crate::turn_facts::TurnFacts;

#[derive(Default, Clone)]
pub(crate) struct Slot(Rc<Placement>);

#[derive(Default)]
struct Placement {
    bounds: Cell<Option<Bounds<Pixels>>>,
    pending: RefCell<Option<Pending>>,
    element: RefCell<Option<AnyElement>>,
    prompt: Cell<bool>,
}

struct Pending {
    prefix: SharedString,
    id: String,
    content: String,
    timestamp: Option<String>,
    created_at_ms: Option<i64>,
    completed_at_ms: Option<i64>,
    branch_label: Option<String>,
    reactions: MessageReactions,
    facts: TurnFacts,
    role: MessageRole,
    theme: Theme,
    handler: ActionHandler,
    order: Box<dyn FnOnce(RevealBar) -> RevealBar>,
}

impl Pending {
    fn picker_open(&self, window: &Window, cx: &App) -> bool {
        self.reactions.enabled
            && super::reactions::has_open_picker(window, cx)
            && super::reactions::is_open(&format!("{}-react", self.prefix).into(), window, cx)
    }

    fn build(self, prompt: bool) -> AnyElement {
        let msg = TranscriptMessage {
            id: self.id,
            content: self.content,
            timestamp: self.timestamp,
            created_at_ms: self.created_at_ms,
            completed_at_ms: self.completed_at_ms,
            facts: self.facts,
            branch_label: self.branch_label,
            reactions: self.reactions,
            role: self.role,
            ..Default::default()
        };
        if prompt {
            let bar = crate::prompt_bar::render_prompt_actions(
                &self.prefix,
                &msg,
                &self.theme,
                &self.handler,
            );
            Beside::new((self.order)(bar)).into_any_element()
        } else {
            let name = SharedString::new_static(super::ASSISTANT_MSG_GROUP);
            super::render_assistant_hover_actions(
                &self.prefix,
                &msg,
                name,
                &self.theme,
                &self.handler,
            )
            .into_any_element()
        }
    }
}

struct Mounted(bool);

pub(crate) enum SlotLayout {
    Inline(AnyElement),
    Deferred,
}

fn read_mounted_or_open(pending: &Pending, window: &mut Window, cx: &App) -> bool {
    window.with_global_id(pending.prefix.clone().into(), |key, w| {
        w.with_element_state(key, |prev: Option<Mounted>, w| {
            let inline = prev.is_some_and(|m| m.0) || pending.picker_open(w, cx);
            (inline, Mounted(inline))
        })
    })
}

fn mark_mounted(prefix: &SharedString, window: &mut Window) {
    window.with_global_id(prefix.clone().into(), |key, w| {
        w.with_element_state(key, |_: Option<Mounted>, _| ((), Mounted(true)));
    });
}

fn placeholder_style(prompt: bool) -> Style {
    if prompt {
        crate::prompt_bar::beside_style()
    } else {
        let h = px(ASSISTANT_ACTION_BAR_HEIGHT_PX);
        let mut style = Style {
            flex_shrink: 0.0,
            ..Style::default()
        };
        style.size.width = relative(1.0).into();
        style.size.height = h.into();
        style.margin.bottom = (-h).into();
        style
    }
}

impl Slot {
    pub(crate) fn prompt() -> Self {
        let slot = Self::default();
        slot.0.prompt.set(true);
        slot
    }

    // The group is taller than the strip. A pointer over the body can wake it
    // even when the strip itself is clipped. Include prompt padding and overhang.
    pub(crate) fn attach(
        self,
        group: Div,
        prefix: &str,
        msg: &TranscriptMessage,
        theme: &Theme,
        handler: &ActionHandler,
        order: impl Fn(RevealBar) -> RevealBar + 'static,
    ) -> Div {
        // Only the action inputs, not attachments, tool results, or cards. The
        // reply caller already excludes streaming and error rows. Move the data
        // out on layout or prepaint; do not retain another copy alongside the click target.
        self.0.pending.replace(Some(Pending {
            prefix: SharedString::from(prefix.to_owned()),
            id: msg.id.clone(),
            content: msg.content.clone(),
            timestamp: msg.timestamp.clone(),
            created_at_ms: msg.created_at_ms,
            completed_at_ms: msg.completed_at_ms,
            branch_label: msg.branch_label.clone(),
            reactions: msg.reactions.clone(),
            facts: msg.facts,
            role: msg.role,
            theme: *theme,
            handler: handler.clone(),
            order: Box::new(order),
        }));
        group.on_children_prepainted(move |children, window, cx| {
            let Some(pending) = self.0.pending.take() else {
                return;
            };
            let Some(bounds) = self.0.bounds.get() else {
                return;
            };
            let clip = window.content_mask().bounds.dilate(px(32.0));
            let visible = children
                .iter()
                .chain([&bounds])
                .any(|b| b.bottom() >= clip.top() && b.top() <= clip.bottom());
            if !visible {
                #[cfg(test)]
                record(false);
                return;
            }
            #[cfg(test)]
            record(true);
            mark_mounted(&pending.prefix, window);
            // First entering frame with no open picker: the bar starts hidden
            // (paints no pixels) and subsequent frames lay it out inline above.
            let mut element = pending.build(self.0.prompt.get());
            element.prepaint_as_root(
                bounds.origin,
                bounds.size.map(AvailableSpace::Definite),
                window,
                cx,
            );
            self.0.element.replace(Some(element));
        })
    }
}

impl Element for Slot {
    type RequestLayoutState = SlotLayout;
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, SlotLayout) {
        let inline = self
            .0
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| read_mounted_or_open(pending, window, cx));
        if inline && let Some(pending) = self.0.pending.take() {
            #[cfg(test)]
            record(true);
            let mut element = pending.build(self.0.prompt.get());
            let layout_id = element.request_layout(window, cx);
            return (layout_id, SlotLayout::Inline(element));
        }
        (
            window.request_layout(placeholder_style(self.0.prompt.get()), [], cx),
            SlotLayout::Deferred,
        )
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut SlotLayout,
        window: &mut Window,
        cx: &mut App,
    ) {
        match state {
            SlotLayout::Inline(element) => {
                element.prepaint(window, cx);
            }
            SlotLayout::Deferred => {
                self.0.bounds.set(Some(bounds));
            }
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut SlotLayout,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        match state {
            SlotLayout::Inline(element) => element.paint(window, cx),
            SlotLayout::Deferred => {
                if let Some(mut child) = self.0.element.take() {
                    child.paint(window, cx);
                } else {
                    // Keep the per-window scroll gate armed even if every slot in the view was deferred.
                    arm_scroll_gate(window, cx);
                }
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static COUNTS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

#[cfg(test)]
fn record(mounted: bool) {
    COUNTS.with(|c| {
        let (m, d) = c.get();
        c.set(if mounted { (m + 1, d) } else { (m, d + 1) });
    });
}

#[cfg(test)]
#[path = "action_slot_tests.rs"]
mod tests;
