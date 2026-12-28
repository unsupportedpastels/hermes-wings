//! Loads the emoji names once, when the first `:name` is typed.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use gpui::Context;
use serde_json::Value;
use wings_composer::view::completion_popover::detect_trigger;
use wings_composer::{EmojiIndex, EmojiNames};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

static NAMES: OnceLock<Option<Arc<EmojiIndex>>> = OnceLock::new();

fn read(pages: &Path) -> Option<Arc<EmojiIndex>> {
    let dir = pages.join("emojibase").join("en");
    let data = std::fs::read(dir.join("data.json")).ok()?;
    let codes = std::fs::read(dir.join("shortcodes").join("emojibase.json")).ok()?;
    parse(&data, &codes).map(Arc::new)
}

fn parse(data: &[u8], codes: &[u8]) -> Option<EmojiIndex> {
    let data: Vec<Value> = serde_json::from_slice(data).ok()?;
    let codes: Value = serde_json::from_slice(codes).ok()?;
    let words = |v: &Value| -> Vec<String> {
        let many = v.as_array().into_iter().flatten();
        let many = many.chain(v.is_string().then_some(v));
        many.filter_map(|w| w.as_str().map(str::to_owned)).collect()
    };
    let mut index = EmojiIndex::default();
    for item in &data {
        // Desktop leaves out what has no short name.
        let mut names = words(&codes[item["hexcode"].as_str().unwrap_or_default()]);
        if let (Some(emoji), false) = (item["emoji"].as_str(), names.is_empty()) {
            names.extend(words(&item["tags"]));
            names.extend(item["label"].as_str().map(str::to_lowercase));
            index.add(emoji, names);
        }
    }
    Some(index)
}

/// The names as far as they are here; without the web pages there are none.
pub(crate) fn known() -> EmojiNames {
    match NAMES.get() {
        Some(Some(names)) => EmojiNames::Ready(Arc::clone(names)),
        Some(None) => EmojiNames::Off,
        None => EmojiNames::Loading,
    }
}

/// The text of the message box changed.
pub(super) fn follow(ws: &mut WingsWorkspace, caret: usize, cx: &mut Context<'_, WingsWorkspace>) {
    let on = cx
        .try_global::<Pcg>()
        .is_some_and(|g| g.0.reactions.enabled());
    let webapp_dir = ws.options.webapp_dir.clone();
    follow_state(
        &mut ws.workspace.composer,
        caret,
        on,
        webapp_dir.as_deref(),
        cx,
    );
}

/// Loads the shared emoji index once when `composer` has an active `:name` trigger at `caret`.
pub(crate) fn follow_state(
    composer: &mut wings_composer::model::ComposerState,
    caret: usize,
    on: bool,
    webapp_dir: Option<&Path>,
    cx: &mut Context<'_, WingsWorkspace>,
) {
    if !on {
        composer.completion_answers.emoji = EmojiNames::Off;
        return;
    }
    if detect_trigger(&composer.text, caret).is_none_or(|active| active.trigger != ':') {
        return;
    }
    let before = std::mem::replace(&mut composer.completion_answers.emoji, known());
    let first = before != EmojiNames::Loading;
    if !first || composer.completion_answers.emoji != EmojiNames::Loading {
        return;
    }
    let pages = crate::bootstrap::resolve_webapp_dir(webapp_dir);
    cx.spawn(async move |ws, cx| {
        let load = async move { pages.as_deref().and_then(read) };
        let names = cx.background_executor().spawn(load).await;
        let _ = NAMES.set(names);
        let _ = ws.update(cx, |ws, cx| {
            let composer = &mut ws.workspace.composer;
            composer.completion_answers.emoji = known();
            // A list that was closed meanwhile stays closed.
            if composer.completion_open {
                let caret = ws.composer_input.read(cx).cursor_offset();
                composer.refresh_completions(caret);
                cx.notify();
            }
            crate::prompt_glue::on_emoji_loaded(ws, cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktops_tables_become_names() {
        let data = r#"[
            {"emoji":"😂","hexcode":"1F602","label":"Face with Tears of Joy","tags":["laugh"]},
            {"emoji":"🕹️","hexcode":"1F579","label":"joystick"},
            {"emoji":"x","hexcode":"0","label":"no short name"}]"#;
        let codes = r#"{"1F602":["joy","lmao"],"1F579":"joystick"}"#;
        let mut expected = EmojiIndex::default();
        let names = ["joy", "lmao", "laugh", "face with tears of joy"];
        expected.add("😂", names.map(str::to_owned).to_vec());
        expected.add("🕹️", ["joystick"; 2].map(str::to_owned).to_vec());
        assert_eq!(parse(data.as_bytes(), codes.as_bytes()), Some(expected));
        assert_eq!(parse(b"<html>", b"{}"), None);
    }
}
