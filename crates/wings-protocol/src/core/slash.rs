//! Completion is discovery, never permission to dispatch a command.
#[path = "slash_retired.rs"]
mod retired;
pub(super) fn normalize_key(raw: &str) -> String {
    retired::normalize_key(raw)
}
pub(super) fn retired_keys(v: &Value) -> std::collections::HashSet<String> {
    retired::parse(v).map_or_else(Default::default, |m| m.into_keys().collect())
}
use super::*;
#[derive(Default)]
pub struct Menu {
    query: String,
    binding: u64,
    pub rows: Vec<Suggestion>,
    pub selected: usize,
    pub message: &'static str,
    /// The gateway had nothing for this argument, so it is not asked again while more is typed.
    spent: bool,
    retired: retired::RetiredCatalog,
}
const LOOKING_UP: &str = "Looking up commands…";

impl Menu {
    /// The request for the current text is on its way.
    pub fn waiting(&self) -> bool {
        self.message == LOOKING_UP
    }
    /// The text `rows` answer, once they do.
    pub fn answered(&self) -> Option<&str> {
        (!self.waiting() && !self.query.is_empty()).then_some(self.query.as_str())
    }
}
pub struct Suggestion {
    pub insert: String,
    pub label: String,
    pub detail: String,
    pub group: &'static str,
    pub kind: &'static str,
    pub opens_palette: bool,
    pub takes_arg: bool,
}

// Shared slash token rule: /usr/local and prose containing /words are prompts.
pub fn command(text: &str) -> bool {
    text.strip_prefix('/').is_some_and(|s| {
        !s.split(char::is_whitespace)
            .next()
            .unwrap_or_default()
            .contains('/')
    })
}
const NOTHING_LEFT: &str = "No more suggestions";

/// Desktop-owned command specs the popover decorates (desktop-slash-commands.ts:262-267):
/// name, aliases, and the `composer.commandDescs` English text (i18n/en.ts:3707).
const DESKTOP_SPECS: &[(&str, &[&str], &str)] = &[(
    "/journey",
    &["/learning", "/memory-graph"],
    "Open the memory graph — skills + memories over time",
)];

fn desktop_spec(cmd: &str) -> Option<(bool, &'static str)> {
    let cmd = cmd.trim().to_ascii_lowercase();
    DESKTOP_SPECS.iter().find_map(|(name, aliases, desc)| {
        if *name == cmd {
            Some((false, *desc))
        } else {
            aliases.contains(&cmd.as_str()).then_some((true, *desc))
        }
    })
}
/// desktop-slash-commands.ts:946-960 `desktopSlashDescription`: Desktop's prose
/// replaces the backend's, keeping a trailing `(usage: …)`.
fn desktop_description(cmd: &str, fallback: &str) -> String {
    let Some((_, desc)) = desktop_spec(cmd) else {
        return fallback.to_owned();
    };
    let usage = fallback
        .rfind("(usage:")
        .filter(|_| fallback.ends_with(')'))
        .map(|i| format!(" {}", &fallback[i..]))
        .unwrap_or_default();
    format!("{desc}{usage}")
}
/// desktop-slash-commands.ts:882-896: aliases stay out of the popover unless the
/// user typed one exactly.
fn hidden_alias(cmd: &str, exact: Option<&str>) -> bool {
    desktop_spec(cmd).is_some_and(|(alias, _)| alias)
        && exact.is_none_or(|q| !q.trim().eq_ignore_ascii_case(cmd.trim()))
}
fn row(
    insert: String,
    label: String,
    detail: String,
    group: &'static str,
    kind: &'static str,
) -> Suggestion {
    let takes_arg = super::slash_catalog::builtin_takes_arg(&insert);
    Suggestion {
        insert,
        label,
        detail,
        group,
        kind,
        opens_palette: false,
        takes_arg,
    }
}

pub(super) const MAX_SLASH_RESULTS: usize = 2_000;
const MAX_SLASH_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_SLASH_PREFIX_BYTES: usize = 512;

fn rows(query: &str, value: &Value) -> Vec<Suggestion> {
    // Python reports a character column, not a UTF-8 byte index. Never let a
    // malformed offset eat arguments preceding the token being completed.
    let col = usize::try_from(value["replace_from"].as_u64().unwrap_or(1)).unwrap_or(usize::MAX);
    let end = query
        .char_indices()
        .enumerate()
        .take_while(|&(n, (i, _))| n == col || i < MAX_SLASH_PREFIX_BYTES)
        .find_map(|(n, (i, _))| (n == col).then_some(i))
        .unwrap_or(query.len());
    if end > MAX_SLASH_PREFIX_BYTES || end < query.rfind(' ').map_or(1, |i| i + 1) {
        return vec![];
    }
    let prefix = &query[..end];
    let (mut out, mut bytes) = (Vec::new(), 0usize);
    for item in array(&value["items"]).iter().take(MAX_SLASH_RESULTS) {
        let token = field(item, "text");
        if token.trim().is_empty() {
            continue;
        }
        let suffix = if prefix == "/" {
            token.strip_prefix('/').unwrap_or(token)
        } else {
            token
        };
        let (display, raw_meta) = (field(item, "display").trim(), field(item, "meta").trim());
        let same_label = display.is_empty() || display == token;
        let il = prefix.len().saturating_add(suffix.len());
        let ll = if same_label { il } else { display.len() };
        if bytes
            .saturating_add(il)
            .saturating_add(ll)
            .saturating_add(raw_meta.len())
            > MAX_SLASH_BYTES
        {
            break;
        }
        if token.chars().any(char::is_control) {
            continue;
        }
        let insert = format!("{prefix}{suffix}");
        if !command(&insert) || (prefix == "/" && hidden_alias(&insert, Some(query))) {
            continue;
        }
        let label = if same_label {
            insert.clone()
        } else {
            display.to_owned()
        };
        let (kl, group, kind) = if prefix != "/" {
            ("Option", "Options", "option")
        } else if item["kind"] == "skill" {
            ("Skill", "Skills", "skill")
        } else if item["kind"] == "theme" {
            ("Theme", "Themes", "theme")
        } else {
            ("Command", "Commands", "command")
        };
        let meta = if prefix == "/" {
            desktop_description(&insert, raw_meta)
        } else {
            raw_meta.to_owned()
        };
        let detail = if meta.is_empty() {
            kl.to_owned()
        } else {
            format!("{kl} · {meta}")
        };
        let row_bytes = insert.len() + label.len() + detail.len();
        if bytes.saturating_add(row_bytes) > MAX_SLASH_BYTES {
            break;
        }
        bytes += row_bytes;
        out.push(row(insert, label, detail, group, kind));
    }
    out
}

pub(super) fn catalog_rows(value: &Value) -> Vec<Suggestion> {
    let (mut out, mut seen) = (Vec::new(), std::collections::HashSet::new());
    let skill_map = value["skills"].as_object();
    let mut push = |cmd: &str, meta: &str, is_skill: bool| -> Option<()> {
        (out.len() < MAX_SLASH_RESULTS).then_some(())?;
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return Some(());
        }
        let insert = cmd
            .strip_prefix('/')
            .map_or_else(|| format!("/{cmd}"), |_| cmd.to_owned());
        if !seen.insert(insert.to_ascii_lowercase()) || (!is_skill && hidden_alias(&insert, None)) {
            return Some(());
        }
        let (group, kind) = if is_skill {
            ("Skills", "skill")
        } else {
            ("Commands", "command")
        };
        let meta = meta.trim();
        let detail = if is_skill {
            meta.to_owned()
        } else {
            desktop_description(&insert, meta)
        };
        out.push(row(insert.clone(), insert, detail, group, kind));
        if !is_skill && let Some(last) = out.last_mut() {
            last.takes_arg =
                super::slash_catalog::entry_takes_arg(&last.insert, value["commands"].as_object());
        }
        (out.len() < MAX_SLASH_RESULTS).then_some(())
    };
    let mut fill = || -> Option<()> {
        for cat in array(&value["categories"]) {
            for (cmd, meta) in array(&cat["pairs"]).iter().filter_map(retired::pair_parts) {
                push(cmd, meta, false)?;
            }
        }
        for (key, is_skill) in [("commands", false), ("skills", true)] {
            for item in array(&value[key]) {
                push(field(item, "name"), field(item, "description"), is_skill)?;
            }
        }
        for (cmd, meta) in array(&value["pairs"])
            .iter()
            .filter_map(retired::pair_parts)
        {
            let trimmed = cmd.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_skill = skill_map.is_none_or(|m| {
                m.is_empty()
                    || m.contains_key(trimmed)
                    || m.contains_key(&format!(
                        "/{}",
                        trimmed.strip_prefix('/').unwrap_or(trimmed)
                    ))
            });
            push(trimmed, meta, is_skill)?;
        }
        Some(())
    };
    fill();
    retired::drop_from(&mut out, value);
    out
}

impl Client {
    // Supersede the old receipt by RPC id, including A -> B -> A edits. The
    // normal pending owner lookup already drops receipts for closed views.
    pub fn reset_slash(&mut self) {
        if self.slash.query.is_empty() {
            return;
        }
        let owner = Some(self.view_id);
        self.pending
            .retain(|_, p| p.owner != owner || !matches!(p.action, Action::Slash));
        let binding = self.binding;
        self.slash.reset_keeping_retired(binding);
    }
    pub fn dismiss_slash(&mut self) {
        self.reset_slash();
        self.slash.query = self.draft.clone();
        self.slash.binding = self.binding;
    }
    pub fn slash_result(&mut self, value: Option<&Value>) {
        if self.slash.query != self.draft
            || self.slash.binding != self.binding
            || value.is_some_and(|v| !self.in_scope(v))
        {
            if value.is_none_or(|v| self.in_scope(v)) {
                self.reset_slash();
            }
            return;
        }
        let (binding, draft) = (self.binding, self.draft.clone());
        if draft == "/"
            && let Some(v) = value
        {
            let profile = self.profile().to_owned();
            self.record_slash_catalog(&profile, v);
        }
        self.slash.rows = value
            .map(|v| {
                if draft == "/" {
                    let cat = catalog_rows(v);
                    if !cat.is_empty() {
                        return cat;
                    }
                }
                rows(&draft, v)
            })
            .unwrap_or_default();
        super::slash_fallback::apply(&draft, &mut self.slash.rows);
        self.slash.finish_retired(value, &draft, binding);
        self.slash.selected = 0;
        self.slash.message = if value.is_none() && self.slash.rows.is_empty() {
            "Command suggestions unavailable"
        } else if self.slash.rows.is_empty() {
            NOTHING_LEFT
        } else {
            ""
        };
    }
    /// Call after debouncing a draft edit, only with a caret at the end.
    /// Selection and timing are owned by the toolkit, not the session.
    /// Desktop gates the `/` menu on the gateway alone: a chat whose
    /// `session.create` is still pending keeps an editable composer and asks
    /// with the tile's profile instead of a session id
    /// (use-slash-completions.ts:84-89, composer/index.tsx:543-549,555-558).
    pub fn complete_slash(&mut self) {
        if !command(&self.draft)
            || self.draft.contains(['\n', '\r', '\t'])
            || self.draft.len() > MAX_SLASH_PREFIX_BYTES
            || self.retry
            || self.phase != Phase::Online
        {
            self.reset_slash();
            return;
        }
        if self.slash.query == self.draft && self.slash.binding == self.binding {
            return;
        }
        let spent = (self.slash.spent || self.slash.message == NOTHING_LEFT)
            && self.slash.binding == self.binding
            && self.slash.query.contains(' ')
            && self.draft.starts_with(&self.slash.query);
        self.dismiss_slash();

        if let Some((head, rest)) = self.draft.split_once(' ') {
            if head.eq_ignore_ascii_case("/skin") {
                let needle = rest.trim().to_ascii_lowercase();
                self.slash.rows = retired::DESKTOP_THEMES
                    .iter()
                    .filter(|(id, label)| {
                        needle.is_empty()
                            || id.contains(&needle)
                            || label.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|(id, label)| {
                        row(
                            format!("/skin {id}"),
                            (*label).into(),
                            format!("/skin {id}"),
                            "Themes",
                            "theme",
                        )
                    })
                    .collect();
                self.slash.selected = 0;
                self.slash.message = if self.slash.rows.is_empty() {
                    NOTHING_LEFT
                } else {
                    ""
                };
                return;
            }
            if ["/resume", "/sessions", "/switch"]
                .iter()
                .any(|c| head.eq_ignore_ascii_case(c))
            {
                let needle = rest.trim().to_lowercase();
                let mut items: Vec<Suggestion> = self
                    .sessions
                    .iter()
                    .filter(|s| {
                        needle.is_empty()
                            || s.title.to_lowercase().contains(&needle)
                            || s.id.to_lowercase().contains(&needle)
                    })
                    .take(7)
                    .map(|s| {
                        row(
                            format!("/resume {}", s.id),
                            s.title.clone(),
                            s.detail.clone(),
                            "Chats",
                            "session",
                        )
                    })
                    .collect();
                let mut browse = row(
                    "/resume".into(),
                    "Browse all chats…".into(),
                    String::new(),
                    "Chats",
                    "session",
                );
                browse.opens_palette = true;
                items.push(browse);
                self.slash.rows = items;
                self.slash.selected = 0;
                self.slash.message = "";
                return;
            }
        }

        let prose = |(head, _): (&str, &str)| super::slash_prose::takes_prose(head);
        if spent || self.draft.split_once(' ').is_some_and(prose) {
            self.slash.spent = true;
            return;
        }

        // Bare `/` fetches `commands.catalog` (grouped Commands + Skills).
        let (method, mut args) = if self.draft == "/" {
            ("commands.catalog", json!({}))
        } else {
            ("complete.slash", json!({"text": self.draft}))
        };
        if !self.chat.id.is_empty() {
            args["session_id"] = json!(self.chat.id);
        }
        self.slash.message = LOOKING_UP;
        let before = self.next_id;
        self.rpc(Action::Slash, method, args);
        if self.next_id == before || !self.pending.contains_key(&self.next_id) {
            self.reset_slash();
        }
    }
    pub(super) fn slash_send(&mut self) -> bool {
        let trimmed = self.draft.trim_start();
        if !command(trimmed) || slash_exec::parse_slash(trimmed).is_none() {
            return false;
        }
        let raw = std::mem::take(&mut self.draft);
        self.execute_slash(raw)
    }
}

pub(super) fn render_catalog(value: &Value) -> String {
    let entries = catalog_rows(value);
    let mut cmds = Vec::new();
    let mut skills = Vec::new();
    for item in entries {
        let line = if item.detail.is_empty() {
            format!("  {}", item.insert)
        } else {
            format!("  {} — {}", item.insert, item.detail)
        };
        if item.kind == "skill" {
            skills.push(line);
        } else {
            cmds.push(line);
        }
    }
    let mut lines = Vec::new();
    if !cmds.is_empty() {
        lines.push("Commands:".to_owned());
        lines.extend(cmds);
    }
    if !skills.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("Skills:".to_owned());
        lines.extend(skills);
    }
    if lines.is_empty() {
        "No commands available.".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
#[path = "slash_tests.rs"]
pub(super) mod tests;
