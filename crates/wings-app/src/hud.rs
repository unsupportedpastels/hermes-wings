//! The panel is another presentation of one workspace, not another workspace.
//! Keep its editor, view ID, transport, queue, pending uploads and event pump alive.
//! The owner remains the only root seen by normal-window enumeration and persistence.
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_glue as groups;
use gpui::{
    App, AppContext, Context, Entity, EntityId, Global, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Task,
    Window, WindowBackgroundAppearance, WindowDecorations, WindowHandle, WindowKind, WindowOptions,
    div, prelude::FluentBuilder, size,
};
use std::{path::PathBuf, rc::Rc, time::Duration};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_platform::hud::{Panel, Rect};
use wings_shell::model::{CommandItem, NavDestination};
use wings_shell::tab_bar::CMD_VIEW_HUD;
use wings_ui::scale::px;

#[path = "hud/body.rs"]
mod body;
#[path = "hud/geometry.rs"]
mod geometry;
#[cfg(test)]
#[path = "hud/socket_tests.rs"]
mod socket;
#[cfg(test)]
#[path = "hud/split_tests.rs"]
mod split;

struct Active {
    owner: EntityId,
    main: WindowHandle<Ws>,
    hud: WindowHandle<Hud>,
    _closed: Subscription,
}
impl Global for Active {}
struct Opening;
impl Global for Opening {}

pub(crate) fn owns(cx: &Context<Ws>) -> bool {
    cx.try_global::<Active>()
        .is_some_and(|a| a.owner == cx.entity_id())
}

pub(crate) fn hides(win: gpui::AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<Active>()
        .is_some_and(|a| a.main.window_id() == win.window_id())
}

/// Restores the owner window when the HUD is hiding it so a modal prompt is visible.
pub(crate) fn reveal_owner(win: gpui::AnyWindowHandle, cx: &mut App) {
    let Some((main, hud)) = cx
        .try_global::<Active>()
        .filter(|a| a.main.window_id() == win.window_id())
        .map(|a| (a.main, a.hud))
    else {
        return;
    };
    if let Ok(Some(host)) = hud.read_with(cx, |h, _| h.host.clone()) {
        let _ = main.update(cx, |_, w, _| host.visibility(w, true));
    }
    let _ = hud.update(cx, |_, w, _| w.remove_window());
}

#[cfg(test)]
pub(crate) fn owns_any_for_test(cx: &App) -> bool {
    cx.has_global::<Active>()
}

/// Never execute a tab-close or navigation command against the hidden shell.
pub(crate) fn refuses(id: &str, w: &Window) -> bool {
    let chat = id.starts_with("composer.") || id.starts_with("conversation.");
    is_hud(w) && !chat && id != "view.toggleHud"
}

/// Whether someone sees this chat: in its window, or in the panel while the
/// window behind it is hidden. Its clocks and reads must go on then.
pub(crate) fn seen(ws: &Ws, w: &Window, cx: &Context<Ws>) -> bool {
    seen_when(ws, w.is_visible(), cx)
}

/// Whether the person types into this window, or into the panel in its place.
pub(crate) fn focused(w: &Window, cx: &Context<Ws>) -> bool {
    w.is_window_active()
        || cx
            .try_global::<Active>()
            .is_some_and(|a| a.owner == cx.entity_id() && cx.active_window() == Some(a.hud.into()))
}

/// [`seen`] for a window that has just become `visible` or not. Whatever asks
/// after a reply and whatever asks on a clock must agree, or they never rest.
pub(crate) fn seen_when(ws: &Ws, visible: bool, cx: &Context<Ws>) -> bool {
    let owner = ws.chat_owner.as_ref();
    let root = owner.map_or_else(|| cx.entity_id(), |o| o.window.entity_id());
    visible || cx.try_global::<Active>().is_some_and(|a| a.owner == root)
}

/// The hidden root and the panel lease the same entity; they are never siblings.
pub(crate) fn origin(win: gpui::AnyWindowHandle, cx: &App) -> gpui::AnyWindowHandle {
    cx.try_global::<Active>()
        .filter(|a| a.hud.window_id() == win.window_id())
        .map_or(win, |a| a.main.into())
}
pub(crate) fn is_hud(w: &Window) -> bool {
    w.window_handle().downcast::<Hud>().is_some()
}

fn eligible(ws: &Ws) -> bool {
    ws.shell.active_nav == NavDestination::Chats
        && !ws.show_connect()
        && !groups::has_active_room(ws)
}

pub(crate) fn offer(ws: &mut Ws, cx: &mut App) {
    if !eligible(ws) {
        return;
    }
    crate::keymap_glue::prepare_hud(cx);
    if crate::keymap_glue::is_available("view.toggleHud", cx) {
        ws.shell
            .commands
            .push(CommandItem::new(CMD_VIEW_HUD, s::TITLEBAR_ENTER_HUD));
    }
}

pub(crate) fn toggle(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>) -> bool {
    if let Some(active) = cx.try_global::<Active>() {
        let hud = active.hud;
        cx.defer(move |cx| {
            let _ = hud.update(cx, |_, w, _| w.remove_window());
        });
        return true;
    }
    if !eligible(ws) || !crate::keymap_run::chat_clear(ws) {
        return false;
    }
    let Some(owner) = w.window_handle().downcast::<Ws>() else {
        return false;
    };
    let panel = Panel::open(w);
    if !cfg!(test) && panel.is_none() {
        return false;
    }
    let scale = w.scale_factor();
    let path = crate::window_bounds::persistence_enabled_for(&ws.options)
        .then(crate::window_bounds::default_path)
        .flatten()
        .map(|p| p.with_file_name("hud-state.json"));
    cx.defer(move |cx| open(owner, panel, scale, path, cx));
    true
}

fn open(
    owner: WindowHandle<Ws>,
    mut panel: Option<Panel>,
    scale: f32,
    path: Option<PathBuf>,
    cx: &mut App,
) {
    if cx.has_global::<Active>() || cx.has_global::<Opening>() {
        return;
    }
    let Ok(entity) = owner.entity(cx) else { return };
    if !eligible(entity.read(cx)) {
        return;
    }
    let id = entity.entity_id();
    let rect = geometry::initial(panel.as_ref(), scale, path.as_deref(), cx);
    let opts = WindowOptions {
        window_bounds: Some(geometry::bounds(rect)),
        titlebar: None,
        focus: true,
        show: true,
        is_resizable: false,
        is_minimizable: false,
        kind: if cfg!(windows) {
            WindowKind::PopUp
        } else if cfg!(target_os = "macos") {
            WindowKind::Floating
        } else {
            WindowKind::Normal
        },
        window_decorations: Some(WindowDecorations::Client),
        window_background: WindowBackgroundAppearance::Transparent,
        window_min_size: Some(size(geometry::MIN[0].into(), geometry::MIN[1].into())),
        ..Default::default()
    };
    cx.set_global(Opening);
    let task = cx.open_window(opts, move |w, cx| {
        w.set_window_title(s::TITLEBAR_ENTER_HUD);
        if let Some(p) = panel.as_ref() {
            p.place(w, rect, w.scale_factor(), true);
        }
        let (tx, rx) = async_channel::bounded(1);
        let registered = panel.as_mut().is_some_and(|p| {
            p.register(move || {
                let _ = tx.try_send(());
            })
        });
        entity.update(cx, |ws, cx| ws.focus_composer(w, cx));
        cx.new(|cx: &mut Context<Hud>| {
            cx.observe(&entity, |_, _, cx| cx.notify()).detach();
            let snap = registered.then(|| {
                cx.spawn_in(w, async move |hud, cx| {
                    while rx.recv().await.is_ok() {
                        if hud
                            .update_in(cx, |hud, w, cx| hud.reposition(true, w, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            });
            cx.observe_window_activation(w, |this, w, cx| {
                this.drag = None;
                if w.is_window_active() {
                    this.grace = None;
                } else {
                    this.hold(cx);
                }
                cx.notify();
            })
            .detach();
            let host = panel.take().map(Rc::new);
            Hud {
                owner: entity,
                host,
                rect,
                path,
                drag: None,
                _snap: snap,
                save: None,
                grace: None,
                held: false,
                clip: Default::default(),
                front: None,
            }
        })
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            cx.remove_global::<Opening>();
            if let Ok(hud) = result {
                if owner.entity(cx).is_ok() {
                    revealed(owner, id, hud, cx);
                } else {
                    let _ = hud.update(cx, |_, w, _| w.remove_window());
                }
            }
        });
    })
    .detach();
}
fn revealed(owner: WindowHandle<Ws>, id: EntityId, hud: WindowHandle<Hud>, cx: &mut App) {
    let Ok(host) = hud.read_with(cx, |hud, _| hud.host.clone()) else {
        return;
    };
    let restore = host.clone();
    let closed = cx.on_window_closed(move |cx, closed| {
        if closed == owner.window_id() {
            cx.defer(move |cx| {
                let _ = hud.update(cx, |_, w, _| w.remove_window());
            });
        } else if closed == hud.window_id() {
            cx.remove_global::<Active>();
            let host = restore.clone();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |ws, w, cx| {
                    if let Some(panel) = host {
                        panel.visibility(w, true);
                    }
                    w.activate_window();
                    ws.focus_composer(w, cx);
                    crate::workspace::cached_panes::redraw_chat(ws, cx);
                    if let Some(pane) = ws.front_pane(cx) {
                        pane.update(cx, |chat, cx| {
                            crate::workspace::cached_panes::redraw_chat(chat, cx);
                            cx.notify();
                        });
                    }
                    cx.notify();
                });
            });
        }
    });
    cx.set_global(Active {
        owner: id,
        main: owner,
        hud,
        _closed: closed,
    });
    let _ = owner.update(cx, |_, w, cx| {
        if let Some(panel) = host {
            panel.visibility(w, false);
        }
        cx.notify();
    });
    let _ = hud.update(cx, |_, w, cx| {
        w.activate_window();
        cx.notify();
    });
}

struct Hud {
    owner: Entity<Ws>,
    host: Option<Rc<Panel>>,
    rect: Rect,
    path: Option<PathBuf>,
    drag: Option<geometry::Drag>,
    _snap: Option<Task<()>>,
    save: Option<Task<()>>,
    grace: Option<Task<()>>,
    held: bool,
    clip: Rc<std::cell::Cell<Option<u16>>>,
    /// The split pane on show. It is a view of its own, so the owner's
    /// notifications do not cover it.
    front: Option<(EntityId, Subscription)>,
}
impl Drop for Hud {
    fn drop(&mut self) {
        if self.save.is_some()
            && let Some(path) = &self.path
        {
            geometry::save(path, self.rect);
        }
    }
}
impl Hud {
    /// Another pane came to the front behind the panel: draw and type there.
    fn follow(&mut self, w: &Window, cx: &mut Context<Self>) -> Option<Entity<Ws>> {
        let front = self.owner.read(cx).front_pane(cx);
        let id = front.as_ref().map(Entity::entity_id);
        if self.front.as_ref().map(|(id, _)| *id) != id {
            self.front = front
                .as_ref()
                .map(|p| (p.entity_id(), cx.observe(p, |_, _, cx| cx.notify())));
            let owner = self.owner.clone();
            w.defer(cx, move |w, cx| {
                owner.update(cx, |ws, cx| ws.focus_composer(w, cx));
            });
        }
        front
    }
    fn hold(&mut self, cx: &mut Context<Self>) {
        self.grace = Some(cx.spawn(async |hud, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1100))
                .await;
            let _ = hud.update(cx, |hud, cx| {
                hud.grace = None;
                cx.notify();
            });
        }));
    }
    fn place(&mut self, b: Rect, w: &Window, cx: &mut Context<Self>) {
        let Some(panel) = self.host.as_ref() else {
            return;
        };
        if self.rect == b {
            return;
        }
        self.rect = b;
        panel.place(w, b, w.scale_factor(), false);
        if self.path.is_some() {
            self.save = Some(cx.spawn(async |hud, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let _ = hud.update(cx, |hud, _| {
                    if let Some(path) = &hud.path {
                        geometry::save(path, hud.rect);
                    }
                    hud.save = None;
                });
            }));
        }
    }
    fn reposition(&mut self, snap: bool, w: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        let Some(p) = host.pointer(w.scale_factor()) else {
            return;
        };
        let area = geometry::nearest(&geometry::areas(Some(host), cx), p);
        let rect = if snap {
            geometry::snap(area, p, self.rect, wings_ui::scale::interface_scale())
        } else {
            geometry::default(area)
        };
        self.drag = None;
        self.place(rect, w, cx);
    }
    fn begin(&mut self, edge: [i8; 2], w: &Window, cx: &mut Context<Self>) {
        self.drag = self
            .host
            .as_ref()
            .and_then(|p| geometry::Drag::begin(w, p, self.rect, edge));
        cx.stop_propagation();
    }
    // A fast outward resize can leave the window in a single motion. The
    // pressed pointer is still captured by the OS, but no element is hovered.
    fn drag_listener(&self, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        gpui::canvas(
            |_, _, _| {},
            move |_, (), w, _| {
                w.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, w, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = weak.update(cx, |hud, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            hud.drag = None;
                            return;
                        }
                        if let Some(d) = hud.drag
                            && let Some(p) =
                                hud.host.as_ref().and_then(|h| h.pointer(w.scale_factor()))
                        {
                            hud.place(d.apply(p), w, cx);
                        }
                    });
                });
            },
        )
        .size_0()
    }
    fn bar(&self, cx: &Context<Self>) -> gpui::Div {
        let theme = self.owner.read(cx).theme;
        let button = |id: &'static str, icon, label: &'static str| {
            wings_ui::controls::icon_button(id, icon, 14., 24., &theme)
                .debug_selector(move || id.into())
                .tooltip(move |_, cx| wings_ui::tooltip::tooltip_view(label, theme, cx))
        };
        let grip = div()
            .id("hud-move")
            .debug_selector(|| "hud-move".into())
            .flex_1()
            .h_full()
            .flex()
            .justify_center()
            .items_center()
            .cursor(gpui::CursorStyle::OpenHand)
            .child(
                div()
                    .w(px(42.))
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(theme.text_muted().opacity(0.4)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|hud, _, w, cx| hud.begin([0, 0], w, cx)),
            );
        div()
            .w_full()
            .h(px(24.))
            .flex_none()
            .flex()
            .items_center()
            .pl(px(48.))
            .child(grip)
            .child(
                button("hud-reset", Icon::Undo, s::TITLEBAR_RESET_HUD_LAYOUT)
                    .on_click(cx.listener(|hud, _, w, cx| hud.reposition(false, w, cx))),
            )
            .child(
                button("hud-exit", Icon::AppWindows, s::TITLEBAR_EXIT_HUD)
                    .on_click(|_, w, _| w.remove_window()),
            )
    }
}
impl Render for Hud {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let front = self.follow(w, cx);
        let theme = self.owner.read(cx).theme;
        let ws = front.as_ref().unwrap_or(&self.owner).read(cx);
        let held = ws.workspace.transcript.busy
            || ws.workspace.composer.busy
            || ws
                .workspace
                .transcript
                .messages
                .iter()
                .any(|m| m.approval.is_some() || m.clarify.is_some());
        if self.held && !held && !w.is_window_active() {
            self.hold(cx);
        }
        self.held = held;
        let show = w.is_window_active() || held || self.grace.is_some();
        let bar = self.bar(cx);
        let chat = self.owner.update(cx, |ws, cx| {
            body::render(ws, show, self.clip.clone(), w, cx)
        });
        div()
            .id("floating-chat")
            .size_full()
            .flex()
            .flex_col()
            .p(px(5.))
            .rounded(px(16.))
            .overflow_hidden()
            // The main window's artwork and glass are not drawn here.
            .when(show, |el| el.bg(theme.stage()))
            .child(bar.bg(theme.stage()))
            .child(chat)
            .capture_any_mouse_down(cx.listener(|hud, e: &gpui::MouseDownEvent, w, cx| {
                if e.button != MouseButton::Left {
                    return;
                }
                let side = |p: gpui::Pixels, s: gpui::Pixels| {
                    if p < px(6.) {
                        -1
                    } else if p > s - px(6.) {
                        1
                    } else {
                        0
                    }
                };
                let size = w.viewport_size();
                let edge = [
                    side(e.position.x, size.width),
                    side(e.position.y, size.height),
                ];
                if edge != [0, 0] || (cfg!(target_os = "linux") && e.modifiers.control) {
                    hud.begin(edge, w, cx);
                }
            }))
            .child(self.drag_listener(cx))
            .capture_any_mouse_up(cx.listener(|hud, _, _, _| hud.drag = None))
    }
}
