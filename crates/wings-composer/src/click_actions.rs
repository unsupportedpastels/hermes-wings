//! Binds clicks in the composer to its actions, and lists the bound ones for tests.
use std::rc::Rc;

use gpui::{App, ClickEvent, Window};

use super::ComposerAction;

/// Shared callback wrapper used internally by composer view builders.
pub(crate) type ActionHandler = Rc<dyn Fn(ComposerAction, &mut Window, &mut App)>;

#[cfg(test)]
std::thread_local! {
    static BOUND_CLICK_ACTIONS: std::cell::RefCell<Option<Vec<ComposerAction>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn record_click_actions<T>(f: impl FnOnce() -> T) -> (T, Vec<ComposerAction>) {
    struct Reset(Option<Vec<ComposerAction>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let _ = BOUND_CLICK_ACTIONS.try_with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let prev = BOUND_CLICK_ACTIONS.with(|slot| slot.replace(Some(Vec::new())));
    let _reset = Reset(prev);
    let out = f();
    let actions = BOUND_CLICK_ACTIONS.with(|slot| slot.borrow_mut().take().unwrap_or_default());
    (out, actions)
}

/// Builds a GPUI click handler that dispatches `action` to `handler`.
pub(crate) fn on_click_action(
    handler: &ActionHandler,
    action: ComposerAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    #[cfg(test)]
    BOUND_CLICK_ACTIONS.with(|slot| {
        if let Some(actions) = slot.borrow_mut().as_mut() {
            actions.push(action.clone());
        }
    });
    let handler = Rc::clone(handler);
    move |_, window, cx| {
        cx.stop_propagation();
        handler(action.clone(), window, cx);
    }
}
