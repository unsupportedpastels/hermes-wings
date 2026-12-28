//! Spellcheck lookup, main-thread wiring, and add-to-dictionary menu behavior.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

use gpui::{
    Entity, Keystroke, Modifiers, TestAppContext, VisualContext, VisualTestContext, point, px,
};
use wings_composer::context_menu::SpellingTarget;
use wings_composer::model::ComposerMenu;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

fn open_ws(cx: &mut TestAppContext) -> (Entity<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| {
        w.activate_window();
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        let mut ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx);
        ws.focus_composer(w, cx);
        ws
    });
    let ws = win.entity(cx).expect("workspace entity");
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (ws, vcx)
}

fn dispatch(ws: &Entity<WingsWorkspace>, vcx: &mut VisualTestContext, action: AttachAction) {
    ws.update_in(vcx, |ws, w, cx| {
        ws.handle_attach_action(action, Some(w), cx)
    });
    vcx.run_until_parked();
}

fn set_draft_end(ws: &Entity<WingsWorkspace>, vcx: &mut VisualTestContext, text: &str) {
    ws.update(vcx, |ws, cx| {
        ws.workspace.composer.text = text.into();
        ws.composer_input.update(cx, |i, cx| {
            i.set_text(text, cx);
            i.set_cursor_offset(text.len(), cx);
        });
    });
}

fn draft(ws: &Entity<WingsWorkspace>, vcx: &VisualTestContext) -> String {
    ws.read_with(vcx, |ws, cx| {
        let text = ws.composer_input.read(cx).text().to_owned();
        assert_eq!(ws.workspace.composer.text, text);
        text
    })
}

#[test]
fn spellcheck_lookup_and_add_helpers_enforce_guards_and_normalization() {
    let calls = Cell::new(0usize);
    let check = |w: &str, dict: &HashSet<String>| {
        calls.set(calls.get() + 1);
        if dict.contains(w) {
            None
        } else if w == "cafè" {
            Some(vec!["café".into()])
        } else {
            (w == "zzz").then(Vec::new)
        }
    };
    assert_eq!(
        lookup_spellcheck_word("cafè", false, || true, HashSet::new, check),
        None
    );
    assert_eq!(
        lookup_spellcheck_word("cafè", true, || false, HashSet::new, check),
        None
    );
    for bad in ["", "   ", "two words", "../etc", "123", "-x", "a_b", "a\nb"] {
        assert_eq!(
            lookup_spellcheck_word(bad, true, || true, HashSet::new, check),
            None
        );
    }
    assert_eq!(calls.get(), 0);

    let dict = || HashSet::from(["cafè".to_owned()]);
    assert_eq!(
        lookup_spellcheck_word("  cafè ", true, || true, HashSet::new, check),
        Some(vec!["café".into()])
    );
    assert_eq!(
        lookup_spellcheck_word("cafè", true, || true, dict, check),
        None
    );
    assert_eq!(
        lookup_spellcheck_word("hello", true, || true, HashSet::new, check),
        None
    );
    assert_eq!(
        lookup_spellcheck_word("zzz", true, || true, HashSet::new, check),
        Some(Vec::new())
    );
    assert_eq!(
        lookup_spellcheck_word("zzz", true, || false, HashSet::new, check),
        None
    );

    let added: RefCell<Vec<String>> = RefCell::default();
    let push = |w: &str| {
        added.borrow_mut().push(w.to_owned());
        true
    };
    assert!(!add_dictionary_word_with("cafè", false, false, push));
    assert!(!add_dictionary_word_with("cafè", true, true, push));
    let too_long = "a".repeat(spellcheck::MAX_DICTIONARY_WORD_LEN + 1);
    for bad in [
        "",
        " ",
        "two words",
        "../etc",
        "123",
        "-x",
        "a\nb",
        &too_long,
    ] {
        assert!(!add_dictionary_word_with(bad, true, false, push));
    }
    assert!(added.borrow().is_empty());
    assert!(add_dictionary_word_with("  cafè  ", true, false, push));
    assert!(add_dictionary_word_with("don't", true, false, push));
    assert!(!add_dictionary_word_with("ok", true, false, |_| false));
    assert_eq!(*added.borrow(), ["cafè", "don't"]);
}

#[gpui::test]
fn spellcheck_wiring_runs_on_main_thread_and_honors_state_preset_and_overrides(
    cx: &mut TestAppContext,
) {
    let (ws, mut vcx) = open_ws(cx);
    let main_tid = std::thread::current().id();
    let pos = point(px(5.0), px(6.0));
    set_draft_end(&ws, &mut vcx, "cafè");

    ws.update_in(&mut vcx, |ws, w, cx| {
        assert!(!ws.spellcheck_io_allowed());
        ws.handle_attach_action(AttachAction::OpenContext(pos), Some(w), cx);
        assert!(!ws.composer_input.read(cx).has_spellcheck());
    });

    let seen: Rc<RefCell<Vec<(ThreadId, String)>>> = Rc::default();
    let dict: Rc<RefCell<HashSet<String>>> = Rc::default();
    let wire = |vcx: &mut VisualTestContext, preset: Option<&str>| {
        let (seen, dict) = (Rc::clone(&seen), Rc::clone(&dict));
        ws.update(vcx, |ws, cx| {
            ws.options.state_preset = preset.map(str::to_owned);
            ws.ensure_composer_spellcheck_with(preset.is_none(), cx, move |gate| {
                Box::new(move |word| {
                    lookup_spellcheck_word(
                        word,
                        gate.get(),
                        || true,
                        || dict.borrow().clone(),
                        |w, d| {
                            seen.borrow_mut()
                                .push((std::thread::current().id(), w.into()));
                            if d.contains(w) {
                                None
                            } else if w == "cafè" {
                                Some(vec!["café".into()])
                            } else {
                                (w == "zzzz").then(Vec::new)
                            }
                        },
                    )
                })
            });
            ws.composer_input.read(cx).context_menu_state(pos, false)
        })
    };

    assert_eq!(wire(&mut vcx, Some("01-empty")).spelling, None);
    assert!(ws.read_with(&vcx, |ws, cx| !ws.composer_input.read(cx).has_spellcheck()));
    let hit = wire(&mut vcx, None).spelling.expect("spelling target");
    assert_eq!(
        (hit.range, hit.word, hit.suggestions),
        (0..5, "cafè".into(), vec!["café".into()])
    );
    assert_eq!(*seen.borrow(), vec![(main_tid, "cafè".into())]);
    assert!(ws.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).has_spellcheck()));

    // Zero-suggestion misspelling stays Some(vec![]); correct and custom words stay None.
    set_draft_end(&ws, &mut vcx, "zzzz");
    assert_eq!(
        wire(&mut vcx, None).spelling,
        Some(SpellingTarget {
            range: 0..4,
            word: "zzzz".into(),
            suggestions: Vec::new(),
        })
    );
    assert_eq!(wire(&mut vcx, Some("01-empty")).spelling, None);
    assert!(add_dictionary_word_with("zzzz", true, false, |w| dict
        .borrow_mut()
        .insert(w.into())));
    assert_eq!(wire(&mut vcx, None).spelling, None);
    set_draft_end(&ws, &mut vcx, "hello");
    assert_eq!(wire(&mut vcx, None).spelling, None);

    // Re-enabling state_preset closes the gate without calling the backend.
    set_draft_end(&ws, &mut vcx, "cafè");
    let before = seen.borrow().len();
    assert_eq!(wire(&mut vcx, Some("01-empty")).spelling, None);
    assert_eq!(seen.borrow().len(), before);

    // Adding the word suppresses subsequent suggestions; custom overrides stay intact.
    assert!(add_dictionary_word_with("cafè", true, false, |w| dict
        .borrow_mut()
        .insert(w.into())));
    assert_eq!(wire(&mut vcx, None).spelling, None);
    assert_eq!(seen.borrow().len(), before + 1);
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input
            .update(cx, |i, _| i.set_spellcheck(|_| vec!["override".into()]));
    });
    assert_eq!(
        wire(&mut vcx, None).spelling.expect("override").suggestions,
        ["override"]
    );

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let probe = std::env::temp_dir().join(format!(
        "wings-spell-wire-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    assert!(spellcheck::add_custom_word(&probe, "cafè").is_err());
    assert!(!probe.join(spellcheck::CUSTOM_DICTIONARY_FILE).exists());
}

#[gpui::test]
fn spellcheck_zero_suggestions_renders_add_row_while_none_and_legacy_empty_hide_both(
    cx: &mut TestAppContext,
) {
    let (ws, mut vcx) = open_ws(cx);
    let pos = point(px(5.0), px(6.0));
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| {
            i.set_spellcheck_optional(|word| match word {
                "zzzz" => Some(Vec::new()),
                "qqqq" => Some(vec!["qqqq".into(), " ".into(), "\x07".into()]),
                _ => None,
            });
        });
    });

    for word in ["zzzz", "qqqq"] {
        set_draft_end(&ws, &mut vcx, word);
        dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
        assert!(vcx.debug_bounds("composer-spelling-0").is_none());
        let add = vcx
            .debug_bounds("composer-spelling-add")
            .expect("add row for zero-suggestion misspelling");
        vcx.simulate_click(add.center(), Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            ws.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu),
            ComposerMenu::None
        );
        assert_eq!(draft(&ws, &vcx), word);
    }

    // Correct word (`None`) and masked input render neither suggestions nor Add row.
    set_draft_end(&ws, &mut vcx, "hello");
    dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
    assert!(vcx.debug_bounds("composer-spelling-0").is_none());
    assert!(vcx.debug_bounds("composer-spelling-add").is_none());

    set_draft_end(&ws, &mut vcx, "zzzz");
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| i.set_masked(true));
    });
    dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
    assert!(vcx.debug_bounds("composer-spelling-0").is_none());
    assert!(vcx.debug_bounds("composer-spelling-add").is_none());

    // Legacy `set_spellcheck` returning empty (or raw sentinel) stays `None` (no Add row).
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| {
            i.set_masked(false);
            i.set_spellcheck(|w| {
                if w == "nul" {
                    vec!["\0".into()]
                } else {
                    Vec::new()
                }
            });
        });
    });
    for word in ["zzzz", "nul"] {
        set_draft_end(&ws, &mut vcx, word);
        dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
        assert!(vcx.debug_bounds("composer-spelling-0").is_none());
        assert!(vcx.debug_bounds("composer-spelling-add").is_none());
    }
}

#[gpui::test]
fn spellcheck_menu_click_adds_word_and_replace_resets_prompt_history_once(cx: &mut TestAppContext) {
    let (ws, mut vcx) = open_ws(cx);
    let pos = point(px(5.0), px(6.0));
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| {
            i.set_spellcheck(|w| {
                if w == "cafè" {
                    vec!["café".into()]
                } else {
                    Vec::new()
                }
            });
            i.prompt_history_mut().push("cafè");
        });
    });
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    let browsing = |vcx: &VisualTestContext| {
        ws.read_with(vcx, |ws, cx| {
            ws.composer_input.read(cx).prompt_history().is_browsing()
        })
    };
    assert_eq!(draft(&ws, &vcx), "cafè");
    assert!(browsing(&vcx));

    // Clicking "Add to dictionary" closes the menu, keeps draft/recall, and refocuses.
    dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
    let add_row = vcx.debug_bounds("composer-spelling-add").expect("add row");
    vcx.simulate_click(add_row.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        ws.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu),
        ComposerMenu::None
    );
    assert_eq!(draft(&ws, &vcx), "cafè");
    assert!(browsing(&vcx));
    assert!(ws.update_in(&mut vcx, |ws, w, cx| {
        ws.composer_input.focus_handle(cx).is_focused(w)
    }));

    // No-op and mid-UTF-8 stale ReplaceWord keep recall active.
    let rep = |range, to: &str| AttachAction::ReplaceWord {
        range,
        word: "cafè".into(),
        replacement: to.into(),
    };
    for bad in [rep(0..5, "cafè"), rep(0..4, "café")] {
        dispatch(&ws, &mut vcx, bad);
        assert_eq!(draft(&ws, &vcx), "cafè");
        assert!(browsing(&vcx));
    }

    // Clicking the suggestion replaces UTF-8 text as one undoable edit and resets recall.
    dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
    let sug_row = vcx
        .debug_bounds("composer-spelling-0")
        .expect("suggestion row");
    vcx.simulate_click(sug_row.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(draft(&ws, &vcx), "café");
    assert!(!browsing(&vcx));
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    assert_eq!(draft(&ws, &vcx), "café");
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let win = vcx.window_handle();
    let key = Keystroke::parse_with_os("secondary-z", os).expect("undo");
    vcx.dispatch_keystroke(win, key);
    vcx.run_until_parked();
    assert_eq!(draft(&ws, &vcx), "cafè");

    // Masked composer hides spelling rows and ignores ReplaceWord.
    ws.update(&mut vcx, |ws, cx| {
        ws.composer_input.update(cx, |i, _| i.set_masked(true))
    });
    dispatch(&ws, &mut vcx, AttachAction::OpenContext(pos));
    assert!(vcx.debug_bounds("composer-spelling-0").is_none());
    assert!(vcx.debug_bounds("composer-spelling-add").is_none());
    dispatch(&ws, &mut vcx, rep(0..5, "café"));
    assert_eq!(draft(&ws, &vcx), "cafè");
}
