//! Which Hermes Cloud machine each saved URL belongs to. Not secret: written
//! only from the portal's own listing, on disk in Hermes Desktop's v2 format.

use serde_json::{Value, json};
use std::collections::BTreeMap;

const VERSION: u64 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub agent_id: String,
    /// When the portal last listed it (epoch ms); 0 means never.
    pub confirmed_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    /// Person and team the rows were listed for.
    pub owner: Option<String>,
    pub agents: BTreeMap<String, Binding>,
}

impl Registry {
    pub fn urls(&self) -> Vec<String> {
        self.agents.keys().cloned().collect()
    }
    /// Unreadable text or another version reads as empty.
    pub fn parse(text: &str) -> Self {
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        if v["version"].as_u64() != Some(VERSION) {
            return Self::default();
        }
        let row = |(url, r): (&String, &Value)| {
            let agent_id = r["agentId"].as_str().filter(|s| !s.is_empty())?.to_owned();
            let confirmed_at = r["confirmedAt"].as_u64().unwrap_or(0);
            Some((
                url.clone(),
                Binding {
                    agent_id,
                    confirmed_at,
                },
            ))
        };
        let agents = v["agents"].as_object();
        Self {
            owner: v["orgId"].as_str().map(str::to_owned),
            agents: agents
                .map(|m| m.iter().filter_map(row).collect())
                .unwrap_or_default(),
        }
    }
    pub fn to_text(&self) -> String {
        let rows = self.agents.iter().map(|(url, b)| {
            let row = json!({ "agentId": b.agent_id, "confirmedAt": b.confirmed_at });
            (url.clone(), row)
        });
        let agents: serde_json::Map<String, Value> = rows.collect();
        json!({ "version": VERSION, "orgId": self.owner, "agents": agents }).to_string()
    }
}
