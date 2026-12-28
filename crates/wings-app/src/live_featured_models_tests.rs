use super::project_models_and_effort;
use crate::fixture_loader::LoadedWorkspace;
use crate::fixture_parse::DEFAULT_VISIBLE_PER_PROVIDER;
use crate::install_test_guards;
use crate::live_client::LiveState;
use crate::upstream::GatewayPortalUpstream;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{CatalogProvider, Client, Model, Phase};

pub(super) fn fresh_client() -> Client {
    Client::new(unbounded_channel().0)
}

pub(super) fn fresh_live() -> LiveState {
    LiveState::new(GatewayPortalUpstream::offline().shared_client())
}

fn mk_model(provider: &str, model: &str) -> Model {
    Model {
        provider: provider.into(),
        model: model.into(),
    }
}

fn mk_provider(slug: &str, name: &str, models: Vec<String>, featured: &[&str]) -> CatalogProvider {
    CatalogProvider {
        slug: slug.into(),
        name: name.into(),
        models,
        featured_models: featured.iter().map(|s| (*s).into()).collect(),
        ..CatalogProvider::default()
    }
}

#[test]
fn project_models_featured_shortlist_cap_pin_and_full_search() {
    install_test_guards();
    let mut c = Client::new(unbounded_channel().0);
    let mut l = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let mut ws = LoadedWorkspace::empty(None);
    c.phase = Phase::Online;

    // 1. Non-empty featured_models keeps only exact matches in catalog order, plus idle active pin.
    c.default_model = mk_model("agg", "lab/active-hidden");
    c.model_catalog = vec![
        mk_provider(
            "agg",
            "Agg",
            ["lab/f1", "lab/skip", "lab/active-hidden", "lab/f2"]
                .map(str::to_owned)
                .into(),
            &["lab/f2", "lab/f1"],
        ),
        mk_provider(
            "other",
            "Other",
            ["lab/active-hidden", "lab/keep"].map(str::to_owned).into(),
            &["lab/keep"],
        ),
    ];
    project_models_and_effort(&c, &mut l, &mut ws);
    let avail: Vec<_> = ws
        .composer
        .available_models
        .iter()
        .map(|m| (m.provider.as_str(), m.id.as_str(), m.is_selected))
        .collect();
    assert_eq!(
        avail,
        [
            ("Agg", "lab/f1", false),
            ("Agg", "lab/active-hidden", true),
            ("Agg", "lab/f2", false),
            ("Other", "lab/keep", false),
        ]
    );
    assert_eq!(ws.available_models, ws.composer.available_models);
    assert_eq!(ws.composer.searchable_models.len(), 6);
    assert_eq!(
        l.model_lookup.get("lab/skip").map(|m| m.provider.as_str()),
        Some("agg")
    );

    // Non-empty search finds hidden non-featured models and omits non-matching pinned active model.
    ws.composer.model_filter = "skip".into();
    let hits: Vec<&str> = ws
        .composer
        .filtered_models()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(hits, ["lab/skip"]);
    ws.composer.model_filter.clear();

    // 2. Non-empty featured_models with 0 matches (e.g. unavailable IDs) yields empty, NO top-50 fallback.
    c.default_model = mk_model("elsewhere", "none");
    c.model_catalog = vec![mk_provider(
        "agg",
        "Agg",
        ["lab/a", "lab/b", "lab/c"].map(str::to_owned).into(),
        &["lab/unavailable-only"],
    )];
    project_models_and_effort(&c, &mut l, &mut ws);
    assert!(ws.composer.available_models.is_empty());
    assert_eq!(ws.composer.searchable_models.len(), 3);
    assert!(l.model_lookup.contains_key("lab/a") && l.model_lookup.contains_key("lab/c"));
    ws.composer.model_filter = "lab/b".into();
    assert_eq!(ws.composer.filtered_models().len(), 1);
    ws.composer.model_filter.clear();

    // 3. Empty/absent featured_models caps at 50/provider across duplicate-case slugs, pinning active.
    let first: Vec<String> = (0..30).map(|i| format!("n-{i:02}")).collect();
    let second: Vec<String> = (30..60).map(|i| format!("n-{i:02}")).collect();
    c.default_model = mk_model("nous", "n-55");
    c.model_catalog = vec![
        mk_provider("nous", "Nous", first.clone(), &[]),
        mk_provider("NOUS", "Nous", second.clone(), &[]),
    ];
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(
        ws.composer.available_models.len(),
        DEFAULT_VISIBLE_PER_PROVIDER + 1
    );
    assert_eq!(
        ws.composer.available_models.last().map(|m| m.id.as_str()),
        Some("n-55")
    );
    assert_eq!(ws.composer.searchable_models.len(), 60);
    assert!(l.model_lookup.contains_key("n-59"));

    // Active model inside first 50 does not expand cap to 51.
    c.default_model = mk_model("nous", "n-05");
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(
        ws.composer.available_models.len(),
        DEFAULT_VISIBLE_PER_PROVIDER
    );

    // 4. Small unfiltered catalog leaves searchable_models empty (behavior unchanged).
    c.model_catalog = vec![mk_provider(
        "nous",
        "Nous",
        vec!["n-01".into(), "n-02".into()],
        &[],
    )];
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(ws.composer.available_models.len(), 2);
    assert!(ws.composer.searchable_models.is_empty());

    // 5. Fallback client.models also applies the 50/provider cap + active pin + full lookup/search.
    c.model_catalog.clear();
    c.default_model = mk_model("nous", "fb-54");
    c.models = (0..58)
        .map(|i| {
            mk_model(
                if i % 2 == 0 { "nous" } else { "NOUS" },
                &format!("fb-{i:02}"),
            )
        })
        .collect();
    project_models_and_effort(&c, &mut l, &mut ws);
    assert_eq!(
        ws.composer.available_models.len(),
        DEFAULT_VISIBLE_PER_PROVIDER + 1
    );
    assert_eq!(ws.composer.searchable_models.len(), 58);
    assert!(l.model_lookup.contains_key("fb-57"));

    // 6. Cap-exhausted shortlist (has_featured_models = true, empty Vec) does NOT fall back to top-50.
    let mut capped = mk_provider(
        "agg",
        "Agg",
        ["cap/a", "cap/b"].map(str::to_owned).into(),
        &[],
    );
    capped.has_featured_models = true;
    c.default_model = mk_model("other", "none");
    c.model_catalog = vec![capped];
    project_models_and_effort(&c, &mut l, &mut ws);
    assert!(ws.composer.available_models.is_empty());
    assert_eq!(ws.composer.searchable_models.len(), 2);
    assert!(l.model_lookup.contains_key("cap/a") && l.model_lookup.contains_key("cap/b"));

    // 7. Empty catalog clears stale searchable_models.
    c.model_catalog.clear();
    c.models.clear();
    project_models_and_effort(&c, &mut l, &mut ws);
    assert!(ws.composer.available_models.is_empty() && ws.composer.searchable_models.is_empty());
}
