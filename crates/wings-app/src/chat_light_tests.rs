use super::*;
#[path = "chat_bound_keys_tests.rs"]
mod bound_keys;
fn connected(cx: &mut TestAppContext, label: &str) -> Rig {
    let first = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, label, vec![first], true);
    rig.main
        .update(cx, |root, _, cx| {
            root.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    cx.update_global::<Pcg, _>(|g, _| {
        while let Ok(cmd) = rig.wire.try_recv() {
            if let Command::Rpc {
                id, method, params, ..
            } = cmd
                && method == "session.resume"
            {
                let name = params["session_id"].as_str().unwrap();
                let result = json!({"stored_session_id":name,"session_id":format!("rt:{name}"),
                    "model":"test-model","messages":[{"role":"user","content":"Start"}]});
                g.0.event(Event::Result {
                    id,
                    result: Ok(result),
                });
            }
        }
    });
    sync(cx, rig.main);
    rig
}

#[gpui::test]
fn front_editor_owns_find_escape_and_the_return_from_settings(cx: &mut TestAppContext) {
    use gpui::{Focusable, Modifiers, MouseButton, VisualTestContext};
    use wings_shell::model::NavDestination;
    let rig = connected(cx, "split-focus");
    let [left, right] = rig
        .main
        .read_with(cx, |root, _| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            ["a", "b"].map(|s| host.chat(root.live.tab_view_ids[s]))
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(rig.main.into(), cx);
    let at = left.read_with(cx, |ws, _| ws.transcript_scroll.bounds().center());
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["a"]))
        })
        .unwrap();
    rig.main
        .update(cx, |ws, w, cx| {
            crate::keymap_run::run_menu(ws, "composer.focus", w, cx)
        })
        .unwrap();
    vcx.run_until_parked();
    vcx.update(|w, cx| assert!(left.read(cx).composer_input.focus_handle(cx).is_focused(w)));
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let find = Keystroke::parse_with_os("secondary-f", os).unwrap();
    cx.dispatch_keystroke(rig.main.into(), find);
    cx.run_until_parked();
    left.read_with(cx, |ws, _| assert!(ws.workspace.transcript.find.open));
    right.read_with(cx, |ws, _| assert!(!ws.workspace.transcript.find.open));
    rig.main
        .update(cx, |root, w, cx| {
            let ev = gpui::KeyDownEvent {
                keystroke: Keystroke::parse("escape").unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            root.handle_key_down(&ev, w, cx);
        })
        .unwrap();
    left.read_with(cx, |ws, _| assert!(ws.workspace.transcript.find.open));
    press(cx, rig.main, "escape");
    left.read_with(cx, |ws, _| assert!(!ws.workspace.transcript.find.open));
    act(cx, rig.main, Act::SelectTab("b".into()));
    vcx.run_until_parked();
    vcx.update(|w, cx| assert!(right.read(cx).composer_input.focus_handle(cx).is_focused(w)));
    for target in [NavDestination::Settings, NavDestination::Chats] {
        rig.main
            .update(cx, |ws, w, cx| {
                ws.navigate_to(target, std::time::Instant::now(), w, cx)
            })
            .unwrap();
        vcx.run_until_parked();
    }
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["b"]))
        })
        .unwrap();
    vcx.update(|w, cx| assert!(right.read(cx).composer_input.focus_handle(cx).is_focused(w)));
}

#[gpui::test]
fn a_retained_command_needs_the_same_connection_epoch(cx: &mut TestAppContext) {
    use wings_transcript::model::TranscriptAction;
    let rig = launch(
        cx,
        "split-redial",
        vec![divided(saved(&["a", "b"], 1, &[]), Edge::Right)],
        true,
    );
    rig.main
        .update(cx, |root, _, cx| {
            root.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    let chat = rig
        .main
        .read_with(cx, |root, _| {
            root.live
                .splits
                .as_ref()
                .unwrap()
                .host
                .as_ref()
                .unwrap()
                .chat(root.live.tab_view_ids["b"])
        })
        .unwrap();
    chat.update(cx, |ws, cx| {
        assert!(ws.chat_current(cx));
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(!g.0.sidebar_epoch.is_nil());
            g.0.sidebar_epoch = Default::default();
        });
        ws.handle_transcript_action(TranscriptAction::CopyCode("late".into()), cx);
        assert!(ws.shell.toasts.is_empty());
    });
}

#[gpui::test]
fn an_effort_click_and_clipboard_toast_stay_with_their_owner(cx: &mut TestAppContext) {
    use wings_composer::model::{ComposerAction, EffortLevel};
    use wings_transcript::model::TranscriptAction;
    let mut rig = connected(cx, "split-commands");
    let chat = rig
        .main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.chat.id, "rt:b");
            assert!(c.effort_options(&c.tabs[0]).is_some());
            host.chat(c.tabs[0].view_id)
        })
        .unwrap();
    chat.update(cx, |ws, cx| {
        ws.handle_composer_action(ComposerAction::SelectEffort(EffortLevel::High), cx);
        ws.handle_transcript_action(TranscriptAction::CopyCode("clip".into()), cx);
    });
    cx.run_until_parked();
    let mut actions = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.mutate"
        {
            actions.push((params["session_id"].clone(), params["operation"].clone()));
        }
    }
    assert_eq!(actions, [(json!("rt:a"), json!("reasoning"))]);
    rig.main
        .read_with(cx, |root, cx| {
            assert_eq!(cx.global::<Pcg>().0.chat.id, "rt:b");
            assert!(root.shell.toasts.iter().any(|t| t.title == "Copied code"));
            assert!(chat.read(cx).shell.toasts.is_empty());
        })
        .unwrap();
}

#[gpui::test]
fn chats_share_the_window_but_not_the_editor(cx: &mut TestAppContext) {
    let first = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let rig = launch(cx, "pane-shell", vec![first], true);
    rig.main
        .update(cx, |ws, _, cx| {
            ws.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    rig.main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let [left, right] = ["a", "b"].map(|key| host.chat(root.live.tab_view_ids[key]));
            assert_ne!(
                left.read(cx).composer_input.entity_id(),
                right.read(cx).composer_input.entity_id()
            );
            for pane in [left, right] {
                let chat = pane.read(cx);
                assert!(std::sync::Arc::ptr_eq(
                    &chat.secondary.upstream_arc(),
                    &root.secondary.upstream_arc()
                ));
                assert_eq!(
                    chat.gateway_input.entity_id(),
                    root.gateway_input.entity_id()
                );
                assert_eq!(chat.token_input.entity_id(), root.token_input.entity_id());
                assert_eq!(chat.rename_input.entity_id(), root.rename_input.entity_id());
                assert_eq!(
                    chat.first_run.url_input.entity_id(),
                    root.first_run.url_input.entity_id()
                );
                assert_eq!(
                    chat.group_chats.search_input.entity_id(),
                    root.group_chats.search_input.entity_id()
                );
                assert_eq!(
                    chat.browser_pane.url_input.entity_id(),
                    root.browser_pane.url_input.entity_id()
                );
                assert!(chat.shell.tabs.is_empty());
            }
        })
        .unwrap();
}

#[gpui::test]
fn keyboard_answers_the_question_on_the_focused_editor_only(cx: &mut TestAppContext) {
    let mut rig = connected(cx, "split-approval-key");
    rig.main.update(cx, |ws,w,cx| {
        for id in ["rt:a", "rt:b"] {
            let c = &mut cx.global_mut::<Pcg>().0;
            let generation = c.tabs.iter().find(|t|t.chat.id==id).unwrap().chat.generation;
            c.event(Event::Notification { method:"event".into(), params:json!({"type":"approval.request","session_id":id,"payload":{"prompt_id":"ask","kind":"approval","command":"check","choices":["once"],"execution_generation":generation}}) });
        }
        crate::live_client::live_pump::apply_drained(ws,true,None,false,false,w,cx);
    }).unwrap();
    sync(cx, rig.main);
    act(cx, rig.main, Act::SelectTab("a".into()));
    cx.run_until_parked();
    rig.main
        .read_with(cx, |root, cx| {
            let chat = root.front_pane(cx).unwrap();
            assert!(crate::approval_glue::is_asking(chat.read(cx)));
        })
        .unwrap();
    press(cx, rig.main, "enter");
    let mut sent = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "approval.respond"
        {
            sent.push(params["session_id"].clone());
        }
    }
    assert_eq!(sent, ["rt:a"]);
}

#[gpui::test]
fn only_the_current_chat_reflects_the_window_microphone(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-voice");
    let [left, right] = rig
        .main
        .read_with(cx, |root, _| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            ["a", "b"].map(|key| host.chat(root.live.tab_view_ids[key]))
        })
        .unwrap();
    rig.main
        .update(cx, |root, _, cx| {
            crate::voice_ctrl::begin_test_dictation(root, cx);
            cx.notify();
        })
        .unwrap();
    cx.run_until_parked();
    right.read_with(cx, |ws, _| assert!(ws.workspace.composer.voice_active));
    left.read_with(cx, |ws, _| assert!(!ws.workspace.composer.voice_active));
    act(cx, rig.main, Act::SelectTab("a".into()));
    cx.run_until_parked();
    right.read_with(cx, |ws, _| assert!(!ws.workspace.composer.voice_active));
    rig.main
        .read_with(cx, |root, _| assert!(!root.voice.is_busy()))
        .unwrap();
}

#[gpui::test]
fn a_tab_change_cannot_flush_an_outdated_window_draft(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let rig = connected(cx, "split-draft-switch");
    rig.main
        .update(cx, |root, w, cx| {
            let chat = root.front_pane(cx).unwrap();
            chat.read(cx).composer_input.clone().update(cx, |inp, cx| {
                inp.replace_text_in_range(None, "still mine", w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    act(cx, rig.main, Act::SelectTab("a".into()));
    cx.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| {
        assert_eq!(
            g.0.tabs.iter().find(|t| t.chat.id == "rt:b").unwrap().draft,
            "still mine"
        )
    });
}

#[gpui::test]
fn a_chip_opens_on_the_window_not_the_pane(cx: &mut TestAppContext) {
    use wings_composer::ComposerInputEvent;
    let rig = connected(cx, "split-chips");
    let input = rig
        .main
        .read_with(cx, |ws, cx| {
            ws.front_pane(cx).unwrap().read(cx).composer_input.clone()
        })
        .unwrap();
    let url = "https://example.org/notes";
    input.update(cx, |_, cx| {
        cx.emit(ComposerInputEvent::OpenLink(url.into(), false))
    });
    rig.main
        .read_with(cx, |ws, cx| {
            assert_eq!(ws.browser_pane.active_url(), url);
            let chat = ws.front_pane(cx).unwrap();
            assert!(!chat.read(cx).browser_pane.has_pending_open());
        })
        .unwrap();
    input.update(cx, |_, cx| {
        cx.emit(ComposerInputEvent::OpenSession("default/a".into()))
    });
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["a"]))
        })
        .unwrap();
}
#[gpui::test]
fn opening_a_chip_to_a_new_chat_mounts_its_editor(cx: &mut TestAppContext) {
    use wings_composer::ComposerInputEvent;
    let rig = connected(cx, "split-new-chip");
    let input = rig
        .main
        .read_with(cx, |ws, cx| {
            ws.front_pane(cx).unwrap().read(cx).composer_input.clone()
        })
        .unwrap();
    input.update(cx, |_, cx| {
        cx.emit(ComposerInputEvent::OpenSession("default/c".into()))
    });
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["c"]));
            assert!(ws.front_pane(cx).is_some(), "missing editor for new chat");
        })
        .unwrap();
}

#[gpui::test]
fn a_held_access_row_never_targets_a_new_front_or_socket(cx: &mut TestAppContext) {
    use wings_shell::chip_menu::ChipMenuKind;
    let mut rig = connected(cx, "split-access");
    let win = rig.main;
    let open = |cx: &mut TestAppContext| {
        act(
            cx,
            win,
            Act::OpenChipMenu(ChipMenuKind::Approval, (100., 600.)),
        );
        win.read_with(cx, |root, _| {
            root.shell.open_chip_menu().unwrap().rows[1].id.clone()
        })
        .unwrap()
    };
    let configs = |rig: &mut Rig| {
        std::iter::from_fn(|| rig.wire.try_recv().ok())
            .filter_map(|cmd| match cmd {
                Command::Rpc { method, params, .. }
                    if method == "config.set" && params["key"] == "approvals.mode" =>
                {
                    Some(params)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let held = open(cx);
    act(cx, win, Act::SelectTab("a".into()));
    let _ = open(cx);
    act(cx, win, Act::PickChipMenu(held));
    assert_eq!(
        configs(&mut rig),
        Vec::<serde_json::Value>::new(),
        "stale row changed front"
    );
    let old = open(cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.sidebar_epoch = Default::default());
    act(cx, win, Act::PickChipMenu(old));
    assert!(
        configs(&mut rig).is_empty(),
        "stale row changed reconnected agent"
    );
    sync(cx, win);
    let current = open(cx);
    act(cx, win, Act::PickChipMenu(current));
    let changes = configs(&mut rig);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["value"], "smart");
}

#[gpui::test]
fn attach_dialog_is_owned_by_window_and_inserts_in_the_origin_editor(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    use wings_composer::{
        attach_menu::{AttachAction, ComposerModal},
        model::ComposerAction,
    };
    let rig = connected(cx, "split-dialog");
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let [left, right] = rig
        .main
        .read_with(cx, |root, _| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            ["a", "b"].map(|key| host.chat(root.live.tab_view_ids[key]))
        })
        .unwrap();
    let open = |v: &mut VisualTestContext, action| {
        v.update(|w, cx| {
            right.update(cx, |chat, cx| {
                chat.handle_composer_action_in(ComposerAction::Attach(action), w, cx)
            })
        });
        v.run_until_parked();
        assert!(
            v.debug_bounds("composer-dialog").is_some(),
            "missing window dialog"
        );
    };
    open(&mut v, AttachAction::OpenSnippets);
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.workspace.composer.menu_ui.modal, ComposerModal::Snippets)
        })
        .unwrap();
    let at = v.debug_bounds("composer-snippet-0").unwrap().center();
    let none = Modifiers::none();
    v.simulate_mouse_move(at, None, none);
    v.simulate_mouse_down(at, MouseButton::Left, none);
    v.simulate_mouse_up(at, MouseButton::Left, none);
    v.run_until_parked();
    right.read_with(cx, |ws, cx| {
        assert!(!ws.composer_input.read(cx).text().is_empty())
    });
    left.read_with(cx, |ws, cx| {
        assert!(ws.composer_input.read(cx).text().is_empty())
    });
    open(&mut v, AttachAction::OpenUrl);
    press(cx, rig.main, "escape");
    assert!(v.debug_bounds("composer-dialog").is_none());
}

#[gpui::test]
fn notification_source_is_the_front_chat_even_when_a_peer_last_selected(cx: &mut TestAppContext) {
    use crate::live_bridge::native_notify;
    let rig = connected(cx, "split-front-source");
    let other = rig
        .main
        .read_with(cx, |ws, _| ws.live.tab_view_ids["a"])
        .unwrap();
    cx.update_global::<Pcg, _>(|g, _| {
        let i = g.0.index_of(other).unwrap();
        g.0.select(i);
    });
    rig.main
        .read_with(cx, |ws, cx| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["b"]));
            assert_eq!(native_notify::active_sid(ws, cx).as_deref(), Some("rt:b"));
            assert_eq!(cx.global::<Pcg>().0.chat.id, "rt:a");
        })
        .unwrap();
}

#[gpui::test]
fn the_front_chat_asks_before_restoring_an_earlier_prompt(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-restore");
    let mut v = gpui::VisualTestContext::from_window(rig.main.into(), cx);
    let chat = rig
        .main
        .read_with(cx, |root, cx| root.front_pane(cx).unwrap())
        .unwrap();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(
                wings_transcript::model::TranscriptAction::RestorePrompt(id),
                w,
                cx,
            );
        });
    });
    v.run_until_parked();
    assert!(
        v.debug_bounds("confirm-dialog").is_some(),
        "missing restore confirmation"
    );
    press(cx, rig.main, "escape");
    assert!(v.debug_bounds("confirm-dialog").is_none());
}

#[gpui::test]
fn review_from_a_pane_opens_the_window_panel_not_a_hidden_copy(cx: &mut TestAppContext) {
    use wings_composer::model::{ComposerAction, StatusAction};
    let rig = connected(cx, "split-review");
    let chat = rig
        .main
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    let mut v = gpui::VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.handle_composer_action_in(ComposerAction::Status(StatusAction::OpenReview), w, cx)
        })
    });
    v.run_until_parked();
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(
                ws.browser_pane.tools.front(),
                Some(crate::right_panel::Tool::Review)
            )
        })
        .unwrap();
    chat.read_with(cx, |ws, _| assert_eq!(ws.browser_pane.tools.front(), None));
}

#[gpui::test]
fn stacking_a_tab_and_switching_back_preserves_its_reading_place(cx: &mut TestAppContext) {
    use gpui::{VisualTestContext, point, px};
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-reading", vec![window], true);
    let win = rig.main;
    cx.update_global::<Pcg,_>(|g,_|{
        while let Ok(cmd)=rig.wire.try_recv(){
            if let Command::Rpc{id,method,params,..}=cmd && method=="session.resume"{
                let key=params["session_id"].as_str().unwrap();
                let rows=(0..80).map(|i|json!({"role":if i%2==0{"user"}else{"assistant"},"content":format!("Message {i} in {key}. This is a paragraph for testing scroll position.")})).collect::<Vec<_>>();
                g.0.event(Event::Result{id,result:Ok(json!({"session_id":format!("rt:{key}"),"stored_session_id":key,"messages":rows}))});
            }
        }
    });
    sync(cx, win);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let settle = |v: &mut VisualTestContext| {
        for _ in 0..5 {
            v.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
            });
            v.run_until_parked();
        }
    };
    settle(&mut v);
    let get = |cx: &TestAppContext| {
        win.read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
            .unwrap()
    };
    let b = get(cx);
    b.update(cx, |ws, cx| {
        let max = ws.transcript_scroll.max_offset().y;
        assert!(max > px(1200.), "{max:?}");
        ws.transcript_scroll
            .set_offset(point(px(0.), -max + px(800.)));
        cx.notify();
    });
    settle(&mut v);
    let y = b.read_with(cx, |ws, _| {
        let scroll = &ws.transcript_scroll;
        let y = scroll.offset().y;
        assert!(y + scroll.max_offset().y > px(500.));
        y
    });
    drop(b);
    act(cx, win, Act::SelectTab("c".into()));
    settle(&mut v);
    act(cx, win, Act::SelectTab("b".into()));
    settle(&mut v);
    let restored = get(cx).read_with(cx, |ws, _| ws.transcript_scroll.offset().y);
    assert!(
        (f32::from(restored) - f32::from(y)).abs() < 2.,
        "position {y:?} became {restored:?}"
    );
}

fn page_result(cx: &mut TestAppContext, win: WindowHandle<Ws>, profile: &str, session: &str) {
    use crate::globals::WebViewHostGlobal;
    use wings_shell::model::NavDestination;
    use wings_webview::{
        BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig,
        bridge::PORTAL_BRIDGE_HANDLER,
    };
    win.update(cx,|ws,w,cx|{
        let id=w.window_handle().window_id();
        ws.secondary.window_id=Some(id);
        ws.workspace.connection_id="local".into();
        let host=&mut cx.global_mut::<WebViewHostGlobal>().slot_for_window_mut(id).host;
        let browser=BrowserHost::recording(Default::default(), Default::default(),None);
        let web=RecordingWebView::new(&WebViewConfig::default(),browser);
        host.ensure_surface_with(SecondarySurface::Inbox,||Ok((Box::new(web),None))).unwrap();
        host.mark_ready();
        ws.shell.select_nav(NavDestination::Inbox);
        let msg=json!({"type":"guest.navigateToChatSession","payload":{"sessionId":session,"profile":profile,"connectionId":"local","inboxRead":"click"}});
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER,&msg.to_string(),w,cx).unwrap();
        cx.global_mut::<WebViewHostGlobal>().slot_for_window_mut(id).host=wings_webview::WebViewHost::new();
        assert_eq!(ws.shell.active_nav,NavDestination::Chats);
    }).unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn inbox_reveals_an_open_chat_or_spends_main_not_the_selected_tile(cx: &mut TestAppContext) {
    let rig = connected(cx, "split-inbox");
    let [a, b] = rig
        .main
        .read_with(cx, |root, _| ["a", "b"].map(|n| root.live.tab_view_ids[n]))
        .unwrap();
    page_result(cx, rig.main, "default", "a");
    rig.main
        .read_with(cx, |ws, _| assert_eq!(ws.front_chat(), Some(a)))
        .unwrap();
    page_result(cx, rig.main, "default", "b");
    rig.main
        .read_with(cx, |ws, _| assert_eq!(ws.front_chat(), Some(b)))
        .unwrap();
    page_result(cx, rig.main, "default", "run");
    rig.main
        .read_with(cx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            let view = c
                .tabs
                .iter()
                .find(|t| t.owns_session("run"))
                .unwrap()
                .view_id;
            assert!(
                c.index_of(b).is_some(),
                "the result replaced the selected tile"
            );
            let tree = &ws.live.splits.as_ref().expect("split survived").tree;
            assert_eq!(tree.on_screen(), [view.to_string(), b.to_string()]);
            assert_eq!(ws.front_chat(), Some(view));
            assert!(ws.front_pane(cx).is_some());
        })
        .unwrap();
}

#[gpui::test]
fn sidebar_spends_the_focused_tile_without_collapsing_its_group(cx: &mut TestAppContext) {
    use wings_sidebar::model::SidebarAction;
    let rig = connected(cx, "split-spend");
    let (a, b, pane) = rig
        .main
        .read_with(cx, |ws, _| {
            let tree = &ws.live.splits.as_ref().unwrap().tree;
            (
                ws.live.tab_view_ids["a"],
                ws.live.tab_view_ids["b"],
                tree.focused_pane(),
            )
        })
        .unwrap();
    rig.main
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(SidebarAction::SelectSession("run".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            let new = c
                .tabs
                .iter()
                .find(|t| t.owns_session("run"))
                .expect("opened run")
                .view_id;
            assert!(c.index_of(b).is_none());
            let tree = &ws.live.splits.as_ref().expect("kept both groups").tree;
            assert_eq!(tree.focused_pane(), pane);
            assert_eq!(tree.on_screen(), [a.to_string(), new.to_string()]);
            assert_eq!(ws.front_chat(), Some(new));
            assert!(ws.front_pane(cx).is_some());
        })
        .unwrap();
}

#[gpui::test]
fn sidebar_keeps_a_draft_and_leaves_the_other_tile_alone(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    use wings_sidebar::model::SidebarAction;
    let rig = connected(cx, "split-spend-draft");
    let [a, b] = rig
        .main
        .read_with(cx, |ws, _| ["a", "b"].map(|n| ws.live.tab_view_ids[n]))
        .unwrap();
    rig.main
        .update(cx, |ws, w, cx| {
            ws.front_pane(cx)
                .unwrap()
                .read(cx)
                .composer_input
                .clone()
                .update(cx, |i, cx| i.replace_text_in_range(None, "keep me", w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_global::<Pcg, _>(|g, _| g.0.select(g.0.index_of(a).unwrap()));
    rig.main
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(SidebarAction::SelectSession("next".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[c.index_of(b).unwrap()].draft, "keep me");
            let new = c
                .tabs
                .iter()
                .find(|t| t.owns_session("next"))
                .unwrap()
                .view_id;
            let tree = &ws.live.splits.as_ref().unwrap().tree;
            assert_eq!(tree.on_screen(), [a.to_string(), new.to_string()]);
            assert_eq!(tree.pane_of(&b.to_string()), tree.pane_of(&new.to_string()));
            assert_eq!(ws.front_chat(), Some(new));
        })
        .unwrap();
}

#[gpui::test]
fn speech_arriving_during_composition_preserves_the_marked_text_and_does_not_send(
    cx: &mut TestAppContext,
) {
    use gpui::{EntityInputHandler, Focusable};
    let mut rig = connected(cx, "split-dictate");
    let input = rig
        .main
        .update(cx, |root, w, cx| {
            let input = root.front_pane(cx).unwrap().read(cx).composer_input.clone();
            w.focus(&input.focus_handle(cx), cx);
            input.update(cx, |i, cx| i.replace_text_in_range(None, "existing", w, cx));
            crate::voice_ctrl::begin_test_dictation(root, cx);
            input
        })
        .unwrap();
    cx.run_until_parked();
    rig.main
        .update(cx, |_, w, cx| {
            input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "に", None, w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    rig.main
        .update(cx, |root, _, cx| {
            assert_eq!(input.read(cx).text(), "existingに");
            crate::voice_ctrl::finish_test_dictation(root, "words", cx);
        })
        .unwrap();
    cx.run_until_parked();
    input.read_with(cx, |i, _| {
        assert_eq!(i.text(), "existingに words");
        assert!(i.marked_range().is_some());
    });
    while let Ok(cmd) = rig.wire.try_recv() {
        assert!(!matches!(cmd,Command::Rpc{method,..} if method=="prompt.submit"));
    }
}

#[path = "chat_edit_menu_tests.rs"]
mod edit_menu;

#[path = "chat_card_menu_tests.rs"]
mod card_menu;
