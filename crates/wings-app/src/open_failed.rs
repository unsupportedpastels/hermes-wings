//! The dialog for a link or file this computer cannot open, with the whole address to copy
//! (`components/external-open-failed-dialog.tsx`).

use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use gpui::accesskit::Role;
use gpui::{
    ClipboardItem, Context, Div, InteractiveElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::ButtonSize::Sm;
use wings_ui::controls::ButtonVariant::{Primary, Secondary};
use wings_ui::controls::button;
use wings_ui::scale::px;
use wings_ui::z_order::{CRASH, deferred_layer};

use crate::workspace::WingsWorkspace;

type Cx<'a> = Context<'a, WingsWorkspace>;

type Job = Box<dyn FnOnce() + Send>;

/// How long the next link waits for a handler that has not answered.
const LAUNCH_WAIT: Duration = Duration::from_secs(10);

// Shell handlers can pump messages. Keep the OS call off the window thread, in
// click order. Only owned data crosses threads, never the window or its context.
pub(crate) fn launch<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> async_channel::Receiver<T> {
    static QUEUE: OnceLock<SyncSender<Job>> = OnceLock::new();
    submit(QUEUE.get_or_init(|| launcher(LAUNCH_WAIT)), work)
}

/// Runs jobs one after another, each on a thread of its own: a panic ends only its job, and one
/// that does not return holds the next for `wait` at most.
fn launcher(wait: Duration) -> SyncSender<Job> {
    let (tx, rx) = sync_channel::<Job>(32);
    let _ = std::thread::Builder::new()
        .name("wings-launch".into())
        .spawn(move || {
            for job in rx {
                let (done, ended) = sync_channel::<()>(1);
                let run = move || {
                    let _done = done;
                    job();
                };
                let name = "wings-open-link".to_owned();
                if std::thread::Builder::new().name(name).spawn(run).is_ok() {
                    // Closes when the job returns or panics.
                    let _ = ended.recv_timeout(wait);
                }
            }
        });
    tx
}

fn submit<T: Send + 'static>(
    queue: &SyncSender<Job>,
    work: impl FnOnce() -> T + Send + 'static,
) -> async_channel::Receiver<T> {
    let (tx, rx) = async_channel::bounded(1);
    // A full or disconnected queue drops the sender, just like a failed worker.
    let _ = queue.try_send(Box::new(move || {
        let _ = tx.try_send(work());
    }));
    rx
}

pub(crate) fn launch_in<T: Send + 'static>(
    ws: &mut WingsWorkspace,
    cx: &mut Cx<'_>,
    work: impl FnOnce() -> T + Send + 'static,
    finish: impl FnOnce(&mut WingsWorkspace, Option<T>, &mut Cx<'_>) + 'static,
) {
    let rx = launch(work);
    // The test executor cannot wait for native threads; only guarded openers run in tests.
    if cfg!(test) {
        return finish(ws, rx.recv_blocking().ok(), cx);
    }
    cx.spawn(async move |weak, cx| {
        let result = rx.recv().await.ok();
        let _ = weak.update(cx, |ws, cx| finish(ws, result, cx));
    })
    .detach();
}

const MAX_WIDTH: f32 = 480.0;
const TOP_OFFSET: f32 = 128.0;
const ADDRESS_MAX_HEIGHT: f32 = 160.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenFailed {
    address: String,
    missing_file: bool,
    copied: bool,
}

/// Says that `address` could not be opened.
pub(crate) fn show(ws: &mut WingsWorkspace, address: &str, missing_file: bool, cx: &mut Cx<'_>) {
    ws.open_failed = Some(OpenFailed {
        address: address.trim().to_owned(),
        missing_file,
        copied: false,
    });
    ws.pending_focus_root = true;
    cx.notify();
}

/// Shows the file behind a `file:` address or a plain path in the file manager, or says that it is
/// not there. `false` when `address` is something else.
pub(crate) fn reveal_file(ws: &mut WingsWorkspace, address: &str, cx: &mut Cx<'_>) -> bool {
    let address = address.trim();
    let path = crate::plugin_watcher::parse_watch_target(address);
    let Some(path) = path.ok().filter(|p| p.is_absolute()) else {
        return false;
    };
    let raw = path.to_string_lossy();
    match crate::live_bridge_helpers::validate_host_open_path(&raw, false) {
        Ok(found) if !wings_platform::real_web_view_denied() => cx.reveal_path(&found),
        Ok(_) => {}
        Err("not_found") => show(ws, address, true, cx),
        Err(_) => return false,
    }
    true
}

pub(crate) fn close(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    ws.open_failed = None;
    ws.restore_root_focus(Some(window), cx);
    cx.notify();
}

fn copy(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    if let Some(open) = ws.open_failed.as_mut() {
        cx.write_to_clipboard(ClipboardItem::new_string(open.address.clone()));
        open.copied = true;
        cx.notify();
    }
}

fn card(open: &OpenFailed, theme: &Theme, cx: &Cx<'_>) -> Div {
    let (title, message) = if open.missing_file {
        (
            s::EXTERNAL_OPEN_FAILED_MISSING_TITLE,
            s::EXTERNAL_OPEN_FAILED_MISSING_MESSAGE,
        )
    } else {
        (
            s::EXTERNAL_OPEN_FAILED_TITLE,
            s::EXTERNAL_OPEN_FAILED_MESSAGE,
        )
    };
    let heading = div()
        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(title);
    let address = div()
        .id("portal-open-failed-address")
        .w_full()
        .max_h(px(ADDRESS_MAX_HEIGHT))
        .overflow_y_scroll()
        .p(px(12.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.badge_neutral_fill())
        .border_1()
        .border_color(theme.border_hairline())
        .text_color(theme.text_primary())
        .child(SharedString::from(open.address.clone()));
    let label = if open.copied {
        s::COMMON_COPIED
    } else {
        s::EXTERNAL_OPEN_FAILED_COPY_URL
    };
    let close_label = s::EXTERNAL_OPEN_FAILED_CLOSE;
    let close = button(
        "portal-open-failed-close",
        close_label,
        Secondary,
        Sm,
        theme,
    )
    .debug_selector(|| "portal-open-failed-close".to_owned())
    .on_click(cx.listener(|ws, _, window, cx| close(ws, window, cx)));
    let copy = button("portal-open-failed-copy", label, Primary, Sm, theme)
        .debug_selector(|| "portal-open-failed-copy".to_owned())
        .on_click(cx.listener(|ws, _, _, cx| copy(ws, cx)));
    div()
        .w_full()
        .max_w(px(MAX_WIDTH))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(theme.text_secondary())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(heading)
        .child(message)
        .child(address)
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(copy)
                .child(close),
        )
}

/// Mounts the dialog above everything, the first setup included: a link there can fail too.
pub(crate) fn attach(ws: &WingsWorkspace, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some(open) = &ws.open_failed else {
        return crate::secret_prompt_modal::attach(ws, root, theme, cx);
    };
    let back = div()
        .id("portal-open-failed-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .on_click(cx.listener(|ws, _, window, cx| close(ws, window, cx)));
    let title = if open.missing_file {
        s::EXTERNAL_OPEN_FAILED_MISSING_TITLE
    } else {
        s::EXTERNAL_OPEN_FAILED_TITLE
    };
    let sheet = div()
        .id("portal-open-failed")
        .debug_selector(|| "portal-open-failed".to_owned())
        .role(Role::Dialog)
        .aria_label(title)
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(TOP_OFFSET))
        .px(px(16.0))
        .child(card(open, theme, cx));
    let root = root
        .child(deferred_layer(back, CRASH))
        .child(deferred_layer(sheet, CRASH));
    crate::secret_prompt_modal::attach(ws, root, theme, cx)
}

#[cfg(test)]
#[path = "open_failed_tests.rs"]
mod tests;
