//! Anchored `NotificationBell` popover rendered beside the bottom of the left
//! navigation rail (`fefaa46` `apps/desktop/src/app/discovery/notification-tray.tsx`,
//! `tray-items.tsx`, and `discovery.css`).

use gpui::{
    Anchor, AnyElement, App, Bounds, BoxShadow, Deferred, Div, Edges, Element, ElementId,
    GlobalElementId as Gid, Hsla, InspectorElementId as Iid, InteractiveElement, IntoElement,
    LayoutId, ParentElement, Pixels, Point, Size, StatefulInteractiveElement, Styled, Window,
    anchored, div, linear_color_stop, linear_gradient, point, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::{format_plural, strings};
use wings_icons::generated::Icon;
use wings_protocol::core::mail::TrayItemId;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon_sized;
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::model::{
    FreeTierNoticeCard, MobileAppNoticeCard, NotificationTrayRow, ShellAction, ShellActionHandler,
    ShellState,
};
use crate::nav_rail::{
    RAIL_BODY_BOTTOM_PAD, RAIL_ROW_HEIGHT_EXPANDED, bottom_nav_items, collapsed_rail_metrics,
};
use crate::overlays::{lazy_in_viewport, stop_mouse_down, transparent_dismiss_backdrop};
pub use crate::validate_portal_cta_url;

#[path = "notification_tray_card.rs"]
mod card;
use card::{Emphasis, TrayCardData, TrayCta, badge_of, close_button, render_card};
#[cfg(test)]
pub(super) use card::{build_activate_button, build_dismiss_button};

/// Prefix for `ShellAction::RunCommand` messages emitted by the notification tray.
pub const NOTIF_CMD_PREFIX: &str = "notif:";
/// Command dismissing the open notification tray popover.
pub const NOTIF_CMD_CLOSE: &str = "notif:close";
/// Command marking all visible notification rows as read.
pub const NOTIF_CMD_MARK_ALL_READ: &str = "notif:mark-all-read";

/// Command opening the introduction over a chat.
pub const NOTIF_CMD_INTRODUCTION: &str = "notif:introduction";

/// The phone app's page, opened by the mobile card's action (`HERMES_MOBILE_URL`).
pub const HERMES_MOBILE_URL: &str = "https://hermesagent.com/mobile";

/// Fixed width of `.discovery-tray` (`28.5rem`).
pub const NOTIFICATION_TRAY_WIDTH: f32 = 456.0;
/// Side padding of the tray's header, list and footer (`1rem`).
pub const NOTIFICATION_TRAY_PADDING: f32 = 16.0;

/// `.discovery-tray-wing`: 12rem tall at the artwork's own ratio, gone after 174px.
const WING_HEIGHT: f32 = 192.0;
const WING_ASPECT: f32 = 78.1 / 156.92;
const WING_FADE_HEIGHT: f32 = 174.0;
const WING_OPACITY: f32 = 0.17;

const RAIL_EXPANDED_GROUP_GAP: f32 = 2.0;
const VIEWPORT_EDGE_MARGIN: f32 = 8.0;
const VIEWPORT_TOP_MARGIN: f32 = 16.0;
const BOTTOM_SNAP_Y: f32 = 100_000.0;

/// Footer count line (`notification-tray.tsx` `copy.tray.notifications(total)`).
pub(crate) fn tray_total_label(total: usize) -> String {
    const KEY: &str = "redesign.discovery.tray.notifications";
    format_plural(KEY, total).unwrap_or_default()
}

/// Formats the `notif:dismiss:{id}` command for clearing a single tray row.
pub fn notif_dismiss_command(id: &str) -> String {
    format!("{NOTIF_CMD_PREFIX}dismiss:{id}")
}

/// Formats the `notif:activate:{id}` command for invoking a row's primary action.
pub fn notif_activate_command(id: &str) -> String {
    format!("{NOTIF_CMD_PREFIX}activate:{id}")
}

fn anchor_for_metrics(
    (collapsed, rail_w): (bool, f32),
    bottom_count: usize,
    viewport_h: f32,
) -> (f32, f32) {
    let left_x = rail_w + spacing::PORTAL_SPACE_TIGHT;
    let rows_below = bottom_count.saturating_sub(1) as f32;
    let (row_h, gap) = if collapsed {
        collapsed_rail_metrics(viewport_h)
    } else {
        (RAIL_ROW_HEIGHT_EXPANDED, RAIL_EXPANDED_GROUP_GAP)
    };
    (left_x, RAIL_BODY_BOTTOM_PAD + rows_below * (row_h + gap))
}

/// Computes `(left_x, bottom_inset)` placing the tray `PORTAL_SPACE_TIGHT` past
/// the left nav rail, bottom-aligned with the `Notifications` footer row.
#[cfg(test)]
pub(crate) fn notification_tray_anchor(state: &ShellState, viewport_h: f32) -> (f32, f32) {
    anchor_for_metrics(
        (state.rail_collapsed, state.rail_width()),
        bottom_nav_items(state).len(),
        viewport_h,
    )
}

fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

fn opt_str(s: &Option<String>) -> Option<&str> {
    s.as_deref().and_then(non_empty)
}

/// A 1px rim drawn outside an element, like CSS `box-shadow: 0 0 0 1px`.
fn ring_shadow(color: Hsla) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(1.0),
        inset: false,
    }
}

fn row_card(idx: usize, row: &NotificationTrayRow) -> TrayCardData {
    let emphasis = if row.unseen {
        Emphasis::Primary
    } else {
        Emphasis::Tertiary
    };
    let cta =
        opt_str(&row.action_label).map(|l| TrayCta::activate(idx, &row.id, l.to_owned(), emphasis));
    TrayCardData {
        id: row.id.clone(),
        headline: row.title.clone(),
        summary: non_empty(&row.description).map(str::to_owned),
        when: opt_str(&row.when).map(str::to_owned),
        ctas: cta.into_iter().collect(),
        dismissible: true,
        unseen: row.unseen,
        ..TrayCardData::default()
    }
}

fn free_tier_card(
    idx: usize,
    row: Option<&NotificationTrayRow>,
    card: Option<&FreeTierNoticeCard>,
) -> TrayCardData {
    let id = TrayItemId::FreeTierNotice.slug();
    let title = card
        .and_then(|c| non_empty(&c.title))
        .or_else(|| row.and_then(|r| non_empty(&r.title)));
    let body = card
        .and_then(|c| opt_str(&c.body))
        .or_else(|| row.and_then(|r| non_empty(&r.description)));
    let unseen = row.is_some_and(|r| r.unseen) || card.is_some_and(|c| c.unseen);
    let dismissible = card.and_then(|c| c.dismissible).unwrap_or(true);
    // A pinned account condition keeps its loud action after it is read.
    let emphasis = if unseen || !dismissible {
        Emphasis::Primary
    } else {
        Emphasis::Tertiary
    };
    let cta = card.and_then(|c| {
        let external = opt_str(&c.cta_url).is_some_and(|u| validate_portal_cta_url(u).is_some());
        // A live row without an external destination asks the host to open sign-in.
        if !external && row.and_then(|r| opt_str(&r.action_label)).is_none() {
            return None;
        }
        let label = opt_str(&c.cta_label).unwrap_or(strings::COMMON_CONTINUE);
        Some(TrayCta {
            external,
            ..TrayCta::activate(idx, id, label.to_owned(), emphasis)
        })
    });
    TrayCardData {
        id: id.to_owned(),
        headline: title.unwrap_or_default().to_owned(),
        summary: body.map(str::to_owned),
        badge: card.and_then(|c| badge_of(&c.badge, c.tone)),
        ctas: cta.into_iter().collect(),
        dismissible,
        unseen,
        ..TrayCardData::default()
    }
}

fn mobile_app_card(
    idx: usize,
    row: Option<&NotificationTrayRow>,
    card: Option<&MobileAppNoticeCard>,
) -> TrayCardData {
    use strings as S;
    let id = TrayItemId::MobileApp.slug();
    let cloud = card.is_some_and(|c| c.offer_cloud);
    let unseen = row.is_some_and(|r| r.unseen) || card.is_some_and(|c| c.unseen);
    // The card brings news rather than asking for anything, so its action is the quiet one.
    let emphasis = if unseen {
        Emphasis::Secondary
    } else {
        Emphasis::Tertiary
    };
    let mut ctas = Vec::new();
    if card.is_some_and(|c| c.cta_url.as_deref() == Some(HERMES_MOBILE_URL)) {
        let label = S::REDESIGN_DISCOVERY_MOBILE_APP_ACTION.to_owned();
        ctas.push(TrayCta {
            external: true,
            ..TrayCta::activate(idx, id, label, emphasis)
        });
    }
    if cloud {
        let p = "portal-notif-activate-secondary";
        ctas.push(TrayCta {
            id: format!("{p}-{idx}-{id}"),
            selector: format!("{p}-{id}"),
            command: notif_activate_command(&format!("{id}:cloud")),
            label: S::REDESIGN_DISCOVERY_MOBILE_APP_CLOUD_ACTION.to_owned(),
            emphasis,
            external: false,
        });
    }
    let summary = if cloud {
        S::REDESIGN_DISCOVERY_MOBILE_APP_CLOUD_DESCRIPTION
    } else {
        S::REDESIGN_DISCOVERY_MOBILE_APP_DESCRIPTION
    };
    TrayCardData {
        id: id.to_owned(),
        headline: S::REDESIGN_DISCOVERY_MOBILE_APP_TITLE.to_owned(),
        summary: Some(summary.to_owned()),
        qr: true,
        ctas,
        dismissible: true,
        unseen,
        ..TrayCardData::default()
    }
}

enum TrayEntryView<'a> {
    Row(&'a NotificationTrayRow),
    FreeTier(Option<&'a NotificationTrayRow>),
    MobileApp(Option<&'a NotificationTrayRow>),
}

impl TrayEntryView<'_> {
    fn id(&self) -> &str {
        match self {
            Self::Row(r) => &r.id,
            Self::FreeTier(_) => TrayItemId::FreeTierNotice.slug(),
            Self::MobileApp(_) => TrayItemId::MobileApp.slug(),
        }
    }

    fn unseen(&self, state: &ShellState) -> bool {
        let ru = |r: &Option<&NotificationTrayRow>| r.is_some_and(|x| x.unseen);
        match self {
            Self::Row(r) => r.unseen,
            Self::FreeTier(r) => ru(r) || state.free_tier_notice.as_ref().is_some_and(|x| x.unseen),
            Self::MobileApp(r) => {
                ru(r) || state.mobile_app_notice.as_ref().is_some_and(|x| x.unseen)
            }
        }
    }
}

fn slot_of(id: &str) -> usize {
    TrayItemId::ALL
        .iter()
        .position(|t| t.slug() == id)
        .unwrap_or(TrayItemId::ALL.len())
}

fn collect_tray_entries(state: &ShellState) -> Vec<TrayEntryView<'_>> {
    let (ft_slug, ma_slug) = (
        TrayItemId::FreeTierNotice.slug(),
        TrayItemId::MobileApp.slug(),
    );
    let ft_ok = state
        .free_tier_notice
        .as_ref()
        .is_some_and(|c| non_empty(&c.title).is_some());
    let (mut out, mut seen_ft, mut seen_ma) = (Vec::new(), false, false);
    for row in &state.notification_items {
        if row.id == ft_slug {
            seen_ft = true;
            if ft_ok || non_empty(&row.title).is_some() {
                out.push(TrayEntryView::FreeTier(Some(row)));
            }
        } else if row.id == ma_slug {
            seen_ma = true;
            out.push(TrayEntryView::MobileApp(Some(row)));
        } else {
            out.push(TrayEntryView::Row(row));
        }
    }
    for (add, entry) in [
        (!seen_ft && ft_ok, TrayEntryView::FreeTier(None)),
        (
            !seen_ma && state.mobile_app_notice.is_some(),
            TrayEntryView::MobileApp(None),
        ),
    ] {
        if add {
            let s = slot_of(entry.id());
            let pos = out
                .iter()
                .position(|e| slot_of(e.id()) > s)
                .unwrap_or(out.len());
            out.insert(pos, entry);
        }
    }
    out
}

/// Which heading a row is filed under (`TraySection`).
fn is_app_update(id: &str) -> bool {
    [
        TrayItemId::AppUpdate,
        TrayItemId::BackendUpdateWait,
        TrayItemId::NewVersion,
    ]
    .iter()
    .any(|t| t.slug() == id)
}

/// The wing engraving in the tray's top corner, fading out over its lower half. The fade is the
/// tray's own flat fill laid over the wing, because GPUI has no gradient masks.
fn tray_wing(theme: &Theme) -> Div {
    let ink = theme.text_primary().opacity(WING_OPACITY);
    let width = WING_HEIGHT * WING_ASPECT;
    let wing = icon_sized(Icon::HermesWingMask, width, WING_HEIGHT, ink);
    let base = theme.elevated();
    let fade = linear_gradient(
        180.0,
        linear_color_stop(base.opacity(0.0), 0.0),
        linear_color_stop(base, 1.0),
    );
    let mut d = div().absolute().top_0().right_0().overflow_hidden();
    d = d.w(px(width)).h(px(WING_FADE_HEIGHT));
    d = d.debug_selector(|| "portal-notification-tray-wing".to_owned());
    d.child(div().absolute().top_0().right_0().child(wing))
        .child(div().absolute().inset_0().bg(fade))
}

fn tray_header(unread: usize, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    let mut title = div()
        .font_family(wings_ui::faces::display())
        .line_height(relative(1.15));
    title = title.debug_selector(|| "portal-notification-tray-heading".to_owned());
    title = title.text_size(px(font_size::PORTAL_TYPE_TRAY_TITLE_SIZE));
    title = title.font_weight(Theme::weight_display());
    title = title.text_color(theme.text_primary());
    let mut heading = div().min_w_0().flex().items_center().gap(px(8.0));
    heading = heading.child(title.child(strings::REDESIGN_DISCOVERY_TRAY_TITLE));
    if unread > 0 {
        let mut count = div().min_w(px(20.0)).h(px(20.0)).px(px(6.0));
        count = count.debug_selector(|| "portal-notification-tray-count".to_owned());
        count = count.flex().items_center().justify_center();
        count = count.rounded(px(radius::PORTAL_RADIUS_TRAY_COUNT));
        count = count.bg(theme.brand()).text_color(theme.text_on_brand());
        count = count.text_size(px(font_size::PORTAL_TYPE_META_SIZE));
        count = count.font_weight(Theme::weight_medium());
        heading = heading.child(count.line_height(relative(1.0)).child(unread.to_string()));
    }
    let ids = ("portal-notif-close", "portal-notif-close");
    let close = close_button(
        (ids.0.to_owned(), ids.1.to_owned()),
        NOTIF_CMD_CLOSE.to_owned(),
        strings::REDESIGN_DISCOVERY_TRAY_CLOSE_TRAY,
        28.0,
        theme,
        on_action,
    );
    let mut h = div().flex_none().flex().items_start().justify_between();
    h = h.gap(px(12.0)).px(px(NOTIFICATION_TRAY_PADDING));
    h = h.pt(px(NOTIFICATION_TRAY_PADDING)).pb(px(12.0));
    // Main reveals it on hover or focus, and opening the tray moves focus into it.
    h.child(heading).child(close)
}

fn tray_footer(total: usize, unread: usize, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    let mut foot = div().flex_none().flex().items_center().justify_between();
    foot = foot.gap(px(16.0)).px(px(NOTIFICATION_TRAY_PADDING));
    foot = foot.pt(px(12.0)).pb(px(NOTIFICATION_TRAY_PADDING));
    foot = foot.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    foot = foot.line_height(relative(1.4));
    foot = foot.font_weight(Theme::weight_display());
    foot = foot.text_color(theme.text_secondary());
    let mut mark = div().id("portal-notif-mark-all-read").flex_none();
    mark = mark.debug_selector(|| "portal-notif-mark-all-read".to_owned());
    mark = mark.child(strings::REDESIGN_DISCOVERY_TRAY_MARK_ALL_READ);
    let mid = "portal-notification-tray";
    let mark = if unread == 0 {
        wings_ui::menu_nav::disabled_item(
            mid,
            strings::REDESIGN_DISCOVERY_TRAY_MARK_ALL_READ,
            mark.opacity(theme.opacity_disabled()),
        )
        .compact()
    } else {
        let (handler, hover) = (on_action.clone(), theme.text_primary());
        let el = mark
            .underline()
            .cursor_pointer()
            .hover(move |s| s.text_color(hover))
            .on_click(move |_, w, cx| {
                cx.stop_propagation();
                let cmd = NOTIF_CMD_MARK_ALL_READ.to_owned();
                handler(ShellAction::RunCommand(cmd), w, cx);
            });
        wings_ui::menu_nav::item(
            mid,
            strings::REDESIGN_DISCOVERY_TRAY_MARK_ALL_READ,
            theme.floating_hover(),
            wings_ui::menu_nav::weak_action(
                on_action,
                ShellAction::RunCommand(NOTIF_CMD_MARK_ALL_READ.to_owned()),
            ),
            el,
        )
        .compact()
    };
    foot.child(tray_total_label(total)).child(mark)
}

/// `.discovery-tray-recovery`: the introduction stays one click away even after its row is cleared.
fn introduction_link(theme: &Theme, on_action: &ShellActionHandler) -> Div {
    let (handler, hover) = (on_action.clone(), theme.text_primary());
    let mut link = div().id("portal-notif-introduction").cursor_pointer();
    link = link.debug_selector(|| "portal-notif-introduction".to_owned());
    link = link.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    link = link
        .line_height(relative(1.4))
        .text_color(theme.text_secondary());
    link = link.hover(move |s| s.text_color(hover)).underline();
    let link = link
        .child(strings::REDESIGN_DISCOVERY_TRAY_OPEN_INTRODUCTION)
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            let cmd = NOTIF_CMD_INTRODUCTION.to_owned();
            handler(ShellAction::RunCommand(cmd), w, cx);
        });
    let link = wings_ui::menu_nav::item(
        "portal-notification-tray",
        strings::REDESIGN_DISCOVERY_TRAY_OPEN_INTRODUCTION,
        theme.floating_hover(),
        wings_ui::menu_nav::weak_action(
            on_action,
            ShellAction::RunCommand(NOTIF_CMD_INTRODUCTION.to_owned()),
        ),
        link,
    )
    .compact();
    let mut row = div().flex_none().flex().pb(px(8.0));
    row = row.px(px(NOTIFICATION_TRAY_PADDING));
    row.child(link)
}

/// Builds the `.discovery-tray` popover: heading with the unread count, cards grouped under
/// "App updates" and "From Hermes", then the total and Mark all read.
pub fn build_notification_tray_surface(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let entries = collect_tray_entries(state);
    let unread = entries.iter().filter(|e| e.unseen(state)).count();
    let (ft, ma) = (
        state.free_tier_notice.as_ref(),
        state.mobile_app_notice.as_ref(),
    );
    // Keep `overflow_y_scroll()` on a block container wrapping an inner flex column
    // so GPUI 0.3.0 never collapses vertical scroll overflow.
    let mut inner = div().w_full().flex().flex_col();
    if entries.is_empty() {
        let mut e = div().py(px(8.0)).text_color(theme.text_secondary());
        e = e.debug_selector(|| "portal-notification-tray-empty".to_owned());
        e = e.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
        inner = inner.child(e.child(strings::REDESIGN_DISCOVERY_TRAY_EMPTY));
    }
    let mut filled = false;
    for (updates, label) in [
        (true, strings::REDESIGN_DISCOVERY_TRAY_APP_UPDATES),
        (false, strings::REDESIGN_DISCOVERY_TRAY_FROM_HERMES),
    ] {
        let mut items = div().w_full().flex().flex_col().gap(px(12.0));
        let mut any = false;
        for (idx, entry) in entries.iter().enumerate() {
            if is_app_update(entry.id()) != updates {
                continue;
            }
            let card = match entry {
                TrayEntryView::Row(row) => row_card(idx, row),
                TrayEntryView::FreeTier(r) => free_tier_card(idx, *r, ft),
                TrayEntryView::MobileApp(r) => mobile_app_card(idx, *r, ma),
            };
            items = items.child(render_card(idx, card, theme, on_action));
            any = true;
        }
        if !any {
            continue;
        }
        let mut title = div().mb(px(12.0)).line_height(relative(1.3));
        title = title.text_size(px(font_size::PORTAL_TYPE_META_SIZE));
        title = title.font_weight(Theme::weight_medium());
        title = title.text_color(theme.text_tertiary());
        let section = div().w_full().when(filled, |el| el.mt(px(40.0)));
        inner = inner.child(section.child(title.child(label)).child(items));
        filled = true;
    }
    let mut scroll = div().id("portal-notification-tray-items").w_full();
    scroll = scroll.min_h_0().flex_shrink(1.0).overflow_y_scroll();
    scroll = scroll.px(px(NOTIFICATION_TRAY_PADDING)).pb(px(8.0));

    let rim = if theme.is_dark() {
        theme.border_floating_menu()
    } else {
        theme.border_floating()
    };
    let mut shadows = theme.shadow_floating();
    shadows.push(ring_shadow(rim));
    let mut s = div().relative().flex().flex_col().overflow_hidden();
    s = s.debug_selector(|| "portal-notification-tray".to_owned());
    s = s.w(px(NOTIFICATION_TRAY_WIDTH));
    s = s.bg(theme.elevated()).shadow(shadows);
    // `<PopoverContent data-slot="notification-tray">` replaces `data-slot="popover-content"`,
    // so `portal-floating.css:78` does not match and Tailwind `rounded-lg` (`--radius-lg = 7.2px`)
    // wins in Desktop (`notification-tray.tsx:184-189`, `popover.tsx:25`).
    s = s.rounded(px(radius::RADIUS_LG));
    s = s
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular());
    let tray = s
        .on_any_mouse_down(stop_mouse_down)
        .child(tray_wing(theme))
        .child(tray_header(unread, theme, on_action))
        .child(scroll.child(inner))
        .child(introduction_link(theme, on_action))
        .child(tray_footer(entries.len(), unread, theme, on_action));
    tray.child(wings_ui::menu_nav::marker("portal-notification-tray"))
}

fn sanitize_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn clamp_axis(origin: f32, extent: f32, viewport: f32, min_margin: f32, max_margin: f32) -> f32 {
    let lo_raw = sanitize_non_neg(min_margin);
    if !viewport.is_finite() {
        return lo_raw;
    }
    let vp = viewport.max(0.0);
    let min = lo_raw.min(vp * 0.5);
    if !origin.is_finite() || !extent.is_finite() {
        return min;
    }
    let hi = sanitize_non_neg(max_margin).min((vp - min).max(0.0));
    let max = (vp - extent.max(0.0) - hi).max(min);
    origin.clamp(min, max)
}

fn delta_axis(origin: f32, clamped: f32) -> Pixels {
    if origin.is_finite() {
        let diff = clamped - origin;
        if diff.is_finite() {
            px(diff.round())
        } else if diff.is_sign_negative() {
            px(-f32::MAX)
        } else {
            px(f32::MAX)
        }
    } else {
        px(clamped.round())
    }
}

fn clamp_edges_delta(
    painted: Bounds<Pixels>,
    vp: Size<Pixels>,
    m: Edges<Pixels>,
    client_inset: Option<Pixels>,
) -> Point<Pixels> {
    let inset = client_inset.map_or(0.0, |v| sanitize_non_neg(design(v)));
    let pad = |e: Pixels| {
        let b = sanitize_non_neg(design(e));
        if (b + inset).is_finite() {
            b + inset
        } else {
            b
        }
    };
    let (ox, oy) = (design(painted.origin.x), design(painted.origin.y));
    let (sw, sh) = (design(painted.size.width), design(painted.size.height));
    let (vw, vh) = (design(vp.width), design(vp.height));
    let cx = clamp_axis(ox, sw, vw, pad(m.left), pad(m.right));
    let cy = clamp_axis(oy, sh, vh, pad(m.top), pad(m.bottom));
    point(delta_axis(ox, cx), delta_axis(oy, cy))
}

fn resolve_clamped_offset(
    current: Point<Pixels>,
    origin: Point<Pixels>,
    delta: Point<Pixels>,
) -> Option<Point<Pixels>> {
    let step = |cur: Pixels, orig: Pixels, d: Pixels| {
        let (c, o, v) = (design(cur), design(orig), design(d));
        let sum = c + v;
        if o.is_finite() && c.is_finite() && sum.is_finite() {
            (false, px(sum))
        } else {
            (true, px(v))
        }
    };
    let (rx, nx) = step(current.x, origin.x, delta.x);
    let (ry, ny) = step(current.y, origin.y, delta.y);
    (rx || ry).then_some(point(nx, ny))
}

/// Local edge-aware counterpart of `wings_ui::menu::wrap_viewport_margin_clamp`
/// (which is `pub(crate)` in `wings-ui` and takes a uniform `Pixels` margin).
struct ViewportMarginClamp {
    margins: Edges<Pixels>,
    child: AnyElement,
}

fn wrap_viewport_margin_clamp(
    margins: Edges<Pixels>,
    content: impl IntoElement,
) -> ViewportMarginClamp {
    ViewportMarginClamp {
        margins,
        child: content.into_any_element(),
    }
}

impl Element for ViewportMarginClamp {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&Gid>,
        _: Option<&Iid>,
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(w, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&Gid>,
        _: Option<&Iid>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        let delta = clamp_edges_delta(bounds, w.viewport_size(), self.margins, w.client_inset());
        if let Some(abs) = resolve_clamped_offset(w.element_offset(), bounds.origin, delta) {
            w.with_absolute_element_offset(abs, |w| self.child.prepaint(w, cx));
        } else {
            w.with_element_offset(delta, |w| self.child.prepaint(w, cx));
        }
    }
    fn paint(
        &mut self,
        _: Option<&Gid>,
        _: Option<&Iid>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(w, cx);
    }
}

/// Renders the transparent click-away backdrop and anchored notification
/// tray popover when `state.notifications_open` is `true`, or `None` when closed.
pub fn render_notification_tray(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<[Deferred; 2]> {
    if !state.notifications_open {
        return None;
    }
    let backdrop = transparent_dismiss_backdrop(
        z_order::POPOVER_BACKDROP,
        true,
        ShellAction::RunCommand(NOTIF_CMD_CLOSE.to_owned()),
        theme,
        on_action,
    );
    let rail = (state.rail_collapsed, state.rail_width());
    let bottom_count = bottom_nav_items(state).len();
    let surface = build_notification_tray_surface(state, theme, on_action);
    let content = lazy_in_viewport(move |vp, _| {
        let (left_x, bottom_inset) = anchor_for_metrics(rail, bottom_count, design(vp.height));
        let margins = Edges {
            top: px(VIEWPORT_TOP_MARGIN),
            right: px(VIEWPORT_EDGE_MARGIN),
            bottom: px(bottom_inset),
            left: px(VIEWPORT_EDGE_MARGIN),
        };
        let room = design(vp.height) - VIEWPORT_TOP_MARGIN - bottom_inset;
        let surface = surface.max_h(px(room.max(0.0)));
        let clamped = wrap_viewport_margin_clamp(margins, div().occlude().child(surface));
        anchored()
            .anchor(Anchor::BottomLeft)
            .position(point(px(left_x), px(BOTTOM_SNAP_Y)))
            .snap_to_window_with_margin(margins)
            .child(clamped)
            .into_any_element()
    });
    let popover = z_order::deferred_layer(content, z_order::POPOVER + 1);
    Some([backdrop, popover])
}

#[cfg(test)]
#[path = "notification_tray_tests.rs"]
mod tests;
