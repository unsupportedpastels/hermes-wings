//! Why the last prompt-cache miss happened, as the gateway's own count of this chat tells it.
use serde::Deserialize;
use serde_json::Value;

/// The latest miss. It holds no text of the chat.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CacheMissReport {
    pub at: f64,
    /// `expected` when Hermes rewrote the start of the request itself, else `surprise`.
    pub kind: String,
    pub cause: String,
    /// `expected`, `likely`, `possible` or `unknown`.
    pub confidence: String,
    pub read_tokens: u64,
    /// `None` when the reply named no such count.
    pub write_tokens: Option<u64>,
    pub prompt_tokens: u64,
    /// The first piece of the request that changed.
    pub diverged_at: String,
}

/// The misses of the chat's subagents.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CacheMissChildren {
    pub expected: u64,
    pub surprises: u64,
    pub written_tokens: u64,
    pub last: Option<CacheMissReport>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CacheMiss {
    /// `main`, or `child` for a subagent's own chat.
    pub scope: String,
    /// The latest reply: `hit`, `miss`, `first` (nothing to compare with) or `unreported`.
    pub observed: String,
    pub requests: u64,
    pub expected: u64,
    pub surprises: u64,
    /// An estimate of what the unexpected misses did not read.
    pub recached_tokens: u64,
    /// What the provider said it wrote on them; `writes_unknown` of them did not say.
    pub written_tokens: u64,
    pub writes_unknown: u64,
    pub last: Option<CacheMissReport>,
    pub children: Option<CacheMissChildren>,
}

impl CacheMiss {
    /// `None` without a count, or for one this version cannot read.
    pub(super) fn read(v: &Value) -> Option<Self> {
        let read = Self::deserialize(v).ok()?;
        (!read.observed.is_empty()).then_some(read)
    }
}
