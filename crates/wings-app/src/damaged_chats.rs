//! Agents whose chat database the gateway reports as damaged. The chat lists already say it, so
//! nothing extra is asked (`$corruptSessionStores`, `store/session.ts:1162`).
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use gpui::Context;
use serde_json::Value;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// By gateway address and agent. Lists are read on other threads.
static DAMAGED: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// Notes what a chat list of the gateway at `url` says: `{"storage": {agent: "corrupt"}}`. A list
/// of all agents speaks for each of them, one of a single `agent` only for that one.
pub(crate) fn note(url: &str, agent: Option<&str>, list: &Value) {
    let Some(storage) = list["storage"].as_object() else {
        return;
    };
    let mut known = DAMAGED.lock().unwrap_or_else(PoisonError::into_inner);
    known.retain(|(at, who)| at != url || agent.is_some_and(|agent| agent != who));
    let damaged = storage.iter().filter(|(_, state)| *state == "corrupt");
    known.extend(damaged.map(|(who, _)| (url.to_owned(), who.clone())));
}

fn at(url: &str) -> Vec<String> {
    let known = DAMAGED.lock().unwrap_or_else(PoisonError::into_inner);
    let here = known
        .iter()
        .filter(|(at, _)| crate::job_undo::same_machine(at, url));
    here.map(|(_, who)| who.clone()).collect()
}

/// Shows or hides the notice in the sidebar.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &Context<WingsWorkspace>) {
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let mut next = Vec::new();
    // With a chat of another machine in front the client speaks about that machine.
    if client.is_some_and(|c| wings_protocol::remote_owner::is_remote(c.profile())) {
        return;
    }
    if let Some(client) = client.filter(|_| ws.is_live_mode()) {
        next = client.gateway_url().map(at).unwrap_or_default();
        next.extend(client.storage_corrupt.clone());
        next.sort();
        next.dedup();
    }
    if ws.workspace.sidebar.damaged != next {
        ws.workspace.sidebar.damaged = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_lists_say_which_databases_are_damaged_and_when_they_are_not() {
        let url = "https://damaged.example.test";
        note(
            url,
            None,
            &json!({"storage": {"work": "corrupt", "home": "ok"}}),
        );
        assert_eq!(at(url), ["work"]);
        assert!(at("https://other.example.test").is_empty());
        // An older gateway says nothing, and one agent's list does not speak for another.
        note(url, None, &json!({"sessions": []}));
        note(url, Some("home"), &json!({"storage": {}}));
        assert_eq!(at(url), ["work"]);
        note(url, Some("work"), &json!({"storage": {}}));
        assert!(at(url).is_empty());
    }
}
