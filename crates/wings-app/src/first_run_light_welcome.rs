//! Native GPUI renderer for Desktop `584faae`'s remote-only `LightWelcome`
//! (`apps/desktop/src/components/remote-setup/{light-welcome.tsx,light-welcome.css,light-setup-copy.ts,light-portal-connect.tsx}`).

use std::sync::{Arc, OnceLock};

use gpui::{
    ClickEvent, Context, Div, FontWeight, Hsla, Image, ImageFormat, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, StyledImage, div, img, prelude::FluentBuilder,
};
use wings_i18n::{format_install_sign_in_with, generated::strings};
use wings_icons::artwork::THRONE;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;
use wings_ui::{Theme, faces};

use super::super::cloud::{self, CloudAgent, CloudPhase, CloudTeam};
use super::super::{click_run_locally, open_external_url, open_remote, toggle_other_ways};
use crate::workspace::WingsWorkspace;

type WsCx<'a> = Context<'a, WingsWorkspace>;

const TERMS_URL: &str = "https://portal.nousresearch.com/terms";
const PRIVACY_URL: &str = "https://portal.nousresearch.com/privacy";
const PORTAL_AGENTS_FALLBACK: &str = "https://portal.nousresearch.com/agents";
const WELCOME_TITLE: &str = "Welcome to Hermes Agent";
const WELCOME_INTRO: &str = "Create a Nous account or sign in to an existing one.";
const OTHER_WAYS: &str = "Other ways to use Hermes";
const SELF_HOSTED: &str = "Connect to a self-hosted agent";
const CHOOSE_AGENTS: &str = "Choose your agents";
const PERSONAL_ACCOUNT: &str = "Personal account";
const SIGN_IN_ANOTHER: &str = "Sign in to another account";
const EMPTY_HELP: &str = "Open Nous Portal to set up a cloud agent for this account.";
const RETURN_HELP: &str = "After setting up your agent in Portal, refresh the list here.";
const REFRESH_LIST: &str = "Refresh agent list";
const BROWSER_PENDING: &str = "Finish signing in to Nous Portal in your browser.";

fn mix_hsla(a: Hsla, b: Hsla, weight_a: f32) -> Hsla {
    let ra = a.to_rgb();
    let rb = b.to_rgb();
    let wb = 1.0 - weight_a;
    gpui::rgba(
        ((u32::from(((ra.r * weight_a + rb.r * wb).clamp(0.0, 1.0) * 255.0).round() as u8)) << 24)
            | ((u32::from(((ra.g * weight_a + rb.g * wb).clamp(0.0, 1.0) * 255.0).round() as u8))
                << 16)
            | ((u32::from(((ra.b * weight_a + rb.b * wb).clamp(0.0, 1.0) * 255.0).round() as u8))
                << 8)
            | u32::from(((ra.a * weight_a + rb.a * wb).clamp(0.0, 1.0) * 255.0).round() as u8),
    )
    .into()
}

fn throne_image() -> Arc<Image> {
    static IMG: OnceLock<Arc<Image>> = OnceLock::new();
    Arc::clone(IMG.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Webp, THRONE.to_vec()))))
}

/// Renders the `LightWelcome` background (`light-welcome.css:28-41`): canvas + stage veil in light
/// mode, and `artwork-throne` (`cover`) beneath an 88% `PORTAL_SURFACE_ELEVATED` veil in dark mode.
pub(super) fn backdrop_layers(theme: &Theme) -> Div {
    let canvas_bg = theme.color(colors::PORTAL_SURFACE_CANVAS);
    let veil = if theme.is_dark() {
        theme.color(colors::PORTAL_SURFACE_ELEVATED).opacity(0.88)
    } else {
        theme.color(colors::PORTAL_SURFACE_STAGE_VEIL)
    };
    div()
        .size_full()
        .bg(canvas_bg)
        .relative()
        .when(theme.is_dark(), |d| {
            d.child(
                img(throne_image())
                    .object_fit(ObjectFit::Cover)
                    .size_full()
                    .absolute()
                    .inset_0(),
            )
        })
        .child(div().absolute().inset_0().bg(veil))
}

fn touch_button(
    id: &'static str,
    primary: bool,
    focused: bool,
    disabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let (bg, hover, active, fg) = if primary {
        (
            theme.color(colors::PORTAL_SURFACE_BRAND),
            theme.color(colors::PORTAL_SURFACE_BRAND_HOVER),
            theme.color(colors::PORTAL_SURFACE_BRAND_PRESSED),
            theme.color(colors::PORTAL_TEXT_ON_BRAND),
        )
    } else {
        (
            theme.color(colors::PORTAL_SURFACE_ROW_HOVER),
            theme.control_hover(),
            theme.control_pressed(),
            theme.text_primary(),
        )
    };
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .min_h(px(44.0))
        .px(px(16.0))
        .py(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(bg)
        .text_color(fg)
        .text_size(px(14.0))
        .line_height(px(20.0))
        .font_weight(FontWeight::MEDIUM)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .when(focused, |d| d.border_2().border_color(theme.focus_ring()))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(active))
        })
        .when(disabled, |d| d.opacity(0.6).cursor_default())
}

fn title_size(viewport_w: f32) -> f32 {
    (viewport_w * 0.08).min(font_size::PORTAL_TYPE_DISPLAY_XL_SIZE)
}

fn render_link(
    id: &'static str,
    label: &'static str,
    url: &'static str,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .underline()
        .text_color(theme.text_muted())
        .hover(|s| s.text_color(theme.text_primary()))
        .on_click(cx.listener(move |ws, _: &ClickEvent, _, cx| open_external_url(ws, url, cx)))
        .child(label)
}

fn render_agent_row(
    idx: usize,
    agent: &CloudAgent,
    checked: bool,
    busy: bool,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Stateful<Div> {
    let available = agent.is_available();
    let id = agent.id.clone();
    let brand_ink = theme.color(colors::PORTAL_TEXT_BRAND);
    let check_bg = if checked {
        brand_ink
    } else {
        theme.transparent()
    };
    let check_fg = theme.color(colors::PORTAL_SURFACE_ELEVATED);
    let box_el = div()
        .size(px(16.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(if checked {
            brand_ink
        } else {
            theme.text_muted()
        })
        .bg(check_bg)
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |d| d.child(icon(Icon::Check, 12.0, check_fg)));

    div()
        .id(("first-run-cloud-agent", idx))
        .debug_selector(move || format!("first-run-cloud-agent-{idx}"))
        .min_h(px(44.0))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .when(checked, |d| {
            d.bg(theme.color(colors::PORTAL_SURFACE_ROW_HOVER))
        })
        .when(available && !busy, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme.control_hover()))
                .on_click(cx.listener(move |ws, _: &ClickEvent, _, cx| {
                    cloud::toggle_pick(ws, &id, cx);
                }))
        })
        .when(!available, |d| d.opacity(0.6))
        .child(box_el)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary())
                .child(SharedString::from(agent.name.clone())),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted())
                .child(SharedString::from(agent.status_label().to_owned())),
        )
}

fn render_team_picker(
    team: &CloudTeam,
    picks: &[String],
    busy: bool,
    viewport_w: f32,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Div {
    let empty = team.agents.is_empty();
    let t_sz = title_size(viewport_w).min(28.0);
    let account_label = team
        .org_name
        .as_deref()
        .filter(|_| !team.is_personal)
        .unwrap_or(PERSONAL_ACCOUNT);
    let agents_url = if team.portal_base_url.trim().is_empty() {
        PORTAL_AGENTS_FALLBACK.to_owned()
    } else {
        format!("{}/agents", team.portal_base_url.trim_end_matches('/'))
    };
    let mut root = div()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font_family(faces::display())
                        .text_size(px(t_sz))
                        .line_height(px(t_sz * 1.2))
                        .text_color(theme.text_primary())
                        .child(if empty {
                            strings::SETTINGS_BACKUP_NO_AGENTS_TITLE
                        } else {
                            CHOOSE_AGENTS
                        }),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(theme.text_muted())
                        .child(if empty {
                            EMPTY_HELP
                        } else {
                            strings::INSTALL_CHOOSE_CLOUD_AGENTS
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary())
                        .child(SharedString::from(account_label.to_owned())),
                )
                .child(
                    div()
                        .id("first-run-cloud-switch-acct")
                        .text_size(px(13.0))
                        .text_color(theme.color(colors::PORTAL_TEXT_BRAND))
                        .cursor_pointer()
                        .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                            cloud::start_signin(ws, true, win, cx);
                        }))
                        .child(SIGN_IN_ANOTHER),
                ),
        );

    if empty {
        root = root.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .text_size(px(12.0))
                .text_color(theme.text_muted())
                .child(RETURN_HELP)
                .child(
                    div()
                        .id("first-run-cloud-signout")
                        .cursor_pointer()
                        .underline()
                        .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                            cloud::sign_out(ws, win, cx);
                        }))
                        .child(strings::SETTINGS_GATEWAY_SIGN_OUT),
                ),
        );
    } else {
        let mut list = div()
            .id("first-run-cloud-agent-list")
            .max_h(px(228.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0));
        for (idx, agent) in team.agents.iter().enumerate() {
            let checked = picks.iter().any(|p| p == &agent.id);
            list = list.child(render_agent_row(idx, agent, checked, busy, theme, cx));
        }
        root = root.child(list);
    }

    let primary_disabled = busy || (!empty && picks.is_empty());
    let primary_label = if empty {
        "Open Nous Portal"
    } else {
        strings::COMMON_CONNECT
    };
    root.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .when(!empty, |d| {
                d.child(
                    div()
                        .mr_auto()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted())
                        .child(SharedString::from(format!("{} selected", picks.len()))),
                )
            })
            .child(
                touch_button("first-run-cloud-back", false, false, busy, theme)
                    .min_h(px(36.0))
                    .when(empty, |d| d.mr_auto())
                    .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                        cloud::cancel(ws, win, cx);
                    }))
                    .child(strings::COMMON_BACK),
            )
            .child(
                touch_button("first-run-cloud-refresh", false, false, busy, theme)
                    .min_h(px(36.0))
                    .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                        cloud::start_signin(ws, false, win, cx);
                    }))
                    .child(REFRESH_LIST),
            )
            .child(
                touch_button(
                    "first-run-cloud-primary",
                    true,
                    false,
                    primary_disabled,
                    theme,
                )
                .min_h(px(36.0))
                .when(!primary_disabled, |d| {
                    let url = agents_url.clone();
                    d.on_click(cx.listener(move |ws, _: &ClickEvent, win, cx| {
                        if empty {
                            open_external_url(ws, &url, cx);
                        } else {
                            cloud::connect_picks(ws, win, cx);
                        }
                    }))
                })
                .child(primary_label),
            ),
    )
}

fn render_portal_progress(
    ws: &WingsWorkspace,
    viewport_w: f32,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Div {
    let st = &ws.first_run.cloud;
    let busy = st.phase != CloudPhase::Idle;
    if st.phase == CloudPhase::Browser {
        return div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(spinner(16.0, theme.color(colors::PORTAL_TEXT_BRAND)))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(theme.text_primary())
                            .child(BROWSER_PENDING),
                    ),
            )
            .child(
                touch_button("first-run-cloud-cancel", false, false, false, theme)
                    .min_h(px(36.0))
                    .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                        cloud::cancel(ws, win, cx);
                    }))
                    .child(strings::COMMON_CANCEL),
            );
    }
    if st.phase == CloudPhase::Loading {
        return div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(spinner(16.0, theme.color(colors::PORTAL_TEXT_BRAND)))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .text_color(theme.text_primary())
                            .child(strings::COMMON_LOADING),
                    ),
            )
            .child(
                touch_button("first-run-cloud-back", false, false, false, theme)
                    .min_h(px(36.0))
                    .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                        cloud::cancel(ws, win, cx);
                    }))
                    .child(strings::COMMON_BACK),
            );
    }
    if let Some(team) = st.team.as_ref() {
        return render_team_picker(team, &st.picks, busy, viewport_w, theme, cx);
    }
    div()
}

pub(super) fn render(
    ws: &WingsWorkspace,
    wide: bool,
    viewport_w: f32,
    theme: &Theme,
    cx: &WsCx<'_>,
) -> Div {
    let st = &ws.first_run;
    let choosing = st.cloud.is_choosing();
    let max_w = if choosing {
        if st.cloud.team.as_ref().is_some_and(|t| !t.agents.is_empty()) {
            824.0
        } else {
            848.0
        }
    } else {
        spacing::PORTAL_COLUMN_LANDING
    };
    let card_bg = if choosing {
        theme.color(colors::PORTAL_SURFACE_FLOATING)
    } else {
        mix_hsla(
            theme.color(colors::PORTAL_WELCOME_CARD),
            theme.color(colors::PORTAL_SURFACE_FLOATING),
            0.55,
        )
    };
    let mut card = div()
        .debug_selector(|| "first-run-light-card".to_owned())
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_FRAME))
        .bg(card_bg)
        .p(px(if wide { 32.0 } else { 20.0 }))
        .shadow(theme.shadow_floating())
        .flex()
        .flex_col()
        .gap(px(20.0));

    if choosing {
        card = card.child(render_portal_progress(ws, viewport_w, theme, cx));
    } else {
        let on_brand = theme.color(colors::PORTAL_TEXT_ON_BRAND);
        let brand_ink = theme.color(colors::PORTAL_TEXT_BRAND);
        let installed = st.local_state.is_installed();
        let primary_btn = touch_button(
            "first-run-cloud-signin",
            true,
            st.choice_focus_idx == 0,
            false,
            theme,
        )
        .w_full()
        .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
            cloud::start_signin(ws, false, win, cx);
        }))
        .child(icon(Icon::Cloud, 20.0, on_brand))
        .child(SharedString::from(format_install_sign_in_with(
            "Nous Portal",
        )));
        card = card.child(primary_btn);

        if st.cloud.login_failed {
            card = card.child(
                touch_button("first-run-cloud-switch", false, false, false, theme)
                    .w_full()
                    .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| {
                        cloud::start_signin(ws, true, win, cx);
                    }))
                    .child(strings::INSTALL_CHANGE_CLOUD_ACCOUNT),
            );
        }

        let chev = if st.other_ways {
            Icon::ChevronUp
        } else {
            Icon::ChevronDown
        };
        let toggle = div()
            .id("first-run-other-ways")
            .debug_selector(|| "first-run-other-ways".to_owned())
            .w_full()
            .py(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .text_size(px(14.0))
            .line_height(px(20.0))
            .font_weight(FontWeight::NORMAL)
            .text_color(theme.text_primary())
            .cursor_pointer()
            .when(st.choice_focus_idx == 1, |d| {
                d.rounded(px(6.0))
                    .border_2()
                    .border_color(theme.focus_ring())
            })
            .on_click(cx.listener(|ws, _: &ClickEvent, _, cx| toggle_other_ways(ws, cx)))
            .child(OTHER_WAYS)
            .child(icon(chev, 14.0, theme.text_muted()));

        let mut other = div()
            .w_full()
            .border_t_1()
            .border_color(theme.color(colors::UI_STROKE_TERTIARY))
            .pt(px(20.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(toggle);

        if st.other_ways {
            let local_busy = st.local_starting || st.local_waiting;
            let self_btn = touch_button(
                "first-run-self-hosted",
                false,
                st.choice_focus_idx == 2,
                false,
                theme,
            )
            .flex_1()
            .min_w_0()
            .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| open_remote(ws, win, cx)))
            .child(icon(Icon::Link, 16.0, brand_ink))
            .child(div().text_center().child(SELF_HOSTED));

            let local_btn = touch_button(
                "first-run-run-locally",
                false,
                st.choice_focus_idx == 3,
                local_busy,
                theme,
            )
            .flex_1()
            .min_w_0()
            .on_click(cx.listener(|ws, _: &ClickEvent, win, cx| click_run_locally(ws, win, cx)))
            .child(if local_busy {
                spinner(16.0, brand_ink).into_any_element()
            } else {
                icon(Icon::Monitor, 16.0, brand_ink).into_any_element()
            })
            .child(div().text_center().child(strings::INSTALL_RUN_LOCALLY))
            .when(!installed, |d| {
                d.child(icon(Icon::ExternalLink, 14.0, theme.text_muted()))
            });

            other = other.child(
                div()
                    .debug_selector(|| "first-run-other-ways-panel".to_owned())
                    .w_full()
                    .flex()
                    .gap(px(12.0))
                    .when(wide, |d| d.flex_row().items_stretch())
                    .when(!wide, |d| d.flex_col())
                    .child(self_btn)
                    .child(local_btn),
            );
        }
        card = card.child(other);
    }

    if let Some(err) = st
        .cloud
        .error
        .as_deref()
        .or(st.local_error.as_deref())
        .filter(|e| !e.is_empty())
    {
        card = card.child(
            div()
                .debug_selector(|| "first-run-cloud-error".to_owned())
                .text_size(px(14.0))
                .line_height(px(20.0))
                .text_color(theme.text_danger())
                .child(SharedString::from(err.to_owned())),
        );
    }

    let mut footer = div()
        .debug_selector(|| "first-run-footer".to_owned())
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .text_center()
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme.text_muted())
        .child(strings::INSTALL_REMOTE_ACCESS_OFF);

    if !choosing {
        footer = footer.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_center()
                .child(strings::BUTTERBAR_LEGAL_BEFORE)
                .child(render_link(
                    "first-run-terms-link",
                    strings::BUTTERBAR_LEGAL_TERMS,
                    TERMS_URL,
                    theme,
                    cx,
                ))
                .child(strings::BUTTERBAR_LEGAL_BETWEEN)
                .child(render_link(
                    "first-run-privacy-link",
                    strings::BUTTERBAR_LEGAL_PRIVACY,
                    PRIVACY_URL,
                    theme,
                    cx,
                ))
                .child(strings::BUTTERBAR_LEGAL_AFTER),
        );
    }

    let t_sz = title_size(viewport_w);
    div()
        .w_full()
        .max_w(px(max_w))
        .min_w_0()
        .pt(px(24.0))
        .flex()
        .flex_col()
        .gap(px(24.0))
        .when(!choosing, |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_center()
                    .child(
                        div()
                            .debug_selector(|| "first-run-light-title".to_owned())
                            .font_family(faces::display())
                            .text_size(px(t_sz))
                            .line_height(px(t_sz * 1.2))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.text_primary())
                            .child(WELCOME_TITLE),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .text_size(px(14.0))
                            .line_height(px(20.0))
                            .text_color(theme.text_muted())
                            .child(WELCOME_INTRO),
                    ),
            )
        })
        .child(card)
        .child(footer)
}
