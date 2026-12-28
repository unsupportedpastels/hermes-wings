//! Explained provider-wait filtering and managed-local model load/prefill parsing.
//!
//! Matches Hermes Desktop `28e866ada7` `src/store/provider-wait.ts` and
//! `PROVIDER_WAIT_SUPERSEDING_EVENT_TYPES` in
//! `src/app/session/hooks/use-message-stream/gateway-event/index.ts:74-85`.

/// Maximum retained UTF-8 byte length of a `provider_wait_text` string.
pub const MAX_PROVIDER_WAIT_BYTES: usize = 2048;

/// Parsed determinate progress frame from a managed-local load or prompt-prefill notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelLoadWait {
    /// `"⏳ loading <model> into memory — <N>%"` (clamped to `0..=100`).
    Load { model: String, percent: u8 },
    /// `"⚙ processing prompt(?: — <N>%)?"` (`percent` is `None` when omitted, else `0..=100`).
    Prefill { percent: Option<u8> },
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn strip_required_ws(s: &str) -> Option<&str> {
    let rest = s.trim_start();
    (rest.len() < s.len()).then_some(rest)
}

fn parse_percent_prefix(s: &str) -> Option<u8> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&digits) || !s[digits..].starts_with('%') {
        return None;
    }
    s[..digits].parse::<u16>().ok().map(|v| v.min(100) as u8)
}

fn truncate_to_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].trim_end()
}

/// Returns trimmed `text` (capped to [`MAX_PROVIDER_WAIT_BYTES`]) when it is an explained
/// wait/reconnect frame; returns `""` for non-matching spinner noise (`provider-wait.ts:45-53`).
pub fn provider_wait_text(text: &str) -> String {
    const PREFIXES: [&str; 9] = [
        "waiting on",
        "loading",
        "processing prompt",
        "no output",
        "no response",
        "model returned",
        "rate limited",
        "provider overloaded",
        "provider temporarily unavailable",
    ];
    let value = text.trim();
    let Some(rest) = value.strip_prefix(['⏳', '⚠', '↻', '⚙']) else {
        return String::new();
    };
    let rest = rest.trim_start();
    let rest = strip_ascii_prefix(rest, "still")
        .and_then(strip_required_ws)
        .filter(|after| strip_ascii_prefix(after, "waiting on").is_some())
        .unwrap_or(rest);
    if PREFIXES
        .iter()
        .any(|prefix| strip_ascii_prefix(rest, prefix).is_some())
    {
        truncate_to_bytes(value, MAX_PROVIDER_WAIT_BYTES).to_owned()
    } else {
        String::new()
    }
}

fn parse_load(after_loading: &str) -> Option<ModelLoadWait> {
    let body = strip_required_ws(after_loading)?;
    let mut prev_ws = false;
    for (idx, ch) in body.char_indices() {
        let is_ws = ch.is_whitespace();
        if idx > 0
            && is_ws
            && !prev_ws
            && let Some(percent) = strip_required_ws(&body[idx..])
                .and_then(|s| strip_ascii_prefix(s, "into memory"))
                .and_then(strip_required_ws)
                .and_then(|s| s.strip_prefix('—'))
                .and_then(strip_required_ws)
                .and_then(parse_percent_prefix)
        {
            return Some(ModelLoadWait::Load {
                model: body[..idx].to_owned(),
                percent,
            });
        }
        if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            break;
        }
        prev_ws = is_ws;
    }
    None
}

/// Parses a managed-local load or prefill frame into [`ModelLoadWait`], or `None`
/// for any other wait frame (`provider-wait.ts:63-88`).
pub fn parse_model_load_wait(text: &str) -> Option<ModelLoadWait> {
    let value = text.trim();
    if let Some(rest) = value.strip_prefix('⏳')
        && let Some(after_loading) = strip_ascii_prefix(rest.trim_start(), "loading")
    {
        return parse_load(after_loading);
    }
    if let Some(rest) = value.strip_prefix('⚙')
        && let Some(after_prompt) = strip_ascii_prefix(rest.trim_start(), "processing prompt")
    {
        let percent = strip_required_ws(after_prompt)
            .and_then(|s| s.strip_prefix('—'))
            .and_then(strip_required_ws)
            .and_then(parse_percent_prefix);
        return Some(ModelLoadWait::Prefill { percent });
    }
    None
}

/// Returns `true` for the 10 admitted gateway event types that clear `provider_wait`.
pub(super) fn is_superseding_event(kind: &str) -> bool {
    matches!(
        kind,
        "error"
            | "message.complete"
            | "message.delta"
            | "message.interim"
            | "message.start"
            | "reasoning.available"
            | "reasoning.delta"
            | "tool.complete"
            | "tool.generating"
            | "tool.start"
    )
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    use super::super::Chat;
    use super::*;
    use crate::api::Connection;
    use crate::core::{Client, Phase};

    #[test]
    fn provider_wait_text_matches_explained_prefixes_and_drops_noise() {
        for sample in [
            "  ⏳ waiting on OpenAI  ",
            "⏳still   waiting on Anthropic",
            "⏳ loading qwen2.5 into memory — 43% …",
            "⚙ processing prompt — 31%",
            "⚙PROCESSING PROMPT",
            "⚠ no output yet",
            "⚠ NO RESPONSE from backend",
            "↻ model returned empty text, retrying",
            "⚠  RATE LIMITED — retrying in 5s",
            "↻ provider overloaded",
            "⚠ provider temporarily unavailable",
        ] {
            assert_eq!(provider_wait_text(sample), sample.trim(), "{sample:?}");
        }
        for noise in [
            "",
            "   ",
            "✨ pondering the cosmos…",
            "⏳ pondering the cosmos…",
            "⏳ still loading",
            "⏳ stillwaiting on model",
            "waiting on OpenAI",
            "⚠ provider  overloaded",
            "⚙ processing  prompt",
            "⏳ no  output",
        ] {
            assert_eq!(provider_wait_text(noise), "", "{noise:?}");
        }
    }

    #[test]
    fn parse_model_load_wait_parses_load_prefill_and_clamps_percent() {
        assert_eq!(
            parse_model_load_wait("  ⏳ loading qwen2.5-7b into memory — 43% … "),
            Some(ModelLoadWait::Load {
                model: "qwen2.5-7b".into(),
                percent: 43,
            })
        );
        assert_eq!(
            parse_model_load_wait("⏳LOADING  my model  INTO MEMORY  —  150%"),
            Some(ModelLoadWait::Load {
                model: "my model".into(),
                percent: 100,
            })
        );
        assert_eq!(
            parse_model_load_wait("⏳ loading a into memory — b into memory — 0%"),
            Some(ModelLoadWait::Load {
                model: "a into memory — b".into(),
                percent: 0,
            })
        );
        assert_eq!(parse_model_load_wait("⏳ loading into memory — 50%"), None);
        assert_eq!(
            parse_model_load_wait("⏳ loading qwen into memory — 1000%"),
            None
        );
        assert_eq!(
            parse_model_load_wait("⏳ loading qwen into memory - 40%"),
            None
        );
        assert_eq!(
            parse_model_load_wait("⏳ loading qwen\nnext into memory — 40%"),
            None
        );
        assert_eq!(
            parse_model_load_wait("⚙ processing prompt — 31%"),
            Some(ModelLoadWait::Prefill { percent: Some(31) })
        );
        assert_eq!(
            parse_model_load_wait("⚙PROCESSING PROMPT — 250% done"),
            Some(ModelLoadWait::Prefill { percent: Some(100) })
        );
        assert_eq!(
            parse_model_load_wait("⚙ processing prompt"),
            Some(ModelLoadWait::Prefill { percent: None })
        );
        assert_eq!(
            parse_model_load_wait("⚙ processing prompt — soon"),
            Some(ModelLoadWait::Prefill { percent: None })
        );
        assert_eq!(parse_model_load_wait("⚠ rate limited"), None);
    }

    #[test]
    fn thinking_delta_updates_retires_compaction_and_clears_on_noise_and_superseding() {
        let mut client = Client::new(unbounded_channel().0);
        client.phase = Phase::Online;
        client.chat = Chat::snapshot(&json!({
            "session_id": "s1",
            "revision": 1,
            "execution_generation": 1
        }));
        client.chat.status = "Working…".into();
        let before_target = client.compact_action().target;
        assert!(before_target.is_some());

        client.chat.receive(&json!({
            "type": "thinking.delta",
            "payload": {"text": "  ⏳ waiting on OpenAI  "}
        }));
        assert_eq!(client.chat.provider_wait, "⏳ waiting on OpenAI");
        assert_eq!(client.chat.status, "Working…");
        let after_target = client.compact_action().target;
        assert!(after_target.is_some());
        assert_ne!(before_target, after_target);
        let chat = &mut client.chat;

        // Non-matching kawaii spinner frame clears prior provider_wait.
        chat.receive(&json!({
            "type": "thinking.delta",
            "payload": {"text": "✨ daydreaming…"}
        }));
        assert!(chat.provider_wait.is_empty());

        // All 10 superseding events clear provider_wait.
        let superseding = [
            json!({"type": "error", "payload": {"message": "boom"}}),
            json!({"type": "message.complete", "payload": {"text": "ok"}}),
            json!({"type": "message.delta", "payload": {"text": ""}}),
            json!({"type": "message.interim", "payload": {"text": "note"}}),
            json!({"type": "message.start", "payload": {"turn_id": "t1"}}),
            json!({"type": "reasoning.available", "payload": {"text": ""}}),
            json!({"type": "reasoning.delta", "payload": {"text": "r"}}),
            json!({"type": "tool.complete", "payload": {"tool_id": "t1", "name": "ls"}}),
            json!({"type": "tool.generating", "payload": {"name": "ls"}}),
            json!({"type": "tool.start", "payload": {"tool_id": "t1", "name": "ls"}}),
        ];
        for event in superseding {
            let mut c = Chat::default();
            c.receive(&json!({
                "type": "thinking.delta",
                "seq": 2,
                "payload": {"text": "⚠ rate limited"}
            }));
            // Stale sequence does not clear provider_wait.
            c.receive(&json!({
                "type": "message.delta",
                "seq": 1,
                "payload": {"text": "stale"}
            }));
            assert_eq!(c.provider_wait, "⚠ rate limited");
            c.receive(&event);
            assert!(c.provider_wait.is_empty(), "not cleared by {event}");
        }

        // Chat::finish clears provider_wait.
        chat.receive(&json!({
            "type": "thinking.delta",
            "payload": {"text": "⚙ processing prompt — 12%"}
        }));
        assert_eq!(chat.provider_wait, "⚙ processing prompt — 12%");
        chat.finish();
        assert!(chat.provider_wait.is_empty());
    }

    #[test]
    fn parse_load_whitespace_run_is_linear_and_wait_text_is_capped() {
        let huge_no_match = format!("⏳ loading a{}x", " ".repeat(65_536));
        let started = Instant::now();
        assert_eq!(parse_model_load_wait(&huge_no_match), None);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "parse_load took {:?}",
            started.elapsed()
        );

        let huge_match = format!("⏳ loading qwen{}into memory   —   42%", " ".repeat(65_536));
        assert_eq!(
            parse_model_load_wait(&huge_match),
            Some(ModelLoadWait::Load {
                model: "qwen".into(),
                percent: 42,
            })
        );
        assert_eq!(
            parse_model_load_wait("⏳ loading qwen\n into memory — 40%"),
            Some(ModelLoadWait::Load {
                model: "qwen".into(),
                percent: 40,
            })
        );

        let long_ascii = format!("⏳ waiting on {}", "a".repeat(65_536));
        assert_eq!(
            provider_wait_text(&long_ascii).len(),
            MAX_PROVIDER_WAIT_BYTES
        );

        let long_utf8 = format!("⏳ waiting on {}", "é".repeat(2_048));
        let capped_utf8 = provider_wait_text(&long_utf8);
        assert!(capped_utf8.len() <= MAX_PROVIDER_WAIT_BYTES);
        assert!(capped_utf8.len() >= MAX_PROVIDER_WAIT_BYTES - 1);

        let huge_spaces = format!("⏳ waiting on {}x", " ".repeat(65_536));
        assert_eq!(provider_wait_text(&huge_spaces), "⏳ waiting on");
    }

    #[test]
    fn lifecycle_transitions_clear_provider_wait() {
        let mut chat = Chat {
            provider_wait: "⏳ waiting on OpenAI".into(),
            ..Default::default()
        };
        chat.begin("hi".into(), "sub1".into());
        assert!(chat.provider_wait.is_empty());

        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connection = Some(Connection {
            url: "http://127.0.0.1:8080".into(),
            ..Default::default()
        });
        client.phase = Phase::Online;
        client.chat.provider_wait = "⚠ rate limited".into();
        client.lost("drop".into());
        assert!(client.chat.provider_wait.is_empty());

        client.phase = Phase::Lost;
        client.chat.provider_wait = "⚠ rate limited".into();
        client.dial();
        assert_eq!(client.phase, Phase::Connecting);
        assert!(client.chat.provider_wait.is_empty());

        client.phase = Phase::Online;
        client.chat.stored = "s1".into();
        client.chat.id = "s1".into();
        client.chat.epoch = "e1".into();
        client.chat.provider_wait = "⚠ rate limited".into();
        client.restore_chat();
        assert!(client.chat.provider_wait.is_empty());

        client.pending.clear();
        client.chat.provider_wait = "⚠ rate limited".into();
        client.refresh_chat();
        assert!(client.chat.provider_wait.is_empty());

        client.chat.provider_wait = "⚠ rate limited".into();
        let shelf = client.shelve();
        client.phase = Phase::Online;
        client.unshelve(shelf);
        assert_eq!(client.chat.stored, "s1");
        assert!(client.tabs.iter().all(|t| t.chat.provider_wait.is_empty()));
    }
}
