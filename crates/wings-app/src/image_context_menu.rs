//! Right-click menu for chat images: open, copy, copy address, and save.
//!
//! State lives in [`ImageLightboxState::menu`], so the menu shares the lightbox's Escape,
//! scope, and overlay handling whether it opened over the lightbox or the transcript. Rows
//! appear only when the image can really be served: cached bytes, a raster `data:` URL, a
//! gateway `/api/` path while connected, or a public `https://` URL.
//!
//! [`ImageLightboxState::menu`]: crate::workspace_actions::session_actions::image_lightbox::ImageLightboxState

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    Anchor, ClipboardItem, Context, Div, Image, ImageFormat, InteractiveElement, MouseButton,
    ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_protocol::marketplace::{
    ImageKind, fetch_image_async, validate_image_payload, validate_public_https_url,
};
use wings_shell::model::ToastTone;
use wings_ui::Theme;
use wings_ui::menu::{deferred_anchored_menu, menu_row, menu_separator, menu_surface};
use wings_ui::menu_nav;
use wings_ui::z_order::{MODAL_POPOVER, POPOVER, POPOVER_BACKDROP, deferred_layer};
use wings_webview::guards::{backend_available, real_web_view_denied};

use crate::live_bridge::{parse_save_prompt_target, run_off_thread};
use crate::live_rest::shared_runtime;
use crate::upstream::bridge_ops::themes::{
    MAX_SAVE_BYTES, atomic_write_0600, has_ctrl, parse_data_image_url, parse_gateway_api_target,
};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::{self, OpenLinkOutcome};
use crate::workspace_actions::session_actions::image_lightbox::{
    self as lightbox, LightboxScope, resolve_cached_image,
};

type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;
type Loaded = Result<(ImageKind, Vec<u8>), String>;

const WORKER_FAILED: &str = "Could not load the image.";
const NO_GATEWAY: &str = "No active gateway connection.";
const TOO_BIG: &str = "Image exceeds the 25 MiB size limit.";

/// Where the bytes for "Copy image" and "Save image as" come from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ImageBytes {
    Cached(Arc<[u8]>),
    Data(String),
    Gateway { path: String, query: Option<String> },
    External(String),
}

/// One row of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    OpenInApp,
    OpenExternal,
    CopyImage,
    CopyAddress,
    SaveAs,
}

impl Item {
    const fn view(self) -> (&'static str, &'static str, Icon) {
        match self {
            Self::OpenInApp => (
                "image-menu-open-app",
                strings::CONTEXT_MENU_LINK_OPEN_IN_APP,
                Icon::Globe,
            ),
            Self::OpenExternal => (
                "image-menu-open-external",
                strings::CONTEXT_MENU_LINK_OPEN_EXTERNAL,
                Icon::ExternalLink,
            ),
            Self::CopyImage => (
                "image-menu-copy",
                strings::CONTEXT_MENU_IMAGE_COPY_IMAGE,
                Icon::Image,
            ),
            Self::CopyAddress => (
                "image-menu-copy-address",
                strings::CONTEXT_MENU_IMAGE_COPY_IMAGE_ADDRESS,
                Icon::Copy,
            ),
            Self::SaveAs => (
                "image-menu-save",
                strings::CONTEXT_MENU_IMAGE_SAVE_IMAGE_AS,
                Icon::Save,
            ),
        }
    }
}

/// An open image menu.
#[derive(Clone, Debug)]
pub(crate) struct ImageMenu {
    address: Option<String>,
    bytes: Option<ImageBytes>,
    in_app: bool,
    name: String,
    position: Point<Pixels>,
    scope: LightboxScope,
}

impl ImageMenu {
    fn items(&self) -> Vec<Item> {
        let web = self
            .address
            .as_deref()
            .is_some_and(browser_pane::is_web_href);
        [
            (web && self.in_app, Item::OpenInApp),
            (web, Item::OpenExternal),
            (self.bytes.is_some(), Item::CopyImage),
            (self.address.is_some(), Item::CopyAddress),
            (self.bytes.is_some(), Item::SaveAs),
        ]
        .into_iter()
        .filter_map(|(show, item)| show.then_some(item))
        .collect()
    }

    pub(crate) fn is_stale(&self, ws: &Ws) -> bool {
        self.scope != LightboxScope::capture(ws)
    }
}

/// Splits an image reference into its copyable address and its byte source.
fn classify(target: &str, online: bool) -> (Option<String>, Option<ImageBytes>) {
    let target = target.trim();
    let is_data = target
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"));
    if is_data {
        let header = target.split(',').next().unwrap_or("").to_ascii_lowercase();
        let raster = matches!(
            header.as_str(),
            "data:image/png;base64"
                | "data:image/jpeg;base64"
                | "data:image/jpg;base64"
                | "data:image/webp;base64"
                | "data:image/gif;base64"
        );
        return (None, raster.then(|| ImageBytes::Data(target.to_owned())));
    }
    if let Ok((path, query)) = parse_gateway_api_target(target) {
        let bytes = online.then_some(ImageBytes::Gateway { path, query });
        return (Some(target.to_owned()), bytes);
    }
    if has_ctrl(target) || !browser_pane::is_web_href(target) {
        return (None, None);
    }
    let bytes = validate_public_https_url(target)
        .ok()
        .map(|u| ImageBytes::External(u.into()));
    (Some(target.to_owned()), bytes)
}

/// Suggests a file stem from the label, else the address's last path segment.
fn file_stem(label: &str, address: Option<&str>) -> String {
    let clean = |raw: &str| {
        let leaf = raw.trim().rsplit(['/', '\\']).next()?.trim();
        let stem = match leaf.rsplit_once('.') {
            Some((stem, ext)) if ImageKind::from_mime(&format!("image/{ext}")).is_some() => stem,
            _ => leaf,
        };
        let stem: String = stem
            .chars()
            .map(|c| if "<>:\"|?*".contains(c) { '_' } else { c })
            .take(80)
            .collect();
        let stem = stem.trim_matches(['.', ' ']).to_owned();
        (!stem.is_empty() && !has_ctrl(&stem)).then_some(stem)
    };
    let from_url = || {
        let (_, rest) = address?.split_once("://")?;
        let (_, path) = rest.split(['?', '#']).next()?.split_once('/')?;
        clean(path)
    };
    clean(label)
        .or_else(from_url)
        .unwrap_or_else(|| "image".to_owned())
}

/// Resolves the raw `media.src` or `tool.image_url` behind a `row-<key>-media-<idx>` or
/// `row-<key>-tool-image` cache key in the currently displayed live tab.
fn row_image_source(ws: &Ws, target: &str, cx: &WsCx<'_>) -> Option<String> {
    let rest = target.strip_prefix("row-")?;
    let (row_key, media_idx) = if let Some(k) = rest.strip_suffix("-tool-image") {
        (k.parse::<u64>().ok()?, None)
    } else {
        let (k, i) = rest.rsplit_once("-media-")?;
        (k.parse::<u64>().ok()?, Some(i.parse::<usize>().ok()?))
    };
    let client = &cx.try_global::<crate::globals::ProtocolClientGlobal>()?.0;
    let tab = crate::live_client::helpers::displayed_tab(
        client,
        crate::workspace::draft_store::displayed_view_id(ws),
    )?;
    let row = tab.rows().iter().find(|r| r.key == row_key)?;
    let src = match media_idx {
        Some(idx) => row
            .media
            .get(idx)
            .filter(|m| m.kind == "image")
            .map(|m| m.src.as_str()),
        None => row.tool.as_ref().and_then(|t| t.image_url.as_deref()),
    }?;
    let trimmed = src.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// What is known about the image `target`, before any menu is placed.
fn describe(ws: &Ws, target: &str, label: &str, cx: &WsCx<'_>) -> ImageMenu {
    // Room Markdown supplies a URL directly. A row key or label in this window's
    // one-to-one chat does not identify an attachment in the room.
    let draft = ws
        .image_lightbox
        .open
        .as_ref()
        .filter(|item| item.attachment_id == target)
        .and_then(|item| item.draft_bytes.as_ref());
    let (address, bytes) = if let Some(bytes) = draft {
        (None, Some(ImageBytes::Cached(Arc::clone(bytes))))
    } else if ws.group_chats.active_room.is_some() {
        classify(target, ws.is_live_online(cx))
    } else {
        let live_src = row_image_source(ws, target, cx);
        let (address, source) =
            classify(live_src.as_deref().unwrap_or(target), ws.is_live_online(cx));
        let key = (address.is_none() && source.is_none()).then_some(label);
        let cached = resolve_cached_image(&ws.workspace.transcript, target, key);
        let bytes = cached
            .map(|c| ImageBytes::Cached(Arc::clone(&c.bytes)))
            .or(source);
        (address, bytes)
    };
    ImageMenu {
        name: file_stem(label, address.as_deref()),
        address,
        bytes,
        in_app: false,
        position: Point::default(),
        scope: LightboxScope::capture(ws),
    }
}

/// Outcome reported to [`save_for_lightbox`] callers once a save finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SaveOutcome {
    Saved,
    Canceled,
    Failed(String),
}

pub(crate) type SaveDone = Box<dyn FnOnce(&mut Ws, SaveOutcome, &mut WsCx<'_>)>;

/// Saves the image `target` where the user picks, reporting progress completion to `on_done`.
/// Returns `true` when the asynchronous save started and `false` when rejected immediately.
pub(crate) fn save_for_lightbox(
    ws: &mut Ws,
    target: &str,
    label: &str,
    on_done: SaveDone,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    let image = describe(ws, target, label, cx);
    let Some(bytes) = image.bytes else {
        fail(
            ws,
            strings::DESKTOP_IMAGE_DOWNLOAD_FAILED,
            WORKER_FAILED,
            cx,
        );
        on_done(ws, SaveOutcome::Failed(WORKER_FAILED.to_owned()), cx);
        return false;
    };
    if os_keychain_denied() {
        fail(ws, strings::DESKTOP_IMAGE_DOWNLOAD_FAILED, "", cx);
        on_done(
            ws,
            SaveOutcome::Failed(strings::DESKTOP_IMAGE_DOWNLOAD_FAILED.to_owned()),
            cx,
        );
        return false;
    }
    run_save_pipeline(ws, bytes, image.name, None, Some(on_done), window, cx);
    true
}

#[cfg(test)]
pub(crate) fn save_with_receiver_for_test(
    ws: &mut Ws,
    bytes: Arc<[u8]>,
    stem: &str,
    dest_rx: tokio::sync::oneshot::Receiver<Result<Option<PathBuf>, String>>,
    on_done: SaveDone,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    run_save_pipeline(
        ws,
        ImageBytes::Cached(bytes),
        stem.to_owned(),
        Some(dest_rx),
        Some(on_done),
        window,
        cx,
    );
}

/// Saves the image `target` where the user picks (the Download button over an image).
pub(crate) fn save(
    ws: &mut Ws,
    target: &str,
    label: &str,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    let image = describe(ws, target, label, cx);
    if let Some(window) = window {
        save_image(ws, image, window, cx);
    }
}

/// Whether the in-app browser pane can be offered in context menus.
pub(crate) fn can_open_in_app(ws: &Ws) -> bool {
    ws.browser_pane.is_host_open() || real_web_view_denied() || backend_available()
}

/// Opens the menu at `position` for `target`, an attachment id or image URL. Does nothing when
/// no row would apply. `label` names saved files and, for attachments, is the second cache key.
pub(crate) fn open(
    ws: &mut Ws,
    target: &str,
    label: &str,
    position: Point<Pixels>,
    cx: &mut WsCx<'_>,
) {
    let in_app = can_open_in_app(ws);
    let menu = ImageMenu {
        in_app,
        position,
        ..describe(ws, target, label, cx)
    };
    if menu.items().is_empty() || lightbox::other_modal_open(ws) {
        return;
    }
    ws.dismiss_sidebar_menus();
    ws.hover_ctrl.cancel();
    ws.workspace.transcript.clear_hover();
    ws.image_lightbox.menu = Some(menu);
    // Root focus is what routes Escape to the menu.
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    ws.restore_root_focus(None, cx);
    cx.notify();
}

fn load(bytes: ImageBytes, client: Option<HttpProxyClient>) -> Loaded {
    let raw = match bytes {
        ImageBytes::Cached(b) => b.to_vec(),
        ImageBytes::Data(url) => parse_data_image_url(&url)?.1,
        ImageBytes::Gateway { path, query } => {
            let client = client.ok_or(NO_GATEWAY)?;
            let mut req = ProxyRequest::default();
            (req.method, req.path, req.query) = ("GET".into(), path, query);
            let rt = shared_runtime().ok_or(WORKER_FAILED)?;
            let resp = rt
                .block_on(client.forward_async_with_limit(&req, MAX_SAVE_BYTES))
                .map_err(|e| e.to_string())?;
            if !(200..=299).contains(&resp.status) {
                return Err(format!("Gateway returned HTTP {}.", resp.status));
            }
            resp.body
        }
        ImageBytes::External(url) => {
            if os_keychain_denied() || cfg!(test) {
                return Err(WORKER_FAILED.to_owned());
            }
            let rt = shared_runtime().ok_or(WORKER_FAILED)?;
            let img = rt
                .block_on(fetch_image_async(url))
                .map_err(|e| e.to_string())?;
            img.bytes
        }
    };
    if raw.len() > MAX_SAVE_BYTES {
        return Err(TOO_BIG.to_owned());
    }
    let kind = validate_image_payload(None, &raw).map_err(|e| e.to_string())?;
    Ok((kind, raw))
}

const fn clipboard_format(kind: ImageKind) -> ImageFormat {
    match kind {
        ImageKind::Png => ImageFormat::Png,
        ImageKind::Jpeg => ImageFormat::Jpeg,
        ImageKind::Webp => ImageFormat::Webp,
        ImageKind::Gif => ImageFormat::Gif,
        ImageKind::Bmp => ImageFormat::Bmp,
    }
}

fn fail(ws: &mut Ws, title: &str, err: &str, cx: &mut WsCx<'_>) {
    let detail = ws.sanitize_toast_err(err, cx);
    // Matches Desktop `584faaea` `use-image-download.ts:62` (`notifyError`) + `notifications.tsx:38`.
    ws.push_toast(title, detail, ToastTone::Danger);
    cx.notify();
}

fn copy_image(ws: &Ws, bytes: ImageBytes, window: &mut Window, cx: &mut WsCx<'_>) {
    let client = ws.secondary.upstream().http_client();
    cx.spawn_in(window, async move |weak, cx| {
        let loaded = run_off_thread("wings-copy-image", move || load(bytes, client))
            .await
            .unwrap_or_else(|| Err(WORKER_FAILED.to_owned()));
        let _ = weak.update_in(cx, |ws, _, cx| match loaded {
            Ok((kind, raw)) => {
                let image = Image::from_bytes(clipboard_format(kind), raw);
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
            }
            Err(e) => fail(ws, strings::COMMON_COPY_FAILED, &e, cx),
        });
    })
    .detach();
}

fn write_image(dest: &Path, raw: &[u8]) -> Result<(), String> {
    atomic_write_0600(dest, raw).map_err(|e| e.to_string())
}

fn save_image(ws: &mut Ws, menu: ImageMenu, window: &mut Window, cx: &mut WsCx<'_>) {
    let Some(bytes) = menu.bytes else { return };
    if os_keychain_denied() {
        return fail(ws, strings::DESKTOP_IMAGE_DOWNLOAD_FAILED, "", cx);
    }
    run_save_pipeline(ws, bytes, menu.name, None, None, window, cx);
}

fn run_save_pipeline(
    ws: &Ws,
    bytes: ImageBytes,
    stem: String,
    preset_dest: Option<tokio::sync::oneshot::Receiver<Result<Option<PathBuf>, String>>>,
    on_done: Option<SaveDone>,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let client = ws.secondary.upstream().http_client();
    cx.spawn_in(window, async move |weak, cx| {
        let loaded = run_off_thread("wings-save-image", move || load(bytes, client))
            .await
            .unwrap_or_else(|| Err(WORKER_FAILED.to_owned()));
        let (kind, raw) = match loaded {
            Ok(ok) => ok,
            Err(e) => {
                let _ = weak.update_in(cx, |ws, _, cx| {
                    fail(ws, strings::DESKTOP_IMAGE_DOWNLOAD_FAILED, &e, cx);
                    if let Some(done) = on_done {
                        let msg = ws
                            .sanitize_toast_err(&e, cx)
                            .unwrap_or_else(|| strings::DESKTOP_IMAGE_DOWNLOAD_FAILED.to_owned());
                        done(ws, SaveOutcome::Failed(msg), cx);
                    }
                });
                return;
            }
        };
        let picked = if let Some(rx) = preset_dest {
            match rx.await {
                Ok(res) => res,
                Err(_) => Ok(None),
            }
        } else {
            let name = format!("{stem}.{}", kind.ext());
            let (dir, _) = parse_save_prompt_target(&serde_json::Value::Null);
            let Ok(rx) = weak.update_in(cx, |_, _, cx| cx.prompt_for_new_path(&dir, Some(&name)))
            else {
                return;
            };
            match rx.await {
                Ok(Ok(path)) => Ok(path),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Ok(None),
            }
        };
        let res = match picked {
            Ok(Some(dest)) => run_off_thread("wings-write-image", move || write_image(&dest, &raw))
                .await
                .unwrap_or_else(|| Err(String::new())),
            Ok(None) => {
                let _ = weak.update_in(cx, |ws, _, cx| {
                    if let Some(done) = on_done {
                        done(ws, SaveOutcome::Canceled, cx);
                    }
                });
                return;
            }
            Err(e) => Err(e),
        };
        let _ = weak.update_in(cx, |ws, _, cx| match res {
            Ok(()) => {
                ws.push_toast(strings::DESKTOP_IMAGE_SAVED, None, ToastTone::Success);
                if let Some(done) = on_done {
                    done(ws, SaveOutcome::Saved, cx);
                }
                cx.notify();
            }
            Err(e) => {
                fail(ws, strings::DESKTOP_IMAGE_WRITE_FAILED, &e, cx);
                if let Some(done) = on_done {
                    let msg = ws
                        .sanitize_toast_err(&e, cx)
                        .unwrap_or_else(|| strings::DESKTOP_IMAGE_WRITE_FAILED.to_owned());
                    done(ws, SaveOutcome::Failed(msg), cx);
                }
            }
        });
    })
    .detach();
}

/// Opens `url` in the in-app browser pane regardless of `always_external_links` or modifiers.
pub(crate) fn open_in_app(ws: &mut Ws, url: &str, window: &mut Window, cx: &mut WsCx<'_>) {
    let prev = (ws.browser_pane.url_invalid, ws.browser_pane.error);
    if browser_pane::submit_address(ws, url, Some(window), cx) == OpenLinkOutcome::Blocked {
        (ws.browser_pane.url_invalid, ws.browser_pane.error) = prev;
    }
}

/// Closes the menu, then runs `item`.
fn run(ws: &mut Ws, item: Item, window: &mut Window, cx: &mut WsCx<'_>) {
    let Some(menu) = ws.image_lightbox.menu.take() else {
        return;
    };
    cx.notify();
    match item {
        Item::OpenInApp | Item::OpenExternal => {
            let Some(url) = menu.address else { return };
            // The page opens behind the lightbox, so close it first.
            lightbox::close(ws, Some(window), cx);
            if item == Item::OpenInApp {
                open_in_app(ws, &url, window, cx);
            } else {
                browser_pane::open_external(ws, &url, cx);
            }
        }
        Item::CopyAddress => {
            if let Some(url) = menu.address {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
            }
        }
        Item::CopyImage => {
            if let Some(bytes) = menu.bytes {
                copy_image(ws, bytes, window, cx);
            }
        }
        Item::SaveAs => save_image(ws, menu, window, cx),
    }
}

/// Mounts the open menu and its click-away backdrop onto `root`.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &WsCx<'_>) -> Div {
    let Some(menu) = ws.image_lightbox.menu.as_ref() else {
        return root;
    };
    let (back_z, menu_z) = if ws.image_lightbox.open.is_some() {
        (MODAL_POPOVER - 1, MODAL_POPOVER)
    } else {
        (POPOVER_BACKDROP, POPOVER)
    };
    let mut backdrop = div()
        .id("image-menu-backdrop")
        .debug_selector(|| "image-menu-backdrop".to_owned())
        .absolute()
        .inset_0()
        .occlude();
    for button in [MouseButton::Left, MouseButton::Right] {
        let weak = cx.entity().downgrade();
        backdrop = backdrop.on_mouse_down(button, move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| {
                ws.image_lightbox.menu = None;
                cx.notify();
            });
        });
    }
    let mut surface = menu_surface(theme)
        .debug_selector(|| "image-menu".to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
    let items = menu.items();
    for (i, &item) in items.iter().enumerate() {
        let (id, label, icon) = item.view();
        if i > 0 && items[i - 1] == Item::OpenExternal {
            surface = surface.child(menu_separator(theme));
        }
        let (weak, weak_nav) = (cx.entity().downgrade(), cx.entity().downgrade());
        let row = menu_row(
            id,
            SharedString::new_static(label),
            Some(icon),
            false,
            theme,
        )
        .debug_selector(move || id.to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| run(ws, item, window, cx));
        });
        surface = surface.child(menu_nav::item(
            "image-menu",
            label,
            theme.floating_hover(),
            move |window, cx| {
                let _ = weak_nav.update(cx, |ws, cx| run(ws, item, window, cx));
            },
            row,
        ));
    }
    root.child(deferred_layer(backdrop, back_z))
        .child(deferred_anchored_menu(
            Anchor::TopLeft,
            menu.position,
            None,
            menu_nav::shell("image-menu", surface),
            menu_z,
        ))
}

#[cfg(test)]
#[path = "image_context_menu_tests.rs"]
mod tests;
