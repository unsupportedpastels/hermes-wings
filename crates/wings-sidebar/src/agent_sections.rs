//! Sections the user files agents into, and the order agents are listed in.
//!
//! A section is drawn inside the machine it has agents on, in the saved order, with everything
//! unfiled last (`agent-sections.ts`, `portal-agent-groups.tsx:828-868`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, FocusHandle, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use super::{agent_order, render_section_count_pill};
use crate::model::{
    AgentCardModel, ProfileMenuAction, ProfileMenuKind, SidebarAction, SidebarActionHandler,
    SidebarState,
};
use crate::waiting;
use wings_protocol::core::elsewhere::Attention;

/// `.portal-agent-section > .portal-section-header { padding-block: 0.375rem 0.25rem }`.
const HEADER_TOP_PX: f32 = 6.0;
const HEADER_BOTTOM_PX: f32 = 4.0;
const HEADER_GAP_PX: f32 = 4.0;
const FOCUS_RING_PX: f32 = 2.0;
/// Stands for the agents no section holds.
const UNFILED: &str = "";

/// A section the user made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentSection {
    pub id: String,
    pub name: String,
}

/// Bot Mode settings of one agent, as its card and menu need them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentFacts {
    pub pinned: bool,
    pub section: Option<String>,
    pub screen_auto_open: bool,
    pub has_recent_chat: bool,
    /// The group chats it is in.
    pub groups: Vec<String>,
}

/// Bot Mode state the sidebar draws from. Empty until the gateway has described its agents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentBots {
    pub facts: HashMap<String, AgentFacts>,
    /// Trimmed roster descriptions keyed by profile (or encoded fleet key) from `profiles.list`.
    pub descriptions: HashMap<String, String>,
    /// In display order.
    pub sections: Vec<AgentSection>,
    /// Folded sections, as [`fold_key`] names them.
    pub folded: HashSet<String>,
    pub activity_notes: bool,
}

/// Names one machine's copy of a section; `None` is the unfiled rest.
pub fn fold_key(machine: Option<&str>, section: Option<&str>) -> String {
    let machine = agent_order::machine_order_key(machine);
    format!("{machine}\n{}", section.unwrap_or(UNFILED))
}

impl AgentBots {
    /// The section `profile` is filed in, if that section exists.
    pub fn section_of(&self, profile: &str) -> Option<&AgentSection> {
        let id = self.facts.get(profile)?.section.as_deref()?;
        self.sections.iter().find(|s| s.id == id)
    }

    fn is_pinned(&self, profile: &str) -> bool {
        self.facts.get(profile).is_some_and(|f| f.pinned)
    }

    /// Agents move among those that share a section and a pin.
    pub(crate) fn same_run(&self, a: &str, b: &str) -> bool {
        self.is_pinned(a) == self.is_pinned(b)
            && self.section_of(a).map(|s| &s.id) == self.section_of(b).map(|s| &s.id)
    }

    /// Names the run `profile` moves within on `machine`.
    pub(crate) fn run_key(&self, machine: &str, profile: &str) -> String {
        let section = self.section_of(profile).map_or(UNFILED, |s| s.id.as_str());
        format!("{machine}\n{section}\n{}", self.is_pinned(profile))
    }
}

/// One line of the machine's agent list.
pub(crate) enum Line<T> {
    Section(Box<SectionHeader>),
    Agent(T),
}

pub(crate) type AgentLine<'a> = Line<&'a AgentCardModel>;

/// The connected machine's visible agents: saved order, pinned first.
pub(crate) fn listed(state: &SidebarState) -> Vec<&AgentCardModel> {
    let key = agent_order::machine_order_key(state.connection_id.as_deref());
    let saved = state.agent_order_by_machine.get(&key).map(Vec::as_slice);
    let mut agents = agent_order::sort_agents_with_order(state.visible_agents(), saved);
    agents.sort_by_key(|a| !state.bots.is_pinned(&a.profile));
    agents
}

/// [`listed`] split under section headings. With no agent filed there are no headings.
pub(crate) fn lines<'a>(
    state: &'a SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<AgentLine<'a>> {
    let machine = state.connection_id.as_deref();
    split(
        listed(state),
        |a| a.profile.clone(),
        machine,
        state,
        theme,
        handler,
    )
}

/// The same for another machine's `agents`, whose settings are filed under `key`. Pins lead.
pub(crate) fn remote_lines<T: Copy>(
    mut agents: Vec<T>,
    key: impl Fn(&T) -> String,
    machine: &str,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<Line<T>> {
    agents.sort_by_key(|a| !state.bots.is_pinned(&key(a)));
    split(agents, key, Some(machine), state, theme, handler)
}

fn split<T: Copy>(
    agents: Vec<T>,
    key_of: impl Fn(&T) -> String,
    machine: Option<&str>,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<Line<T>> {
    let bots = &state.bots;
    let filed = |a: &T| bots.section_of(&key_of(a)).map(|s| s.id.as_str());
    if !agents.iter().any(|a| filed(a).is_some()) {
        return agents.into_iter().map(Line::Agent).collect();
    }
    let mut out = Vec::with_capacity(agents.len() + bots.sections.len() + 1);
    for section in bots.sections.iter().map(Some).chain([None]) {
        let id = section.map(|s| s.id.as_str());
        let members: Vec<T> = agents.iter().copied().filter(|a| filed(a) == id).collect();
        if members.is_empty() {
            continue;
        }
        let key = fold_key(machine, id);
        let open = state.is_searching() || !bots.folded.contains(&key);
        let label = section.map_or(strings::BOTS_SECTIONS_UNASSIGNED, |s| s.name.as_str());
        out.push(Line::Section(Box::new(SectionHeader {
            key,
            label: SharedString::from(label.to_owned()),
            count: members.len(),
            open,
            waits: (!open)
                .then(|| waiting::among(state, members.iter().map(&key_of)))
                .flatten(),
            fixed: state.is_searching(),
            theme: *theme,
            handler: Rc::clone(handler),
        })));
        if open {
            out.extend(members.into_iter().map(Line::Agent));
        }
    }
    out
}

/// A section's heading; it folds the section.
#[derive(IntoElement)]
pub(crate) struct SectionHeader {
    key: String,
    label: SharedString,
    count: usize,
    pub(crate) open: bool,
    /// What an agent folded away in here waits for.
    waits: Option<Attention>,
    /// A search holds every section open.
    fixed: bool,
    theme: Theme,
    handler: SidebarActionHandler,
}

impl RenderOnce for SectionHeader {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = SharedString::from(format!("portal-agent-section-{}", self.key));
        let focus = window.use_keyed_state(id.clone(), cx, |_, cx| -> FocusHandle {
            cx.focus_handle().tab_index(0).tab_stop(true)
        });
        let focus = focus.read(cx).clone();
        let theme = self.theme;
        let ink = theme.sidebar_label();
        let chevron = if self.open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let selector = format!("portal-agent-section-{}", self.label);
        let waiting_id = format!("portal-agent-section-waiting-{}", self.label);
        let name = match self.waits {
            Some(waits) => format!("{}, {}", self.label, waiting::wording(waits)).into(),
            None => self.label.clone(),
        };
        let title = div()
            .id(id)
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(self.open)
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(HEADER_GAP_PX))
            .min_h(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .text_color(ink)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                    .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                    .font_weight(Theme::weight_regular())
                    .child(self.label),
            );
        let title = if self.fixed {
            title
        } else {
            let (hover, ring) = (theme.text_secondary(), theme.focus_ring());
            let (handler, key) = (self.handler, self.key);
            title
                .track_focus(&focus)
                .cursor_pointer()
                .hover(move |s| s.text_color(hover))
                .focus_visible(move |s| s.border(px(FOCUS_RING_PX)).border_color(ring))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let fold = ProfileMenuAction {
                        connection_id: None,
                        profile: None,
                        kind: ProfileMenuKind::FoldSection(key.clone()),
                    };
                    handler(SidebarAction::ProfileMenu(fold), window, cx);
                })
                .child(icon(chevron, spacing::PORTAL_SIDEBAR_LABEL_GLYPH, ink))
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .pt(px(HEADER_TOP_PX))
            .pb(px(HEADER_BOTTOM_PX))
            .pl(px(spacing::PORTAL_SIDEBAR_MACHINE_PAD))
            .pr(px(HEADER_GAP_PX))
            .child(title)
            .children(self.waits.map(|a| waiting::dot(a, waiting_id, &theme)))
            .child(render_section_count_pill(self.count, &theme))
    }
}

#[cfg(test)]
#[path = "agent_sections_tests.rs"]
mod tests;
