use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};

use super::*;
use crate::agents::agent_card::tests::{Host, agents_state, center, open};
use crate::context_menu::gateway_menu::{ProfileMenuAction, ProfileMenuKind};
use crate::model::SidebarSection;
use crate::waiting::tests::signal;

const HEADER: &str = "sidebar-hidden-agents-header";
const DOT: &str = "sidebar-hidden-agents-dot";
const BETA: &str = "sidebar-hidden-row-beta";

fn hidden(attention: &[(&str, Attention)]) -> SidebarState {
    let mut state = agents_state();
    state.hidden_agents = vec!["alpha".into(), "beta".into()];
    let attention = attention.iter().map(|(k, a)| ((*k).to_owned(), *a));
    state.agent_attention = attention.collect();
    state
}

fn edit(
    window: &WindowHandle<Host>,
    vcx: &mut VisualTestContext,
    change: impl FnOnce(&mut SidebarState),
) {
    window
        .update(vcx, |host, _, cx| {
            change(&mut host.state);
            cx.notify();
        })
        .unwrap();
    vcx.run_until_parked();
}

fn unfold(state: &mut SidebarState) {
    state.bots.folded.insert(HIDDEN_TRAY_OPEN.to_owned());
}

#[gpui::test]
fn a_waiting_hidden_agent_shows_however_the_sidebar_is_folded(cx: &mut TestAppContext) {
    let state = hidden(&[("beta", Attention::Input)]);
    let (window, mut vcx, _) = open(cx, state, Theme::dark());
    assert!(vcx.debug_bounds(DOT).is_some(), "folded tray");
    assert!(vcx.debug_bounds(BETA).is_none(), "starts folded");
    edit(&window, &mut vcx, |s| {
        s.collapsed_sections.insert(SidebarSection::Agents);
    });
    assert!(vcx.debug_bounds(DOT).is_some(), "agents section folded");
    // The tray keeps the sidebar's foot however long the list above it is.
    let tray = vcx.debug_bounds(TRAY_ID).unwrap();
    assert_eq!(tray.bottom(), px(900.0));
    assert_eq!(tray.left(), px(spacing::PORTAL_SIDEBAR_GUTTER));
    edit(&window, &mut vcx, |s| s.agent_attention.clear());
    assert!(vcx.debug_bounds(HEADER).is_some() && vcx.debug_bounds(DOT).is_none());
    edit(&window, &mut vcx, |s| s.hidden_agents.clear());
    assert!(vcx.debug_bounds(HEADER).is_none());
}

#[gpui::test]
fn the_heading_folds_by_pointer_and_keyboard(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, hidden(&[]), Theme::light());
    let at = center(&mut vcx, HEADER);
    vcx.simulate_click(at, Modifiers::none());
    let folds = |seen: &[SidebarAction]| {
        let fold = |a: &&SidebarAction| {
            matches!(a, SidebarAction::ProfileMenu(m)
                if m.kind == ProfileMenuKind::FoldSection(HIDDEN_TRAY_OPEN.to_owned()))
        };
        seen.iter().filter(fold).count()
    };
    assert_eq!(folds(&seen.borrow()), 1);
    vcx.simulate_keystrokes("enter");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    assert_eq!(folds(&seen.borrow()), 2);
}

#[gpui::test]
fn rows_open_the_agent_and_show_puts_it_back(cx: &mut TestAppContext) {
    let mut state = hidden(&[("beta", Attention::Approval)]);
    unfold(&mut state);
    let (_, mut vcx, seen) = open(cx, state, Theme::dark());
    let alpha = vcx.debug_bounds("sidebar-hidden-row-alpha").unwrap();
    let beta = vcx.debug_bounds(BETA).unwrap();
    assert!(beta.top() < alpha.top(), "the one that waits comes first");
    assert_eq!(beta.size.height, px(40.0));
    vcx.simulate_click(beta.center(), Modifiers::none());
    let show = center(&mut vcx, "sidebar-hidden-show-beta");
    vcx.simulate_mouse_move(show, None, Modifiers::none());
    vcx.simulate_click(show, Modifiers::none());
    assert_eq!(
        *seen.borrow(),
        [
            SidebarAction::SelectAgent("beta".into()),
            SidebarAction::SetAgentHidden("beta".into(), false)
        ]
    );
}

#[test]
fn urgent_agents_lead_and_quiet_ones_keep_their_order() {
    let order = |attention: &[(&str, Attention)]| {
        let agents = hidden_agents(&hidden(attention));
        agents.into_iter().map(|a| a.key).collect::<Vec<_>>()
    };
    assert_eq!(order(&[]), ["alpha", "beta"]);
    assert_eq!(order(&[("beta", Attention::Unread)]), ["beta", "alpha"]);
    assert_eq!(
        order(&[("alpha", Attention::Running), ("beta", Attention::Failed)]),
        ["beta", "alpha"]
    );
}

#[gpui::test]
fn a_waiting_agents_row_opens_the_chat_that_waits_unless_it_is_a_bot(cx: &mut TestAppContext) {
    let mut state = hidden(&[("beta", Attention::Input)]);
    state.attention_chats = [("beta".to_owned(), signal("s7"))].into();
    unfold(&mut state);
    let (window, mut vcx, seen) = open(cx, state, Theme::dark());
    let beta = vcx.debug_bounds(BETA).unwrap().center();
    vcx.simulate_click(beta, Modifiers::none());
    let chat = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: None,
        profile: Some("beta".into()),
        kind: ProfileMenuKind::OpenChat("s7".into()),
    });
    assert_eq!(seen.take(), [chat]);
    edit(&window, &mut vcx, |s| {
        for agent in &mut s.agents {
            agent.is_bot = true;
        }
    });
    vcx.simulate_click(beta, Modifiers::none());
    assert_eq!(seen.take(), [SidebarAction::SelectAgent("beta".into())]);
}
