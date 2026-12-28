//! The Quick Entry window (`src/app/quick-entry/quick-entry-app.tsx`): one line, where it goes,
//! and what went wrong.

use gpui::{
    App, AppContext, Bounds, Context, Div, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point,
    prelude::FluentBuilder, size,
};
use wings_composer::input::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as S;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::{Kept, Target, deliver, is_connected, keep, recent_chats};

const WIDTH: f32 = 616.0 + 2.0 * MARGIN;
const HEIGHT: f32 = 144.0 + 2.0 * MARGIN;
const TOP_FRACTION: f32 = 0.22;
/// Room for the shadow around the card. Windows draws a shadow of its own around the window, and
/// any room would show as a gray frame, so the card is the window there.
const MARGIN: f32 = if cfg!(windows) { 0.0 } else { 12.0 };
const CHIP_MAX_WIDTH: f32 = 180.0;

pub(crate) struct QuickEntryView {
    pub(super) input: Entity<ComposerInput>,
    pub(super) target: Target,
    pub(super) error: Option<&'static str>,
    /// The last text, while it may already have arrived.
    pub(super) unsure: Option<Kept>,
    pub(super) sending: bool,
    chats: Vec<(String, String)>,
    connected: bool,
    _subs: [Subscription; 2],
}

/// Opens the window near the top of the screen, holding text that did not go through before.
pub(super) fn open(
    kept: Option<Kept>,
    cx: &mut App,
) -> Task<gpui::Result<WindowHandle<QuickEntryView>>> {
    let area = cx.primary_display().map(|d| d.visible_bounds());
    let bounds = area.map(|a| {
        let x = a.origin.x + (a.size.width - px(WIDTH)) / 2.0;
        let y = a.origin.y + a.size.height * TOP_FRACTION;
        WindowBounds::Windowed(Bounds::new(point(x, y), size(px(WIDTH), px(HEIGHT))))
    });
    let options = WindowOptions {
        window_bounds: bounds,
        titlebar: None,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: if cfg!(windows) {
            WindowBackgroundAppearance::Opaque
        } else {
            WindowBackgroundAppearance::Transparent
        },
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| QuickEntryView::new(kept, window, cx));
        let input = view.read(cx).input.clone();
        window.focus(&gpui::Focusable::focus_handle(input.read(cx), cx), cx);
        window.activate_window();
        wings_webview::native_window::round_corners(window);
        view
    })
}

impl QuickEntryView {
    pub(super) fn new(kept: Option<Kept>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let connected = is_connected(cx);
        let placeholder = if connected {
            S::SETTINGS_QUICK_ENTRY_ASK
        } else {
            S::SETTINGS_QUICK_ENTRY_DISCONNECTED
        };
        let error = kept.as_ref().map(|k| k.error).filter(|e| !e.is_empty());
        let text = kept.as_ref().map(|k| k.text.clone());
        let input = cx.new(|cx| {
            let mut input = ComposerInput::new(placeholder, true, cx);
            input.set_text(text.unwrap_or_default(), cx);
            input
        });
        let on_key = cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
            ComposerInputEvent::Submit(text) | ComposerInputEvent::Queue(text) => {
                view.submit(text, window, cx);
            }
            ComposerInputEvent::Escape => window.remove_window(),
            _ => {}
        });
        // Like Escape: leaving the window closes it. Text on its way is still sent.
        let on_leave = cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        });
        Self {
            input,
            target: Target::Current,
            error,
            unsure: kept.filter(|k| k.chat.is_some()),
            sending: false,
            chats: recent_chats(cx),
            connected,
            _subs: [on_key, on_leave],
        }
    }

    /// What is written and not on its way, with the chat that may already have it.
    pub(super) fn draft(&self, cx: &App) -> Option<Kept> {
        let text = self.input.read(cx).text().to_owned();
        let unsure = self.unsure.as_ref().filter(|k| k.text == text);
        let chat = unsure.and_then(|k| k.chat);
        let kept = Kept {
            error: self.error.unwrap_or_default(),
            text,
            chat,
        };
        Some(kept).filter(|kept| !self.sending && !kept.text.trim().is_empty())
    }

    pub(super) fn submit(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim().to_owned();
        self.connected = is_connected(cx);
        cx.notify();
        if text.is_empty() || !self.connected || self.sending {
            return;
        }
        (self.sending, self.error) = (true, None);
        let Some(this) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let again = self.unsure.take().filter(|k| k.text == text);
        let again = again.and_then(|k| k.chat);
        deliver(self.target.clone(), again, text, cx, move |kept, cx| {
            let shown = this.update(cx, |view, window, cx| {
                let Some(kept) = kept.clone() else {
                    return window.remove_window();
                };
                (view.sending, view.error) = (false, Some(kept.error));
                view.input
                    .update(cx, |input, cx| input.set_text(&*kept.text, cx));
                view.unsure = Some(kept).filter(|k| k.chat.is_some());
                cx.notify();
            });
            if let (Some(kept), Err(_)) = (kept, shown) {
                keep(kept, cx);
            }
        });
    }

    fn chip(
        &self,
        n: usize,
        label: &str,
        target: Target,
        t: &Theme,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (on, hover) = (self.target == target, t.floating_hover());
        let chip = div()
            .id(n)
            .px(px(8.0))
            .py(px(2.0))
            .max_w(px(CHIP_MAX_WIDTH));
        chip.rounded(px(radius::PORTAL_RADIUS_CARD))
            .text_color(if on {
                t.text_primary()
            } else {
                t.text_tertiary()
            })
            .when(on, |el| el.bg(t.control()))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .truncate()
            .child(SharedString::from(label.to_owned()))
            .on_click(cx.listener(move |view, _, _, cx| {
                if !view.sending {
                    (view.target, view.unsure) = (target.clone(), None);
                    cx.notify();
                }
            }))
    }
}

impl Render for QuickEntryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        wings_ui::menu_nav::begin_frame(window, cx);
        let theme = *cx.global::<Theme>();
        let t = &theme;
        let label = div().flex_none().text_color(t.text_quaternary());
        let mut targets = div().flex().flex_wrap().items_center().gap(px(4.0));
        targets = targets.text_size(px(font_size::PORTAL_TYPE_META_SIZE));
        targets = targets
            .child(label.child(S::SETTINGS_QUICK_ENTRY_SEND_TO))
            .child(self.chip(
                0,
                S::SETTINGS_QUICK_ENTRY_CURRENT_CHAT,
                Target::Current,
                t,
                cx,
            ))
            .child(self.chip(1, S::SETTINGS_QUICK_ENTRY_NEW_SESSION, Target::New, t, cx));
        for (n, (id, title)) in self.chats.iter().enumerate() {
            targets = targets.child(self.chip(n + 2, title, Target::Chat(id.clone()), t, cx));
        }
        let card = div()
            .size_full()
            .px(px(14.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .overflow_hidden()
            .rounded(px(radius::PORTAL_RADIUS_CARD))
            .border_1()
            .border_color(t.border_floating())
            .bg(t.elevated())
            .text_color(t.text_primary())
            .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
            .when(self.sending, |el| el.opacity(t.opacity_disabled()))
            .child(self.input.clone())
            .child(targets)
            .children(self.error.map(|error| {
                let line = div().text_size(px(font_size::PORTAL_TYPE_META_SIZE));
                line.text_color(t.text_danger()).child(error)
            }));
        let around = div()
            .size_full()
            .p(px(MARGIN))
            .font_family(wings_ui::faces::body())
            .capture_key_down(|event, window, cx| {
                if wings_ui::field_menu::handle_key(event, window, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                    window.refresh();
                }
            });
        around
            .child(card)
            .children(wings_ui::field_menu::render(t, window, cx))
    }
}
