//! Parser for Mermaid `classDiagram` / `classDiagram-v2` diagrams.

use super::model::{
    ClassDef, ClassDiagram, Deadline, DiagramError, Direction, EdgeMarker, FlowEdge, LineStyle,
    RenderLimits, Subgraph, clean_label, consume_metadata_line, parse_quoted,
    split_colon_outside_quotes, strip_keyword,
};

const REL_OPS: &[(&str, LineStyle, EdgeMarker, EdgeMarker)] = &[
    (
        "<|..|>",
        LineStyle::Dotted,
        EdgeMarker::HollowTriangle,
        EdgeMarker::HollowTriangle,
    ),
    (
        "<|--|>",
        LineStyle::Solid,
        EdgeMarker::HollowTriangle,
        EdgeMarker::HollowTriangle,
    ),
    (
        "<|..",
        LineStyle::Dotted,
        EdgeMarker::HollowTriangle,
        EdgeMarker::None,
    ),
    (
        "..|>",
        LineStyle::Dotted,
        EdgeMarker::None,
        EdgeMarker::HollowTriangle,
    ),
    (
        "<|--",
        LineStyle::Solid,
        EdgeMarker::HollowTriangle,
        EdgeMarker::None,
    ),
    (
        "--|>",
        LineStyle::Solid,
        EdgeMarker::None,
        EdgeMarker::HollowTriangle,
    ),
    (
        "*--",
        LineStyle::Solid,
        EdgeMarker::FilledDiamond,
        EdgeMarker::None,
    ),
    (
        "--*",
        LineStyle::Solid,
        EdgeMarker::None,
        EdgeMarker::FilledDiamond,
    ),
    (
        "*..",
        LineStyle::Dotted,
        EdgeMarker::FilledDiamond,
        EdgeMarker::None,
    ),
    (
        "..*",
        LineStyle::Dotted,
        EdgeMarker::None,
        EdgeMarker::FilledDiamond,
    ),
    (
        "o--",
        LineStyle::Solid,
        EdgeMarker::HollowDiamond,
        EdgeMarker::None,
    ),
    (
        "--o",
        LineStyle::Solid,
        EdgeMarker::None,
        EdgeMarker::HollowDiamond,
    ),
    (
        "o..",
        LineStyle::Dotted,
        EdgeMarker::HollowDiamond,
        EdgeMarker::None,
    ),
    (
        "..o",
        LineStyle::Dotted,
        EdgeMarker::None,
        EdgeMarker::HollowDiamond,
    ),
    (
        "<-->",
        LineStyle::Solid,
        EdgeMarker::OpenArrow,
        EdgeMarker::OpenArrow,
    ),
    (
        "<..>",
        LineStyle::Dotted,
        EdgeMarker::OpenArrow,
        EdgeMarker::OpenArrow,
    ),
    (
        "<--",
        LineStyle::Solid,
        EdgeMarker::OpenArrow,
        EdgeMarker::None,
    ),
    (
        "-->",
        LineStyle::Solid,
        EdgeMarker::None,
        EdgeMarker::OpenArrow,
    ),
    (
        "<..",
        LineStyle::Dotted,
        EdgeMarker::OpenArrow,
        EdgeMarker::None,
    ),
    (
        "..>",
        LineStyle::Dotted,
        EdgeMarker::None,
        EdgeMarker::OpenArrow,
    ),
    ("--", LineStyle::Solid, EdgeMarker::None, EdgeMarker::None),
    ("..", LineStyle::Dotted, EdgeMarker::None, EdgeMarker::None),
];

pub(crate) fn parse_class(
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<ClassDiagram, DiagramError> {
    let mut cd = ClassDiagram {
        title,
        ..Default::default()
    };
    let mut in_acc_descr = false;
    let mut active_class: Option<usize> = None;
    let mut ns_stack: Vec<usize> = Vec::new();
    let mut pending_stereo: Option<String> = None;

    for raw in lines {
        deadline.check()?;
        let line = raw.trim().trim_end_matches(';').trim();
        if line.is_empty() || consume_metadata_line(line, &mut cd.title, &mut in_acc_descr) {
            continue;
        }
        if let Some(cidx) = active_class {
            if line == "}" {
                active_class = None;
                continue;
            }
            push_member(&mut cd.classes[cidx], line)?;
            continue;
        }
        if line == "}" {
            ns_stack.pop().ok_or(DiagramError::InvalidSyntax)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "direction") {
            cd.direction = Direction::parse(rest.trim()).ok_or(DiagramError::InvalidSyntax)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "title")
            && !rest.is_empty()
        {
            cd.title = Some(clean_label(rest)?);
            continue;
        }
        if let Some(rest) = strip_keyword(line, "note") {
            let (class, text) = match strip_keyword(rest, "for") {
                Some(r) => {
                    let (id, text) = r.split_once('"').ok_or(DiagramError::InvalidSyntax)?;
                    (Some(id.trim()), format!("\"{text}"))
                }
                None => (None, rest.to_owned()),
            };
            if cd.notes.len() + cd.classes.len() >= limits.max_nodes {
                return Err(DiagramError::TooManyNodes);
            }
            let class = class
                .map(|id| ensure_class(&mut cd, id, None, ns_stack.last().copied(), limits))
                .transpose()?;
            cd.notes.push((class, clean_label(&text)?));
            continue;
        }
        if strip_keyword(line, "link").is_some()
            || strip_keyword(line, "click").is_some()
            || strip_keyword(line, "style").is_some()
            || strip_keyword(line, "cssClass").is_some()
            || strip_keyword(line, "classDef").is_some()
            || strip_keyword(line, "callback").is_some()
        {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "namespace") {
            if ns_stack.len() >= limits.max_subgraph_depth {
                return Err(DiagramError::NestingTooDeep);
            }
            let name = rest.trim().trim_end_matches('{').trim();
            if name.is_empty() {
                return Err(DiagramError::InvalidSyntax);
            }
            let ns_idx = cd.namespaces.len();
            cd.namespaces.push(Subgraph {
                id: name.to_owned(),
                title: clean_label(name)?,
                parent: ns_stack.last().copied(),
                direction: None,
                members: Vec::new(),
            });
            ns_stack.push(ns_idx);
            continue;
        }
        // Standalone stereotype annotation: `<<interface>> Shape` or `<<interface>>` before class.
        if let Some((stereo, rest)) = parse_leading_stereotype(line) {
            if rest.is_empty() {
                pending_stereo = Some(stereo);
            } else {
                let cidx = ensure_class(&mut cd, rest, None, ns_stack.last().copied(), limits)?;
                cd.classes[cidx].stereotype = Some(stereo);
            }
            continue;
        }
        if let Some(rest) = strip_keyword(line, "class") {
            let (opens, cidx) = parse_class_decl(rest, &mut cd, ns_stack.last().copied(), limits)?;
            if let Some(stereo) = pending_stereo.take() {
                cd.classes[cidx].stereotype = Some(stereo);
            }
            if opens {
                active_class = Some(cidx);
            }
            continue;
        }
        if let Some(edge) = try_parse_relation(line, &mut cd, ns_stack.last().copied(), limits)? {
            if cd.edges.len() >= limits.max_edges {
                return Err(DiagramError::TooManyEdges);
            }
            cd.edges.push(edge);
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once(':') {
            let id = normalize_class_name(lhs.trim());
            if id.is_empty() || id.contains(' ') {
                return Err(DiagramError::InvalidSyntax);
            }
            let cidx = ensure_class(&mut cd, &id, None, ns_stack.last().copied(), limits)?;
            push_member(&mut cd.classes[cidx], rhs.trim())?;
            continue;
        }
        return Err(DiagramError::InvalidSyntax);
    }
    if active_class.is_some() || !ns_stack.is_empty() || in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    if cd.classes.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(cd)
}

fn parse_leading_stereotype(s: &str) -> Option<(String, &str)> {
    let inner = s.trim().strip_prefix("<<")?;
    let end = inner.find(">>")?;
    Some((inner[..end].trim().to_owned(), inner[end + 2..].trim()))
}

fn normalize_class_name(raw: &str) -> String {
    let stripped = raw.split(":::").next().unwrap_or(raw).trim();
    let trimmed = stripped.trim_matches('`');
    with_generics(trimmed)
}

/// Writes `List~Point~` as `List<Point>`, also when nested. Text whose marks do not pair up is
/// kept as it is.
fn with_generics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    let mut chars = text.chars().peekable();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        if c != '~' {
            out.push(c);
        } else if word(before) && chars.peek().is_some_and(|&n| word(n)) {
            depth += 1;
            out.push('<');
        } else if depth > 0 {
            depth -= 1;
            out.push('>');
        } else {
            out.push(c);
        }
        before = c;
    }
    if depth == 0 { out } else { text.to_owned() }
}

fn ensure_class(
    cd: &mut ClassDiagram,
    raw_id: &str,
    label: Option<String>,
    ns: Option<usize>,
    limits: &RenderLimits,
) -> Result<usize, DiagramError> {
    let display = normalize_class_name(raw_id);
    let key = raw_id
        .split(":::")
        .next()
        .unwrap_or(raw_id)
        .split('~')
        .next()
        .unwrap_or(raw_id)
        .trim()
        .trim_matches('`');
    if key.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    if let Some(idx) = cd.classes.iter().position(|c| c.id == key) {
        if let Some(lbl) = label {
            cd.classes[idx].label = lbl;
        } else if display.contains('<') && !cd.classes[idx].label.contains('<') {
            cd.classes[idx].label = display;
        }
        if cd.classes[idx].namespace.is_none()
            && let Some(n) = ns
        {
            cd.classes[idx].namespace = Some(n);
            cd.namespaces[n].members.push(idx);
        }
        return Ok(idx);
    }
    if cd.classes.len() >= limits.max_nodes {
        return Err(DiagramError::TooManyNodes);
    }
    let idx = cd.classes.len();
    cd.classes.push(ClassDef {
        id: key.to_owned(),
        label: label.unwrap_or(display),
        stereotype: None,
        attributes: Vec::new(),
        methods: Vec::new(),
        namespace: ns,
    });
    if let Some(n) = ns {
        cd.namespaces[n].members.push(idx);
    }
    Ok(idx)
}

fn parse_class_decl(
    rest: &str,
    cd: &mut ClassDiagram,
    ns: Option<usize>,
    limits: &RenderLimits,
) -> Result<(bool, usize), DiagramError> {
    let t = rest.trim();
    let (head, opens, inline_body) = if let Some(brace) = t.find('{') {
        let after = t[brace + 1..].trim();
        if let Some(before_close) = after.strip_suffix('}') {
            (t[..brace].trim(), false, Some(before_close.trim()))
        } else if after.is_empty() {
            (t[..brace].trim(), true, None)
        } else {
            return Err(DiagramError::InvalidSyntax);
        }
    } else {
        (t, false, None)
    };
    let (name_part, label) = if let Some(open) = head.find('[')
        && head.ends_with(']')
    {
        let lbl = clean_label(&head[open + 1..head.len() - 1])?;
        (head[..open].trim(), Some(lbl))
    } else {
        (head, None)
    };
    let cidx = ensure_class(cd, name_part, label, ns, limits)?;
    if let Some(body) = inline_body
        && !body.is_empty()
    {
        for part in body.split(';') {
            let p = part.trim();
            if !p.is_empty() {
                push_member(&mut cd.classes[cidx], p)?;
            }
        }
    }
    Ok((opens, cidx))
}

fn push_member(cls: &mut ClassDef, raw: &str) -> Result<(), DiagramError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(());
    }
    // `<<interface>> +draw()` on one line: the annotation comes first, then a member.
    if let Some((stereotype, rest)) = parse_leading_stereotype(t) {
        cls.stereotype = Some(stereotype);
        return push_member(cls, rest);
    }
    let clean = with_generics(&clean_label(t)?);
    if cls.attributes.len() + cls.methods.len() >= 64 {
        return Err(DiagramError::TooManyNodes);
    }
    if clean.contains('(') {
        cls.methods.push(clean);
    } else {
        cls.attributes.push(clean);
    }
    Ok(())
}

fn try_parse_relation(
    line: &str,
    cd: &mut ClassDiagram,
    ns: Option<usize>,
    limits: &RenderLimits,
) -> Result<Option<FlowEdge>, DiagramError> {
    let (rel_part, label) = match split_colon_outside_quotes(line) {
        Some((a, b)) => (a.trim(), Some(clean_label(b.trim())?)),
        None => (line.trim(), None),
    };
    let label = label.filter(|s| !s.is_empty());
    let Some((pos, len, style, start_marker, end_marker)) = find_rel_op(rel_part) else {
        return Ok(None);
    };
    let lhs = rel_part[..pos].trim();
    let rhs = rel_part[pos + len..].trim();
    if lhs.is_empty() || rhs.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    let (from_name, from_card) = if lhs.ends_with('"') {
        split_trailing_quote(lhs)?
    } else {
        (lhs, None)
    };
    let (to_card, to_name) = if rhs.starts_with('"') {
        let (card, rem) = parse_quoted(rhs).ok_or(DiagramError::InvalidSyntax)?;
        (Some(card), rem.trim())
    } else {
        (None, rhs)
    };
    if from_name.contains(' ') || to_name.contains(' ') {
        return Ok(None);
    }
    let from = ensure_class(cd, from_name, None, ns, limits)?;
    let to = ensure_class(cd, to_name, None, ns, limits)?;
    Ok(Some(FlowEdge {
        from,
        to,
        label,
        style,
        start_marker,
        end_marker,
        from_card,
        to_card,
        from_group: None,
        to_group: None,
    }))
}

fn split_trailing_quote(s: &str) -> Result<(&str, Option<String>), DiagramError> {
    let bytes = s.as_bytes();
    let mut i = bytes.len() - 1;
    while i > 0 {
        i -= 1;
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            let (card, rem) = parse_quoted(&s[i..]).ok_or(DiagramError::InvalidSyntax)?;
            if !rem.trim().is_empty() {
                return Err(DiagramError::InvalidSyntax);
            }
            return Ok((s[..i].trim(), Some(card)));
        }
    }
    Err(DiagramError::InvalidSyntax)
}

fn find_rel_op(s: &str) -> Option<(usize, usize, LineStyle, EdgeMarker, EdgeMarker)> {
    let bytes = s.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i < bytes.len() {
        if in_quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_quote = true;
            i += 1;
            continue;
        }
        for &(tok, style, start, end) in REL_OPS {
            if s[i..].starts_with(tok) {
                return Some((i, tok.len(), style, start, end));
            }
        }
        i += 1;
    }
    None
}
