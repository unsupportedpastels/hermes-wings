//! Reaction chips and the quick-reaction picker drawn beside the message hover actions.
//!
//! Every row here nets to zero layout height, like the hover bars it sits next to, so
//! adding or removing a reaction never moves the transcript.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, Bounds, Div, ElementId, Entity, FocusHandle, Global, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, RenderOnce, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, WindowId, div, point,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::reactions::{MessageReactions, QUICK_REACTIONS};
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::menu::{deferred_attached_menu, menu_surface};
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::{Theme, z_order};

use super::{ACTION_BAR_GAP_PX, ASSISTANT_ACTION_BAR_HEIGHT_PX, build_assistant_action_button};
use crate::model::{ActionHandler, TranscriptAction, TranscriptMessage, on_click_action};
use crate::selection::TranscriptSelection;

const PICKER_GAP_PX: f32 = 2.0;
const PICKER_OFFSET_Y_PX: f32 = -4.0;
/// Room right of the chips under a prompt (`pr-1.5`).
const USER_CHIPS_PAD_PX: f32 = 6.0;

/// Reaction state of `msg`.
fn message_reactions(msg: &TranscriptMessage) -> &MessageReactions {
    &msg.reactions
}

/// The action that toggles `emoji` on `message_id`.
fn react_action(message_id: &str, emoji: &str) -> Option<TranscriptAction> {
    Some(TranscriptAction::React {
        message_id: message_id.to_owned(),
        emoji: emoji.to_owned(),
    })
}

#[derive(Default)]
struct OpenPickers(HashSet<(WindowId, SharedString)>);

impl Global for OpenPickers {}

/// Returns `true` while the reaction picker with `id` is open in `window`.
pub(super) fn is_open(id: &SharedString, window: &Window, cx: &App) -> bool {
    let key = (window.window_handle().window_id(), id.clone());
    cx.try_global::<OpenPickers>()
        .is_some_and(|pickers| pickers.0.contains(&key))
}

/// Returns `true` while any reaction picker is open in `window`.
pub fn has_open_picker(window: &Window, cx: &App) -> bool {
    let win = window.window_handle().window_id();
    cx.try_global::<OpenPickers>()
        .is_some_and(|pickers| pickers.0.iter().any(|(w, _)| *w == win))
}

/// Opens or closes the reaction picker identified by `id` in `window`.
pub fn set_picker_open(id: &str, open: bool, window: &mut Window, cx: &mut App) {
    mark_open(&SharedString::from(id.to_owned()), open, window, cx);
    window.refresh();
}

/// Closes every open reaction picker in `window`, returning `true` if any closed.
pub fn dismiss_all(window: &mut Window, cx: &mut App) -> bool {
    let win = window.window_handle().window_id();
    let removed = cx
        .try_global::<OpenPickers>()
        .is_some_and(|p| p.0.iter().any(|(w, _)| *w == win));
    if !removed {
        return false;
    }
    cx.default_global::<OpenPickers>()
        .0
        .retain(|(w, _)| *w != win);
    window.refresh();
    true
}

fn mark_open(id: &SharedString, open: bool, window: &Window, cx: &mut App) {
    let key = (window.window_handle().window_id(), id.clone());
    let pickers = &mut cx.default_global::<OpenPickers>().0;
    if open {
        pickers.insert(key);
    } else {
        pickers.remove(&key);
    }
}

fn toggle_or_queue(id: &SharedString, toggle: &Toggle, window: &mut Window, cx: &mut App) {
    if let Some(toggle) = toggle.borrow().clone() {
        toggle(TranscriptAction::ClearHover, window, cx);
        return;
    }
    let next = !is_open(id, window, cx);
    mark_open(id, next, window, cx);
    window.refresh();
}

struct PickerUi {
    open: bool,
    trigger: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

fn set_open(
    id: &SharedString,
    state: &Entity<PickerUi>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) {
    mark_open(id, open, window, cx);
    let focused = window.focused(cx);
    let target = state.update(cx, |s, cx| {
        if s.open == open {
            return None;
        }
        s.open = open;
        cx.notify();
        if open {
            s.previous_focus = focused;
            return Some(s.focus.clone());
        }
        // Restore focus only when it is still ours to give back.
        let previous = s.previous_focus.take();
        previous.filter(|_| s.focus.contains_focused(window, cx))
    });
    if let Some(handle) = target {
        window.focus(&handle, cx);
    }
}

/// One quick reaction: its emoji, whether it is the user's current pick, and its action.
type Pick = (&'static str, bool, TranscriptAction);

fn picks(
    reactions: &MessageReactions,
    act: impl Fn(&str) -> Option<TranscriptAction>,
) -> Vec<Pick> {
    if !reactions.enabled {
        return Vec::new();
    }
    let mine = reactions.chips.iter().find(|c| c.mine);
    let pick = |e: &&'static str| Some((*e, mine.is_some_and(|c| c.emoji == *e), act(e)?));
    QUICK_REACTIONS.iter().filter_map(pick).collect()
}

/// The "React" button and the quick-reaction picker it opens.
#[derive(IntoElement)]
pub(super) struct ReactButton {
    id: SharedString,
    picks: Vec<Pick>,
    theme: Theme,
    handler: ActionHandler,
    /// Filled on render, so the keyboard can open the picker whose state lives in there.
    toggle: Rc<RefCell<Option<ActionHandler>>>,
}

impl ReactButton {
    pub(super) fn id(&self) -> &SharedString {
        &self.id
    }

    pub(super) fn into_reveal_button(self) -> RevealButton {
        let (id, toggle) = (self.id.clone(), Rc::clone(&self.toggle));
        let click_id = id.clone();
        RevealButton::lazy_host(
            id,
            strings::ASSISTANT_THREAD_REACT,
            move || self,
            move |_, w, cx| toggle_or_queue(&click_id, &toggle, w, cx),
        )
        .tooltip(strings::ASSISTANT_THREAD_REACT)
    }
}

impl RenderOnce for ReactButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ElementId::Name(SharedString::from(format!("{}-state", self.id)));
        let wanted = is_open(&self.id, window, cx);
        let state = window.use_keyed_state(key, cx, |_, cx| PickerUi {
            open: false,
            trigger: Rc::default(),
            focus: cx.focus_handle(),
            previous_focus: None,
        });
        if wanted && !state.read(cx).open {
            let focused = window.focused(cx);
            let focus = state.update(cx, |s, _| {
                s.open = true;
                s.previous_focus = focused;
                s.focus.clone()
            });
            window.defer(cx, move |w, cx| w.focus(&focus, cx));
        } else if !wanted && state.read(cx).open {
            state.update(cx, |s, _| {
                s.open = false;
                s.previous_focus = None;
            });
        }
        let (open, trigger, focus) = {
            let s = state.read(cx);
            (s.open, s.trigger.clone(), s.focus.clone())
        };
        let (toggle, toggle_id) = (state.clone(), self.id.clone());
        let on_toggle: ActionHandler = Rc::new(move |_, window, cx| {
            let open = toggle.read(cx).open;
            set_open(&toggle_id, &toggle, !open, window, cx);
        });
        *self.toggle.borrow_mut() = Some(Rc::clone(&on_toggle));
        let button = build_assistant_action_button(
            ElementId::Name(self.id.clone()),
            Icon::Smile,
            strings::ASSISTANT_THREAD_REACT,
            TranscriptAction::ClearHover,
            &self.theme,
            &on_toggle,
        );
        let record = trigger.clone();
        let wake = open && trigger.get().is_none();
        let view = window.current_view();
        let host = div()
            .flex_none()
            .on_children_prepainted(move |b, window, cx| {
                let next = b.first().copied();
                record.set(next);
                if wake && next.is_some() {
                    window.defer(cx, move |_, cx| cx.notify(view));
                }
            })
            .child(button);
        let Some(bounds) = trigger.get().filter(|_| open) else {
            return host;
        };
        let (escape, outside, done) = (state.clone(), state.clone(), state);
        let (esc_id, out_id, done_id) = (self.id.clone(), self.id.clone(), self.id.clone());
        let forward = self.handler;
        let on_pick: ActionHandler = Rc::new(move |action, window, cx| {
            set_open(&done_id, &done, false, window, cx);
            forward(action, window, cx);
        });
        let surface = build_picker_surface(&self.id, self.picks, &self.theme, &on_pick)
            .track_focus(&focus)
            .on_key_down(move |event, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    set_open(&esc_id, &escape, false, window, cx);
                }
            })
            .on_mouse_down_out(move |event, window, cx| {
                // A press on the button is its own click's to toggle.
                if !bounds.contains(&event.position) {
                    set_open(&out_id, &outside, false, window, cx);
                }
            });
        host.child(deferred_attached_menu(
            bounds,
            Anchor::TopRight,
            Anchor::BottomRight,
            Some(point(px(0.0), px(PICKER_OFFSET_Y_PX))),
            surface,
            z_order::POPOVER,
        ))
    }
}

fn build_picker_surface(id: &str, picks: Vec<Pick>, theme: &Theme, handler: &ActionHandler) -> Div {
    let (hover, ring) = (theme.control_hover(), theme.focus_ring());
    let options = picks.into_iter().map(|(emoji, selected, action)| {
        let option = emoji_button(format!("{id}-{emoji}"), emoji, action, handler)
            .flex()
            .items_center()
            .justify_center()
            .size(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
            .rounded(px(radius::RADIUS_MD))
            .hover(move |s| s.bg(hover))
            .tab_index(0)
            .role(Role::Button)
            .aria_label(emoji)
            .border(px(spacing::PORTAL_FOCUS_RING_WIDTH))
            .border_color(theme.transparent())
            .focus_visible(move |s| s.border_color(ring));
        if selected { option.bg(hover) } else { option }
    });
    menu_surface(theme)
        .flex_row()
        .gap(px(PICKER_GAP_PX))
        .debug_selector(|| "aui_msg-reaction-picker".to_owned())
        .children(options)
}

fn emoji_button(
    id: String,
    emoji: &str,
    action: TranscriptAction,
    handler: &ActionHandler,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click_action(handler, action))
        .child(SharedString::from(emoji.to_owned()))
}

fn build_button(
    prefix: &str,
    reactions: &MessageReactions,
    act: impl Fn(&str) -> Option<TranscriptAction>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<ReactButton> {
    let picks = picks(reactions, act);
    (!picks.is_empty()).then(|| ReactButton {
        id: SharedString::from(format!("{prefix}-react")),
        picks,
        theme: *theme,
        handler: Rc::clone(handler),
        toggle: Rc::default(),
    })
}

/// Flat emoji chips. The user's own chip retracts on click; the agent's is display-only.
fn build_chips(
    prefix: &str,
    reactions: &MessageReactions,
    act: impl Fn(&str) -> Option<TranscriptAction>,
    handler: &ActionHandler,
) -> Option<Div> {
    if reactions.chips.is_empty() {
        return None;
    }
    let chips = reactions.chips.iter().map(|chip| {
        match act(&chip.emoji).filter(|_| chip.mine && reactions.enabled) {
            Some(action) => {
                let id = format!("{prefix}-reaction-mine");
                emoji_button(id, &chip.emoji, action, handler).into_any_element()
            }
            None => div()
                .flex_none()
                .child(SharedString::from(chip.emoji.clone()))
                .into_any_element(),
        }
    });
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(ACTION_BAR_GAP_PX))
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .debug_selector(|| "aui_msg-reactions".to_owned())
            .children(chips),
    )
}

/// The React button for an assistant message's hover bar.
pub(super) fn assistant_react_button(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<ReactButton> {
    let act = |emoji: &str| react_action(&msg.id, emoji);
    build_button(prefix, message_reactions(msg), act, theme, handler)
}

/// Always-visible chips at the start of an assistant message's hover-bar line.
pub(super) fn assistant_reaction_chips(
    prefix: &str,
    msg: &TranscriptMessage,
    handler: &ActionHandler,
) -> Option<Div> {
    let act = |emoji: &str| react_action(&msg.id, emoji);
    Some(
        build_chips(prefix, message_reactions(msg), act, handler)?
            .h(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
            .mb(px(-ASSISTANT_ACTION_BAR_HEIGHT_PX)),
    )
}

/// Adds chips and a hover-revealed React button under a user message.
pub(crate) fn wrap_user_reactions(
    prefix: &str,
    msg: &TranscriptMessage,
    row: Div,
    selection: &TranscriptSelection,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let act = |emoji: &str| react_action(&msg.id, emoji);
    let selection = selection.clone();
    // A right-click on the prompt opens the picker (`user-message.tsx:785`).
    let react_id = SharedString::from(format!("{prefix}-react"));
    let row = |toggle: Option<Toggle>| match toggle {
        Some(toggle) => row.on_mouse_down(MouseButton::Right, move |_, window, cx| {
            if !selection.has_selection() {
                cx.stop_propagation();
                toggle_or_queue(&react_id, &toggle, window, cx);
            }
        }),
        None => row,
    };
    wrap_user_strip(prefix, message_reactions(msg), act, row, theme, handler)
}

type Toggle = Rc<RefCell<Option<ActionHandler>>>;

fn wrap_user_strip(
    prefix: &str,
    reactions: &MessageReactions,
    act: impl Fn(&str) -> Option<TranscriptAction> + Copy,
    row: impl FnOnce(Option<Toggle>) -> Div,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let chips = build_chips(prefix, reactions, act, handler);
    let button = build_button(prefix, reactions, act, theme, handler);
    if chips.is_none() && button.is_none() {
        return row(None);
    }
    let group = SharedString::new_static("transcript-user-reactions");
    let row = row(button.as_ref().map(|b| Rc::clone(&b.toggle)));
    let button = button.map(|b| {
        let id = SharedString::from(format!("{prefix}-react-bar"));
        let react_id = b.id().clone();
        let slot = div()
            .flex_none()
            .w(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
            .h(px(ASSISTANT_ACTION_BAR_HEIGHT_PX));
        RevealBar::new(id, group.clone(), slot, theme)
            .skip_when_hidden()
            .open_if(move |window, cx| is_open(&react_id, window, cx))
            .button(b.into_reveal_button())
    });
    // Rise over the row's bottom clearance, right under the bubble.
    let clearance = spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE;
    let strip = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(ACTION_BAR_GAP_PX))
        .w_full()
        .min_w_0()
        .h(px(ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .mt(px(-clearance))
        .mb(px(clearance - ASSISTANT_ACTION_BAR_HEIGHT_PX))
        .pr(px(USER_CHIPS_PAD_PX))
        .children(chips)
        .children(button);
    div()
        .group(group)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .child(row)
        .child(strip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::core::reactions::ReactionChip;

    fn chip(emoji: &str, mine: bool) -> ReactionChip {
        ReactionChip {
            emoji: emoji.into(),
            mine,
        }
    }

    fn act(emoji: &str) -> Option<TranscriptAction> {
        Some(TranscriptAction::PickStarter(emoji.to_owned()))
    }

    fn handler() -> ActionHandler {
        Rc::new(|_, _, _| {})
    }

    #[test]
    fn picker_offers_quick_reactions_only_when_enabled() {
        let (theme, h) = (Theme::dark(), handler());
        let mut reactions = MessageReactions {
            enabled: false,
            chips: vec![chip("👎", false), chip("👍", true)],
        };
        assert!(build_button("m", &reactions, act, &theme, &h).is_none());
        reactions.enabled = true;
        assert!(build_button("m", &reactions, |_| None, &theme, &h).is_none());
        let button = build_button("m", &reactions, act, &theme, &h).unwrap();
        assert_eq!(button.id.as_ref(), "m-react");
        let emoji: Vec<_> = button.picks.iter().map(|p| p.0).collect();
        assert_eq!(emoji, QUICK_REACTIONS);
        let selected: Vec<_> = button.picks.iter().filter(|p| p.1).map(|p| p.0).collect();
        assert_eq!(selected, ["👍"]);
        let before = Rc::strong_count(&h);
        let surface = build_picker_surface("m-react", button.picks, &theme, &h);
        assert_eq!(Rc::strong_count(&h), before + QUICK_REACTIONS.len());
        drop(surface);
    }

    #[test]
    fn only_the_users_own_chip_is_clickable() {
        let h = handler();
        let mut reactions = MessageReactions::default();
        assert!(build_chips("m", &reactions, act, &h).is_none());
        reactions.chips = vec![chip("👍", true), chip("😂", false)];
        let off = build_chips("m", &reactions, act, &h).unwrap();
        assert_eq!(Rc::strong_count(&h), 1);
        reactions.enabled = true;
        let on = build_chips("m", &reactions, act, &h).unwrap();
        assert_eq!(Rc::strong_count(&h), 2);
        drop((off, on));
    }

    #[test]
    fn strips_net_to_zero_height_and_plain_messages_are_untouched() {
        let (theme, h) = (Theme::light(), handler());
        let msg = TranscriptMessage {
            id: "a1".into(),
            content: "Hi".into(),
            ..TranscriptMessage::default()
        };
        assert!(assistant_react_button("m", &msg, &theme, &h).is_none());
        assert!(assistant_reaction_chips("m", &msg, &h).is_none());
        let mut row = wrap_user_reactions(
            "m",
            &msg,
            div().h(px(7.0)),
            &TranscriptSelection::default(),
            &theme,
            &h,
        );
        assert_eq!(row.style().size.height, Some(px(7.0).into()));

        let reactions = MessageReactions {
            enabled: true,
            chips: vec![chip("👍", true)],
        };
        let mut wrapped = wrap_user_strip("m", &reactions, act, |_| div().h(px(7.0)), &theme, &h);
        assert_eq!(wrapped.style().size.height, None);
        // One retract chip plus the button's own handler clone.
        assert_eq!(Rc::strong_count(&h), 3);
    }

    #[gpui::test]
    fn deferred_reaction_picker_opens_on_right_click_and_keeps_bar_built(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Context, Modifiers, Render};

        struct Host {
            handler: ActionHandler,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let reactions = MessageReactions {
                    enabled: true,
                    chips: vec![],
                };
                let row = div()
                    .w(px(200.0))
                    .h(px(40.0))
                    .debug_selector(|| "prompt-body".to_owned());
                let msg = TranscriptMessage {
                    id: "u1".into(),
                    reactions,
                    ..TranscriptMessage::default()
                };
                div().size_full().child(wrap_user_reactions(
                    "u1",
                    &msg,
                    row,
                    &TranscriptSelection::default(),
                    &Theme::dark(),
                    &self.handler,
                ))
            }
        }

        let (view, vcx) = cx.add_window_view(|_, _| Host { handler: handler() });
        vcx.run_until_parked();
        vcx.simulate_mouse_move(point(px(2.0), px(300.0)), None, Modifiers::none());
        vcx.run_until_parked();
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        let before = wings_ui::work::so_far().bars_built;
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(wings_ui::work::so_far().bars_built - before, 0);
        assert!(vcx.debug_bounds("aui_msg-reaction-picker").is_none());

        // Right-clicking the prompt opens the picker even while the bar was never rendered.
        let body = vcx
            .debug_bounds("prompt-body")
            .expect("prompt body")
            .center();
        vcx.simulate_mouse_down(body, MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("aui_msg-reaction-picker").is_some(),
            "right-click opens picker on deferred bar"
        );
        // Moving the pointer away keeps the bar built while the picker is open.
        vcx.simulate_mouse_move(point(px(2.0), px(300.0)), None, Modifiers::none());
        vcx.run_until_parked();
        let before = wings_ui::work::so_far().bars_built;
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(wings_ui::work::so_far().bars_built - before, 1);

        // Pressing Escape closes the picker and lets the bar return to deferred.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("aui_msg-reaction-picker").is_none());
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        let before = wings_ui::work::so_far().bars_built;
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(wings_ui::work::so_far().bars_built - before, 0);
    }
}
