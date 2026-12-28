//! How a machine, an agent and a chat show their state.
use super::*;

#[test]
fn host_status_presentation_avatars_spinner_and_weights_match_portal() {
    use crate::agents::{host_status_presentation, render_agents_section, render_gateway_header};
    use crate::model::{AgentAvatarSpec, HostConnectionState, StatusIndicatorKind};
    use crate::rows::{BACKGROUND_GLYPH_PX, STATUS_SPINNER_PX, status_indicator_color};

    assert_eq!(STATUS_SPINNER_PX, 11.0);
    assert_eq!(BACKGROUND_GLYPH_PX, 11.0);

    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(
            host_status_presentation(HostConnectionState::Connected, &theme),
            (
                theme.status_success(),
                theme.text_primary(),
                strings::SHELL_GATEWAY_MENU_CONNECTED,
                "online",
            )
        );
        assert_eq!(
            host_status_presentation(HostConnectionState::Connecting, &theme),
            (
                theme.status_working(),
                theme.text_primary(),
                strings::SHELL_GATEWAY_MENU_CONNECTING,
                "pending",
            )
        );
        assert_eq!(
            host_status_presentation(HostConnectionState::Disconnected, &theme),
            (
                theme.sidebar_meta(),
                theme.sidebar_meta(),
                strings::SHELL_GATEWAY_MENU_OFFLINE,
                "offline",
            )
        );
        for status in [
            HostConnectionState::Connected,
            HostConnectionState::Connecting,
            HostConnectionState::Disconnected,
        ] {
            let _ = render_gateway_header("box".into(), status, true, &theme, &handler)
                .into_any_element();
        }

        assert_eq!(
            status_indicator_color(StatusIndicatorKind::Spinner, &theme),
            Some(theme.text_brand())
        );
        assert_eq!(
            status_indicator_color(StatusIndicatorKind::BackgroundGlyph, &theme),
            Some(theme.text_brand())
        );
    }

    let dark = Theme::dark();
    let mut state = full_fixture();
    state.host_status = HostConnectionState::Disconnected;
    state.agent_avatars.insert(
        "default".into(),
        AgentAvatarSpec {
            mask_id: Some("yellow".into()),
            emoji: Some("⚡".into()),
            ..AgentAvatarSpec::default()
        },
    );
    state.agent_avatars.insert(
        "reviewer".into(),
        AgentAvatarSpec {
            icon_name: Some("terminal".into()),
            mask_id: Some("violet".into()),
            ..AgentAvatarSpec::default()
        },
    );
    let mut root = render_sidebar(&state, &dark, |_, _, _| {});
    assert_eq!(
        root.style().text.font_family.as_deref(),
        Some(wings_ui::theme::FONT_BODY)
    );
    assert_eq!(root.style().text.font_weight, Some(Theme::weight_regular()));
    let _ = root.into_any_element();
    let _ = render_agents_section(&state, &dark, |_, _, _| {}).into_any_element();
}
