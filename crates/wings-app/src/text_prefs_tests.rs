//! Interface size, chat text size, font and direction against real workspace windows.

use gpui::{Pixels, TestAppContext, VisualTestContext, point, px};
use serde_json::{Map, Value, json};
use wings_protocol::core::Client;
use wings_ui::direction::{self, TextDirection};
use wings_ui::{faces, scale};
use wings_webview::{DeferredBridgeOp, PortalBridgeToWeb};

use super::tests::{WsWin, draw_frame, long_transcript_workspace, open_ws, scroll_pos};
use crate::bootstrap::window_zoom;
use crate::globals::ProtocolClientGlobal;
use crate::install_test_guards;
use crate::prefs::SharedUiPrefs;
use crate::reading_anchor::{self, Place, ReadingAnchor};
use crate::text_prefs::{self, CHAT_TEXT_KEY, DIRECTION_KEY};
use crate::workspace::ConnectionMode;

/// Tests share a thread, so each one starts and ends at the defaults.
struct Defaults;

impl Defaults {
    fn set() -> Self {
        drop(Self);
        Self
    }
}

impl Drop for Defaults {
    fn drop(&mut self) {
        scale::set_interface_scale(1.0);
        scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
        faces::set_chosen(None);
        direction::set_chosen(TextDirection::Auto);
    }
}

fn write(cx: &mut VisualTestContext, key: &str, value: Value) {
    let values: Map<String, Value> = [(key.to_owned(), value)].into_iter().collect();
    cx.update(|_, cx| text_prefs::apply_live(&values, cx));
    cx.run_until_parked();
}

fn settle(windows: [&mut VisualTestContext; 2]) {
    for window in windows {
        for _ in 0..4 {
            window.update(|window, cx| window.simulate_next_frame(cx));
            draw_frame(window);
        }
    }
}

fn height(v: &mut VisualTestContext, name: &'static str) -> Pixels {
    v.debug_bounds(name).expect(name).size.height
}

fn total(w: &WsWin, v: &VisualTestContext) -> Pixels {
    scroll_pos(w, v).0
}

fn reading(w: &WsWin, v: &VisualTestContext) -> ReadingAnchor {
    let place = w.read_with(v, |ws, _| reading_anchor::capture(ws)).unwrap();
    match place {
        Some(Place::At(anchor)) => anchor,
        other => panic!("expected to be reading in the middle, not {other:?}"),
    }
}

/// Two windows on a long chat; the first is being read in the middle, the second at the end.
fn two_readers(
    cx: &mut TestAppContext,
) -> ((WsWin, VisualTestContext), (WsWin, VisualTestContext)) {
    let open = |id: &str, cx: &mut TestAppContext| {
        let ws = long_transcript_workspace(id, 48);
        open_ws(ws, ConnectionMode::Connected, (1200.0, 600.0), cx)
    };
    let mut a = open("t-1", cx);
    let mut b = open("t-1", cx);
    settle([&mut a.1, &mut b.1]);
    let middle = -total(&a.0, &a.1) * 0.4;
    let scroll = a.0.read_with(&a.1, |ws, _| ws.transcript_scroll.clone());
    scroll.unwrap().set_offset(point(px(0.0), middle));
    settle([&mut a.1, &mut b.1]);
    (a, b)
}

#[gpui::test]
fn chat_text_size_changes_every_window_live_and_keeps_the_place(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let ((a, mut va), (b, mut vb)) = two_readers(cx);
    let (start, default_a, default_b) = (reading(&a, &va), total(&a, &va), total(&b, &vb));
    let composer = height(&mut va, "portal-composer");

    for (percent, grows) in [("90", false), ("175", true)] {
        write(&mut va, CHAT_TEXT_KEY, json!(percent));
        settle([&mut va, &mut vb]);
        for (now, before) in [(total(&a, &va), default_a), (total(&b, &vb), default_b)] {
            assert_eq!(now > before, grows, "{percent}: {now:?} against {before:?}");
        }
        let now = reading(&a, &va);
        assert_eq!(now.message(), start.message(), "{percent}");
        assert!(
            (now.fraction() - start.fraction()).abs() < 0.03,
            "{percent}: {now:?}"
        );
        let (max, offset) = scroll_pos(&b, &vb);
        assert_eq!(offset, -max, "{percent}: the other window stays at the end");
        // Its padding takes up the difference, so one line always fills the control row.
        assert_eq!(height(&mut va, "portal-composer"), composer, "{percent}");
    }

    // Cleared and unusable values are the default, down to the pixel.
    for value in [Value::Null, json!("109"), json!(175)] {
        write(&mut va, CHAT_TEXT_KEY, json!("150"));
        write(&mut va, CHAT_TEXT_KEY, value);
        settle([&mut va, &mut vb]);
        assert_eq!((total(&a, &va), total(&b, &vb)), (default_a, default_b));
    }
}

#[gpui::test]
fn chat_text_size_reaches_the_draft(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let ws = long_transcript_workspace("t-1", 4);
    let (w, mut v) = open_ws(ws, ConnectionMode::Connected, (1200.0, 600.0), cx);
    w.update(&mut v, |ws, _, cx| {
        ws.composer_input
            .update(cx, |input, cx| input.set_text("one\ntwo\nthree", cx));
    })
    .unwrap();
    let mut at = |percent: &str| {
        write(&mut v, CHAT_TEXT_KEY, json!(percent));
        (0..3).for_each(|_| draw_frame(&mut v));
        height(&mut v, "composer-rich-input")
    };
    let [small, default, large] = ["90", "110", "175"].map(&mut at);
    assert!(
        small < default && default < large,
        "{small:?} {default:?} {large:?}"
    );
    // Three lines grow by 13 each, less the 13 of padding a taller line takes up.
    let grown = large - default;
    assert!((grown - px(26.0)).abs() <= px(1.0), "{grown:?}");
}

#[gpui::test]
fn a_size_change_measures_the_chat_again_once(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let ((a, mut va), (_, mut vb)) = two_readers(cx);
    write(&mut va, CHAT_TEXT_KEY, json!("150"));
    settle([&mut va, &mut vb]);
    let slice = |v: &VisualTestContext| {
        let metrics =
            |ws: &crate::workspace::WingsWorkspace| ws.transcript_follow.window_metrics.active();
        a.read_with(v, |ws, _| metrics(ws).unwrap().last_slice().unwrap())
            .unwrap()
    };
    let settled = slice(&va);
    assert!(
        settled.is_virtualized() && settled.known + 1 == settled.count,
        "{settled:?}"
    );

    let entity = a.entity(&va).unwrap();
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = std::rc::Rc::clone(&notified);
    let _sub = va.update(|_, cx| cx.observe(&entity, move |_, _| count.set(count.get() + 1)));
    settle([&mut va, &mut vb]);
    assert_eq!(
        (slice(&va), notified.get()),
        (settled, 0),
        "later frames reuse the rows"
    );
}

/// What the window looks like, in design pixels: composer height and length of the chat.
fn look(w: &WsWin, v: &mut VisualTestContext) -> [f32; 2] {
    let composer = height(v, "portal-composer");
    [composer, total(w, v)].map(scale::design)
}

#[gpui::test]
fn interface_size_scales_the_whole_window_and_keeps_the_place(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    // As with browser zoom, a scaled window lays out like a smaller or larger one at 100%.
    let expected = [90.0_f32, 175.0, 100.0].map(|percent| {
        let factor = percent / 100.0;
        let ws = long_transcript_workspace("t-1", 48);
        let size = (1200.0 / factor, 600.0 / factor);
        let (w, mut v) = open_ws(ws, ConnectionMode::Connected, size, cx);
        (0..4).for_each(|_| draw_frame(&mut v));
        let look = look(&w, &mut v);
        v.update(|window, _| window.remove_window());
        (percent, look)
    });
    let ((a, mut va), (b, mut vb)) = two_readers(cx);
    let start = reading(&a, &va);

    for (percent, expected) in expected {
        let call = [json!(percent)];
        va.update(|_, cx| assert!(text_prefs::on_call("zoom.setPercent", &call, cx)));
        va.run_until_parked();
        settle([&mut va, &mut vb]);
        for (w, v) in [(&a, &mut va), (&b, &mut vb)] {
            let now = look(w, v);
            assert!(
                (now[0] - expected[0]).abs() <= 2.0,
                "{percent}: {now:?} {expected:?}"
            );
            let all_proven = w
                .read_with(v, |ws, _| {
                    ws.transcript_follow
                        .window_metrics
                        .active()
                        .is_some_and(|m| m.proven_len() == ws.workspace.transcript.messages.len())
                })
                .unwrap();
            // Resize/zoom measures only visible rows + overscan (`O(visible)`), so off-screen rows
            // at a freshly visited scale stay estimated (`guess = true`) until scrolled into view;
            // cached scales (like returning to 100%) restore exact proven heights within 3%.
            let tol = if all_proven { 0.03 } else { 0.12 };
            assert!(
                (now[1] / expected[1] - 1.0).abs() < tol,
                "{percent} (all_proven={all_proven}): {now:?} {expected:?}"
            );
        }
        let place = a
            .read_with(&va, |ws, _| reading_anchor::capture(ws))
            .unwrap();
        let at = scroll_pos(&a, &va);
        let Some(Place::At(now)) = place else {
            panic!("{percent}: lost the place: {place:?} at {at:?}");
        };
        assert_eq!(now.message(), start.message(), "{percent} at {at:?}");
        let (max, offset) = scroll_pos(&b, &vb);
        assert_eq!(offset, -max, "{percent}: the other window stays at the end");
    }
    for bad in [json!(0), json!(-5), json!("big"), Value::Null] {
        va.update(|_, cx| text_prefs::on_call("zoom.setPercent", &[bad], cx));
        va.run_until_parked();
        assert_eq!(va.update(|_, cx| window_zoom::current_factor(cx)), 1.0);
    }
}

#[gpui::test]
fn saved_values_apply_before_the_first_paint(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let open = |cx: &mut TestAppContext| {
        let ws = long_transcript_workspace("t-1", 12);
        let (w, mut v) = open_ws(ws, ConnectionMode::Connected, (1200.0, 600.0), cx);
        draw_frame(&mut v);
        total(&w, &v)
    };
    let default = open(cx);
    let saved = |size: &str, side: &str| {
        let pairs = [(CHAT_TEXT_KEY, size), (DIRECTION_KEY, side)];
        let pairs = pairs.map(|(key, value)| (key.to_owned(), value.to_owned()));
        text_prefs::hydrate(&SharedUiPrefs::from(pairs));
    };
    saved("175", "rtl");
    assert_eq!(direction::chosen(), TextDirection::Rtl);
    assert!(open(cx) > default);
    saved("huge", "sideways");
    assert_eq!(direction::chosen(), TextDirection::Auto);
    assert_eq!(open(cx), default);
}

#[gpui::test]
fn a_font_that_is_not_installed_leaves_the_theme_faces(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let ((_, mut va), _) = two_readers(cx);
    va.update(|_, cx| text_prefs::apply_font("No Such Font 12345".to_owned(), cx));
    va.run_until_parked();
    assert_eq!(faces::chosen(), None);
    va.update(|_, cx| text_prefs::apply_font(String::new(), cx));
}

#[gpui::test]
fn a_font_saved_in_settings_is_followed_without_reading_the_config(cx: &mut TestAppContext) {
    install_test_guards();
    let _defaults = Defaults::set();
    let ((w, mut v), _) = two_readers(cx);
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    v.update(|_, cx| cx.set_global(ProtocolClientGlobal(Client::new(sent))));
    let mut save = |path: &str, profile: &str, font: &str, ok: bool| {
        let body = json!({ "config": { "desktop": { "font_family": font } } });
        let request = json!({ "path": path, "method": "PUT", "profile": profile, "body": body });
        let op = DeferredBridgeOp::Api {
            id: "1".into(),
            request,
        };
        let reply = PortalBridgeToWeb::ApiResponse {
            id: "1".into(),
            ok: true,
            body: Some(json!({ "ok": ok })),
            error: None,
        };
        w.update(&mut v, |ws, _, cx| {
            let font = text_prefs::font_in_save(ws, &op, cx);
            text_prefs::font_saved(font, &reply, cx);
        })
        .unwrap();
        v.update(|_, cx| {
            cx.global::<ProtocolClientGlobal>()
                .0
                .chat_font_family
                .clone()
        })
    };
    assert_eq!(save("/api/config", "", "Refused", false), None);
    assert_eq!(save("/api/config", "someone-else", "Theirs", true), None);
    assert_eq!(save("/api/env", "", "Not config", true), None);
    let path = "/api/config?preserve_language=true";
    assert_eq!(save(path, "", " Inter ", true).as_deref(), Some("Inter"));
    assert_eq!(save("/api/config", "", "", true).as_deref(), Some(""));
    assert!(
        requests.try_recv().is_err(),
        "nothing is asked of the gateway"
    );
}

#[gpui::test]
fn put_config_updates_all_gateway_settings_in_all_windows_without_refetch(cx: &mut TestAppContext) {
    use crate::config_save;

    install_test_guards();
    let _defaults = Defaults::set();
    let ((wa, mut va), (wb, mut vb)) = two_readers(cx);
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    va.update(|_, cx| cx.set_global(ProtocolClientGlobal(Client::new(sent))));

    let b_notified = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let bump = std::rc::Rc::clone(&b_notified);
    let _sub = va.update(|_, cx| {
        let entity = wb.entity(cx).unwrap();
        cx.observe(&entity, move |_, _| bump.set(bump.get() + 1))
    });

    let run = |wa: &WsWin, va: &mut VisualTestContext, request: Value, reply: PortalBridgeToWeb| {
        let op = DeferredBridgeOp::Api {
            id: "cfg".into(),
            request,
        };
        wa.update(va, |ws, _, cx| {
            let pending = config_save::in_save(ws, &op, cx);
            config_save::saved(pending, &reply, cx);
        })
        .unwrap();
        va.run_until_parked();
    };

    // Wrong profile, wrong path, and refused replies are ignored.
    run(
        &wa,
        &mut va,
        json!({ "path": "/api/config", "method": "PUT", "profile": "other", "body": { "config": { "terminal": { "font_family": "Bad" } } } }),
        PortalBridgeToWeb::ApiResponse {
            id: "cfg".into(),
            ok: true,
            body: Some(json!({ "ok": true })),
            error: None,
        },
    );
    run(
        &wa,
        &mut va,
        json!({ "path": "/api/config", "method": "PUT", "body": { "config": { "terminal": { "font_family": "Refused" } } } }),
        PortalBridgeToWeb::ApiResponse {
            id: "cfg".into(),
            ok: true,
            body: Some(json!({ "ok": false })),
            error: None,
        },
    );
    va.update(|_, cx| assert_eq!(cx.global::<ProtocolClientGlobal>().0.terminal_font, ""));
    b_notified.set(0);

    // Reply config overrides sent values and updates all 6 settings immediately.
    run(
        &wa,
        &mut va,
        json!({
            "path": "/api/config?preserve_language=true",
            "method": "PUT",
            "body": { "config": { "terminal": { "font_family": "Sent" }, "display": { "timestamps": false } } }
        }),
        PortalBridgeToWeb::ApiResponse {
            id: "cfg".into(),
            ok: true,
            body: Some(json!({
                "ok": true,
                "config": {
                    "terminal": { "font_family": "JetBrains Mono" },
                    "display": {
                        "timestamps": true,
                        "tool_progress": "off",
                        "show_reasoning": false,
                        "message_reactions": true,
                        "resume_last_session": false
                    }
                }
            })),
            error: None,
        },
    );
    settle([&mut va, &mut vb]);
    assert!(
        b_notified.get() > 0,
        "second open window must be refreshed immediately on PUT /api/config"
    );
    va.update(|_, cx| {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        assert_eq!(c.terminal_font, "JetBrains Mono");
        assert!(c.display_timestamps);
        assert!(!c.show_tool_activity);
        assert!(!c.show_reasoning);
        assert!(c.reactions.enabled);
        assert_eq!(c.resume_last_session, Some(false));
    });

    // When the gateway reply omits the config body, the accepted sent payload is used.
    run(
        &wa,
        &mut va,
        json!({ "path": "/api/config", "method": "PUT", "body": { "config": { "display": { "timestamps": false } } } }),
        PortalBridgeToWeb::ApiResponse {
            id: "cfg".into(),
            ok: true,
            body: Some(json!({ "ok": true })),
            error: None,
        },
    );
    settle([&mut va, &mut vb]);
    va.update(|_, cx| {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        assert!(!c.display_timestamps);
        assert_eq!(c.terminal_font, "JetBrains Mono");
    });
    assert!(
        requests.try_recv().is_err(),
        "PUT /api/config must not trigger a follow-up gateway request"
    );
}
