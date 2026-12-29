//! Dropping files or a chat anywhere on the chat area (`chat-drop-overlay.tsx`).

use gpui::{
    AnyElement, Context, Div, ExternalPaths, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, Window, div, prelude::FluentBuilder,
};
use wings_composer::model::ComposerAction;
use wings_composer::session_titles;
use wings_i18n::generated::strings;
use wings_shell::tab_drag;
use wings_sidebar::model::session_drag::ScopedSessionDrag;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::window_tabs::splits::entry::{SplitChats, sidebar};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_glue::has_active_room;

const STAGE: &str = "chat-drop-stage";
const SHEET_INSET_PX: f32 = 8.0;

/// The reference a dropped chat becomes (`inline-refs.ts:36`).
fn session_ref(id: &str, profile: &str) -> Option<String> {
    let id = id.trim();
    let clean = |s: &str| !s.contains(|c: char| c.is_whitespace() || c.is_control());
    (!id.is_empty() && clean(id) && clean(profile)).then(|| format!("@session:{profile}/{id}"))
}

/// Puts a link to a chat into the message.
pub(crate) fn link(
    ws: &mut WingsWorkspace,
    id: &str,
    agent: &str,
    title: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(text) = session_ref(id, agent) {
        session_titles::remember(&text, title);
        ws.insert_reference(&text, window, cx);
    }
}

/// Drag-over overlay for external files over a named `.group(stage)` container.
pub(crate) fn files_sheet(stage: &'static str, theme: &Theme) -> Div {
    sheet_for(stage, true, false, theme)
}

/// Names what a drop will do. It takes no pointer events, so the drop lands on the stage.
fn sheet(files: bool, tab: bool, theme: &Theme) -> Div {
    sheet_for(STAGE, files, tab, theme)
}

fn sheet_for(stage: &'static str, files: bool, tab: bool, theme: &Theme) -> Div {
    let (id, label) = if files {
        ("chat-drop-files", strings::COMPOSER_DROP_FILES)
    } else {
        ("chat-drop-session", strings::COMPOSER_DROP_SESSION)
    };
    let sheet = div()
        .debug_selector(move || id.to_owned())
        .absolute() // wings:allow-absolute: drag feedback over the chat, gone when the drag ends
        .inset(px(SHEET_INSET_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_2()
        .border_dashed()
        .border_color(theme.focus_ring().opacity(0.55))
        .bg(theme.canvas().opacity(0.8))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .when(!tab, |el| el.invisible())
        .child(label.to_uppercase());
    let group = SharedString::from(stage);
    if files {
        sheet.group_drag_over::<ExternalPaths>(group, |s| s.visible())
    } else {
        sheet.group_drag_over::<ScopedSessionDrag>(group, |s| s.visible())
    }
}

/// Looks up the titles of the chats a draft links to: a restored draft has only their ids, and a
/// chat can be renamed.
fn learn_titles(ws: &WingsWorkspace) {
    for reference in session_titles::references(&ws.workspace.composer.text) {
        if let Some((_, id)) = reference.rsplit_once('/') {
            session_titles::remember(reference, &ws.session_title_for(id));
        }
    }
}

/// Makes the whole chat area accept files and chats. Rooms have their own attachments.
pub(crate) fn attach(
    ws: &WingsWorkspace,
    center: AnyElement,
    theme: &Theme,
    window: &Window,
    cx: &Context<WingsWorkspace>,
) -> AnyElement {
    learn_titles(ws);
    let edge = ws
        .front_chat()
        .and_then(|view| tab_drag::preview(window.window_handle().window_id(), view, cx));
    let split = cx.has_global::<SplitChats>() && ws.is_live_mode();
    let side = split.then(|| sidebar::preview(cx)).flatten();
    let edge = edge.or(side);
    if has_active_room(ws) || (ws.workspace.composer.send_disabled && edge.is_none() && !split) {
        return center;
    }
    let over = tab_drag::over_chat(window.window_handle().window_id(), cx);
    div()
        .relative()
        .size_full()
        .group(STAGE)
        .debug_selector(|| STAGE.to_owned())
        .when(split, |stage| {
            stage.on_drag_move::<ScopedSessionDrag>(cx.listener(sidebar::moving))
        })
        .on_drop(cx.listener(|ws, paths: &ExternalPaths, _, cx| {
            if has_active_room(ws) || ws.workspace.composer.send_disabled {
                return;
            }
            let files = paths.paths().to_vec();
            if !files.is_empty() {
                ws.handle_composer_action(ComposerAction::DropFiles(files), cx);
            }
        }))
        .on_drop(cx.listener(|ws, drag: &ScopedSessionDrag, window, cx| {
            if sidebar::dropped(ws, drag, window, cx) || ws.workspace.composer.send_disabled {
                return;
            }
            let agent = drag.profile.as_deref().unwrap_or("default");
            link(
                ws,
                &drag.payload.session_id,
                agent,
                &drag.payload.label,
                window,
                cx,
            );
        }))
        .child(center)
        .child(
            div()
                .absolute() // wings:allow-absolute: measures the chat for a dragged tab
                .inset_0()
                .child(match edge {
                    Some(edge) => {
                        wings_shell::drop_sheet::render_drop_sheet(edge, theme).into_any_element()
                    }
                    None => tab_drag::chat_target().into_any_element(),
                }),
        )
        .child(sheet(true, false, theme))
        .when(side.is_none(), |stage| {
            stage.child(sheet(false, over, theme))
        })
        .into_any_element()
}

#[cfg(test)]
#[path = "chat_drop_tests.rs"]
mod tests;
