//! Models that run on the gateway's own machine: which are on their way, which are being loaded,
//! and whether one is worth offering (`store/local-runtime-jobs.ts`, `store/local-setup-offer.ts`).

use std::collections::BTreeMap;

use serde_json::Value;

/// Lists running and recent downloads.
pub const JOBS_PATH: &str = "/api/local-models/jobs";
/// Says which models are there and which are being loaded.
pub const STATUS_PATH: &str = "/api/local-models/status";
/// Lists the models that can be had, and which of them fit.
pub const CATALOG_PATH: &str = "/api/local-models/catalog";
/// The provider of local models.
pub const LOCAL_PROVIDER: &str = "llamacpp";
/// Largest accepted answer.
pub const MAX_BYTES: usize = 1024 * 1024;

const MAX_ROWS: usize = 32;
const MAX_NAME: usize = 200;
/// A setup run fetches bytes in these phases; later ones start a model that is already there.
const DOWNLOAD_PHASES: [&str; 6] = [
    "starting",
    "installing-runtime",
    "downloading-runtime",
    "unpacking-runtime",
    "verifying-runtime",
    "downloading",
];

/// One model on its way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalDownload {
    pub id: String,
    pub name: String,
    pub percent: Option<u8>,
    pub paused: bool,
}

/// What a status answer says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalStatus {
    /// Percent by model id.
    pub loading: BTreeMap<String, u8>,
    pub has_models: bool,
}

/// The model to offer on a machine without any.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalSuggestion {
    pub name: String,
    pub size: String,
}

fn text(value: &Value, key: &str) -> String {
    let raw = value.get(key).and_then(Value::as_str).unwrap_or("");
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect()
}

fn percent(value: &Value) -> Option<u8> {
    let raw = value.get("percent")?.as_f64().filter(|p| p.is_finite())?;
    Some(raw.round().clamp(0.0, 100.0) as u8)
}

/// The downloads of a jobs answer, in a fixed order. `None` when it is not such an answer.
pub fn parse_jobs(body: &[u8]) -> Option<Vec<LocalDownload>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let mut out: Vec<LocalDownload> = value
        .get("jobs")?
        .as_array()?
        .iter()
        .filter(|job| {
            let fetches = match text(job, "kind").as_str() {
                "model-download" => true,
                "quickstart" => DOWNLOAD_PHASES.contains(&text(job, "phase").as_str()),
                _ => false,
            };
            fetches && matches!(text(job, "status").as_str(), "running" | "paused")
        })
        .map(|job| LocalDownload {
            id: text(job, "job_id"),
            name: text(job, "target"),
            percent: percent(job),
            paused: text(job, "status") == "paused",
        })
        .take(MAX_ROWS)
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Some(out)
}

/// Reads a status answer. `None` when it is not one.
pub fn parse_status(body: &[u8]) -> Option<LocalStatus> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let models = value.get("models")?.as_array()?;
    let loading = value.get("loading").and_then(Value::as_object);
    Some(LocalStatus {
        loading: loading
            .into_iter()
            .flatten()
            .filter_map(|(id, progress)| Some((id.clone(), percent(progress)?)))
            .take(MAX_ROWS)
            .collect(),
        has_models: !models.is_empty(),
    })
}

/// The recommended model that fits, from a catalog answer.
pub fn parse_suggestion(body: &[u8]) -> Option<LocalSuggestion> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let is = |model: &Value, key: &str| model.get(key).and_then(Value::as_bool) == Some(true);
    let model = value
        .get("models")?
        .as_array()?
        .iter()
        .find(|m| is(m, "recommended") && is(m, "fits"))?;
    let (name, size) = (text(model, "display_name"), text(model, "size_label"));
    (!name.is_empty()).then_some(LocalSuggestion { name, size })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(value: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&value).expect("json")
    }

    #[test]
    fn only_models_on_their_way_are_listed() {
        let job = |id: &str, kind: &str, status: &str, phase: &str| {
            serde_json::json!({"job_id": id, "kind": kind, "status": status, "phase": phase,
                "target": format!("Model {id}"), "percent": 41.6})
        };
        let jobs = parse_jobs(&bytes(serde_json::json!({"jobs": [
            job("c", "quickstart", "running", "downloading"),
            job("a", "model-download", "paused", ""),
            job("d", "quickstart", "running", "starting-server"),
            job("e", "model-download", "done", ""),
            job("f", "runtime-install", "running", "downloading"),
        ]})))
        .expect("jobs");
        let ids: Vec<_> = jobs.iter().map(|j| (j.id.as_str(), j.paused)).collect();
        assert_eq!(ids, [("a", true), ("c", false)]);
        assert_eq!(
            (jobs[0].name.as_str(), jobs[0].percent),
            ("Model a", Some(42))
        );
        assert_eq!(parse_jobs(b"{}"), None);
        assert_eq!(parse_jobs(b"<html>"), None);
    }

    #[test]
    fn status_and_suggestion_are_read_tolerantly() {
        let status = parse_status(&bytes(serde_json::json!({
            "models": [{"id": "m"}],
            "loading": {"m": {"stage": "x", "percent": 250}, "bad": {"stage": "y"}},
        })))
        .expect("status");
        assert_eq!(status.loading, BTreeMap::from([("m".to_owned(), 100)]));
        assert!(status.has_models);
        let model = |name: &str, recommended: bool, fits: bool| {
            serde_json::json!({"display_name": name, "size_label": "5 GB",
                "recommended": recommended, "fits": fits})
        };
        let catalog = |models| bytes(serde_json::json!({ "models": models }));
        let found = parse_suggestion(&catalog(vec![
            model("A", true, false),
            model("B", false, true),
            model("C", true, true),
        ]));
        assert_eq!(found.expect("fits").name, "C");
        assert_eq!(
            parse_suggestion(&catalog(vec![model("A", true, false)])),
            None
        );
    }
}
