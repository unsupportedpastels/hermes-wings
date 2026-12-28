//! Consent state and action routing for rich embeds and inline preview widgets.
//!
//! State lives on the UI thread next to the renderer. Live frames are optional: without an
//! installed action handler the cards only offer actions that work natively.

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;

use gpui::{App, Window};
use wings_protocol::url_embeds::{EmbedDescriptor, EmbedProvider};

/// Most embeds remembered as individually loaded; the oldest are forgotten first.
pub const MAX_LOADED_EMBEDS: usize = 256;

/// When third-party embeds may load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EmbedMode {
    /// Show a placeholder until the user allows the embed or its provider.
    #[default]
    Ask,
    /// Load without asking.
    Always,
    /// Keep plain links.
    Off,
}

impl EmbedMode {
    /// Canonical persisted value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Always => "always",
            Self::Off => "off",
        }
    }

    /// Parses a persisted value, ignoring surrounding whitespace and ASCII case.
    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Ask, Self::Always, Self::Off]
            .into_iter()
            .find(|m| m.as_str().eq_ignore_ascii_case(raw.trim()))
    }
}

/// User intent emitted by embed and preview cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedAction {
    /// Load one embed for this session.
    Load(EmbedDescriptor),
    /// Always allow a provider; the handler should persist it.
    AllowProvider(EmbedProvider),
    /// Activate an inline HTML widget.
    ActivatePreview {
        key: String,
        file: String,
        initial_height: Option<u32>,
    },
}

/// Callback that mounts live frames and persists consent.
pub type EmbedActionHandler = Rc<dyn Fn(EmbedAction, &mut Window, &mut App)>;

/// Consent snapshot read while rendering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedTranscriptState {
    pub mode: EmbedMode,
    pub allowed: BTreeSet<EmbedProvider>,
    loaded: VecDeque<String>,
    open_menu: Option<String>,
}

impl EmbedTranscriptState {
    /// Marks one embed as loaded for this session.
    pub fn mark_loaded(&mut self, id: &str) {
        if self.is_loaded(id) {
            return;
        }
        if self.loaded.len() >= MAX_LOADED_EMBEDS {
            self.loaded.pop_front();
        }
        self.loaded.push_back(id.to_owned());
    }

    /// Returns `true` when this embed was individually loaded.
    pub fn is_loaded(&self, id: &str) -> bool {
        self.loaded.iter().any(|known| known == id)
    }

    /// Returns `true` when `descriptor` may contact its provider.
    pub fn is_consented(&self, descriptor: &EmbedDescriptor) -> bool {
        match self.mode {
            EmbedMode::Off => false,
            EmbedMode::Always => true,
            EmbedMode::Ask => {
                self.allowed.contains(&descriptor.provider) || self.is_loaded(&descriptor.id)
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<EmbedTranscriptState> = RefCell::default();
    static HANDLER: RefCell<Option<EmbedActionHandler>> = const { RefCell::new(None) };
}

/// Reads the current embed state.
pub fn with_embed_state<R>(f: impl FnOnce(&EmbedTranscriptState) -> R) -> R {
    STATE.with(|s| f(&s.borrow()))
}

/// Updates the current embed state (for example after loading preferences).
pub fn update_embed_state<R>(f: impl FnOnce(&mut EmbedTranscriptState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Installs or removes the live-frame handler. Cards show load controls only while one is set.
pub fn set_embed_action_handler(handler: Option<EmbedActionHandler>) {
    HANDLER.with(|h| *h.borrow_mut() = handler);
}

/// Returns `true` while a live-frame handler is installed.
pub fn live_frames_available() -> bool {
    HANDLER.with(|h| h.borrow().is_some())
}

/// Records consent, closes any open menu, and forwards `action` to the installed handler.
pub fn dispatch_embed_action(action: EmbedAction, window: &mut Window, cx: &mut App) {
    let Some(handler) = HANDLER.with(|h| h.borrow().clone()) else {
        return;
    };
    record_action(&action);
    handler(action, window, cx);
    window.refresh();
}

fn record_action(action: &EmbedAction) {
    update_embed_state(|s| {
        s.open_menu = None;
        match action {
            EmbedAction::Load(descriptor) => s.mark_loaded(&descriptor.id),
            EmbedAction::AllowProvider(provider) => {
                s.allowed.insert(*provider);
            }
            EmbedAction::ActivatePreview { .. } => {}
        }
    });
}

pub(crate) fn is_menu_open(key: &str) -> bool {
    with_embed_state(|s| s.open_menu.as_deref() == Some(key))
}

/// Returns `true` while any URL embed consent menu is open.
pub fn has_open_menu() -> bool {
    with_embed_state(|s| s.open_menu.is_some())
}

/// Closes any open URL embed consent menu, returning `true` if one was open.
pub fn dismiss_menu() -> bool {
    update_embed_state(|s| s.open_menu.take().is_some())
}

/// Opens the menu for `key`, or closes whichever menu is open.
pub fn set_menu(key: Option<&str>, window: &mut Window) {
    update_embed_state(|s| s.open_menu = key.map(str::to_owned));
    window.refresh();
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_protocol::url_embeds::detect_embed;

    #[test]
    fn consent_follows_mode_provider_and_individual_loads() {
        let video = detect_embed("https://youtu.be/dQw4w9WgXcQ").expect("video");
        let other = detect_embed("https://vimeo.com/1").expect("vimeo");
        let mut s = EmbedTranscriptState::default();
        assert_eq!(s.mode, EmbedMode::Ask);
        assert!(!s.is_consented(&video));
        s.mark_loaded(&video.id);
        assert!(s.is_consented(&video) && !s.is_consented(&other));
        s.allowed.insert(EmbedProvider::Vimeo);
        assert!(s.is_consented(&other));
        s.mode = EmbedMode::Off;
        assert!(!s.is_consented(&video) && !s.is_consented(&other));
        s = EmbedTranscriptState {
            mode: EmbedMode::Always,
            ..Default::default()
        };
        assert!(s.is_consented(&video));
    }

    #[test]
    fn loaded_embeds_are_bounded_and_deduplicated() {
        let mut s = EmbedTranscriptState::default();
        for i in 0..MAX_LOADED_EMBEDS + 3 {
            s.mark_loaded(&format!("vimeo:{i}"));
            s.mark_loaded(&format!("vimeo:{i}"));
        }
        assert_eq!(s.loaded.len(), MAX_LOADED_EMBEDS);
        assert!(!s.is_loaded("vimeo:2") && s.is_loaded("vimeo:3"));
    }

    #[test]
    fn modes_round_trip_and_actions_record_consent() {
        for mode in [EmbedMode::Ask, EmbedMode::Always, EmbedMode::Off] {
            assert_eq!(EmbedMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(EmbedMode::parse(" OFF "), Some(EmbedMode::Off));
        assert_eq!(EmbedMode::parse("never"), None);

        record_action(&EmbedAction::AllowProvider(EmbedProvider::Spotify));
        assert!(with_embed_state(|s| s
            .allowed
            .contains(&EmbedProvider::Spotify)));
        assert!(!live_frames_available());
        set_embed_action_handler(Some(Rc::new(|_, _, _| {})));
        assert!(live_frames_available());
        set_embed_action_handler(None);
        update_embed_state(|s| *s = EmbedTranscriptState::default());
    }
}
