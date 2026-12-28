//! Cards inside the notification tray (`tray-items.tsx` `TrayCard`, `tray-qr.tsx`,
//! `discovery.css` `.discovery-tray-card*`).

use gpui::{
    AnyElement, AppContext, Bounds, Context, Div, Hsla, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, canvas, div, fill, point, prelude::FluentBuilder, relative, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::mail::TrayItemId;
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::scale::{design, device_scale, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::{notif_activate_command, notif_dismiss_command, opt_str};
use crate::model::{FreeTierNoticeTone, ShellAction, ShellActionHandler};

/// Edge of the white QR tile (`QR_TILE_SIZE`) and of the code inside its 12px padding.
const QR_TILE: f32 = 140.0;
const QR_PADDING: f32 = 12.0;
/// Modules of light margin main asks its encoder for around the code (`margin: 2`).
const QR_MARGIN_MODULES: usize = 2;
const QR_MODULES: usize = 29;
/// `https://hermesagent.com/mobile/download`, QR version 3, error correction M. Bit `x` of row `y`
/// is the dark module at `(x, y)`. The destination is fixed, so no encoder is needed at run time.
const MOBILE_APP_QR: [u32; QR_MODULES] = [
    0x1fdf287f, 0x1050f441, 0x1759c15d, 0x174e6b5d, 0x175f015d, 0x10529941, 0x1fd5557f, 0x00094100,
    0x07c27e7d, 0x11ff048c, 0x0181c56d, 0x0a991807, 0x060b98ff, 0x11cf2b21, 0x0623e165, 0x095134b2,
    0x06924fe4, 0x15fd00a5, 0x05a68c79, 0x099dca35, 0x1dfa81d1, 0x1f176700, 0x075dfe7f, 0x11192741,
    0x05f25f5d, 0x1e0e155d, 0x0fe9f75d, 0x0b158641, 0x044ab37f,
];

/// How loudly a card action is drawn (`TrayCtaEmphasis`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Emphasis {
    Primary,
    Secondary,
    Tertiary,
}

/// One action in a card's foot.
pub(super) struct TrayCta {
    pub(super) id: String,
    pub(super) selector: String,
    pub(super) command: String,
    pub(super) label: String,
    pub(super) emphasis: Emphasis,
    pub(super) external: bool,
}

impl TrayCta {
    pub(super) fn activate(idx: usize, row_id: &str, label: String, emphasis: Emphasis) -> Self {
        Self {
            id: format!("portal-notif-activate-{idx}-{row_id}"),
            selector: format!("portal-notif-activate-{row_id}"),
            command: notif_activate_command(row_id),
            label,
            emphasis,
            external: false,
        }
    }
}

/// One card's content, shared by every kind of row (`TrayCardData`).
#[derive(Default)]
pub(super) struct TrayCardData {
    pub(super) id: String,
    pub(super) headline: String,
    pub(super) summary: Option<String>,
    pub(super) when: Option<String>,
    pub(super) badge: Option<(String, FreeTierNoticeTone)>,
    pub(super) qr: bool,
    pub(super) ctas: Vec<TrayCta>,
    pub(super) dismissible: bool,
    pub(super) unseen: bool,
}

/// Category glyph of a row (`editorialNoticeGlyph`).
pub(super) fn row_glyph(id: &str) -> Icon {
    match id {
        _ if id == TrayItemId::FreeTierNotice.slug() => Icon::Cloud,
        _ if id == TrayItemId::MobileApp.slug() => Icon::Smartphone,
        _ if id == TrayItemId::RoutineResult.slug() => Icon::Code,
        _ if id == TrayItemId::AppUpdate.slug()
            || id == TrayItemId::BackendUpdateWait.slug()
            || id == TrayItemId::NewVersion.slug() =>
        {
            Icon::UpdatesSync
        }
        _ if id == TrayItemId::UsageStats.slug() || id == TrayItemId::CheckIn.slug() => Icon::Chats,
        _ => Icon::BookOpen,
    }
}

pub(super) fn tooltip_surface(label: &'static str, theme: &Theme) -> Div {
    // Matches `portal-floating.css` `[data-slot='tooltip-content']`.
    let mut t = div().px(px(10.0)).py(px(6.0)).bg(theme.floating());
    t = t.rounded(px(radius::PORTAL_RADIUS_CARD)).border_1();
    t = t
        .border_color(theme.border_floating())
        .font_family(wings_ui::faces::body());
    t = t
        .shadow(theme.shadow_floating())
        .line_height(relative(1.45));
    t = t.text_size(px(font_size::PORTAL_TYPE_META_SIZE));
    t = t.font_weight(Theme::weight_regular()).whitespace_nowrap();
    t.text_color(theme.text_primary()).child(label)
}

struct TrayTooltip {
    theme: Theme,
    label: &'static str,
}

impl Render for TrayTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        tooltip_surface(self.label, &self.theme)
    }
}

/// A close glyph button with a tooltip that runs `cmd`.
pub(super) fn close_button(
    ids: (String, String),
    cmd: String,
    label: &'static str,
    side: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let ((id, sel), handler, theme) = (ids, on_action.clone(), *theme);
    icon_button(SharedString::from(id), Icon::Close, 14.0, side, &theme)
        .debug_selector(move || sel.clone())
        .timed_tooltip(TipKind::Hoverable, move |_, cx| {
            cx.new(|_| TrayTooltip { theme, label }).into()
        })
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            handler(ShellAction::RunCommand(cmd.clone()), w, cx);
        })
}

pub(crate) fn build_dismiss_button(
    index: usize,
    row_id: &str,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let ids = (
        format!("portal-notif-dismiss-{index}-{row_id}"),
        format!("portal-notif-dismiss-{row_id}"),
    );
    let label = strings::REDESIGN_DISCOVERY_TRAY_DISMISS_NOTIFICATION;
    let cmd = notif_dismiss_command(row_id);
    close_button(ids, cmd, label, 34.0, theme, on_action)
}

/// One card action (`TrayCta`, `.discovery-tray-card-cta`).
pub(super) fn build_cta(
    cta: TrayCta,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let (cmd, sel, handler) = (cta.command, cta.selector, on_action.clone());
    let mut b = div().id(SharedString::from(cta.id)).flex_none();
    b = b.debug_selector(move || sel.clone()).cursor_pointer();
    b = b.flex().items_center().justify_center().gap(px(6.0));
    b = b.whitespace_nowrap().font_family(wings_ui::faces::body());
    b = b.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    let fg = match cta.emphasis {
        Emphasis::Primary => theme.text_on_brand(),
        Emphasis::Secondary => theme.text_primary(),
        Emphasis::Tertiary => theme.text_secondary(),
    };
    b = b.text_color(fg);
    // An icon narrows the button's side padding (`has-[>svg]:px-2`).
    let pad = if cta.external { 8.0 } else { 10.0 };
    b = match cta.emphasis {
        Emphasis::Primary => {
            let hover = theme.brand_hover();
            b.h(px(24.0))
                .px(px(pad))
                .bg(theme.brand())
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .font_weight(Theme::weight_medium())
                .hover(move |s| s.bg(hover))
        }
        Emphasis::Secondary => {
            let hover = theme.control_hover();
            b.h(px(24.0))
                .px(px(pad - 1.0))
                .bg(theme.control())
                .border_1()
                .border_color(theme.border_control())
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .font_weight(Theme::weight_medium())
                .hover(move |s| s.bg(hover))
        }
        Emphasis::Tertiary => {
            let hover = theme.text_primary();
            b.underline()
                .line_height(relative(1.45))
                .font_weight(Theme::weight_display())
                .hover(move |s| s.text_color(hover))
        }
    };
    b.on_click(move |_, w, cx| {
        cx.stop_propagation();
        handler(ShellAction::RunCommand(cmd.clone()), w, cx);
    })
    .child(cta.label)
    .when(cta.external, |el| {
        el.child(icon(Icon::ExternalLink, 14.0, fg))
    })
}

#[cfg(test)]
pub(crate) fn build_activate_button(
    idx: usize,
    row_id: &str,
    label: String,
    theme: &Theme,
    act: &ShellActionHandler,
) -> Stateful<Div> {
    let cta = TrayCta::activate(idx, row_id, label, Emphasis::Primary);
    build_cta(cta, theme, act)
}

pub(super) fn notice_pill(label: &str, tone: FreeTierNoticeTone, theme: &Theme) -> Div {
    use {FreeTierNoticeTone as T, colors as C};
    let (k, fp, ip) = match tone {
        T::Neutral => ("neutral", C::MSG_CHIP_NEUTRAL_FILL, C::MSG_CHIP_NEUTRAL_INK),
        T::Warning => (
            "attention",
            C::MSG_CHIP_ATTENTION_FILL,
            C::MSG_CHIP_ATTENTION_INK,
        ),
        T::Danger => ("danger", C::MSG_CHIP_DANGER_FILL, C::MSG_CHIP_DANGER_INK),
        T::Success => ("good", C::MSG_CHIP_GOOD_FILL, C::MSG_CHIP_GOOD_INK),
    };
    let (fill, ink) = (
        theme.token_color(&format!("msg-chip-{k}-fill"), fp),
        theme.token_color(&format!("msg-chip-{k}-ink"), ip),
    );
    let mut p = div().min_w_0().truncate().max_w_full().text_color(ink);
    p = p.text_size(px(font_size::PORTAL_TYPE_META_SIZE));
    p = p.debug_selector(|| "portal-notif-free-tier-pill".to_owned());
    p = p.px(px(8.0)).py(px(2.0)).bg(fill).whitespace_nowrap();
    p = p.rounded(px(radius::PORTAL_RADIUS_SURFACE));
    p = p.line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE));
    p.font_weight(Theme::weight_semibold())
        .child(label.to_owned())
}

/// `true` when module `(x, y)` of the mobile app code is dark.
pub(super) fn qr_module(x: usize, y: usize) -> bool {
    MOBILE_APP_QR
        .get(y)
        .is_some_and(|row| x < QR_MODULES && row >> x & 1 == 1)
}

/// Paints the code with every module edge on a whole device pixel, so no hairline shows between
/// modules at any display scale.
fn paint_qr(bounds: Bounds<Pixels>, ink: Hsla, window: &mut Window) {
    let scale = device_scale(window).max(0.1);
    let step = design(bounds.size.width) / (QR_MODULES + 2 * QR_MARGIN_MODULES) as f32;
    let (left, top) = (design(bounds.origin.x), design(bounds.origin.y));
    let snap = |origin: f32, module: usize| {
        let at = origin + step * (module + QR_MARGIN_MODULES) as f32;
        px((at * scale).round() / scale)
    };
    for y in 0..QR_MODULES {
        let mut x = 0;
        while x < QR_MODULES {
            let start = x;
            while x < QR_MODULES && qr_module(x, y) {
                x += 1;
            }
            if x > start {
                let from = point(snap(left, start), snap(top, y));
                let to = point(snap(left, x), snap(top, y + 1));
                let run = Bounds::new(from, size(to.x - from.x, to.y - from.y));
                window.paint_quad(fill(run, ink));
            } else {
                x += 1;
            }
        }
    }
}

fn qr_tile(theme: &Theme) -> Div {
    let ink = theme.color(colors::PORTAL_RAW_BLACK);
    let paper = theme.color(colors::PORTAL_RAW_PURE_WHITE);
    let rim = theme.color(colors::PORTAL_RAW_INK_8);
    let code = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| paint_qr(bounds, ink, window),
    );
    let mut t = div().size(px(QR_TILE)).flex_none().p(px(QR_PADDING));
    t = t.debug_selector(|| "portal-notif-qr".to_owned());
    t = t.bg(paper).rounded(px(radius::PORTAL_RADIUS_TRAY_QR));
    t = t.when(!theme.is_dark(), |el| {
        el.shadow(vec![super::ring_shadow(rim)])
    });
    div().pt(px(8.0)).child(t.child(code.size_full()))
}

/// The tray's one card: tinted tile, title, lines, optional code, then actions and date.
pub(super) fn render_card(
    index: usize,
    data: TrayCardData,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> AnyElement {
    let (tile_bg, tile_fg) = if data.unseen {
        (
            theme.token_color("portal-tray-unread-bg", colors::PORTAL_TRAY_UNREAD_BG),
            theme.token_color("portal-tray-unread-icon", colors::PORTAL_TRAY_UNREAD_ICON),
        )
    } else {
        (
            theme.token_color("portal-tray-read-bg", colors::PORTAL_TRAY_READ_BG),
            theme.token_color("portal-tray-read-icon", colors::PORTAL_TRAY_READ_ICON),
        )
    };
    let (title_fg, title_weight) = if data.unseen {
        (theme.text_primary(), Theme::weight_regular())
    } else {
        (theme.text_secondary(), Theme::weight_display())
    };
    let mut tile = div().flex_none().size(px(32.0)).bg(tile_bg);
    tile = tile.flex().items_center().justify_center();
    tile = tile.rounded(px(radius::PORTAL_RADIUS_TRAY_BADGE));
    let tile = tile.child(icon(row_glyph(&data.id), 20.0, tile_fg));

    let mut title = div().min_w_0().text_color(title_fg);
    title = title.text_size(px(font_size::PORTAL_TYPE_TRAY_CARD_TITLE_SIZE));
    title = title.font_weight(title_weight).line_height(relative(1.35));
    let mut head = div().min_w_0().flex().flex_wrap().items_center();
    head = head.gap_x(px(8.0)).gap_y(px(4.0));
    head = head.child(title.child(data.headline));
    if let Some((label, tone)) = &data.badge {
        head = head.child(notice_pill(label, *tone, theme));
    }

    let mut col = div().flex_1().min_w_0().flex().flex_col().gap(px(4.0));
    col = col.child(head);
    if let Some(text) = data.summary {
        let mut line = div().min_w_0().line_height(relative(1.45));
        line = line.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
        line = line.font_weight(Theme::weight_display());
        col = col.child(line.text_color(theme.text_secondary()).child(text));
    }
    if data.qr {
        col = col.child(qr_tile(theme));
    }
    if !data.ctas.is_empty() || data.when.is_some() {
        let mut foot = div().w_full().pt(px(4.0)).flex().flex_wrap().items_center();
        foot = foot.gap_x(px(12.0)).gap_y(px(6.0));
        for cta in data.ctas {
            foot = foot.child(build_cta(cta, theme, on_action));
        }
        if let Some(when) = data.when {
            let mut date = div().ml_auto().whitespace_nowrap();
            date = date.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
            date = date.line_height(relative(1.4));
            date = date.font_weight(Theme::weight_display());
            foot = foot.child(date.text_color(theme.text_tertiary()).child(when));
        }
        col = col.child(foot);
    }

    let group = SharedString::new_static("portal-notif-card");
    let sel = format!("portal-notif-row-{}", data.id);
    let mut card = div().relative().w_full().group(group.clone());
    card = card.debug_selector(move || sel.clone());
    card = card.flex().items_start().gap(px(12.0));
    card = card.py(px(12.0)).pl(px(16.0)).pr(px(44.0));
    card = card.rounded(px(radius::PORTAL_RADIUS_SHEET_CARD));
    card = card.bg(theme.token_color("portal-surface-card", colors::PORTAL_SURFACE_CARD));
    card = card.child(tile).child(col);
    card.when(data.dismissible, |el| {
        let close = build_dismiss_button(index, &data.id, theme, on_action);
        // The close button shows while the pointer is over its card.
        let reveal = div().absolute().top(px(4.0)).right(px(4.0)).opacity(0.0);
        el.child(reveal.group_hover(group, |s| s.opacity(1.0)).child(close))
    })
    .into_any_element()
}

/// Reads an optional badge label with its tone.
pub(super) fn badge_of(
    label: &Option<String>,
    tone: FreeTierNoticeTone,
) -> Option<(String, FreeTierNoticeTone)> {
    opt_str(label).map(|l| (l.to_owned(), tone))
}
