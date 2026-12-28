//! Scheduled-job / routine tool-row title keys (`fallback-model/index.ts` `cronRowTitle`).

use serde_json::Value;

use super::detail::{first_str, result_record};
use super::{ToolOutcome, canonical_tool_name, is_left_out};

/// i18n key and optional routine name for a `cronjob` / `cronjob_manage` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronRowTitle {
    pub key: &'static str,
    pub name: Option<String>,
}

fn plain(key: &'static str) -> Option<CronRowTitle> {
    Some(CronRowTitle { key, name: None })
}

fn named(
    named_key: &'static str,
    unnamed_key: &'static str,
    name: Option<String>,
) -> Option<CronRowTitle> {
    match name {
        Some(n) => Some(CronRowTitle {
            key: named_key,
            name: Some(n),
        }),
        None => plain(unnamed_key),
    }
}

/// Resolves the Desktop i18n key for a direct or `tool_call`-bridged `cronjob` row.
///
/// Only `create`, `pause`, `remove`, `resume`, and `update` take this label; other actions
/// (`list`, `run`, ...) fall back to the tool's catalog title.
pub fn cron_row_title_key(
    tool_name: &str,
    inner_name: Option<&str>,
    args: Option<&Value>,
    done: bool,
    outcome: ToolOutcome,
    result: Option<&Value>,
) -> Option<CronRowTitle> {
    let effective = inner_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tool_name);
    if canonical_tool_name(effective) != "cronjob" {
        return None;
    }
    let args_rec = args.map(result_record).unwrap_or(Value::Null);
    let action = first_str(&args_rec, &["action"])?;
    if !matches!(action, "create" | "pause" | "remove" | "resume" | "update") {
        return None;
    }
    if !done {
        return plain("assistant.tool.cronRow.running");
    }
    let raw_res = result.unwrap_or(&Value::Null);
    let res = result_record(raw_res);
    let job = result_record(&res["job"]);
    let removed = result_record(&res["removed_job"]);
    let job_name = first_str(&res, &["name"])
        .or_else(|| first_str(&job, &["name"]))
        .or_else(|| first_str(&removed, &["name"]))
        .or_else(|| first_str(&args_rec, &["name"]))
        .map(str::to_owned);
    if is_left_out(raw_res) {
        return named(
            "assistant.tool.cronRow.leftOut",
            "assistant.tool.cronRow.leftOutUnnamed",
            job_name,
        );
    }
    if outcome != ToolOutcome::Success {
        if res["job_saved"] == true {
            return plain("assistant.tool.cronRow.savedNotScheduled");
        }
        let key = match action {
            "create" => "cron.failedSave",
            "remove" => "cron.failedDelete",
            _ => "cron.failedUpdate",
        };
        return plain(key);
    }
    if res["proposed"] == true {
        return named(
            "assistant.tool.cronRow.proposed",
            "assistant.tool.cronRow.proposedUnnamed",
            job_name,
        );
    }
    let (done_key, unnamed_key) = match action {
        "create" => (
            "assistant.tool.cronRow.done.create",
            "assistant.tool.cronRow.unnamed.create",
        ),
        "update" => (
            "assistant.tool.cronRow.done.update",
            "assistant.tool.cronRow.unnamed.update",
        ),
        "remove" => (
            "assistant.tool.cronRow.done.remove",
            "assistant.tool.cronRow.unnamed.remove",
        ),
        "pause" => (
            "assistant.tool.cronRow.done.pause",
            "assistant.tool.cronRow.unnamed.pause",
        ),
        _ => (
            "assistant.tool.cronRow.done.resume",
            "assistant.tool.cronRow.unnamed.resume",
        ),
    };
    named(done_key, unnamed_key, job_name)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::core::tool_title::{tool_icon_key, tool_outcome, tool_title_with_args};

    #[test]
    fn aliases_cronjob_manage_and_maps_cron_outcomes() {
        assert_eq!(canonical_tool_name("cronjob_manage"), "cronjob");
        assert_eq!(tool_icon_key("cronjob_manage"), Some("date-time"));
        assert_eq!(
            tool_title_with_args("cronjob_manage", Some(&json!({"action": "list"})), "", true)
                .title,
            "Routine"
        );
        assert_eq!(
            cron_row_title_key(
                "cronjob_manage",
                None,
                Some(&json!({"action": "list"})),
                true,
                ToolOutcome::Success,
                Some(&json!({"success": true})),
            ),
            None
        );

        let running = cron_row_title_key(
            "Scheduling  create",
            Some("cronjob_manage"),
            Some(&json!({"action": "create", "name": "Water"})),
            false,
            ToolOutcome::Success,
            None,
        )
        .unwrap();
        assert_eq!(running.key, "assistant.tool.cronRow.running");
        assert_eq!(running.name, None);

        let left_out = json!({"success": false, "declined": true, "error": "left out"});
        assert_eq!(
            tool_outcome("cronjob_manage", true, "", &left_out),
            ToolOutcome::Notice
        );
        assert!(is_left_out(
            &json!({"results": [{"success": true}, left_out]})
        ));
        assert!(!is_left_out(
            &json!({"results": [left_out, {"success": false, "error": "boom"}]})
        ));
        let lo = cron_row_title_key(
            "cronjob_manage",
            None,
            Some(&json!({"action": "create", "name": "Pack"})),
            true,
            ToolOutcome::Notice,
            Some(&left_out),
        )
        .unwrap();
        assert_eq!(
            (lo.key, lo.name.as_deref()),
            ("assistant.tool.cronRow.leftOut", Some("Pack"))
        );

        let saved_not = json!({"success": false, "job_saved": true, "error": "reg failed"});
        let sn = cron_row_title_key(
            "cronjob_manage",
            None,
            Some(&json!({"action": "create"})),
            true,
            ToolOutcome::Error,
            Some(&saved_not),
        )
        .unwrap();
        assert_eq!(sn.key, "assistant.tool.cronRow.savedNotScheduled");

        for (action, want) in [
            ("create", "cron.failedSave"),
            ("update", "cron.failedUpdate"),
            ("remove", "cron.failedDelete"),
            ("pause", "cron.failedUpdate"),
            ("resume", "cron.failedUpdate"),
        ] {
            let f = cron_row_title_key(
                "cronjob_manage",
                None,
                Some(&json!({"action": action, "name": "Water"})),
                true,
                ToolOutcome::Error,
                Some(&json!({"success": false, "error": "bad"})),
            )
            .unwrap();
            assert_eq!(f.key, want, "{action}");
        }

        let prop = cron_row_title_key(
            "cronjob_manage",
            None,
            Some(&json!({"action": "create"})),
            true,
            ToolOutcome::Success,
            Some(&json!({"success": true, "proposed": true, "name": "Pack"})),
        )
        .unwrap();
        assert_eq!(
            (prop.key, prop.name.as_deref()),
            ("assistant.tool.cronRow.proposed", Some("Pack"))
        );
    }
}
