//! Choosing a folder: the system's own dialog when it is on this computer, else a dialog that
//! browses the folders of the machine in use and can make a new one (`remote-picker.tsx`).

use std::path::PathBuf;
use std::pin::Pin;

use gpui::{
    AppContext, Context, Div, Entity, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, PathPromptOptions, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
};
use wings_composer::input::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::focus::deferred_scrim_with_dismiss;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;
use wings_ui::z_order;
use wings_webview::guards::real_web_view_denied;

use crate::live_rest_ext::{RestTarget, fetch_default_cwd, mkdir_files};
use crate::right_panel::{self, files::api};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

const WIDTH: f32 = 512.0;
const HEIGHT: f32 = 576.0;
const VIEW_MARGIN: f32 = 32.0;
const ROW_ICON: f32 = 14.0;

/// What the keyboard is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Spot {
    #[default]
    List,
    New,
    Cancel,
    Select,
}

enum Listing {
    Loading,
    Failed(String),
    /// `(name, path)` of the folders inside.
    Folders(Vec<(String, String)>),
}

/// The folder chosen, or nothing when the user left the dialog.
pub(crate) type PickFuture = Pin<Box<dyn Future<Output = Option<Vec<PathBuf>>>>>;

/// The name of a folder about to be made.
struct Naming {
    input: Entity<ComposerInput>,
    error: Option<String>,
    busy: bool,
    _events: Subscription,
}

/// The open dialog.
pub(crate) struct FolderPicker {
    title: &'static str,
    /// Whose folders are shown.
    profile: String,
    /// The connection it was opened on; a folder of one machine means nothing on another.
    connection: u64,
    naming: Option<Naming>,
    /// Hears the choice, and hears of leaving by being dropped.
    answer: async_channel::Sender<PathBuf>,
    path: String,
    listing: Listing,
    /// Highlighted row; the first one leads to the parent folder.
    cursor: usize,
    spot: Spot,
    /// Tells the answer for this folder from one for a folder left behind.
    request: u64,
    scroll: ScrollHandle,
}

impl FolderPicker {
    fn folders(&self) -> &[(String, String)] {
        match &self.listing {
            Listing::Folders(rows) => rows,
            _ => &[],
        }
    }
}

#[cfg(test)]
impl FolderPicker {
    /// Nothing is under way.
    pub(crate) fn is_ready(&self) -> bool {
        !matches!(self.listing, Listing::Loading) && self.naming.as_ref().is_none_or(|n| !n.busy)
    }
    /// The name being typed and what is wrong with it.
    pub(crate) fn naming_state(&self, cx: &gpui::App) -> Option<(String, Option<String>)> {
        let naming = self.naming.as_ref()?;
        Some((
            naming.input.read(cx).text().to_owned(),
            naming.error.clone(),
        ))
    }
}

/// The folder above `path`, or `path` itself at the top.
fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let Some(cut) = trimmed.rfind(['/', '\\']) else {
        return path.to_owned();
    };
    // Keep the slash of a root: `/` or `C:/`.
    let root = cut == 0 || trimmed[..cut].ends_with(':');
    trimmed[..if root { cut + 1 } else { cut }].to_owned()
}

/// Each folder on the way to `path`, from the top.
fn crumbs(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut at = path.to_owned();
    loop {
        let up = parent(&at);
        if up == at {
            out.push((at.clone(), at));
            break;
        }
        let name = at.trim_end_matches(['/', '\\']);
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        out.push((name.to_owned(), at));
        at = up;
    }
    out.reverse();
    out
}

fn create_folder_failed(error: &str) -> String {
    let key = "rightSidebar.remotePickerCreateFolderFailed";
    text(key, &[("error", error)])
}

/// Whether `name` is one folder name rather than a way to somewhere else.
fn is_folder_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\'])
}

fn child(parent: &str, name: &str) -> String {
    format!("{}/{name}", parent.trim_end_matches(['/', '\\']))
}

/// Lets the user move the shown chat to another folder.
pub(crate) fn open(ws: &mut Ws, cwd: Option<&str>, window: &mut Window, cx: &mut Context<Ws>) {
    let profile = ws.workspace.active_profile.clone();
    let title = s::RIGHT_SIDEBAR_CHANGE_CWD_TITLE;
    let picked = pick(ws, title, &profile, cwd, Some(window), cx);
    cx.spawn_in(window, async move |weak, cx| {
        let path = picked.await.and_then(|p| p.into_iter().next());
        let Some(path) = path.and_then(|p| p.to_str().map(str::to_owned)) else {
            return;
        };
        // The window may have closed while the dialog was open.
        let _ = weak.update_in(cx, |ws, window, cx| {
            crate::status_menu::move_chat(ws, &path, window, cx);
        });
    })
    .detach();
}

/// Asks for one folder of the machine in use, starting at `start` or where new chats start. A
/// newer question takes the place of an open one, which then answers nothing.
pub(crate) fn pick(
    ws: &mut Ws,
    title: &'static str,
    profile: &str,
    start: Option<&str>,
    window: Option<&mut Window>,
    cx: &mut Context<Ws>,
) -> PickFuture {
    if right_panel::is_local(ws) || !ws.is_live_mode() {
        return pick_here(cx);
    }
    let (answer, chosen) = async_channel::bounded(1);
    crate::menu_gate::remember_dialog_opener(ws, window.as_deref(), cx);
    ws.live.folder_picker = Some(FolderPicker {
        title,
        profile: profile.to_owned(),
        connection: ws.live.connection_generation,
        naming: None,
        answer,
        path: String::new(),
        listing: Listing::Loading,
        cursor: 0,
        spot: Spot::List,
        request: 0,
        scroll: ScrollHandle::new(),
    });
    ws.restore_root_focus(window, cx);
    let start = start.map(str::trim).filter(|p| !p.is_empty());
    browse(ws, start.map(ToOwned::to_owned), cx);
    Box::pin(async move { Some(vec![chosen.recv().await.ok()?]) })
}

fn pick_here(cx: &Context<Ws>) -> PickFuture {
    if real_web_view_denied() {
        return Box::pin(async { None });
    }
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: None,
    });
    Box::pin(async move { picked.await.ok()?.ok()? })
}

/// The folder new chats start in, or the top when the machine does not say.
fn default_folder(target: &RestTarget) -> String {
    let found = fetch_default_cwd(target).ok();
    let path = found.and_then(|v| v["cwd"].as_str().map(str::to_owned));
    path.filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/".to_owned())
}

/// Shows `path`, or where new chats start, and reads its folders once.
fn browse(ws: &mut Ws, path: Option<String>, cx: &mut Context<Ws>) {
    let profile = ws.live.folder_picker.as_ref().map(|p| p.profile.clone());
    let target = RestTarget::capture(ws, profile.as_deref(), None)
        .ok()
        .flatten();
    let Some(picker) = &mut ws.live.folder_picker else {
        return;
    };
    picker.naming = None;
    picker.request += 1;
    (picker.cursor, picker.listing) = (0, Listing::Loading);
    picker.path = path.clone().unwrap_or_default();
    picker.scroll.scroll_to_item(0);
    cx.notify();
    let request = picker.request;
    let reply = target.clone().and_then(|t| {
        t.spawn_blocking("wings-folder-picker", move |t| {
            let path = path.unwrap_or_else(|| default_folder(t));
            let found = api::list_raw(t, &path);
            (path, found)
        })
        .ok()
    });
    let (Some(target), Some(reply)) = (target, reply) else {
        picker.listing = Listing::Failed(right_panel::view::OFFLINE.to_owned());
        return;
    };
    cx.spawn(async move |weak, cx| {
        let Ok((path, found)) = reply.recv().await else {
            return;
        };
        // A closed window or dialog has nothing to show it in.
        let _ = weak.update(cx, |ws, cx| {
            if target.is_stale(ws) {
                return;
            }
            let Some(picker) = &mut ws.live.folder_picker else {
                return;
            };
            if picker.request == request {
                picker.path = path;
                picker.listing = match found {
                    Ok(rows) => Listing::Folders(
                        rows.into_iter()
                            .filter(|e| e.is_dir)
                            .map(|e| (e.name, e.path))
                            .collect(),
                    ),
                    Err(error) => Listing::Failed(error),
                };
                cx.notify();
            }
        });
    })
    .detach();
}

fn close(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let _ = ws.live.folder_picker.take();
    crate::menu_gate::restore_dialog_opener(ws, Some(window), cx);
    cx.notify();
}

fn choose(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let connection = ws.live.connection_generation;
    // Without a path the starting folder is still being asked for.
    if let Some(picker) = &ws.live.folder_picker {
        if picker.path.is_empty() {
            return;
        }
        if picker.connection == connection {
            let _ = picker.answer.try_send(PathBuf::from(&picker.path));
        }
    }
    close(ws, window, cx);
}

/// Whether the folder on screen can get a new one.
fn can_make(picker: &FolderPicker) -> bool {
    picker.naming.is_none()
        && !picker.path.is_empty()
        && !matches!(picker.listing, Listing::Failed(_))
}

/// Asks for the name of a new folder.
fn begin_naming(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(picker) = ws.live.folder_picker.as_mut().filter(|p| can_make(p)) else {
        return;
    };
    let label = s::RIGHT_SIDEBAR_REMOTE_PICKER_FOLDER_NAME;
    let input = cx.new(|cx| ComposerInput::new(label, true, cx).with_primary_selection());
    window.focus(&input.read(cx).focus_handle(cx), cx);
    // The field keeps these two keys to itself and tells what they mean.
    let events = cx.subscribe_in(&input, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Submit(_) => make_folder(ws, cx),
        ComposerInputEvent::Escape => cancel_naming(ws, window, cx),
        _ => {}
    });
    picker.naming = Some(Naming {
        input,
        error: None,
        busy: false,
        _events: events,
    });
    picker.scroll.scroll_to_item(0);
    cx.notify();
}

fn cancel_naming(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if let Some(picker) = &mut ws.live.folder_picker {
        picker.naming = None;
    }
    ws.restore_root_focus(Some(window), cx);
    cx.notify();
}

/// Makes the named folder and shows it.
fn make_folder(ws: &mut Ws, cx: &mut Context<Ws>) {
    let profile = ws.live.folder_picker.as_ref().map(|p| p.profile.clone());
    let target = RestTarget::capture(ws, profile.as_deref(), None)
        .ok()
        .flatten();
    let Some(picker) = &mut ws.live.folder_picker else {
        return;
    };
    let Some(naming) = picker.naming.as_mut().filter(|n| !n.busy) else {
        return;
    };
    cx.notify();
    let name = naming.input.read(cx).text().trim().to_owned();
    if !is_folder_name(&name) {
        naming.error = Some(s::RIGHT_SIDEBAR_REMOTE_PICKER_INVALID_FOLDER_NAME.to_owned());
        return;
    }
    let path = child(&picker.path, &name);
    let reply = target.and_then(|t| {
        t.spawn_blocking("wings-new-folder", move |t| {
            mkdir_files(t, &path).map_err(|e| e.to_string())
        })
        .ok()
    });
    let Some(reply) = reply else {
        naming.error = Some(create_folder_failed(right_panel::view::OFFLINE));
        return;
    };
    (naming.busy, naming.error) = (true, None);
    let input = naming.input.entity_id();
    cx.spawn(async move |weak, cx| {
        let made = reply.recv().await;
        // Only the question that is still open hears the answer.
        let _ = weak.update(cx, |ws, cx| {
            let picker = ws.live.folder_picker.as_mut();
            let naming = picker.and_then(|p| p.naming.as_mut());
            let Some(naming) = naming.filter(|n| n.input.entity_id() == input) else {
                return;
            };
            naming.busy = false;
            match made {
                Ok(Ok(path)) => {
                    browse(ws, Some(path), cx);
                    ws.restore_root_focus(None, cx);
                }
                Ok(Err(error)) => naming.error = Some(create_folder_failed(&error)),
                Err(_) => naming.error = Some(create_folder_failed(right_panel::view::OFFLINE)),
            }
            cx.notify();
        });
    })
    .detach();
}

/// Opens row `index`: the parent folder, then the folders inside.
fn enter(ws: &mut Ws, index: usize, cx: &mut Context<Ws>) {
    let Some(picker) = &ws.live.folder_picker else {
        return;
    };
    let next = match index.checked_sub(1) {
        None => parent(&picker.path),
        Some(i) => match picker.folders().get(i) {
            Some((_, path)) => path.clone(),
            None => return,
        },
    };
    if next != picker.path {
        browse(ws, Some(next), cx);
    }
}

/// Handles every key while the dialog is open.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(picker) = &mut ws.live.folder_picker else {
        return false;
    };
    let last = picker.folders().len();
    let key = event.keystroke.key.as_str();
    if picker.naming.is_some() {
        if key == "escape" {
            // The field does not have the keyboard, or it would have taken the key.
            cancel_naming(ws, window, cx);
        }
        return true;
    }
    match key {
        "down" => picker.cursor = (picker.cursor + 1).min(last),
        "up" => picker.cursor = picker.cursor.saturating_sub(1),
        "tab" => {
            let back = event.keystroke.modifiers.shift;
            let order = [Spot::List, Spot::New, Spot::Cancel, Spot::Select];
            let at = order.iter().position(|s| *s == picker.spot).unwrap_or(0);
            picker.spot = order[(at + if back { 3 } else { 1 }) % 4];
        }
        "backspace" => enter(ws, 0, cx),
        "enter" | "space" if event.is_held => {}
        "enter" | "space" => match picker.spot {
            Spot::List => {
                let cursor = picker.cursor;
                enter(ws, cursor, cx);
            }
            Spot::New => begin_naming(ws, window, cx),
            Spot::Cancel => close(ws, window, cx),
            Spot::Select => choose(ws, window, cx),
        },
        "escape" => close(ws, window, cx),
        _ => {}
    }
    if let Some(picker) = &mut ws.live.folder_picker
        && matches!(key, "up" | "down")
    {
        picker.spot = Spot::List;
        picker.scroll.scroll_to_item(picker.cursor);
    }
    cx.notify();
    true
}

fn note(words: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .px(px(8.0))
        .py(px(12.0))
        .text_color(theme.text_tertiary())
        .child(words.into())
}

fn render_rows(picker: &FolderPicker, theme: &Theme, cx: &Context<Ws>) -> Vec<gpui::AnyElement> {
    let names = std::iter::once("..").chain(picker.folders().iter().map(|(name, _)| name.as_str()));
    let at_top = parent(&picker.path) == picker.path;
    let hover = theme.control_hover();
    names
        .enumerate()
        .map(|(i, name)| {
            let off = i == 0 && at_top;
            let lit = picker.spot == Spot::List && picker.cursor == i;
            div()
                .id(("folder-picker-row", i))
                .debug_selector(move || format!("folder-picker-row-{i}"))
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .text_color(theme.text_secondary())
                .when(lit, |el| el.bg(hover))
                .when(off, |el| el.opacity(theme.opacity_disabled()))
                .when(!off, |el| {
                    el.cursor_pointer()
                        .hover(move |st| st.bg(hover))
                        .on_click(cx.listener(move |ws, _, _, cx| enter(ws, i, cx)))
                })
                .child(icon(Icon::Folder, ROW_ICON, theme.text_tertiary()))
                .child(div().min_w_0().truncate().child(name.to_owned()))
                .into_any_element()
        })
        .collect()
}

/// The row in which a new folder gets its name.
fn render_naming(naming: &Naming, theme: &Theme, cx: &Context<Ws>) -> Div {
    let quiet = theme.text_tertiary();
    let field = div()
        .debug_selector(|| "folder-picker-name".to_owned())
        .flex_1()
        .min_w_0()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(if naming.error.is_some() {
            theme.badge_error_ink()
        } else {
            theme.border_field()
        })
        .bg(theme.control())
        .child(naming.input.clone());
    let make = icon_button("folder-picker-make", Icon::Check, ROW_ICON, 24.0, theme)
        .debug_selector(|| "folder-picker-make".to_owned())
        .when(naming.busy, |el| el.opacity(theme.opacity_disabled()))
        .on_click(cx.listener(|ws, _, _, cx| make_folder(ws, cx)));
    let row = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(if naming.busy {
            spinner(ROW_ICON, quiet)
        } else {
            icon(Icon::FolderPlus, ROW_ICON, quiet)
        })
        .child(field)
        .child(make);
    let error = naming.error.clone().map(|e| {
        div()
            .mt(px(4.0))
            .pl(px(24.0))
            .text_color(theme.badge_error_ink())
            .child(api::display_text(&e, 300))
    });
    div().px(px(8.0)).py(px(4.0)).child(row).children(error)
}

fn render_card(picker: &FolderPicker, theme: &Theme, cx: &Context<Ws>) -> Div {
    let line = theme.border_divider();
    let quiet = theme.text_tertiary();
    let head = div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .border_b_1()
        .border_color(line)
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                .font_weight(Theme::weight_semibold())
                .child(picker.title),
        )
        .child(
            div()
                .text_color(quiet)
                .child(s::RIGHT_SIDEBAR_REMOTE_PICKER_DESCRIPTION),
        );
    let all = crumbs(&picker.path);
    let count = all.len();
    let trail = all.into_iter().enumerate().map(|(i, (name, path))| {
        let ink = theme.text_primary();
        div()
            .id(("folder-picker-crumb", i))
            .px(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .cursor_pointer()
            .text_color(if i + 1 == count { ink } else { quiet })
            .hover(move |st| st.text_color(ink))
            .on_click(cx.listener(move |ws, _, _, cx| browse(ws, Some(path.clone()), cx)))
            .child(name)
    });
    let trail = div()
        .flex_none()
        .flex()
        .flex_wrap()
        .gap(px(4.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(line)
        .children(trail);
    let state = match &picker.listing {
        Listing::Loading => Some(note(s::RIGHT_SIDEBAR_LOADING_FILES, theme)),
        Listing::Failed(error) => {
            let words = format!("{}: {error}", s::RIGHT_SIDEBAR_UNREADABLE_TITLE);
            Some(note(words, theme).text_color(theme.badge_error_ink()))
        }
        Listing::Folders(rows) if rows.is_empty() => Some(note(s::RIGHT_SIDEBAR_EMPTY_BODY, theme)),
        Listing::Folders(_) => None,
    };
    let mut rows = render_rows(picker, theme, cx).into_iter();
    let list = div()
        .id("folder-picker-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&picker.scroll)
        .p(px(8.0))
        .children(rows.next())
        .children(picker.naming.as_ref().map(|n| render_naming(n, theme, cx)))
        .children(rows)
        .children(state);
    let ring = theme.focus_ring();
    let action = |id: &'static str, label, variant, spot| {
        button(id, label, variant, ButtonSize::Sm, theme)
            .debug_selector(move || id.to_owned())
            .when(picker.spot == spot, |el| el.border_1().border_color(ring))
    };
    let ready = can_make(picker);
    let new = action(
        "folder-picker-new",
        s::RIGHT_SIDEBAR_REMOTE_PICKER_NEW_FOLDER,
        ButtonVariant::Ghost,
        Spot::New,
    )
    .when(!ready, |el| el.opacity(theme.opacity_disabled()))
    .on_click(cx.listener(|ws, _, window, cx| begin_naming(ws, window, cx)));
    let cancel = action(
        "folder-picker-cancel",
        s::COMMON_CANCEL,
        ButtonVariant::Secondary,
        Spot::Cancel,
    )
    .on_click(cx.listener(|ws, _, window, cx| close(ws, window, cx)));
    let select = action(
        "folder-picker-select",
        s::RIGHT_SIDEBAR_REMOTE_PICKER_SELECT,
        ButtonVariant::Primary,
        Spot::Select,
    )
    .on_click(cx.listener(|ws, _, window, cx| choose(ws, window, cx)));
    let foot = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(16.0))
        .py(px(12.0))
        .border_t_1()
        .border_color(line)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(quiet)
                .child(picker.path.clone()),
        )
        .child(new)
        .child(cancel)
        .child(select);
    div()
        .debug_selector(|| "folder-picker".to_owned())
        .w_full()
        .max_w(px(WIDTH))
        .h_full()
        .max_h(px(HEIGHT))
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(head)
        .child(trail)
        .child(list)
        .child(foot)
}

/// Adds the open dialog over the window.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(picker) = &ws.live.folder_picker else {
        return root;
    };
    let weak = cx.weak_entity();
    let scrim = deferred_scrim_with_dismiss(theme, move |_, window, cx| {
        // The scrim cannot outlive its window by more than this click.
        let _ = weak.update(cx, |ws, cx| close(ws, window, cx));
    });
    let place = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(VIEW_MARGIN))
        .child(render_card(picker, theme, cx));
    root.child(scrim)
        .child(z_order::deferred_layer(place, z_order::MODAL_CONTENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_lead_up_to_the_top_and_no_further() {
        assert_eq!(parent("/srv/app/src/"), "/srv/app");
        assert_eq!(parent("/srv"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(parent("C:/work"), "C:/");
        assert_eq!(parent("C:/"), "C:/");
        let trail = crumbs("/srv/app");
        let paths: Vec<_> = trail.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, ["/", "/srv", "/srv/app"]);
        assert_eq!(trail[2].0, "app");
        assert_eq!(
            (child("/", "a"), child("/srv", "a")),
            ("/a".into(), "/srv/a".into())
        );
        assert!(is_folder_name("my folder") && !is_folder_name("a/b") && !is_folder_name(".."));
    }
}
