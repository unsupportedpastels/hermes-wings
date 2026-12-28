use super::LoadedWorkspace;
use serde_json::json;
use wings_composer::model::ModelOption;

fn flags(list: &[ModelOption]) -> Vec<(&str, &str, bool)> {
    list.iter()
        .map(|m| (m.provider.as_str(), m.id.as_str(), m.is_selected))
        .collect()
}

fn fixture(default_provider: Option<&str>, agent_model: Option<&str>) -> serde_json::Value {
    let mut models = json!({
        "model": "shared/m",
        "providers": [
            {
                "slug": "nous",
                "name": "Nous Sample",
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
    });
    if let Some(p) = default_provider {
        models["provider"] = json!(p);
    }
    let mut agent = json!({"name": "default", "is_default": true});
    if let Some(m) = agent_model {
        agent["model"] = json!(m);
    }
    json!({"agents": [agent], "sessions": [], "models": models})
}

#[test]
fn load_scopes_shared_default_model_selection_by_provider() {
    crate::install_test_guards();
    for agent_model in [None, Some("shared/m")] {
        let ws = LoadedWorkspace::from_value(&fixture(Some("openrouter"), agent_model)).unwrap();
        assert_eq!(
            flags(&ws.composer.available_models),
            vec![
                ("Nous Sample", "shared/m", false),
                ("OpenRouter", "shared/m", true),
            ]
        );
        assert_eq!(
            flags(&ws.composer.searchable_models),
            vec![
                ("Nous Sample", "shared/m", false),
                ("Nous Sample", "nous/hidden", false),
                ("OpenRouter", "shared/m", true),
            ]
        );
    }

    let nous = LoadedWorkspace::from_value(&fixture(Some("nous"), None)).unwrap();
    assert_eq!(
        flags(&nous.composer.available_models),
        vec![
            ("Nous Sample", "shared/m", true),
            ("OpenRouter", "shared/m", false),
        ]
    );

    let both = LoadedWorkspace::from_value(&fixture(None, None)).unwrap();
    assert_eq!(
        flags(&both.composer.available_models),
        vec![
            ("Nous Sample", "shared/m", true),
            ("OpenRouter", "shared/m", true),
        ]
    );

    let other =
        LoadedWorkspace::from_value(&fixture(Some("openrouter"), Some("nous/hidden"))).unwrap();
    assert_eq!(
        flags(&other.composer.available_models),
        vec![
            ("Nous Sample", "shared/m", false),
            ("OpenRouter", "shared/m", false),
        ]
    );
    assert_eq!(
        flags(&other.composer.searchable_models),
        vec![
            ("Nous Sample", "shared/m", false),
            ("Nous Sample", "nous/hidden", true),
            ("OpenRouter", "shared/m", false),
        ]
    );
}
