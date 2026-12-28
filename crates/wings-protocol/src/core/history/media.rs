//! User attachment & media extraction matching `c78524ca` wire rows and `519585b` Desktop
//! hydration (`embedded-images.ts`, `media-attachments.ts`, `hydration.ts`, `attachment-turn.ts`).
use super::*;
use std::collections::BTreeSet;
use std::ops::Bound;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MediaItem {
    pub(super) kind: &'static str,
    pub(super) src: String,
    pub(super) mime: String,
    pub(super) alt: String,
}

pub(super) fn first_nonempty<'a>(values: &[Option<&'a str>]) -> &'a str {
    values
        .iter()
        .copied()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

pub(super) fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn classify_kind(hint: &str) -> &'static str {
    let lower = hint.trim().to_ascii_lowercase();
    if lower == "image" || lower.starts_with("image/") || lower.starts_with("data:image/") {
        return "image";
    }
    if lower == "audio" || lower.starts_with("audio/") || lower.starts_with("data:audio/") {
        return "audio";
    }
    if lower == "video" || lower.starts_with("video/") || lower.starts_with("data:video/") {
        return "video";
    }
    let clean = lower.split(['?', '#']).next().unwrap_or(&lower);
    match clean.rsplit_once('.').map(|(_, e)| e).unwrap_or("") {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => "image",
        "mp3" | "wav" | "m4a" | "ogg" | "oga" | "opus" | "flac" | "aac" | "weba" | "aiff"
        | "aif" | "amr" => "audio",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" | "mpeg" | "mpg" | "3gp" | "wmv" | "flv" => {
            "video"
        }
        _ => "file",
    }
}

fn classify_item_kind(v: &Value, mime: &str, src: &str) -> &'static str {
    let explicit = v["kind"].as_str().map(str::trim).unwrap_or_default();
    let hint = if !mime.is_empty() { mime } else { explicit };
    if hint.is_empty() {
        return classify_kind(src);
    }
    let kind = classify_kind(hint);
    if kind == "file" && !explicit.is_empty() {
        return classify_kind(explicit);
    }
    kind
}

fn default_mime(kind: &str) -> &'static str {
    match kind {
        "image" => "image/png",
        "audio" => "audio/mpeg",
        "video" => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn is_data_url(raw: &str) -> bool {
    raw.as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
}

fn data_url_mime(src: &str) -> Option<&str> {
    if !is_data_url(src) {
        return None;
    }
    let rest = &src[5..];
    let header = &rest[..rest.find(',')?];
    let mime = header.split(';').next()?.trim();
    (!mime.is_empty() && mime.contains('/')).then_some(mime)
}

fn basename_for(raw: &str, kind: &str) -> String {
    let trimmed = raw.trim();
    if is_data_url(trimmed) {
        return kind.to_owned();
    }
    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    clean
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(clean)
        .to_owned()
}

fn basename_of(raw: &str) -> String {
    basename_for(raw, "image")
}

fn unquote_ref(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2 {
        let b = t.as_bytes();
        let (h, e) = (b[0], b[b.len() - 1]);
        if (h == b'`' && e == b'`') || (h == b'"' && e == b'"') || (h == b'\'' && e == b'\'') {
            return &t[1..t.len() - 1];
        }
    }
    t
}

fn is_abs_media_path(path: &str) -> bool {
    let p = path.trim();
    let b = p.as_bytes();
    p.starts_with('/')
        || p.starts_with("~/")
        || p.starts_with("\\\\")
        || b.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(b"file:"))
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

#[derive(Default)]
pub(super) struct MediaList {
    items: Vec<MediaItem>,
    index: HashMap<String, usize>,
}

impl MediaList {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn into_vec(self) -> Vec<MediaItem> {
        self.items
    }

    pub(super) fn push(&mut self, item: MediaItem) {
        if item.src.is_empty() {
            return;
        }
        if let Some(&idx) = self.index.get(&item.src) {
            let prev = &mut self.items[idx];
            if prev.kind == "file" && item.kind != "file" {
                prev.kind = item.kind;
            }
            if prev.alt.is_empty() && !item.alt.is_empty() {
                prev.alt = item.alt;
            }
            if prev.mime.is_empty() && !item.mime.is_empty() {
                prev.mime = item.mime;
            }
            return;
        }
        self.index.insert(item.src.clone(), self.items.len());
        self.items.push(item);
    }
}

fn item_from_attachment(att: &Value) -> Option<MediaItem> {
    let src = first_nonempty(&[
        att["url"].as_str(),
        att["data_url"].as_str(),
        att["path"].as_str(),
        att["src"].as_str(),
    ]);
    if src.is_empty() {
        return None;
    }
    let mime = first_nonempty(&[
        att["mime_type"].as_str(),
        att["mime"].as_str(),
        att["metadata"]["mime_type"].as_str(),
        data_url_mime(src),
    ]);
    let kind = classify_item_kind(att, mime, src);
    let alt_raw = first_nonempty(&[
        att["filename"].as_str(),
        att["name"].as_str(),
        att["alt"].as_str(),
        att["metadata"]["filename"].as_str(),
    ]);
    let alt = if alt_raw.is_empty() {
        basename_for(src, kind)
    } else {
        alt_raw.to_owned()
    };
    Some(MediaItem {
        kind,
        src: src.to_owned(),
        mime: mime.to_owned(),
        alt,
    })
}

pub(super) fn extract_explicit_media(m: &mut Value) -> (MediaList, bool) {
    let mut out = MediaList::default();
    let had = m.get("media").is_some_and(Value::is_array)
        || m.get("attachments").is_some_and(Value::is_array);
    for key in ["attachments", "media"] {
        if let Some(arr) = m.get_mut(key).and_then(Value::as_array_mut) {
            for att in std::mem::take(arr) {
                if let Some(item) = item_from_attachment(&att) {
                    out.push(item);
                }
            }
        }
    }
    if let Some(obj) = m.as_object_mut() {
        obj.remove("media");
    }
    (out, had)
}

fn part_alt(part: &Value, src: &str, kind: &str) -> String {
    let raw = first_nonempty(&[
        part["alt"].as_str(),
        part["filename"].as_str(),
        part["name"].as_str(),
        part["metadata"]["filename"].as_str(),
    ]);
    if !raw.is_empty() {
        raw.to_owned()
    } else if let Some(mp) = part["metadata"]["path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        basename_for(mp, kind)
    } else {
        basename_for(src, kind)
    }
}

fn part_mime<'a>(part: &'a Value, src: &'a str) -> &'a str {
    first_nonempty(&[
        part["mime_type"].as_str(),
        part["mime"].as_str(),
        part["metadata"]["mime_type"].as_str(),
        data_url_mime(src),
    ])
}

pub(super) fn extract_content_parts(content: &Value) -> Option<(String, Vec<MediaItem>)> {
    let parts = content.as_array()?;
    let (mut texts, mut media) = (Vec::new(), MediaList::default());
    for part in parts {
        if let Some(s) = part.as_str() {
            texts.push(s.to_owned());
            continue;
        }
        let tag = field(part, "type");
        match tag {
            "image_url" | "input_image" | "image" => {
                let src = first_nonempty(&[
                    part["image_url"]["url"].as_str(),
                    part["image_url"].as_str(),
                    part["url"].as_str(),
                    part["data_url"].as_str(),
                    part["path"].as_str(),
                    part["src"].as_str(),
                ]);
                if !src.is_empty() {
                    media.push(MediaItem {
                        kind: "image",
                        src: src.to_owned(),
                        mime: part_mime(part, src).to_owned(),
                        alt: part_alt(part, src, "image"),
                    });
                }
            }
            "audio" | "input_audio" | "video" | "file" => {
                let src = first_nonempty(&[
                    part["url"].as_str(),
                    part["data_url"].as_str(),
                    part["path"].as_str(),
                    part["src"].as_str(),
                ]);
                if !src.is_empty() {
                    let mime = part_mime(part, src);
                    let kind = match tag {
                        "audio" | "input_audio" => "audio",
                        "video" => "video",
                        _ => classify_item_kind(part, mime, src),
                    };
                    media.push(MediaItem {
                        kind,
                        src: src.to_owned(),
                        mime: mime.to_owned(),
                        alt: part_alt(part, src, kind),
                    });
                }
            }
            _ => {
                if let Some(t) = part["text"]
                    .as_str()
                    .or_else(|| part["content"].as_str())
                    .or_else(|| part["output_text"].as_str())
                {
                    texts.push(t.to_owned());
                }
            }
        }
    }
    Some((texts.join("\n"), media.into_vec()))
}

fn is_screenshot_line(trimmed: &str) -> bool {
    trimmed == "[screenshot]"
        || trimmed
            .strip_prefix("[screenshot detail=")
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|r| {
                !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
}

fn parse_clip_hint(trimmed: &str) -> Option<(&'static str, &str)> {
    for (prefix, kind, split_pipe) in [
        ("[Audio attached at: ", "audio", true),
        ("[Video attached at: ", "video", true),
        ("[The user attached an audio file at: ", "audio", false),
        ("[The user attached a video at: ", "video", false),
    ] {
        if let Some(rest) = trimmed
            .strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(']'))
        {
            let path = if split_pipe {
                rest.split(" | ").next().unwrap_or_default().trim()
            } else {
                rest.trim()
            };
            return (!path.is_empty()).then_some((kind, path));
        }
    }
    for (prefix, kind) in [
        ("[The user sent an audio file attachment: '", "audio"),
        ("[The user sent a video attachment: '", "video"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && let Some((_, after)) = rest.split_once("'. It is saved at: ")
            && let Some((path, _)) = after.split_once(". Its content is not inlined here.")
            && !path.trim().is_empty()
        {
            return Some((kind, path.trim()));
        }
    }
    None
}

fn lift_media_hints(text: &str) -> (String, Vec<MediaItem>, bool) {
    if !text.contains(" attached at: ")
        && !text.contains("[Video frames from ")
        && !text.contains("[The user attached ")
        && !text.contains("[The user sent ")
    {
        return (text.to_owned(), Vec::new(), false);
    }
    let (mut clips, mut kept, mut in_frames) = (Vec::new(), Vec::new(), false);
    let lines: Vec<&str> = text.split('\n').collect();
    for &line in &lines {
        let t = line.trim();
        if let Some((kind, path)) = parse_clip_hint(t) {
            clips.push(MediaItem {
                kind,
                src: path.to_owned(),
                mime: String::new(),
                alt: basename_of(path),
            });
            continue;
        }
        if t.starts_with("[Video frames from ") && t.ends_with(']') {
            in_frames = true;
            continue;
        }
        if t == "[audio omitted: not kept in saved history]" || (in_frames && is_screenshot_line(t))
        {
            continue;
        }
        in_frames = false;
        kept.push(line);
    }
    if clips.is_empty() && kept.len() == lines.len() {
        return (text.to_owned(), Vec::new(), false);
    }
    let rest = kept.join("\n").trim().to_owned();
    let cleaned = if !clips.is_empty() && rest == "What's in this attachment?" {
        String::new()
    } else {
        rest
    };
    (cleaned, clips, true)
}

fn parse_image_hint(trimmed: &str) -> Option<&str> {
    let rest = trimmed
        .strip_prefix("[Image attached at: ")
        .or_else(|| trimmed.strip_prefix("[Image attached: "))?
        .strip_suffix(']')?
        .trim();
    (!rest.is_empty()).then_some(rest)
}

fn lift_image_refs(text: &str) -> (String, Vec<String>, bool) {
    let (mut suffix_paths, mut working) = (Vec::new(), text);
    if let Some((head, tail)) = text.rsplit_once("\n\n") {
        let (mut hints, mut placeholders, mut in_ph, mut ok) = (Vec::new(), 0usize, false, true);
        for line in tail.trim_end_matches('\n').split('\n') {
            let t = line.trim();
            if !in_ph && let Some(p) = parse_image_hint(t) {
                hints.push(p.to_owned());
            } else if t == "[screenshot]" || t == "[image]" {
                in_ph = true;
                placeholders += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && !hints.is_empty() && hints.len() == placeholders {
            suffix_paths = hints;
            working = head;
        }
    }
    let (mut refs, mut kept) = (Vec::new(), Vec::new());
    for line in working.split('\n') {
        if let Some(rest) = line.strip_prefix("@image:") {
            let val = unquote_ref(rest.trim_end());
            if !val.is_empty() {
                refs.push(val.to_owned());
                continue;
            }
        }
        kept.push(line);
    }
    let mut img_ph_left = refs.len();
    if !refs.is_empty() {
        kept.retain(|line| {
            let t = line.trim();
            if t == "[screenshot]" {
                return false;
            }
            if t == "[image]" && img_ph_left > 0 {
                img_ph_left -= 1;
                return false;
            }
            true
        });
    }
    if refs.is_empty() && suffix_paths.is_empty() {
        return (text.to_owned(), Vec::new(), false);
    }
    refs.extend(suffix_paths);
    (kept.join("\n"), refs, true)
}

pub(super) fn lift_media_lines(text: &str) -> (String, Vec<MediaItem>, bool) {
    if !text.contains("MEDIA:") {
        return (text.to_owned(), Vec::new(), false);
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let (mut media, mut norm_rev, mut lifted) = (
        Vec::new(),
        BTreeSet::<Vec<u8>>::new(),
        vec![false; lines.len()],
    );
    let mut fence: Option<(char, usize)> = None;
    for (idx, &line) in lines.iter().enumerate() {
        let ts = line.trim_start();
        if let Some(ch @ ('`' | '~')) = ts.chars().next() {
            let n = ts.chars().take_while(|&c| c == ch).count();
            if n >= 3 {
                match fence {
                    Some((oc, on)) if oc == ch && n >= on && ts[n..].trim().is_empty() => {
                        fence = None
                    }
                    None => fence = Some((ch, n)),
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }
        if let Some(rest) = line.trim().strip_prefix("MEDIA:") {
            let path = unquote_ref(rest);
            if !path.is_empty() && is_abs_media_path(path) {
                lifted[idx] = true;
                let mut rev = path.replace('\\', "/").into_bytes();
                rev.reverse();
                norm_rev.insert(rev);
                media.push(MediaItem {
                    kind: classify_kind(path),
                    src: path.to_owned(),
                    mime: String::new(),
                    alt: basename_of(path),
                });
            }
        }
    }
    if media.is_empty() {
        return (text.to_owned(), Vec::new(), false);
    }
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|&(idx, &line)| {
            if lifted[idx] {
                return false;
            }
            if let Some(rest) = line.trim().strip_prefix("@file:") {
                let rel = unquote_ref(rest).replace('\\', "/");
                let rel = rel.strip_prefix("./").unwrap_or(&rel);
                if !rel.is_empty() && !is_abs_media_path(rel) {
                    let mut needle: Vec<u8> = rel.bytes().rev().collect();
                    needle.push(b'/');
                    if norm_rev
                        .range::<[u8], _>((Bound::Included(needle.as_slice()), Bound::Unbounded))
                        .next()
                        .is_some_and(|p| p.starts_with(&needle))
                    {
                        return false;
                    }
                }
            }
            true
        })
        .map(|(_, &l)| l)
        .collect();
    (kept.join("\n").trim().to_owned(), media, true)
}

fn split_leading_file_refs(text: &str) -> (String, Vec<MediaItem>, bool) {
    let ts = text.trim_start();
    if !ts.starts_with("@file:") && !ts.starts_with("@folder:") {
        return (text.to_owned(), Vec::new(), false);
    }
    let lines: Vec<&str> = ts.split('\n').collect();
    let (mut refs, mut consumed) = (Vec::new(), 0usize);
    for &line in &lines {
        let t = line.trim_end();
        let Some(raw) = t
            .strip_prefix("@file:")
            .or_else(|| t.strip_prefix("@folder:"))
        else {
            break;
        };
        let quoted = (raw.starts_with('`') && raw.ends_with('`'))
            || (raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\''));
        let path = unquote_ref(raw);
        if path.is_empty() || (!quoted && raw.chars().any(char::is_whitespace)) {
            break;
        }
        refs.push(MediaItem {
            kind: if t.starts_with("@folder:") {
                "file"
            } else {
                classify_kind(path)
            },
            src: path.to_owned(),
            mime: String::new(),
            alt: basename_of(path),
        });
        consumed += 1;
    }
    if refs.is_empty() {
        return (text.to_owned(), Vec::new(), false);
    }
    (lines[consumed..].join("\n").trim().to_owned(), refs, true)
}

fn extract_embedded_data_images(text: &str) -> (String, Vec<MediaItem>, bool) {
    const PREFIX: &str = "data:image/";
    const MARKER: &str = ";base64,";
    if !text.contains(PREFIX) {
        return (text.to_owned(), Vec::new(), false);
    }
    let (mut images, mut out, mut append, mut cursor) = (Vec::new(), String::new(), 0, 0);
    let b = text.as_bytes();
    while let Some(rel) = text[cursor..].find(PREFIX) {
        let start = cursor + rel;
        let mut p = start + PREFIX.len();
        while p < b.len()
            && (b[p].is_ascii_alphanumeric() || matches!(b[p], b'+' | b'-' | b'.' | b'_'))
        {
            p += 1;
        }
        if p == start + PREFIX.len() || !text[p..].starts_with(MARKER) {
            cursor = start + PREFIX.len();
            continue;
        }
        let mime = &text[start + 5..p];
        p += MARKER.len();
        let b64_start = p;
        while p < b.len() && (b[p].is_ascii_alphanumeric() || matches!(b[p], b'+' | b'/' | b'=')) {
            p += 1;
        }
        if p - b64_start < 64 {
            cursor = p;
            continue;
        }
        out.push_str(&text[append..start]);
        images.push(MediaItem {
            kind: "image",
            src: text[start..p].to_owned(),
            mime: mime.to_owned(),
            alt: "image".to_owned(),
        });
        append = p;
        cursor = p;
    }
    if images.is_empty() {
        return (text.to_owned(), Vec::new(), false);
    }
    out.push_str(&text[append..]);
    (out, images, true)
}

pub(super) fn write_attachments(m: &mut Value, items: Vec<MediaItem>) {
    let arr: Vec<Value> = items
        .into_iter()
        .map(|item| {
            let mime = if item.mime.is_empty() {
                default_mime(item.kind).to_owned()
            } else {
                item.mime
            };
            json!({"kind": item.kind, "url": item.src, "mime": mime, "name": item.alt})
        })
        .collect();
    if let Some(obj) = m.as_object_mut() {
        obj.insert("attachments".to_owned(), Value::Array(arr));
    }
}

pub(super) fn normalize_user_message(m: &mut Value) {
    let (mut media, explicit_changed) = extract_explicit_media(m);
    let (mut text, mut part_media, mut changed) =
        if let Some((joined, parts)) = extract_content_parts(&m["content"]) {
            (joined, parts, true)
        } else if let Some(s) = m["content"].as_str() {
            (s.to_owned(), Vec::new(), explicit_changed)
        } else {
            if !media.is_empty() {
                write_attachments(m, media.into_vec());
            }
            return;
        };
    let (t0, c0) = match normalize::strip_legacy_user_preamble(&text) {
        Some(cleaned) => (cleaned, true),
        None => (text, false),
    };
    let (t1, clips, c1) = lift_media_hints(&t0);
    let (t2, image_refs, c2) = lift_image_refs(&t1);
    let (t3, media_lines, c3) = lift_media_lines(&t2);
    let (t4, file_refs, c4) = split_leading_file_refs(&t3);
    let (t5, embedded_imgs, c5) = extract_embedded_data_images(&t4);
    text = t5;
    let text_changed = c0 || c1 || c2 || c3 || c4 || c5;
    changed |= text_changed;
    let part_img_idx: Vec<usize> = part_media
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (item.kind == "image").then_some(i))
        .collect();
    let paired_refs = !image_refs.is_empty() && image_refs.len() == part_img_idx.len();
    if paired_refs {
        for (path, idx) in image_refs.iter().zip(part_img_idx) {
            if part_media[idx].alt.is_empty() || part_media[idx].alt == "image" {
                part_media[idx].alt = basename_of(path);
            }
        }
    }
    for item in part_media
        .into_iter()
        .chain(file_refs)
        .chain(media_lines)
        .chain(clips)
        .chain(embedded_imgs)
    {
        media.push(item);
    }
    if !paired_refs {
        for path in image_refs {
            let alt = basename_of(&path);
            media.push(MediaItem {
                kind: "image",
                src: path,
                mime: String::new(),
                alt,
            });
        }
    }
    if changed {
        if text_changed {
            text = text.trim().to_owned();
        }
        m["content"] = Value::String(text);
    }
    if !media.is_empty() {
        write_attachments(m, media.into_vec());
    }
}

fn strip_memory_context(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let (open, close) = ("<memory-context>", "</memory-context>");
    if !lower.contains(open) {
        return text.to_owned();
    }
    let (mut out, mut cursor) = (String::new(), 0usize);
    while let Some(rel) = lower[cursor..].find(open) {
        let start = cursor + rel;
        out.push_str(&text[cursor..start]);
        out.push(' ');
        match lower[start + open.len()..].find(close) {
            Some(end_rel) => cursor = start + open.len() + end_rel + close.len(),
            None => return out,
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn tolerant_user_caption(text: &str) -> (String, bool) {
    let mem = strip_memory_context(text);
    let (t1, _, c1) = lift_media_hints(&mem);
    let (t2, _, c2) = lift_image_refs(&t1);
    let (t3, _, c3) = lift_media_lines(&t2);
    let (t4, _, c4) = split_leading_file_refs(&t3);
    let (t5, _, c5) = extract_embedded_data_images(&t4);
    let (mut kept, mut short) = (Vec::new(), false);
    for line in t5.split('\n') {
        let t = line.trim();
        if matches!(t, "[screenshot]" | "[image]" | "[attachment]" | "[file]")
            || parse_image_hint(t).is_some()
        {
            short = true;
            continue;
        }
        kept.push(line);
    }
    (
        collapse_ws(&kept.join(" ")),
        c1 || c2 || c3 || c4 || c5 || short,
    )
}

pub(super) fn user_row_matches_live(persisted: &Row, live: &Row) -> bool {
    if persisted.display_kind.is_some() || live.display_kind.is_some() {
        return machine_notice::rows_match(persisted, live);
    }
    if !persisted.submission_ids.is_empty() && !live.submission_ids.is_empty() {
        return persisted.shares_submission(live);
    }
    if persisted.text == live.text {
        return true;
    }
    let (p_cap, p_mark) = tolerant_user_caption(&persisted.text);
    let (l_cap, l_mark) = tolerant_user_caption(&live.text);
    let p_ev = !persisted.media.is_empty() || p_mark;
    let l_ev = !live.media.is_empty() || l_mark;
    // Mirror `519585b` `attachment-turn.ts:74-78`: empty captions never match blindly.
    p_ev && l_ev && !p_cap.is_empty() && p_cap == l_cap
}
