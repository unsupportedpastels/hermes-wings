//! What a voice says of a reply: code, links and identifiers are left out, and the text is cut into
//! sentences that can be spoken one by one.
//!
//! Ports Desktop `lib/speech-text.ts`. What cannot be spoken becomes silence, never a placeholder
//! word, because the reply can be in any language.

/// Shorter pieces ("e.g. ", "1. ") wait for the sentence they belong to.
const MIN_SENTENCE_CHARS: usize = 24;
const ENDS: &[char] = &['.', '!', '?', '…', '。', '！', '？'];
const CLOSERS: &[char] = &['"', '\'', '”', '’', ')', ']'];
const THINKING: &[&str] = &[
    "processing",
    "thinking",
    "reasoning",
    "analyzing",
    "pondering",
    "contemplating",
    "musing",
    "cogitating",
    "ruminating",
    "deliberating",
    "mulling",
    "reflecting",
    "computing",
    "synthesizing",
    "formulating",
    "brainstorming",
];
const FILE_TYPES: &[&str] = &[
    "wav", "ogg", "mp3", "flac", "m4a", "aac", "py", "pyc", "ts", "tsx", "js", "jsx", "mjs", "cjs",
    "json", "yaml", "yml", "toml", "md", "mdx", "txt", "csv", "xlsx", "xls", "pdf", "png", "jpg",
    "jpeg", "gif", "webp", "svg", "log", "sql", "sh", "bash", "zsh", "rs", "go", "java", "rb",
    "php", "html", "css", "lock", "tar", "gz", "zip", "db", "sqlite", "sqlite3", "onnx", "pt",
    "bin", "env", "ini", "conf", "cfg", "xml",
];

/// Cuts text that arrives in pieces into whole sentences, in order.
#[derive(Debug, Default)]
pub struct Sentences {
    rest: String,
}

impl Sentences {
    /// Adds text and returns the sentences it completes. A code block or table stays in one piece,
    /// so that [`speakable`] can recognize it.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.rest.push_str(text);
        let (mut out, mut start, mut ended) = (Vec::new(), 0, false);
        let (mut code, mut line) = (false, 0);
        let mut chars = self.rest.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            if ENDS.contains(&c) {
                ended = true;
            } else if !(ended && CLOSERS.contains(&c)) {
                if ended && c.is_whitespace() && !code && !is_block(&self.rest[line..at]) {
                    let next = chars.peek().map_or(self.rest.len(), |n| n.0);
                    let sentence = self.rest[start..next].trim();
                    if sentence.chars().count() >= MIN_SENTENCE_CHARS {
                        out.push(sentence.to_owned());
                        start = next;
                    }
                }
                ended = false;
            }
            if c == '\n' {
                code ^= is_fence(&self.rest[line..at]);
                line = at + 1;
            }
        }
        self.rest.drain(..start);
        out
    }

    /// Whether what is left already reads as a finished sentence.
    pub fn rests_on_a_sentence(&self) -> bool {
        let open = self.rest.split('\n').filter(|l| is_fence(l)).count() % 2 == 1;
        let last = self.rest.rsplit('\n').next().unwrap_or_default();
        !open
            && !is_block(last)
            && self
                .rest
                .trim_end()
                .ends_with([ENDS, &[':']].concat().as_slice())
    }

    /// Hands out what is left.
    pub fn flush(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.rest).trim().to_owned();
        (!rest.is_empty()).then_some(rest)
    }
}

/// Whether a line opens or closes a code block. A one-line block does both.
fn is_fence(line: &str) -> bool {
    let fence = line.trim_start().strip_prefix("```");
    fence.is_some_and(|rest| !rest.contains("```"))
}

/// Whether a line belongs to a code block's edge or a table.
fn is_block(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with('|')
}

/// The words of `text` a voice should say. Empty when there are none.
pub fn speakable(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines = without_code_blocks(&text);
    let lines = with_table_headers_only(&lines);
    let flat = flatten(&lines);
    let flat = without_thinking_prefix(&flat);
    let flat = without_links_and_code(flat);
    let mut out = String::with_capacity(flat.len());
    for word in flat.split_whitespace().map(without_identifiers) {
        for part in word.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(part);
        }
    }
    // A colon orphaned when its link or code was left out would make the voice hang.
    if out.ends_with(':') {
        out.pop();
        out.push('.');
    }
    if out.chars().any(char::is_alphanumeric) {
        out
    } else {
        String::new()
    }
}

fn without_code_blocks(text: &str) -> Vec<&str> {
    let mut inside = false;
    text.split('\n')
        .filter(|line| {
            if line.trim_start().starts_with("```") {
                inside ^= is_fence(line);
                return false;
            }
            let status = line.trim_start().get(..21);
            let status = status.is_some_and(|s| s.eq_ignore_ascii_case("operation interrupted"));
            !inside && !status
        })
        .collect()
}

/// The cells of a table row, or `None` for any other line.
fn cells(line: &str) -> Option<Vec<String>> {
    let row = line.trim_start_matches(['>', ' ']).trim_end();
    let row = row.replace("\\|", "\u{1}");
    if !row.contains('|') {
        return None;
    }
    let row = row.strip_prefix('|').unwrap_or(&row);
    let row = row.strip_suffix('|').unwrap_or(row);
    let cell = |c: &str| c.replace('\u{1}', " ").trim().to_owned();
    Some(row.split('|').map(cell).collect())
}

fn is_rule(cells: &[String]) -> bool {
    cells.iter().all(|cell| {
        let dashes = cell.trim_matches(':');
        dashes.len() >= 3 && dashes.bytes().all(|b| b == b'-')
    })
}

/// A table is announced by its header; its body is left to the screen.
fn with_table_headers_only(lines: &[&str]) -> Vec<String> {
    let (mut out, mut at) = (Vec::new(), 0);
    while at < lines.len() {
        let head = cells(lines[at]);
        let rule = lines.get(at + 1).and_then(|l| cells(l));
        let table = head
            .zip(rule)
            .filter(|(h, r)| h.len() == r.len() && is_rule(r));
        let Some((head, _)) = table else {
            out.push(lines[at].to_owned());
            at += 1;
            continue;
        };
        let head: Vec<String> = head.into_iter().filter(|c| !c.is_empty()).collect();
        let mut head = head.join(", ");
        if !head.is_empty() && !head.ends_with(['.', '!', '?', ':']) {
            head.push('.');
        }
        out.push(head);
        at += 2;
        while lines.get(at).is_some_and(|l| cells(l).is_some()) {
            at += 1;
        }
    }
    out
}

/// Joins lines into running text: a blank line ends a sentence, a single break is a space.
fn flatten(lines: &[String]) -> String {
    let (mut out, mut blank) = (String::new(), false);
    for line in lines {
        let line = line.trim();
        let line = line.trim_start_matches(['>', ' ']);
        let title = line.trim_start_matches('#');
        let line = if title.starts_with(' ') { title } else { line };
        let line = ["- ", "+ ", "* "]
            .iter()
            .find_map(|b| line.strip_prefix(b))
            .unwrap_or(line)
            .trim();
        if line.is_empty() {
            blank = true;
            continue;
        }
        let word_split = out.ends_with('-')
            && out.chars().rev().nth(1).is_some_and(char::is_alphabetic)
            && line.starts_with(char::is_alphabetic);
        if blank && !out.is_empty() {
            let said = out.trim_end_matches(['*', '_', '~', '`', '>', '"', '\'', '’', '”', ')']);
            out.push_str(if said.ends_with(ENDS) { " " } else { ". " });
        } else if word_split {
            out.pop();
        } else if !out.is_empty() {
            out.push(' ');
        }
        blank = false;
        match line.strip_suffix(':') {
            Some(start) => {
                out.push_str(start);
                out.push('.');
            }
            None => out.push_str(line),
        }
    }
    out
}

/// Drops a status such as "(o_o) thinking... " from the start.
fn without_thinking_prefix(text: &str) -> &str {
    let bare = text.trim_start();
    let bare = match bare.strip_prefix('(').and_then(|b| b.split_once(')')) {
        Some((face, rest)) if face.chars().count() <= 48 => rest.trim_start(),
        _ => bare,
    };
    let status = bare.split_once("...").filter(|(word, _)| {
        let word = word.to_ascii_lowercase();
        THINKING.contains(&word.as_str())
    });
    status.map_or(text, |(_, rest)| rest)
}

/// Keeps the words of links and inline code; drops addresses, attachments, markup and emoji.
fn without_links_and_code(text: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(c) = rest.chars().next() {
        let bare = rest
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            || rest
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("http://"));
        if bare || rest.starts_with("MEDIA:") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            // The sentence keeps its own punctuation.
            let kept = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
            rest = &rest[kept.len()..];
            continue;
        }
        if c == '['
            && let Some((words, after)) = rest[1..].split_once("](")
            && !words.contains(['[', ']'])
            && let Some(end) = after.find(')')
        {
            out.push_str(&without_links_and_code(words));
            rest = &after[end + 1..];
            continue;
        }
        match c {
            '`' | '*' | '>' | '#' => {}
            '_' | '~' if !joins_words(&out, &rest[1..]) => {}
            '\u{1F000}'..='\u{1FAFF}' | '\u{2600}'..='\u{27BF}' => out.push(' '),
            '\u{FE0F}' | '\u{200D}' | '\u{E0020}'..='\u{E007F}' => {}
            _ => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Whether a mark between `before` and `after` is part of a name, such as `my_file.txt` or `~/a`.
fn joins_words(before: &str, after: &str) -> bool {
    let word = |c: char| c.is_alphanumeric();
    after.starts_with('/') || (before.ends_with(word) && after.starts_with(word))
}

/// Leaves out file names, hashes, paths and dense ids, which a voice spells letter by letter.
fn without_identifiers(word: &str) -> String {
    let part = |c: char| c.is_ascii_alphanumeric() || "_./~@-".contains(c);
    let (mut out, mut rest) = (String::new(), word);
    while !rest.is_empty() {
        let len = rest.find(|c| !part(c)).unwrap_or(rest.len());
        let token = &rest[..len];
        let name = token.trim_end_matches('.');
        if is_identifier(name) {
            // The full stop after it still ends the sentence.
            out.push_str(&token[name.len()..]);
        } else {
            out.push_str(&token.replace(['_', '~'], " "));
        }
        let next = rest[len..].chars().next();
        out.extend(next);
        rest = &rest[len + next.map_or(0, char::len_utf8)..];
    }
    // Punctuation left with nothing in front of it is not a word.
    if out.chars().any(char::is_alphanumeric) || out == word || out.ends_with(ENDS) {
        out
    } else {
        String::new()
    }
}

fn is_identifier(token: &str) -> bool {
    let digits = |s: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    };
    let split: Vec<&str> = token.split(['-', '/', '.']).collect();
    let date = matches!(split[..], [y, m] | [y, m, _] if digits(y, 4..=4) && digits(m, 1..=2))
        && split.get(2).is_none_or(|d| digits(d, 1..=2))
        && !token.contains('.');
    let phone = match split[..] {
        [a, b, c] | ["1", a, b, c] => {
            digits(a, 3..=3) && digits(b, 3..=3) && digits(c, 4..=4) && !token.contains('/')
        }
        _ => false,
    };
    if token.contains('@') || date || phone {
        return false;
    }
    if ["~/", "../", "./", "/"]
        .iter()
        .any(|p| token.starts_with(p))
    {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    let file = lower.split(['/', '-', '_', '~']).any(|name| {
        let mut parts = name.split('.');
        parts.next().is_some() && parts.any(|ext| FILE_TYPES.contains(&ext))
    });
    let number = token.bytes().any(|b| b.is_ascii_digit());
    if file || !number {
        return file;
    }
    let hash = token
        .split(|c: char| !c.is_ascii_hexdigit())
        .any(|run| run.len() >= 7);
    let marks = ['_', '.', '/'].iter().filter(|&&c| token.contains(c));
    let (marks, hyphens) = (marks.count(), token.matches('-').count());
    let mixed = hyphens >= 1 && marks >= 1;
    hash || token.contains('/') || marks >= 2 || hyphens >= 2 || mixed
}

#[cfg(test)]
#[path = "speech_text_tests.rs"]
mod tests;
