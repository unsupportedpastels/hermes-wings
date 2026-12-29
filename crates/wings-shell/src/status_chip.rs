//! What every status bar item shares: a tip, a place in the Tab order and a focus ring
//! (`statusbar-controls.tsx`, `portal-status-bar.css:97-101`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use wings_ui::scale::{design, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    App, Bounds, BoxShadow, ClickEvent, Div, FontFeatures, Hsla, InteractiveElement, IntoElement,
    ParentElement, Pixels, Role, Stateful, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder,
};
use wings_i18n::generated::{get, strings as s};
use wings_i18n::text;
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use crate::chip_menu::ChipMenuKind;
use crate::model::{CacheMiss, ShellAction, ShellActionHandler, StatusBarModel};
use crate::status_bar::status_bar_items::{StatusItemSlot, prompt_cache_glyph};
use crate::status_bar::{STATUS_BAR_ITEMS, status_chip};

/// Shared OpenType `tnum` features so digits keep equal width even in proportional fonts.
pub(crate) fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&TNUM))
}

/// Makes `chip` a Tab stop called `name` with a ring inside its edge, and gives it `tip`. The ring is a shadow,
/// so it neither moves the chip nor loses its sides where the strip is cut off.
pub(crate) fn reachable(
    chip: Stateful<Div>,
    name: &'static str,
    tip: Option<String>,
    theme: &Theme,
) -> Stateful<Div> {
    let tip_theme = *theme;
    let ring = BoxShadow {
        color: theme.focus_ring(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(spacing::PORTAL_FOCUS_RING_WIDTH),
        inset: true,
    };
    chip.role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .focus_visible(move |st| st.shadow(vec![ring]))
        .when_some(tip, |el, tip| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                crate::nav_rail::text_tooltip(tip.clone(), tip_theme, cx)
            })
        })
}

/// Wraps a chip that opens `kind`'s menu, which hangs from the chip's own corner however it was
/// opened.
pub(crate) fn opens_menu(
    chip: Stateful<Div>,
    kind: ChipMenuKind,
    on_action: &ShellActionHandler,
) -> Div {
    let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let (seen, handler) = (Rc::clone(&bounds), on_action.clone());
    let click = move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        let at = bounds.get().map_or_else(
            || event.position(),
            |b| match kind {
                ChipMenuKind::Workspace => b.origin,
                ChipMenuKind::Approval | ChipMenuKind::Resources | ChipMenuKind::PromptCache => {
                    b.top_right()
                }
            },
        );
        let at = (design(at.x), design(at.y));
        handler(ShellAction::OpenChipMenu(kind, at), window, cx);
    };
    let shrinks = kind == ChipMenuKind::Workspace;
    div()
        .flex()
        .map(|el| {
            // The folder is the one chip that gives way in a narrow window.
            if shrinks {
                el.min_w_0().flex_shrink(1.0)
            } else {
                el.flex_none()
            }
        })
        .on_children_prepainted(move |children, _, _| seen.set(children.first().copied()))
        .child(chip.cursor_pointer().on_click(click).into_any_element())
}

/// The empty `context-usage` chip.
pub(crate) fn context_chip(theme: &Theme, fg: Hsla) -> Stateful<Div> {
    let chip = status_chip(theme, fg)
        .id("portal-status-bar-context-usage")
        .debug_selector(|| "portal-status-bar-context-usage".to_owned());
    reachable(chip, slot_name(StatusItemSlot::ContextUsage), None, theme)
}

/// What a chip is called: the same words its row in the bar's menu has.
pub(crate) fn slot_name(slot: StatusItemSlot) -> &'static str {
    let item = STATUS_BAR_ITEMS.iter().find(|item| item.id == slot.id());
    item.map_or(slot.id(), |item| item.label)
}

/// The tip of a chip whose text alone does not say what it means.
pub(crate) fn slot_tip(slot: StatusItemSlot, model: &StatusBarModel) -> Option<String> {
    let text = match slot {
        StatusItemSlot::WorkspaceCwd if model.cwd_is_home => s::SIDEBAR_PROJECTS_HOME.to_owned(),
        StatusItemSlot::WorkspaceCwd => return model.cwd.as_deref().map(display_path),
        StatusItemSlot::CacheHitRate => s::SHELL_STATUSBAR_CACHE_HIT_RATE_TITLE.to_owned(),
        StatusItemSlot::PromptCache => return prompt_cache_tip(model),
        StatusItemSlot::TokensPerSecond => s::SHELL_STATUSBAR_TOKENS_PER_SECOND_TITLE.to_owned(),
        StatusItemSlot::SessionTimer => s::SHELL_STATUSBAR_FOCUSED_SINCE_TITLE.to_owned(),
        StatusItemSlot::ApprovalMode if model.approvals_per_agent => {
            s::SHELL_APPROVAL_MODE_PER_PROFILE_DESCRIPTION.to_owned()
        }
        StatusItemSlot::ApprovalMode => {
            let mode = model.mode_label.as_deref()?.trim();
            format!("{}: {mode}", s::SHELL_APPROVAL_MODE_TITLE)
        }
        _ => return None,
    };
    Some(text)
}

/// What a cold cache costs, then the chat's last miss. The panel adds the full breakdown.
fn prompt_cache_tip(model: &StatusBarModel) -> Option<String> {
    let miss = model.cache_miss.as_deref();
    let cold = !model.cache_live && (miss.is_none() || prompt_cache_glyph(model).is_some());
    let cold = cold.then(|| s::SHELL_STATUSBAR_PROMPT_CACHE_COLD_TITLE.to_owned());
    let lines: Vec<_> = cold
        .into_iter()
        .chain(miss.into_iter().flat_map(miss_lines))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The last miss with its probable cause, and how many there were
/// (`prompt-cache-statusbar.tsx` `PromptCacheMissPanel`).
fn miss_lines(miss: &CacheMiss) -> Vec<String> {
    let unreported = miss.observed == "unreported";
    let counted = miss.expected > 0 || miss.surprises > 0;
    let mut lines = Vec::with_capacity(3);
    if unreported {
        lines.push(miss_unreported(miss).to_owned());
    }
    if let Some(last) = &miss.last {
        let heading = s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_HEADING;
        lines.push(format!("{heading}: {}", miss_reason(last)));
    } else if !unreported {
        lines.push(s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_NONE.to_owned());
    }
    if counted {
        let (expected, surprises) = (miss.expected.to_string(), miss.surprises.to_string());
        let counts = [("expected", &*expected), ("surprises", &*surprises)];
        lines.push(text("shell.statusbar.promptCache.missCounts", &counts));
    }
    lines
}

pub(crate) fn miss_unreported(miss: &CacheMiss) -> &'static str {
    if miss.expected > 0 || miss.surprises > 0 || miss.last.is_some() {
        s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_REPLY_UNREPORTED
    } else {
        s::SHELL_STATUSBAR_PROMPT_CACHE_MISS_UNREPORTED
    }
}

pub(crate) fn miss_reason(last: &wings_protocol::core::status::CacheMissReport) -> String {
    let named = |group: &str, word: &str| {
        let known = get(&format!("shell.statusbar.promptCache.{group}.{word}"));
        known.unwrap_or(word).to_owned()
    };
    [
        named("missCause", &last.cause),
        named("missConfidence", &last.confidence),
    ]
    .into_iter()
    .filter(|w| !w.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// A folder as people read it: forward slashes, and the home folder as `~`.
pub(crate) fn display_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let drive = path.as_bytes().get(1) == Some(&b':');
    let rest = if drive { &path[2..] } else { path.as_str() };
    ["/home/", "/Users/"]
        .into_iter()
        .find_map(|home| rest.strip_prefix(home))
        .filter(|rest| !rest.is_empty())
        .map_or_else(
            || path.clone(),
            |rest| {
                rest.find('/')
                    .map_or("~".to_owned(), |i| format!("~{}", &rest[i..]))
            },
        )
}

/// Names a button's action with its current shortcut.
pub(crate) fn with_shortcut(label: &str, action: &str) -> String {
    wings_ui::shortcuts::hint(action)
        .map_or_else(|| label.to_owned(), |keys| format!("{label} {keys}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_read_the_same_on_every_system() {
        let home = |top: &str, rest: &str| format!("{top}/mira{rest}");
        assert_eq!(display_path(&home("/home", "/src/app")), "~/src/app");
        assert_eq!(display_path(&home("/Users", "")), "~");
        assert_eq!(display_path(&home("C:\\Users", "\\src")), "~/src");
        assert_eq!(display_path("/srv/data"), "/srv/data");
        assert_eq!(display_path("/home/"), "/home/");
    }

    #[test]
    fn the_cache_tip_tells_the_last_miss() {
        use wings_protocol::core::status::CacheMissReport;
        let tip = |live: bool, label: Option<&str>, miss: Option<CacheMiss>| {
            let model = StatusBarModel {
                cache_live: live,
                prompt_cache_label: label.map(str::to_owned),
                cache_miss: miss.map(Arc::new),
                ..StatusBarModel::default()
            };
            slot_tip(StatusItemSlot::PromptCache, &model).unwrap_or_default()
        };
        let seen = |observed: &str, counts: (u64, u64), last: Option<(&str, &str)>| CacheMiss {
            observed: observed.into(),
            expected: counts.0,
            surprises: counts.1,
            last: last.map(|(cause, confidence)| CacheMissReport {
                cause: cause.into(),
                confidence: confidence.into(),
                ..CacheMissReport::default()
            }),
            ..CacheMiss::default()
        };
        let cold = s::SHELL_STATUSBAR_PROMPT_CACHE_COLD_TITLE;
        let (none, blind) = (
            "No cache miss in this chat yet.",
            "This provider doesn't report cache reads, so a miss can't be seen.",
        );
        let why = "Last cache miss: tool list changed \u{b7} likely\n\
                   Expected rebuilds: 1 \u{b7} unexpected misses: 2";
        let missed = || seen("miss", (1, 2), Some(("tools_changed", "likely")));
        assert_eq!(tip(true, Some("Cache live"), None), "");
        assert_eq!(tip(false, Some("Cache cold"), None), cold);
        assert_eq!(tip(true, Some("Cache live"), Some(missed())), why);
        assert_eq!(tip(false, None, Some(missed())), why);
        let both = format!("{cold}\n{why}");
        assert_eq!(tip(false, Some("Cache cold"), Some(missed())), both);
        assert_eq!(tip(false, None, Some(seen("hit", (0, 0), None))), none);
        assert_eq!(
            tip(false, None, Some(seen("unreported", (0, 0), None))),
            blind
        );
        let quiet = "The latest reply didn't report cache reads.\n\
                     Expected rebuilds: 1 \u{b7} unexpected misses: 0";
        assert_eq!(
            tip(false, None, Some(seen("unreported", (1, 0), None))),
            quiet
        );
        // A cause this version has no words for is shown as the gateway named it.
        let new = seen("miss", (0, 0), Some(("moon_phase", "")));
        assert_eq!(tip(false, None, Some(new)), "Last cache miss: moon_phase");
    }

    #[test]
    fn tips_explain_the_readouts() {
        let mut model = StatusBarModel {
            cwd: Some(["", "home", "mira", "src", "app"].join("/")),
            mode_label: Some("Smart".into()),
            ..StatusBarModel::default()
        };
        let tip = |slot, m: &StatusBarModel| slot_tip(slot, m).unwrap_or_default();
        assert_eq!(tip(StatusItemSlot::WorkspaceCwd, &model), "~/src/app");
        assert_eq!(
            tip(StatusItemSlot::ApprovalMode, &model),
            "Approval mode: Smart"
        );
        for slot in [
            StatusItemSlot::CacheHitRate,
            StatusItemSlot::TokensPerSecond,
            StatusItemSlot::SessionTimer,
            StatusItemSlot::PromptCache,
        ] {
            assert!(!tip(slot, &model).is_empty(), "{slot:?}");
        }
        model.cwd_is_home = true;
        assert_eq!(tip(StatusItemSlot::WorkspaceCwd, &model), "Home");
    }
}
