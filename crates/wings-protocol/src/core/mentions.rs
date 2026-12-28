//! `@` mention trigger detection, `complete.path` RPC autocomplete, agent handles,
//! starter directives, and Tab folder descent.
use super::*;

const REF_STARTERS: &[(&str, &str)] = &[
    ("file", "Attach a file reference"),
    ("folder", "Attach a folder reference"),
    ("url", "Attach a URL reference"),
    ("image", "Attach an image reference"),
    ("tool", "Attach a tool reference"),
    ("git", "Attach git context"),
];

const SIMPLE_REFS: &[(&str, &str, &str)] = &[
    ("@diff", "diff", "Working tree git diff"),
    ("@staged", "staged", "Staged git diff"),
];

/// Cap raw gateway `complete.path` items processed per reply.
const MAX_AT_RESULTS: usize = 2_000;
#[derive(Clone, Debug)]
pub struct MentionItem {
    pub kind: &'static str,
    pub group: &'static str,
    pub insert: String,
    pub label: String,
    pub detail: String,
    pub is_folder: bool,
    pub is_starter: bool,
}

#[derive(Default)]
pub struct MentionMenu {
    pub active: bool,
    pub token_start: usize,
    pub token_end: usize,
    pub query: String,
    pub binding: u64,
    pub loading: bool,
    pub rows: Vec<MentionItem>,
    pub selected: usize,
    dismissed_query: Option<String>,
    asked: Option<String>,
}

impl MentionMenu {
    pub fn visible(&self) -> bool {
        self.active && (self.loading || !self.rows.is_empty())
    }
}

/// Detect an active `@query` token ending at `caret` (byte index).
pub fn active_at_token(text: &str, caret: usize) -> Option<(usize, usize, &str)> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    let before = &text[..caret];
    let token_start = before.rfind(|c: char| c.is_whitespace()).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    let query = token.strip_prefix('@')?;
    if query.contains(char::is_whitespace) {
        return None;
    }
    Some((token_start, caret, query))
}

fn starter_items(query: &str) -> Vec<MentionItem> {
    let q = query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for &(kind, meta) in REF_STARTERS {
        if q.is_empty() || kind.starts_with(&q) || format!("{kind}:").starts_with(&q) {
            out.push(MentionItem {
                kind,
                group: "Directives",
                insert: format!("@{kind}:"),
                label: format!("@{kind}:"),
                detail: meta.to_owned(),
                is_folder: false,
                is_starter: true,
            });
        }
    }
    for &(token, kind, meta) in SIMPLE_REFS {
        let bare = token.trim_start_matches('@');
        if q.is_empty() || bare.starts_with(&q) {
            out.push(MentionItem {
                kind,
                group: "Directives",
                insert: token.to_owned(),
                label: token.to_owned(),
                detail: meta.to_owned(),
                is_folder: false,
                is_starter: false,
            });
        }
    }
    out
}

pub const MENTION_NOTE_LEAD: &str = "[@mentions resolved from the Bot Mode roster";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RosterAgent {
    pub name: String,
    pub handle: String,
    pub ui_title: String,
    pub title: String,
    pub display_name: String,
    pub display_name_from_machine: bool,
    pub description: String,
    pub color: Option<String>,
    pub orb_inverted: bool,
    pub previous_names: Vec<String>,
    pub hermes_handle_taken: bool,
    /// `profiles.list` row `has_avatar` (tui_gateway/methods_profiles.py:267): Desktop
    /// reads `profiles.get_asset` only for rows that set it (portal-agent-avatar-sync.ts:166-168).
    pub has_avatar: bool,
}

impl RosterAgent {
    pub fn from_name(name: String) -> Self {
        Self {
            name,
            ..Default::default()
        }
    }

    pub fn from_profile_row(row: &Value) -> Option<Self> {
        let name = field(row, "name").trim();
        if name.is_empty() {
            return None;
        }
        let meta = &row["ui_meta"]["hermes-bots"];
        let pick = |a: &str, b: &str| {
            let a = a.trim();
            if a.is_empty() { b.trim() } else { a }.to_owned()
        };
        let color = pick(field(meta, "color"), field(row, "color"));
        Some(Self {
            name: name.to_owned(),
            handle: field(row, "handle").trim().to_owned(),
            ui_title: field(meta, "title").trim().to_owned(),
            title: pick(field(row, "bot_title"), field(row, "title")),
            display_name: field(row, "display_name").trim().to_owned(),
            display_name_from_machine: row["display_name_from_machine"] == true,
            description: pick(field(meta, "description"), field(row, "description")),
            color: (!color.is_empty()).then_some(color),
            orb_inverted: pick(field(meta, "shape"), field(row, "shape")).ends_with(":inv"),
            previous_names: array(&row["previous_names"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            hermes_handle_taken: false,
            has_avatar: row["has_avatar"] == true,
        })
    }

    pub fn title_text(&self) -> &str {
        if !self.ui_title.is_empty() {
            &self.ui_title
        } else if !self.title.is_empty() {
            &self.title
        } else {
            ""
        }
    }
}

pub fn claim_default_handles(rows: &mut [RosterAgent]) {
    if rows
        .iter()
        .any(|r| r.name.trim().eq_ignore_ascii_case("hermes"))
    {
        for row in rows.iter_mut() {
            if row.name.trim().eq_ignore_ascii_case("default") {
                row.hermes_handle_taken = true;
            }
        }
    }
}

pub fn bot_handle(row: &RosterAgent) -> String {
    if !row.handle.is_empty()
        && row.handle != row.name
        && !(row.hermes_handle_taken && row.handle.eq_ignore_ascii_case("hermes"))
    {
        return row.handle.clone();
    }
    if row.name.trim().eq_ignore_ascii_case("default") && !row.hermes_handle_taken {
        "hermes".into()
    } else {
        row.name.clone()
    }
}

pub fn canonical_target(row: &RosterAgent) -> String {
    if row.name.trim().eq_ignore_ascii_case("default") && !row.hermes_handle_taken {
        "hermes".into()
    } else {
        row.name.clone()
    }
}

fn is_valid_mention_token(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn mention_name_forms(value: &str) -> Vec<String> {
    let lower = value.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    let collapsed: String = lower
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-')
        .collect();

    let mut out = Vec::new();
    for form in [slug, collapsed] {
        if !form.is_empty()
            && is_valid_mention_token(&form)
            && !matches!(
                form.as_str(),
                "all" | "everyone" | "user" | "default" | "hermes"
            )
            && !out.contains(&form)
        {
            out.push(form);
        }
    }
    out
}

pub fn bot_mention_tag(row: &RosterAgent) -> String {
    for friendly in [&row.ui_title, &row.title, &row.display_name] {
        let forms = mention_name_forms(friendly);
        if let Some(first) = forms.into_iter().next() {
            return first;
        }
    }
    bot_handle(row)
}

pub fn roster_display_name(row: &RosterAgent) -> String {
    for candidate in [&row.ui_title, &row.title, &row.display_name] {
        if !candidate.trim().is_empty() {
            return candidate.trim().to_owned();
        }
    }
    if row.name.trim().eq_ignore_ascii_case("default") {
        return "Hermes".into();
    }
    row.name
        .replace(['-', '_'], " ")
        .split_whitespace()
        .map(|w| {
            let mut chs = w.chars();
            match chs.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_code_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("```") {
            i += 3;
            if let Some(end) = text[i..].find("```") {
                i += end + 3;
            } else {
                break;
            }
            out.push(' ');
        } else if bytes[i] == b'`' {
            i += 1;
            let start = i;
            let mut found = None;
            while i < bytes.len() && bytes[i] != b'\n' {
                if bytes[i] == b'`' {
                    found = Some(i);
                    break;
                }
                i += 1;
            }
            if let Some(end) = found {
                i = end + 1;
                out.push(' ');
            } else {
                out.push('`');
                i = start;
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn extract_at_tokens(prose: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = prose.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let preceded_ok = i == 0
                || prose[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if preceded_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] == b'-')
                {
                    end += 1;
                }
                if end > start && bytes[start].is_ascii_alphanumeric() {
                    tokens.push(prose[start..end].to_ascii_lowercase());
                }
                i = end;
                continue;
            }
        }
        let ch = prose[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    tokens
}

pub fn resolve_roster_mentions<'a>(
    text: &str,
    roster: &'a [RosterAgent],
    active_profile: &str,
) -> Vec<&'a RosterAgent> {
    let prose = strip_code_spans(text);
    let tokens = extract_at_tokens(&prose);
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut by_form: HashMap<String, Option<usize>> = HashMap::new();
    for (idx, bot) in roster.iter().enumerate() {
        if bot.name.is_empty() || bot.name.eq_ignore_ascii_case(active_profile) {
            continue;
        }
        let mut forms: Vec<String> = Vec::new();
        let mut push_form = |f: String| {
            let low = f.to_ascii_lowercase();
            if !low.is_empty() && !forms.contains(&low) {
                forms.push(low);
            }
        };
        push_form(bot_handle(bot));
        push_form(bot.name.clone());
        if !bot.handle.is_empty()
            && !(bot.hermes_handle_taken && bot.handle.eq_ignore_ascii_case("hermes"))
        {
            push_form(bot.handle.clone());
        }
        for friendly in [&bot.ui_title, &bot.title, &bot.display_name] {
            for form in mention_name_forms(friendly) {
                push_form(form);
            }
        }
        for form in forms {
            match by_form.get(&form) {
                Some(Some(existing)) if *existing != idx => {
                    by_form.insert(form, None);
                }
                None => {
                    by_form.insert(form, Some(idx));
                }
                _ => {}
            }
        }
    }

    for (idx, bot) in roster.iter().enumerate() {
        if bot.name.is_empty() || bot.name.eq_ignore_ascii_case(active_profile) {
            continue;
        }
        for prev in &bot.previous_names {
            for form in mention_name_forms(prev) {
                by_form.entry(form).or_insert(Some(idx));
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for token in tokens {
        if let Some(Some(idx)) = by_form.get(&token)
            && seen.insert(*idx)
        {
            out.push(&roster[*idx]);
        }
    }
    out
}
/// Build the agent-only resolved roster note appended to `api_text` on send (Desktop `plugin.tsx:942-984`).
pub fn build_roster_mention_note(
    text: &str,
    roster: &[RosterAgent],
    active_profile: &str,
) -> Option<String> {
    if text.contains(MENTION_NOTE_LEAD) {
        return None;
    }
    let mentioned = resolve_roster_mentions(text, roster, active_profile);
    if mentioned.is_empty() {
        return None;
    }
    let lines: Vec<String> = mentioned
        .into_iter()
        .map(|bot| {
            let handle = bot_handle(bot);
            let target = canonical_target(bot);
            let title = bot.title_text();
            let mut line = format!("@{handle} = agent profile \"{}\"", bot.name);
            if !title.is_empty() {
                line.push_str(&format!(" (\"{title}\")"));
            }
            if handle != target {
                line.push_str(&format!(" (message_agent target: \"{target}\")"));
            }
            line
        })
        .collect();
    Some(format!(
        "\n\n{MENTION_NOTE_LEAD} — the user is referring to: {}. If they want one of these agents contacted, compose your own message and send it with your message_agent tool (agents on other connected machines are reachable too — the Desktop relays it); never forward the user\u{2019}s text verbatim. If this session has no message_agent tool, agent messaging is unavailable here — say so.]",
        lines.join("; ")
    ))
}
fn agent_items(
    roster: &[RosterAgent],
    active_profile: &str,
    query: &str,
) -> (Vec<MentionItem>, Vec<String>) {
    if query.contains(':') || query.contains('/') {
        return (Vec::new(), Vec::new());
    }
    let q = query.trim().to_lowercase();
    let mut items = Vec::new();
    let mut claimed = Vec::new();
    for bot in roster {
        if bot.name.is_empty() || bot.name.eq_ignore_ascii_case(active_profile) {
            continue;
        }
        let handle = bot_handle(bot);
        let tag = bot_mention_tag(bot);
        let display = roster_display_name(bot);
        if !q.is_empty()
            && !tag.to_lowercase().starts_with(&q)
            && !handle.to_lowercase().starts_with(&q)
            && !display.to_lowercase().starts_with(&q)
            && !bot.name.to_lowercase().starts_with(&q)
        {
            continue;
        }
        let insert = format!("@{tag}");
        claimed.push(format!("@{}", bot.name).to_ascii_lowercase());
        claimed.push(format!("@{handle}").to_ascii_lowercase());
        claimed.push(insert.to_ascii_lowercase());
        items.push(MentionItem {
            kind: "agent",
            group: "Agents",
            insert: insert.clone(),
            label: insert,
            detail: format!("Agent · {display}"),
            is_folder: false,
            is_starter: false,
        });
        if items.len() >= 8 {
            break;
        }
    }
    (items, claimed)
}
fn classify_gateway_item(item: &Value) -> Option<MentionItem> {
    let text = field(item, "text").trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let display = field(item, "display").trim();
    let meta = field(item, "meta").trim();
    let text_label = || if display.is_empty() { text } else { display }.to_owned();
    for &(kind, _) in REF_STARTERS {
        let prefix = format!("@{kind}:");
        if let Some(rest) = text.strip_prefix(&prefix) {
            let is_starter = rest.is_empty();
            let is_folder = kind == "folder" || rest.ends_with('/');
            let label = if !display.is_empty() {
                display.to_owned()
            } else if rest.is_empty() {
                prefix.clone()
            } else {
                rest.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(rest)
                    .to_owned()
            };
            let detail = if !meta.is_empty() { meta } else { rest }.to_owned();
            return Some(MentionItem {
                kind,
                group: if is_starter { "Directives" } else { "Files" },
                insert: text.to_owned(),
                label,
                detail,
                is_folder,
                is_starter,
            });
        }
    }
    if text == "@diff" || text == "@staged" {
        return Some(MentionItem {
            kind: if text == "@diff" { "diff" } else { "staged" },
            group: "Directives",
            insert: text.to_owned(),
            label: text_label(),
            detail: meta.to_owned(),
            is_folder: false,
            is_starter: false,
        });
    }
    let is_folder = text.ends_with('/');
    let is_path = is_folder || text.contains('/');
    Some(MentionItem {
        kind: if is_folder {
            "folder"
        } else if is_path {
            "file"
        } else {
            "simple"
        },
        group: if is_path { "Files" } else { "Directives" },
        insert: text.to_owned(),
        label: text_label(),
        detail: meta.to_owned(),
        is_folder,
        is_starter: text.starts_with('@') && text.ends_with(':'),
    })
}
impl Client {
    pub fn reset_at(&mut self) {
        let owner = Some(self.view_id);
        self.pending
            .retain(|_, p| p.owner != owner || !matches!(p.action, Action::PathComplete));
        self.mentions = MentionMenu::default();
    }
    pub fn dismiss_at(&mut self) {
        let q = self.mentions.query.clone();
        let binding = self.binding;
        self.reset_at();
        self.mentions.binding = binding;
        self.mentions.dismissed_query = Some(q);
    }
    pub fn complete_at(&mut self, caret: usize) {
        let Some((start, end, query)) = active_at_token(&self.draft, caret) else {
            self.reset_at();
            return;
        };
        let query = query.to_owned();
        if self.mentions.dismissed_query.as_deref() == Some(query.as_str())
            && self.mentions.binding == self.binding
        {
            return;
        }
        self.mentions.dismissed_query = None;
        let owner = Some(self.view_id);
        self.pending
            .retain(|_, p| p.owner != owner || !matches!(p.action, Action::PathComplete));
        let roster = self.effective_roster();
        let (mut immediate, _) = agent_items(&roster, self.profile(), &query);
        immediate.extend(starter_items(&query));
        self.mentions.active = true;
        self.mentions.token_start = start;
        self.mentions.token_end = end;
        self.mentions.query = query.clone();
        self.mentions.binding = self.binding;
        self.mentions.rows = immediate;
        self.mentions.selected = 0;
        if self.phase != Phase::Online || self.opening() || self.retry {
            self.mentions.loading = false;
            return;
        }
        let word = if let Some((k, _)) = REF_STARTERS
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&query))
        {
            format!("@{k}:")
        } else {
            format!("@{query}")
        };
        let mut params = json!({"word": word});
        if !self.chat.id.is_empty() {
            params["session_id"] = json!(self.chat.id);
        }
        if let Some(cwd) = &self.chat.cwd {
            params["cwd"] = json!(cwd);
        }
        let asked = params.to_string();
        if let Some(v) = self.kept_listing(&asked) {
            self.mentions.asked = None;
            return self.at_result(Some(&v));
        }
        self.mentions.asked = Some(asked);
        self.mentions.loading = true;
        self.rpc(Action::PathComplete, "complete.path", params);
        if self.phase != Phase::Online {
            self.mentions.loading = false;
        }
    }
    pub(super) fn at_result(&mut self, value: Option<&Value>) {
        if !self.mentions.active
            || self.mentions.binding != self.binding
            || value.is_some_and(|v| !self.in_scope(v))
        {
            return;
        }
        self.mentions.loading = false;
        if let (Some(asked), Some(v)) = (self.mentions.asked.take(), value) {
            self.keep_listing(asked, v);
        }
        let query = self.mentions.query.clone();
        let roster = self.effective_roster();
        let (mut merged, claimed) = agent_items(&roster, self.profile(), &query);
        let mut gw = value
            .map_or(&[][..], |v| array(&v["items"]))
            .iter()
            .take(MAX_AT_RESULTS)
            .filter_map(classify_gateway_item)
            .peekable();
        if gw.peek().is_none() {
            merged.extend(starter_items(&query));
        } else {
            let mut seen: std::collections::HashSet<String> = claimed
                .into_iter()
                .chain(merged.iter().map(|e| e.insert.to_ascii_lowercase()))
                .collect();
            merged.extend(gw.filter(|i| seen.insert(i.insert.to_ascii_lowercase())));
        }
        self.mentions.rows = merged;
        if self.mentions.selected >= self.mentions.rows.len() {
            self.mentions.selected = 0;
        }
    }
    /// Returns `Some(new_caret)` when an `@` completion was applied.
    pub fn accept_at(&mut self, index: Option<usize>, tab_descend: bool) -> Option<usize> {
        if !self.mentions.active {
            return None;
        }
        let idx = index.unwrap_or(self.mentions.selected);
        let item = self.mentions.rows.get(idx)?.clone();
        let start = self.mentions.token_start.min(self.draft.len());
        let end = self.mentions.token_end.min(self.draft.len());
        if self.mentions.binding != self.binding
            || start >= end
            || !self.draft.is_char_boundary(start)
            || !self.draft.is_char_boundary(end)
            || self.draft[start..end].strip_prefix('@') != Some(self.mentions.query.as_str())
        {
            self.reset_at();
            return None;
        }
        let bare = item
            .insert
            .strip_prefix("@folder:")
            .or_else(|| item.insert.strip_prefix("@file:"))
            .unwrap_or(item.insert.trim_start_matches('@'));
        if tab_descend && item.is_folder {
            let scope = if self.mentions.query.starts_with("folder:") {
                "folder:"
            } else {
                ""
            };
            let descended = format!("@{scope}{}/", bare.trim_end_matches('/'));
            let new_caret = start + descended.len();
            self.draft.replace_range(start..end, &descended);
            self.complete_at(new_caret);
            return Some(new_caret);
        }
        if item.is_starter {
            let new_caret = start + item.insert.len();
            self.draft.replace_range(start..end, &item.insert);
            self.complete_at(new_caret);
            return Some(new_caret);
        }
        let insert = if item.is_folder && !item.insert.starts_with("@folder:") {
            format!("@folder:{} ", bare.trim_end_matches('/'))
        } else if item.kind == "file" && !item.insert.starts_with("@file:") {
            format!("@file:{bare} ")
        } else {
            format!("{} ", item.insert)
        };
        let new_caret = start + insert.len();
        self.draft.replace_range(start..end, &insert);
        self.reset_at();
        Some(new_caret)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mentions_guards_stale_draft_foreign_profile_and_folder_prefix() {
        let nbsp = "hi\u{00a0}@café";
        assert_eq!(active_at_token("user@example.com", 16), None);
        assert_eq!(active_at_token(nbsp, nbsp.len()), Some((4, 10, "café")));
        let mut r = ["Default", "Hermes"].map(|n| RosterAgent::from_name(n.into()));
        r[0].handle = "Hermes".into();
        claim_default_handles(&mut r);
        assert!(r[0].hermes_handle_taken && bot_handle(&r[0]) == "Default");
        let hits = resolve_roster_mentions("`@hermes` @hermes", &r, "x");
        assert_eq!((hits.len(), hits[0].name.as_str()), (1, "Hermes"));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.tools_test_owner(0, "default");
        (c.phase, c.chat.id, c.draft) = (Phase::Online, "s1".into(), "@FILE".into());
        c.complete_at(5);
        let ev = rx.try_recv().unwrap();
        assert!(matches!(ev, Command::Rpc { params, .. } if params["word"] == "@file:"));
        let foreign = json!({"profile": "other", "items": [{"text": "@file:leak.rs"}]});
        c.at_result(Some(&foreign));
        assert!(c.mentions.loading);
        c.at_result(Some(&json!({"items": [{"text": "@file:src/"}]})));
        assert!(c.accept_at(Some(0), false) == Some(12) && c.draft == "@folder:src ");
        c.draft = "hi @fi".into();
        c.complete_at(6);
        c.draft = "hello world".into();
        assert!(c.accept_at(Some(0), false).is_none() && c.draft == "hello world");
        assert!(!c.mentions.active);
    }
    #[test]
    fn at_result_caps_items_and_dedups_case_insensitively() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut c, mut bot) = (Client::new(tx), RosterAgent::from_name("AlphaBot".into()));
        (bot.handle, bot.display_name) = ("alpha".into(), "Helper".into());
        (c.roster_rows, c.phase, c.draft) = (vec![bot], Phase::Online, "@".into());
        c.complete_at(1);
        c.mentions.selected = 999;
        let seed = "@HELPER @ALPHA @ALPHABOT @file:First.rs @file:first.rs @file:Second.rs @file:SECOND.rs";
        let mut items: Vec<Value> = seed.split(' ').map(|t| json!({"text": t})).collect();
        for i in 0..5_000 {
            items.push(json!({"text": if i % 2 == 0 { "@file:Dup.rs" } else { "@file:dup.rs" }}));
        }
        c.at_result(Some(&json!({"items": items})));
        let got: Vec<&str> = c.mentions.rows.iter().map(|r| r.insert.as_str()).collect();
        let want = [
            "@helper",
            "@file:First.rs",
            "@file:Second.rs",
            "@file:Dup.rs",
        ];
        assert!(c.mentions.selected == 0 && got == want);
        let cap = MAX_AT_RESULTS;
        let uniq: Vec<_> = (0..cap + 2_000)
            .map(|i| json!({"text": format!("@file:u{i}")}))
            .collect();
        c.at_result(Some(&json!({"items": uniq})));
        let (rows, last) = (&c.mentions.rows, format!("@file:u{}", cap - 1));
        assert!(rows.len() == 1 + cap && rows[cap].insert == last);
        c.at_result(Some(&json!({"items":[{"text":""},{"text":"bad\nctrl"}]})));
        assert!(c.mentions.rows.iter().any(|r| r.insert == "@file:"));
    }
}
