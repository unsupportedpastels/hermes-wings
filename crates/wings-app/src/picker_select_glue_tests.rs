use gpui::VisualTestContext;
use serde_json::json;
use wings_composer::model::{ComposerAction as CA, ComposerState, ModelOption};

use super::rescope_model_selection;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

fn mk(provider: &str, id: &str, is_selected: bool) -> ModelOption {
    ModelOption {
        id: id.into(),
        display_name: format!("{provider}/{id}"),
        provider: provider.into(),
        context_label: String::new(),
        is_selected,
        badge: None,
    }
}

#[test]
fn rescope_model_selection_clears_other_provider_in_searchable_models() {
    let mut cp = ComposerState {
        available_models: vec![
            mk("Nous", "shared/m", true),
            mk("OpenRouter", "shared/m", true),
        ],
        searchable_models: vec![
            mk("Nous", "shared/m", true),
            mk("OpenRouter", "shared/m", true),
            mk("  openrouter ", "shared/m", false),
            mk("Alt", "alt/hidden", true),
        ],
        ..ComposerState::default()
    };

    rescope_model_selection(&mut cp, "OpenRouter", "shared/m");
    let avail: Vec<bool> = cp.available_models.iter().map(|m| m.is_selected).collect();
    let search: Vec<bool> = cp.searchable_models.iter().map(|m| m.is_selected).collect();
    assert_eq!(avail, vec![false, true]);
    assert_eq!(search, vec![false, true, true, false]);

    cp.searchable_models = vec![
        mk("Nous", "hidden/m", true),
        mk("OpenRouter", "hidden/m", true),
    ];
    rescope_model_selection(&mut cp, "Nous", "hidden/m");
    assert!(cp.available_models.iter().all(|m| !m.is_selected));
    assert_eq!(
        cp.searchable_models
            .iter()
            .map(|m| m.is_selected)
            .collect::<Vec<_>>(),
        vec![true, false]
    );
}

#[gpui::test]
fn fixture_select_model_from_rescopes_searchable_models(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let root = json!({
        "agents": [{"name": "default", "is_default": true}],
        "sessions": [],
        "models": {
            "model": "shared/m",
            "provider": "nous",
            "providers": [
                {
                    "slug": "nous",
                    "name": "Nous",
                    "models": ["shared/m", "nous/hidden"],
                    "featured_models": ["shared/m"]
                },
                {
                    "slug": "openrouter",
                    "name": "OpenRouter",
                    "models": ["shared/m"],
                    "featured_models": ["shared/m"]
                }
            ]
        }
    });
    let Ok(loaded) = LoadedWorkspace::from_value(&root) else {
        panic!("failed to load synthetic multi-provider fixture");
    };
    let win = cx.add_window(|_, cx| Ws::from_loaded(loaded, CM::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    let updated = win.update(&mut vcx, |ws, _, cx| {
        if ws.workspace.composer.searchable_models.is_empty() {
            ws.workspace.composer.searchable_models = vec![
                mk("Nous", "shared/m", true),
                mk("Nous", "nous/hidden", false),
                mk("OpenRouter", "shared/m", false),
            ];
        }
        ws.handle_composer_action(
            CA::SelectModelFrom {
                provider: "OpenRouter".into(),
                id: "shared/m".into(),
            },
            cx,
        );
        fn flags(list: &[ModelOption]) -> Vec<(&str, &str, bool)> {
            list.iter()
                .map(|m| (m.provider.as_str(), m.id.as_str(), m.is_selected))
                .collect()
        }
        assert_eq!(
            flags(&ws.workspace.composer.available_models),
            vec![
                ("Nous", "shared/m", false),
                ("OpenRouter", "shared/m", true),
            ]
        );
        assert_eq!(
            flags(&ws.workspace.composer.searchable_models),
            vec![
                ("Nous", "shared/m", false),
                ("Nous", "nous/hidden", false),
                ("OpenRouter", "shared/m", true),
            ]
        );
    });
    assert!(updated.is_ok());
}
