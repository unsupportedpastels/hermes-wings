//! Typed `/model <name> [flags]` in an open chat.
//!
//! A shared gateway switches models with `session.mutate`, which takes a model and a provider and
//! nothing else, so other flags go to `slash.exec` for the gateway to refuse in its own words. A
//! standalone gateway takes every flag in `config.set`, and asks there when a target is guarded;
//! its `slash.exec` only prints the warning and leaves the chat on the old model.
use super::slash_exec::SlashExec;
use super::*;

/// The pick a shared gateway can apply (Desktop `slashMutation`).
fn session_pick(arg: &str) -> Option<Model> {
    let mut last = "";
    let tokens: Vec<&str> = arg
        .split_whitespace()
        .filter(|t| {
            // A `--session` that is the provider's value stays, to be refused.
            let keep = *t != "--session" || last == "--provider";
            last = t;
            keep
        })
        .collect();
    let (model, provider) = match tokens.as_slice() {
        [model] => (*model, ""),
        [model, "--provider", provider] => (*model, *provider),
        _ => return None,
    };
    (!model.starts_with('-') && !provider.starts_with('-')).then(|| Model {
        model: model.to_owned(),
        provider: provider.to_owned(),
    })
}

impl Client {
    pub(super) fn slash_model(&mut self, arg: &str, command: &str) {
        if self.reader.modern {
            return match session_pick(arg) {
                Some(pick) => self.model(pick, None),
                None => self.send_slash_exec("model", arg, command),
            };
        }
        if arg.split_whitespace().any(|t| t.starts_with("--runtime")) {
            // A setting, not a pick: only the command itself writes it.
            return self.send_slash_exec("model", arg, command);
        }
        self.send_typed_model(arg.to_owned(), false);
    }

    /// Sends a typed pick to a standalone gateway. It replaces any question still open.
    pub(super) fn send_typed_model(&mut self, value: String, confirmed: bool) {
        self.clear_confirmation();
        let mut params = json!({"session_id": self.chat.id, "key": "model", "value": value});
        if confirmed {
            params["confirm_expensive_model"] = json!(true);
        }
        self.slash_rpc(SlashExec::Model(value, confirmed), "config.set", params);
    }

    pub(super) fn typed_model_reply(&mut self, value: String, confirmed: bool, v: &Value) {
        let target = field(v, "value").to_owned();
        if v["confirm_required"] != true {
            let warning = self.redact(field(v, "warning").trim());
            if v["deferred"] == true {
                self.chat.status = model_switch::deferred_status(&target);
            }
            let done = format!("model: {target}\n{warning}");
            return self.sys(done.trim_end());
        }
        let view = self.view_id;
        let newer = self.pending.values().any(|p| {
            p.owner == Some(view) && matches!(p.action, Action::SlashExec(SlashExec::Model(..)))
        });
        if !newer {
            self.typed_model_guarded(target, value, confirmed, field(v, "confirm_message").into());
        }
    }
}

#[cfg(test)]
#[path = "model_slash_tests.rs"]
mod tests;
