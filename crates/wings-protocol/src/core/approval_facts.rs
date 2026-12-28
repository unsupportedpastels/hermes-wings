//! Facts an approval payload states about its request: where a command runs, what a sandbox can
//! reach and what a connector call will do (`store/prompts.ts` in `fefaa46`).
//!
//! Every value is read strictly. A fact that is missing or not one the card knows is dropped, so a
//! half-read boundary never looks verified and an unknown effect is never worded.
use serde_json::Value;

/// Listed mount paths a card keeps before it says how many more there are.
const MOUNT_PATH_CAP: usize = 12;
/// Longest terminal backend name drawn on a card.
const MAX_BACKEND_NAME: usize = 64;

/// What a sandbox folder request may do with the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccessLevel {
    Read,
    ReadWrite,
}

/// How the backend knows a boundary fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FactSource {
    Verified,
    Configured,
    Unknown,
}

/// Whether the place a command runs in can be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Availability {
    Verified,
    Configured,
    Unavailable,
    Unknown,
}

/// Files the place a command runs in can reach.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FileScope {
    Host,
    Device,
    Unknown,
    /// `paths` is `None` when the backend sent no readable list, and empty only when it said so.
    Listed {
        paths: Option<Vec<String>>,
        more: usize,
    },
}

/// Network reach of the place a command runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetworkPolicy {
    Unrestricted,
    On,
    Off,
    Unknown,
}

/// What the backend knows about the machine or sandbox a command runs in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ApprovalBoundary {
    pub on_device: bool,
    pub availability: Availability,
    pub files: FileScope,
    pub files_source: FactSource,
    pub host_access: bool,
    pub network: NetworkPolicy,
    pub network_source: FactSource,
}

/// What a connector call does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectAction {
    Send,
    Draft,
    Delete,
}

/// Who a connector call reaches, as whom, and whether it can be undone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ApprovalEffect {
    pub action: EffectAction,
    pub recipients: Vec<String>,
    pub account: Option<String>,
    pub reversible: Option<bool>,
    /// What Hermes did not read, such as an attachment's contents.
    pub unreadable: Vec<String>,
}

/// Code points that draw nothing, end the line or reorder the text around them.
const HIDDEN_RANGES: &[(u32, u32)] = &[
    (0x00ad, 0x00ad),
    (0x034f, 0x034f),
    (0x0600, 0x0605),
    (0x061c, 0x061c),
    (0x06dd, 0x06dd),
    (0x070f, 0x070f),
    (0x0890, 0x0891),
    (0x08e2, 0x08e2),
    (0x115f, 0x1160),
    (0x17b4, 0x17b5),
    (0x180b, 0x180f),
    (0x200b, 0x200f),
    (0x2028, 0x202e),
    (0x2060, 0x206f),
    (0x2800, 0x2800),
    (0x3164, 0x3164),
    (0xe000, 0xf8ff),
    (0xfe00, 0xfe0f),
    (0xfeff, 0xfeff),
    (0xffa0, 0xffa0),
    (0xfff0, 0xfffb),
    (0xfffe, 0xffff),
    (0x110bd, 0x110bd),
    (0x110cd, 0x110cd),
    (0x13430, 0x1343f),
    (0x1bca0, 0x1bca3),
    (0x1d173, 0x1d17a),
    (0xe0000, 0x0010_ffff),
];

/// Space separators drawn like U+0020, and the mark [`name_text`] uses for an edge space.
const LOOKALIKE_SPACES: &[(u32, u32)] = &[
    (0x00a0, 0x00a0),
    (0x1680, 0x1680),
    (0x2000, 0x200a),
    (0x202f, 0x202f),
    (0x205f, 0x205f),
    (0x2423, 0x2423),
    (0x3000, 0x3000),
];

fn within(c: char, ranges: &[(u32, u32)]) -> bool {
    let code = u32::from(c);
    ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&code))
}

/// Whether `text` contains any control, hidden, bidirectional, or lookalike space character.
pub fn has_hidden_or_lookalike(text: &str) -> bool {
    text.chars()
        .any(|c| is_hidden(c) || within(c, LOOKALIKE_SPACES))
}

fn is_hidden(c: char) -> bool {
    c.is_control() || within(c, HIDDEN_RANGES)
}

fn push_visible(out: &mut String, c: char, escape: bool) {
    if !escape {
        out.push(c);
        return;
    }
    let code = u32::from(c);
    out.push_str(&match code {
        0..=0xff => format!("\\x{code:02x}"),
        0x100..=0xffff => format!("\\u{code:04x}"),
        _ => format!("\\U{code:08x}"),
    });
}

/// The sender's sentence about a request: trimmed, with hidden characters made visible.
pub(super) fn wire_text(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_visible(&mut out, c, is_hidden(c));
    }
    (!out.is_empty()).then_some(out)
}

/// A folder, site, recipient or account name, whole: hidden characters and lookalike spaces are
/// shown as escapes and an edge space as `␣`, so two different names never read the same.
pub(super) fn name_text(value: &Value) -> Option<String> {
    let text = value.as_str().filter(|s| !s.trim().is_empty())?;
    let lead = text.len() - text.trim_start_matches(' ').len();
    let tail = text.len() - text.trim_end_matches(' ').len();
    let mut out = "\u{2423}".repeat(lead);
    for c in text.trim_matches(' ').chars() {
        push_visible(&mut out, c, is_hidden(c) || within(c, LOOKALIKE_SPACES));
    }
    out.push_str(&"\u{2423}".repeat(tail));
    Some(out)
}

fn name_list(value: &Value) -> Vec<String> {
    let items = value.as_array().into_iter().flatten();
    items.filter_map(name_text).collect()
}

/// The terminal backend a command runs under: a name, never free text.
pub(super) fn backend_name(value: &Value) -> Option<String> {
    let name = value.as_str()?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-');
    let ok = !name.is_empty() && name.len() <= MAX_BACKEND_NAME && name.bytes().all(plain);
    ok.then(|| name.to_owned())
}

pub(super) fn access_level(value: &Value) -> Option<AccessLevel> {
    match value.as_str()? {
        "read" => Some(AccessLevel::Read),
        "read_write" => Some(AccessLevel::ReadWrite),
        _ => None,
    }
}

fn source(value: &Value) -> Option<FactSource> {
    match value.as_str()? {
        "verified" => Some(FactSource::Verified),
        "configured" => Some(FactSource::Configured),
        "unknown" => Some(FactSource::Unknown),
        _ => None,
    }
}

fn listed_files(raw: &Value) -> FileScope {
    let total = raw.as_array().map_or(0, Vec::len);
    let mut paths = name_list(raw);
    // Only an explicitly empty list means nothing is mounted.
    if !raw.is_array() || (paths.is_empty() && total > 0) {
        return FileScope::Listed {
            paths: None,
            more: 0,
        };
    }
    paths.truncate(MOUNT_PATH_CAP);
    FileScope::Listed {
        more: total - paths.len(),
        paths: Some(paths),
    }
}

impl ApprovalBoundary {
    /// Reads `boundary`, or `None` when any required fact is missing or unknown to the card.
    pub(super) fn parse(raw: &Value) -> Option<Self> {
        let (mounts, network) = (&raw["mounts"], &raw["network"]);
        Some(Self {
            on_device: match raw["host"].as_str()? {
                "device" => true,
                "tool_host" => false,
                _ => return None,
            },
            availability: match raw["availability"].as_str()? {
                "verified" => Availability::Verified,
                "configured" => Availability::Configured,
                "unavailable" => Availability::Unavailable,
                "unknown" => Availability::Unknown,
                _ => return None,
            },
            files: match mounts["scope"].as_str()? {
                "host" => FileScope::Host,
                "device" => FileScope::Device,
                "listed" => listed_files(&mounts["paths"]),
                "unknown" => FileScope::Unknown,
                _ => return None,
            },
            files_source: source(&mounts["source"])?,
            host_access: mounts["host_access"] == true,
            network: match network["policy"].as_str()? {
                "unrestricted" => NetworkPolicy::Unrestricted,
                "on" => NetworkPolicy::On,
                "off" => NetworkPolicy::Off,
                "unknown" => NetworkPolicy::Unknown,
                _ => return None,
            },
            network_source: source(&network["source"])?,
        })
    }
}

impl ApprovalEffect {
    /// Reads `effect`, or `None` for an action the card does not know.
    pub(super) fn parse(raw: &Value) -> Option<Self> {
        Some(Self {
            action: match raw["action"].as_str()? {
                "send" => EffectAction::Send,
                "draft" => EffectAction::Draft,
                "delete" => EffectAction::Delete,
                _ => return None,
            },
            recipients: name_list(&raw["recipients"]),
            account: name_text(&raw["account"]),
            reversible: raw["reversible"].as_bool(),
            unreadable: name_list(&raw["unreadable"]),
        })
    }
}
