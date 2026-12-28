//! Provider-disambiguated model selection helpers for [`super::WingsWorkspace`].

use gpui::{BorrowAppContext, Context, Focusable, Window};
use wings_composer::model::{ComposerAction, ComposerMenu, ComposerState};
use wings_protocol::core::effort::ModelWriteOutcome;
use wings_protocol::core::model_label::picker_provider_display_name;
use wings_protocol::core::{CatalogProvider, Client, Model};

use crate::globals::ProtocolClientGlobal;
use crate::live_project::live_project_glue::picker_usage_glue as pug;
use crate::workspace::WingsWorkspace;

/// Resolves `(provider, id)` against catalog/models (slug first, then label, else raw).
pub(super) fn resolve_model_from(client: &Client, provider: &str, id: &str) -> Model {
    let prov = provider.trim();
    if !prov.is_empty() {
        let by_slug = |slug: &str| slug.trim().eq_ignore_ascii_case(prov);
        let by_label = |slug: &str, name: &str| {
            let trimmed = name.trim();
            (!trimmed.is_empty() && trimmed.eq_ignore_ascii_case(prov))
                || picker_provider_display_name(slug).eq_ignore_ascii_case(prov)
        };
        let has_id = |entry: &&CatalogProvider| entry.models.iter().any(|m| m == id);
        let cat = &client.model_catalog;
        if let Some(entry) = cat
            .iter()
            .find(|p| has_id(p) && by_slug(&p.slug))
            .or_else(|| cat.iter().find(|p| has_id(p) && by_label(&p.slug, &p.name)))
        {
            return Model {
                provider: entry.slug.clone(),
                model: id.to_owned(),
            };
        }
        if let Some(model) = client
            .models
            .iter()
            .find(|m| m.model == id && by_slug(&m.provider))
            .or_else(|| {
                client
                    .models
                    .iter()
                    .find(|m| m.model == id && by_label(&m.provider, ""))
            })
        {
            return model.clone();
        }
    }
    Model {
        provider: prov.to_owned(),
        model: id.to_owned(),
    }
}

fn rescope_model_selection(cp: &mut ComposerState, provider: &str, model_id: &str) {
    let apply = |ms: &mut [wings_composer::model::ModelOption], slugs: &[String]| {
        let eq = |a: &str| a.trim().eq_ignore_ascii_case(provider);
        let ok = slugs.len() == ms.len();
        for (i, m) in ms.iter_mut().enumerate() {
            let hit = ok && eq(&slugs[i]);
            m.is_selected = m.id == model_id && (hit || eq(&m.provider));
        }
    };
    apply(&mut cp.available_models, &cp.model_picker.available_slugs);
    apply(&mut cp.searchable_models, &cp.model_picker.searchable_slugs);
}

impl WingsWorkspace {
    pub(crate) fn displayed_picker_view(&self) -> Option<u64> {
        self.live
            .last_timeline_rev
            .map(|(v, _, _)| v)
            .or_else(|| crate::workspace::draft_store::displayed_view_id(self))
    }

    /// Restores focus to `composer_input` after closing or selecting from the
    /// model picker, returning `true` when focus was restored and `false` when
    /// the picker stayed open or another surface/modal holds focus.
    pub(crate) fn restore_composer_focus_after_picker(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let should = self.shell.active_nav.is_native()
            && !self.show_connect()
            && !self.shell.command_palette_open
            && self.rename.is_none()
            && self.delete.is_none()
            && self.deep_link_confirm.is_none()
            && !self.image_lightbox.is_open()
            && !self.workspace.sidebar.search_focused
            && self.workspace.composer.open_menu == ComposerMenu::None;
        if should {
            self.focus_composer_opt(window, cx);
        }
        should
    }
    /// Dismisses an open composer menu step-by-step on Escape (sub-overlay, filter, then menu).
    pub(crate) fn dismiss_open_composer_menu(&mut self, cx: &mut Context<Self>) {
        let was_model = self.workspace.composer.open_menu == ComposerMenu::Model;
        if was_model && let Some(sub_act) = self.workspace.composer.escape_sub_overlay_action() {
            let _ = pug::handle_picker_action(self, sub_act, cx);
            return;
        }
        let cp = &mut self.workspace.composer;
        let act = if was_model && cp.model_filter_open {
            ComposerAction::ToggleModelFilter
        } else {
            ComposerAction::DismissMenu
        };
        cp.apply_action(act);
        if was_model && self.workspace.composer.open_menu != ComposerMenu::Model {
            pug::on_model_picker_close(self, cx);
        }
    }

    /// Temporarily switches `ProtocolClientGlobal` to this window's displayed view
    /// when multi-window pinned, returning `None` if a bound view has been closed.
    pub(crate) fn pin_picker_view(&self, cx: &mut Context<Self>) -> Option<Option<u64>> {
        if !self.is_live_mode()
            || !self.live.multi_window_pinned
            || !cx.has_global::<ProtocolClientGlobal>()
        {
            return Some(None);
        }
        let vid = self.displayed_picker_view();
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            crate::live_client::helpers::focus_displayed_view_guard(&mut g.0, vid)
                .map(|(_, prev)| prev)
        })
    }

    /// Restores the view saved by [`Self::pin_picker_view`].
    pub(crate) fn restore_picker_view(saved: Option<u64>, cx: &mut Context<Self>) {
        if saved.is_some() && cx.has_global::<ProtocolClientGlobal>() {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                crate::live_client::helpers::restore_view_guard(&mut g.0, saved);
            });
        }
    }

    /// Returns `true` when `action` mutates or targets a picker row whose session
    /// authority (origin, binding, or catalog revision) has drifted.
    pub(crate) fn is_stale_picker_action(&self, action: &ComposerAction, cx: &gpui::App) -> bool {
        use wings_composer::model::{ComposerAction as A, PickerAction as P};
        let guarded = matches!(
            action,
            A::ToggleModelFavorite { .. }
                | A::Picker(
                    P::OpenActiveSubmenu
                        | P::OpenSubmenu(_)
                        | P::ToggleActiveFavorite
                        | P::SetRowPreset { .. }
                        | P::FollowDefaultModel
                        | P::ToggleModelVisibility { .. }
                        | P::SubmitCustomModel { .. }
                        | P::ReconnectProvider(_)
                )
        );
        guarded && !pug::is_picker_authority_fresh(self, cx)
    }
}

/// Selects a composer model and returns `true` when focus was restored to
/// `composer_input` after selection/close.
pub(super) fn select_composer_model_in(
    ws: &mut WingsWorkspace,
    provider: Option<String>,
    model_id: String,
    mut window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.is_live_mode() {
        if ws.workspace.composer.open_menu == ComposerMenu::Model
            && !pug::is_picker_authority_fresh(ws, cx)
        {
            return false;
        }
        let origin = pug::prepare_model_selection(ws, cx);
        let has_client = cx.has_global::<ProtocolClientGlobal>();
        let fallback = ws.live.model_lookup.get(&model_id).cloned();
        let (chosen, outcome) = if has_client {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                let saved = origin.as_ref().and_then(|orig| {
                    g.0.tabs
                        .get(g.0.selected)
                        .is_none_or(|t| t.view_id != orig.view_id)
                        .then(|| {
                            crate::live_client::helpers::focus_view_guard(&mut g.0, orig.view_id)
                                .and_then(|(_, prev)| prev)
                        })
                        .flatten()
                });
                let chosen = match provider.as_deref() {
                    Some(prov) => resolve_model_from(&g.0, prov, &model_id),
                    None => fallback.unwrap_or(Model {
                        provider: String::new(),
                        model: model_id.clone(),
                    }),
                };
                crate::live_client::helpers::restore_view_guard(&mut g.0, saved);
                let out = match origin.as_ref() {
                    Some(orig) => g.0.select_model_for_view_with_binding(
                        orig.view_id,
                        orig.binding,
                        chosen.clone(),
                        None,
                    ),
                    None => ModelWriteOutcome::Ignored,
                };
                (chosen, out)
            })
        } else {
            (
                Model {
                    provider: provider.as_deref().map(str::trim).unwrap_or("").to_owned(),
                    model: model_id.clone(),
                },
                ModelWriteOutcome::Ignored,
            )
        };
        pug::complete_model_selection(ws, origin, provider.as_deref(), &chosen, outcome, cx);
        ws.workspace.composer.model_filter.clear();
        let _ = pug::handle_picker_action_in(
            ws,
            ComposerAction::DismissMenu,
            window.as_deref_mut(),
            cx,
        );
        if has_client {
            crate::project_rpcs_ext::reproject(ws, cx);
        }
        let restored = ws.restore_composer_focus_after_picker(window, cx);
        cx.notify();
        return restored;
    }
    let _ = pug::prepare_model_selection(ws, cx);
    let prov = provider.as_deref().map(str::trim).filter(|p| !p.is_empty());
    let act = match prov {
        Some(p) => ComposerAction::SelectModelFrom {
            provider: p.to_owned(),
            id: model_id.clone(),
        },
        None => ComposerAction::SelectModel(model_id.clone()),
    };
    if ws.workspace.composer.apply_action(act) {
        let chosen_display = ws.workspace.composer.model_display.clone();
        ws.workspace.configure_composer_model(&model_id);
        if let Some(p) = prov {
            rescope_model_selection(&mut ws.workspace.composer, p, &model_id);
            if !chosen_display.is_empty() {
                ws.workspace.composer.model_display = chosen_display;
            }
        }
        pug::commit_staged_custom_for_fixture(ws, prov, &model_id);
        let sid = ws.workspace.active_session_id.as_deref();
        ws.shell.status_bar = ws.workspace.build_status_bar(sid);
        let restored = ws.restore_composer_focus_after_picker(window, cx);
        cx.notify();
        return restored;
    }
    pug::discard_staged_custom_saves(ws);
    false
}

/// Toggles `ComposerMenu::Model`, loads/syncs picker metadata, and restores focus.
pub(super) fn toggle_model_menu(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws
        .workspace
        .composer
        .apply_action(ComposerAction::ToggleMenu(ComposerMenu::Model))
    {
        return;
    }
    let open = ws.workspace.composer.open_menu == ComposerMenu::Model;
    if open {
        ws.workspace.sidebar.search_focused = false;
        ws.pending_focus_root = false;
        if let Some(saved) = ws.pin_picker_view(cx) {
            ws.maybe_load_models_on_open(cx);
            WingsWorkspace::restore_picker_view(saved, cx);
        }
        pug::on_model_picker_open(ws, cx);
        let inp = ws.composer_input.read(cx).focus_handle(cx);
        let keep = window.as_deref().is_some_and(|w| {
            w.focused(cx).is_some()
                && !inp.is_focused(w)
                && !crate::chat_search::input::is_focused(ws, w, cx)
        });
        if !keep {
            ws.restore_root_focus(window, cx);
        }
    } else {
        pug::on_model_picker_close(ws, cx);
        let _ = ws.restore_composer_focus_after_picker(window, cx);
    }
    cx.notify();
}

#[cfg(test)]
#[path = "picker_select_actions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "picker_select_glue_tests.rs"]
mod searchable_tests;

#[cfg(test)]
#[path = "picker_owner_tests.rs"]
mod owner_tests;
