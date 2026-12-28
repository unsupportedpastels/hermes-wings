use super::*;
use serde_json::json;
use wings_composer::model::{ComposerAction, ComposerMenu, EffortLevel as Level, PickerAction};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Phase;

#[test]
fn options_active_sibling_supplies_the_ladder_not_the_base() {
    use wings_protocol::core::{Model, ModelCaps};
    let (mut client, mut live, mut loaded) = seed();
    let mut p = provider("nous", "Nous", &["base", "base-900k", "base-fast"]);
    let caps = |levels: &[&str]| ModelCaps {
        reasoning: true,
        reasoning_efforts: levels.iter().map(|&s| s.into()).collect(),
        persistent_reasoning: true,
        ..Default::default()
    };
    p.capabilities
        .insert("base".into(), caps(&["low", "persistent"]));
    p.capabilities.insert("base-900k".into(), caps(&["high"]));
    client.model_catalog = vec![p];
    for (model, choices) in [
        ("base-900k", vec![Level::High]),
        ("base-fast", vec![Level::Low]),
        ("base", vec![Level::Low, Level::Persistent]),
    ] {
        let active = Model {
            provider: "nous".into(),
            model: model.into(),
        };
        project_models_catalog(&client, &active, &mut live, &mut loaded, NOW_MS);
        let row = &loaded.composer.model_picker.p2.row_caps["nous::base"];
        assert_eq!(row.declared_effort_choices(), choices, "{model}");
        assert_eq!(row.fast_variant_id.as_deref(), Some("base-fast"));
        assert_eq!(row.context_variant_id.as_deref(), Some("base-900k"));
    }
}

#[test]
fn options_project_all_searchable_families_without_extra_reads() {
    let (_, mut live, mut loaded) = seed();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.load_models();
    let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
        panic!("catalog request")
    };
    assert_eq!(method, "model.options");
    client.event(Event::Result { id, result:Ok(json!({
        "provider":"nous", "model":"mock-reasoning-pro", "providers":[{
            "slug":"nous", "name":"Nous Sample",
            "models":["mock-reasoning-pro","mock-fast-mini","mock-coder-std","absent","negative","mandatory","narrow","unrecognized"],
            "featured_models":["mock-reasoning-pro","mock-fast-mini"],
            "capabilities":{
                "mock-reasoning-pro":{"reasoning":true,"reasoning_efforts":["none","low","medium","high"]},
                "mock-fast-mini":{"fast":true,"reasoning":false},
                "mock-coder-std":{"reasoning":true,"reasoning_efforts":["low","medium","high"]},
                "negative":{"reasoning":false},
                "mandatory":{"reasoning":true,"can_disable_reasoning":false},
                "narrow":{"reasoning":true,"persistent_reasoning":true,"reasoning_efforts":["high","low"]},
                "unrecognized":{"reasoning":true,"can_disable_reasoning":false,"reasoning_efforts":["future"]}
            }
        }]
    })) });
    project_models_catalog(
        &client,
        &client.default_model,
        &mut live,
        &mut loaded,
        NOW_MS,
    );
    let cp = &mut loaded.composer;
    assert_eq!(cp.available_models.len(), 2);
    assert_eq!(cp.searchable_models.len(), 8);
    let caps = &cp.model_picker.p2.row_caps;
    for id in ["mock-reasoning-pro", "mock-coder-std"] {
        assert_eq!(
            caps[&format!("nous::{id}")].declared_effort_choices(),
            [Level::Low, Level::Medium, Level::High]
        );
    }
    assert!(caps["nous::mock-fast-mini"].fast_param);
    assert!(
        caps["nous::mock-fast-mini"]
            .declared_effort_choices()
            .is_empty()
    );
    assert!(!caps.contains_key("nous::absent"));
    let absent = cp.model_picker.p2.options_for("nous::absent");
    assert_eq!(absent.declared_effort_choices(), Level::ALL);
    assert!(absent.can_disable_reasoning);
    assert!(!caps["nous::negative"].has_any_control());
    assert_eq!(
        caps["nous::mandatory"].declared_effort_choices(),
        Level::ALL
    );
    assert!(!caps["nous::mandatory"].can_disable_reasoning);
    assert_eq!(
        caps["nous::narrow"].declared_effort_choices(),
        [Level::Low, Level::High]
    );
    assert!(!caps["nous::unrecognized"].has_any_control());
    cp.open_menu = ComposerMenu::Model;
    assert!(cp.apply_action(ComposerAction::SetModelFilter("coder".into())));
    assert!(cp.apply_action(ComposerAction::Picker(PickerAction::OpenActiveSubmenu)));
    assert_eq!(
        cp.model_picker.p2.open_submenu_key.as_deref(),
        Some("nous::mock-coder-std")
    );
    assert!(rx.try_recv().is_err());
}
