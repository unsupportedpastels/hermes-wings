//! Row payload and tool trace tests.
use super::*;

#[test]
fn body_and_media_reads_media_array_and_alt_kind_fallbacks() {
    let msg = json!({
        "text": "check these",
        "attachments": [
            {"url": "https://cdn.example.test/1", "mime": "image/png", "name": "one.png"},
            {"url": "https://cdn.example.test/2", "mime_type": "video/mp4", "name": " ", "filename": "two.mp4"},
            {"path": "/srv/blob/3", "kind": "audio", "alt": "voice note"},
            {"src": "/srv/blob/4", "mime": "application/octet-stream", "kind": "image", "metadata": {"filename": "meta.png"}},
            {"url": "https://cdn.example.test/5.png", "mime": "text/plain", "filename": "plain.txt"}
        ],
        "media": [
            {"url": "https://cdn.example.test/6", "mime_type": "image/webp", "filename": "hero.webp"},
            {"url": "https://cdn.example.test/7.amr"},
            {"url": "https://cdn.example.test/8.flv"},
            {"url": "https://cdn.example.test/1", "mime": "image/png", "name": "dup.png"}
        ]
    });
    let (text, media) = body_and_media(&msg);
    assert_eq!(text, "check these");
    let rm = |kind, src: &str, alt: &str| RowMedia {
        kind,
        src: src.into(),
        alt: alt.into(),
    };
    assert_eq!(
        media,
        vec![
            rm("image", "https://cdn.example.test/1", "one.png"),
            rm("video", "https://cdn.example.test/2", "two.mp4"),
            rm("audio", "/srv/blob/3", "voice note"),
            rm("image", "/srv/blob/4", "meta.png"),
            rm("file", "https://cdn.example.test/5.png", "plain.txt"),
            rm("image", "https://cdn.example.test/6", "hero.webp"),
            rm("audio", "https://cdn.example.test/7.amr", ""),
            rm("video", "https://cdn.example.test/8.flv", ""),
        ]
    );
}

#[test]
fn body_and_media_handles_content_input_parts_bare_image_url_and_data_url() {
    let snap = Chat::snapshot(&json!({
        "session_id": "s-media",
        "running": false,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image_url", "image_url": "https://cdn.example.test/bare.png", "filename": "bare.png"},
                {"type": "image_url", "image_url": {"url": "https://cdn.example.test/obj.jpg"}, "alt": "obj"},
                {"type": "input_image", "image_url": "https://cdn.example.test/in.webp"},
                {"type": "input_image", "data_url": "data:image/png;base64,AA==", "metadata": {"filename": "shot.png"}},
                {"type": "input_audio", "data_url": "data:audio/ogg;base64,T2dnUw==", "filename": "clip.ogg"},
                {"type": "file", "data_url": "data:application/pdf;base64,JVBERi0=", "name": "spec.pdf"},
                {"type": "file", "url": "https://cdn.example.test/blob", "mime_type": "audio/mpeg", "filename": "track.mp3"}
            ]
        }]
    }));
    assert_eq!(snap.rows.len(), 1);
    assert_eq!(snap.rows[0].text, "hello");
    assert_eq!(
        snap.rows[0].media,
        vec![
            RowMedia {
                kind: "image",
                src: "https://cdn.example.test/bare.png".into(),
                alt: "bare.png".into(),
            },
            RowMedia {
                kind: "image",
                src: "https://cdn.example.test/obj.jpg".into(),
                alt: "obj".into(),
            },
            RowMedia {
                kind: "image",
                src: "https://cdn.example.test/in.webp".into(),
                alt: String::new(),
            },
            RowMedia {
                kind: "image",
                src: "data:image/png;base64,AA==".into(),
                alt: "shot.png".into(),
            },
            RowMedia {
                kind: "audio",
                src: "data:audio/ogg;base64,T2dnUw==".into(),
                alt: "clip.ogg".into(),
            },
            RowMedia {
                kind: "file",
                src: "data:application/pdf;base64,JVBERi0=".into(),
                alt: "spec.pdf".into(),
            },
            RowMedia {
                kind: "audio",
                src: "https://cdn.example.test/blob".into(),
                alt: "track.mp3".into(),
            },
        ]
    );
}

#[test]
fn pretty_json_bounded_preserves_normal_and_exact_boundaries() {
    assert_eq!(pretty(&Value::Null), "");
    assert_eq!(pretty(&Value::String("raw".into())), "raw");
    for v in [
        json!({"a": 1, "b": [true, null]}),
        json!(42),
        json!(false),
        json!([]),
    ] {
        let full = serde_json::to_string_pretty(&v).unwrap();
        assert_eq!(pretty(&v), full);
        assert_eq!(pretty_json_bounded(&v, full.len()), (full.clone(), false));
        assert_eq!(
            pretty_json_bounded(&v, full.len() - 1),
            (full[..full.len() - 1].to_owned(), true)
        );
        assert_eq!(pretty_json_bounded(&v, 0), (String::new(), true));
    }

    // `[\n  "` (5) + payload + `"\n]` (3) = 8 bytes overhead.
    let exact = json!(["a".repeat(MAX_PRETTY_JSON_BYTES - 8)]);
    let exact_out = pretty(&exact);
    assert_eq!(exact_out.len(), MAX_PRETTY_JSON_BYTES);
    assert_eq!(exact_out, serde_json::to_string_pretty(&exact).unwrap());

    let over = json!(["a".repeat(MAX_PRETTY_JSON_BYTES - 7)]);
    let over_out = pretty(&over);
    assert_eq!(over_out.len(), MAX_PRETTY_JSON_BYTES);
    assert!(over_out.ends_with('…'));

    // Place a 4-byte scalar across `MAX_PRETTY_JSON_BYTES - 3` to exercise floor_char_boundary.
    let pad = "a".repeat(MAX_PRETTY_JSON_BYTES - 9);
    let mb_over = json!([format!("{pad}😀z")]);
    let mb_out = pretty(&mb_over);
    assert!(mb_out.len() < MAX_PRETTY_JSON_BYTES);
    assert!(mb_out.ends_with("a…"));
}

#[test]
fn pretty_json_bounded_splits_only_on_utf8_boundaries() {
    for ch in ["é", "中", "😀"] {
        let v = json!([ch]);
        let full = serde_json::to_string_pretty(&v).unwrap();
        for cap in 0..=full.len() {
            let (out, truncated) = pretty_json_bounded(&v, cap);
            assert_eq!(truncated, cap < full.len(), "ch={ch} cap={cap}");
            assert!(out.len() <= cap, "ch={ch} cap={cap}");
            assert!(full.starts_with(&out), "ch={ch} cap={cap}");
            assert!(full.is_char_boundary(out.len()), "ch={ch} cap={cap}");
            if truncated {
                assert!(out.len() >= cap.saturating_sub(3), "ch={ch} cap={cap}");
            }
        }
    }
}

#[test]
fn pretty_and_technical_trace_bound_deep_nested_amplification() {
    let depth = 120;
    let count = 20_000;
    let mut raw = String::with_capacity(depth * 2 + count * 2);
    for _ in 0..depth {
        raw.push('[');
    }
    for i in 0..count {
        if i > 0 {
            raw.push(',');
        }
        raw.push('0');
    }
    for _ in 0..depth {
        raw.push(']');
    }
    let deep: Value = serde_json::from_str(&raw).unwrap();

    let p = pretty(&deep);
    assert_eq!(p.len(), MAX_PRETTY_JSON_BYTES);
    assert!(p.starts_with("[\n  [\n") && p.ends_with('…'));

    let (small, cut) = pretty_json_bounded(&deep, 1_024);
    assert!(cut && small.len() == 1_024);

    let suffix = "\n\n… more characters truncated — use Copy for the full output.";
    let trace_val = tool_title::technical_trace(Some(&deep), None);
    let trace_str = tool_title::technical_trace(Some(&Value::String(raw)), None);
    assert_eq!(trace_val, trace_str);
    assert!(trace_val.ends_with(suffix));
    assert_eq!(trace_val.chars().count(), 20_000 + suffix.chars().count());

    assert_eq!(
        tool_title::technical_trace(Some(&json!({"k": "v"})), None),
        "Arguments:\n{\n  \"k\": \"v\"\n}"
    );
    // 19,900 4-byte emoji chars (~79.6 KiB) fit within the 20,000-char render limit.
    let emoji = json!({"e": "😀".repeat(19_900)});
    let emoji_trace = tool_title::technical_trace(Some(&emoji), None);
    assert!(!emoji_trace.contains("truncated"));
    assert!(emoji_trace.ends_with("\n}"));

    // Plain strings exceeding 20,000 chars keep their exact truncated count.
    let plain = Value::String("x".repeat(20_050));
    let plain_trace = tool_title::technical_trace(Some(&plain), None);
    assert!(
        plain_trace.ends_with("\n\n… 61 more characters truncated — use Copy for the full output.")
    );

    // Truncated base64 data URLs retain the truncation footer even after elision shrinks them.
    let img = json!({"img": format!("data:image/png;base64,{}", "A".repeat(100_000))});
    let img_trace = tool_title::technical_trace(Some(&img), None);
    assert!(img_trace.contains("[image/png data, ") && img_trace.ends_with(suffix));
}
