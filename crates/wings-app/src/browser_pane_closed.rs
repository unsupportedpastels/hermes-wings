//! A chat can refer to the window address field without watching it twice.
use super::*;

pub(crate) fn inactive(b: &BrowserPaneState) -> BrowserPaneState {
    closed(
        b.url_input.clone(),
        b.bot_origins.clone(),
        b.always_external_links,
    )
}
pub(super) fn closed(
    url_input: gpui::Entity<ComposerInput>,
    bot_origins: view::OriginRegistry,
    always_external_links: bool,
) -> BrowserPaneState {
    BrowserPaneState {
        mode: RightPaneMode::Closed,
        pinned: false,
        always_external_links,
        width_px: DEFAULT_RIGHT_PANE_WIDTH,
        url_input,
        event_pump_task: None,
        _event_wake_tx: None,
        #[cfg(test)]
        native_drop_probe: None,
        host: PreviewWebViewHost::new().with_console_capture(true),
        bot_screen: bot_screen::BotScreenState::default(),
        requested_url: None,
        pending_open_url: None,
        restart: None,
        error: None,
        url_editing: false,
        url_invalid: false,
        last_synced_url: String::new(),
        last_bounds: Rc::new(Cell::new(None)),
        last_bg_theme: None,
        scope: None,
        native_view_configured: false,
        embed_origin_override: None,
        bot_origins,
        tools: Default::default(),
        resolve_copy_gen: 0,
        extras: Default::default(),
    }
}
