//! The state of one pane whose chat cannot open: its agent has no connection,
//! or its machine is gone. The other panes do not depend on it.
use super::*;
use gpui::StatefulInteractiveElement;
use wings_i18n::generated::strings as s;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::scale::px;

pub(super) fn body(
    view: u64,
    tried: bool,
    theme: &wings_ui::Theme,
    cx: &Context<Ws>,
) -> AnyElement {
    let action = |id: &'static str, label: &'static str, kind| {
        button(id, label, kind, ButtonSize::Md, theme).debug_selector(move || id.into())
    };
    let retry = action(
        "chat-missing-retry",
        s::COMMON_RETRY,
        ButtonVariant::Primary,
    )
    .on_click(cx.listener(move |ws, _, w, cx| retry(ws, view, w, cx)));
    let close = action(
        "chat-missing-close",
        s::COMMON_CLOSE,
        ButtonVariant::Secondary,
    )
    .on_click(cx.listener(move |ws, _, w, cx| {
        let tabs = &ws.live.tab_view_ids;
        if let Some((id, _)) = tabs.iter().find(|(_, v)| **v == view) {
            ws.handle_shell_action(ShellAction::CloseTab(id.clone()), w, cx);
        }
    }));
    let text = if tried {
        "Still no connection to this chat’s agent. Check that its computer is on and that you are signed in, then try again."
    } else {
        "Wings can’t reach this chat’s agent right now. Your other chats keep working."
    };
    div()
        .debug_selector(|| "chat-missing".into())
        .size_full()
        .bg(theme.canvas_fill())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .p(px(20.))
        .child(
            div()
                .text_color(theme.text_primary())
                .font_weight(wings_ui::Theme::weight_medium())
                .child("This chat can’t open"),
        )
        .child(
            div()
                .max_w(px(360.))
                .text_center()
                .text_color(theme.text_secondary())
                .child(text),
        )
        .child(div().flex().gap(px(8.)).child(retry).child(close))
        .into_any_element()
}

fn retry(ws: &mut Ws, view: u64, w: &mut Window, cx: &mut Context<Ws>) {
    cx.update_global::<Pcg, _>(|g, _| g.0.retry_tab_connection(view));
    super::sync(ws, cx);
    let front = ws.front_chat() == Some(view);
    let Some(host) = ws.live.splits.as_mut().and_then(|l| l.host.as_mut()) else {
        return;
    };
    if !host.slots.contains_key(&view) {
        host.tried.insert(view);
    } else if front {
        ws.focus_composer(w, cx);
    }
    cx.notify();
}
