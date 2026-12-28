use std::path::PathBuf;

use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, px, size};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{Client, Phase, Question};

use super::ledger::{CATALOG, LIFETIME_KEY};
use super::view::side_with_room;
use super::*;
use crate::globals::register_globals;
use crate::prefs::{load_shared_ui_prefs_from, update_shared_ui_prefs_to};
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new(tag: &str, cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let dir = std::env::temp_dir().join(format!("wings-tips-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("wings-prefs.json");
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-1".into();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.live.secret_prompts.tips.file = Some(file);
            ws.project_client_now(cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.simulate_resize(size(px(1400.0), px(900.0)));
        let mut rig = Self { win, vcx, dir };
        rig.draw();
        rig.win
            .update(&mut rig.vcx, |_, window, _| window.activate_window())
            .unwrap();
        rig.draw();
        rig
    }

    fn draw(&mut self) {
        for _ in 0..2 {
            let _ = self.vcx.refresh();
            self.vcx.run_until_parked();
        }
    }

    fn offer(&mut self) -> Option<String> {
        self.win
            .update(&mut self.vcx, |ws, window, cx| {
                let _ = offer(ws, window, cx);
            })
            .unwrap();
        self.draw();
        self.shown()
    }

    fn shown(&mut self) -> Option<String> {
        let read = |ws: &mut Ws, _: &mut Window, _: &mut Context<Ws>| {
            ui(ws).shown.as_ref().map(|shown| shown.id.clone())
        };
        self.win.update(&mut self.vcx, read).unwrap()
    }

    fn agent(&mut self, payload: Value) {
        self.win
            .update(&mut self.vcx, |ws, _, cx| from_agent(ws, &payload, cx))
            .unwrap();
        self.draw();
    }

    fn set(&self, key: &str, value: Option<&str>) {
        let change = [(key.to_owned(), value.map(str::to_owned))].into();
        update_shared_ui_prefs_to(&self.dir.join("wings-prefs.json"), &change).unwrap();
    }

    fn saved(&self, key: &str) -> Option<String> {
        load_shared_ui_prefs_from(&self.dir.join("wings-prefs.json"))
            .get(key)
            .cloned()
    }

    fn sees(&mut self, selector: &'static str) -> bool {
        self.vcx.debug_bounds(selector).is_some()
    }
}

const COMPOSER: &str = "[data-tour=\"composer\"]";

#[gpui::test]
fn the_app_shows_each_of_its_tips_once_and_hours_apart(cx: &mut TestAppContext) {
    let mut rig = Rig::new("lap", cx);
    let mut seen = Vec::new();
    while let Some(id) = rig.offer() {
        assert!(rig.sees("tip-bubble") && rig.sees("tip-target"));
        seen.push(id);
        assert!(seen.len() <= CATALOG.len());
        // The next one waits for hours, however quiet the app is.
        rig.win
            .update(&mut rig.vcx, |ws, _, cx| close(ws, cx))
            .unwrap();
        assert_eq!(rig.offer(), None);
        rig.set(ledger::NEXT_KEY, None);
    }
    // Desktop's order, without the parts that are not on screen.
    let order: Vec<_> = CATALOG.iter().map(|tip| tip.id).collect();
    let places: Vec<_> = seen
        .iter()
        .map(|id| order.iter().position(|known| known == id).unwrap())
        .collect();
    assert!(places.is_sorted(), "{seen:?}");
    assert!(seen.contains(&"composer-mentions".to_owned()));
    assert!(!seen.contains(&"profiles".to_owned()));
}

#[gpui::test]
fn a_tip_waits_while_the_user_types_or_the_agent_works(cx: &mut TestAppContext) {
    let mut rig = Rig::new("quiet", cx);
    rig.win
        .update(&mut rig.vcx, |ws, window, cx| {
            let focus = gpui::Focusable::focus_handle(ws.composer_input.read(cx), cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    rig.draw();
    rig.vcx.simulate_keystrokes("a");
    assert_eq!(rig.offer(), None);
    let work = |on: bool| {
        move |ws: &mut Ws, _: &mut Window, _: &mut Context<Ws>| {
            ui(ws).typed = None;
            ws.workspace.composer.busy = on;
        }
    };
    rig.win.update(&mut rig.vcx, work(true)).unwrap();
    assert_eq!(rig.offer(), None);
    rig.win.update(&mut rig.vcx, work(false)).unwrap();
    assert!(rig.offer().is_some());
}

#[gpui::test]
fn an_agent_points_and_the_close_button_is_for_good(cx: &mut TestAppContext) {
    let mut rig = Rig::new("agent", cx);
    let tip = json!({ "selector": COMPOSER, "text": "Type here", "side": "top" });
    rig.agent(tip.clone());
    assert!(rig.sees("tip-bubble"));
    let bubble = rig.vcx.debug_bounds("tip-bubble").unwrap();
    let target = rig.vcx.debug_bounds("tip-target").unwrap();
    assert!(bubble.bottom() <= target.top(), "it sits above");
    let close = rig.vcx.debug_bounds("tip-close").unwrap().center();
    rig.vcx.simulate_click(close, Modifiers::none());
    rig.draw();
    assert!(!rig.sees("tip-bubble"));
    rig.agent(tip);
    assert_eq!(rig.shown(), None);
    // Something that is not a part of the window is nothing to point at.
    rig.agent(json!({ "selector": "#root", "text": "Look" }));
    assert_eq!(rig.shown(), None);
}

#[gpui::test]
fn an_approval_hides_the_bubble_and_the_switch_ends_it(cx: &mut TestAppContext) {
    let mut rig = Rig::new("cover", cx);
    rig.agent(json!({ "selector": COMPOSER, "text": "Type here" }));
    let ask = |on: bool| {
        move |_: &mut Ws, _: &mut Window, cx: &mut Context<Ws>| {
            let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
            tab.chat.questions.clear();
            if on {
                tab.chat.questions.push_back(Question {
                    id: json!("ask"),
                    generation: None,
                    approval: true,
                    data: json!({ "command": "rm -r build", "choices": ["once", "deny"] }),
                    answer: String::new(),
                    answers: Value::Null,
                    waiting: false,
                });
            }
            cx.notify();
        }
    };
    rig.win.update(&mut rig.vcx, ask(true)).unwrap();
    rig.draw();
    assert!(!rig.sees("tip-bubble"));
    // Once it is answered the tip is still there to read.
    rig.win.update(&mut rig.vcx, ask(false)).unwrap();
    rig.draw();
    assert!(rig.sees("tip-bubble"));

    let off = Map::from_iter([(ledger::ENABLED_KEY.to_owned(), json!("false"))]);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| apply_live(ws, &off, cx))
        .unwrap();
    rig.set(ledger::ENABLED_KEY, Some("false"));
    rig.draw();
    assert!(!rig.sees("tip-bubble"));
    rig.agent(json!({ "selector": COMPOSER, "text": "Another" }));
    assert_eq!((rig.shown(), rig.offer()), (None, None));
}

#[gpui::test]
fn a_bubble_leaves_by_itself(cx: &mut TestAppContext) {
    let mut rig = Rig::new("linger", cx);
    rig.agent(json!({ "selector": COMPOSER, "text": "Type here" }));
    rig.vcx.executor().advance_clock(LINGER);
    rig.draw();
    assert_eq!(rig.shown(), None);
}

#[gpui::test]
fn tips_and_tours_end_after_a_month_and_stay_when_asked_for(cx: &mut TestAppContext) {
    let mut rig = Rig::new("month", cx);
    let day = 24 * 60 * 60_000;
    let since = |days: u64| json!({ "startedAt": now_ms() - days * day }).to_string();
    rig.set(LIFETIME_KEY, Some(&since(31)));
    assert_eq!(rig.offer(), None);
    assert_eq!(rig.saved(ledger::ENABLED_KEY).as_deref(), Some("false"));
    assert_eq!(
        rig.saved("hermes.desktop.tours.v1").as_deref(),
        Some("false")
    );
    rig.set(ledger::ENABLED_KEY, Some("true"));
    assert!(rig.offer().is_some());
}

#[test]
fn a_bubble_turns_to_the_side_with_room() {
    let part = |x, y, w, h| Area { x, y, w, h };
    let view = (1000.0, 700.0);
    let wide = part(0.0, 600.0, 1000.0, 60.0);
    assert_eq!(side_with_room("top", wide, view), "top");
    assert_eq!(side_with_room("bottom", wide, view), "top");
    let rail = part(0.0, 0.0, 260.0, 700.0);
    assert_eq!(side_with_room("left", rail, view), "right");
}

#[gpui::test]
fn tip_help_suggestions_and_voice_menu_never_cover_or_steal_keys_from_cards(
    cx: &mut TestAppContext,
) {
    use gpui::{BorrowAppContext, Focusable, Keystroke};
    use wings_composer::model::{CompletionItem, CompletionKind, ComposerMenu};
    use wings_platform::services::{DeviceAsk, DeviceView};
    use wings_protocol::api::Event;

    let (win, mut vcx, _rx) = crate::secret_prompt_modal::tests::open(cx);
    crate::secret_prompt_modal::tests::show(win, &mut vcx, 0);
    let draw = |vcx: &mut VisualTestContext| {
        for _ in 0..2 {
            let _ = vcx.refresh();
            vcx.run_until_parked();
        }
    };
    let arm_overlays = |vcx: &mut VisualTestContext, text: &str| {
        win.update(vcx, |ws, _, cx| {
            let f =
                std::env::temp_dir().join(format!("wings-tips-cards-{}.json", std::process::id()));
            ws.live.secret_prompts.tips.file = Some(f);
            from_agent(
                ws,
                &json!({ "selector": COMPOSER, "text": "Try a tip" }),
                cx,
            );
            ws.workspace.composer.open_menu = ComposerMenu::Voice;
            ws.workspace.composer.text = text.to_owned();
            ws.sync_composer_input(cx);
            ws.workspace.composer.completion_items = vec![CompletionItem {
                trigger: '/',
                insert: "/help".into(),
                label: "/help".into(),
                description: None,
                kind: CompletionKind::Command,
            }];
            ws.workspace.composer.completion_open = text.starts_with('/');
            ws.workspace.composer.prompt_suggestion = Some("next".into());
            cx.notify();
        })
        .unwrap();
        draw(vcx);
    };
    let assert_none_drawn = |vcx: &mut VisualTestContext, label: &str| {
        for sel in [
            "tip-bubble",
            "composer-help-hint",
            "composer-completion-popover",
            "composer-voice-menu",
        ] {
            assert!(vcx.debug_bounds(sel).is_none(), "{label}: {sel} was drawn");
        }
    };

    // 1. Device permission card.
    vcx.update(|_, cx| {
        crate::device_consent::show(
            DeviceView {
                asks: vec![DeviceAsk {
                    key: 7,
                    slot: 0,
                    machine: "https://gateway.invalid".into(),
                    profile: Some("work".into()),
                    session: "s1".into(),
                    summary: "synthetic".into(),
                }],
                machine: Some("https://gateway.invalid".into()),
                ..Default::default()
            },
            cx,
        );
    });
    for text in ["?", "/h"] {
        arm_overlays(&mut vcx, text);
        assert!(vcx.debug_bounds("device-consent-card").is_some());
        assert_none_drawn(&mut vcx, "device permission");
    }
    vcx.update(|_, cx| crate::device_consent::show(DeviceView::default(), cx));
    draw(&mut vcx);

    // 2. Approval card (and Escape still denies when the voice menu had been opened).
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let tab = &mut g.0.tabs[0];
            tab.chat.ask(
                json!("ask-1"),
                Some(tab.chat.generation),
                true,
                json!({ "command": "ls", "description": "risky", "choices": ["once", "deny"] }),
            );
        });
        ws.live.last_timeline_rev = None;
        ws.project_client_now(cx);
    })
    .unwrap();
    for text in ["?", "/h"] {
        arm_overlays(&mut vcx, text);
        assert_none_drawn(&mut vcx, "approval");
    }
    arm_overlays(&mut vcx, "");
    assert_none_drawn(&mut vcx, "approval-empty");
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        let h = ws.composer_input.focus_handle(cx);
        w.focus(&h, cx);
    })
    .unwrap();
    draw(&mut vcx);
    vcx.dispatch_keystroke(win.into(), Keystroke::parse("escape").unwrap());
    draw(&mut vcx);
    let waiting = vcx.update(|_, cx| {
        cx.global::<Pcg>().0.tabs[0]
            .chat
            .questions
            .front()
            .is_some_and(|q| q.waiting)
    });
    assert!(waiting, "approval card should receive Escape");
    vcx.update(|_, cx| cx.global_mut::<Pcg>().0.tabs[0].chat.questions.clear());
    win.update(&mut vcx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    draw(&mut vcx);

    // 3. Password card (and typing/Escape stay in the password card).
    vcx.update(|w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Request {
                id: json!("pw-1"),
                method: "sudo".into(),
                params: json!({"session_id": "s1", "command": "apt update"}),
            });
        });
        w.refresh();
    });
    for text in ["?", "/h"] {
        arm_overlays(&mut vcx, text);
        assert!(
            win.read_with(&vcx, |ws, _| crate::secret_prompt_modal::shown(ws)
                .is_some())
                .unwrap()
        );
        assert_none_drawn(&mut vcx, "password");
    }
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    let still_open = win
        .read_with(&vcx, |ws, _| {
            crate::secret_prompt_modal::shown(ws).is_some()
        })
        .unwrap();
    assert!(!still_open, "password card should receive Escape");
    let _ = std::fs::remove_file(
        std::env::temp_dir().join(format!("wings-tips-cards-{}.json", std::process::id())),
    );
}
