use super::*;

fn page(title: &str, filler: &str) -> String {
    let body = format!("<p>{filler}</p>").repeat(12);
    format!("<!DOCTYPE html>\n<html><head><title>{title}</title></head><body>{body}</body></html>")
}

fn reply(id: &str, lang: &str, code: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: format!("Here:\n\n```{lang}\n{code}\n```\n"),
        ..TranscriptMessage::default()
    }
}

#[test]
fn only_substantial_content_becomes_an_artifact() {
    let kind = |lang: &str, code: &str| detect(lang, code).map(|d| d.kind);
    assert_eq!(kind("html", &page("A", "words")), Some(ArtifactKind::Html));
    assert_eq!(kind("html", "<p>hi</p>"), None);
    assert_eq!(
        kind("html", &"<p>part</p>".repeat(120)),
        Some(ArtifactKind::Html)
    );
    let svg = format!(
        "<svg viewBox='0 0 1 1'>{}</svg>",
        "<path d='M0 0'/>".repeat(140)
    );
    assert_eq!(kind("svg", &svg), Some(ArtifactKind::Svg));
    assert_eq!(kind("svg", "<svg></svg>"), None);
    let long = "let a = 1;\n".repeat(48);
    assert_eq!(kind("rust", &long), Some(ArtifactKind::Code));
    assert_eq!(kind("rust", &"let a = 1;\n".repeat(47)), None);
    // Prose, terminal output and fences with their own renderer stay in the message.
    for lang in ["", "text", "md", "mermaid", "console", "diff", "listing"] {
        assert_eq!(kind(lang, &long), None, "{lang}");
    }
    let prose = "This is a plain sentence that a person would read as text\n".repeat(60);
    assert_eq!(kind("story", &prose), None);
}

#[test]
fn titles_come_from_the_content_as_plain_text() {
    let title = |lang: &str, code: &str| detect(lang, code).unwrap().title;
    assert_eq!(
        title("html", &page("My <b>dash</b> board", "x")),
        "My dash board"
    );
    assert_eq!(title("html", &page("", "x")), "HTML");
    let long = "let a = 1;\n".repeat(50);
    assert_eq!(
        title("rust", &format!("// src/main.rs\n{long}")),
        "src/main.rs"
    );
    assert_eq!(
        title("rust", &format!("pub x\nfn build(a: u8) {{\n{long}}}")),
        "build"
    );
    assert_eq!(title("rust", &long), "rust");
    assert!(
        title("html", &page(&"\u{e9}".repeat(500), "x"))
            .chars()
            .count()
            <= 80
    );
}

#[test]
fn the_same_title_gathers_versions_and_streaming_waits() {
    let (one, two) = (page("Dash", "one"), page("Dash", "two"));
    let mut messages = vec![
        reply("a", "html", &one),
        reply("b", "html", &two),
        reply("c", "html", &one),
        reply("d", "html", &page("Other", "x")),
    ];
    let index = ArtifactIndex::build(&messages);
    let dash = index.get("Html:html:dash").unwrap();
    assert_eq!(dash.versions.len(), 2);
    assert_eq!(&*dash.versions[1], two);
    assert!(index.get("Html:html:other").is_some());

    messages.push(TranscriptMessage {
        streaming: true,
        ..reply("e", "html", &page("Dash", "three"))
    });
    assert_eq!(ArtifactIndex::build(&messages), index);
    messages[4].streaming = false;
    let later = ArtifactIndex::build(&messages);
    assert_eq!(later.get("Html:html:dash").unwrap().versions.len(), 3);
    assert_ne!(later.key(), index.key());
}

#[test]
fn a_saved_name_is_never_a_path() {
    let name = |title: &str, kind, language: &str| {
        download_name(&Artifact {
            slug: String::new(),
            kind,
            language: language.into(),
            title: title.into(),
            versions: Vec::new(),
        })
    };
    assert_eq!(name("My Dash", ArtifactKind::Html, "html"), "My-Dash.html");
    assert_eq!(name("app.py", ArtifactKind::Code, "python"), "app.py");
    assert_eq!(name("build", ArtifactKind::Code, "rust"), "build.rs");
    assert_eq!(name("../../etc/x", ArtifactKind::Code, "rust"), "etcx.rs");
    assert_eq!(name("..", ArtifactKind::Svg, "svg"), "artifact.svg");
}

#[test]
fn artifact_card_uses_6px_vertical_margins_and_6px_icon_tile_radius() {
    let block = crate::markdown::Block::CodeBlock {
        lang: Some("html".into()),
        code: page("Release Dash", "summary"),
    };
    assert_eq!(
        crate::markdown_render::block_vertical_margins(&block),
        (6.0, 6.0),
        "artifact card mirrors Desktop `my-1.5` (6px top/bottom)"
    );
    assert_eq!(
        crate::markdown_render::collapsed_gap(&block, &block),
        6.0,
        "consecutive artifact cards collapse to 6px gap"
    );
    let plain = crate::markdown::Block::CodeBlock {
        lang: Some("rust".into()),
        code: "let x = 1;".into(),
    };
    assert_eq!(
        crate::markdown_render::block_vertical_margins(&plain),
        (crate::markdown_render::PARAGRAPH_GAP_PX, 0.0),
        "non-artifact code blocks keep PARAGRAPH_GAP_PX"
    );
    assert_eq!(
        ICON_TILE_RADIUS_PX,
        wings_tokens::generated::radius::RADIUS_MD
    );
}
