use std::rc::Rc;

use super::card::{build_cta, notice_pill, qr_module, row_glyph, tooltip_surface};
use super::*;
use crate::model::{FreeTierNoticeTone, NavDestination, UpdatePhase, noop_action_handler};
use wings_tokens::generated::colors;
use wings_ui::theme::FONT_BODY;

fn sample_rows(unseen: bool) -> Vec<NotificationTrayRow> {
    vec![
        NotificationTrayRow {
            id: "routine-result".to_owned(),
            title: "Morning digest".to_owned(),
            description: "Ran 2m ago".to_owned(),
            action_label: Some("Open".to_owned()),
            when: Some("2 min. ago".to_owned()),
            unseen,
        },
        NotificationTrayRow {
            id: "app-update".to_owned(),
            title: "Update available".to_owned(),
            description: "Install when ready".to_owned(),
            action_label: Some("Update".to_owned()),
            when: None,
            unseen: false,
        },
    ]
}

fn count_tray_handler_clones(
    state: &ShellState,
    theme: &Theme,
    handler: &ShellActionHandler,
) -> usize {
    let before = Rc::strong_count(handler);
    let layers = render_notification_tray(state, theme, handler).expect("open tray");
    let delta = Rc::strong_count(handler) - before;
    for layer in layers {
        let _ = layer.into_any_element();
    }
    delta
}

#[test]
fn validate_portal_cta_url_accepts_only_canonical_portal_origin() {
    let accept = [
        (
            "https://portal.nousresearch.com",
            "https://portal.nousresearch.com/",
        ),
        (
            "https://portal.nousresearch.com/",
            "https://portal.nousresearch.com/",
        ),
        (
            "https://portal.nousresearch.com/welcome",
            "https://portal.nousresearch.com/welcome",
        ),
        (
            "https://portal.nousresearch.com/pricing?plan=pro",
            "https://portal.nousresearch.com/pricing?plan=pro",
        ),
        (
            "https://portal.nousresearch.com?plan=pro",
            "https://portal.nousresearch.com/?plan=pro",
        ),
        (
            "https://portal.nousresearch.com/pricing#pro",
            "https://portal.nousresearch.com/pricing#pro",
        ),
        (
            "https://portal.nousresearch.com#top",
            "https://portal.nousresearch.com/#top",
        ),
        (
            "https://portal.nousresearch.com:443",
            "https://portal.nousresearch.com/",
        ),
        (
            "https://portal.nousresearch.com:443/welcome?ref=tray",
            "https://portal.nousresearch.com/welcome?ref=tray",
        ),
        (
            "HTTPS://PORTAL.NOUSRESEARCH.COM:443/Manage",
            "https://portal.nousresearch.com/Manage",
        ),
    ];
    for (raw, want) in accept {
        assert_eq!(
            crate::validate_portal_cta_url(raw).as_deref(),
            Some(want),
            "expected accept for {raw:?}"
        );
        assert_eq!(validate_portal_cta_url(raw).as_deref(), Some(want));
    }

    let reject = [
        "",
        " ",
        "not a url",
        "http://portal.nousresearch.com/welcome",
        "http://portal.nousresearch.com:443/welcome",
        "https://portal.nousresearch.com:80/welcome",
        "https://portal.nousresearch.com:8443/welcome",
        "https://portal.nousresearch.com:/welcome",
        "https://portal.nousresearch.com:0443/welcome",
        "https://user:pass@portal.nousresearch.com/welcome",
        "https://user@portal.nousresearch.com/welcome",
        "https://@portal.nousresearch.com/welcome",
        "https://portal.nousresearch.com@evil.example/welcome",
        "https://portal.nousresearch.com:443@evil.example/welcome",
        "https://evil.portal.nousresearch.com/welcome",
        "https://portal.nousresearch.com.evil.com/welcome",
        "https://portal.nousresearch.com.evil.example/welcome",
        "https://portal.nousresearch.com./welcome",
        "https://evil.example/welcome",
        "https://hermesagent.com/mobile",
        "blob:https://portal.nousresearch.com/trial",
        "javascript:alert(1)",
        "javascript://portal.nousresearch.com/%0aalert(1)",
        "data:text/html,hello",
        "file:///etc/passwd",
        "ftp://portal.nousresearch.com/file",
        "wss://portal.nousresearch.com/ws",
        "https://portal.nousresearch.com\\evil.example",
        "https://portal.nousresearch.com\\@evil.example",
        "https://portal.nousresearch.com//evil.example",
        "https://portal.nousresearch.com/a b",
        " https://portal.nousresearch.com/welcome",
        "https://portal.nousresearch.com/welcome ",
        "https://portal.nousresearch.com/a\nb",
        "https://portal.nousresearch.com/a\rb",
        "https://portal.nousresearch.com/a\tb",
        "https://portal.nousresearch.com/a\0b",
        "https://portal.nousresearch.com/a\x1fb",
        "https://portal.nousresearch.com/a\x7fb",
        "https://portal.nousresearch.com/a\u{0085}b",
        "https://portal.nousresearch.com/a\"b",
        "https://portal.nousresearch.com/a<script>",
    ];
    for raw in reject {
        assert_eq!(
            validate_portal_cta_url(raw),
            None,
            "expected reject for {raw:?}"
        );
    }
    let over_max = format!("https://portal.nousresearch.com/{}", "a".repeat(2048));
    assert_eq!(validate_portal_cta_url(&over_max), None);
}

#[test]
fn free_tier_notice_card_gates_cta_dismissible_and_styles_by_tone() {
    let handler = noop_action_handler();
    let base_card =
        |cta_url: Option<&str>, dismissible: Option<bool>, unseen: bool| FreeTierNoticeCard {
            title: "Trial ends in 2 days".to_owned(),
            body: Some("Upgrade to keep your Cloud Agent running.".to_owned()),
            badge: Some("Plus active".to_owned()),
            tone: FreeTierNoticeTone::Success,
            cta_label: Some("Upgrade plan".to_owned()),
            cta_url: cta_url.map(str::to_owned),
            dismissible,
            unseen,
        };
    assert_eq!(row_glyph(TrayItemId::FreeTierNotice.slug()), Icon::Cloud);
    assert_eq!(row_glyph(TrayItemId::MobileApp.slug()), Icon::Smartphone);
    assert_eq!(row_glyph(TrayItemId::AppUpdate.slug()), Icon::UpdatesSync);

    for theme in [Theme::dark(), Theme::light()] {
        let mut pill = notice_pill("Plus active", FreeTierNoticeTone::Warning, &theme);
        assert_eq!(
            pill.style().background,
            Some(
                theme
                    .token_color("msg-chip-attention-fill", colors::MSG_CHIP_ATTENTION_FILL)
                    .into()
            )
        );
        assert_eq!(
            pill.style().text.color,
            Some(theme.token_color("msg-chip-attention-ink", colors::MSG_CHIP_ATTENTION_INK))
        );
        assert_eq!(
            pill.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_SURFACE).into())
        );
        let _ = pill.into_any_element();

        for (tone, fill_tok, fill_pair, ink_tok, ink_pair) in [
            (
                FreeTierNoticeTone::Neutral,
                "msg-chip-neutral-fill",
                colors::MSG_CHIP_NEUTRAL_FILL,
                "msg-chip-neutral-ink",
                colors::MSG_CHIP_NEUTRAL_INK,
            ),
            (
                FreeTierNoticeTone::Danger,
                "msg-chip-danger-fill",
                colors::MSG_CHIP_DANGER_FILL,
                "msg-chip-danger-ink",
                colors::MSG_CHIP_DANGER_INK,
            ),
            (
                FreeTierNoticeTone::Success,
                "msg-chip-good-fill",
                colors::MSG_CHIP_GOOD_FILL,
                "msg-chip-good-ink",
                colors::MSG_CHIP_GOOD_INK,
            ),
        ] {
            let mut p = notice_pill("Status", tone, &theme);
            assert_eq!(
                p.style().background,
                Some(theme.token_color(fill_tok, fill_pair).into())
            );
            assert_eq!(
                p.style().text.color,
                Some(theme.token_color(ink_tok, ink_pair))
            );
            let _ = p.into_any_element();
        }

        let id = TrayItemId::FreeTierNotice.slug();
        let loud = TrayCta::activate(0, id, "Upgrade plan".into(), Emphasis::Primary);
        let mut cta = build_cta(loud, &theme, &handler);
        assert_eq!(cta.style().background, Some(theme.brand().into()));
        assert_eq!(cta.style().text.color, Some(theme.text_on_brand()));
        assert_eq!(
            cta.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        let _ = cta.into_any_element();

        let state_for = |card: Option<FreeTierNoticeCard>| ShellState {
            notifications_open: true,
            free_tier_notice: card,
            ..ShellState::default()
        };
        let empty = count_tray_handler_clones(&state_for(None), &theme, &handler);
        let missing_cta = count_tray_handler_clones(
            &state_for(Some(base_card(None, None, false))),
            &theme,
            &handler,
        );
        assert_eq!(missing_cta, empty + 1); // dismiss button only

        for bad in [
            "https://evil.example/upgrade",
            "http://portal.nousresearch.com/pricing",
            "https://portal.nousresearch.com@evil.example/",
            "javascript:alert(1)",
            "https://portal.nousresearch.com/a\nb",
        ] {
            let invalid = count_tray_handler_clones(
                &state_for(Some(base_card(Some(bad), None, false))),
                &theme,
                &handler,
            );
            assert_eq!(invalid, missing_cta, "invalid CTA {bad:?} must be omitted");
        }

        let valid_cta = count_tray_handler_clones(
            &state_for(Some(base_card(
                Some("https://portal.nousresearch.com:443/pricing?plan=pro"),
                None,
                false,
            ))),
            &theme,
            &handler,
        );
        assert_eq!(valid_cta, missing_cta + 1); // dismiss + CTA

        let non_dismissible = count_tray_handler_clones(
            &state_for(Some(base_card(
                Some("https://portal.nousresearch.com/pricing"),
                Some(false),
                false,
            ))),
            &theme,
            &handler,
        );
        assert_eq!(non_dismissible, valid_cta - 1); // CTA only

        let unseen_card = count_tray_handler_clones(
            &state_for(Some(base_card(None, None, true))),
            &theme,
            &handler,
        );
        assert_eq!(unseen_card, missing_cta + 1); // dismiss + mark-all-read

        // Blank-title standalone card is skipped.
        let blank = count_tray_handler_clones(
            &state_for(Some(FreeTierNoticeCard {
                title: "   ".to_owned(),
                cta_url: Some("https://portal.nousresearch.com/pricing".to_owned()),
                ..Default::default()
            })),
            &theme,
            &handler,
        );
        assert_eq!(blank, empty);

        // Matching row in notification_items is replaced once (not duplicated).
        let with_row = ShellState {
            notifications_open: true,
            notification_items: vec![NotificationTrayRow {
                id: TrayItemId::FreeTierNotice.slug().to_owned(),
                title: "Fallback".to_owned(),
                description: String::new(),
                action_label: Some("Ignored".to_owned()),
                when: None,
                unseen: false,
            }],
            free_tier_notice: Some(base_card(
                Some("https://portal.nousresearch.com/pricing"),
                None,
                false,
            )),
            ..ShellState::default()
        };
        assert_eq!(
            count_tray_handler_clones(&with_row, &theme, &handler),
            valid_cta
        );

        // Row-only free-tier-notice (no free_tier_notice payload) fails closed with no CTA.
        let row_only = ShellState {
            free_tier_notice: None,
            ..with_row
        };
        assert_eq!(
            count_tray_handler_clones(&row_only, &theme, &handler),
            missing_cta
        );
    }
}

#[test]
fn mobile_app_card_gates_cta_cloud_action_and_deduplicates_row() {
    let handler = noop_action_handler();
    let state_for = |card: Option<MobileAppNoticeCard>| ShellState {
        notifications_open: true,
        mobile_app_notice: card,
        ..ShellState::default()
    };

    for theme in [Theme::dark(), Theme::light()] {
        let empty = count_tray_handler_clones(&state_for(None), &theme, &handler);
        let missing = count_tray_handler_clones(
            &state_for(Some(MobileAppNoticeCard::default())),
            &theme,
            &handler,
        );
        assert_eq!(missing, empty + 1); // dismiss only

        for bad in [
            "http://portal.nousresearch.com/mobile",
            "https://evil.portal.nousresearch.com/mobile",
            "https://portal.nousresearch.com/mobile",
            "https://hermesagent.com/mobile?next=x",
            "data:text/html,x",
        ] {
            let invalid = count_tray_handler_clones(
                &state_for(Some(MobileAppNoticeCard {
                    cta_url: Some(bad.to_owned()),
                    offer_cloud: false,
                    unseen: false,
                })),
                &theme,
                &handler,
            );
            assert_eq!(
                invalid, missing,
                "invalid mobile CTA {bad:?} must be omitted"
            );
        }

        let valid = count_tray_handler_clones(
            &state_for(Some(MobileAppNoticeCard {
                cta_url: Some(HERMES_MOBILE_URL.to_owned()),
                offer_cloud: false,
                unseen: false,
            })),
            &theme,
            &handler,
        );
        assert_eq!(valid, missing + 1); // dismiss + primary CTA

        let with_cloud = count_tray_handler_clones(
            &state_for(Some(MobileAppNoticeCard {
                cta_url: Some(HERMES_MOBILE_URL.to_owned()),
                offer_cloud: true,
                unseen: false,
            })),
            &theme,
            &handler,
        );
        assert_eq!(with_cloud, valid + 1); // dismiss + primary + cloud secondary CTA

        let unseen = count_tray_handler_clones(
            &state_for(Some(MobileAppNoticeCard {
                cta_url: None,
                offer_cloud: false,
                unseen: true,
            })),
            &theme,
            &handler,
        );
        assert_eq!(unseen, missing + 1); // dismiss + mark-all-read

        // Matching row is deduplicated; row-only fails closed without primary CTA.
        let with_row = ShellState {
            notifications_open: true,
            notification_items: vec![NotificationTrayRow {
                id: TrayItemId::MobileApp.slug().to_owned(),
                title: String::new(),
                description: String::new(),
                action_label: Some("Should not mount".to_owned()),
                when: None,
                unseen: false,
            }],
            mobile_app_notice: Some(MobileAppNoticeCard {
                cta_url: Some(HERMES_MOBILE_URL.to_owned()),
                offer_cloud: false,
                unseen: false,
            }),
            ..ShellState::default()
        };
        assert_eq!(
            count_tray_handler_clones(&with_row, &theme, &handler),
            valid
        );
        let row_only = ShellState {
            mobile_app_notice: None,
            ..with_row
        };
        assert_eq!(
            count_tray_handler_clones(&row_only, &theme, &handler),
            missing
        );
    }
}

#[test]
fn tray_entry_order_inserts_special_cards_in_protocol_slot_order() {
    let state = ShellState {
        notification_items: vec![
            NotificationTrayRow {
                id: TrayItemId::RoutineResult.slug().to_owned(),
                title: "Routine".to_owned(),
                ..Default::default()
            },
            NotificationTrayRow {
                id: TrayItemId::NewVersion.slug().to_owned(),
                title: "New".to_owned(),
                ..Default::default()
            },
        ],
        free_tier_notice: Some(FreeTierNoticeCard {
            title: "Trial".to_owned(),
            ..Default::default()
        }),
        mobile_app_notice: Some(MobileAppNoticeCard::default()),
        ..ShellState::default()
    };
    let entries = collect_tray_entries(&state);
    let ids: Vec<&str> = entries.iter().map(TrayEntryView::id).collect();
    assert_eq!(
        ids,
        vec![
            TrayItemId::RoutineResult.slug(),
            TrayItemId::FreeTierNotice.slug(),
            TrayItemId::NewVersion.slug(),
            TrayItemId::MobileApp.slug(),
        ]
    );
}

#[test]
fn notification_tray_renders_only_when_open_and_matches_geometry() {
    let handler = noop_action_handler();
    let mut state = ShellState::default();
    assert_eq!(NOTIFICATION_TRAY_WIDTH, 456.0);
    assert_eq!(NOTIFICATION_TRAY_PADDING, 16.0);
    assert_eq!(
        notif_dismiss_command("app-update"),
        "notif:dismiss:app-update"
    );
    assert_eq!(
        notif_activate_command("routine-result"),
        "notif:activate:routine-result"
    );
    assert_eq!(notification_tray_anchor(&state, 900.0), (208.0, 50.0));
    state.update_phase = Some(UpdatePhase::Available);
    assert_eq!(notification_tray_anchor(&state, 900.0), (208.0, 84.0));
    state.rail_collapsed = true;
    assert_eq!(notification_tray_anchor(&state, 900.0), (88.0, 112.0));
    state.update_phase = None;
    assert_eq!(notification_tray_anchor(&state, 900.0), (88.0, 64.0));

    for theme in [Theme::dark(), Theme::light()] {
        assert!(render_notification_tray(&state, &theme, &handler).is_none());

        // Open and empty.
        state.notifications_open = true;
        state.notification_items.clear();
        let mut empty_surface = build_notification_tray_surface(&state, &theme, &handler);
        let s = empty_surface.style();
        assert_eq!(s.size.width, Some(px(NOTIFICATION_TRAY_WIDTH).into()));
        assert_eq!(s.text.font_family.as_deref(), Some(FONT_BODY));
        // The rim is drawn outside the box, so the content keeps main's full width.
        assert_eq!(s.border_widths.top, None);
        let rings = s.box_shadow.as_ref().expect("shadows");
        assert_eq!(rings.last().map(|r| r.spread_radius), Some(px(1.0)));
        assert_eq!(s.background, Some(theme.elevated().into()));
        let _ = empty_surface.into_any_element();

        let mut dismiss_btn = build_dismiss_button(0, "routine-result", &theme, &handler);
        assert_eq!(
            dismiss_btn.style().mouse_cursor,
            Some(gpui::CursorStyle::PointingHand)
        );
        let _ = dismiss_btn.into_any_element();

        let mut tip = tooltip_surface("Dismiss notification", &theme);
        assert_eq!(tip.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
        assert_eq!(tip.style().padding.left, Some(px(10.0).into()));
        assert_eq!(tip.style().padding.top, Some(px(6.0).into()));
        assert_eq!(
            tip.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CARD).into())
        );
        let _ = tip.into_any_element();
        let empty_layers =
            render_notification_tray(&state, &theme, &handler).expect("open empty tray");
        assert_eq!(empty_layers.len(), 2);
        for layer in empty_layers {
            let _ = layer.into_any_element();
        }

        // Open and populated: mark-all-read button mounts only when any row is unseen.
        let count_clones = |items: Vec<NotificationTrayRow>| {
            let snapshot = ShellState {
                notifications_open: true,
                notification_items: items,
                ..state.clone()
            };
            count_tray_handler_clones(&snapshot, &theme, &handler)
        };
        let seen_clones = count_clones(sample_rows(false));
        let unseen_clones = count_clones(sample_rows(true));
        assert_eq!(unseen_clones, seen_clones + 1);

        state.notifications_open = false;
    }
}

#[test]
fn shell_state_clears_notifications_open_on_nav_palette_and_tab_menu() {
    let mut state = ShellState::default();
    assert!(!state.notifications_open);
    assert!(state.notification_items.is_empty());

    state.notifications_open = true;
    state.select_nav(NavDestination::Settings);
    assert!(!state.notifications_open);

    state.notifications_open = true;
    state.apply_action(&ShellAction::OpenCommandPalette);
    assert!(!state.notifications_open);

    state.notifications_open = true;
    state.apply_action(&ShellAction::ToggleTabMenu);
    assert!(state.tab_menu_open);
    assert!(!state.notifications_open);

    // Closing the tab menu leaves notifications_open untouched.
    state.notifications_open = true;
    state.apply_action(&ShellAction::ToggleTabMenu);
    assert!(!state.tab_menu_open);
    assert!(state.notifications_open);
}

#[test]
fn notification_tray_viewport_margin_clamp_leaves_resting_and_clamps_gutters() {
    let margins = Edges {
        top: px(VIEWPORT_TOP_MARGIN),
        right: px(VIEWPORT_EDGE_MARGIN),
        bottom: px(50.0),
        left: px(VIEWPORT_EDGE_MARGIN),
    };
    let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), Size::new(px(w), px(h)));
    let vp = |w, h| Size::new(px(w), px(h));
    let delta = |r, v, ins| clamp_edges_delta(r, v, margins, ins);
    // Resting at 1440x900: zero shift.
    assert_eq!(
        delta(rect(208.0, 650.0, 344.0, 200.0), vp(1440.0, 900.0), None),
        point(px(0.0), px(0.0))
    );
    // Top inside (0, 16) gutter and right inside (vw - 8, vw) gutter.
    assert_eq!(
        delta(rect(208.0, 10.0, 344.0, 460.0), vp(556.0, 520.0), None),
        point(px(-4.0), px(6.0))
    );
    // Client inset extends top margin gutter from 16 to 28.
    let inset_r = rect(208.0, 20.0, 344.0, 450.0);
    assert_eq!(
        delta(inset_r, vp(1440.0, 520.0), Some(px(12.0))),
        point(px(0.0), px(8.0))
    );
    // Non-finite inputs clamp deterministically without NaN.
    let bad = rect(f32::NAN, f32::INFINITY, 344.0, 200.0);
    let d = delta(bad, vp(1440.0, 900.0), None);
    assert!(f32::from(d.x).is_finite() && f32::from(d.y).is_finite());
    let nan_pt = point(px(f32::NAN), px(0.0));
    assert!(resolve_clamped_offset(nan_pt, point(px(0.0), px(0.0)), d).is_some());
    let body = include_str!("notification_tray.rs")
        .split("pub fn render_notification_tray(")
        .nth(1)
        .and_then(|rest| rest.split("\n#[cfg(test)]").next())
        .expect("render_notification_tray body");
    assert!(body.contains("wrap_viewport_margin_clamp(") && body.contains("lazy_in_viewport("));
    assert!(body.contains("POPOVER_BACKDROP") && body.contains("POPOVER + 1"));
    assert!(include_str!("overlays.rs").contains("z_order::POPOVER_BACKDROP"));
}

#[test]
fn notification_tray_anchor_uses_compact_rail_metrics_below_600px() {
    let mut s = ShellState {
        rail_collapsed: true,
        ..ShellState::default()
    };
    assert_eq!(bottom_nav_items(&s).len(), 2);
    for vh in [520.0, 599.5] {
        assert_eq!(notification_tray_anchor(&s, vh), (88.0, 52.0));
    }
    for vh in [600.0, 900.0, 0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(notification_tray_anchor(&s, vh), (88.0, 64.0));
    }
    s.update_phase = Some(UpdatePhase::Available);
    assert_eq!(bottom_nav_items(&s).len(), 3);
    assert_eq!(notification_tray_anchor(&s, 520.0), (88.0, 88.0));
    for vh in [600.0, 900.0] {
        assert_eq!(notification_tray_anchor(&s, vh), (88.0, 112.0));
    }
    s.rail_collapsed = false;
    for vh in [520.0, 600.0, 900.0] {
        assert_eq!(notification_tray_anchor(&s, vh), (208.0, 84.0));
    }
    s.update_phase = None;
    for vh in [520.0, 600.0, 900.0] {
        assert_eq!(notification_tray_anchor(&s, vh), (208.0, 50.0));
    }
}

#[test]
fn mobile_app_code_has_the_three_finder_patterns_and_a_quiet_background() {
    // Finder patterns are 7x7 rings around a 3x3 block in three corners, never the fourth.
    for (ox, oy) in [(0, 0), (22, 0), (0, 22)] {
        for y in 0..7 {
            for x in 0..7 {
                let edge = x == 0 || x == 6 || y == 0 || y == 6;
                let core = (2..5).contains(&x) && (2..5).contains(&y);
                assert_eq!(
                    qr_module(ox + x, oy + y),
                    edge || core,
                    "({ox},{oy}) {x},{y}"
                );
            }
        }
    }
    assert!(!qr_module(29, 0) && !qr_module(0, 29));
}

#[test]
fn read_cards_quiet_their_actions_and_updates_group_first() {
    let row = |unseen| NotificationTrayRow {
        id: TrayItemId::RoutineResult.slug().to_owned(),
        action_label: Some("Open".to_owned()),
        unseen,
        ..NotificationTrayRow::default()
    };
    assert_eq!(row_card(0, &row(true)).ctas[0].emphasis, Emphasis::Primary);
    assert_eq!(
        row_card(0, &row(false)).ctas[0].emphasis,
        Emphasis::Tertiary
    );
    // A pinned account condition stays loud after it is read.
    let pinned = FreeTierNoticeCard {
        title: "Trial ended".to_owned(),
        cta_url: Some("https://portal.nousresearch.com/pricing".to_owned()),
        dismissible: Some(false),
        ..FreeTierNoticeCard::default()
    };
    let card = free_tier_card(0, None, Some(&pinned));
    assert!(card.ctas[0].emphasis == Emphasis::Primary && !card.dismissible);
    assert!(is_app_update("app-update") && !is_app_update("mobile-app"));
    assert_eq!(tray_total_label(1), "1 notification");
    assert_eq!(tray_total_label(3), "3 notifications");
}

#[test]
fn notification_tray_uses_rounded_lg_radius_matching_desktop() {
    let handler: ShellActionHandler = std::rc::Rc::new(|_, _, _| {});
    let state = ShellState::default();
    for theme in [Theme::dark(), Theme::light()] {
        let mut tray = build_notification_tray_surface(&state, &theme, &handler);
        assert_eq!(
            tray.style().corner_radii.top_left,
            Some(px(radius::RADIUS_LG).into()),
            "notification tray computes rounded-lg (7.2px) in Desktop"
        );
    }
}
