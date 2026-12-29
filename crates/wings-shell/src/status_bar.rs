//! Slim bottom Portal status bar displaying workspace, usage, cache, throughput,
//! mode, and version readouts plus the collapse toggle.

use std::collections::{BTreeSet, HashMap};
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, BoxShadow, Deferred, Div, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    div, point,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    colors, font_size, line_height_px, opacity, radius, spacing, z_index,
};
use wings_ui::{Theme, icon::icon, z_order};

use crate::model::{NavDestination, ShellAction, ShellActionHandler, ShellState, StatusBarModel};

#[path = "status_bar_items.rs"]
pub(crate) mod status_bar_items;
#[path = "status_bar_menu.rs"]
mod status_bar_menu;

use crate::chip_menu::ChipMenuKind;
use crate::context_usage_panel::{ContextChipData, build_context_usage_chip};
use crate::plugin_contrib::plugin_status_chips;
use crate::status_chip::{opens_menu, reachable, slot_name, slot_tip, tabular_nums, with_shortcut};
use crate::status_fit::{self, FitPlan, spreads_inner};
use crate::status_move::MovableChip;
use crate::status_order::{self, StatusLift};
pub use status_bar_items::{
    PLAN_USAGE_DANGER_BP, PLAN_USAGE_WARN_BP, PlanUsageMeta, PlanUsageTone,
    plan_usage_bp_from_label, plan_usage_fg, plan_usage_tone, plan_usage_tooltip,
    status_bar_menu_items, sync_plan_usage_meta,
};
pub(crate) use status_bar_items::{StatusItemSlot, all_chat_status_slots};
use status_bar_items::{
    build_cache_hit_chip, build_plan_usage_chip_with_tooltip, build_prompt_cache_chip,
    build_running_timer_chip, build_session_timer_chip, build_system_resources_chip,
    build_tokens_per_second_chip, context_usage_bar_label, context_usage_chip_label,
    filter_chat_status_slots, format_cache_hit_rate, format_tokens_per_second, non_empty_trimmed,
    non_empty_version, plan_usage_meta_for, prompt_cache_chip_label, prompt_cache_glyph,
    short_version, workspace_chip_label,
};
use status_bar_menu::emit_open_menu;
pub use status_bar_menu::{
    STATUS_BAR_CMD_CLOSE, STATUS_BAR_CMD_HIDE_BAR, STATUS_BAR_CMD_PREFIX, STATUS_BAR_CMD_RESET,
    STATUS_BAR_CMD_SHOW_ALL, STATUS_BAR_ITEMS, STATUS_BAR_MENU_GAP, STATUS_BAR_MENU_MARGIN,
    STATUS_BAR_MENU_WIDTH, STATUSBAR_HIDDEN_BY_DEFAULT, StatusItemSpec,
    build_status_bar_menu_surface, clamp_status_bar_menu_anchor, default_hidden_status_items,
    estimated_status_bar_menu_height, is_status_bar_layout_default, is_status_item_locked,
    render_status_bar_menu, render_status_bar_menu_in_viewport, status_bar_open_command,
    status_bar_toggle_command, visible_status_item_ids,
};

/// Applies a `statusbar:*` command and closes `context_usage_panel` when dismissed or hidden.
pub fn apply_status_bar_command(state: &mut ShellState, cmd: &str) -> bool {
    let ok = status_bar_menu::apply_status_bar_command(state, cmd);
    if ok {
        state.chip_menu = None;
    }
    crate::context_usage_panel::clear_panel_after_status_cmd(state, cmd, ok);
    ok
}

/// Height of the bottom status bar floor band beneath the workspace card (40px / `--portal-status-bar-open-inset`).
pub const STATUS_BAR_BAND_HEIGHT: f32 = spacing::PORTAL_STATUS_BAR_OPEN_INSET;
/// Height of an individual status chip (20px).
pub const STATUS_CHIP_HEIGHT: f32 = spacing::PORTAL_STATUS_BAR_HEIGHT;

const APPROVAL_OFF_TINT_ALPHA: f32 = 0.14;

/// Rest opacity for the Portal status bar (`0.95` / `--portal-status-bar-rest-opacity`).
pub fn status_bar_rest_opacity(theme: &Theme) -> f32 {
    opacity("portal-status-bar-rest-opacity")
        .map(|pair| theme.scalar(pair))
        .unwrap_or(0.95)
}

/// Formats a token count compactly (`950`, `42k`, `462.5k`, `1M`), matching
/// Hermes Desktop's `compactNumber` (drops trailing `.0`).
pub fn format_tokens_compact(count: u64) -> String {
    wings_protocol::core::status::compact(count)
}

/// Computes the effective context percentage clamped to `0.0..=100.0` from
/// explicit or used/max fields, ignoring non-finite values and `max == 0`.
pub fn effective_context_pct(model: &StatusBarModel) -> Option<f32> {
    if let Some(pct) = model.context_pct.filter(|pct| pct.is_finite()) {
        return Some(pct.clamp(0.0, 100.0) + 0.0);
    }
    match (model.context_used, model.context_max) {
        (Some(used), Some(max)) if max > 0 => {
            let ratio = (used as f64 / max as f64) * 100.0;
            ratio
                .is_finite()
                .then_some(ratio.clamp(0.0, 100.0) as f32 + 0.0)
        }
        _ => None,
    }
}

/// Formats the context usage chip primary label (`{used}/{max}`, optional `~`
/// when estimated, or `{used} tok` without a known window) matching `6ecdb1f5`
/// `lib/statusbar.tsx:45-60`.
pub fn format_context_usage(model: &StatusBarModel) -> Option<String> {
    let mark = if model.context_estimated { "~" } else { "" };
    match (model.context_used, model.context_max) {
        (Some(used), Some(max)) if max > 0 => Some(format!(
            "{mark}{}/{}",
            format_tokens_compact(used),
            format_tokens_compact(max)
        )),
        (Some(used), _) if used > 0 => Some(format!("{mark}{} tok", format_tokens_compact(used))),
        (None, _) => effective_context_pct(model).map(|pct| format!("{pct:.0}%")),
        _ => None,
    }
}

/// Formats the prompt cache chip label when live or carrying a finite hit rate.
pub fn format_cache_status(model: &StatusBarModel) -> Option<String> {
    let rate = model.cache_hit_pct.and_then(format_cache_hit_rate);
    match (model.cache_live, rate) {
        (true, Some(rate)) => Some(format!("cache live · {rate}")),
        (true, None) => Some("cache live".to_string()),
        (false, Some(rate)) => Some(format!("cache {rate}")),
        (false, None) => None,
    }
}

fn format_version(role: &str, version: &str) -> String {
    let trimmed = short_version(version);
    format!("{role} v{trimmed}")
}

/// Formats a version chip label with an optional update suffix, defaulting to
/// `"(update)"` from `wings-i18n` when `has_update` is set without `hint`.
pub(crate) fn format_version_with_hint(
    role: &str,
    version: &str,
    has_update: bool,
    hint: Option<&str>,
) -> String {
    let base = format_version(role, version);
    if let Some(suffix) = non_empty_trimmed(hint) {
        format!("{base} {suffix}")
    } else if has_update {
        format!("{base} ({})", strings::SHELL_STATUSBAR_UPDATE)
    } else {
        base
    }
}

pub(crate) fn version_chip_fg(has_update: bool, theme: &Theme) -> Hsla {
    if has_update {
        theme.text_brand()
    } else {
        theme.text_primary()
    }
}

pub(crate) const fn workspace_chip_icon(is_home: bool) -> Icon {
    if is_home { Icon::Home } else { Icon::Folder }
}

fn status_chip_fill(theme: &Theme) -> Hsla {
    theme.token_color("portal-status-chip-fill", colors::PORTAL_STATUS_CHIP_FILL)
}

fn approval_mode_off_fill(theme: &Theme) -> Hsla {
    status_chip_fill(theme).blend(theme.status_warning().opacity(APPROVAL_OFF_TINT_ALPHA))
}

pub(crate) fn status_chip(theme: &Theme, fg: Hsla) -> Div {
    div()
        .flex_none()
        .h(px(STATUS_CHIP_HEIGHT))
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(status_chip_fill(theme))
        .text_color(fg)
        .font_family(wings_ui::faces::signal())
        .font_features(tabular_nums())
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_display())
        .whitespace_nowrap()
}

fn normalize_display_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return String::new();
    }
    let collapse = |s: &str| {
        let mut out = String::with_capacity(s.len());
        let mut prev_slash = false;
        for ch in s.chars() {
            if ch == '/' {
                if !prev_slash {
                    out.push('/');
                }
                prev_slash = true;
            } else {
                out.push(ch);
                prev_slash = false;
            }
        }
        out
    };
    let mut path = if let Some(rest) = trimmed.strip_prefix("//") {
        format!("//{}", collapse(rest))
    } else {
        collapse(&trimmed)
    };
    let is_drive_root = |s: &str| {
        let b = s.as_bytes();
        b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
    };
    if path.len() > 1 && path.ends_with('/') && !is_drive_root(&path) {
        while path.len() > 1 && path.ends_with('/') && !is_drive_root(&path) {
            path.pop();
        }
    }
    path
}

/// Returns the compact leaf label for a workspace path matching `519585b`
/// `lib/display-path.ts:154-168` (`pathLeaf`, used by `workspace-statusbar-item.tsx:188`).
pub fn workspace_cwd_label(raw: &str) -> String {
    let path = normalize_display_path(raw);
    if path.is_empty() || path == "/" || path == "~" {
        return path;
    }
    let b = path.as_bytes();
    if b[0].is_ascii_alphabetic() && b.get(1) == Some(&b':') {
        if b.len() == 2 {
            return format!("{path}/");
        }
        if b.len() == 3 && b[2] == b'/' {
            return path;
        }
    }
    path.rsplit('/')
        .find(|seg| !seg.is_empty())
        .map(str::to_owned)
        .unwrap_or(path)
}

fn version_chip_action() -> ShellAction {
    ShellAction::SelectNav(NavDestination::Updates)
}

fn build_cwd_chip(
    label: String,
    model: &StatusBarModel,
    chip_fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let chip = status_chip(theme, chip_fg)
        .id("portal-status-bar-cwd")
        .debug_selector(|| "portal-status-bar-cwd".to_string())
        .min_w_0()
        .flex_shrink(1.0)
        .child(icon(workspace_chip_icon(model.cwd_is_home), 12.0, chip_fg))
        .child(div().min_w_0().truncate().child(label));
    let chip = reachable(
        chip,
        slot_name(StatusItemSlot::WorkspaceCwd),
        slot_tip(StatusItemSlot::WorkspaceCwd, model),
        theme,
    );
    opens_menu(chip, ChipMenuKind::Workspace, on_action)
}

fn apply_min_w(chip: Stateful<Div>, min_w: Option<f32>, spread: bool) -> Stateful<Div> {
    match min_w {
        Some(w) if spread => chip.min_w(px(w)).justify_between(),
        Some(w) => chip.min_w(px(w)),
        None => chip,
    }
}

fn build_approval_mode_chip(
    label: &str,
    model: &StatusBarModel,
    min_w: Option<f32>,
    chip_fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    // Matches `6ecdb1f5` `approval-mode-menu.tsx:172` (`size-3.5` = 14px) and
    // `portal-status-bar.css:134-137` (14% `--portal-status-attention` over chip fill).
    let label = if model.approvals_per_agent {
        strings::SHELL_APPROVAL_MODE_PER_PROFILE
    } else {
        label
    };
    let (chip, glyph) = if model.approvals_off && !model.approvals_per_agent {
        let warn = theme.status_warning();
        (
            status_chip(theme, warn).bg(approval_mode_off_fill(theme)),
            icon(Icon::ShieldOff, 14.0, warn),
        )
    } else {
        let dim = if model.approvals_unread { 0.4 } else { 0.7 };
        (
            status_chip(theme, chip_fg),
            icon(Icon::Shield, 14.0, chip_fg.opacity(dim)),
        )
    };
    let chip = chip
        .id("portal-status-bar-approval-mode")
        .debug_selector(|| "portal-status-bar-approval-mode".to_string())
        .child(glyph)
        .child(label.to_owned());
    let chip = apply_min_w(chip, min_w, false);
    let chip = reachable(
        chip,
        slot_name(StatusItemSlot::ApprovalMode),
        slot_tip(StatusItemSlot::ApprovalMode, model),
        theme,
    );
    opens_menu(chip, ChipMenuKind::Approval, on_action)
}

fn build_version_chip(
    (role, version): (&'static str, &str),
    (has_update, hint): (bool, Option<&str>),
    min_w: Option<f32>,
    fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let handler = on_action.clone();
    let selector = format!("portal-status-bar-{role}-version");
    let chip = status_chip(theme, fg)
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            let action = if role == "client" {
                ShellAction::OpenSettingsRoute("/settings?tab=about&page=wings-update")
            } else {
                version_chip_action()
            };
            handler(action, window, cx);
        })
        .child(icon(Icon::Hash, 12.0, fg))
        .child(format_version_with_hint(role, version, has_update, hint));
    let name = if role == "client" {
        "Hermes Wings"
    } else {
        strings::SHELL_STATUSBAR_BACKEND
    };
    let tip = format!("{name} v{}", short_version(version));
    let chip = apply_min_w(chip, min_w, false);
    reachable(chip, name, Some(tip), theme)
}

/// Names the bar's toggle, with the shortcut that does the same.
fn toggle_tip(open: bool) -> String {
    let label = if open {
        strings::REDESIGN_PORTAL_STATUS_BAR_COLLAPSE
    } else {
        strings::REDESIGN_PORTAL_STATUS_BAR_OPEN
    };
    with_shortcut(label, "view.toggleStatusbar")
}

#[cfg(test)]
fn build_status_bar_surface(
    model: &StatusBarModel,
    is_hidden: impl Fn(&str) -> bool,
    order: (&[String], Option<&str>),
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    build_status_bar_surface_with_fit(model, is_hidden, order, None, theme, on_action)
}

fn build_status_bar_surface_with_fit(
    model: &StatusBarModel,
    is_hidden: impl Fn(&str) -> bool,
    (shown, lifted): (&[String], Option<&str>),
    fit: Option<&FitPlan>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let toggle_handler = on_action.clone();
    let chip_fg = theme.text_primary();
    let context_fg = match effective_context_pct(model) {
        Some(pct) if pct >= 95.0 => theme.status_danger(),
        Some(pct) if pct >= 85.0 => theme.status_warning(),
        _ => chip_fg,
    };
    let min_w = |id: &str| fit.and_then(|plan| plan.min_width(id));

    let chips = filter_chat_status_slots(model, &is_hidden)
        .into_iter()
        .filter_map(|slot| {
            let slot_w = min_w(slot.id());
            let spread = spreads_inner(slot);
            let chip: Option<AnyElement> = match slot {
                StatusItemSlot::WorkspaceCwd => workspace_chip_label(model).map(|label| {
                    build_cwd_chip(label, model, chip_fg, theme, on_action).into_any_element()
                }),
                StatusItemSlot::RunningTimer => non_empty_trimmed(model.running_timer.as_deref())
                    .map(|raw| {
                        let chip = apply_min_w(
                            build_running_timer_chip(raw, chip_fg, theme),
                            slot_w,
                            spread,
                        );
                        reachable(chip, slot_name(slot), slot_tip(slot, model), theme)
                            .into_any_element()
                    }),
                StatusItemSlot::ContextUsage => context_usage_chip_label(model).map(|label| {
                    let data = ContextChipData {
                        label,
                        bar: context_usage_bar_label(model),
                        compressions: model.compressions,
                        min_w: slot_w,
                    };
                    build_context_usage_chip(data, context_fg, theme, on_action).into_any_element()
                }),
                StatusItemSlot::CacheHitRate => model
                    .cache_hit_pct
                    .and_then(format_cache_hit_rate)
                    .map(|rate| {
                        let chip =
                            apply_min_w(build_cache_hit_chip(rate, chip_fg, theme), slot_w, spread);
                        reachable(chip, slot_name(slot), slot_tip(slot, model), theme)
                            .into_any_element()
                    }),
                StatusItemSlot::PromptCache => prompt_cache_chip_label(model).map(|label| {
                    let chip = apply_min_w(
                        build_prompt_cache_chip(label, prompt_cache_glyph(model), chip_fg, theme),
                        slot_w,
                        spread,
                    );
                    let chip = reachable(chip, slot_name(slot), slot_tip(slot, model), theme);
                    if model.cache_miss.is_some() {
                        // Keep the pre-click focus as the return target. Keyboard activation
                        // still returns to the chip itself.
                        let chip =
                            chip.on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default());
                        opens_menu(chip, ChipMenuKind::PromptCache, on_action).into_any_element()
                    } else {
                        chip.into_any_element()
                    }
                }),
                StatusItemSlot::TokensPerSecond => model
                    .tokens_per_sec
                    .and_then(format_tokens_per_second)
                    .map(|label| {
                        let chip = apply_min_w(
                            build_tokens_per_second_chip(label, chip_fg, theme),
                            slot_w,
                            spread,
                        );
                        reachable(chip, slot_name(slot), slot_tip(slot, model), theme)
                            .into_any_element()
                    }),
                StatusItemSlot::SessionTimer => non_empty_trimmed(model.session_timer.as_deref())
                    .map(|raw| {
                        let chip = apply_min_w(
                            build_session_timer_chip(raw, chip_fg, theme),
                            slot_w,
                            spread,
                        );
                        reachable(chip, slot_name(slot), slot_tip(slot, model), theme)
                            .into_any_element()
                    }),
                StatusItemSlot::PlanUsage => {
                    non_empty_trimmed(model.plan_usage.as_deref()).map(|label| {
                        let meta = plan_usage_meta_for(label);
                        let fg = plan_usage_fg(label, meta.as_ref(), chip_fg, theme);
                        let tip = meta
                            .as_ref()
                            .and_then(|m| m.used_bp)
                            .or_else(|| plan_usage_bp_from_label(label))
                            .map(|bp| {
                                let resets = meta.as_ref().and_then(|m| m.resets_at_ms);
                                let now = meta.as_ref().map_or(0, |m| m.now_ms);
                                plan_usage_tooltip(bp, resets, now)
                            });
                        let chip = apply_min_w(
                            build_plan_usage_chip_with_tooltip(label, fg, tip, theme, on_action),
                            slot_w,
                            spread,
                        );
                        reachable(chip, slot_name(slot), None, theme).into_any_element()
                    })
                }
                StatusItemSlot::SystemResources => {
                    non_empty_trimmed(model.system_resources.as_deref()).map(|label| {
                        let chip = apply_min_w(
                            build_system_resources_chip(label, chip_fg, theme),
                            slot_w,
                            spread,
                        );
                        let chip = reachable(chip, slot_name(slot), None, theme);
                        opens_menu(chip, ChipMenuKind::Resources, on_action).into_any_element()
                    })
                }
                StatusItemSlot::ApprovalMode => model.mode_label.as_deref().and_then(|mode| {
                    let trimmed = mode.trim();
                    (!trimmed.is_empty()).then(|| {
                        build_approval_mode_chip(trimmed, model, slot_w, chip_fg, theme, on_action)
                            .into_any_element()
                    })
                }),
            };
            Some((slot.id().to_owned(), slot_name(slot).to_owned(), chip?))
        })
        .chain(
            plugin_status_chips(model, chip_fg, theme, on_action, min_w)
                .into_iter()
                .filter(|(id, _, _)| !is_hidden(id)),
        );
    let mut chips: HashMap<String, (String, AnyElement)> =
        chips.map(|(id, label, chip)| (id, (label, chip))).collect();
    let movable = shown.iter().filter_map(|id| {
        let (label, chip) = chips.remove(id)?;
        Some(MovableChip {
            id: id.clone(),
            label,
            lifted: lifted == Some(id.as_str()),
            shrinks: id == StatusItemSlot::WorkspaceCwd.id(),
            chip,
            theme: *theme,
            handler: on_action.clone(),
        })
    });
    let items = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(spacing::PORTAL_STATUS_BAR_GAP))
        .overflow_hidden()
        .children(movable);

    let toggle_btn = div()
        .id("portal-status-bar-toggle")
        .debug_selector(|| "portal-status-bar-toggle".to_string())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(STATUS_CHIP_HEIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(status_chip_fill(theme))
        .cursor_pointer()
        .on_click(move |_, window, cx| toggle_handler(ShellAction::ToggleStatusBar, window, cx))
        .child(icon(
            Icon::StatusBarToggle,
            spacing::PORTAL_STATUS_BAR_GLYPH,
            chip_fg,
        ));
    let toggle_btn = reachable(
        toggle_btn,
        strings::REDESIGN_PORTAL_STATUS_BAR_COLLAPSE,
        Some(toggle_tip(true)),
        theme,
    );

    let client_update = model.client_update_available || model.update_available;
    let backend_update = model.backend_update_available || model.update_available;
    let ver = |role, raw: Option<&str>, has_update: bool, hint: Option<&str>, mw: Option<f32>| {
        let fg = version_chip_fg(has_update, theme);
        non_empty_version(raw)
            .map(|v| build_version_chip((role, v), (has_update, hint), mw, fg, theme, on_action))
    };
    let rest_opacity = status_bar_rest_opacity(theme);
    div()
        .id("portal-status-bar-surface")
        .size_full()
        .pt(px(STATUS_BAR_BAND_HEIGHT
            - STATUS_CHIP_HEIGHT
            - spacing::PORTAL_STATUS_BAR_FLOOR))
        .pb(px(spacing::PORTAL_STATUS_BAR_FLOOR))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(spacing::PORTAL_STATUS_BAR_GAP))
        .overflow_hidden()
        .opacity(rest_opacity)
        .hover(|s| s.opacity(1.0))
        .child(items)
        .children(ver(
            "client",
            model.client_version.as_deref(),
            client_update,
            model.client_update_hint.as_deref(),
            fit.and_then(FitPlan::client_version_width),
        ))
        .children(ver(
            "backend",
            model.backend_version.as_deref(),
            backend_update,
            model.backend_update_hint.as_deref(),
            fit.and_then(FitPlan::backend_version_width),
        ))
        .child(toggle_btn)
}

#[derive(IntoElement)]
struct StatusBarSurface {
    model: StatusBarModel,
    hidden_ids: BTreeSet<String>,
    shown: Vec<String>,
    lifted: Option<String>,
    theme: Theme,
    on_action: ShellActionHandler,
    inset_x: f32,
    scope: u64,
}

impl RenderOnce for StatusBarSurface {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let memory = window.use_keyed_state("portal-status-bar-fit", cx, |_, _| {
            status_fit::FitMemory::default()
        });
        let available = (design(window.viewport_size().width) - self.inset_x).max(0.0);
        let fit = memory.update(cx, |mem, _| {
            mem.plan(
                &self.model,
                &self.shown,
                self.lifted.as_deref(),
                available,
                self.scope,
                window,
            )
        });
        wings_ui::work::count(|w| w.status_bar_builds += 1);
        build_status_bar_surface_with_fit(
            &self.model,
            |id| self.hidden_ids.contains(id) || fit.overflow_hidden.contains(id),
            (&self.shown, self.lifted.as_deref()),
            Some(&fit),
            &self.theme,
            &self.on_action,
        )
    }
}

fn render_status_bar_band(
    model: &StatusBarModel,
    hidden_ids: &BTreeSet<String>,
    (order, lift): (&[String], Option<&StatusLift>),
    (inset_x, scope): (f32, u64),
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let shown = status_order::shown(model, hidden_ids, order, lift);
    let right_handler = on_action.clone();
    div()
        .debug_selector(|| "portal-status-bar".to_string())
        .flex_none()
        .w_full()
        .h(px(STATUS_BAR_BAND_HEIGHT))
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            emit_open_menu(&right_handler, event.position, window, cx);
        })
        .child(StatusBarSurface {
            model: model.clone(),
            hidden_ids: hidden_ids.clone(),
            shown,
            lifted: lift.map(|lift| lift.id.clone()),
            theme: *theme,
            on_action: on_action.clone(),
            inset_x,
            scope,
        })
}

/// Renders the slim bottom Portal status bar transparently over the root canvas
/// floor with right-aligned chips and no top border (`portal-status-bar.css`).
pub fn render_status_bar(
    model: &StatusBarModel,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let hidden = default_hidden_status_items();
    render_status_bar_with_hidden(model, &hidden, (&[], None), theme, on_action)
}

/// Renders the bottom Portal status bar respecting `hidden_ids` (locked version
/// pills stay visible). Right-clicking anywhere on the band opens the menu.
pub fn render_status_bar_with_hidden(
    model: &StatusBarModel,
    hidden_ids: &BTreeSet<String>,
    order: (&[String], Option<&StatusLift>),
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    render_status_bar_band(model, hidden_ids, order, (0.0, 0), theme, on_action)
}

/// Renders only the bottom status-bar chip band for `state` (without the deferred
/// context-usage popover) so callers can cache the band separately from overlays.
pub fn render_status_bar_band_for_state(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let order = (state.status_order.as_slice(), state.status_lift.as_ref());
    let inset_x = state.docked_rail_width() + spacing::PORTAL_WORKSPACE_INSET_END;
    render_status_bar_band(
        &state.status_bar,
        &state.hidden_items,
        order,
        (inset_x, state.status_bar_scope),
        theme,
        on_action,
    )
}

#[cfg(test)]
pub(crate) fn render_status_bar_for_state(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    render_status_bar_band_for_state(state, theme, on_action).children(
        crate::context_usage_panel::render_context_usage_panel(state, theme, on_action),
    )
}

/// Renders the floating collapsed status-bar toggle anchored `7px` inside the
/// bottom-end corner of the workspace frame (`portal-status-bar.css:168-172`).
pub fn render_collapsed_status_bar_toggle(
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Deferred {
    let toggle_handler = on_action.clone();
    let right_handler = on_action.clone();
    let inset_end = spacing::PORTAL_WORKSPACE_INSET_END + spacing::PORTAL_STATUS_BAR_CORNER;
    let inset_bottom = spacing::PORTAL_WORKSPACE_INSET_BOTTOM + spacing::PORTAL_STATUS_BAR_CORNER;
    let rest_opacity = status_bar_rest_opacity(theme);
    let shadow = vec![BoxShadow {
        color: theme.color(colors::PORTAL_RAW_SHADOW_20),
        offset: point(px(0.0), px(1.0)),
        blur_radius: wings_ui::theme::css_shadow_blur(4.0),
        spread_radius: px(0.0),
        inset: false,
    }];

    let toggle = div()
        .id("portal-status-bar-toggle")
        .debug_selector(|| "portal-status-bar-toggle".to_string())
        .absolute()
        .right(px(inset_end))
        .bottom(px(inset_bottom))
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .size(px(STATUS_CHIP_HEIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY))
        .bg(theme.elevated())
        .shadow(shadow)
        .opacity(rest_opacity)
        .hover(|s| s.opacity(1.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            emit_open_menu(&right_handler, event.position, window, cx);
        })
        .on_click(move |_, window, cx| {
            toggle_handler(ShellAction::ToggleStatusBar, window, cx);
        })
        .child(icon(
            Icon::StatusBarToggle,
            spacing::PORTAL_STATUS_BAR_GLYPH,
            theme.text_primary(),
        ));
    let toggle = reachable(
        toggle,
        strings::REDESIGN_PORTAL_STATUS_BAR_OPEN,
        Some(toggle_tip(false)),
        theme,
    );
    z_order::deferred_layer(toggle, z_index::PORTAL_LAYER_STATUS_BAR as usize)
}

#[cfg(test)]
#[path = "status_bar_tests.rs"]
mod tests;
