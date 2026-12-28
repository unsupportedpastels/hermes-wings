//! What Hermes is doing, in words for the voice. Desktop `lib/voice-progress.ts`.

use serde_json::Value;

use super::{clip, reply::split_sentences, squash};

const DETAIL_CHARS: usize = 80;
const COMMENTARY_CHARS: usize = 200;
const GIST_CHARS: usize = 220;
/// A note is a record, not a sentence: a voice reads sentences out.
const LABEL: &str = "Status (do not read out):";

/// How far the running turn is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// The tool at work, with its arguments.
    pub tool: Option<(String, Value)>,
    pub steps: usize,
    /// Done and planned steps of the turn's plan.
    pub plan: Option<(usize, usize)>,
    pub commentary: String,
}

fn doing(tool: &str) -> String {
    let tool = tool.to_lowercase();
    let starts = |names: &[&str]| names.iter().any(|n| tool.starts_with(n));
    let known = if starts(&["web_search", "search_web", "google_search"]) {
        "searching the web"
    } else if starts(&["web_extract", "web_fetch", "fetch"]) {
        "reading a web page"
    } else if starts(&["browser"]) {
        "browsing the web"
    } else if starts(&["terminal", "execute_code", "process", "shell", "run_"]) {
        "running a command"
    } else if starts(&["read_file", "search_files"]) {
        "reading files"
    } else if starts(&["write_file", "patch"]) {
        "editing files"
    } else if starts(&["delegate_task"]) {
        "working on several parts at once"
    } else if tool.contains("search") {
        "searching"
    } else {
        return format!("using {}", squash(&tool.replace(['_', '-'], " ")));
    };
    known.to_owned()
}

/// The search words, or the site being read.
fn detail(args: &Value) -> String {
    let query = ["query", "q", "search_term"]
        .iter()
        .find_map(|k| args[*k].as_str().map(squash).filter(|q| !q.is_empty()));
    if let Some(query) = query {
        return format!(" for \"{}\"", clip(&query, DETAIL_CHARS));
    }
    let url = args["url"].as_str().or_else(|| args["urls"][0].as_str());
    let host = url.and_then(|u| url::Url::parse(u).ok()?.host_str().map(str::to_owned));
    host.map_or_else(String::new, |h| {
        format!(" on {}", h.strip_prefix("www.").unwrap_or(&h))
    })
}

/// The note a voice answers "how is it going?" from. `None` while there is nothing to tell.
pub fn note(p: &Progress) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((tool, args)) = &p.tool {
        parts.push(format!("latest: {}{}", doing(tool), detail(args)));
    }
    match (p.plan, p.steps) {
        (Some((done, total)), _) if total > 0 => {
            parts.push(format!("planned steps: {done} of {total} through"));
        }
        (_, 0) => {}
        (_, 1) => parts.push("1 step taken so far".to_owned()),
        (_, n) => parts.push(format!("{n} steps taken so far")),
    }
    let words = squash(&p.commentary);
    if !words.is_empty() {
        let skip = words.chars().count().saturating_sub(COMMENTARY_CHARS);
        let tail: String = words.chars().skip(skip).collect();
        parts.push(format!("working words, not a result: \"{tail}\""));
    }
    let known = parts.join("; ");
    (!known.is_empty())
        .then(|| format!("{LABEL} the task is still running, nothing is finished; {known}."))
}

/// The note once the task is over. `said`: its result was read out already.
pub(super) fn finished(result: Option<&str>, said: bool) -> String {
    let clean = squash(result.unwrap_or_default());
    let Some(first) = split_sentences(&clean).first().copied() else {
        return format!(
            "{LABEL} the task is finished; there was no result to say. If asked how it is going, \
             say it is done."
        );
    };
    let short = clip(first, GIST_CHARS);
    let more = if short.len() < first.len() {
        "\u{2026}"
    } else {
        ""
    };
    let state = if said {
        "the task is finished and its result was already said to the user"
    } else {
        "the task is done and its result is about to be said to the user"
    };
    format!(
        "{LABEL} {state}: \"{}{more}\" If asked how it is going, say it is done and repeat that \
         briefly; it is not still in progress.",
        short.trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_note_names_the_work_and_its_place() {
        let with = |tool: &str, args: Value| {
            let tool = Some((tool.to_owned(), args));
            note(&Progress {
                tool,
                ..Progress::default()
            })
            .unwrap()
        };
        assert!(with("web_search", json!({"query": "a  b"})).contains("the web for \"a b\"."));
        let page = with("web_extract", json!({"urls": ["https://www.rei.com/x"]}));
        assert!(page.contains("reading a web page on rei.com."));
        assert!(with("my_tool", json!({})).contains("using my tool."));
        assert_eq!(note(&Progress::default()), None);
        let plan = Progress {
            steps: 4,
            plan: Some((3, 5)),
            ..Progress::default()
        };
        assert!(
            note(&plan)
                .unwrap()
                .ends_with("planned steps: 3 of 5 through.")
        );
    }

    #[test]
    fn a_finished_note_tells_whether_the_result_was_said() {
        assert!(finished(None, true).contains("no result to say"));
        let text = finished(Some("It is 4. More follows."), false);
        assert!(
            text.contains("about to be said to the user: \"It is 4.\""),
            "{text}"
        );
    }
}
