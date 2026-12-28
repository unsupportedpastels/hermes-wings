//! Mounted regression tests for the shared text-field right-click edit menu (parity13 #4).

use gpui::{
    AppContext, BorrowAppContext, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
    Modifiers, MouseButton, ParentElement, Render, Styled, TestAppContext, VisualTestContext,
    Window, WindowHandle, div, point, size,
};
use serde_json::json;
use wings_composer::code_editor::CodeEditor;
use wings_composer::model::ComposerMenu;
use wings_protocol::api::Event;
use wings_transcript::model::{MessageRole, TranscriptAction};
use wings_ui::scale::px;
use wings_ui::{Theme, field_menu, menu_nav};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::secret_field::SecretField;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn open(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("transcript-rich-dark".into()),
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let golden = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let loaded = LoadedWorkspace::load_from_path(golden.as_ref()).expect("golden fixture");
    let win = cx.open_window(size(px(width), px(height)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.update(|w, _| w.activate_window());
    draw(&mut vcx);
    (win, vcx)
}

fn open_extra(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    let opts = RuntimeOptions {
        fixture_mode: true,
        state_preset: Some("transcript-rich-dark".into()),
        ..RuntimeOptions::default()
    };
    let golden = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let loaded = LoadedWorkspace::load_from_path(golden.as_ref()).expect("golden fixture");
    let win = cx.open_window(size(px(width), px(height)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.update(|w, _| w.activate_window());
    draw(&mut vcx);
    (win, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    for _ in 0..3 {
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    }
}

fn right_click(vcx: &mut VisualTestContext, pos: gpui::Point<gpui::Pixels>) {
    vcx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    draw(vcx);
}

fn left_click(vcx: &mut VisualTestContext, pos: gpui::Point<gpui::Pixels>) {
    vcx.simulate_click(pos, Modifiers::none());
    draw(vcx);
}

fn click_sel(vcx: &mut VisualTestContext, selector: &'static str) {
    let pos = vcx.debug_bounds(selector).expect(selector).center();
    left_click(vcx, pos);
}

fn active_label(vcx: &mut VisualTestContext) -> Option<String> {
    vcx.update(|w, cx| menu_nav::active_label(field_menu::FIELD_MENU_ID, w, cx))
}

fn open_rename(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, text: &str) {
    let sid = win
        .read_with(vcx, |ws, _| {
            ws.workspace
                .active_session_id
                .clone()
                .expect("active session")
        })
        .unwrap();
    win.update(vcx, |ws, w, cx| {
        ws.begin_rename_session(&sid, w, cx);
        ws.rename_input
            .update(cx, |i, cx| i.set_text(text.to_owned(), cx));
    })
    .unwrap();
    draw(vcx);
}

#[gpui::test]
fn rename_modal_field_opens_shared_edit_menu_and_escape_keeps_dialog(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 1280.0, 800.0);
    open_rename(win, &mut vcx, "Alpha Beta");
    win.update(&mut vcx, |ws, _, cx| {
        ws.rename_input.update(cx, |i, _| i.select_all());
    })
    .unwrap();
    draw(&mut vcx);

    let field = vcx
        .debug_bounds("portal-rename-modal-field")
        .expect("rename field");
    right_click(&mut vcx, field.center());

    assert!(vcx.debug_bounds("field-context-menu").is_some());
    assert!(vcx.debug_bounds("field-context-menu-cut").is_some());
    assert!(vcx.debug_bounds("field-context-menu-copy").is_some());
    assert!(vcx.debug_bounds("field-context-menu-paste").is_some());
    assert!(vcx.debug_bounds("field-context-menu-select-all").is_some());
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(ws.shell.empty_menu.is_none());
        assert_eq!(ws.rename_input.read(cx).selected_range(), 0..10);
    })
    .unwrap();

    // Unmodified keys (e.g. Backspace or non-matching letter) must not leak into the field.
    vcx.simulate_keystrokes("backspace");
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.rename_input.read(cx).text().to_owned())
            .unwrap(),
        "Alpha Beta"
    );

    // First Escape closes only the context menu; the rename dialog stays open.
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert!(win.read_with(&vcx, |ws, _| ws.rename.is_some()).unwrap());

    // Second Escape closes the rename dialog.
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(win.read_with(&vcx, |ws, _| ws.rename.is_none()).unwrap());
}

#[gpui::test]
fn mouse_and_menu_nav_execute_edit_verbs_and_skip_disabled_rows(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 1280.0, 800.0);
    open_rename(win, &mut vcx, "");
    vcx.write_to_clipboard(ClipboardItem::new_string("SENTINEL".into()));

    // Empty field: Cut, Copy, and Select all are disabled; Down lands on Paste and wraps to Paste.
    let field = vcx
        .debug_bounds("portal-rename-modal-field")
        .expect("rename field");
    right_click(&mut vcx, field.center());
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    assert_eq!(active_label(&mut vcx).as_deref(), Some("Paste"));
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    assert_eq!(active_label(&mut vcx).as_deref(), Some("Paste"));
    vcx.simulate_keystrokes("enter");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.rename_input.read(cx).text().to_owned())
            .unwrap(),
        "SENTINEL"
    );

    // Non-empty, no selection: Down skips Cut/Copy -> Paste, Down -> Select all; Enter selects all.
    win.update(&mut vcx, |ws, _, cx| {
        ws.rename_input
            .update(cx, |i, cx| i.set_cursor_offset(0, cx));
    })
    .unwrap();
    draw(&mut vcx);
    right_click(&mut vcx, field.center());
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    assert_eq!(active_label(&mut vcx).as_deref(), Some("Paste"));
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    assert_eq!(active_label(&mut vcx).as_deref(), Some("Select all"));
    vcx.simulate_keystrokes("enter");
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.rename_input.read(cx).selected_range())
            .unwrap(),
        0..8
    );

    // With selection: Copy via click, then Cut via menu_nav (Down -> Cut -> Enter).
    vcx.write_to_clipboard(ClipboardItem::new_string("OLD".into()));
    right_click(&mut vcx, field.center());
    let copy = vcx
        .debug_bounds("field-context-menu-copy")
        .expect("copy row");
    left_click(&mut vcx, copy.center());
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("SENTINEL")
    );
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.rename_input.read(cx).text().to_owned())
            .unwrap(),
        "SENTINEL"
    );

    vcx.write_to_clipboard(ClipboardItem::new_string("BEFORE-CUT".into()));
    right_click(&mut vcx, field.center());
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    assert_eq!(active_label(&mut vcx).as_deref(), Some("Cut"));
    vcx.simulate_keystrokes("enter");
    draw(&mut vcx);
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("SENTINEL")
    );
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.rename_input.read(cx).text().to_owned())
            .unwrap(),
        ""
    );
    assert!(win.read_with(&vcx, |ws, _| ws.rename.is_some()).unwrap());
}

#[gpui::test]
fn masked_composer_and_secret_field_never_offer_copy_or_cut(cx: &mut TestAppContext) {
    // 1. Masked SecretField inside the live SecretPromptModal: no Cut/Copy, Escape keeps dialog.
    let (win, mut vcx, _rx) = crate::secret_prompt_modal::tests::open(cx);
    vcx.update(|w, cx| {
        cx.update_global::<crate::globals::ProtocolClientGlobal, _>(|g, _| {
            g.0.event(Event::Request {
                id: json!("r1"),
                method: "sudo".into(),
                params: json!({"session_id": "s1", "command": "apt update"}),
            });
        });
        w.activate_window();
        w.refresh();
    });
    draw(&mut vcx);

    let secret = vcx
        .debug_bounds("secret-prompt-value")
        .expect("secret-prompt-value");
    right_click(&mut vcx, secret.center());
    assert!(vcx.debug_bounds("field-context-menu").is_some());
    assert!(vcx.debug_bounds("field-context-menu-cut").is_none());
    assert!(vcx.debug_bounds("field-context-menu-copy").is_none());
    assert!(vcx.debug_bounds("field-context-menu-paste").is_some());
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert!(
        win.read_with(&vcx, |ws, _| ws.live.secret_prompts.is_open())
            .unwrap()
    );

    // 2. Direct mounted SecretField (masked vs unmasked) + Escape + Paste + Copy.
    struct Host {
        masked: Entity<SecretField>,
        plain: Entity<SecretField>,
        code: Entity<CodeEditor>,
    }
    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            menu_nav::begin_frame(window, cx);
            let theme = Theme::dark();
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(16.0))
                .capture_key_down(|ev, window, cx| {
                    if field_menu::handle_key(ev, window, cx) {
                        window.prevent_default();
                        cx.stop_propagation();
                        window.refresh();
                    }
                })
                .child(self.masked.clone())
                .child(self.plain.clone())
                .child(div().h(px(120.0)).w_full().child(self.code.clone()))
                .children(field_menu::render(&theme, window, cx))
        }
    }
    let hwin = cx.open_window(size(px(640.0), px(480.0)), |w, cx| {
        let masked = cx.new(|cx| SecretField::new("sf-masked", "pw", true, cx));
        let plain = cx.new(|cx| SecretField::new("sf-plain", "user", false, cx));
        let code = cx.new(|cx| CodeEditor::new("hello world", Theme::dark(), w, cx));
        Host {
            masked,
            plain,
            code,
        }
    });
    let mut hvcx = VisualTestContext::from_window(hwin.into(), cx);
    hvcx.update(|w, _| w.activate_window());
    draw(&mut hvcx);

    // Paste into masked SecretField, select all, right-click -> no Cut/Copy rows!
    hvcx.write_to_clipboard(ClipboardItem::new_string("top-secret".into()));
    let mb = hvcx.debug_bounds("sf-masked").expect("masked field");
    right_click(&mut hvcx, mb.center());
    assert!(hvcx.debug_bounds("field-context-menu-cut").is_none());
    assert!(hvcx.debug_bounds("field-context-menu-copy").is_none());
    assert!(hvcx.debug_bounds("field-context-menu-paste").is_some());
    click_sel(&mut hvcx, "field-context-menu-paste");
    assert_eq!(
        hwin.read_with(&hvcx, |h, cx| h.masked.read(cx).text().expose().to_owned())
            .unwrap(),
        "top-secret"
    );
    right_click(&mut hvcx, mb.center());
    click_sel(&mut hvcx, "field-context-menu-select-all");
    right_click(&mut hvcx, mb.center());
    assert!(hvcx.debug_bounds("field-context-menu-cut").is_none());
    assert!(hvcx.debug_bounds("field-context-menu-copy").is_none());
    hvcx.simulate_keystrokes("escape");
    draw(&mut hvcx);
    assert!(hvcx.debug_bounds("field-context-menu").is_none());

    // Unmasked SecretField offers Cut & Copy once selected.
    hvcx.write_to_clipboard(ClipboardItem::new_string("alice".into()));
    let pb = hvcx.debug_bounds("sf-plain").expect("plain field");
    right_click(&mut hvcx, pb.center());
    click_sel(&mut hvcx, "field-context-menu-paste");
    right_click(&mut hvcx, pb.center());
    click_sel(&mut hvcx, "field-context-menu-select-all");
    hvcx.write_to_clipboard(ClipboardItem::new_string("EMPTY".into()));
    right_click(&mut hvcx, pb.center());
    assert!(hvcx.debug_bounds("field-context-menu-cut").is_some());
    assert!(hvcx.debug_bounds("field-context-menu-copy").is_some());
    click_sel(&mut hvcx, "field-context-menu-copy");
    assert_eq!(
        hvcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("alice")
    );

    // CodeEditor: opens menu, Select all + Copy works, unselected does not copy line, locked opens none.
    let cb = hvcx.debug_bounds("code-editor").expect("code editor");
    hvcx.write_to_clipboard(ClipboardItem::new_string("KEEP".into()));
    right_click(&mut hvcx, cb.center());
    assert!(hvcx.debug_bounds("field-context-menu").is_some());
    // Clicking disabled Copy must keep clipboard untouched (no whole-line copy).
    click_sel(&mut hvcx, "field-context-menu-copy");
    assert_eq!(
        hvcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("KEEP")
    );
    right_click(&mut hvcx, cb.center());
    click_sel(&mut hvcx, "field-context-menu-select-all");
    right_click(&mut hvcx, cb.center());
    click_sel(&mut hvcx, "field-context-menu-copy");
    assert_eq!(
        hvcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("hello world")
    );

    hwin.update(&mut hvcx, |h, _, cx| {
        h.code.update(cx, |e, _| e.set_locked(true));
    })
    .unwrap();
    draw(&mut hvcx);
    right_click(&mut hvcx, cb.center());
    assert!(hvcx.debug_bounds("field-context-menu").is_none());
}

#[gpui::test]
fn main_composer_keeps_own_menu_and_narrow_panel_clamps_and_inline_edit_stays_open(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = open(cx, 1280.0, 800.0);

    // 1. Clean inline message edit stays open on right-click and shows field-context-menu.
    let user_id = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .messages
                .iter()
                .find(|m| m.role == MessageRole::User)
                .map(|m| m.id.clone())
                .expect("user message")
        })
        .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::EditMessage(user_id), w, cx);
    })
    .unwrap();
    draw(&mut vcx);
    let edit_box = vcx
        .debug_bounds("aui_edit-composer-root")
        .expect("inline edit");
    right_click(
        &mut vcx,
        point(edit_box.left() + px(24.0), edit_box.center().y),
    );
    assert!(vcx.debug_bounds("field-context-menu").is_some());
    assert!(
        win.read_with(&vcx, |ws, _| ws.prompts.shown.is_some())
            .unwrap(),
        "right-clicking a clean inline edit must not blur/close it"
    );

    // Escape closes field-context-menu without closing the inline edit.
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert!(
        win.read_with(&vcx, |ws, _| ws.prompts.shown.is_some())
            .unwrap()
    );

    // 2. Main composer still opens ComposerMenu::Context (not field-context-menu) and dismisses open field menu.
    right_click(
        &mut vcx,
        point(edit_box.left() + px(24.0), edit_box.center().y),
    );
    assert!(vcx.debug_bounds("field-context-menu").is_some());
    let composer = vcx.debug_bounds("composer-rich-input").expect("composer");
    right_click(&mut vcx, composer.center());
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert!(vcx.debug_bounds("composer-context-menu").is_some());
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
            .unwrap(),
        ComposerMenu::Context
    );

    // 3. Narrow window clamps field-context-menu strictly inside viewport, and reopen/outside-click work.
    let (nwin, mut nvcx) = open_extra(cx, 320.0, 480.0);
    open_rename(nwin, &mut nvcx, "Narrow");
    let nf = nvcx
        .debug_bounds("portal-rename-modal-field")
        .expect("narrow rename field");
    right_click(&mut nvcx, point(nf.right() - px(20.0), nf.center().y));
    let menu = nvcx
        .debug_bounds("field-context-menu")
        .expect("narrow menu");
    let vp = nvcx.update(|w, _| w.viewport_size());
    assert!(
        menu.left() >= px(0.0) && menu.right() <= vp.width,
        "{menu:?} in {vp:?}"
    );
    assert!(
        menu.top() >= px(0.0) && menu.bottom() <= vp.height,
        "{menu:?} in {vp:?}"
    );

    // 4. Two windows are isolated: opening menu in nwin does not open it in win.
    assert!(vcx.update(|w, cx| !field_menu::is_open(w, cx)));
    assert!(nvcx.update(|w, cx| field_menu::is_open(w, cx)));

    // 5. Re-right-clicking the field at another point keeps the menu open (seq guard).
    right_click(&mut nvcx, point(nf.left() + px(20.0), nf.center().y));
    assert!(nvcx.debug_bounds("field-context-menu").is_some());

    // 6. Typeahead highlights Paste; clicking outside closes the menu without closing rename.
    nvcx.simulate_keystrokes("p");
    draw(&mut nvcx);
    assert_eq!(active_label(&mut nvcx).as_deref(), Some("Paste"));
    let outside = point(px(16.0), px(16.0));
    left_click(&mut nvcx, outside);
    assert!(nvcx.debug_bounds("field-context-menu").is_none());
}

#[gpui::test]
fn masked_composer_input_in_workspace_omits_copy_and_cut(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 1024.0, 720.0);
    open_rename(win, &mut vcx, "secret-token");
    win.update(&mut vcx, |ws, _, cx| {
        ws.rename_input.update(cx, |i, _| {
            i.set_masked(true);
            i.select_all();
        });
    })
    .unwrap();
    draw(&mut vcx);
    let field = vcx
        .debug_bounds("portal-rename-modal-field")
        .expect("rename field");
    right_click(&mut vcx, field.center());
    assert!(vcx.debug_bounds("field-context-menu").is_some());
    assert!(vcx.debug_bounds("field-context-menu-cut").is_none());
    assert!(vcx.debug_bounds("field-context-menu-copy").is_none());
    assert!(vcx.debug_bounds("field-context-menu-paste").is_some());
    assert!(vcx.debug_bounds("field-context-menu-select-all").is_some());
}

#[gpui::test]
fn field_menu_over_model_picker_find_bar_dead_dismiss_and_non_blocking_composer_hints(
    cx: &mut TestAppContext,
) {
    use gpui::Focusable;
    use std::cell::Cell;
    use std::rc::Rc;
    use wings_ui::field_menu::{FIELD_MENU_ID, FieldMenuState};

    let (win, mut vcx) = open(cx, 1200.0, 800.0);

    // 1. Over model picker search: right-click opens field-context-menu (NOT ComposerMenu::Context),
    //    Escape closes ONLY field-context-menu while keeping model picker open and restoring focus
    //    to model_search, and second Escape closes model picker.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        for k in 0..12 {
            ws.workspace
                .composer
                .available_models
                .push(wings_composer::model::ModelOption {
                    id: format!("m-{k}"),
                    display_name: format!("Model {k}"),
                    provider: "p".into(),
                    context_label: String::new(),
                    is_selected: k == 0,
                    badge: None,
                });
        }
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    let search = vcx
        .debug_bounds("composer-model-search")
        .expect("model picker search rendered");
    {
        vcx.write_to_clipboard(ClipboardItem::new_string("Alp".into()));
        right_click(&mut vcx, search.center());
        assert!(vcx.debug_bounds(FIELD_MENU_ID).is_some());
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
                .unwrap(),
            ComposerMenu::Model,
            "right-clicking model search must keep model picker open"
        );
        // Escape closes only field_menu, keeps model picker open, returns focus to model_search.
        vcx.simulate_keystrokes("escape");
        draw(&mut vcx);
        assert!(vcx.debug_bounds(FIELD_MENU_ID).is_none());
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
                .unwrap(),
            ComposerMenu::Model
        );
        let on_search = win
            .update(&mut vcx, |ws, w, cx| {
                ws.trigger_bounds
                    .model_search_input()
                    .is_some_and(|i| i.focus_handle(cx).is_focused(w))
            })
            .unwrap();
        assert!(on_search, "focus must return to model_search on Escape");
        // Second Escape closes model picker.
        vcx.simulate_keystrokes("escape");
        draw(&mut vcx);
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
                .unwrap(),
            ComposerMenu::None
        );
    }

    // 2. Over find bar: right-clicking opens field_menu; Escape closes only field_menu, keeps
    //    find bar open, and returns focus to ws.find.input.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.transcript.find.open = true;
        ws.find.input.focus_handle(cx).focus(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    let bar = vcx
        .debug_bounds("transcript-find-bar")
        .expect("find bar rendered");
    right_click(&mut vcx, point(bar.left() + px(48.0), bar.center().y));
    assert!(vcx.debug_bounds(FIELD_MENU_ID).is_some());
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.open)
            .unwrap()
    );
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(vcx.debug_bounds(FIELD_MENU_ID).is_none());
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.open)
            .unwrap(),
        "first Escape must keep find bar open"
    );
    let on_find = win
        .update(&mut vcx, |ws, w, cx| {
            ws.find.input.focus_handle(cx).is_focused(w)
        })
        .unwrap();
    assert!(on_find, "focus must return to ws.find.input on Escape");
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.open)
            .unwrap()
    );

    // 3. Dead field_menu entry must be purged without returning true from dismiss() / swallowing Escape.
    let alive = Rc::new(Cell::new(true));
    let alive_check = Rc::clone(&alive);
    win.update(&mut vcx, |ws, w, cx| {
        let fh = ws.find.input.focus_handle(cx);
        field_menu::open(
            FieldMenuState {
                position: point(px(100.0), px(100.0)),
                has_selection: false,
                has_text: false,
                masked: false,
            },
            fh,
            move |_| alive_check.get(),
            |_, _, _| {},
            w,
            cx,
        );
        assert!(field_menu::is_open(w, cx));
        alive.set(false);
        assert!(!field_menu::is_open(w, cx));
        assert!(
            !crate::menu_gate::dismiss_window_menus(w, cx),
            "stale dead field_menu must not return true and swallow Escape"
        );
    })
    .unwrap();

    // 4. Composer's own completion list, reference tooltip, and Open pill must NOT count as
    //    `any_popup_open` (so clarify/find/Tab keys are not blocked by them).
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.completion_open = true;
        ws.workspace.transcript.find.open = true;
        assert!(
            !crate::menu_gate::any_popup_open(ws, w, cx),
            "completion_open must not trigger any_popup_open"
        );
        ws.workspace.composer.completion_open = false;
        ws.workspace.transcript.find.open = false;
    })
    .unwrap();
}
