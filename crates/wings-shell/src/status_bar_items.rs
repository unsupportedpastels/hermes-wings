//! Chat-status slot ordering and optional readout chips for the Portal status bar,
//! matching `6ecdb1f5` `portal-status-bar.tsx`, `use-statusbar-items.tsx`, and
//! `system-resources-statusbar.tsx`.

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::{
    Theme,
    icon::{icon, spinner},
};

use crate::model::{ShellAction, ShellActionHandler, StatusBarModel};

use super::{effective_context_pct, format_context_usage, status_chip, workspace_cwd_label};

/// Inline glyph size inside status-bar readout chips (`size-3` = 12px).
pub(crate) const STATUS_ITEM_ICON_SIZE: f32 = 12.0;
/// Waiting placeholder matching Desktop `STATUSBAR_WAITING` (`statusbar-controls.tsx:81`).
pub(crate) const STATUSBAR_WAITING: &str = "—";
const CONTEXT_BAR_WIDTH: usize = 10;

pub(crate) const STATUS_BAR_MENU_NAV_ID: &str = "portal-status-bar-menu";

pub(crate) fn nav_menu_surface(surface: Div) -> Div {
    surface.child(wings_ui::menu_nav::marker(STATUS_BAR_MENU_NAV_ID))
}

pub(crate) fn nav_menu_row(
    label: impl Into<String>,
    command: Option<String>,
    theme: &Theme,
    on_action: &ShellActionHandler,
    el: Stateful<Div>,
) -> wings_ui::menu_nav::NavRow {
    let label = label.into();
    match command {
        Some(cmd) => wings_ui::menu_nav::item(
            STATUS_BAR_MENU_NAV_ID,
            label,
            theme.floating_hover(),
            wings_ui::menu_nav::weak_action(on_action, ShellAction::RunCommand(cmd)),
            el,
        ),
        None => wings_ui::menu_nav::disabled_item(STATUS_BAR_MENU_NAV_ID, label, el),
    }
}

pub(super) fn render_toggle_row(
    id: &str,
    label: impl Into<gpui::SharedString>,
    locked_visible: bool,
    checked: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let selector = format!("portal-status-bar-menu-item-{id}");
    let row_id = gpui::SharedString::from(selector.clone());
    wings_ui::menu::menu_row_base(theme)
        .id(row_id)
        .debug_selector(move || selector.clone())
        .when(locked_visible, |el| el.opacity(theme.opacity_disabled()))
        .when(!locked_visible, |el| {
            let (handler, cmd) = (
                on_action.clone(),
                super::status_bar_menu::status_bar_toggle_command(id),
            );
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    handler(ShellAction::RunCommand(cmd.clone()), window, cx);
                })
        })
        .child(div().min_w_0().flex_1().truncate().child(label.into()))
        .child(
            div()
                .flex_none()
                .ml_auto()
                .child(render_checkbox_tile(checked, 16.0, theme)),
        )
}

pub(super) fn any_plugin_hidden(state: &crate::model::ShellState) -> bool {
    crate::plugin_contrib::plugin_status_ids(&state.status_bar)
        .iter()
        .any(|id| state.hidden_items.contains(id))
}

pub(super) fn is_active_plugin_item(state: &crate::model::ShellState, id: &str) -> bool {
    crate::plugin_contrib::plugin_status_ids(&state.status_bar)
        .iter()
        .any(|pid| pid == id)
}

pub(super) fn plugin_toggle_rows(
    state: &crate::model::ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<wings_ui::menu_nav::NavRow> {
    crate::plugin_contrib::plugin_status_specs(&state.status_bar)
        .into_iter()
        .map(|(id, _, label)| {
            let checked = !state.hidden_items.contains(&id);
            let cmd = super::status_bar_menu::status_bar_toggle_command(&id);
            let row = render_toggle_row(&id, label.clone(), false, checked, theme, on_action);
            nav_menu_row(label, Some(cmd), theme, on_action, row)
        })
        .collect()
}

pub(crate) fn nav_menu_scroll_rows(
    state: &crate::model::ShellState,
    max_h: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> AnyElement {
    nav_menu_scroll(
        max_h,
        super::status_bar_menu::build_rows(state, theme, on_action),
    )
}

pub(crate) fn nav_menu_scroll(max_h: f32, inner: Div) -> AnyElement {
    wings_ui::menu_nav::scroll_box(
        STATUS_BAR_MENU_NAV_ID,
        "portal-status-bar-menu-items",
        max_h,
        inner,
    )
    .into_any_element()
}

pub(crate) fn render_checkbox_tile(checked: bool, size: f32, theme: &Theme) -> Div {
    let tile = div()
        .flex_none()
        .size(wings_ui::scale::px(size))
        .rounded(wings_ui::scale::px(
            wings_tokens::generated::radius::PORTAL_RADIUS_CONTROL,
        ));
    if checked {
        tile.flex()
            .items_center()
            .justify_center()
            .bg(theme.brand())
            .child(icon(
                Icon::Check,
                wings_ui::menu::MENU_CHECK_SIZE_PX,
                theme.text_on_brand(),
            ))
    } else {
        tile.border_1().border_color(theme.border_strong())
    }
}

/// Returns the `context-usage` chip text when context usage or active `route_allowance` is set.
pub(crate) fn context_usage_chip_label(model: &StatusBarModel) -> Option<String> {
    format_context_usage(model).or_else(|| {
        crate::context_usage_panel::has_displayable_allowance(model)
            .then(|| STATUSBAR_WAITING.to_owned())
    })
}

/// Formats a 10-block context progress bar matching `6ecdb1f5` `lib/statusbar.tsx:37-42, 70-74`.
pub(crate) fn format_context_bar(pct: f32, estimated: bool) -> Option<String> {
    if !pct.is_finite() {
        return None;
    }
    let bounded = pct.clamp(0.0, 100.0);
    let filled = ((bounded / 100.0) * CONTEXT_BAR_WIDTH as f32).round() as usize;
    let filled = filled.min(CONTEXT_BAR_WIDTH);
    let rounded = bounded.round() as u8;
    let mark = if estimated { "~" } else { "" };
    Some(format!(
        "[{}{}] {mark}{rounded}%",
        "█".repeat(filled),
        "░".repeat(CONTEXT_BAR_WIDTH - filled)
    ))
}

/// Resolves the trailing `[████░░░░░░] 44%` context meter detail for `model`.
pub(crate) fn context_usage_bar_label(model: &StatusBarModel) -> Option<String> {
    if let Some(bar) = non_empty_trimmed(model.context_bar.as_deref()) {
        return Some(bar.to_owned());
    }
    if model.context_used.is_none() || !model.context_max.is_some_and(|max| max > 0) {
        return None;
    }
    effective_context_pct(model).and_then(|pct| format_context_bar(pct, model.context_estimated))
}

/// Resolves the `workspace-cwd` chip label (`Home` when folderless, else named
/// project, else `workspace_cwd_label(cwd)`), matching `workspace-statusbar-item.tsx:197`.
pub(crate) fn workspace_chip_label(model: &StatusBarModel) -> Option<String> {
    if model.cwd_is_home {
        return Some(strings::SIDEBAR_PROJECTS_HOME.to_owned());
    }
    if let Some(name) = non_empty_trimmed(model.project_name.as_deref()) {
        return Some(name.to_owned());
    }
    model
        .cwd
        .as_deref()
        .map(workspace_cwd_label)
        .filter(|label| !label.is_empty())
}

/// Returns `true` when no suppression or missing slot blocks showing the `context-usage` popover.
pub fn can_display_context_usage_panel(state: &crate::model::ShellState) -> bool {
    state.status_bar_shown()
        && state.status_bar_menu.is_none()
        && !state.notifications_open
        && !state.tab_menu_open
        && !state.command_palette_open
        && !state.hidden_items.contains("context-usage")
        && all_chat_status_slots(&state.status_bar).contains(&StatusItemSlot::ContextUsage)
}

pub(crate) fn clear_panel_after_status_cmd(
    state: &mut crate::model::ShellState,
    cmd: &str,
    ok: bool,
) {
    let close = state.status_bar_menu.is_some()
        || !state.status_bar_open
        || cmd == super::STATUS_BAR_CMD_CLOSE
        || state.hidden_items.contains("context-usage");
    if ok && close {
        state.context_usage_panel = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusItemSlot {
    WorkspaceCwd,
    RunningTimer,
    ContextUsage,
    CacheHitRate,
    PromptCache,
    TokensPerSecond,
    SessionTimer,
    PlanUsage,
    SystemResources,
    ApprovalMode,
}

impl StatusItemSlot {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::WorkspaceCwd => "workspace-cwd",
            Self::RunningTimer => "running-timer",
            Self::ContextUsage => "context-usage",
            Self::CacheHitRate => "cache-hit-rate",
            Self::PromptCache => "prompt-cache",
            Self::TokensPerSecond => "tokens-per-second",
            Self::SessionTimer => "session-timer",
            Self::PlanUsage => "plan-usage",
            Self::SystemResources => "system-resources",
            Self::ApprovalMode => "approval-mode",
        }
    }
}

pub(crate) fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

/// Returns the trimmed version string when [`short_version`] is non-empty,
/// avoiding double-stripping a leading `v` when callers later format it.
pub(crate) fn non_empty_version(value: Option<&str>) -> Option<&str> {
    non_empty_trimmed(value).filter(|raw| !short_version(raw).is_empty())
}

/// Formats the cache hit-rate percentage (`28e866ada7` `lib/statusbar.tsx:64-68`),
/// clamping finite values to `0.0..=100.0` (matching `effective_context_pct`).
pub(crate) fn format_cache_hit_rate(pct: f32) -> Option<String> {
    pct.is_finite()
        .then(|| format!("{:.0}%", pct.clamp(0.0, 100.0).round() + 0.0))
}

/// Formats rolling throughput (`28e866ada7` `lib/statusbar.tsx:71-75`:
/// `Math.round(tps) t/s` when finite and `> 0`).
pub(crate) fn format_tokens_per_second(tps: f32) -> Option<String> {
    (tps.is_finite() && tps > 0.0).then(|| format!("{:.0} t/s", tps.round()))
}

/// Strips a single leading `v` and trailing `.g<hex>[.dirty]` following `+<digits>`
/// (`28e866ada7` `lib/version-label.ts:8-10`).
pub(crate) fn short_version(raw: &str) -> &str {
    let trimmed = raw.trim();
    let v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let bytes = v.as_bytes();
    let base = if bytes.len() > 6 && bytes[bytes.len() - 6..].eq_ignore_ascii_case(b".dirty") {
        &v[..v.len() - 6]
    } else {
        v
    };
    if let Some(dot) = base.rfind('.')
        && let Some(suffix) = base.get(dot + 1..)
        && suffix.len() >= 2
        && suffix.as_bytes()[0].eq_ignore_ascii_case(&b'g')
        && suffix.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        && let Some(plus) = base[..dot].rfind('+')
        && let Some(dist) = base.get(plus + 1..dot)
        && !dist.is_empty()
        && dist.bytes().all(|b| b.is_ascii_digit())
    {
        return &base[..dot];
    }
    v
}

/// All populated chat-status chips in `portal-status-bar.tsx:55-66` order.
///
/// Matches `6ecdb1f5` `portal-status-bar.tsx:154`: the Portal bottom bar omits
/// bare `STATUSBAR_WAITING` (`"—"`) readouts until a value arrives (only the
/// classic bar keeps them), while `context-usage` still emits `"—"` when a
/// displayable `route_allowance` popover is present.
/// `StatusBarModel::branch` is intentionally omitted, and `cache-hit-rate` and
/// `prompt-cache` are independent slots (`portal-status-bar.tsx:58-59`).
pub(crate) fn all_chat_status_slots(model: &StatusBarModel) -> Vec<StatusItemSlot> {
    let mut slots = Vec::with_capacity(10);
    if workspace_chip_label(model).is_some() {
        slots.push(StatusItemSlot::WorkspaceCwd);
    }
    if non_empty_trimmed(model.running_timer.as_deref()).is_some() {
        slots.push(StatusItemSlot::RunningTimer);
    }
    if context_usage_chip_label(model).is_some() {
        slots.push(StatusItemSlot::ContextUsage);
    }
    if model
        .cache_hit_pct
        .and_then(format_cache_hit_rate)
        .is_some()
    {
        slots.push(StatusItemSlot::CacheHitRate);
    }
    if prompt_cache_chip_label(model).is_some() {
        slots.push(StatusItemSlot::PromptCache);
    }
    if model
        .tokens_per_sec
        .and_then(format_tokens_per_second)
        .is_some()
    {
        slots.push(StatusItemSlot::TokensPerSecond);
    }
    if non_empty_trimmed(model.session_timer.as_deref()).is_some() {
        slots.push(StatusItemSlot::SessionTimer);
    }
    if non_empty_trimmed(model.plan_usage.as_deref()).is_some() {
        slots.push(StatusItemSlot::PlanUsage);
    }
    if non_empty_trimmed(model.system_resources.as_deref()).is_some() {
        slots.push(StatusItemSlot::SystemResources);
    }
    if non_empty_trimmed(model.mode_label.as_deref()).is_some() {
        slots.push(StatusItemSlot::ApprovalMode);
    }
    slots
}

pub(crate) fn filter_chat_status_slots(
    model: &StatusBarModel,
    is_hidden: impl Fn(&str) -> bool,
) -> Vec<StatusItemSlot> {
    all_chat_status_slots(model)
        .into_iter()
        .filter(|slot| !is_hidden(slot.id()))
        .collect()
}

pub(crate) fn status_slot_action(slot: StatusItemSlot) -> Option<ShellAction> {
    match slot {
        StatusItemSlot::ContextUsage => Some(ShellAction::ToggleContextUsagePanel(None)),
        StatusItemSlot::PlanUsage => Some(ShellAction::OpenSettingsRoute("/settings?tab=billing")),
        _ => None,
    }
}

pub(crate) fn timer_detail<'a>(prefix: &str, raw: &'a str) -> Option<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.strip_prefix(prefix) {
        Some(rest) => non_empty_trimmed(Some(rest)),
        None => Some(trimmed),
    }
}

fn build_timer_chip(
    selector: &'static str,
    leading: Option<AnyElement>,
    label: &'static str,
    raw_detail: &str,
    chip_fg: Hsla,
    theme: &Theme,
) -> Stateful<Div> {
    let head = match leading {
        Some(glyph) => div()
            .flex()
            .items_center()
            .gap(wings_ui::scale::px(4.0))
            .child(glyph)
            .child(label)
            .into_any_element(),
        None => label.into_any_element(),
    };
    status_chip(theme, chip_fg)
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .child(head)
        .when_some(timer_detail(label, raw_detail), |el, detail| {
            el.child(
                div()
                    .text_color(chip_fg.opacity(0.8))
                    .child(detail.to_owned()),
            )
        })
}

/// Renders the `cache-hit-rate` chip (`6ecdb1f5` `use-statusbar-items.tsx:804-813`).
pub(crate) fn build_cache_hit_chip(label: String, chip_fg: Hsla, theme: &Theme) -> Stateful<Div> {
    status_chip(theme, chip_fg)
        .id("portal-status-bar-cache-hit-rate")
        .debug_selector(|| "portal-status-bar-cache-hit-rate".to_owned())
        .child(icon(Icon::Layers, STATUS_ITEM_ICON_SIZE, chip_fg))
        .child(label)
}

/// Resolves the displayed `prompt-cache` chip label (warm countdown, cold label,
/// or legacy `"Cache live"` when only `cache_live` is set). A route with no known cache window
/// has a plain `"Cache"` once its replies were counted.
pub(crate) fn prompt_cache_chip_label(model: &StatusBarModel) -> Option<&str> {
    non_empty_trimmed(model.prompt_cache_label.as_deref()).or_else(|| {
        model
            .cache_live
            .then_some(strings::SHELL_STATUSBAR_PROMPT_CACHE_LIVE)
            .or_else(|| {
                let counted = model.cache_miss.is_some();
                counted.then_some(strings::SHELL_STATUSBAR_PROMPT_CACHE_UNKNOWN)
            })
    })
}

/// The glyph beside that label; none while it is not known whether the cache is live.
pub(crate) fn prompt_cache_glyph(model: &StatusBarModel) -> Option<Icon> {
    let known =
        model.cache_live || non_empty_trimmed(model.prompt_cache_label.as_deref()).is_some();
    known.then(|| prompt_cache_icon(model.cache_live))
}

/// Returns the `prompt-cache` glyph (`6ecdb1f5` `prompt-cache-statusbar.tsx:20`):
/// `Icon::Fire` (`pixel-icons.ts:78` `Flame -> fire`) when live, and
/// `Icon::Snowflake` (`pixel-icons.ts:153` `KEEP_CLASSIC` `IconSnowflake`) when cold.
pub(crate) const fn prompt_cache_icon(live: bool) -> Icon {
    if live { Icon::Fire } else { Icon::Snowflake }
}

/// Renders the `prompt-cache` chip (`6ecdb1f5` `prompt-cache-statusbar.tsx:16-29`,
/// `portal-status-bar.css:120` primary ink override).
pub(crate) fn build_prompt_cache_chip(
    label: &str,
    glyph: Option<Icon>,
    chip_fg: Hsla,
    theme: &Theme,
) -> Stateful<Div> {
    status_chip(theme, chip_fg)
        .id("portal-status-bar-prompt-cache")
        .debug_selector(|| "portal-status-bar-prompt-cache".to_owned())
        .children(glyph.map(|glyph| icon(glyph, STATUS_ITEM_ICON_SIZE, chip_fg)))
        .child(label.to_owned())
}

/// Returns the `tokens-per-second` glyph (`6ecdb1f5` `use-statusbar-items.tsx:816`
/// `Zap -> pixel-icons.ts:170` outline `zap`, stored as `Icon::Skills` matching
/// `wings-sidebar` without duplicating `zap.svg`).
pub(crate) const fn tokens_per_second_icon() -> Icon {
    Icon::Skills
}

/// Renders the `tokens-per-second` chip (`6ecdb1f5` `use-statusbar-items.tsx:815-822`).
pub(crate) fn build_tokens_per_second_chip(
    label: String,
    chip_fg: Hsla,
    theme: &Theme,
) -> Stateful<Div> {
    status_chip(theme, chip_fg)
        .id("portal-status-bar-tokens-per-second")
        .debug_selector(|| "portal-status-bar-tokens-per-second".to_owned())
        .child(icon(
            tokens_per_second_icon(),
            STATUS_ITEM_ICON_SIZE,
            chip_fg,
        ))
        .child(label)
}

/// Renders the `running-timer` chip (`6ecdb1f5` `use-statusbar-items.tsx:771-779`),
/// using the animated `spinner` primitive instead of a static `Icon::Loader`.
pub(crate) fn build_running_timer_chip(raw: &str, chip_fg: Hsla, theme: &Theme) -> Stateful<Div> {
    build_timer_chip(
        "portal-status-bar-running-timer",
        Some(spinner(STATUS_ITEM_ICON_SIZE, chip_fg).into_any_element()),
        strings::SHELL_STATUSBAR_TURN_RUNNING,
        raw,
        chip_fg,
        theme,
    )
}

/// Renders the `session-timer` chip (`6ecdb1f5` `use-statusbar-items.tsx:823-831`; no icon).
pub(crate) fn build_session_timer_chip(raw: &str, chip_fg: Hsla, theme: &Theme) -> Stateful<Div> {
    build_timer_chip(
        "portal-status-bar-session-timer",
        None,
        strings::SHELL_STATUSBAR_FOCUSED_SINCE,
        raw,
        chip_fg,
        theme,
    )
}

/// Basis-point threshold for warning tone on the plan-usage chip (`50%` used).
pub const PLAN_USAGE_WARN_BP: u64 = 5_000;
/// Basis-point threshold for danger tone on the plan-usage chip (`80%` used).
pub const PLAN_USAGE_DANGER_BP: u64 = 8_000;

/// Visual tone for the status-bar plan-usage chip (`6ecdb1f` `use-statusbar-items.tsx:834-839`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanUsageTone {
    #[default]
    Normal,
    Warning,
    Danger,
}

/// Optional basis-point and reset metadata carried for the single status-bar plan chip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanUsageMeta {
    pub used_bp: Option<u64>,
    pub resets_at_ms: Option<u64>,
    pub now_ms: u64,
}

std::thread_local! {
    static PLAN_USAGE_META: std::cell::RefCell<Option<(String, PlanUsageMeta)>> =
        const { std::cell::RefCell::new(None) };
}

/// Records thread-local basis-point and reset metadata matching the active `plan_usage` label.
pub fn sync_plan_usage_meta(label: Option<&str>, meta: Option<PlanUsageMeta>) {
    PLAN_USAGE_META.with(|slot| {
        *slot.borrow_mut() = match (non_empty_trimmed(label), meta) {
            (Some(text), Some(m)) => Some((text.to_owned(), m)),
            _ => None,
        };
    });
}

/// Reads recorded thread-local metadata when its label matches `label`.
pub(crate) fn plan_usage_meta_for(label: &str) -> Option<PlanUsageMeta> {
    let trimmed = label.trim();
    PLAN_USAGE_META.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(k, _)| k == trimmed)
            .map(|(_, m)| *m)
    })
}

/// Classifies `used_bp` (0..=10_000) into `Normal`, `Warning` (`>= 50%`), or `Danger` (`>= 80%`).
pub const fn plan_usage_tone(used_bp: u64) -> PlanUsageTone {
    if used_bp >= PLAN_USAGE_DANGER_BP {
        PlanUsageTone::Danger
    } else if used_bp >= PLAN_USAGE_WARN_BP {
        PlanUsageTone::Warning
    } else {
        PlanUsageTone::Normal
    }
}

/// Extracts approximate basis points from a formatted plan label (e.g. `"Today 75%"`, `"Today <1%"`).
pub fn plan_usage_bp_from_label(label: &str) -> Option<u64> {
    let tail = label.split_whitespace().last()?;
    if tail == "<1%" {
        return Some(50);
    }
    let pct: u64 = tail.strip_suffix('%')?.parse().ok()?;
    Some(pct.min(100) * 100)
}

/// Resolves the foreground ink for the `plan-usage` chip using basis points (falling back to label).
pub fn plan_usage_fg(
    label: &str,
    meta: Option<&PlanUsageMeta>,
    default_fg: Hsla,
    theme: &Theme,
) -> Hsla {
    let bp = meta
        .and_then(|m| m.used_bp)
        .or_else(|| plan_usage_bp_from_label(label));
    match bp.map(plan_usage_tone) {
        Some(PlanUsageTone::Danger) => theme.status_danger(),
        Some(PlanUsageTone::Warning) => theme.status_warning(),
        _ => default_fg,
    }
}

/// Formats the `plan-usage` chip tooltip (`6ecdb1f` `en.ts:4571-4572`).
pub fn plan_usage_tooltip(used_bp: u64, resets_at_ms: Option<u64>, now_ms: u64) -> String {
    use wings_protocol::core::status::allowance::{format_percent_used, format_resets_in};
    let used = format_percent_used((used_bp.min(10_000) as f64) / 10_000.0);
    match format_resets_in(resets_at_ms, now_ms) {
        Some(resets_in) => {
            format!("{used} of your plan's usage used · resets in {resets_in} · open Billing")
        }
        None => format!("{used} of your plan's usage used · open Billing"),
    }
}

/// Menu toggle items for `model`, hiding `plan-usage` when no plan is available.
pub fn status_bar_menu_items(
    model: &StatusBarModel,
) -> Vec<super::status_bar_menu::StatusItemSpec> {
    let has_plan = non_empty_trimmed(model.plan_usage.as_deref()).is_some();
    super::status_bar_menu::STATUS_BAR_ITEMS
        .iter()
        .copied()
        .filter(|s| has_plan || s.id != "plan-usage")
        .collect()
}

/// Returns the `plan-usage` glyph (`6ecdb1f5` `use-statusbar-items.tsx:841`
/// `Activity -> pixel-icons.ts:21` `chart-line`).
pub(crate) const fn plan_usage_icon() -> Icon {
    Icon::Activity
}

/// Renders the clickable `plan-usage` chip (`6ecdb1f5` `use-statusbar-items.tsx:832-853`).
pub(crate) fn build_plan_usage_chip_with_tooltip(
    label: &str,
    chip_fg: Hsla,
    tooltip: Option<String>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let handler = on_action.clone();
    let tip_theme = *theme;
    status_chip(theme, chip_fg)
        .id("portal-status-bar-plan-usage")
        .debug_selector(|| "portal-status-bar-plan-usage".to_owned())
        .cursor_pointer()
        .when_some(tooltip, |el, tip| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                crate::nav_rail::text_tooltip(tip.clone(), tip_theme, cx)
            })
        })
        .on_click(move |_, window, cx| {
            if let Some(action) = status_slot_action(StatusItemSlot::PlanUsage) {
                handler(action, window, cx);
            }
        })
        .child(icon(plan_usage_icon(), STATUS_ITEM_ICON_SIZE, chip_fg))
        .child(label.to_owned())
}

#[cfg(test)]
pub(crate) fn build_plan_usage_chip(
    label: &str,
    chip_fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    build_plan_usage_chip_with_tooltip(label, chip_fg, None, theme, on_action)
}

/// Returns the `system-resources` glyph (`6ecdb1f5` `system-resources-statusbar.tsx:148`
/// `Activity -> pixel-icons.ts:21` `chart-line`).
pub(crate) const fn system_resources_icon() -> Icon {
    Icon::Activity
}

/// Renders the `system-resources` chip (`6ecdb1f5` `system-resources-statusbar.tsx:145-150`).
pub(crate) fn build_system_resources_chip(
    label: &str,
    chip_fg: Hsla,
    theme: &Theme,
) -> Stateful<Div> {
    status_chip(theme, chip_fg)
        .id("portal-status-bar-system-resources")
        .debug_selector(|| "portal-status-bar-system-resources".to_owned())
        .child(icon(
            system_resources_icon(),
            STATUS_ITEM_ICON_SIZE,
            chip_fg,
        ))
        .child(label.to_owned())
}

#[cfg(test)]
#[path = "status_bar_items_tests.rs"]
mod tests;

#[cfg(test)]
mod plan_usage_tests {
    use super::*;
    use crate::status_bar::status_bar_menu_items;

    #[test]
    fn plan_usage_thresholds_tooltip_and_menu_visibility() {
        assert_eq!(plan_usage_tone(0), PlanUsageTone::Normal);
        assert_eq!(plan_usage_tone(4_999), PlanUsageTone::Normal);
        assert_eq!(plan_usage_tone(5_000), PlanUsageTone::Warning);
        assert_eq!(plan_usage_tone(7_999), PlanUsageTone::Warning);
        assert_eq!(plan_usage_tone(8_000), PlanUsageTone::Danger);
        assert_eq!(plan_usage_tone(10_000), PlanUsageTone::Danger);

        assert_eq!(plan_usage_bp_from_label("Today <1%"), Some(50));
        assert_eq!(plan_usage_bp_from_label("Today 62%"), Some(6_200));
        assert_eq!(plan_usage_bp_from_label("invalid"), None);

        let theme = Theme::dark();
        let base = theme.text_primary();
        let meta_warn = PlanUsageMeta {
            used_bp: Some(5_000),
            resets_at_ms: Some(1_000 + 7_200_000),
            now_ms: 1_000,
        };
        let meta_danger = PlanUsageMeta {
            used_bp: Some(8_100),
            resets_at_ms: None,
            now_ms: 1_000,
        };
        assert_eq!(plan_usage_fg("Today 49%", None, base, &theme), base);
        assert_eq!(
            plan_usage_fg("Today 50%", Some(&meta_warn), base, &theme),
            theme.status_warning()
        );
        assert_eq!(
            plan_usage_fg("Today 81%", Some(&meta_danger), base, &theme),
            theme.status_danger()
        );

        assert_eq!(
            plan_usage_tooltip(5_000, Some(1_000 + 7_200_000), 1_000),
            "50% of your plan's usage used · resets in 2h · open Billing"
        );
        assert_eq!(
            plan_usage_tooltip(8_000, None, 1_000),
            "80% of your plan's usage used · open Billing"
        );

        let empty = StatusBarModel::default();
        assert!(
            status_bar_menu_items(&empty)
                .iter()
                .all(|s| s.id != "plan-usage")
        );
        let blank = StatusBarModel {
            plan_usage: Some("  ".to_owned()),
            ..StatusBarModel::default()
        };
        assert!(
            status_bar_menu_items(&blank)
                .iter()
                .all(|s| s.id != "plan-usage")
        );
        let active = StatusBarModel {
            plan_usage: Some("Today 42%".to_owned()),
            ..StatusBarModel::default()
        };
        assert!(
            status_bar_menu_items(&active)
                .iter()
                .any(|s| s.id == "plan-usage")
        );

        sync_plan_usage_meta(Some("Today 50%"), Some(meta_warn));
        assert_eq!(plan_usage_meta_for("Today 50%"), Some(meta_warn));
        assert_eq!(plan_usage_meta_for("Today 80%"), None);
        sync_plan_usage_meta(None, None);
        assert_eq!(plan_usage_meta_for("Today 50%"), None);
    }
}

#[cfg(test)]
#[path = "status_bar_menu_plugin_tests.rs"]
mod plugin_menu_tests;
