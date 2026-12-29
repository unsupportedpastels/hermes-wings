//! The command palette (`command-palette/index.tsx`, `components/ui/command.tsx`).

use std::cell::RefCell;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, Deferred, Div, HighlightStyle, InteractiveElement, IntoElement, ParentElement,
    Point, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText,
    div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    colors, font_size, line_height_px, line_height_ratio, radius, spacing,
};
use wings_ui::Theme;
use wings_ui::controls::kbd_row;
use wings_ui::icon::icon;
use wings_ui::menu::MENU_ROW_GAP;
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order;

use crate::command_rank::{match_ranges, rank_commands};
use crate::model::{CommandItem, PalettePage, ShellAction, ShellActionHandler, ShellState};
use crate::overlays::{lazy_in_viewport, stop_mouse_down, transparent_dismiss_backdrop};

/// Maximum width of the centered command palette dialog (`34rem` / `544px`).
pub const COMMAND_PALETTE_MAX_WIDTH: f32 = 544.0;
/// Top offset for the command palette overlay (`0.75rem` / `12px`,
/// `519585b` `floating-hud.ts:11` `HUD_POSITION`).
pub const COMMAND_PALETTE_TOP_OFFSET: f32 = 12.0;
/// `text-muted-foreground/80` of a plain note.
const NOTE_OPACITY: f32 = 0.8;
/// Keycap opacity while a held Cmd or Ctrl previews the row's other action.
const PREVIEW_SHORTCUT_OPACITY: f32 = 0.9;
/// Resting opacity for command-palette keycaps (`28e866ada7` `command-palette/index.tsx:469`).
const COMMAND_SHORTCUT_OPACITY: f32 = 0.55;

fn render_command_shortcut(shortcut: &[String], theme: &Theme) -> Div {
    let el = div()
        .flex_none()
        .ml_auto()
        .opacity(COMMAND_SHORTCUT_OPACITY);
    el.child(kbd_row(shortcut.iter().cloned(), theme))
}

fn render_command_row(
    index: usize,
    item: &CommandItem,
    selected: bool,
    look: RowLook<'_>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let (command_id, handler, enabled) = (item.id.clone(), on_action.clone(), item.enabled);
    let pointer = on_action.clone();
    let preview = item.mod_label.as_ref().filter(|_| look.mod_held);
    let shortcut = crate::command_shortcut::command_shortcut(item);
    let hover_bg = theme.floating_hover();
    // Matches 519585b portal-floating.css:140-143 (`--portal-surface-floating-hover`).
    let bg = if selected && enabled {
        hover_bg
    } else {
        theme.transparent()
    };
    let (pri, ter, qua) = (
        theme.text_primary(),
        theme.text_tertiary(),
        theme.text_quaternary(),
    );
    let (fg, icon_fg) = if enabled { (pri, ter) } else { (ter, qua) };

    // Unlayered `portal-floating.css:106-127` (`28e866ada7`) overrides `HUD_TEXT` (`text-xs`) to 14px.
    div()
        .id(SharedString::from(format!(
            "portal-cmd-{index}-{}",
            item.id
        )))
        .flex_none()
        .w_full()
        .min_h(px(32.0))
        .px(px(10.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(px(MENU_ROW_GAP))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(bg)
        .text_color(fg)
        .when(!enabled, |el| el.opacity(theme.opacity_disabled()))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_move(move |_, window, cx| {
                    if !selected {
                        pointer(ShellAction::HighlightCommand(index), window, cx);
                    }
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    handler(ShellAction::RunCommand(command_id.clone()), window, cx);
                })
        })
        .when_some(item.icon, |el, kind| {
            el.child(icon(kind, spacing::PORTAL_ICON_SIZE, icon_fg))
        })
        .child(row_text(item, preview, look.query, theme))
        .when_some(item.detail.clone(), |el, note| {
            el.child(row_note(note, item.detail_is_state, theme))
        })
        .child(div().flex_1())
        .when(!shortcut.is_empty(), |el| {
            let keys = render_command_shortcut(&shortcut, theme);
            el.child(keys.when(preview.is_some(), |k| k.opacity(PREVIEW_SHORTCUT_OPACITY)))
        })
        .when(item.to.is_some(), |el| {
            el.child(icon(Icon::ChevronRight, 14.0, icon_fg))
        })
        .when(item.active, |el| {
            el.child(icon(Icon::Check, 14.0, theme.text_brand()))
        })
}

/// What a row needs to know about the whole palette.
#[derive(Clone, Copy, Default)]
struct RowLook<'a> {
    query: &'a str,
    mod_held: bool,
}

/// The label, with the typed words marked, over an optional second line.
fn row_text(item: &CommandItem, preview: Option<&String>, query: &str, theme: &Theme) -> Div {
    let label = div()
        .min_w_0()
        .truncate()
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
        .font_weight(Theme::weight_regular());
    let label = if let Some(text) = preview {
        label
            .text_color(theme.text_muted())
            .child(wings_ui::one_line(text.clone()))
    } else {
        let mark = HighlightStyle {
            color: Some(theme.accent_color("ui-accent", colors::UI_ACCENT)),
            font_weight: Some(Theme::weight_medium()),
            ..HighlightStyle::default()
        };
        let text = wings_ui::one_line(item.label.clone());
        let marks = match_ranges(&text, query);
        let marks = marks.into_iter().map(move |range| (range, mark));
        label.child(StyledText::new(text).with_highlights(marks))
    };
    let text = div().min_w_0().flex().flex_col().gap(px(1.0)).child(label);
    text.when_some(item.description.clone(), |el, desc| {
        el.child(
            div()
                .min_w_0()
                .truncate()
                .font_family(FONT_MONO)
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .font_weight(Theme::weight_display())
                .text_color(theme.text_muted())
                .child(wings_ui::one_line(desc)),
        )
    })
}

/// A suffix of the label (`floating-hud.ts` `HUD_NOTE`): muted, or underlined when the row
/// changes it.
fn row_note(note: String, is_state: bool, theme: &Theme) -> Div {
    let el = div()
        .ml(px(-4.0))
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT));
    if is_state {
        el.flex_none().underline().child(note)
    } else {
        el.min_w_0()
            .truncate()
            .text_color(theme.text_muted().opacity(NOTE_OPACITY))
            .child(note)
    }
}

type CommandGroup<'a> = (Option<&'a str>, Vec<(usize, &'a CommandItem)>);

/// Groups adjacent filtered commands by trimmed non-empty `category`, keeping
/// exact input order and flat item indices so `command_selected_index` stays
/// aligned with `rank_commands` (headings never consume an index).
fn group_filtered_commands<'a>(filtered: &[&'a CommandItem]) -> Vec<CommandGroup<'a>> {
    let mut groups: Vec<CommandGroup<'a>> = Vec::new();
    for (idx, item) in filtered.iter().copied().enumerate() {
        let heading = item
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some((last_heading, rows)) = groups.last_mut()
            && *last_heading == heading
        {
            rows.push((idx, item));
        } else {
            groups.push((heading, vec![(idx, item)]));
        }
    }
    groups
}

/// Renders a `[data-slot='command-group'] [cmdk-group-heading]` label matching
/// `519585b` `portal-floating.css:156-165` (`padding: 0.5rem 0.625rem 0.25rem`,
/// `--ui-text-tertiary`, `--portal-type-caption-size`, `--portal-weight-regular`,
/// `line-height: 1.4`, `text-transform: uppercase`). GPUI 0.3.0 `TextStyle`
/// exposes no letter-spacing field, so `--portal-tracking-caption` (`0.06em`)
/// cannot be applied yet.
fn render_command_group_heading(heading: &str, theme: &Theme) -> Div {
    div()
        .debug_selector(|| "portal-command-palette-group-heading".to_string())
        .flex_none()
        .w_full()
        .truncate()
        .pt(px(8.0))
        .px(px(10.0))
        .pb(px(4.0))
        .text_color(theme.text_tertiary())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .font_weight(Theme::weight_regular())
        .line_height(relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT))
        .child(SharedString::from(heading.to_uppercase()))
}

#[derive(Default)]
struct PaletteScroll {
    handle: ScrollHandle,
    last: Option<(usize, String, usize)>,
}

impl PaletteScroll {
    fn sync(&mut self, slot: usize, query: &str, count: usize) -> Option<usize> {
        let same = self
            .last
            .as_ref()
            .is_some_and(|(s, q, c)| *s == slot && *c == count && q == query);
        if same {
            return None;
        }
        self.last = Some((slot, query.to_owned(), count));
        self.handle.scroll_to_item(slot);
        Some(slot)
    }

    fn reset(&mut self) {
        self.last = None;
        self.handle.set_offset(Point::default());
    }
}

thread_local! {
    static PALETTE_SCROLL: RefCell<PaletteScroll> = RefCell::new(PaletteScroll::default());
}

fn build_command_slots(
    filtered: &[&CommandItem],
    selected: usize,
    look: RowLook<'_>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> (Vec<Div>, usize) {
    // Matches `519585b` `components/ui/command.tsx:125-134` (`CommandGroup`: `p-1 overflow-hidden`).
    let mut slots = Vec::with_capacity(filtered.len() + 4);
    let mut selected_slot = 0;
    for (heading, rows) in group_filtered_commands(filtered) {
        let has_heading = heading.is_some();
        if let Some(label) = heading {
            let mut h = div().w_full().overflow_hidden().px(px(4.0)).pt(px(4.0));
            h = h.child(render_command_group_heading(label, theme));
            slots.push(h);
        }
        let last_pos = rows.len().saturating_sub(1);
        for (pos, (idx, cmd)) in rows.into_iter().enumerate() {
            if idx == selected {
                selected_slot = if selected == 0 { 0 } else { slots.len() };
            }
            let inner = render_command_row(idx, cmd, idx == selected, look, theme, on_action);
            let row = div().w_full().child(inner);
            let mut s = div().w_full().overflow_hidden().px(px(4.0));
            if !has_heading && pos == 0 {
                s = s.pt(px(4.0));
            }
            if pos == last_pos {
                s = s.pb(px(4.0));
            }
            slots.push(s.child(row));
        }
    }
    (slots, selected_slot)
}

/// What the empty field says on each page.
const fn placeholder(page: Option<PalettePage>) -> &'static str {
    match page {
        None => strings::COMMAND_CENTER_SEARCH_PLACEHOLDER,
        Some(PalettePage::Theme) => strings::SETTINGS_APPEARANCE_THEME_DESC,
        Some(PalettePage::ColorMode) => strings::SETTINGS_APPEARANCE_COLOR_MODE_DESC,
        Some(PalettePage::Settings) => strings::SETTINGS_SEARCH_PLACEHOLDER,
    }
}

const fn page_title(page: PalettePage) -> &'static str {
    match page {
        PalettePage::Theme => strings::SETTINGS_APPEARANCE_THEME_TITLE,
        PalettePage::ColorMode => strings::SETTINGS_APPEARANCE_COLOR_MODE,
        PalettePage::Settings => strings::COMMAND_CENTER_NAV_SETTINGS_TITLE,
    }
}

/// "‹ Back / Page", above the search field of a nested page.
fn render_back_row(
    page: PalettePage,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let (handler, lit, muted) = (on_action.clone(), theme.text_primary(), theme.text_muted());
    let row = div()
        .id("portal-command-palette-back")
        .debug_selector(|| "portal-command-palette-back".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(theme.border_hairline());
    row.text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(muted)
        .cursor_pointer()
        .hover(move |s| s.text_color(lit))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(ShellAction::CommandPaletteBack, window, cx);
        })
        .child(icon(Icon::ChevronLeft, 14.0, muted))
        .child(strings::COMMAND_CENTER_BACK)
        .child(div().text_color(theme.text_quaternary()).child("/"))
        .child(
            div()
                .font_weight(Theme::weight_medium())
                .text_color(lit)
                .child(page_title(page)),
        )
}

/// Placeholder copy for the command palette search field on `page`.
pub fn palette_search_placeholder(page: Option<PalettePage>) -> &'static str {
    placeholder(page)
}

fn render_command_search_row(
    query: &str,
    page: Option<PalettePage>,
    input: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let mut field = div()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .overflow_hidden();
    if let Some(el) = input {
        field = field.child(
            div()
                .w_full()
                .min_w_0()
                .text_color(theme.text_primary())
                .child(el),
        );
    } else {
        let empty = query.is_empty();
        let (text, color) = if empty {
            (placeholder(page).into(), theme.text_tertiary())
        } else {
            (SharedString::from(query.to_owned()), theme.text_primary())
        };
        let caret = || {
            div()
                .flex_none()
                .w(px(1.5))
                .h(px(16.0))
                .bg(theme.focus_ring())
                .debug_selector(|| "portal-command-palette-caret".to_owned())
        };
        let show_caret = !wings_ui::capture_hide_caret();
        let label = div().min_w_0().truncate().text_color(color).child(text);
        field = field
            .when(show_caret && empty, |el| el.child(caret()))
            .child(label)
            .when(show_caret && !empty, |el| el.child(caret()));
    }
    // `28e866ada7` `command.tsx:68`, `floating-hud.ts:23` (12/16px), `portal-floating.css:262-264`.
    let mut row = div().flex_none().h(px(44.0)).px(px(12.0)).flex();
    row = row.items_center().gap(px(8.0)).border_b_1().cursor_text();
    row = row
        .border_color(theme.border_hairline())
        .font_family(wings_ui::faces::body());
    row = row.text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE));
    row = row.line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE));
    row = row.font_weight(Theme::weight_regular());
    row = row.debug_selector(|| "portal-command-palette-input".to_string());
    let ic = icon(
        Icon::Search,
        spacing::PORTAL_ICON_SIZE,
        theme.text_tertiary(),
    );
    row.child(ic).child(field)
}

fn render_command_empty_state(text: &str, theme: &Theme) -> Div {
    // Matches `519585b` `command-palette/index.tsx:392, 1835` (`py-6 text-center text-sm`).
    let mut el = div().debug_selector(|| "portal-command-palette-empty".to_owned());
    el = el.w_full().py(px(24.0)).px(px(12.0)).flex();
    el = el
        .items_center()
        .justify_center()
        .font_family(wings_ui::faces::body());
    el = el.text_size(px(font_size::PORTAL_TYPE_UI_SIZE));
    el = el.font_weight(Theme::weight_regular());
    el.text_color(theme.text_tertiary()).child(text.to_owned())
}

const COMMAND_PALETTE_LIST_MAX_HEIGHT: f32 = 320.0;
const COMMAND_PALETTE_LIST_VH_RATIO: f32 = 0.56;

/// Matches `28e866ada7` `command-palette/index.tsx:1818` (`max-h-[min(20rem,56vh)]`).
fn command_palette_list_max_height(viewport_h: f32) -> f32 {
    if viewport_h.is_finite() && viewport_h > 0.0 {
        (viewport_h * COMMAND_PALETTE_LIST_VH_RATIO).min(COMMAND_PALETTE_LIST_MAX_HEIGHT)
    } else {
        COMMAND_PALETTE_LIST_MAX_HEIGHT
    }
}

fn build_command_palette_card(
    state: &ShellState,
    input: Option<AnyElement>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let filtered = rank_commands(&state.commands, &state.command_query, state.command_page);
    let last = filtered.len().saturating_sub(1);
    let look = RowLook {
        query: &state.command_query,
        mod_held: state.command_mod_held,
    };
    let selected = state.command_selected_index.min(last);
    let list = if filtered.is_empty() {
        PALETTE_SCROLL.with(|cell| cell.borrow_mut().reset());
        render_command_empty_state(strings::COMMAND_CENTER_NO_RESULTS, theme)
    } else {
        let (slots, target_slot) = build_command_slots(&filtered, selected, look, theme, on_action);
        let handle = PALETTE_SCROLL.with(|cell| {
            let mut scroll = cell.borrow_mut();
            scroll.sync(target_slot, &state.command_query, filtered.len());
            scroll.handle.clone()
        });
        // Keep `overflow_y_scroll()` on a block container with flat slot children so
        // GPUI 0.3.0 preserves vertical overflow and `ScrollHandle::scroll_to_item`
        // targets the exact selected row.
        let scroller = div()
            .id("portal-command-palette-list")
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&handle)
            .children(slots);
        div().w_full().child(lazy_in_viewport(move |vp, _| {
            let h = command_palette_list_max_height(design(vp.height));
            scroller.max_h(px(h)).into_any_element()
        }))
    };
    let mut c = div().debug_selector(|| "portal-command-palette".to_string());
    c = c.w_full().max_w(px(COMMAND_PALETTE_MAX_WIDTH)).flex();
    c = c.flex_col().font_family(wings_ui::faces::body());
    c = c.font_weight(Theme::weight_regular()).bg(theme.elevated());
    c = c.rounded(px(radius::PORTAL_RADIUS_FLOATING)).border_1();
    c = c.border_color(theme.border_floating()).overflow_hidden();
    c.shadow(theme.shadow_floating())
        .occlude()
        .on_any_mouse_down(stop_mouse_down)
        .children(
            state
                .command_page
                .map(|page| render_back_row(page, theme, on_action)),
        )
        .child(render_command_search_row(
            &state.command_query,
            state.command_page,
            input,
            theme,
        ))
        .child(list)
}

/// Renders the command palette transparent click-away backdrop and modal content when open.
///
/// Returns an empty vector when `state.command_palette_open` is `false`.
pub fn render_command_palette(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    render_command_palette_with_input(state, None, theme, on_action)
}

/// Renders the command palette with an optional caller-supplied search input element.
pub fn render_command_palette_with_input(
    state: &ShellState,
    input: Option<AnyElement>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    if !state.command_palette_open {
        PALETTE_SCROLL.with(|cell| cell.borrow_mut().reset());
        return Vec::new();
    }

    // Matches 519585b CommandPaletteBody (apps/desktop/src/app/command-palette/index.tsx:1757-1758):
    // transparent overlay at `--z-over-modal` keeps click-away dismiss without dimming or blurring.
    let close = ShellAction::CloseCommandPalette;
    let scrim = transparent_dismiss_backdrop(z_order::OVER_MODAL, false, close, theme, on_action);
    let card = build_command_palette_card(state, input, theme, on_action);
    let modal = z_order::deferred_layer(
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(COMMAND_PALETTE_TOP_OFFSET))
            .px(px(16.0))
            .child(card),
        z_order::OVER_MODAL_CONTENT,
    );
    vec![scrim, modal]
}

#[cfg(test)]
#[path = "command_palette_tests.rs"]
mod tests;
