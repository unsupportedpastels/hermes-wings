use gpui::{Modifiers, TestAppContext};

use super::*;
use crate::agents::agent_card::tests::{agents_state, center, open};

fn section(id: &str) -> AgentSection {
    AgentSection {
        id: id.into(),
        name: id.to_uppercase(),
    }
}

/// alpha and beta plus gamma; beta is filed, gamma is pinned.
pub(crate) fn sectioned() -> SidebarState {
    let mut state = agents_state();
    state.agents.push(AgentCardModel {
        profile: "gamma".into(),
        display_name: "GAMMA".into(),
        ..AgentCardModel::default()
    });
    state.bots.sections = vec![section("work"), section("empty")];
    let facts = |pinned, section: Option<&str>| AgentFacts {
        pinned,
        section: section.map(str::to_owned),
        ..AgentFacts::default()
    };
    state.bots.facts = [
        ("alpha".to_owned(), facts(false, None)),
        ("beta".to_owned(), facts(false, Some("work"))),
        ("gamma".to_owned(), facts(true, None)),
    ]
    .into();
    state
}

fn drawn(state: &SidebarState) -> Vec<String> {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    lines(state, &Theme::light(), &handler)
        .into_iter()
        .map(|line| match line {
            AgentLine::Agent(a) => a.profile.clone(),
            AgentLine::Section(h) => format!("[{} {}]", h.label, h.count),
        })
        .collect()
}

#[test]
fn filed_agents_come_under_headings_and_pins_lead() {
    let mut state = sectioned();
    let rest = strings::BOTS_SECTIONS_UNASSIGNED;
    assert_eq!(
        drawn(&state),
        ["[WORK 1]", "beta", &format!("[{rest} 2]"), "gamma", "alpha"],
        "an empty section is not drawn"
    );
    state.bots.folded = [fold_key(None, Some("work"))].into();
    assert_eq!(drawn(&state)[..2], ["[WORK 1]", &format!("[{rest} 2]")]);
    state.hidden_agents = vec!["beta".into()];
    assert_eq!(
        drawn(&state),
        ["gamma", "alpha"],
        "nobody filed: no headings"
    );
    // A section this computer does not know files nobody.
    let mut state = sectioned();
    state.bots.sections.clear();
    assert_eq!(drawn(&state), ["gamma", "alpha", "beta"]);
}

#[test]
fn agents_move_only_within_their_section_and_pin() {
    let state = sectioned();
    let bots = &state.bots;
    assert!(!bots.same_run("alpha", "beta"));
    assert!(!bots.same_run("alpha", "gamma"));
    assert!(AgentBots::default().same_run("alpha", "beta"));
    assert_ne!(
        bots.run_key("local", "alpha"),
        bots.run_key("local", "beta")
    );
}

#[gpui::test]
fn a_heading_folds_by_mouse_and_keyboard(cx: &mut TestAppContext) {
    const HEADING: &str = "portal-agent-section-WORK";
    let (_, mut vcx, seen) = open(cx, sectioned(), Theme::light());
    let fold = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: None,
        profile: None,
        kind: ProfileMenuKind::FoldSection(fold_key(None, Some("work"))),
    });
    let spot = center(&mut vcx, HEADING);
    vcx.simulate_click(spot, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(seen.take(), std::slice::from_ref(&fold));
    // The press left focus on the heading; Enter answers on release.
    vcx.simulate_keystrokes("enter");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    vcx.run_until_parked();
    assert_eq!(seen.take(), [fold]);
}

#[test]
fn another_machines_agents_are_filed_the_same_way_under_their_own_folds() {
    let mut state = sectioned();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let shown = |state: &SidebarState| {
        let key = |a: &&'static str| (*a).to_owned();
        let agents = vec!["alpha", "beta", "gamma"];
        remote_lines(agents, key, "lab", state, &Theme::light(), &handler)
            .into_iter()
            .map(|line| match line {
                Line::Agent(a) => a.to_owned(),
                Line::Section(h) => format!("[{} {}]", h.label, h.count),
            })
            .collect::<Vec<_>>()
    };
    let rest = format!("[{} 2]", strings::BOTS_SECTIONS_UNASSIGNED);
    assert_eq!(shown(&state), ["[WORK 1]", "beta", &rest, "gamma", "alpha"]);
    state.bots.folded = [fold_key(None, Some("work"))].into();
    assert_eq!(
        shown(&state).len(),
        5,
        "this machine's fold is not that one's"
    );
    state.bots.folded = [fold_key(Some("lab"), Some("work"))].into();
    assert_eq!(shown(&state), ["[WORK 1]", &rest, "gamma", "alpha"]);
}
