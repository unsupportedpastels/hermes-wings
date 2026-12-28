//! Pictures that `image_generate` calls make, read from their rows (`lib/generated-images.ts`).

use std::collections::HashSet;

use serde_json::Value;
use wings_protocol::core::Row;
use wings_transcript::model::TranscriptMessage;
use wings_transcript::picture::{Picture, hinted_shape};

const TOOL: &str = "image_generate";

fn json(raw: Option<&str>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null)
}

/// `pixel_size` of a result, such as `1024x768`. The size that was asked for does not count.
fn measured(result: &Value) -> Option<(u32, u32)> {
    let (w, h) = result["pixel_size"].as_str()?.split_once('x')?;
    let read = |part: &str| {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|n| digits && *n > 0)
    };
    Some((read(w)?, read(h)?))
}

/// The key of a row's first picture in `TranscriptState::attachment_images`.
fn image_id(row: &Row) -> String {
    format!("row-{}-media-0", row.key)
}

/// The picture to draw instead of the row of an `image_generate` call: while it runs and once it
/// has one. A failed or stopped call keeps its row, which says so.
pub(crate) fn of_row(row: &Row) -> Option<Picture> {
    let tool = row.tool.as_ref().filter(|t| t.name == TOOL)?;
    let source = row.media.iter().find(|m| m.kind == "image");
    if !row.streaming && source.is_none() {
        return None;
    }
    let result = json(tool.result_json.as_deref());
    let size = measured(&result);
    let args = json(tool.args_json.as_deref());
    Some(Picture {
        shape: size.unwrap_or_else(|| hinted_shape(args["aspect_ratio"].as_str())),
        measured: size.is_some(),
        source: source.map(|m| m.src.clone()).filter(|_| !row.streaming),
        image_id: image_id(row),
        failed: false,
    })
}

/// Every address of the pictures made since the last prompt, for [`without_echoes`].
#[derive(Default)]
pub(crate) struct Made(Vec<String>);

impl Made {
    /// What the last turn of `rows` has made.
    pub(crate) fn since_prompt(rows: &[Row]) -> Self {
        let turn = rows.iter().rposition(|r| r.role == "user").unwrap_or(0);
        let mut made = Self::default();
        rows[turn..].iter().for_each(|row| made.read(row));
        made
    }

    pub(crate) fn read(&mut self, row: &Row) {
        if row.role == "user" {
            self.0.clear();
        } else if of_row(row).is_some_and(|p| p.source.is_some()) {
            let tool = row.tool.as_ref();
            let result = json(tool.and_then(|t| t.result_json.as_deref()));
            let named = ["host_image", "image", "agent_visible_image"];
            let named = named.iter().filter_map(|key| result[*key].as_str());
            let all = named.chain(row.media.iter().map(|m| m.src.as_str()));
            for source in all.map(str::trim).filter(|s| !s.is_empty()) {
                if !self.0.iter().any(|known| known == source) {
                    self.0.push(source.to_owned());
                }
            }
        }
    }

    /// `text` without the pictures of this turn, which the reply often repeats. They are drawn
    /// where they were made.
    pub(crate) fn without_echoes(&self, text: String) -> String {
        let mut text = text;
        for source in self
            .0
            .iter()
            .filter(|s| text.contains(s.as_str()))
            .collect::<Vec<_>>()
        {
            text = strip(&text, source);
        }
        text
    }
}

/// Removes `source` from `text`: as a Markdown image, and standing alone.
fn strip(text: &str, source: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = text[from..].find(source).map(|i| from + i) {
        let end = at + source.len();
        let open = text[from..at].ends_with('<');
        let start = at - usize::from(open);
        let after = end + usize::from(text[end..].starts_with('>'));
        let next = text[after..].chars().next();
        let line = text[..start].rfind('\n').map_or(0, |i| i + 1).max(from);
        let before = &text[line..start];
        // `![alt](source "title")`
        let head = before.trim_end_matches(' ').strip_suffix("](");
        let head = head.and_then(|head| head.rfind("![").filter(|i| !head[*i..].contains(']')));
        let tail = text[after..].find([')', '\n']);
        let tail = tail.filter(|i| text[after + i..].starts_with(')'));
        let bounded = next.is_none_or(|c| c.is_whitespace() || c == ')' || c == '\\');
        if let (Some(head), Some(tail), true) = (head, tail, bounded) {
            out.push_str(&text[from..line + head]);
            from = after + tail + 1;
            continue;
        }
        let prev = text[..start].chars().next_back();
        // `a.png.` ends a sentence, `a.png.bak` is another file.
        let mut rest = text[after..].chars();
        let ends_sentence = rest.next() == Some('.') && rest.next().is_none_or(char::is_whitespace);
        let alone = prev.is_none_or(|c| c.is_whitespace() || "[{".contains(c))
            && next.is_none_or(|c| c.is_whitespace() || "]},!?".contains(c) || ends_sentence);
        if alone {
            out.push_str(&text[from..start]);
            from = after;
        } else {
            out.push_str(&text[from..end]);
            from = end;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Marks the pictures whose rows are in `failed`. Returns the first message that changed.
pub(crate) fn mark_failed(
    messages: &mut [TranscriptMessage],
    failed: &HashSet<String>,
) -> Option<usize> {
    let mut changed = None;
    for (at, message) in messages.iter_mut().enumerate() {
        let calls = message.tool_calls.iter_mut();
        for picture in calls.filter_map(|call| call.picture.as_mut()) {
            let now = failed.contains(&picture.image_id);
            if picture.failed != now {
                picture.failed = now;
                changed.get_or_insert(at);
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wings_protocol::core::Tab;

    use super::*;

    fn tab(events: &[Value]) -> Tab {
        let mut tab = Tab::new(1);
        for event in events {
            tab.chat.receive(event);
        }
        tab
    }

    fn start() -> Value {
        json!({ "type": "tool.start", "payload": {
            "tool_id": "c1", "tool_call_id": "c1", "name": "image_generate",
            "args": { "prompt": "a cat", "aspect_ratio": "portrait" } } })
    }

    fn end(result: Value) -> Value {
        json!({ "type": "tool.complete", "payload": {
            "tool_id": "c1", "tool_call_id": "c1", "name": "image_generate", "result": result } })
    }

    fn picture(events: &[Value]) -> Option<Picture> {
        let tab = tab(events);
        let messages = crate::live_project_rows::project_rows(tab.rows(), 0);
        let calls: Vec<_> = messages.iter().flat_map(|m| &m.tool_calls).collect();
        assert_eq!(calls.len(), 1);
        calls[0].picture.clone()
    }

    #[test]
    fn a_running_call_has_a_frame_and_a_finished_one_its_picture() {
        let running = picture(&[start()]).expect("while it runs");
        assert_eq!((running.shape, running.source), ((9, 16), None));
        let result = json!({ "success": true, "image": "/tmp/a.png", "pixel_size": "768x1024" });
        let done = picture(&[start(), end(result)]).expect("picture");
        assert_eq!(done.source.as_deref(), Some("/tmp/a.png"));
        let failed = json!({ "success": false, "error": "no credits" });
        assert_eq!(picture(&[start(), end(failed)]), None, "its row says why");
    }

    #[test]
    fn only_the_decoded_size_is_measured() {
        let read = |v| measured(&json!({ "pixel_size": v }));
        assert_eq!(read("1024x768"), Some((1024, 768)));
        for bad in ["0x5", "+1x2", "10", "1x2x3", "axb"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert_eq!(measured(&json!({ "size": "1024x768" })), None);
    }

    #[test]
    fn the_reply_does_not_repeat_the_picture() {
        let made = Made(vec!["/tmp/a.png".into()]);
        let strip = |text: &str| made.without_echoes(text.to_owned());
        assert_eq!(
            strip("Here:\n\n![a cat](/tmp/a.png)\nDone."),
            "Here:\n\n\nDone."
        );
        assert_eq!(strip("![x](</tmp/a.png> \"t\") ok"), " ok");
        assert_eq!(strip("Saved to /tmp/a.png."), "Saved to .");
        for kept in [
            "![x](/tmp/a.png.bak)",
            "[file](/tmp/a.png)",
            "see /tmp/a.png.bak",
            "/other/tmp/a.png",
            "![x](/tmp/b.png)",
        ] {
            assert_eq!(strip(kept), kept);
        }
    }
}
