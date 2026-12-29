//! Unified keyed-plan live keyboard state shared by the composer capture handler
//! and the model-picker popover key handler within a single rendered frame.

use gpui::Keystroke;

use super::{
    ModelPickerExtras, ModelPickerSort, PickerAction, PickerPendingEffects, active_plan_index,
    apply_picker_action, build_visible_picker_plan, escape_sub_overlay_action,
    picker_action_closes_menu, plan_row_actions,
};
use crate::menus::TriggerBounds;
use crate::menus::model_picker::{model_menu_key_action, normalize_provider_filter};
use crate::model::{ComposerAction, ComposerState, ModelOption, ModelPickerState};

fn picker_only_state(s: &ComposerState) -> ComposerState {
    let mp = &s.model_picker;
    let p2 = &mp.p2;
    let model_picker = ModelPickerState {
        density: mp.density,
        available_slugs: mp.available_slugs.clone(),
        searchable_slugs: mp.searchable_slugs.clone(),
        favorites: mp.favorites.clone(),
        collapsed_providers: mp.collapsed_providers.clone(),
        row_meta: mp.row_meta.clone(),
        slug_grouped: mp.slug_grouped,
        refreshing: mp.refreshing,
        error: mp.error.clone(),
        outdated: mp.outdated,
        p2: ModelPickerExtras {
            sort: p2.sort,
            favorites_only: p2.favorites_only,
            provider_menu_open: p2.provider_menu_open,
            benchmark_help_open: p2.benchmark_help_open,
            recent_models: p2.recent_models.clone(),
            custom_models: p2.custom_models.clone(),
            custom_entry_open: p2.custom_entry_open,
            custom_provider: p2.custom_provider.clone(),
            edit_mode: p2.edit_mode,
            visible_keys: p2.visible_keys.clone(),
            expired_providers: p2.expired_providers.clone(),
            provider_notices: p2.provider_notices.clone(),
            row_caps: p2.row_caps.clone(),
            can_follow_default: p2.can_follow_default,
            current_is_stand_in: p2.current_is_stand_in,
            open_submenu_key: p2.open_submenu_key.clone(),
            active_row_key: p2.active_row_key.clone(),
            active_row_cursor: p2.active_row_cursor,
            narrow_header_override: p2.narrow_header_override,
            active_effort_requested: p2.active_effort_requested.clone(),
            active_effort_wire: p2.active_effort_wire.clone(),
            active_service_tier: p2.active_service_tier.clone(),
            daybreak_enabled: p2.daybreak_enabled,
            default_effort: p2.default_effort.clone(),
            hide_local_models: p2.hide_local_models,
            local: Default::default(),
            exclude_moa: p2.exclude_moa,
            pending_effects: PickerPendingEffects::default(),
        },
        ..ModelPickerState::default()
    };
    ComposerState {
        model_id: s.model_id.clone(),
        available_models: s.available_models.clone(),
        searchable_models: s.searchable_models.clone(),
        model_picker,
        model_filter: s.model_filter.clone(),
        model_provider_filter: s.model_provider_filter.clone(),
        model_filter_open: s.model_filter_open,
        model_filter_selected: s.model_filter_selected,
        model_cursor: s.model_cursor,
        open_menu: s.open_menu,
        ..ComposerState::default()
    }
}

fn action_pair_closes_menu(pair: &(ComposerAction, Option<ComposerAction>)) -> bool {
    let check = |act: &ComposerAction| match act {
        ComposerAction::SelectModel(_)
        | ComposerAction::SelectModelFrom { .. }
        | ComposerAction::DismissMenu => true,
        ComposerAction::Picker(p) => picker_action_closes_menu(p),
        _ => false,
    };
    check(&pair.0) || pair.1.as_ref().is_some_and(check)
}

pub(crate) fn is_closing_model_action(
    act: &ComposerAction,
    model_open: bool,
    sink: &TriggerBounds,
) -> bool {
    use {crate::model::ComposerMenu as M, ComposerAction as A};
    matches!(
        act,
        A::DismissMenu
            | A::SelectModel(_)
            | A::SelectModelFrom { .. }
            | A::OpenModelSettings
            | A::OpenVoiceSettings
            | A::OpenApprovalSettings
            | A::SelectEffort(_)
            | A::Submit
            | A::Stop
            | A::AttachFile
            | A::DropFiles(_)
            | A::ToggleMenu(M::Effort | M::More | M::None)
    ) || matches!(act, A::Picker(p) if picker_action_closes_menu(p))
        || (matches!(act, A::SelectActiveModel)
            && sink.model_has_active()
            && sink.model_active_closes())
        || (model_open && matches!(act, A::ToggleMenu(M::Model)))
}

fn is_special_pair(pair: &(ComposerAction, Option<ComposerAction>)) -> bool {
    matches!(pair.0, ComposerAction::Picker(_)) || pair.1.is_some()
}

/// Mutable per-frame mirror of model-picker state backed by the single keyed `PickerPlan`.
#[derive(Clone, Debug)]
pub(crate) struct LiveKeyState {
    state: ComposerState,
    active_dirty: bool,
    stepped_echo: Option<ComposerAction>,
    has_results: bool,
    pub(crate) has_active: bool,
    active_closes: bool,
    active_actions: Option<(ComposerAction, Option<ComposerAction>)>,
}

impl LiveKeyState {
    #[cfg(test)]
    pub(crate) fn from_state(s: &ComposerState) -> Self {
        Self::from_ordered(s, &[])
    }

    pub(crate) fn from_ordered(s: &ComposerState, _ord: &[&ModelOption]) -> Self {
        let mut live = Self {
            state: picker_only_state(s),
            active_dirty: false,
            stepped_echo: None,
            has_results: false,
            has_active: false,
            active_closes: false,
            active_actions: None,
        };
        live.recompute_plan();
        live
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (&str, bool, bool, bool) {
        (
            &self.state.model_filter,
            self.has_results,
            self.active_dirty,
            self.has_active,
        )
    }

    pub(crate) fn filter(&self) -> &str {
        &self.state.model_filter
    }

    pub(crate) fn handles_key(&self, ks: &Keystroke) -> bool {
        model_menu_key_action(
            ks,
            &self.state.model_filter,
            self.state.model_filter_selected,
            self.state.model_filter_open,
        )
        .is_some()
    }

    pub(crate) fn sync_sink(&self, sink: &TriggerBounds) {
        sink.set_model_has_active(self.has_active);
        sink.set_model_active_closes(self.active_closes);
        if self.state.model_picker.p2.open_submenu_key.is_none() {
            sink.clear_model_sub_surface_bounds();
        }
    }

    fn recompute_plan(&mut self) {
        let plan = build_visible_picker_plan(&self.state);
        self.has_results = !plan.rows.is_empty();
        let active_idx = active_plan_index(&self.state, &plan);
        self.has_active = active_idx.is_some();
        self.active_actions = active_idx.and_then(|idx| plan_row_actions(&self.state, &plan, idx));
        self.active_closes = self
            .active_actions
            .as_ref()
            .is_some_and(action_pair_closes_menu);
    }

    fn refresh_after_filter(&mut self, reset_transient: bool) {
        self.state.model_filter_selected = false;
        self.state.model_cursor = None;
        self.state.model_picker.p2.active_row_key = None;
        self.state.model_picker.p2.active_row_cursor = None;
        self.state.model_picker.p2.open_submenu_key = None;
        if reset_transient {
            self.state.reset_model_menu_transient();
        }
        self.active_dirty = true;
        self.recompute_plan();
    }

    pub(crate) fn sync_filter_action(
        &mut self,
        act: &ComposerAction,
        sink: Option<&TriggerBounds>,
    ) {
        let echo = self.stepped_echo.take();
        if echo.as_ref() == Some(act) {
            return;
        }
        let had_sub = self.state.model_picker.p2.open_submenu_key.is_some();
        let mut update_active = false;
        match act {
            ComposerAction::SetModelFilter(next)
                if self.state.model_filter != *next || self.state.model_filter_selected =>
            {
                self.state.model_filter.clone_from(next);
                self.refresh_after_filter(false);
                update_active = true;
            }
            ComposerAction::ToggleModelFilter => {
                let next = !self.state.model_filter_open;
                self.state.model_filter_open = next;
                self.state.model_filter_selected = false;
                if next {
                    self.state.model_picker.p2.provider_menu_open = false;
                    self.state.model_picker.p2.open_submenu_key = None;
                }
            }
            ComposerAction::SetModelProviderFilter(provider) => {
                let next = normalize_provider_filter(provider.clone());
                let p2 = &self.state.model_picker.p2;
                let changed = self.state.model_provider_filter != next
                    || self.state.model_cursor.is_some()
                    || p2.edit_mode
                    || p2.custom_entry_open;
                self.state.model_provider_filter = next;
                if changed {
                    self.refresh_after_filter(true);
                    update_active = true;
                } else {
                    self.state.reset_model_menu_transient();
                }
            }
            ComposerAction::ClearModelFilters => {
                let p2 = &self.state.model_picker.p2;
                let changed = !self.state.model_filter.is_empty()
                    || self.state.model_provider_filter.is_some()
                    || self.state.model_cursor.is_some()
                    || p2.favorites_only
                    || p2.sort != ModelPickerSort::Alphabetical
                    || p2.edit_mode
                    || p2.custom_entry_open;
                self.state.model_filter.clear();
                self.state.model_provider_filter = None;
                self.state.model_picker.p2.favorites_only = false;
                self.state.model_picker.p2.sort = ModelPickerSort::Alphabetical;
                if changed {
                    self.refresh_after_filter(true);
                    update_active = true;
                } else {
                    self.state.reset_model_menu_transient();
                }
            }
            ComposerAction::ToggleModelFavorite { provider, id } => {
                if self.state.model_picker.toggle_favorite(provider, id) {
                    self.active_dirty = true;
                    self.recompute_plan();
                    update_active = true;
                }
            }
            ComposerAction::ToggleProviderCollapse(slug) => {
                if self.state.model_picker.toggle_collapsed(slug) {
                    self.active_dirty = true;
                    self.recompute_plan();
                    update_active = true;
                }
            }
            ComposerAction::Picker(pa) if !picker_action_closes_menu(pa) => {
                let affects_plan = matches!(
                    pa,
                    PickerAction::ToggleFavoritesOnly
                        | PickerAction::SetSort(_)
                        | PickerAction::ToggleCustomEntry
                        | PickerAction::CancelCustomEntry
                        | PickerAction::SelectCustomProvider(_)
                        | PickerAction::ToggleEditMode
                        | PickerAction::ToggleActiveFavorite
                );
                if apply_picker_action(&mut self.state, pa.clone()) && affects_plan {
                    self.active_dirty = true;
                    self.recompute_plan();
                    update_active = true;
                }
            }
            _ => return,
        }
        if let Some(s) = sink {
            if update_active {
                self.sync_sink(s);
            } else if had_sub && self.state.model_picker.p2.open_submenu_key.is_none() {
                s.clear_model_sub_surface_bounds();
            }
        }
    }

    pub(crate) fn keyboard_target(&self) -> Option<String> {
        let p2 = &self.state.model_picker.p2;
        p2.open_submenu_key
            .as_ref()
            .filter(|key| Some(*key) == p2.active_row_key.as_ref())
            .cloned()
    }

    pub(crate) fn step_actions(
        &mut self,
        ks: &Keystroke,
        sink: Option<&TriggerBounds>,
    ) -> Option<(ComposerAction, Option<ComposerAction>, bool)> {
        use ComposerAction as CA;
        // Let the focused child handle its own keys before the composer capture.
        if sink.is_some_and(|s| s.model_search().child_owns_keys()) {
            return None;
        }
        self.stepped_echo = None;
        let m = ks.modifiers;
        let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
        if plain
            && ks.key == "escape"
            && let Some(sub_esc) = escape_sub_overlay_action(&self.state)
        {
            self.apply_stepped_picker(&sub_esc, sink);
            return Some((sub_esc, None, false));
        }
        let act = model_menu_key_action(
            ks,
            &self.state.model_filter,
            self.state.model_filter_selected,
            self.state.model_filter_open,
        )?;
        match &act {
            CA::SetModelFilter(_) => {
                self.sync_filter_action(&act, None);
                self.stepped_echo = Some(act.clone());
            }
            CA::SelectAllModelFilter => {
                self.state.model_filter_selected = !self.state.model_filter.is_empty();
            }
            CA::DismissMenu => {
                self.state.model_filter_open = false;
                self.state.model_filter_selected = false;
                self.state.model_picker.p2.provider_menu_open = false;
                self.state.model_picker.p2.open_submenu_key = None;
                if let Some(s) = sink {
                    s.clear_model_sub_surface_bounds();
                }
            }
            CA::ToggleModelFilter => {
                let next = !self.state.model_filter_open;
                self.state.model_filter_open = next;
                self.state.model_filter_selected = false;
                if next {
                    self.state.model_picker.p2.provider_menu_open = false;
                    self.state.model_picker.p2.open_submenu_key = None;
                    if let Some(s) = sink {
                        s.clear_model_sub_surface_bounds();
                    }
                }
                self.stepped_echo = Some(act.clone());
            }
            CA::MoveModelCursor(d) if *d != 0 && self.has_results => {
                // Arrowing never changes the row set. Resolve the target before
                // dropping the cursor's plan rather than building it a second time.
                let mut actions = None;
                super::actions::move_cursor(&mut self.state, *d, |state, plan, idx| {
                    actions = plan_row_actions(state, plan, idx);
                });
                self.active_dirty = true;
                self.has_active = actions.is_some();
                self.active_closes = actions.as_ref().is_some_and(action_pair_closes_menu);
                self.active_actions = actions;
            }
            CA::Picker(_) => {
                self.apply_stepped_picker(&act, sink);
            }
            _ => {}
        }
        if let Some(s) = sink.filter(|_| self.active_dirty) {
            self.sync_sink(s);
        }
        if act == CA::SelectActiveModel {
            // The app may already have projected a new catalog. Resolve Enter
            // there instead of sending this old frame's concrete selection.
            if let Some(s) = sink.filter(|s| s.model_search().options().awaiting_paint.get()) {
                s.set_model_has_active(false);
                return Some((CA::SelectActiveModel, None, false));
            }
            if let Some(pair) = self.active_actions.as_ref()
                && (!self.active_dirty || is_special_pair(pair))
            {
                return Some((pair.0.clone(), pair.1.clone(), self.active_closes));
            }
            let restore = self.active_dirty && self.has_active && self.active_closes;
            return Some((CA::SelectActiveModel, None, restore));
        }
        let restore = matches!(
            act,
            CA::SelectModel(_) | CA::SelectModelFrom { .. } | CA::DismissMenu
        );
        Some((act, None, restore))
    }

    fn apply_stepped_picker(&mut self, act: &ComposerAction, sink: Option<&TriggerBounds>) {
        self.sync_filter_action(act, sink);
        self.stepped_echo = Some(act.clone());
    }

    #[cfg(test)]
    pub(crate) fn step(
        &mut self,
        ks: &Keystroke,
        sink: Option<&TriggerBounds>,
    ) -> Option<(ComposerAction, bool)> {
        let (first, _, restore) = self.step_actions(ks, sink)?;
        Some((first, restore))
    }
}
