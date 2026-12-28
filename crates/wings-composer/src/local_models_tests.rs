use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Context, IntoElement, Render, TestAppContext, VisualTestContext, Window};

use super::*;
use crate::menus::MenuAnchor;
use crate::menus::model_picker_sub::build_model_menu_surface_at;
use crate::model::ModelOption;

struct Host {
    state: ComposerState,
    sent: Rc<RefCell<Vec<ComposerAction>>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sent = Rc::clone(&self.sent);
        let handler: ActionHandler = Rc::new(move |a, _, _| sent.borrow_mut().push(a));
        let anchor = MenuAnchor::InPlace;
        build_model_menu_surface_at(
            &self.state,
            &[],
            anchor,
            None,
            None,
            &Theme::dark(),
            &handler,
        )
    }
}

fn download(name: &str, percent: Option<u8>, paused: bool) -> LocalDownload {
    LocalDownload {
        id: name.into(),
        name: name.into(),
        percent,
        paused,
    }
}

fn state() -> ComposerState {
    let gemma = ModelOption {
        id: "gemma".into(),
        display_name: "Gemma".into(),
        provider: "Local".into(),
        context_label: String::new(),
        is_selected: false,
        badge: None,
    };
    let mut state = ComposerState {
        available_models: vec![gemma],
        ..ComposerState::default()
    };
    let picker = &mut state.model_picker;
    picker.available_slugs = vec![LOCAL_PROVIDER.into()];
    picker.slug_grouped = true;
    picker.p2.local.downloads = vec![download("Qwen 8B", Some(40), false)];
    state
}

type Sent = Rc<RefCell<Vec<ComposerAction>>>;

fn show(cx: &mut TestAppContext, state: ComposerState) -> (Sent, &mut VisualTestContext) {
    let sent = Sent::default();
    let given = Rc::clone(&sent);
    let (_, cx) = cx.add_window_view(|_, _| Host { state, sent: given });
    (sent, cx)
}

#[test]
fn a_download_follows_the_search_and_the_provider() {
    let mut state = state();
    assert_eq!(shown_downloads(&state).len(), 1);
    state.model_filter = "qWEN".into();
    assert_eq!(shown_downloads(&state).len(), 1);
    state.model_filter = "gemma".into();
    assert!(shown_downloads(&state).is_empty());
    state.model_filter.clear();
    state.model_provider_filter = Some("nous".into());
    assert!(shown_downloads(&state).is_empty());
    state.model_provider_filter = Some(LOCAL_PROVIDER.into());
    assert_eq!(shown_downloads(&state).len(), 1);
}

#[gpui::test]
fn a_download_is_listed_but_cannot_be_picked(cx: &mut TestAppContext) {
    let (sent, cx) = show(cx, state());
    let row = cx.debug_bounds("composer-local-download").expect("row");
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    assert!(sent.borrow().is_empty());
    assert!(cx.debug_bounds("composer-local-setup").is_none());
}

/// The first download has no provider yet to stand under.
#[gpui::test]
fn the_first_download_shows_in_an_empty_picker(cx: &mut TestAppContext) {
    let mut state = state();
    state.available_models.clear();
    state.model_picker.available_slugs.clear();
    let (_, cx) = show(cx, state);
    assert!(cx.debug_bounds("composer-local-download").is_some());
    assert!(cx.debug_bounds("composer-model-empty").is_none());
}

#[gpui::test]
fn the_offer_opens_the_setup_page(cx: &mut TestAppContext) {
    let mut state = state();
    state.model_picker.p2.local.offer = Some("Gemma fits this machine".into());
    let (sent, cx) = show(cx, state);
    let row = cx.debug_bounds("composer-local-setup").expect("row");
    assert!((f32::from(row.size.height) - (OFFER_H_PX - 1.0)).abs() < 0.5);
    cx.simulate_click(row.center(), gpui::Modifiers::none());
    let open = PickerAction::ReconnectProvider(LOCAL_PROVIDER.into());
    assert_eq!(*sent.borrow(), [ComposerAction::Picker(open)]);
}

/// Desktop gives the list 30% of the window, so a few downloads show without scrolling.
#[gpui::test]
fn a_long_list_takes_its_share_of_the_window(cx: &mut TestAppContext) {
    let mut state = state();
    let names = (0..30).map(|i| format!("Model {i}"));
    state.model_picker.p2.local.downloads = names.map(|n| download(&n, Some(1), false)).collect();
    let (_, cx) = show(cx, state);
    let window = cx.update(|window, _| f32::from(window.viewport_size().height));
    let list = cx.debug_bounds("composer-model-list").expect("list");
    assert!((f32::from(list.size.height) - window * 0.3).abs() < 1.0);
}
