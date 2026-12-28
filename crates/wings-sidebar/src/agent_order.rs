//! Custom per-machine agent ordering, GPUI drag-and-drop wiring, and disclosure caret state.
//!
//! Mirrors `apps/desktop/src/store/portal-agent-order.ts` and
//! `apps/desktop/src/app/chat/sidebar/portal/portal-agent-groups.tsx`.

use std::any::Any;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AppContext, Context, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Window, div,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;

use super::AGENT_CARD_BORDER_PX;
use crate::model::{AgentCardModel, SidebarAction, SidebarActionHandler, SidebarState};

/// Fallback storage key used for untagged/local machine pools (`portal-agent-order.ts:15-19`).
pub const AGENT_ORDER_LOCAL_KEY: &str = "local";
/// Maximum number of distinct machine keys retained when sanitizing persisted agent order.
pub const MAX_AGENT_ORDER_MACHINES: usize = 256;
/// Maximum number of agent profile slugs retained per machine when sanitizing persisted order.
pub const MAX_AGENT_ORDER_ENTRIES: usize = 256;
/// Opacity applied to the floating [`AgentDragGhost`] preview chip.
pub const AGENT_DRAG_GHOST_OPACITY: f32 = 0.85;

/// Drag payload attached to an agent card while reordering within its machine group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentDragPayload {
    /// The run of agents it may move within: one machine, section and pin state.
    pub machine_key: String,
    /// Profile slug of the dragged agent card.
    pub profile: String,
    /// Display label shown inside [`AgentDragGhost`].
    pub label: String,
}

/// Floating ghost chip rendered by GPUI while dragging an agent card.
pub struct AgentDragGhost {
    label: SharedString,
    theme: Theme,
}

impl Render for AgentDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        agent_drag_ghost_surface(self.label.clone(), &self.theme)
    }
}

/// Builds the styled [`AgentDragGhost`] surface using `wings-tokens` and [`Theme`] only.
pub fn agent_drag_ghost_surface(label: SharedString, theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_START))
        .py(px(spacing::PORTAL_SPACE_COMPACT))
        .rounded(px(radius::PORTAL_SIDEBAR_AGENT_RADIUS))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .opacity(AGENT_DRAG_GHOST_OPACITY)
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .debug_selector(|| "portal-agent-drag-ghost".to_owned())
        .child(label)
}

/// Returns the trimmed `connection_id`, or [`AGENT_ORDER_LOCAL_KEY`] (`"local"`) when empty/absent.
pub fn machine_order_key(connection_id: Option<&str>) -> String {
    match connection_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_owned(),
        None => AGENT_ORDER_LOCAL_KEY.to_owned(),
    }
}

fn clean_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.contains('\0') && !trimmed.chars().any(char::is_control))
        .then_some(trimmed)
}

/// Sanitizes a per-machine agent order map: trims keys/entries, drops empty or control-character
/// values, deduplicates preserving first-seen order, omits empty lists, and caps deterministically
/// at [`MAX_AGENT_ORDER_MACHINES`] keys and [`MAX_AGENT_ORDER_ENTRIES`] entries per key.
pub fn sanitize_agent_order_map(
    map: &HashMap<String, Vec<String>>,
) -> HashMap<String, Vec<String>> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut ordered_keys: Vec<&String> = map.keys().collect();
    ordered_keys.sort_by_key(|k| (k.trim() != k.as_str(), k.as_str()));
    for raw_key in ordered_keys {
        let Some(clean_key) = clean_token(raw_key) else {
            continue;
        };
        let list = grouped.entry(clean_key.to_owned()).or_default();
        let mut seen: HashSet<String> = list.iter().cloned().collect();
        for raw_entry in &map[raw_key] {
            if list.len() >= MAX_AGENT_ORDER_ENTRIES {
                break;
            }
            if let Some(entry) = clean_token(raw_entry)
                && seen.insert(entry.to_owned())
            {
                list.push(entry.to_owned());
            }
        }
    }
    grouped
        .into_iter()
        .filter(|(_, entries)| !entries.is_empty())
        .take(MAX_AGENT_ORDER_MACHINES)
        .collect()
}

/// Splices `from_id` onto `to_id`'s index (downward drag lands after target), matching
/// `portal-agent-order.ts:73-86`. Returns `keys` unchanged when either ID is missing or equal.
pub fn reorder_agent_list(keys: &[String], from_id: &str, to_id: &str) -> Vec<String> {
    let Some(from) = keys.iter().position(|k| k == from_id) else {
        return keys.to_vec();
    };
    let Some(to) = keys.iter().position(|k| k == to_id) else {
        return keys.to_vec();
    };
    if from == to {
        return keys.to_vec();
    }
    let mut next = keys.to_vec();
    let moved = next.remove(from);
    next.insert(to, moved);
    next
}

/// Splices `next_visible_keys` back into `current`, keeping hidden/filtered-out entries in their
/// original slots and preventing duplicate IDs (`portal-agent-order.ts:214-229`).
pub fn merge_visible_order(
    current: &[String],
    visible_keys: &[String],
    next_visible_keys: &[String],
) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::with_capacity(current.len() + visible_keys.len());
    let mut all: Vec<String> = Vec::with_capacity(current.len() + visible_keys.len());
    for key in current.iter().chain(visible_keys.iter()) {
        if seen.insert(key.as_str()) {
            all.push(key.clone());
        }
    }
    let mut replacement_seen: HashSet<&str> = HashSet::with_capacity(next_visible_keys.len());
    let replacements: Vec<&str> = next_visible_keys
        .iter()
        .map(String::as_str)
        .filter(|key| seen.contains(key) && replacement_seen.insert(*key))
        .collect();
    let mut index = 0;
    all.into_iter()
        .map(|key| {
            if replacement_seen.contains(key.as_str()) {
                let next = replacements
                    .get(index)
                    .copied()
                    .map(str::to_owned)
                    .unwrap_or(key);
                index += 1;
                next
            } else {
                key
            }
        })
        .collect()
}

pub(crate) fn agent_display_label(card: &AgentCardModel) -> &str {
    let trimmed = card.display_name.trim();
    if trimmed.is_empty() {
        card.profile.as_str()
    } else {
        trimmed
    }
}

/// Sorts `agents` with custom-ordered profiles first by rank and unordered profiles alphabetically
/// after by display name (tie-breaking by profile slug), matching `portal-agent-order.ts:121-170`.
pub fn sort_agents_with_order<'a>(
    mut agents: Vec<&'a AgentCardModel>,
    order: Option<&[String]>,
) -> Vec<&'a AgentCardModel> {
    let rank: HashMap<&str, usize> =
        order
            .into_iter()
            .flatten()
            .enumerate()
            .fold(HashMap::new(), |mut acc, (idx, key)| {
                acc.entry(key.as_str()).or_insert(idx);
                acc
            });
    agents.sort_by(
        |a, b| match (rank.get(a.profile.as_str()), rank.get(b.profile.as_str())) {
            (Some(ar), Some(br)) => ar.cmp(br),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => agent_display_label(a)
                .to_ascii_lowercase()
                .cmp(&agent_display_label(b).to_ascii_lowercase())
                .then_with(|| a.profile.cmp(&b.profile)),
        },
    );
    agents
}

/// Returns `true` when `payload` belongs to `target_machine_key` and targets a different profile.
pub fn can_drop_agent_payload(
    payload: &AgentDragPayload,
    target_machine_key: &str,
    target_profile: &str,
) -> bool {
    payload.machine_key == target_machine_key && payload.profile != target_profile
}

/// Resolves the trailing disclosure chevron icon for an agent card.
///
/// Mirrors `portal-agent-groups.tsx:260` (omit disclosure when there is no rendered body to fold)
/// and `portal-sidebar-motion.ts:198` (`useCaretFlip`: `scaleY(-1)` when expanded -> `ChevronUp`,
/// `scaleY(1)` when collapsed -> `ChevronDown`, matching `render_gateway_header`).
pub const fn agent_chevron_icon(foldable: bool, expanded: bool) -> Option<Icon> {
    if !foldable {
        None
    } else if expanded {
        Some(Icon::ChevronUp)
    } else {
        Some(Icon::ChevronDown)
    }
}

/// Resting `(pad_y, pad_l, pad_r)` compensating GPUI's `1px` border against CSS inset outline.
#[cfg(test)]
pub(crate) const fn agent_card_padding() -> (f32, f32, f32) {
    (
        spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK - AGENT_CARD_BORDER_PX,
        spacing::PORTAL_SIDEBAR_AGENT_PAD_START - AGENT_CARD_BORDER_PX,
        spacing::PORTAL_SIDEBAR_AGENT_PAD_END - 8.0 - AGENT_CARD_BORDER_PX,
    )
}

/// Applies the `2px` focus-ring drop outline with `-1px` padding compensation so the card does not
/// shift during `drag_over` (`portal-agent-groups.tsx:201-205`).
pub(crate) fn apply_agent_drag_over_style(
    style: StyleRefinement,
    ring_color: Hsla,
    pad_y: f32,
    pad_l: f32,
    pad_r: f32,
) -> StyleRefinement {
    style
        .border_2()
        .border_color(ring_color)
        .py(px((pad_y - AGENT_CARD_BORDER_PX).max(0.0)))
        .pl(px((pad_l - AGENT_CARD_BORDER_PX).max(0.0)))
        .pr(px((pad_r - AGENT_CARD_BORDER_PX).max(0.0)))
}

/// Attaches GPUI `on_drag`, `can_drop`, `drag_over`, and `on_drop` reorder handlers to `card`.
pub(crate) fn attach_agent_card_dnd(
    card: Stateful<Div>,
    machine_key: &str,
    run_key: &str,
    agent: &AgentCardModel,
    (pad_y, pad_l, pad_r): (f32, f32, f32),
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let payload = AgentDragPayload {
        machine_key: run_key.to_owned(),
        profile: agent.profile.clone(),
        label: agent_display_label(agent).to_owned(),
    };
    let ghost_theme = *theme;
    let ring_color = theme.focus_ring();
    let check_run = run_key.to_owned();
    let check_profile = agent.profile.clone();
    let (drop_machine, drop_run) = (machine_key.to_owned(), run_key.to_owned());
    let drop_profile = agent.profile.clone();
    let drop_handler = Rc::clone(handler);

    card.on_drag(payload, move |drag, _, _, cx| {
        let label = SharedString::from(drag.label.clone());
        cx.new(|_| AgentDragGhost {
            label,
            theme: ghost_theme,
        })
    })
    .can_drop(move |value: &dyn Any, _, _| {
        value
            .downcast_ref::<AgentDragPayload>()
            .is_some_and(|drag| can_drop_agent_payload(drag, &check_run, &check_profile))
    })
    .drag_over::<AgentDragPayload>(move |style, _, _, _| {
        apply_agent_drag_over_style(style, ring_color, pad_y, pad_l, pad_r)
    })
    .on_drop::<AgentDragPayload>(move |drag, window, cx| {
        if can_drop_agent_payload(drag, &drop_run, &drop_profile) {
            drop_handler(
                SidebarAction::ReorderAgent {
                    machine_key: drop_machine.clone(),
                    from_profile: drag.profile.clone(),
                    to_profile: drop_profile.clone(),
                },
                window,
                cx,
            );
        }
    })
}

pub(crate) fn apply_toggle_agent(state: &mut SidebarState, profile: &str) -> bool {
    if state.is_searching() {
        return state.close_filter_menu();
    }
    if !state.collapsed_agents.remove(profile) {
        state.collapsed_agents.insert(profile.to_owned());
    }
    state.close_filter_menu();
    true
}

pub(crate) fn apply_reorder_agent(
    state: &mut SidebarState,
    machine_key: &str,
    from_profile: &str,
    to_profile: &str,
) -> bool {
    let key = machine_order_key(Some(machine_key));
    if key != machine_order_key(state.connection_id.as_deref())
        || !state.bots.same_run(from_profile, to_profile)
    {
        return false;
    }
    let current = state.agent_order_by_machine.get(&key).map(Vec::as_slice);
    let visible_keys: Vec<String> = sort_agents_with_order(state.visible_agents(), current)
        .into_iter()
        .map(|a| a.profile.clone())
        .collect();
    let next_visible = reorder_agent_list(&visible_keys, from_profile, to_profile);
    if next_visible == visible_keys {
        return false;
    }
    let merged = merge_visible_order(current.unwrap_or(&[]), &visible_keys, &next_visible);
    if current == Some(merged.as_slice()) {
        return false;
    }
    state.agent_order_by_machine.insert(key, merged);
    state.agent_order_dirty = true;
    true
}

#[cfg(test)]
#[path = "agent_order_tests.rs"]
mod tests;
