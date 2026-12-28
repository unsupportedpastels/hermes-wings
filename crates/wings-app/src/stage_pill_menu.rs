//! The agent chip's right-click menu, which hides the name (`store/chat-agent-chip.ts`).

use std::path::Path;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, Context, Deferred, Global, InteractiveElement, ParentElement,
    StatefulInteractiveElement, anchored, div, point,
};
use serde_json::{Map, Value};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::spacing;
use wings_ui::menu::{menu_row, menu_surface};
use wings_ui::{Theme, menu_nav, z_order};

use super::CHIP_HEIGHT_PX;
use crate::prefs;
use crate::workspace::WingsWorkspace as Ws;

/// `wings-prefs.json` key: the chip shows its face only, in every chat.
const COMPACT_KEY: &str = "chat_agent_chip_compact";
/// `sideOffset` of the menu.
const MENU_GAP_PX: f32 = 6.0;

struct Compact(bool);
impl Global for Compact {}

fn compact_at(path: Option<&Path>) -> bool {
    let saved = path.and_then(prefs::read_prefs_object);
    saved.is_some_and(|obj| obj.get(COMPACT_KEY) == Some(&Value::Bool(true)))
}

/// Reads the saved choice once, before the first chip is drawn.
pub(crate) fn load(cx: &mut App) {
    if !cx.has_global::<Compact>() {
        cx.set_global(Compact(compact_at(prefs::default_path().as_deref())));
    }
}

pub(crate) fn is_compact(cx: &App) -> bool {
    cx.try_global::<Compact>().is_some_and(|c| c.0)
}

/// Keeps the choice when the other preferences are saved.
pub(crate) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(saved) = prev.get(COMPACT_KEY).filter(|v| v.is_boolean()) {
        obj.insert(COMPACT_KEY.to_owned(), saved.clone());
    }
}

fn save(path: &Path, compact: bool) -> std::io::Result<()> {
    prefs::enqueue_key(path, COMPACT_KEY, Some(compact.into()))
}

pub(crate) fn toggle(ws: &mut Ws, cx: &mut Context<Ws>) {
    let compact = !is_compact(cx);
    ws.live.chip_menu = false;
    cx.set_global(Compact(compact));
    if let Some(path) = prefs::default_path()
        && let Err(err) = save(&path, compact)
    {
        eprintln!("hermes-wings: failed to save the agent chip: {err}");
    }
    // One choice for every window.
    cx.refresh_windows();
}

/// Opens the menu. The chip owns the click, so no other menu opens with it.
pub(super) fn open(ws: &mut Ws, cx: &mut Context<Ws>) {
    ws.live.chip_menu = true;
    cx.notify();
}

/// Closes the menu. Returns `true` when it was open.
pub(crate) fn dismiss(ws: &mut Ws, cx: &mut Context<Ws>) -> bool {
    let was = std::mem::take(&mut ws.live.chip_menu);
    if was {
        cx.notify();
    }
    was
}

/// Builds the open menu under the chip.
pub(super) fn render(ws: &Ws, theme: &Theme, cx: &Context<Ws>) -> Option<Deferred> {
    if !ws.live.chip_menu {
        return None;
    }
    let (away, pick, pick_nav) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
    let label = if is_compact(cx) {
        s::CHAT_AGENT_CHIP_SHOW_AGENT_NAME
    } else {
        s::CHAT_AGENT_CHIP_HIDE_AGENT_NAME
    };
    let row = menu_row("chat-agent-chip-name-toggle", label, None, false, theme)
        .debug_selector(|| "chat-agent-chip-name-toggle".to_owned())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = pick.update(cx, toggle);
        });
    let surface = menu_surface(theme)
        .on_mouse_down_out(move |_, _, cx| {
            let _ = away.update(cx, dismiss);
        })
        .child(menu_nav::item(
            "chat-agent-chip-menu",
            label,
            theme.floating_hover(),
            move |_, cx| {
                let _ = pick_nav.update(cx, toggle);
            },
            row,
        ));
    let below = spacing::PORTAL_SPACE_COMPACT + CHIP_HEIGHT_PX + MENU_GAP_PX;
    let place = anchored()
        .anchor(Anchor::TopLeft)
        .snap_to_window()
        .offset(point(px(spacing::PORTAL_SPACE_TIGHT), px(below)))
        .child(
            div()
                .occlude()
                .child(menu_nav::shell("chat-agent-chip-menu", surface)),
        );
    Some(z_order::deferred_layer(place, z_order::POPOVER))
}

#[cfg(test)]
pub(super) mod tests {
    use gpui::{Modifiers, MouseButton, VisualTestContext, WindowHandle};

    use super::*;

    /// The chip's right-click menu hides the name and brings it back.
    pub(in super::super) fn hides_and_shows_the_name(
        win: &WindowHandle<Ws>,
        vcx: &mut VisualTestContext,
        draw: fn(&mut VisualTestContext),
    ) {
        let chip = vcx.debug_bounds("chat-agent-chip").expect("chip");
        let right = |vcx: &mut VisualTestContext| {
            let at = vcx.debug_bounds("chat-agent-chip").expect("chip").center();
            vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            draw(vcx);
            vcx.debug_bounds("chat-agent-chip-name-toggle")
        };
        assert!(right(vcx).is_some());
        let closed = win.update(vcx, |ws, _, cx| dismiss(ws, cx));
        assert!(closed.expect("dismiss"));
        draw(vcx);
        assert!(vcx.debug_bounds("chat-agent-chip-name-toggle").is_none());
        for named in [false, true] {
            let row = right(vcx).expect("menu");
            assert!(row.top() > chip.bottom(), "below the chip");
            vcx.simulate_click(row.center(), Modifiers::none());
            draw(vcx);
            assert!(vcx.debug_bounds("chat-agent-chip-name-toggle").is_none());
            assert_eq!(vcx.debug_bounds("chat-agent-chip-name").is_some(), named);
            let width = vcx
                .debug_bounds("chat-agent-chip")
                .expect("chip")
                .size
                .width;
            assert_eq!(width == px(CHIP_HEIGHT_PX), !named);
        }
    }

    #[test]
    fn the_choice_is_saved_and_survives_other_preferences() {
        let dir = std::env::temp_dir().join(format!("wings-chip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("prefs.json");
        assert!(!compact_at(Some(&path)));
        save(&path, true).expect("saved");
        assert!(compact_at(Some(&path)));
        let prev = prefs::read_prefs_object(&path).expect("prefs");
        let mut next = Map::new();
        preserve(&prev, &mut next);
        assert_eq!(next.get(COMPACT_KEY), Some(&Value::Bool(true)));
        save(&path, false).expect("saved");
        assert!(!compact_at(Some(&path)));
        std::fs::remove_dir_all(&dir).expect("removed");
    }
}
