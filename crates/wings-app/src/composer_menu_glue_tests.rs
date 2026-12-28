//! Attach menu, attach dialog, and right-click menu behavior against a real workspace window.

use std::path::PathBuf;

use gpui::{
    AppContext, ClipboardItem, Context, Entity, Focusable, Image, ImageFormat, InteractiveElement,
    IntoElement, Keystroke, Modifiers, MouseButton, ParentElement, Pixels, Point, Render, Styled,
    TestAppContext, VisualContext, VisualTestContext, Window, div, point, px,
};
use wings_composer::ComposerInput;
use wings_composer::attach_menu::{AttachAction, ComposerModal, PromptSnippet};
use wings_composer::context_menu::{EditCommand, MAX_SPELLING_SUGGESTIONS};
use wings_composer::model::ComposerMenu;
use wings_i18n::generated::strings;

use super::PickFuture;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

/// Window root mounting the workspace with its attach dialogs.
struct Host(Entity<WingsWorkspace>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full().child(self.0.clone());
        let root = self.0.update(cx, |ws, cx| {
            let theme = ws.theme;
            ws.attach_composer_modal(root, &theme, cx)
        });
        // Bubble keys through the workspace hook as the real root does.
        div()
            .size_full()
            .on_key_down(cx.listener(|host, event, window, cx| {
                host.0.update(cx, |ws, cx| {
                    let _ = ws.handle_composer_modal_key(event, window, cx);
                });
            }))
            .child(root)
    }
}

fn open(cx: &mut TestAppContext) -> (Entity<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| {
        w.activate_window();
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        let ws =
            cx.new(|cx| WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx));
        ws.update(cx, |ws, cx| ws.focus_composer(w, cx));
        Host(ws)
    });
    let ws = win.read_with(cx, |h, _| h.0.clone()).expect("workspace");
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (ws, vcx)
}

fn act(ws: &Entity<WingsWorkspace>, vcx: &mut VisualTestContext, action: AttachAction) {
    ws.update_in(vcx, |ws, w, cx| {
        ws.handle_attach_action(action, Some(w), cx);
    });
    vcx.run_until_parked();
}

fn set_draft(ws: &Entity<WingsWorkspace>, vcx: &mut VisualTestContext, text: &str) {
    ws.update(vcx, |ws, cx| {
        ws.workspace.composer.text = text.into();
        ws.composer_input.update(cx, |i, cx| {
            i.set_text(text, cx);
            i.set_cursor_offset(text.len(), cx);
        });
    });
}

/// Returns the draft after checking that the input and workspace agree on it.
fn draft(ws: &Entity<WingsWorkspace>, vcx: &VisualTestContext) -> String {
    ws.read_with(vcx, |ws, cx| {
        let text = ws.composer_input.read(cx).text().to_owned();
        assert_eq!(ws.workspace.composer.text, text);
        text
    })
}

fn menu(ws: &Entity<WingsWorkspace>, vcx: &VisualTestContext) -> ComposerMenu {
    ws.read_with(vcx, |ws, _| ws.workspace.composer.open_menu)
}

fn modal(ws: &Entity<WingsWorkspace>, vcx: &VisualTestContext) -> ComposerModal {
    ws.read_with(vcx, |ws, _| ws.workspace.composer.menu_ui.modal)
}

fn chord(vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    if let Ok(key) = Keystroke::parse_with_os(spec, os) {
        let window = vcx.window_handle();
        vcx.dispatch_keystroke(window, key);
        vcx.run_until_parked();
    } else {
        panic!("invalid keystroke {spec}");
    }
}

fn undo(vcx: &mut VisualTestContext) {
    chord(vcx, "secondary-z");
}

fn composer_focused(ws: &Entity<WingsWorkspace>, vcx: &mut VisualTestContext) -> bool {
    ws.update_in(vcx, |ws, w, cx| {
        ws.composer_input.focus_handle(cx).is_focused(w)
    })
}

fn right_click(vcx: &mut VisualTestContext, pos: Point<Pixels>) {
    vcx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
}

fn picked(paths: &[&str]) -> PickFuture {
    let paths = paths.iter().map(PathBuf::from).collect();
    Box::pin(async move { Some(paths) })
}

fn png(bytes: &[u8]) -> ClipboardItem {
    ClipboardItem::from(Image::from_bytes(ImageFormat::Png, bytes.to_vec()))
}

#[gpui::test]
fn plus_toggles_menu_above_trigger_and_outside_press_dismisses(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    let plus = vcx.debug_bounds("composer-attach").expect("+ trigger");
    for want in [
        ComposerMenu::Attach,
        ComposerMenu::None,
        ComposerMenu::Attach,
    ] {
        vcx.simulate_click(plus.center(), Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(menu(&ws, &vcx), want);
    }
    let surface = vcx.debug_bounds("composer-attach-menu").expect("menu");
    assert!(surface.bottom() <= plus.top());
    vcx.simulate_click(
        point(surface.right() + px(20.0), surface.top()),
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert_eq!(menu(&ws, &vcx), ComposerMenu::None);
}

#[gpui::test]
fn right_click_opens_menu_on_editor_and_frame_keeping_selection(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    set_draft(&ws, &mut vcx, "hello world");
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| i.select_all());
        cx.notify();
    });
    vcx.run_until_parked();
    let editor = vcx.debug_bounds("composer-rich-input").expect("editor");
    let card = vcx.debug_bounds("portal-composer").expect("card");
    let corner = point(card.left() + px(4.0), card.top() + px(4.0));
    for pos in [editor.center(), corner] {
        right_click(&mut vcx, pos);
        assert_eq!(menu(&ws, &vcx), ComposerMenu::Context);
        assert!(vcx.debug_bounds("composer-context-menu").is_some());
        ws.read_with(&vcx, |ws, cx| {
            assert_eq!(ws.workspace.composer.menu_ui.context.position, pos);
            assert_eq!(ws.composer_input.read(cx).selected_range(), 0..11);
        });
    }
    vcx.simulate_keystrokes("escape");
    assert_eq!(menu(&ws, &vcx), ComposerMenu::None);
    assert_eq!(draft(&ws, &vcx), "hello world");
}

#[gpui::test]
fn context_snapshot_and_edit_commands_follow_selection_and_masking(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    let at = AttachAction::OpenContext(point(px(5.0), px(6.0)));
    let context = |vcx: &VisualTestContext| {
        ws.read_with(vcx, |ws, _| {
            let c = &ws.workspace.composer.menu_ui.context;
            (c.has_selection, c.has_clipboard_image, c.masked)
        })
    };
    set_draft(&ws, &mut vcx, "alpha beta");
    vcx.write_to_clipboard(png(b"\x89PNG"));
    act(&ws, &mut vcx, at.clone());
    assert_eq!(context(&vcx), (false, true, false));

    act(&ws, &mut vcx, AttachAction::Edit(EditCommand::SelectAll));
    act(&ws, &mut vcx, at.clone());
    assert!(context(&vcx).0);
    act(&ws, &mut vcx, AttachAction::Edit(EditCommand::Copy));
    assert_eq!(menu(&ws, &vcx), ComposerMenu::None);
    act(&ws, &mut vcx, AttachAction::Edit(EditCommand::Cut));
    assert_eq!(draft(&ws, &vcx), "");
    act(&ws, &mut vcx, AttachAction::Edit(EditCommand::Paste));
    assert_eq!(draft(&ws, &vcx), "alpha beta");
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "");
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "alpha beta");

    vcx.write_to_clipboard(ClipboardItem::new_string("safe".into()));
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| i.set_masked(true));
    });
    for cmd in [EditCommand::SelectAll, EditCommand::Copy, EditCommand::Cut] {
        act(&ws, &mut vcx, AttachAction::Edit(cmd));
    }
    assert_eq!(draft(&ws, &vcx), "alpha beta");
    let clip = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip.as_deref(), Some("safe"));
    vcx.write_to_clipboard(png(b"\x89PNG"));
    act(&ws, &mut vcx, at);
    assert_eq!(context(&vcx), (true, false, true));
}

#[gpui::test]
fn paste_stages_images_and_reports_an_empty_clipboard(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    vcx.write_to_clipboard(png(b"\x89PNGdata"));
    act(&ws, &mut vcx, AttachAction::PasteImage);
    act(&ws, &mut vcx, AttachAction::Edit(EditCommand::Paste));
    vcx.write_to_clipboard(ClipboardItem::new_string("text".into()));
    act(&ws, &mut vcx, AttachAction::PasteImage);
    ws.read_with(&vcx, |ws, _| {
        let chips = &ws.workspace.composer.attachments;
        assert_eq!(chips.len(), 2);
        assert!(chips.iter().all(|c| c.is_image && c.size_bytes == 8));
        let toast = ws.shell.toasts.last().expect("clipboard toast");
        assert_eq!(
            toast.message.as_deref(),
            Some(strings::DESKTOP_NO_CLIPBOARD_IMAGE)
        );
    });
}

#[gpui::test]
fn url_dialog_gates_enter_and_inserts_one_undoable_reference(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    set_draft(&ws, &mut vcx, "see");
    act(&ws, &mut vcx, AttachAction::OpenUrl);
    assert!(vcx.debug_bounds("composer-dialog").is_some());
    vcx.simulate_input("javascript:x");
    assert!(vcx.debug_bounds("composer-url-hint").is_some());
    vcx.simulate_keystrokes("enter");
    assert_eq!(modal(&ws, &vcx), ComposerModal::Url);
    assert_eq!(draft(&ws, &vcx), "see");

    ws.update(&mut vcx, |ws, cx| {
        ws.rename_input
            .update(cx, |i, cx| i.set_text("https://example.com", cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    assert_eq!(modal(&ws, &vcx), ComposerModal::None);
    assert_eq!(draft(&ws, &vcx), "see @url:https://example.com ");
    assert!(composer_focused(&ws, &mut vcx));
    ws.read_with(&vcx, |ws, cx| assert!(ws.rename_input.read(cx).is_empty()));
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "see");

    act(&ws, &mut vcx, AttachAction::OpenUrl);
    vcx.simulate_keystrokes("escape");
    assert_eq!(modal(&ws, &vcx), ComposerModal::None);
    assert_eq!(draft(&ws, &vcx), "see");
    assert!(composer_focused(&ws, &mut vcx));
}

#[gpui::test]
fn snippets_dialog_inserts_clicked_prompt_after_draft(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    set_draft(&ws, &mut vcx, "context");
    act(&ws, &mut vcx, AttachAction::OpenSnippets);
    vcx.simulate_input("leak");
    assert_eq!(draft(&ws, &vcx), "context");
    let row = vcx.debug_bounds("composer-snippet-1").expect("snippet row");
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
    let text = PromptSnippet::ImplementationPlan.text();
    assert_eq!(draft(&ws, &vcx), format!("context\n{text}"));
    assert_eq!(modal(&ws, &vcx), ComposerModal::None);
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "context");
}

#[gpui::test]
fn dialogs_close_on_backdrop_root_escape_and_chat_switch(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    act(&ws, &mut vcx, AttachAction::OpenSnippets);
    vcx.simulate_click(point(px(3.0), px(300.0)), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(modal(&ws, &vcx), ComposerModal::None);

    let key = |k: &'static str| gpui::KeyDownEvent {
        keystroke: Keystroke::parse(k).expect("key"),
        is_held: false,
        prefer_character_input: false,
    };
    ws.update_in(&mut vcx, |ws, w, cx| {
        assert!(!ws.handle_composer_modal_key(&key("escape"), w, cx));
        assert!(!ws.dismiss_composer_modal(None, cx));
        ws.handle_attach_action(AttachAction::OpenSnippets, Some(w), cx);
        assert!(ws.handle_composer_modal_key(&key("a"), w, cx));
        assert_eq!(ws.workspace.composer.menu_ui.modal, ComposerModal::Snippets);
        assert!(ws.handle_composer_modal_key(&key("escape"), w, cx));
        assert_eq!(ws.workspace.composer.menu_ui.modal, ComposerModal::None);
    });

    act(&ws, &mut vcx, AttachAction::OpenUrl);
    ws.update_in(&mut vcx, |ws, w, cx| ws.start_new_chat(w, cx));
    vcx.run_until_parked();
    assert_eq!(modal(&ws, &vcx), ComposerModal::None);
}

#[gpui::test]
fn pickers_insert_folder_reference_and_refuse_non_images(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    // Real OS pickers stay closed under test guards.
    act(&ws, &mut vcx, AttachAction::Folder);
    act(&ws, &mut vcx, AttachAction::Images);
    assert!(!vcx.did_prompt_for_new_path());

    ws.update(&mut vcx, |ws, cx| {
        ws.pick_folder_with(|_| picked(&["/srv/my dir"]), cx);
    });
    vcx.run_until_parked();
    assert_eq!(draft(&ws, &vcx), "@folder:`/srv/my dir` ");

    ws.update(&mut vcx, |ws, cx| {
        ws.pick_images_with(|_| picked(&["/srv/notes.txt"]), cx);
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.composer.attachments.is_empty());
        let toast = ws.shell.toasts.last().expect("refused image toast");
        assert_eq!(toast.title, strings::DESKTOP_IMAGE_ATTACH_FAILED);
        assert_eq!(toast.message.as_deref(), Some("notes.txt"));
    });

    // A pick that resolves after switching chats is dropped.
    ws.update_in(&mut vcx, |ws, w, cx| {
        ws.pick_folder_with(|_| picked(&["/srv/late"]), cx);
        ws.start_new_chat(w, cx);
    });
    vcx.run_until_parked();
    assert!(!draft(&ws, &vcx).contains("late"));
}

#[gpui::test]
fn spellcheck_slot_offers_bounded_replacements_once(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    let at = AttachAction::OpenContext(point(px(5.0), px(6.0)));
    set_draft(&ws, &mut vcx, "teh cat");
    let on_input = |vcx: &mut VisualTestContext, f: &dyn Fn(&mut ComposerInput)| {
        ws.update(vcx, |ws, cx| ws.composer_input.update(cx, |i, _| f(i)));
    };
    let spelling = |vcx: &VisualTestContext| {
        ws.read_with(vcx, |ws, _| {
            ws.workspace.composer.menu_ui.context.spelling.clone()
        })
    };
    act(&ws, &mut vcx, at.clone());
    assert_eq!(spelling(&vcx), None);
    on_input(&mut vcx, &|i| {
        i.set_spellcheck(|word| match word {
            "teh" => (0..9).map(|n| format!("the{n}")).collect(),
            _ => Vec::new(),
        });
    });
    act(&ws, &mut vcx, at.clone());
    assert_eq!(spelling(&vcx), None, "correct word under the caret");

    // A caret right after the word still targets it.
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_cursor_offset(3, cx));
    });
    act(&ws, &mut vcx, at.clone());
    let hit = spelling(&vcx).expect("misspelled word");
    assert_eq!((hit.range.clone(), hit.word.as_str()), (0..3, "teh"));
    assert_eq!(hit.suggestions.len(), MAX_SPELLING_SUGGESTIONS);

    let row = vcx.debug_bounds("composer-spelling-0");
    assert!(row.is_some());
    let replace = AttachAction::ReplaceWord {
        range: hit.range,
        word: hit.word,
        replacement: "the".into(),
    };
    act(&ws, &mut vcx, replace.clone());
    act(&ws, &mut vcx, replace);
    assert_eq!(draft(&ws, &vcx), "the cat");
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "teh cat");

    on_input(&mut vcx, &|i| i.set_masked(true));
    act(&ws, &mut vcx, at);
    assert_eq!(spelling(&vcx), None);
}

#[gpui::test]
fn snippet_and_url_insert_exit_recall_with_single_undo(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input
            .update(cx, |i, _| i.prompt_history_mut().push("café"));
    });
    let browsing = |vcx: &VisualTestContext| {
        ws.read_with(vcx, |ws, cx| {
            ws.composer_input.read(cx).prompt_history().is_browsing()
        })
    };

    vcx.simulate_keystrokes("up");
    assert_eq!(draft(&ws, &vcx), "café");
    assert!(browsing(&vcx));
    // A no-op insertion keeps history browsing active.
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input
            .update(cx, |i, cx| assert!(!i.insert_undoable("", None, cx)));
    });
    assert!(browsing(&vcx));

    act(
        &ws,
        &mut vcx,
        AttachAction::InsertSnippet(PromptSnippet::CodeReview),
    );
    let want = format!("café\n{}", PromptSnippet::CodeReview.text());
    assert_eq!(draft(&ws, &vcx), want);
    assert!(!browsing(&vcx));
    vcx.simulate_keystrokes("down");
    assert_eq!(draft(&ws, &vcx), want);
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "café");

    set_draft(&ws, &mut vcx, "");
    vcx.simulate_keystrokes("up");
    assert!(browsing(&vcx));
    act(&ws, &mut vcx, AttachAction::OpenUrl);
    ws.update(&mut vcx, |ws, cx| {
        ws.rename_input
            .update(cx, |i, cx| i.set_text("https://example.com", cx));
    });
    act(&ws, &mut vcx, AttachAction::SubmitUrl);
    let want_url = "café @url:https://example.com ";
    assert_eq!(draft(&ws, &vcx), want_url);
    assert!(!browsing(&vcx));
    vcx.simulate_keystrokes("down");
    assert_eq!(draft(&ws, &vcx), want_url);
    undo(&mut vcx);
    assert_eq!(draft(&ws, &vcx), "café");
}

#[gpui::test]
fn url_dialog_starts_with_empty_undo_and_redo_after_empty_close(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open(cx);
    let rename_text = |vcx: &VisualTestContext| {
        ws.read_with(vcx, |ws, cx| ws.rename_input.read(cx).text().to_owned())
    };
    let sid = ws.update(&mut vcx, |ws, _| {
        let sid = ws.workspace.active_session_id.clone().unwrap_or_default();
        assert!(!sid.is_empty());
        if let Some(rec) = ws.workspace.sessions.get_mut(&sid) {
            rec.title = "Sprint notes".into();
        }
        sid
    });

    ws.update_in(&mut vcx, |ws, w, cx| {
        ws.begin_rename_session(&sid, w, cx);
    });
    vcx.run_until_parked();
    assert_eq!(rename_text(&vcx), "Sprint notes");
    chord(&mut vcx, "secondary-x");
    assert_eq!(rename_text(&vcx), "");
    ws.update_in(&mut vcx, |ws, w, cx| {
        ws.cancel_rename_session(Some(w), cx);
    });
    vcx.run_until_parked();

    act(&ws, &mut vcx, AttachAction::OpenUrl);
    undo(&mut vcx);
    assert_eq!(rename_text(&vcx), "");

    // Redo history left on an empty buffer is also cleared across reopen.
    vcx.simulate_input("x");
    assert_eq!(rename_text(&vcx), "x");
    undo(&mut vcx);
    assert_eq!(rename_text(&vcx), "");
    act(&ws, &mut vcx, AttachAction::CloseDialog);
    act(&ws, &mut vcx, AttachAction::OpenUrl);
    chord(&mut vcx, "secondary-shift-z");
    assert_eq!(rename_text(&vcx), "");
}
