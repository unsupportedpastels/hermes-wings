//! The introduction, the check-in and the usage-stats question, opened from the notifications tray
//! (`fefaa46` `app/discovery/{first-time-splash,check-in,usage-stats-dialog}.tsx`).
//!
//! Main draws the first two over the chat stage; here all three are one centered dialog.

use gpui::{
    Deferred, Div, FontWeight, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings as S;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::ButtonVariant::{self, Ghost, Primary, Secondary};
use wings_ui::controls::{ButtonSize, button};
use wings_ui::icon::icon;
use wings_ui::scale::{design, px};
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::model::{
    GuidanceDialog, GuidanceState, NavDestination, ShellAction, ShellActionHandler, ShellState,
};
use crate::overlays::{lazy_in_viewport, stop_mouse_down, transparent_dismiss_backdrop};

const CLOSE: &str = "notif:guide:close";
const WIDTH: f32 = 560.0;
const EDGE: f32 = 24.0;

struct Row {
    glyph: Icon,
    title: &'static str,
    line: &'static str,
    example: Option<&'static str>,
    /// What a click does, and its label; a row without one only explains.
    action: Option<(&'static str, &'static str)>,
}

fn place(glyph: Icon, title: &'static str, line: &'static str, example: &'static str) -> Row {
    Row {
        glyph,
        title,
        line,
        example: Some(example),
        action: None,
    }
}

fn introduction_rows() -> [Row; 4] {
    [
        place(
            Icon::Chats,
            NavDestination::Chats.label(),
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_CHATS_LINE,
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_CHATS_EXAMPLE,
        ),
        place(
            Icon::Robot,
            NavDestination::Agents.label(),
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_AGENTS_LINE,
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_AGENTS_EXAMPLE,
        ),
        place(
            Icon::Connections,
            S::REDESIGN_FIRST_TIME_SPLASH_PLACE_NAMES_CONNECTIONS,
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_CONNECTIONS_LINE,
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_CONNECTIONS_EXAMPLE,
        ),
        place(
            Icon::Clock,
            NavDestination::Routines.label(),
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_ROUTINES_LINE,
            S::REDESIGN_FIRST_TIME_SPLASH_LINES_ROUTINES_EXAMPLE,
        ),
    ]
}

fn check_in_rows() -> [Row; 3] {
    let row = |glyph, title, line, label, command| Row {
        glyph,
        title,
        line,
        example: None,
        action: Some((label, command)),
    };
    [
        row(
            Icon::FileText,
            S::REDESIGN_FIRST_TIME_CHECK_IN_VIDEO,
            S::REDESIGN_FIRST_TIME_CHECK_IN_VIDEO_LINE,
            S::REDESIGN_FIRST_TIME_CHECK_IN_TRY,
            "notif:guide:try-video",
        ),
        row(
            Icon::Skills,
            S::REDESIGN_FIRST_TIME_CHECK_IN_WEEKLY,
            S::REDESIGN_FIRST_TIME_CHECK_IN_WEEKLY_LINE,
            S::REDESIGN_FIRST_TIME_CHECK_IN_TRY,
            "notif:guide:try-weekly",
        ),
        row(
            Icon::Redo,
            S::REDESIGN_FIRST_TIME_CHECK_IN_TOUR,
            S::REDESIGN_FIRST_TIME_CHECK_IN_TOUR_LINE,
            S::REDESIGN_FIRST_TIME_CHECK_IN_OPEN,
            "notif:introduction",
        ),
    ]
}

struct View<'a> {
    theme: &'a Theme,
    on_action: &'a ShellActionHandler,
}

impl View<'_> {
    fn text(&self, text: &'static str, size: f32, weight: FontWeight) -> Div {
        let d = div().text_size(px(size)).line_height(relative(1.45));
        d.font_weight(weight).child(text)
    }

    fn body(&self, text: &'static str) -> Div {
        let size = font_size::PORTAL_TYPE_BODY_SIZE;
        self.text(text, size, Theme::weight_regular())
            .text_color(self.theme.text_secondary())
    }

    fn run(&self, el: Stateful<Div>, cmd: &'static str) -> Stateful<Div> {
        let handler = self.on_action.clone();
        let el = el.debug_selector(move || cmd.to_owned());
        el.on_click(move |_, w, cx| {
            cx.stop_propagation();
            handler(ShellAction::RunCommand(cmd.to_owned()), w, cx);
        })
    }

    fn button(&self, label: &'static str, kind: ButtonVariant, cmd: &'static str) -> Stateful<Div> {
        let el = button(cmd, label, kind, ButtonSize::Md, self.theme);
        self.run(el, cmd)
    }

    fn heading(
        &self,
        eyebrow: Option<&str>,
        title: &'static str,
        subtitle: Option<&'static str>,
    ) -> Div {
        let mut head = div().flex().flex_col().gap(px(6.0));
        if let Some(eyebrow) = eyebrow {
            let line = div()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .text_color(self.theme.text_quaternary())
                .child(SharedString::from(eyebrow.to_uppercase()));
            head = head.child(line);
        }
        let title = div()
            .font_family(wings_ui::faces::display())
            .text_size(px(font_size::PORTAL_TYPE_TRAY_TITLE_SIZE))
            .line_height(relative(1.2))
            .font_weight(Theme::weight_display())
            .text_color(self.theme.text_primary())
            .child(title);
        head.child(title).children(subtitle.map(|s| self.body(s)))
    }

    fn row(&self, row: &Row) -> Stateful<Div> {
        let t = self.theme;
        let mut words = div().flex_1().min_w_0().flex().flex_col().gap(px(2.0));
        let title = self.text(
            row.title,
            font_size::PORTAL_TYPE_BODY_SIZE,
            Theme::weight_medium(),
        );
        words = words.child(title.text_color(t.text_primary()));
        for line in [Some(row.line), row.example].into_iter().flatten() {
            let line = self.text(
                line,
                font_size::PORTAL_TYPE_META_SIZE,
                Theme::weight_regular(),
            );
            words = words.child(line.text_color(t.text_tertiary()));
        }
        let mut el = div()
            .id(row.title)
            .w_full()
            .flex()
            .items_start()
            .gap(px(12.0));
        el = el.px(px(16.0)).py(px(10.0));
        el = el.child(
            div()
                .pt(px(2.0))
                .child(icon(row.glyph, 16.0, t.text_secondary())),
        );
        el = el.child(words);
        let Some((label, command)) = row.action else {
            return el;
        };
        let hover = t.floating_hover();
        let label = self.text(
            label,
            font_size::PORTAL_TYPE_META_SIZE,
            Theme::weight_medium(),
        );
        let el = el.child(label.text_color(t.text_secondary()));
        self.run(el.cursor_pointer().hover(move |s| s.bg(hover)), command)
    }

    fn rows(&self, rows: &[Row]) -> Div {
        let mut card = div()
            .w_full()
            .py(px(4.0))
            .flex()
            .flex_col()
            .overflow_hidden();
        card = card
            .rounded(px(radius::PORTAL_RADIUS_CARD))
            .bg(self.theme.control());
        for row in rows {
            card = card.child(self.row(row));
        }
        card
    }

    fn introduction(&self) -> Div {
        let head = self.heading(
            Some(S::REDESIGN_FIRST_TIME_SPLASH_EYEBROW),
            S::REDESIGN_FIRST_TIME_SPLASH_TITLE,
            Some(S::REDESIGN_FIRST_TIME_SPLASH_SUBTITLE),
        );
        let start = self.button(S::REDESIGN_FIRST_TIME_SPLASH_START, Primary, CLOSE);
        div()
            .child(head)
            .child(self.rows(&introduction_rows()))
            .child(div().flex().justify_end().child(start))
    }

    fn check_in(&self) -> Div {
        let head = self.heading(
            Some(S::REDESIGN_FIRST_TIME_CHECK_IN_EYEBROW),
            S::REDESIGN_FIRST_TIME_CHECK_IN_TITLE,
            Some(S::REDESIGN_FIRST_TIME_CHECK_IN_SUBTITLE),
        );
        let (dismiss, better, well) = (
            self.button(S::REDESIGN_FIRST_TIME_CHECK_IN_DISMISS, Ghost, CLOSE),
            self.button(
                S::REDESIGN_FIRST_TIME_CHECK_IN_COULD_BE_BETTER,
                Secondary,
                "notif:guide:could-be-better",
            ),
            self.button(
                S::REDESIGN_FIRST_TIME_CHECK_IN_GOING_WELL,
                Primary,
                "notif:guide:going-well",
            ),
        );
        let answers = div().flex().items_center().gap(px(8.0));
        let answers = answers.child(dismiss.mr_auto()).child(better).child(well);
        div()
            .child(head)
            .child(self.rows(&check_in_rows()))
            .child(answers)
    }

    /// Neither answer is preferred: both are plain buttons, and closing answers nothing.
    fn usage_stats(&self, state: &GuidanceState) -> Div {
        let see = self.body(S::REDESIGN_USAGE_STATS_DIALOG_SEE_SHARED);
        let see = see.id("usage-stats-docs").underline().cursor_pointer();
        let answer = |label, command| {
            let el = button(command, label, Secondary, ButtonSize::Md, self.theme);
            if state.saving {
                el.opacity(self.theme.opacity_disabled())
            } else {
                self.run(el, command)
            }
        };
        let not_now = self.button(S::REDESIGN_USAGE_STATS_DIALOG_NOT_NOW, Ghost, CLOSE);
        let answers = div().flex().items_center().gap(px(8.0));
        let answers = answers
            .child(not_now.mr_auto())
            .child(answer(
                S::REDESIGN_USAGE_STATS_DIALOG_SHARE,
                "notif:guide:stats-share",
            ))
            .child(answer(
                S::REDESIGN_USAGE_STATS_CARD_DECLINE,
                "notif:guide:stats-off",
            ));
        div()
            .child(self.heading(None, S::REDESIGN_USAGE_STATS_DIALOG_TITLE, None))
            .when(state.usage_stats_reask, |el| {
                el.child(self.body(S::SHARED_METRICS_STRIP_REASK_BODY))
            })
            .child(self.body(S::REDESIGN_USAGE_STATS_DIALOG_INTRO))
            .child(self.body(S::REDESIGN_USAGE_STATS_DIALOG_SENDING))
            .child(self.run(see, "notif:guide:stats-docs"))
            .child(answers)
    }
}

pub(crate) fn render(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<[Deferred; 2]> {
    let view = View { theme, on_action };
    let content = match state.guidance.open? {
        GuidanceDialog::Introduction => view.introduction(),
        GuidanceDialog::CheckIn => view.check_in(),
        GuidanceDialog::UsageStats => view.usage_stats(&state.guidance),
    };
    let close = ShellAction::RunCommand(CLOSE.to_owned());
    let backdrop = transparent_dismiss_backdrop(MODAL_BACKDROP, true, close, theme, on_action);
    let surface = div()
        .id("portal-guidance")
        .debug_selector(|| "portal-guidance".to_owned())
        .w(px(WIDTH))
        .overflow_y_scroll()
        .font_family(wings_ui::faces::body())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_any_mouse_down(stop_mouse_down)
        .child(content.p(px(EDGE)).flex().flex_col().gap(px(16.0)));
    // Keep the viewport-sized centering stage out of ShellFrame's flex row; `deferred_layer` only
    // defers prepaint/paint, not layout, so an in-flow `w(vp.width)` crushes `right_column` to 0.
    let centered = div()
        .absolute()
        .inset_0()
        .child(lazy_in_viewport(move |vp, _| {
            let room = |side: gpui::Pixels| px((design(side) - 2.0 * EDGE).max(0.0));
            let surface = surface.max_w(room(vp.width)).max_h(room(vp.height));
            let stage = div().w(vp.width).h(vp.height).flex();
            let stage = stage.items_center().justify_center().child(surface);
            gpui::IntoElement::into_any_element(stage)
        }));
    Some([backdrop, deferred_layer(centered, MODAL_CONTENT)])
}

#[cfg(test)]
mod icon_tests {
    use gpui::{Context, IntoElement, Render, TestAppContext, VisualTestContext, Window, size};

    use super::*;
    use crate::frame::ShellFrame;
    use crate::model::{TabItem, action_handler};

    struct ShellHost {
        state: ShellState,
        theme: Theme,
        closed: bool,
    }

    impl Render for ShellHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let weak = cx.weak_entity();
            let send = action_handler(move |action, _, cx| {
                if matches!(&action, ShellAction::RunCommand(cmd) if cmd == CLOSE) {
                    let _ = weak.update(cx, |host, cx| {
                        host.closed = true;
                        host.state.guidance.open = None;
                        cx.notify();
                    });
                }
            });
            let slot = |id: &'static str| div().size_full().debug_selector(move || id.to_owned());
            ShellFrame::new()
                .sidebar(slot("gd-sidebar"))
                .sidebar_width(self.state.sidebar_width)
                .overview(slot("gd-overview"))
                .overview_width(self.state.overview_width)
                .build(&self.state, slot("gd-chat"), &self.theme, &send)
        }
    }

    #[test]
    fn guidance_dialog_icons_match_desktop_splash_and_check_in() {
        let intro = introduction_rows();
        assert_eq!(intro[0].glyph, Icon::Chats);
        assert_eq!(intro[1].glyph, Icon::Robot);
        assert_eq!(intro[2].glyph, Icon::Connections);
        assert_eq!(intro[3].glyph, Icon::Clock);
        let check = check_in_rows();
        assert_eq!(check[0].glyph, Icon::FileText);
        assert_eq!(check[1].glyph, Icon::Skills);
        assert_eq!(check[2].glyph, Icon::Redo);
    }

    #[gpui::test]
    fn guidance_dialog_keeps_workspace_visible_and_centered(cx: &mut TestAppContext) {
        wings_protocol::credentials::deny_os_keychain();
        let (vw, vh) = (1360.0_f32, 760.0_f32);
        let mut initial = ShellState {
            is_macos: true,
            overview_open: true,
            status_bar_open: true,
            sidebar_width: 320.0,
            overview_width: 360.0,
            ..ShellState::default()
        };
        initial.open_tab(TabItem::new("c1", "M13 Approval"));
        let win = cx.open_window(size(px(vw), px(vh)), |w, _| {
            w.activate_window();
            ShellHost {
                state: initial,
                theme: Theme::dark(),
                closed: false,
            }
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        let _ = vcx.refresh();

        let base_rail = vcx.debug_bounds("portal-nav-rail").expect("rail");
        let base_frame = vcx.debug_bounds("portal-workspace-frame").expect("frame");
        let base_tabs = vcx.debug_bounds("portal-tab-bar").expect("tabs");
        let base_status = vcx.debug_bounds("portal-status-bar").expect("status");
        let base_chat = vcx.debug_bounds("gd-chat").expect("chat");
        assert!(f32::from(base_frame.size.width) > 900.0);
        assert!(f32::from(base_chat.size.width) > 200.0);

        let mut failures = Vec::new();
        for (theme_name, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
            for via_tray in [false, true] {
                for which in [
                    GuidanceDialog::Introduction,
                    GuidanceDialog::CheckIn,
                    GuidanceDialog::UsageStats,
                ] {
                    if via_tray {
                        win.update(&mut vcx, |host, _, cx| {
                            host.theme = theme;
                            host.state.notifications_open = true;
                            host.state.guidance.open = None;
                            cx.notify();
                        })
                        .unwrap();
                        vcx.run_until_parked();
                        let _ = vcx.refresh();
                    }
                    win.update(&mut vcx, |host, _, cx| {
                        host.theme = theme;
                        host.state.notifications_open = false;
                        host.state.guidance.open = Some(which);
                        cx.notify();
                    })
                    .unwrap();
                    vcx.run_until_parked();
                    let _ = vcx.refresh();

                    let rail = vcx.debug_bounds("portal-nav-rail").expect("rail open");
                    let frame = vcx
                        .debug_bounds("portal-workspace-frame")
                        .expect("frame open");
                    let tabs = vcx.debug_bounds("portal-tab-bar").expect("tabs open");
                    let status = vcx.debug_bounds("portal-status-bar").expect("status open");
                    let chat = vcx.debug_bounds("gd-chat").expect("chat open");
                    let card = vcx.debug_bounds("portal-guidance").expect("guidance card");
                    let dx = (f32::from(card.center().x) - vw / 2.0).abs();
                    if rail != base_rail
                        || frame.size.width != base_frame.size.width
                        || tabs.size.width != base_tabs.size.width
                        || status.size.width != base_status.size.width
                        || chat.size.width != base_chat.size.width
                        || dx > 1.0
                    {
                        failures.push(format!(
                            "{theme_name} tray={via_tray} {which:?}: frame={:?}->{:?} tabs={:?}->{:?} status={:?}->{:?} chat={:?}->{:?} card_cx={:?} (want {})",
                            base_frame.size.width,
                            frame.size.width,
                            base_tabs.size.width,
                            tabs.size.width,
                            base_status.size.width,
                            status.size.width,
                            base_chat.size.width,
                            chat.size.width,
                            card.center().x,
                            vw / 2.0,
                        ));
                    }

                    win.update(&mut vcx, |host, _, cx| {
                        host.state.guidance.open = None;
                        cx.notify();
                    })
                    .unwrap();
                    vcx.run_until_parked();
                    let _ = vcx.refresh();
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));

        // Clicking outside the centered card still reaches the dismiss backdrop below it.
        win.update(&mut vcx, |host, _, cx| {
            host.state.guidance.open = Some(GuidanceDialog::Introduction);
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.simulate_click(gpui::point(px(10.0), px(400.0)), gpui::Modifiers::none());
        vcx.run_until_parked();
        let closed = win.read_with(&vcx, |host, _| host.closed).unwrap();
        assert!(closed, "clicking outside guidance card must dismiss it");
    }
}
