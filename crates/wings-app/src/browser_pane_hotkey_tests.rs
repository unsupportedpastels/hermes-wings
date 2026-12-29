//! Deterministic tests for external-link modifier clicks and `Cmd/Ctrl+Shift+O`.

use std::cell::RefCell;

use gpui::{Keystroke, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use wings_composer::model::ComposerMenu;
use wings_overview::model::OverviewAction;
use wings_protocol::chat_items::{ArtifactKind, ChatItem};
use wings_shell::model::NavDestination;
use wings_transcript::model::TranscriptAction;
use wings_webview::embed::UpstreamError;
use wings_webview::guards::real_web_view_denied;

use super::menu::open_external_tooltip;
use super::{BrowserPaneError, RightPaneMode, close_pane, open_external, open_link};
use crate::delete_modal::DeleteSessionState;
use crate::globals::register_globals;
use crate::rename_modal::RenameSessionState;
use crate::upstream::open_external_url;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

thread_local! {
    static EXTERNAL_OPENS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn record_external(url: &str) {
    EXTERNAL_OPENS.with(|log| log.borrow_mut().push(url.to_owned()));
}

pub(crate) fn take_external_opens() -> Vec<String> {
    EXTERNAL_OPENS.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

fn spawn(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let _ = take_external_opens();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut loaded = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let s1 = loaded.create_new_chat(None);
    loaded.select_session(Some(&s1), None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

#[gpui::test]
fn external_launch_leaves_the_ui_thread(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn(cx);
    let ui = std::thread::current().id();
    let (send, recv) = std::sync::mpsc::channel();
    let url = "https://github.com/acme/widget/pull/42";
    win.update(&mut vcx, |ws, _, cx| {
        super::open_external_with(
            ws,
            url,
            move |target| {
                send.send((target.to_owned(), std::thread::current().id()))
                    .unwrap();
                Err(UpstreamError::Transport("missing handler".into()))
            },
            cx,
        );
    })
    .unwrap();
    vcx.run_until_parked();
    let (target, worker) = recv.recv().unwrap();
    assert_eq!(target, url);
    assert_ne!(
        ui, worker,
        "the shell can dispatch window messages during a click"
    );
    win.update(&mut vcx, |ws, _, _| assert!(ws.open_failed.is_some()))
        .unwrap();
}

#[test]
fn external_open_tooltip_includes_platform_shortcut() {
    assert_eq!(open_external_tooltip(true), "Open in browser (⌘⇧O)");
    assert_eq!(
        open_external_tooltip(false),
        "Open in browser (Ctrl+Shift+O)"
    );
}

#[gpui::test]
fn open_link_modifier_and_scheme_rejection(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn(cx);
    let sec = if cx.update(|cx| cx.platform_info().is_mac()) {
        Modifiers::command()
    } else {
        Modifiers::control()
    };
    // Explicit OpenUrlExternal opens externally while leaving browser pane closed.
    win.update(&mut vcx, |ws, w, cx| {
        ws.browser_pane
            .set_embed_origin_override(Some("http://127.0.0.1:41937".into()));
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrlExternal("https://example.com/direct".into()),
            w,
            cx,
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert_eq!(take_external_opens(), vec!["https://example.com/direct"]);

        // Plain open_link opens in-app; held secondary modifier routes Overview/attachment links externally.
        ws.workspace.overview.items.items.push(ChatItem {
            id: "ov-1".into(),
            kind: ArtifactKind::Link,
            value: "https://example.com/item".into(),
            href: "https://example.com/item".into(),
            label: "Item".into(),
            badge: String::new(),
            session_id: "s1".into(),
            timestamp_ms: 0,
        });
        ws.handle_overview_action(OverviewAction::OpenItem("ov-1".into()), w, cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert!(take_external_opens().is_empty());
        close_pane(ws, cx);
    })
    .unwrap();

    vcx.simulate_modifiers_change(sec);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenItem("ov-1".into()), w, cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert_eq!(take_external_opens(), vec!["https://example.com/item"]);

        ws.open_att("https://example.com/att".into(), Some(w), cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert_eq!(take_external_opens(), vec!["https://example.com/att"]);
    })
    .unwrap();
    vcx.simulate_modifiers_change(Modifiers::none());

    // Disallowed schemes, control chars, leading '-', userinfo, and embed origin are rejected.
    win.update(&mut vcx, |ws, w, cx| {
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<h1>x</h1>",
            "mailto:",
            "mailto://evil.example/x",
            "mailto:user@example.com\n",
            "mailto:?subject=only",
            "-flag",
            "https://example.com/\n",
            "https://user:pass@example.com/",
            "http://127.0.0.1:41937/index.html",
        ] {
            ws.shell.toasts.clear();
            open_external(ws, bad, cx);
            assert!(take_external_opens().is_empty(), "bad={bad}");
            assert!(!ws.shell.toasts.is_empty(), "expected toast for {bad}");
            ws.handle_transcript_action_in(TranscriptAction::OpenUrlExternal(bad.into()), w, cx);
            assert!(take_external_opens().is_empty(), "action bad={bad}");
            assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        }
        // Valid mailto: opens externally (Desktop apps/shared/src/external-url.ts:10) and is
        // never accepted by the in-app browser pane.
        ws.shell.toasts.clear();
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrlExternal("mailto:user@example.com?subject=hi".into()),
            w,
            cx,
        );
        assert_eq!(
            take_external_opens(),
            vec!["mailto:user@example.com?subject=hi"]
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert_eq!(
            super::submit_address(ws, "mailto:user@example.com", Some(w), cx),
            super::OpenLinkOutcome::Blocked
        );
        assert!(matches!(
            open_external_url("mailto:user@example.com"),
            Err(UpstreamError::Forbidden(_))
        ));
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);

        // OpenUrlInApp bypasses always_external_links (matching app-context-menu.tsx:382).
        ws.browser_pane.always_external_links = true;
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrlInApp("https://example.com/in-app".into()),
            w,
            cx,
        );
        assert!(take_external_opens().is_empty());
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.active_url(), "https://example.com/in-app");
        ws.browser_pane.always_external_links = false;

        // CopyResolvedUrl falls back to original URL when not on an SSH remote gateway,
        // and loopback rewriting swaps only scheme/host/port while preserving path/query/hash.
        ws.handle_transcript_action_in(
            TranscriptAction::CopyResolvedUrl("http://localhost:5173/app?a=1#h".into()),
            w,
            cx,
        );
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some("http://localhost:5173/app?a=1#h".to_owned())
        );
        assert_eq!(
            wings_protocol::ssh_remote::loopback_port("http://[::1]:5173/a"),
            Some(5173)
        );
        assert_eq!(
            wings_protocol::ssh_remote::loopback_port("https://localhost/a"),
            Some(443)
        );
        assert_eq!(
            wings_protocol::ssh_remote::loopback_port("https://localhost.evil.test/a"),
            None
        );
        assert_eq!(
            wings_protocol::ssh_remote::rewrite_loopback_url(
                "https://localhost:5173/app?a=1#h",
                45173
            )
            .as_deref(),
            Some("http://127.0.0.1:45173/app?a=1#h")
        );
    })
    .unwrap();
}

#[gpui::test]
fn copy_resolved_url_skips_overwrite_when_clipboard_changes_or_superseded(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn(cx);

    // 1. Unchanged clipboard receives the resolved URL.
    let (tx1, rx1) = tokio::sync::oneshot::channel();
    win.update(&mut vcx, |ws, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
        super::links::copy_resolved_with_receiver_for_test(ws, rx1, cx);
    })
    .unwrap();
    let _ = tx1.send("http://127.0.0.1:45173/a".into());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("http://127.0.0.1:45173/a")
    );

    // 2. If the user copies something else while forwarding, do not overwrite it.
    let (tx2, rx2) = tokio::sync::oneshot::channel();
    win.update(&mut vcx, |ws, _, cx| {
        super::links::copy_resolved_with_receiver_for_test(ws, rx2, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "user-copied-elsewhere".into(),
        ));
    })
    .unwrap();
    let _ = tx2.send("http://127.0.0.1:45174/stale".into());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("user-copied-elsewhere")
    );

    // 3. A newer resolved copy supersedes an older in-flight one even if clipboard is unchanged.
    let (tx_old, rx_old) = tokio::sync::oneshot::channel();
    let (tx_new, rx_new) = tokio::sync::oneshot::channel();
    win.update(&mut vcx, |ws, _, cx| {
        super::links::copy_resolved_with_receiver_for_test(ws, rx_old, cx);
        super::links::copy_resolved_with_receiver_for_test(ws, rx_new, cx);
    })
    .unwrap();
    let _ = tx_old.send("http://127.0.0.1:45001/old".into());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("user-copied-elsewhere")
    );
    let _ = tx_new.send("http://127.0.0.1:45002/new".into());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("http://127.0.0.1:45002/new")
    );
}

#[gpui::test]
fn mod_shift_o_respects_pane_mode_and_modal_guards(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn(cx);
    let os = cx.update(|cx| cx.platform_info().os);
    let fire = |c: &mut VisualTestContext| {
        let ks = Keystroke::parse_with_os("secondary-shift-o", os).expect("valid keystroke");
        c.dispatch_keystroke(win.into(), ks);
        c.run_until_parked();
    };
    let url = "https://example.com/active";

    // Closed pane is a no-op.
    fire(&mut vcx);
    assert!(take_external_opens().is_empty());

    // BotScreen mode (even with a leftover requested_url) is a no-op.
    win.update(&mut vcx, |ws, _, _| {
        ws.browser_pane.mode = RightPaneMode::BotScreen;
        ws.browser_pane.requested_url = Some(url.into());
    })
    .unwrap();
    fire(&mut vcx);
    assert!(take_external_opens().is_empty());

    // Open Browser pane with blocked error is a no-op.
    win.update(&mut vcx, |ws, w, cx| {
        ws.browser_pane.mode = RightPaneMode::Closed;
        open_link(ws, url, Some(w), cx);
        ws.browser_pane.error = Some(BrowserPaneError::Blocked);
    })
    .unwrap();
    fire(&mut vcx);
    assert!(take_external_opens().is_empty());

    // Clear error; test modal/overlay/nav guards.
    win.update(&mut vcx, |ws, _, _| ws.browser_pane.error = None)
        .unwrap();
    type WsFn = fn(&mut WingsWorkspace);
    let cases: [(&str, WsFn, WsFn); 7] = [
        (
            "rename",
            |ws| ws.rename = Some(RenameSessionState::new("s1".into(), "A".into())),
            |ws| ws.rename = None,
        ),
        (
            "delete",
            |ws| ws.delete = Some(DeleteSessionState::new("s1".into(), "A".into())),
            |ws| ws.delete = None,
        ),
        (
            "palette",
            |ws| ws.shell.command_palette_open = true,
            |ws| ws.shell.command_palette_open = false,
        ),
        (
            "settings",
            |ws| {
                ws.browser_pane.pinned = true;
                ws.shell.active_nav = NavDestination::Settings;
            },
            |ws| {
                ws.shell.active_nav = NavDestination::Chats;
                ws.browser_pane.pinned = false;
            },
        ),
        (
            "notifications",
            |ws| ws.shell.notifications_open = true,
            |ws| ws.shell.notifications_open = false,
        ),
        (
            "status_bar_menu",
            |ws| ws.shell.status_bar_menu = Some((10.0, 10.0)),
            |ws| ws.shell.status_bar_menu = None,
        ),
        (
            "model_menu",
            |ws| ws.workspace.composer.open_menu = ComposerMenu::Model,
            |ws| ws.workspace.composer.open_menu = ComposerMenu::None,
        ),
    ];
    for (name, enable, disable) in cases {
        win.update(&mut vcx, |ws, _, _| enable(ws)).unwrap();
        fire(&mut vcx);
        assert!(take_external_opens().is_empty(), "guard={name}");
        win.update(&mut vcx, |ws, _, _| disable(ws)).unwrap();
    }

    // Also verifies tab_menu_open blocks, and clearing it restores hotkey opening.
    win.update(&mut vcx, |ws, _, _| ws.shell.tab_menu_open = true)
        .unwrap();
    fire(&mut vcx);
    assert!(take_external_opens().is_empty());
    win.update(&mut vcx, |ws, _, _| ws.shell.tab_menu_open = false)
        .unwrap();
    fire(&mut vcx);
    assert_eq!(take_external_opens(), vec![url]);
    assert!(real_web_view_denied());
}

#[gpui::test]
fn rendered_transcript_links_and_chips_route_secondary_click_external(cx: &mut TestAppContext) {
    use gpui::{
        Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div, px,
    };
    use std::rc::Rc;
    use wings_transcript::link_cards::{render_linear_chip, render_pr_chip};
    use wings_transcript::markdown::{parse_markdown, render_blocks};
    use wings_ui::Theme;

    struct Harness(Rc<RefCell<Vec<TranscriptAction>>>);
    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (t, l0, l1, l2) = (
                Theme::dark(),
                Rc::clone(&self.0),
                Rc::clone(&self.0),
                Rc::clone(&self.0),
            );
            let blocks = parse_markdown("[Docs](https://example.com/md-doc)");
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    render_blocks(&blocks, "md", &Default::default(), &t, move |a, _, _| {
                        l0.borrow_mut().push(a);
                    })
                    .debug_selector(|| "test-md-link-wrap".to_owned()),
                )
                .child(render_pr_chip(
                    "pr-42",
                    42,
                    "https://github.com/acme/repo/pull/42",
                    None,
                    None,
                    &t,
                    move |a, _, _| l1.borrow_mut().push(a),
                ))
                .child(render_linear_chip(
                    "eng-7",
                    "ENG-7",
                    "https://linear.app/acme/issue/ENG-7/fix",
                    None,
                    None,
                    &t,
                    move |a, _, _| l2.borrow_mut().push(a),
                ))
        }
    }
    install_test_guards();
    let sec = cx.read(Modifiers::secondary_key);
    let log = Rc::new(RefCell::new(Vec::new()));
    let win = cx.add_window(|_, _| Harness(Rc::clone(&log)));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    for (sel, url) in [
        ("github-pr-chip", "https://github.com/acme/repo/pull/42"),
        (
            "linear-issue-chip",
            "https://linear.app/acme/issue/ENG-7/fix",
        ),
    ] {
        let b = vcx.debug_bounds(sel).expect(sel);
        log.borrow_mut().clear();
        vcx.simulate_click(b.center(), Modifiers::none());
        vcx.simulate_click(b.center(), sec);
        vcx.run_until_parked();
        let opens: Vec<_> = log
            .borrow()
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    TranscriptAction::OpenUrl(_) | TranscriptAction::OpenUrlExternal(_)
                )
            })
            .cloned()
            .collect();
        assert_eq!(
            opens,
            vec![
                TranscriptAction::OpenUrl(url.into()),
                TranscriptAction::OpenUrlExternal(url.into())
            ],
            "sel={sel}"
        );
    }
    // Inline markdown link sits at the leading left edge of `test-md-link-wrap`.
    let wrap = vcx.debug_bounds("test-md-link-wrap").expect("wrap");
    let pt = gpui::point(wrap.origin.x + px(4.0), wrap.center().y);
    log.borrow_mut().clear();
    vcx.simulate_click(pt, Modifiers::none());
    vcx.simulate_click(pt, sec);
    vcx.run_until_parked();
    let opens: Vec<_> = log
        .borrow()
        .iter()
        .filter(|a| {
            matches!(
                a,
                TranscriptAction::OpenUrl(_) | TranscriptAction::OpenUrlExternal(_)
            )
        })
        .cloned()
        .collect();
    assert_eq!(
        opens,
        vec![
            TranscriptAction::OpenUrl("https://example.com/md-doc".into()),
            TranscriptAction::OpenUrlExternal("https://example.com/md-doc".into()),
        ]
    );
}

impl super::BrowserPaneState {
    pub(crate) fn set_embed_origin_override(&mut self, origin: Option<String>) {
        self.embed_origin_override = origin;
    }
    pub(crate) fn set_native_drop_probe(&mut self, probe: super::DropProbe) {
        self.native_drop_probe = Some(probe);
    }
    pub(crate) fn partition(&self) -> String {
        self.host.partition()
    }
}
