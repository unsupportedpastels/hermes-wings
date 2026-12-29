//! Native composer: editor, attachments, deferred pickers, docked fade, and voice button.

mod approvals_chip;
pub mod attach_menu;
pub mod attachments;
pub mod caret_blink;
pub mod code_editor;
pub mod connection_notice;
pub mod context_menu;
pub mod draft;
pub mod edit_menu;
mod emoji;
mod help_hint;
mod hint_cycle;
mod names;
mod restored_draft;
pub use emoji::EmojiIndex;
pub use view::completion_popover::EmojiNames;
pub mod history_ghost;
mod history_redact;
pub mod input;
mod input_element;
mod input_keys;
mod input_link_pill;
pub mod local_models;
mod menu_nav;
pub mod menus;
pub mod model;
pub(crate) mod model_search;
mod more_menu;
pub mod ref_catalog;
pub(crate) mod ref_display;
pub mod refs;
pub mod reply_bar;
pub mod session_titles;
pub(crate) mod status_stack;
mod status_stack_subagents;
mod status_stack_subagents_model;
pub(crate) mod steer_input;
mod suggestion_hint;
mod toolbar;
pub mod view;
mod voice_glow;
mod voice_menu;
pub mod voice_ui;

pub use connection_notice::ConnectionNotice;
pub use history_ghost::{HistoryGhost, HistoryGhostState, PromptHistoryCache};
pub use input::{ComposerInput, ComposerInputEvent};
pub use reply_bar::{REPLY_ICON, ReplyTarget, ReplyTo, ReplyToAuthor};
pub use status_stack::tasks::running as running_tasks;
pub use status_stack_subagents_model::{SubagentAction, SubagentStackState};
pub use view::render_flat_composer_edge;
pub use wings_ui::{capture_hide_caret, set_capture_hide_caret};

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-composer";

/// Returns the crate identifier and its wired protocol/design layer markers.
pub fn wiring_summary() -> (&'static str, &'static str, &'static str) {
    let _ = (
        wings_tokens::CRATE_NAME,
        wings_icons::CRATE_NAME,
        wings_i18n::CRATE_NAME,
    );
    (CRATE_NAME, wings_protocol::CRATE_NAME, wings_ui::CRATE_NAME)
}

pub(crate) mod live_key {
    use std::cell::RefCell;
    use std::rc::Rc;
    #[cfg(test)]
    use std::rc::Weak;

    use gpui::{App, KeyDownEvent, Window};

    use crate::menus::TriggerBounds;
    pub(crate) use crate::menus::model_picker::model_picker_p2::live::LiveKeyState;
    use crate::model::{ActionHandler, ComposerAction, ComposerState, ModelOption};

    pub(crate) type SharedLiveKeyState = Rc<RefCell<LiveKeyState>>;

    thread_local! {
        static FRAME_LIVE_KEY: RefCell<Option<SharedLiveKeyState>> = const { RefCell::new(None) };
        #[cfg(test)]
        static BOUND_LIVE_KEYS: RefCell<Option<Vec<Weak<RefCell<LiveKeyState>>>>> =
            const { RefCell::new(None) };
    }

    pub(crate) struct FrameLiveKeyGuard(Option<SharedLiveKeyState>);
    impl Drop for FrameLiveKeyGuard {
        fn drop(&mut self) {
            let _ = FRAME_LIVE_KEY.try_with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }

    pub(crate) fn enter_frame_live_key(live: Option<&SharedLiveKeyState>) -> FrameLiveKeyGuard {
        FrameLiveKeyGuard(FRAME_LIVE_KEY.with(|slot| slot.replace(live.cloned())))
    }

    #[cfg(test)]
    struct BoundKeysGuard(Option<Vec<Weak<RefCell<LiveKeyState>>>>);
    #[cfg(test)]
    impl Drop for BoundKeysGuard {
        fn drop(&mut self) {
            BOUND_LIVE_KEYS.with(|b| *b.borrow_mut() = self.0.take());
        }
    }

    #[cfg(test)]
    pub(crate) fn capture_bound_live_keys<R>(
        f: impl FnOnce() -> R,
    ) -> (R, Vec<Weak<RefCell<LiveKeyState>>>) {
        let guard = BoundKeysGuard(BOUND_LIVE_KEYS.with(|b| b.replace(Some(Vec::new()))));
        let out = f();
        let keys = BOUND_LIVE_KEYS
            .with(|b| b.borrow_mut().take())
            .unwrap_or_default();
        drop(guard);
        (out, keys)
    }

    /// Builds a `KeyDownEvent` handler driving search typing, editing shortcuts,
    /// `Up`/`Down`, `Enter`, and staged `Escape` for the model picker.
    pub(crate) fn model_menu_key_handler(
        state: &ComposerState,
        ordered: &[&ModelOption],
        handler: &ActionHandler,
        sink: Option<TriggerBounds>,
    ) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
        let raw = Rc::clone(handler);
        let noop: ActionHandler = Rc::new(|_, _, _| {});
        let (gate, allowed) = crate::model_search::wrap_guarded(sink.as_ref(), &noop);
        let (guarded, fired) = crate::model_search::wrap_guarded(sink.as_ref(), handler);
        let pair = sink
            .as_ref()
            .map(|s| s.model_search().options().guarded_pair(handler));
        let live = FRAME_LIVE_KEY
            .with(|slot| slot.borrow().clone())
            .unwrap_or_else(|| Rc::new(RefCell::new(LiveKeyState::from_ordered(state, ordered))));
        #[cfg(test)]
        BOUND_LIVE_KEYS.with(|b| {
            if let Some(list) = b.borrow_mut().as_mut() {
                list.push(Rc::downgrade(&live));
            }
        });
        move |event, window, cx| {
            let ks = &event.keystroke;
            let m = ks.modifiers;
            let is_escape = ks.key == "escape"
                && !m.platform
                && !m.control
                && !m.alt
                && !m.shift
                && !m.function;
            let search_focused = sink
                .as_ref()
                .is_some_and(|s| s.model_search_focused(window, cx));
            if search_focused
                && (sink
                    .as_ref()
                    .is_some_and(|s| s.model_search_composing(window, cx))
                    || !crate::model_search::is_forwarded_picker_key(ks))
            {
                return;
            }
            if sink
                .as_ref()
                .is_some_and(|s| s.model_search().child_owns_keys())
            {
                return;
            }
            if !is_escape {
                if search_focused
                    && sink
                        .as_ref()
                        .is_some_and(|s| s.model_search_filter_stale(window, cx))
                {
                    cx.stop_propagation();
                    return;
                }
                allowed.set(false);
                gate(ComposerAction::MoveModelCursor(0), window, cx);
                if !allowed.get() {
                    if live.borrow().handles_key(ks) {
                        cx.stop_propagation();
                    }
                    return;
                }
            }
            let stepped = live.borrow_mut().step_actions(ks, sink.as_ref());
            if let Some((first, second, restore)) = stepped {
                cx.stop_propagation();
                let done = match (&pair, second) {
                    // Staging a custom pick clears its query. Keep the owner
                    // check on the follow-up without looking up the cleared row.
                    (Some(send), Some(next)) => send(first, next, window, cx),
                    (_, Some(next)) => {
                        raw(first, window, cx);
                        raw(next, window, cx);
                        true
                    }
                    (_, None) if is_escape => {
                        raw(first, window, cx);
                        true
                    }
                    (_, None) => {
                        fired.set(false);
                        guarded(first, window, cx);
                        fired.get()
                    }
                };
                if done && restore {
                    raw(ComposerAction::Focus, window, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod one_line_rows_tests;

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{Keystroke, Modifiers};
    use wings_ui::Theme;

    use super::{CRATE_NAME, wiring_summary};
    use crate::live_key::capture_bound_live_keys;
    use crate::menus::{TriggerBounds, render_model_menu};
    use crate::model::{ComposerAction as CA, ComposerMenu, ComposerState, ModelOption};
    use crate::view::{apply_action_model_open, render_composer, render_composer_with_bounds};

    #[test]
    fn composer_stub_wires_allowed_layers() {
        assert_eq!(wiring_summary(), (CRATE_NAME, "wings-protocol", "wings-ui"));
    }

    fn key(k: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::none(),
            key: k.to_owned(),
            key_char: (k.len() == 1).then(|| k.to_owned()),
        }
    }

    fn picker_state(selected_first: bool) -> ComposerState {
        ComposerState {
            open_menu: ComposerMenu::Model,
            model_id: if selected_first {
                "p1/fast".into()
            } else {
                String::new()
            },
            available_models: vec![
                ModelOption {
                    id: "p1/fast".into(),
                    display_name: "Fast One".into(),
                    provider: "p1".into(),
                    context_label: "128k".into(),
                    is_selected: selected_first,
                    badge: None,
                },
                ModelOption {
                    id: "p2/pro".into(),
                    display_name: "Pro Two".into(),
                    provider: "p2".into(),
                    context_label: "200k".into(),
                    is_selected: false,
                    badge: None,
                },
            ],
            ..ComposerState::default()
        }
    }

    #[test]
    fn same_frame_model_key_handlers_share_live_state_and_sync_filters() {
        let theme = Theme::dark();
        let sink = TriggerBounds::new();
        let state = picker_state(true);

        let (root, keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&state, None, &sink, &theme, |_, _, _| {})
        });
        assert_eq!(keys.len(), 2);
        let on_key = keys[0].upgrade().unwrap();
        let capture_key = keys[1].upgrade().unwrap();
        let sink_key = sink.model_live_key().unwrap();
        assert!(Rc::ptr_eq(&on_key, &capture_key) && Rc::ptr_eq(&on_key, &sink_key));
        // sink + on_key_down + capture_key_down + 3 local handles (no frame TLS leak).
        assert_eq!(Rc::strong_count(&on_key), 6);

        assert_eq!(
            capture_key.borrow_mut().step(&key("f"), Some(&sink)),
            Some((CA::SetModelFilter("f".into()), false))
        );
        assert_eq!(
            on_key.borrow_mut().step(&key("a"), Some(&sink)),
            Some((CA::SetModelFilter("fa".into()), false))
        );
        assert_eq!(on_key.borrow().snapshot(), ("fa", true, true, true));
        assert!(sink.model_has_active());

        // Non-matching filter on capture_key propagates has_results=false and active_dirty=true.
        assert_eq!(
            capture_key.borrow_mut().step(&key("z"), Some(&sink)),
            Some((CA::SetModelFilter("faz".into()), false))
        );
        assert_eq!(on_key.borrow().snapshot(), ("faz", false, true, false));
        assert!(!sink.model_has_active());
        assert_eq!(
            on_key.borrow_mut().step(&key("down"), Some(&sink)),
            Some((CA::MoveModelCursor(1), false))
        );
        let (act, restore) = on_key
            .borrow_mut()
            .step(&key("enter"), Some(&sink))
            .unwrap();
        assert_eq!((act.clone(), restore), (CA::SelectActiveModel, false));
        apply_action_model_open(&sink, &act, true);
        assert!(sink.is_model_open() && !sink.model_has_active());

        // Next render allocates a distinct per-frame LiveKeyState; closed menu drops it.
        drop(root);
        let (_root2, keys2) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&state, None, &sink, &theme, |_, _, _| {})
        });
        assert_eq!(keys2.len(), 2);
        let frame2 = keys2[0].upgrade().unwrap();
        assert!(Rc::ptr_eq(&frame2, &keys2[1].upgrade().unwrap()));
        assert!(!Rc::ptr_eq(&on_key, &frame2));

        // Without TriggerBounds, capture_key_down and on_key_down still share one LiveKeyState.
        let (_plain, plain_keys) =
            capture_bound_live_keys(|| render_composer(&state, &theme, |_, _, _| {}));
        assert_eq!(plain_keys.len(), 2);
        let plain_on = plain_keys[0].upgrade().unwrap();
        assert!(Rc::ptr_eq(&plain_on, &plain_keys[1].upgrade().unwrap()));
        let (_solo, solo_keys) =
            capture_bound_live_keys(|| render_model_menu(&state, &theme, |_, _, _| {}));
        assert_eq!(solo_keys.len(), 1);
        assert!(!Rc::ptr_eq(&plain_on, &solo_keys[0].upgrade().unwrap()));

        // SetModelProviderFilter and ClearModelFilters update model_has_active and shared state.
        let unsel = picker_state(false);
        let (_u_root, u_keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&unsel, None, &sink, &theme, |_, _, _| {})
        });
        let u_live = u_keys[0].upgrade().unwrap();
        assert!(!sink.model_has_active());
        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("p2".into())), true);
        assert!(sink.model_has_active());
        assert_eq!(u_live.borrow().snapshot(), ("", true, true, true));
        apply_action_model_open(&sink, &CA::ClearModelFilters, true);
        assert!(!sink.model_has_active());
        assert_eq!(u_live.borrow().snapshot(), ("", true, true, false));
        let (act, restore) = u_live
            .borrow_mut()
            .step(&key("enter"), Some(&sink))
            .unwrap();
        assert_eq!((act.clone(), restore), (CA::SelectActiveModel, false));
        apply_action_model_open(&sink, &act, true);
        assert!(sink.is_model_open());

        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("p2".into())), true);
        let (act, restore) = u_live
            .borrow_mut()
            .step(&key("enter"), Some(&sink))
            .unwrap();
        assert_eq!((act.clone(), restore), (CA::SelectActiveModel, true));
        apply_action_model_open(&sink, &act, true);
        assert!(!sink.is_model_open() && sink.model_live_key().is_none());

        // Missing provider clears model_has_active on selected catalog; ClearModelFilters restores it.
        let mut filtered = picker_state(true);
        filtered.model_filter = "fast".into();
        let (_f_root, f_keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&filtered, None, &sink, &theme, |_, _, _| {})
        });
        let f_live = f_keys[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("p2".into())), true);
        assert!(!sink.model_has_active());
        assert_eq!(f_live.borrow().snapshot(), ("fast", false, true, false));
        apply_action_model_open(&sink, &CA::SetModelFilter(String::new()), true);
        assert!(sink.model_has_active());
        apply_action_model_open(
            &sink,
            &CA::SetModelProviderFilter(Some("none".into())),
            true,
        );
        assert!(!sink.model_has_active());
        apply_action_model_open(&sink, &CA::ClearModelFilters, true);
        assert!(sink.model_has_active());
        assert_eq!(f_live.borrow().snapshot(), ("", true, true, true));

        let closed = ComposerState::default();
        let _ = render_composer_with_bounds(&closed, None, &sink, &theme, |_, _, _| {});
        assert!(sink.model_live_key().is_none());
    }

    #[test]
    fn model_search_and_live_key_span_full_searchable_catalog() {
        let theme = Theme::dark();
        let sink = TriggerBounds::new();
        let mk = |id: &str, display: &str, provider: &str, is_selected: bool| ModelOption {
            id: id.into(),
            display_name: display.into(),
            provider: provider.into(),
            context_label: String::new(),
            is_selected,
            badge: None,
        };
        let feat = mk("agg/feat", "Featured Alpha", "Agg", false);
        let pinned = mk("agg/pin", "Pinned Active", "Agg", true);
        let hidden = mk("agg/hidden", "Hidden Zenith", "Agg", false);
        let other = mk("alt/deep", "Deep Beta", "Alt", false);
        let full = vec![feat.clone(), pinned.clone(), hidden.clone(), other.clone()];

        let mut state = ComposerState {
            open_menu: ComposerMenu::Model,
            model_id: "agg/pin".into(),
            available_models: vec![feat.clone(), pinned.clone()],
            searchable_models: full.clone(),
            ..ComposerState::default()
        };
        fn ids(s: &ComposerState) -> Vec<&str> {
            s.filtered_models().iter().map(|m| m.id.as_str()).collect()
        }
        // Idle and whitespace-only queries stay on the featured shortlist (+ pinned active).
        assert_eq!(ids(&state), ["agg/feat", "agg/pin"]);
        state.model_filter = "   ".into();
        assert_eq!(ids(&state), ["agg/feat", "agg/pin"]);
        // Provider filter popover uses idle shortlist when idle, full catalog while searching.
        assert_eq!(
            crate::menus::model_picker::distinct_provider_counts(state.model_pool(), None).len(),
            1
        );
        // Non-empty query searches the full catalog and skips the non-matching pinned active model.
        state.model_filter = "zenith".into();
        assert_eq!(ids(&state), ["agg/hidden"]);
        state.model_filter = "deep".into();
        assert_eq!(ids(&state), ["alt/deep"]);
        assert_eq!(
            crate::menus::model_picker::distinct_provider_counts(state.model_pool(), None).len(),
            2
        );

        // Selecting a non-featured active match succeeds via searchable_models.
        assert!(state.apply_action(CA::SelectActiveModel));
        assert_eq!(state.model_id, "alt/deep");
        assert_eq!(state.model_display, "Deep Beta");
        assert!(state.model_filter.is_empty());
        assert_eq!(state.open_menu, ComposerMenu::None);
        assert!(state.searchable_models[3].is_selected);
        assert!(!state.available_models[1].is_selected);

        // LiveKeyState tracks has_results/has_active across full catalog even with 0 idle matches.
        let empty_idle = ComposerState {
            open_menu: ComposerMenu::Model,
            available_models: Vec::new(),
            searchable_models: full,
            ..ComposerState::default()
        };
        assert!(ids(&empty_idle).is_empty());
        let (_root, keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&empty_idle, None, &sink, &theme, |_, _, _| {})
        });
        let live = keys[0].upgrade().unwrap();
        assert_eq!(live.borrow().snapshot(), ("", false, false, false));
        assert!(!sink.model_has_active());

        for ch in ["z", "e", "n"] {
            let _ = live.borrow_mut().step(&key(ch), Some(&sink));
        }
        assert_eq!(live.borrow().snapshot(), ("zen", true, true, true));
        assert!(sink.model_has_active());

        // Clearing back to empty reverts has_results/has_active to the empty idle shortlist.
        for _ in 0..3 {
            let _ = live.borrow_mut().step(&key("backspace"), Some(&sink));
        }
        assert_eq!(live.borrow().snapshot(), ("", false, true, false));
        assert!(!sink.model_has_active());
        let (act, restore) = live.borrow_mut().step(&key("enter"), Some(&sink)).unwrap();
        assert_eq!((act.clone(), restore), (CA::SelectActiveModel, false));
        apply_action_model_open(&sink, &act, true);
        assert!(sink.is_model_open());

        // Whitespace query stays on idle shortlist; matching query allows Enter to close.
        let _ = live.borrow_mut().step(&key(" "), Some(&sink));
        assert_eq!(live.borrow().snapshot(), (" ", false, true, false));
        let _ = live.borrow_mut().step(&key("z"), Some(&sink));
        assert_eq!(live.borrow().snapshot(), (" z", true, true, true));
        let (act, restore) = live.borrow_mut().step(&key("enter"), Some(&sink)).unwrap();
        assert_eq!((act.clone(), restore), (CA::SelectActiveModel, true));
        apply_action_model_open(&sink, &act, true);
        assert!(!sink.is_model_open());

        // Empty searchable_models retains fallback to available_models.
        let mut legacy = ComposerState {
            open_menu: ComposerMenu::Model,
            available_models: vec![feat],
            model_filter: "alpha".into(),
            ..ComposerState::default()
        };
        assert_eq!(ids(&legacy), ["agg/feat"]);
        legacy.model_filter = "zenith".into();
        assert!(ids(&legacy).is_empty());
    }

    #[test]
    fn shared_model_id_selection_in_searchable_does_not_check_or_activate_other_provider() {
        let theme = Theme::dark();
        let sink = TriggerBounds::new();
        let mk = |provider: &str, display: &str| ModelOption {
            id: "shared/m".into(),
            display_name: display.into(),
            provider: provider.into(),
            context_label: String::new(),
            is_selected: false,
            badge: None,
        };
        let other_feat = mk("Other", "Shared Other");
        let agg_hidden = mk("Agg", "Shared Agg");
        let mut state = ComposerState {
            open_menu: ComposerMenu::Model,
            available_models: vec![other_feat.clone()],
            searchable_models: vec![other_feat.clone(), agg_hidden.clone()],
            model_filter: "shared agg".into(),
            ..ComposerState::default()
        };
        let hits = state.ordered_filtered_models();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].provider, "Agg");
        assert!(state.apply_action(CA::SelectActiveModel));
        assert_eq!(state.model_id, "shared/m");
        assert_eq!(state.model_display, "Shared Agg");
        assert!(!state.available_models[0].is_selected);
        assert!(!state.searchable_models[0].is_selected);
        assert!(state.searchable_models[1].is_selected);
        assert!(state.has_explicit_model_selection());

        // Re-opening idle must NOT mark or highlight Other/shared as selected/active.
        state.open_menu = ComposerMenu::Model;
        let idle = state.ordered_filtered_models();
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].provider, "Other");
        let has_exp = !state.model_id.is_empty() && state.has_explicit_model_selection();
        assert!(!state.is_model_selected(idle[0]));
        assert!(!state.is_model_selected_with(idle[0], has_exp));
        assert_eq!(state.active_model_index_in(&idle), None);
        assert_eq!(state.active_model_action(), None);

        // LiveKeyState stays inactive on idle (and after typing then clearing search).
        let (_root, keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&state, None, &sink, &theme, |_, _, _| {})
        });
        let live = keys[0].upgrade().unwrap();
        assert_eq!(live.borrow().snapshot(), ("", true, false, false));
        assert!(!sink.model_has_active());
        let _ = live.borrow_mut().step(&key("s"), Some(&sink));
        assert_eq!(live.borrow().snapshot(), ("s", true, true, true));
        let _ = live.borrow_mut().step(&key("backspace"), Some(&sink));
        assert_eq!(live.borrow().snapshot(), ("", true, true, false));
        assert!(!sink.model_has_active());

        // Searching "shared" marks only Agg/shared selected, never Other/shared.
        state.model_filter = "shared".into();
        let both = state.ordered_filtered_models();
        assert_eq!(both.len(), 2);
        let flags: Vec<(&str, bool)> = both
            .iter()
            .map(|m| {
                (
                    m.provider.as_str(),
                    state.is_model_selected_with(m, has_exp),
                )
            })
            .collect();
        assert_eq!(flags, [("Other", false), ("Agg", true)]);
    }

    #[test]
    fn toggle_model_filter_syncs_same_frame_escape_and_noop_filters_preserve_dirty() {
        use crate::model::EffortLevel;

        let theme = Theme::dark();
        let sink = TriggerBounds::new();

        // Click opening the filter popover makes same-frame Escape close it without double-toggling.
        let mut state = picker_state(true);
        state.model_filter = "fa".into();
        state.model_filter_selected = true;
        let (_root, keys) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&state, None, &sink, &theme, |_, _, _| {})
        });
        let live = keys[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::ToggleModelFilter, true);
        assert!(sink.is_model_open() && sink.model_live_key().is_some());
        assert_eq!(live.borrow().snapshot(), ("fa", true, false, true));

        let (esc1, r1) = live.borrow_mut().step(&key("escape"), Some(&sink)).unwrap();
        assert_eq!((esc1.clone(), r1), (CA::ToggleModelFilter, false));
        // Echoing step's ToggleModelFilter through handler must not toggle filter_open back on.
        apply_action_model_open(&sink, &esc1, true);
        let (esc2, r2) = live.borrow_mut().step(&key("escape"), Some(&sink)).unwrap();
        assert_eq!((esc2, r2), (CA::DismissMenu, true));

        // Closing via click (filter trigger or search box) clears filter_open and selected state.
        let mut open_filter = picker_state(true);
        (
            open_filter.model_filter,
            open_filter.model_filter_selected,
            open_filter.model_filter_open,
        ) = ("fa".into(), true, true);
        let (_r2, k2) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&open_filter, None, &sink, &theme, |_, _, _| {})
        });
        let l2 = k2[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::ToggleModelFilter, true);
        assert_eq!(
            l2.borrow_mut().step(&key("backspace"), Some(&sink)),
            Some((CA::SetModelFilter("f".into()), false))
        );
        let mut empty_open = picker_state(true);
        empty_open.model_filter_open = true;
        let (_r3, k3) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&empty_open, None, &sink, &theme, |_, _, _| {})
        });
        let l3 = k3[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::ToggleModelFilter, true);
        assert_eq!(
            l3.borrow_mut().step(&key("escape"), Some(&sink)),
            Some((CA::DismissMenu, true))
        );

        // No-op provider and clear filters reset filter_open/selected but leave active_dirty false.
        let mut prov = picker_state(true);
        prov.model_provider_filter = Some("p1".into());
        (prov.model_filter_open, prov.model_filter_selected) = (true, true);
        let (_r4, k4) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&prov, None, &sink, &theme, |_, _, _| {})
        });
        let l4 = k4[0].upgrade().unwrap();
        apply_action_model_open(
            &sink,
            &CA::SetModelProviderFilter(Some(" p1 ".into())),
            true,
        );
        assert_eq!(l4.borrow().snapshot(), ("", true, false, true));
        assert_eq!(
            prov.select_model_action_for(prov.ordered_filtered_models()[0]),
            CA::SelectModelFrom {
                provider: "p1".into(),
                id: "p1/fast".into()
            },
        );
        assert_eq!(
            l4.borrow_mut().step(&key("enter"), Some(&sink)),
            Some((CA::DismissMenu, true))
        );
        let (_r5, k5) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&prov, None, &sink, &theme, |_, _, _| {})
        });
        let l5 = k5[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("p1".into())), true);
        assert_eq!(
            l5.borrow_mut().step(&key("escape"), Some(&sink)),
            Some((CA::DismissMenu, true))
        );

        let mut clean = picker_state(true);
        clean.model_filter_open = true;
        let (_r6, k6) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&clean, None, &sink, &theme, |_, _, _| {})
        });
        let l6 = k6[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::ClearModelFilters, true);
        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("   ".into())), true);
        assert_eq!(l6.borrow().snapshot(), ("", true, false, true));
        assert_eq!(
            clean.select_model_action_for(clean.ordered_filtered_models()[0]),
            CA::SelectModelFrom {
                provider: "p1".into(),
                id: "p1/fast".into()
            },
        );
        assert_eq!(
            l6.borrow_mut().step(&key("enter"), Some(&sink)),
            Some((CA::DismissMenu, true))
        );

        // When model_cursor is set, same-provider filter clears it so active_dirty becomes true.
        let mut cursored = picker_state(true);
        cursored.model_provider_filter = Some("p1".into());
        cursored.model_cursor = Some(0);
        let (_r7, k7) = capture_bound_live_keys(|| {
            render_composer_with_bounds(&cursored, None, &sink, &theme, |_, _, _| {})
        });
        let l7 = k7[0].upgrade().unwrap();
        apply_action_model_open(&sink, &CA::SetModelProviderFilter(Some("p1".into())), true);
        assert_eq!(l7.borrow().snapshot(), ("", true, true, true));

        // OpenModelSettings and other closing actions clear both model_open and model_live_key.
        for act in [
            CA::OpenModelSettings,
            CA::OpenVoiceSettings,
            CA::Submit,
            CA::Stop,
            CA::AttachFile,
            CA::DropFiles(Vec::new()),
            CA::SelectEffort(EffortLevel::High),
        ] {
            let _ = render_composer_with_bounds(&clean, None, &sink, &theme, |_, _, _| {});
            assert!(sink.is_model_open() && sink.model_live_key().is_some());
            apply_action_model_open(&sink, &act, true);
            assert!(
                !sink.is_model_open() && sink.model_live_key().is_none(),
                "act={act:?}"
            );
        }
    }
}
