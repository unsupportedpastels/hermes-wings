//! Extended upstream `6ecdb1f5` misc JSON-RPC helpers (`W3-C` / `M-14`).
//!
//! Covers the 16 live RPCs with closed-schema parameter validation matching
//! OpenRPC `6ecdb1f5`, slot-aware profile/session routing, `-32601` tolerance
//! helpers, and stale-reply epoch fencing. Mounted privately inside
//! `upstream_rpc.rs` so every `Client` entrypoint stays on public crate types.

use super::super::*;
use super::{immediate_err, is_valid_profile_name};
use serde_json::{Map, Value, json};

const PREVIEW_RESTART_METHOD: &str = "preview.restart";
const BROWSER_MANAGE_METHOD: &str = "browser.manage";
const CLI_EXEC_METHOD: &str = "cli.exec";
const CRON_MANAGE_METHOD: &str = "cron.manage";
const PDF_ATTACH_METHOD: &str = "pdf.attach";
const LLM_ONESHOT_METHOD: &str = "llm.oneshot";
const RELOAD_ENV_METHOD: &str = "reload.env";
const RELOAD_MCP_METHOD: &str = "reload.mcp";
const PROFILES_CONFIGURE_METHOD: &str = "profiles.configure";
const PROFILES_CREATE_METHOD: &str = "profiles.create";
const PROFILES_DESCRIBE_METHOD: &str = "profiles.describe";
const PROFILES_SET_ASSET_METHOD: &str = "profiles.set_asset";
const MCP_SERVERS_LIST_METHOD: &str = "mcp.servers.list";
const MCP_SERVERS_SET_API_KEY_METHOD: &str = "mcp.servers.set_api_key";
const MCP_SERVERS_STATUS_METHOD: &str = "mcp.servers.status";
const MCP_SERVERS_TEST_METHOD: &str = "mcp.servers.test";

const CRON_OPTION_KEYS: &[&str] = &[
    "name",
    "include_disabled",
    "schedule",
    "prompt",
    "repeat",
    "continuity",
    "deliver",
];

const PDF_OPTION_KEYS: &[&str] = &[
    "path",
    "content_base64",
    "data",
    "filename",
    "first_page",
    "last_page",
];

const LLM_ONESHOT_KEYS: &[&str] = &[
    "template",
    "instructions",
    "input",
    "variables",
    "task",
    "temperature",
    "max_tokens",
    "session_id",
];

const PROFILES_CONFIGURE_KEYS: &[&str] = &[
    "name",
    "ui_meta",
    "ui_meta_expected_revisions",
    "soul",
    "description",
    "model",
    "provider",
    "confirm_expensive_model",
    "disabled_skills",
    "enabled_toolsets",
    "enabled_mcp_servers",
];

const PROFILES_CREATE_KEYS: &[&str] = &[
    "description",
    "clone_from",
    "clone_all",
    "clone_channels",
    "no_skills",
    "no_alias",
    "soul",
    "model",
    "provider",
    "share_auth",
    "mirror_credentials",
    "clone_config",
    "sync_imports",
    "report",
];

fn collect_allowed(raw: Value, allowed: &[&str]) -> Result<Map<String, Value>, &'static str> {
    let mut out = Map::new();
    match raw {
        Value::Null => Ok(out),
        Value::Object(map) => {
            for (k, v) in map {
                if !allowed.contains(&k.as_str()) {
                    return Err("Unsupported parameter key.");
                }
                if !v.is_null() {
                    out.insert(k, v);
                }
            }
            Ok(out)
        }
        _ => Err("Parameters must be a JSON object."),
    }
}

fn non_empty_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn valid_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.contains("..")
        && !name.contains(['/', '\\'])
        && !has_control(name)
}

fn valid_env_var(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_server_name(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !has_control(name)
}

fn insert_opt_trimmed(map: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(s) = value.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert(key.to_owned(), json!(s));
    }
}

fn positive_page(map: &Map<String, Value>, key: &str) -> Result<Option<u64>, &'static str> {
    let Some(val) = map.get(key) else {
        return Ok(None);
    };
    let Some(n) = val.as_u64().filter(|&n| n >= 1) else {
        return Err("PDF page numbers must be positive integers.");
    };
    Ok(Some(n))
}

impl Client {
    /// Returns `true` when an RPC error reports JSON-RPC `-32601` / missing method
    /// (excluding ambiguous `outcome unknown` disconnect errors).
    ///
    /// Note: `transport.rs` preserves `-32601` /
    /// `Method not found` in `Err(text)` when a server returns numeric `-32601`
    /// with a generic message such as `"Not implemented"`.
    pub fn upstream_rpc_is_missing_method(error: &str) -> bool {
        let lower = error.trim().to_ascii_lowercase();
        !lower.contains("outcome unknown")
            && (lower.contains("-32601")
                || lower.contains("method not found")
                || slash_exec::is_missing_method(error))
    }

    /// Maps `-32601` / missing-method failures to `Ok(None)` so older gateways
    /// degrade gracefully, leaving all other errors intact.
    pub fn upstream_rpc_tolerate_missing(
        reply: Result<Value, String>,
    ) -> Result<Option<Value>, String> {
        match reply {
            Ok(v) => Ok(Some(v)),
            Err(err) if Self::upstream_rpc_is_missing_method(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Captures `(slot, sidebar_epoch, profile)` for `profile` (or the active slot
    /// when `None`) while that slot is online, for stale-reply fencing.
    pub fn upstream_rpc_epoch(&self, profile: Option<&str>) -> Option<(u64, uuid::Uuid, String)> {
        let slot = match profile {
            Some(raw) if is_valid_profile_name(raw) => self.workspace_slot(raw)?,
            Some(_) => return None,
            None => self.slot,
        };
        let (phase, epoch, name, _) = self.slot_state(slot)?;
        (phase == Phase::Online).then_some((slot, epoch, name))
    }

    /// Captures `(slot, sidebar_epoch, profile)` for the slot owning `session_id`
    /// while that slot is online, for stale-reply fencing.
    pub fn upstream_rpc_session_epoch(
        &self,
        session_id: &str,
    ) -> Option<(u64, uuid::Uuid, String)> {
        let slot = self.session_slot(session_id)?;
        let (phase, epoch, name, _) = self.slot_state(slot)?;
        (phase == Phase::Online).then_some((slot, epoch, name))
    }

    /// Returns `true` only when `slot` is still online at `epoch` for `profile`
    /// and `reply` omits `profile` or matches `profile`.
    pub fn upstream_rpc_reply_in_scope(
        &self,
        slot: u64,
        epoch: uuid::Uuid,
        profile: &str,
        reply: &Value,
    ) -> bool {
        let Some((phase, cur_epoch, cur_profile, _)) = self.slot_state(slot) else {
            return false;
        };
        phase == Phase::Online
            && cur_epoch == epoch
            && cur_profile == profile
            && reply.get("profile").is_none_or(|p| p == profile)
    }

    /// Spawns a hidden agent to restart the preview dev server (`preview.restart`).
    pub fn preview_restart(
        &mut self,
        profile: Option<&str>,
        session_id: &str,
        url: &str,
        cwd: Option<&str>,
        context: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let sid = session_id.trim();
        let target = url.trim();
        if sid.is_empty() || has_control(session_id) {
            return immediate_err("Session id is required.");
        }
        if target.is_empty() || has_control(url) {
            return immediate_err("A valid preview URL is required.");
        }
        let mut params = Map::new();
        params.insert("session_id".into(), json!(sid));
        params.insert("url".into(), json!(target));
        insert_opt_trimmed(&mut params, "cwd", cwd);
        insert_opt_trimmed(&mut params, "context", context);
        self.send_scoped_rpc(
            profile,
            Some(sid),
            true,
            PREVIEW_RESTART_METHOD,
            Value::Object(params),
        )
    }

    /// Inspects, attaches to, or disconnects the CDP browser (`browser.manage`).
    pub fn browser_manage(
        &mut self,
        profile: Option<&str>,
        action: &str,
        url: Option<&str>,
        session_id: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let action = match action.trim() {
            "" | "status" => "status",
            "connect" => "connect",
            "disconnect" => "disconnect",
            _ => return immediate_err("Browser action must be status, connect, or disconnect."),
        };
        if let Some(u) = url
            && has_control(u)
        {
            return immediate_err("Browser URL must not contain control characters.");
        }
        let mut params = Map::new();
        params.insert("action".into(), json!(action));
        insert_opt_trimmed(&mut params, "url", url);
        insert_opt_trimmed(&mut params, "session_id", session_id);
        self.send_scoped_rpc(
            profile,
            session_id,
            true,
            BROWSER_MANAGE_METHOD,
            Value::Object(params),
        )
    }

    /// Runs `hermes <argv>` non-interactively on the gateway (`cli.exec`).
    pub fn cli_exec(
        &mut self,
        profile: Option<&str>,
        argv: &[String],
        timeout: Option<u64>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if argv.is_empty() || argv[0].trim().is_empty() {
            return immediate_err("CLI argv must be non-empty.");
        }
        if argv.iter().any(|arg| arg.contains('\0')) {
            return immediate_err("CLI arguments must not contain NUL bytes.");
        }
        if timeout == Some(0) {
            return immediate_err("CLI timeout must be at least 1 second.");
        }
        let mut params = Map::new();
        params.insert("argv".into(), json!(argv));
        if let Some(secs) = timeout {
            params.insert("timeout".into(), json!(secs));
        }
        self.send_scoped_rpc(profile, None, true, CLI_EXEC_METHOD, Value::Object(params))
    }

    /// Lists, adds, removes, pauses, or resumes cron jobs (`cron.manage`).
    pub fn cron_manage(
        &mut self,
        profile: Option<&str>,
        action: &str,
        options: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let action = match action.trim() {
            "" | "list" => "list",
            "add" => "add",
            "remove" => "remove",
            "pause" => "pause",
            "resume" => "resume",
            _ => return immediate_err("Cron action must be list, add, remove, pause, or resume."),
        };
        let mut params = match collect_allowed(options, CRON_OPTION_KEYS) {
            Ok(map) => map,
            Err(msg) => return immediate_err(msg),
        };
        if action == "add"
            && (non_empty_str(&params, "schedule").is_none()
                || non_empty_str(&params, "prompt").is_none())
        {
            return immediate_err("Cron add requires schedule and prompt.");
        }
        if matches!(action, "remove" | "pause" | "resume")
            && non_empty_str(&params, "name").is_none()
        {
            return immediate_err("Cron job name is required.");
        }
        params.insert("action".into(), json!(action));
        self.send_scoped_rpc(
            profile,
            None,
            true,
            CRON_MANAGE_METHOD,
            Value::Object(params),
        )
    }

    /// Renders a PDF's pages to PNG and attaches them to a session (`pdf.attach`).
    pub fn pdf_attach(
        &mut self,
        profile: Option<&str>,
        session_id: &str,
        options: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return immediate_err("Session id is required.");
        }
        let mut params = match collect_allowed(options, PDF_OPTION_KEYS) {
            Ok(map) => map,
            Err(msg) => return immediate_err(msg),
        };
        let has_source = ["path", "content_base64", "data"]
            .into_iter()
            .any(|k| non_empty_str(&params, k).is_some());
        if !has_source {
            return immediate_err("PDF attach requires path, content_base64, or data.");
        }
        for key in ["path", "filename"] {
            if let Some(s) = params.get(key).and_then(Value::as_str)
                && has_control(s)
            {
                return immediate_err("PDF path and filename must not contain control characters.");
            }
        }
        let first = match positive_page(&params, "first_page") {
            Ok(v) => v,
            Err(msg) => return immediate_err(msg),
        };
        let last = match positive_page(&params, "last_page") {
            Ok(v) => v,
            Err(msg) => return immediate_err(msg),
        };
        if let (Some(a), Some(b)) = (first, last)
            && a > b
        {
            return immediate_err("PDF first_page must not exceed last_page.");
        }
        params.insert("session_id".into(), json!(sid));
        self.send_scoped_rpc(
            profile,
            Some(sid),
            true,
            PDF_ATTACH_METHOD,
            Value::Object(params),
        )
    }

    /// Runs a stateless one-shot completion (`llm.oneshot`).
    pub fn llm_oneshot(
        &mut self,
        profile: Option<&str>,
        options: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let mut params = match collect_allowed(options, LLM_ONESHOT_KEYS) {
            Ok(map) => map,
            Err(msg) => return immediate_err(msg),
        };
        let has_prompt = ["template", "instructions", "input"]
            .into_iter()
            .any(|k| non_empty_str(&params, k).is_some());
        if !has_prompt {
            return immediate_err("llm.oneshot requires template, instructions, or input.");
        }
        if let Some(temp) = params.get("temperature")
            && !temp.as_f64().is_some_and(f64::is_finite)
        {
            return immediate_err("temperature must be a finite number.");
        }
        if let Some(max) = params.get("max_tokens")
            && !max.as_u64().is_some_and(|n| n > 0)
        {
            return immediate_err("max_tokens must be a positive integer.");
        }
        if let Some(vars) = params.get("variables")
            && !vars.is_object()
        {
            return immediate_err("variables must be a JSON object.");
        }
        let sid = params
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_owned);
        if params.contains_key("session_id") {
            let Some(trimmed) = sid.as_deref().filter(|s| !s.is_empty()) else {
                return immediate_err("session_id must be a non-empty string.");
            };
            params.insert("session_id".into(), json!(trimmed));
        }
        self.send_scoped_rpc(
            profile,
            sid.as_deref(),
            true,
            LLM_ONESHOT_METHOD,
            Value::Object(params),
        )
    }

    /// Re-reads the profile environment file (`reload.env`).
    pub fn reload_env(
        &mut self,
        profile: Option<&str>,
        session_id: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let mut params = Map::new();
        insert_opt_trimmed(&mut params, "session_id", session_id);
        self.send_scoped_rpc(
            profile,
            session_id,
            true,
            RELOAD_ENV_METHOD,
            Value::Object(params),
        )
    }

    /// Reloads MCP servers on the matching profile/session slot (`reload.mcp`).
    ///
    /// `ReloadMcpParams` is closed and omits `profile`, so `profile` is used
    /// strictly to choose the target socket and is never sent on the wire.
    pub fn reload_mcp(
        &mut self,
        profile: Option<&str>,
        session_id: Option<&str>,
        confirm: bool,
        always: bool,
        answer: Option<&str>,
        rev: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let mut params = Map::new();
        insert_opt_trimmed(&mut params, "session_id", session_id);
        if confirm {
            params.insert("confirm".into(), json!(true));
        }
        if always {
            params.insert("always".into(), json!(true));
        }
        insert_opt_trimmed(&mut params, "answer", answer);
        insert_opt_trimmed(&mut params, "rev", rev);
        self.send_scoped_rpc(
            profile,
            session_id,
            false,
            RELOAD_MCP_METHOD,
            Value::Object(params),
        )
    }

    /// Updates any subset of a profile's configuration sections (`profiles.configure`).
    pub fn profiles_configure(
        &mut self,
        profile: Option<&str>,
        name: Option<&str>,
        patch: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let mut params = match collect_allowed(patch, PROFILES_CONFIGURE_KEYS) {
            Ok(map) => map,
            Err(msg) => return immediate_err(msg),
        };
        if let Some(target) = name {
            params.insert("name".into(), json!(target));
        }
        if let Some(val) = params.get("name")
            && val.as_str().is_none_or(|s| !is_valid_profile_name(s))
        {
            return immediate_err("Invalid profile name.");
        }
        self.send_scoped_rpc(
            profile,
            None,
            true,
            PROFILES_CONFIGURE_METHOD,
            Value::Object(params),
        )
    }

    /// Creates a new profile on the target gateway connection (`profiles.create`).
    pub fn profiles_create(
        &mut self,
        profile: Option<&str>,
        name: &str,
        options: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if !is_valid_profile_name(name) {
            return immediate_err("Invalid profile name.");
        }
        let mut params = match collect_allowed(options, PROFILES_CREATE_KEYS) {
            Ok(map) => map,
            Err(msg) => return immediate_err(msg),
        };
        if let Some(val) = params.get("clone_from")
            && val.as_str().is_none_or(|s| !is_valid_profile_name(s))
        {
            return immediate_err("Invalid clone_from profile name.");
        }
        params.insert("name".into(), json!(name));
        self.send_scoped_rpc(
            profile,
            None,
            true,
            PROFILES_CREATE_METHOD,
            Value::Object(params),
        )
    }

    /// Reads a profile's full editor projection (`profiles.describe`).
    pub fn profiles_describe(
        &mut self,
        profile: Option<&str>,
        name: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let mut params = Map::new();
        if let Some(target) = name {
            if !is_valid_profile_name(target) {
                return immediate_err("Invalid profile name.");
            }
            params.insert("name".into(), json!(target));
        }
        self.send_scoped_rpc(
            profile,
            None,
            true,
            PROFILES_DESCRIBE_METHOD,
            Value::Object(params),
        )
    }

    /// Atomically stores or clears a profile asset such as `avatar` (`profiles.set_asset`).
    pub fn profiles_set_asset(
        &mut self,
        profile: Option<&str>,
        name: Option<&str>,
        asset: &str,
        data: Option<&str>,
        clear: bool,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if !valid_asset_name(asset) {
            return immediate_err("Invalid profile asset name.");
        }
        let mut params = Map::new();
        if let Some(target) = name {
            if !is_valid_profile_name(target) {
                return immediate_err("Invalid profile name.");
            }
            params.insert("name".into(), json!(target));
        }
        let payload = data.map(str::trim).filter(|s| !s.is_empty());
        if clear {
            if payload.is_some() {
                return immediate_err("Cannot pass both asset data and clear.");
            }
            params.insert("clear".into(), json!(true));
        } else {
            let Some(encoded) = payload else {
                return immediate_err("Asset data is required unless clear is true.");
            };
            params.insert("data".into(), json!(encoded));
        }
        params.insert("asset".into(), json!(asset));
        self.send_scoped_rpc(
            profile,
            None,
            true,
            PROFILES_SET_ASSET_METHOD,
            Value::Object(params),
        )
    }

    /// Lists configured MCP servers for a profile (`mcp.servers.list`).
    pub fn mcp_servers_list(
        &mut self,
        profile: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        self.send_scoped_rpc(profile, None, true, MCP_SERVERS_LIST_METHOD, json!({}))
    }

    /// Stores an MCP server credential in the profile's `.env` (`mcp.servers.set_api_key`).
    pub fn mcp_servers_set_api_key(
        &mut self,
        profile: Option<&str>,
        name: &str,
        value: &str,
        env_var: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if !valid_server_name(name) {
            return immediate_err("MCP server name is required.");
        }
        if value.is_empty() {
            return immediate_err("API key value is required.");
        }
        let mut params = Map::new();
        params.insert("name".into(), json!(name));
        params.insert("value".into(), json!(value));
        if let Some(var) = env_var.map(str::trim).filter(|s| !s.is_empty()) {
            if !valid_env_var(var) {
                return immediate_err("Invalid environment variable name.");
            }
            params.insert("env_var".into(), json!(var));
        }
        self.send_scoped_rpc(
            profile,
            None,
            true,
            MCP_SERVERS_SET_API_KEY_METHOD,
            Value::Object(params),
        )
    }

    /// Reads cached runtime state per configured MCP server (`mcp.servers.status`).
    pub fn mcp_servers_status(
        &mut self,
        profile: Option<&str>,
    ) -> async_channel::Receiver<Result<Value, String>> {
        self.send_scoped_rpc(profile, None, true, MCP_SERVERS_STATUS_METHOD, json!({}))
    }

    /// Probes an MCP server or returns its live tools (`mcp.servers.test`).
    pub fn mcp_servers_test(
        &mut self,
        profile: Option<&str>,
        name: &str,
        refresh: bool,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if !valid_server_name(name) {
            return immediate_err("MCP server name is required.");
        }
        let mut params = Map::new();
        params.insert("name".into(), json!(name));
        if refresh {
            params.insert("refresh".into(), json!(true));
        }
        self.send_scoped_rpc(
            profile,
            None,
            true,
            MCP_SERVERS_TEST_METHOD,
            Value::Object(params),
        )
    }
}

#[cfg(test)]
#[path = "upstream_rpc_ext_tests.rs"]
mod tests;
