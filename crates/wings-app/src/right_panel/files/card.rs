//! Delivered documents use the same Files tool as Overview. Keep the path, owner and
//! button state with this mounted card, not with the application's selected agent.
pub(super) mod save;
use super::super::{self as panel, Scope};
use super::{Cx, Entry, Tool, Ws, api, is_local, markdown_links, preview::Content, warn};
use crate::globals::ProtocolClientGlobal;
use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, WeakEntity, Window,
    div, prelude::FluentBuilder,
};
use std::path::Path;
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_transcript::file_card::Source;
use wings_ui::{Theme, icon::icon, scale::px, tooltip::tooltip_view};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    scope: Scope,
    source: Source,
    raw: String,
    entry: Entry,
}

/// A file shown from its card, and what Hide goes back to.
#[derive(Clone)]
pub(super) struct Delivery {
    target: Target,
    /// Whether the Files tab was open, the tool in front and the one a hidden panel would show.
    before: (bool, Option<Tool>, Option<Tool>),
    /// The files it covers, the latest last; those of a card with their target.
    under: Vec<(Entry, Option<Target>)>,
}

fn resolve(raw: &str, cwd: Option<&str>) -> Option<String> {
    let mut path = raw.trim();
    // A source location may end in :line or :line:column. Never trim a drive letter.
    for _ in 0..2 {
        if let Some((file, line)) = path.rsplit_once(':')
            && !line.is_empty()
            && line.bytes().all(|b| b.is_ascii_digit())
            && file.len() > 1
        {
            path = file;
        }
    }
    if let Some((file, line)) = path.rsplit_once("#L")
        && line.parse::<u32>().is_ok()
    {
        path = file;
    }
    let decoded;
    if path
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
    {
        let url = path.split(['?', '#']).next()?;
        let native = markdown_links::strip_local_file_url(url)?;
        let lower = native.to_ascii_lowercase();
        if lower.contains("%2f") || lower.contains("%5c") {
            return None;
        }
        decoded = markdown_links::percent_decode_strict(native)?;
        path = &decoded;
    }
    if path.is_empty() || path.chars().any(char::is_control) || path.contains("://") {
        return None;
    }
    if path.starts_with(['/', '\\'])
        || path.starts_with("~/")
        || path == "~"
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Some(path.to_owned());
    }
    Some(api::join(cwd?, path))
}

fn raw_source(ws: &Ws, cx: &App, scope: &Scope, source: &Source) -> Option<String> {
    match source {
        Source::Link(href) => {
            for key in ["#media:", "#preview:", "#preview/"] {
                if let Some(raw) = href.strip_prefix(key) {
                    return markdown_links::percent_decode_strict(raw);
                }
            }
            if href
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
            {
                return Some(href.clone());
            }
            Some(markdown_links::percent_decode_strict(href).unwrap_or_else(|| href.clone()))
        }
        Source::Attachment(id) => {
            if let Some((row, idx)) = id
                .strip_prefix("row-")
                .and_then(|z| z.split_once("-media-"))
            {
                let (view, binding) = scope.view?;
                let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
                let tab = client
                    .tabs
                    .iter()
                    .find(|t| t.view_id == view && t.binding == binding)?;
                let key = row.parse::<u64>().ok()?;
                let row = tab.rows().iter().find(|r| r.key == key)?;
                return Some(row.media.get(idx.parse::<usize>().ok()?)?.src.clone());
            }
            if !ws.is_live_mode()
                && let Some(att) = ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .flat_map(|m| &m.attachments)
                    .find(|a| &a.id == id)
            {
                return Some(att.label.clone());
            }
            Some(id.clone())
        }
    }
}

impl Target {
    fn capture(ws: &Ws, cx: &App, source: Source) -> Self {
        let scope = Scope::capture(ws, cx);
        let raw = raw_source(ws, cx, &scope, &source).unwrap_or_default();
        let mut path = resolve(&raw, scope.cwd.as_deref()).unwrap_or_default();
        if !scope.remote
            && panel::otg::is_local_connection(ws)
            && (path == "~" || path.starts_with("~/"))
            && let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        {
            path = Path::new(&home)
                .join(path.get(2..).unwrap_or_default())
                .to_string_lossy()
                .into_owned();
        }
        let label = if path.is_empty() { &raw } else { &path };
        let name = label
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned();
        let entry = Entry {
            name,
            path,
            is_dir: false,
        };
        Self {
            scope,
            source,
            raw,
            entry,
        }
    }
    pub(super) fn current(&self, ws: &Ws, cx: &App) -> bool {
        ws.group_chats.active_room.is_none()
            && self.scope == Scope::capture(ws, cx)
            && match &self.source {
                Source::Link(href) => ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .any(|m| m.content.contains(href)),
                Source::Attachment(_) => {
                    raw_source(ws, cx, &self.scope, &self.source).as_ref() == Some(&self.raw)
                }
            }
    }
    fn shown<'a>(&self, ws: &'a Ws) -> Option<&'a super::preview::Shown> {
        let panel = &ws.browser_pane.tools;
        panel.files.preview.as_ref().filter(|p| {
            !p.draft
                && p.entry.path == self.entry.path
                && panel.scope() == Some(&self.scope)
                && panel.tabs().contains(&Tool::Files)
        })
    }
    /// The same file of the same chat, as `window` knows it. The window has a
    /// tab and a connection name where a pane has none.
    fn in_window(&self, window: &Ws, cx: &App) -> Option<Self> {
        let other = Self::capture(window, cx, self.source.clone());
        let same = other.scope.view.is_some() && other.scope.view == self.scope.view;
        (same && other.raw == self.raw).then_some(other)
    }
    fn shown_beside<'a>(&self, window: &'a Ws, cx: &App) -> Option<&'a super::preview::Shown> {
        self.in_window(window, cx)?.shown(window)
    }
    fn open(self, ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>) {
        if self.entry.path.is_empty() {
            return warn(
                ws,
                s::PREVIEW_UNAVAILABLE,
                Some(s::PREVIEW_MISSING_TARGET),
                cx,
            );
        }
        panel::follow_scope(ws, cx);
        let tools = &ws.browser_pane.tools;
        let had = tools.tabs().contains(&Tool::Files);
        let mut before = (had, tools.front(), tools.resume);
        panel::open(ws, Tool::Files, w, cx);
        let mut under = Vec::new();
        let files = &panel::state(ws).files;
        if let Some(shown) = files.preview.as_ref().filter(|p| had && !p.draft) {
            if let Some(delivery) = &shown.delivery {
                (before, under) = (delivery.before, delivery.under.clone());
            }
            under.retain(|(e, _)| e.path != self.entry.path && e.path != shown.entry.path);
            let target = shown.delivery.as_ref().map(|d| d.target.clone());
            under.push((shown.entry.clone(), target));
        }
        if !ws.shell.narrow.is_wide() {
            ws.shell.narrow.pin(wings_shell::narrow::Side::Right);
        }
        super::open_preview(ws, self.entry.clone(), cx);
        if let Some(shown) = panel::state(ws).files.preview.as_mut()
            && shown.entry == self.entry
            && !shown.draft
        {
            shown.delivery = Some(Delivery {
                target: self,
                before,
                under,
            });
        }
    }
}

/// Closes the file on screen and brings back what its card covered. Edits are asked about first.
pub(super) fn hide(ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>) {
    if super::edit::is_dirty(ws) {
        return super::edit::leave(ws, super::edit::Leave::Delivery, cx);
    }
    let files = &mut panel::state(ws).files;
    let Some(mut delivery) = files.preview.as_mut().and_then(|p| p.delivery.take()) else {
        // Opened in the tree, which stays.
        return super::preview::close(ws, cx);
    };
    if let Some((entry, target)) = delivery.under.pop() {
        files.selected = Some(entry.path.clone());
        super::preview::show(ws, entry, cx);
        if let Some(target) = target {
            delivery.target = target;
            if let Some(shown) = panel::state(ws).files.preview.as_mut() {
                shown.delivery = Some(delivery);
            }
            return;
        }
    } else if delivery.before.0 {
        super::preview::close(ws, cx);
    }
    let (had, front, resume) = delivery.before;
    let covering = ws.browser_pane.tools.front() == Some(Tool::Files);
    if !had {
        panel::close(ws, Tool::Files, w, cx);
    }
    if covering && front != Some(Tool::Files) {
        let layout = &mut panel::state(ws).layout;
        layout.front = front.filter(|t| layout.tabs.contains(t));
        let resume = resume.filter(|t| layout.tabs.contains(t));
        panel::state(ws).resume = resume;
        ws.restore_root_focus(Some(w), cx);
        panel::remember(ws, cx);
        cx.notify();
    }
}

/// Keeps a delivered preview bound to the same view when its chat folder arrives on resume.
pub(super) fn adopt_folder(ws: &mut Ws, scope: &Scope) {
    if let Some(delivery) = panel::state(ws)
        .files
        .preview
        .as_mut()
        .and_then(|p| p.delivery.as_mut())
        && delivery.target.scope.same_delivery_binding(scope)
    {
        delivery.target.scope.cwd.clone_from(&scope.cwd);
    }
}

pub(super) fn is_delivery_for(shown: &super::preview::Shown, scope: Option<&Scope>) -> bool {
    shown
        .delivery
        .as_ref()
        .zip(scope)
        .is_some_and(|(d, s)| d.target.scope == *s)
}

pub(super) fn retire(ws: &mut Ws, cx: &App) {
    let Some(shown) = ws.browser_pane.tools.files.preview.as_ref() else {
        return;
    };
    let delivery = shown.delivery.as_ref().filter(|_| !shown.holds_edits());
    let Some(target) = delivery.map(|d| &d.target) else {
        return;
    };
    let loading = matches!(shown.content, Content::Loading);
    if !target.scope.still_shown(ws) || (loading && !target.current(ws, cx)) {
        panel::state(ws).files.preview = None;
    } else if loading
        && target.scope.target(ws, cx).is_none()
        && let Some(shown) = panel::state(ws).files.preview.as_mut()
    {
        shown.content = Content::Failed(panel::view::OFFLINE.to_owned());
    }
}

pub(crate) fn open_attachment(ws: &mut Ws, id: String, w: &mut Window, cx: &mut Cx<'_>) {
    if ws.group_chats.active_room.is_some() {
        return warn(ws, s::PREVIEW_UNAVAILABLE, None, cx);
    }
    Target::capture(ws, cx, Source::Attachment(id)).open(ws, w, cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Local {
    File,
    Folder,
    Missing,
}
#[derive(Default)]
struct Buttons {
    local: Option<Local>,
    saving: bool,
    saved: bool,
}

#[derive(IntoElement)]
struct Card {
    id: String,
    source: Source,
    theme: Theme,
    workspace: WeakEntity<Ws>,
}

pub(crate) fn renderer(cx: &Cx<'_>) -> impl Fn(String, Source, Theme) -> AnyElement + use<> {
    let weak = cx.weak_entity();
    move |id, source, theme| {
        Card {
            id,
            source,
            theme,
            workspace: weak.clone(),
        }
        .into_any_element()
    }
}

fn window_of(ws: &Ws) -> Option<Entity<Ws>> {
    ws.chat_owner.as_ref()?.window.upgrade()
}

/// Who carries out a click: the window, once the pane of the card is in front.
fn acting(weak: &WeakEntity<Ws>, target: &Target, cx: &App) -> Option<(WeakEntity<Ws>, Target)> {
    let card = weak.upgrade()?;
    let pane = card.read(cx);
    let Some(window) = window_of(pane) else {
        return Some((weak.clone(), target.clone()));
    };
    if !pane.chat_current(cx) || !target.current(pane, cx) {
        return None;
    }
    let target = target.in_window(window.read(cx), cx)?;
    Some((window.downgrade(), target))
}

/// What the cards of a pane show of the window's panel. A pane is drawn from
/// its last picture until this changes.
pub(crate) fn panel_mark(ws: &Ws) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let tools = &ws.browser_pane.tools;
    let shown = tools.files.preview.as_ref();
    let shown = shown.filter(|p| !p.draft && tools.tabs().contains(&Tool::Files));
    let mut hash = DefaultHasher::new();
    shown
        .map(|p| {
            (
                &p.entry.path,
                matches!(p.content, Content::Loading),
                tools.scope(),
            )
        })
        .hash(&mut hash);
    hash.finish()
}

fn classify(path: &str, ui: &Entity<Buttons>, window: &mut Window, cx: &mut App) {
    // Do not probe a UNC path, including mixed separators, while scrolling.
    if !Path::new(path).is_absolute()
        || path
            .as_bytes()
            .get(..2)
            .is_some_and(|b| b.iter().all(|c| matches!(c, b'/' | b'\\')))
    {
        return;
    }
    let path = path.to_owned();
    let weak = ui.downgrade();
    window
        .spawn(cx, async move |cx| {
            let local = super::run_off_thread("wings-file-kind", move || {
                match std::fs::symlink_metadata(path) {
                    Ok(meta) if meta.is_dir() => Some(Local::Folder),
                    Ok(meta) if meta.is_file() => Some(Local::File),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Local::Missing),
                    _ => None,
                }
            })
            .await
            .flatten();
            let _ = cx.update(|w, cx| {
                let _ = weak.update(cx, |ui, _| ui.local = local);
                w.refresh();
            });
        })
        .detach();
}

/// Least width of a card's icon and file name.
const NAME_MIN_W: f32 = 120.0;

impl RenderOnce for Card {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(root) = self.workspace.upgrade() else {
            return div().into_any_element();
        };
        let ws = root.read(cx);
        let target = Target::capture(ws, cx, self.source);
        // A split pane has no right panel. Ask the one of its window.
        let window_ws = window_of(ws);
        let shown = match &window_ws {
            Some(window) => target.shown_beside(window.read(cx), cx),
            None => target.shown(ws),
        };
        let opening = shown.is_some_and(|p| matches!(p.content, Content::Loading));
        let hide = shown.is_some();
        let t = self.theme;
        let local_host = !target.scope.remote && panel::otg::is_local_connection(ws);
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        (
            ws.composer_input.entity_id(),
            &target.scope,
            &target.source,
            &target.raw,
            local_host,
        )
            .hash(&mut hash);
        let key = SharedString::from(format!("{}-{}", self.id, hash.finish()));
        let mut new = false;
        let ui = window.use_keyed_state(key.clone(), cx, |_, _| {
            new = true;
            Buttons::default()
        });
        if new && local_host {
            classify(&target.entry.path, &ui, window, cx);
        }
        let Buttons {
            local,
            saving,
            saved,
        } = *ui.read(cx);
        let left = match local {
            Some(Local::File | Local::Folder) => (
                "filecard-reveal",
                s::FILE_MENU_REVEAL_FILE_MANAGER,
                Icon::FolderOpen,
            ),
            _ if saved => (
                "filecard-saved",
                s::FILE_MENU_DOWNLOAD_SAVED,
                Icon::Download,
            ),
            _ => ("filecard-download", s::FILE_MENU_DOWNLOAD, Icon::Download),
        };
        let right = if opening {
            ("filecard-opening", s::PREVIEW_OPENING)
        } else if hide {
            ("filecard-hide", s::PREVIEW_HIDE)
        } else if local == Some(Local::Missing) {
            ("filecard-unavailable", s::PREVIEW_UNAVAILABLE)
        } else {
            ("filecard-open", s::PREVIEW_OPEN_PREVIEW)
        };
        let button = |id: &'static str,
                      label: &'static str,
                      glyph: Option<Icon>,
                      disabled: bool|
         -> Stateful<Div> {
            let (weak, target, ui) = (self.workspace.clone(), target.clone(), ui.clone());
            let activate = move |w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let Some((weak, target)) = acting(&weak, &target, cx) else {
                    return;
                };
                let _ = weak.update(cx, |ws, cx| {
                    if !target.current(ws, cx) {
                        return;
                    }
                    if glyph.is_some() {
                        match local {
                            Some(Local::Folder) if is_local(ws) => {
                                cx.open_with_system(&super::shell_path(&target.entry.path))
                            }
                            Some(Local::File | Local::Folder) => {
                                super::reveal(ws, &target.entry, cx)
                            }
                            _ => save::download(ws, target.clone(), ui.clone(), w, cx),
                        }
                    } else if hide && target.shown(ws).is_some() {
                        self::hide(ws, w, cx);
                    } else if local == Some(Local::Missing) {
                        warn(
                            ws,
                            s::PREVIEW_UNAVAILABLE,
                            Some(s::PREVIEW_MISSING_TARGET),
                            cx,
                        );
                    } else if !hide {
                        target.clone().open(ws, w, cx);
                    }
                });
            };
            let keys = activate.clone();
            div()
                .id(id)
                .role(gpui::Role::Button)
                .debug_selector(move || id.to_owned())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_hairline())
                .bg(t.stage().opacity(0.4))
                .px(px(8.))
                .py(px(4.))
                .text_size(px(11.2))
                .line_height(px(16.))
                .font_weight(Theme::weight_medium())
                .text_color(t.text_secondary())
                .aria_label(label)
                .when(disabled, |e| e.opacity(0.5))
                .when(!disabled, |e| {
                    e.tab_index(0)
                        .focus_visible(|s| s.border_color(t.border_strong()))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.control_hover()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, w, cx| activate(w, cx))
                        .on_key_down(move |ev, w, cx| {
                            if !ev.is_held
                                && !ev.keystroke.modifiers.modified()
                                && matches!(ev.keystroke.key.as_str(), "enter" | "space")
                            {
                                keys(w, cx);
                            }
                        })
                })
                .children(glyph.map(|g| icon(g, 12., t.text_secondary())))
                .child(label)
        };
        let tip = target.raw.clone();
        let glyph = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(px(6.))
            .bg(t.badge_neutral_fill())
            .child(icon(Icon::Monitor, 14., t.text_secondary()));
        let name = div()
            .id("name")
            .debug_selector(|| "filecard-name".to_owned())
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(12.48))
            .font_weight(Theme::weight_medium())
            .text_color(t.text_primary())
            .tooltip(move |_, cx| tooltip_view(tip.clone(), t, cx))
            .child(target.entry.name.clone());
        let buttons = div()
            .flex_none()
            .max_w_full()
            .flex()
            .gap(px(8.))
            .child(button(
                left.0,
                left.1,
                Some(left.2),
                saving || (local.is_some() && opening),
            ))
            .when(local != Some(Local::Folder), |row| {
                row.child(button(right.0, right.1, None, opening))
            });
        div()
            .id(key)
            .debug_selector(|| "transcript-file-attachment-card".to_owned())
            .w_full()
            .max_w(px(640.))
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border_hairline())
            .bg(t.card_inline().opacity(0.55))
            .px(px(10.))
            .py(px(6.))
            .child(
                // The buttons take a line of their own before the name gets too short to read.
                div()
                    .flex_1()
                    .min_w(px(NAME_MIN_W))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(glyph)
                    .child(name),
            )
            .child(buttons)
            .into_any_element()
    }
}
