//! Parser for Mermaid `flowchart` and `graph` diagrams.
//!
//! Supports all directions (`TD`, `TB`, `BT`, `LR`, `RL`), 14 node shapes,
//! quoted/markdown labels, `:::class` tags, solid/dotted/thick/invisible edges
//! with arrowheads/circle/cross ends, pipe and inline edge labels, chained edges,
//! `&` fan-out/fan-in, nested subgraphs, and safe ignoring of styling directives.

use super::model::{
    Deadline, DiagramError, Direction, EdgeMarker, FlowEdge, FlowGraph, LineStyle, NodeShape,
    RenderLimits, Subgraph, clean_label, consume_metadata_line, split_statements, strip_keyword,
    unquote,
};

#[derive(Clone, Debug)]
struct ParsedEdge {
    style: LineStyle,
    start: EdgeMarker,
    end: EdgeMarker,
    label: Option<String>,
}

pub(crate) fn parse_flowchart(
    header_rest: &str,
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<FlowGraph, DiagramError> {
    let dir_tok = header_rest.trim().trim_end_matches(';').trim();
    let direction = if dir_tok.is_empty() {
        Direction::TopDown
    } else {
        Direction::parse(dir_tok).ok_or(DiagramError::InvalidSyntax)?
    };
    let mut graph = FlowGraph {
        title,
        direction,
        ..Default::default()
    };
    let mut sg_stack: Vec<usize> = Vec::new();
    let mut in_acc_descr = false;
    let mut raw_edges: Vec<(Vec<String>, ParsedEdge, Vec<String>)> = Vec::new();

    for line in lines {
        deadline.check()?;
        if consume_metadata_line(line, &mut graph.title, &mut in_acc_descr) {
            continue;
        }
        for stmt in split_statements(line) {
            deadline.check()?;
            if consume_metadata_line(stmt, &mut graph.title, &mut in_acc_descr) {
                continue;
            }
            if is_ignored_directive(stmt) {
                continue;
            }
            if let Some(rest) = strip_keyword(stmt, "direction") {
                let d = Direction::parse(rest.trim()).ok_or(DiagramError::InvalidSyntax)?;
                if let Some(&sg) = sg_stack.last() {
                    graph.subgraphs[sg].direction = Some(d);
                } else {
                    graph.direction = d;
                }
                continue;
            }
            if let Some(rest) = strip_keyword(stmt, "subgraph") {
                if sg_stack.len() >= limits.max_subgraph_depth {
                    return Err(DiagramError::NestingTooDeep);
                }
                if graph.subgraphs.len() >= limits.max_nodes {
                    return Err(DiagramError::TooManyNodes);
                }
                let (id, sg_title) = parse_subgraph_header(rest, graph.subgraphs.len())?;
                let parent = sg_stack.last().copied();
                let sg_idx = graph.subgraphs.len();
                graph.subgraphs.push(Subgraph {
                    id,
                    title: sg_title,
                    parent,
                    direction: None,
                    members: Vec::new(),
                });
                sg_stack.push(sg_idx);
                continue;
            }
            if stmt.eq_ignore_ascii_case("end") {
                sg_stack.pop().ok_or(DiagramError::InvalidSyntax)?;
                continue;
            }
            let current_sg = sg_stack.last().copied();
            parse_chain_statement(stmt, &mut graph, current_sg, limits, &mut raw_edges)?;
        }
    }
    if !sg_stack.is_empty() || in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    resolve_edges(&mut graph, raw_edges, limits)?;
    graph.resolve_containers()?;
    if graph.nodes.is_empty() && graph.subgraphs.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(graph)
}

fn is_ignored_directive(stmt: &str) -> bool {
    strip_keyword(stmt, "classDef").is_some()
        || strip_keyword(stmt, "class").is_some()
        || strip_keyword(stmt, "style").is_some()
        || strip_keyword(stmt, "linkStyle").is_some()
        || strip_keyword(stmt, "click").is_some()
}

fn parse_subgraph_header(rest: &str, idx: usize) -> Result<(String, String), DiagramError> {
    let t = rest.trim();
    if t.is_empty() {
        let id = format!("subgraph_{idx}");
        return Ok((id.clone(), id));
    }
    if t.starts_with('"') {
        let title = clean_label(t)?;
        return Ok((format!("subgraph_{idx}"), title));
    }
    if let Some(open) = t.find('[')
        && t.ends_with(']')
    {
        let id = t[..open].trim();
        let inner = &t[open + 1..t.len() - 1];
        if !id.is_empty() {
            return Ok((id.to_owned(), clean_label(inner)?));
        }
    }
    let clean = clean_label(t)?;
    let id = t
        .split_whitespace()
        .next()
        .filter(|tok| is_valid_id(tok) && !t.contains(' '))
        .map_or_else(|| format!("subgraph_{idx}"), str::to_owned);
    Ok((id, clean))
}

fn parse_chain_statement(
    stmt: &str,
    graph: &mut FlowGraph,
    sg: Option<usize>,
    limits: &RenderLimits,
    raw_edges: &mut Vec<(Vec<String>, ParsedEdge, Vec<String>)>,
) -> Result<(), DiagramError> {
    let mut rest = stmt.trim();
    let mut left_group = parse_node_group(&mut rest, graph, sg, limits)?;
    while !rest.is_empty() {
        let edge = parse_edge_op(&mut rest)?;
        rest = rest.trim_start();
        if rest.is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        let right_group = parse_node_group(&mut rest, graph, sg, limits)?;
        raw_edges.push((left_group, edge, right_group.clone()));
        left_group = right_group;
    }
    Ok(())
}

fn parse_node_group(
    rest: &mut &str,
    graph: &mut FlowGraph,
    sg: Option<usize>,
    limits: &RenderLimits,
) -> Result<Vec<String>, DiagramError> {
    let mut ids = Vec::new();
    loop {
        *rest = rest.trim_start();
        let id = parse_node_atom(rest, graph, sg, limits)?;
        ids.push(id);
        let after = rest.trim_start();
        if let Some(next) = after.strip_prefix('&') {
            *rest = next;
        } else {
            *rest = after;
            break;
        }
    }
    Ok(ids)
}

fn is_id_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')
}

fn is_valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| is_id_char(b) || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

fn looks_like_edge_start(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 2 {
        return false;
    }
    match b[0] {
        b'-' => matches!(b[1], b'-' | b'.' | b'>'),
        b'=' => matches!(b[1], b'=' | b'>'),
        b'<' => b.starts_with(b"<--") || b.starts_with(b"<-.") || b.starts_with(b"<=="),
        b'o' => b.starts_with(b"o--") || b.starts_with(b"o-.") || b.starts_with(b"o=="),
        b'x' => b.starts_with(b"x--") || b.starts_with(b"x-.") || b.starts_with(b"x=="),
        b'~' => b.starts_with(b"~~~"),
        _ => false,
    }
}

fn parse_node_atom(
    rest: &mut &str,
    graph: &mut FlowGraph,
    sg: Option<usize>,
    limits: &RenderLimits,
) -> Result<String, DiagramError> {
    let s = *rest;
    if s.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    let bytes = s.as_bytes();
    if !is_id_char(bytes[0]) && bytes[0] < 0x80 {
        return Err(DiagramError::InvalidSyntax);
    }
    let mut end = 0;
    while end < bytes.len() {
        if bytes[end] == b'-' {
            if looks_like_edge_start(&s[end..]) {
                break;
            }
            if bytes
                .get(end + 1)
                .is_some_and(|&nb| is_id_char(nb) || nb >= 0x80)
            {
                end += 1;
                continue;
            }
            break;
        }
        if is_id_char(bytes[end]) {
            end += 1;
            continue;
        }
        if bytes[end] >= 0x80 {
            let ch = s[end..].chars().next().unwrap_or(' ');
            if ch.is_alphanumeric() {
                end += ch.len_utf8();
                continue;
            }
        }
        break;
    }
    if end == 0 {
        return Err(DiagramError::InvalidSyntax);
    }
    let id = &s[..end];
    let mut after = &s[end..];
    let (shape, label) = if let Some((sh, raw_lbl, next)) = parse_node_shape(after)? {
        after = next;
        (Some(sh), Some(clean_label(raw_lbl)?))
    } else {
        (None, None)
    };
    // Optional `:::className` suffix.
    if let Some(cls) = after.strip_prefix(":::") {
        let cls_end = cls
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
        after = &cls[cls_end..];
    }
    // Defer creating a node if `id` is already a declared subgraph and has no shape.
    let is_existing_sg = shape.is_none() && graph.subgraphs.iter().any(|g| g.id == id);
    if !is_existing_sg {
        graph.ensure_node(id, label.as_deref(), shape, sg, limits)?;
    }
    *rest = after;
    Ok(id.to_owned())
}

const SHAPE_DELIMS: &[(&str, &str, NodeShape)] = &[
    ("(((", ")))", NodeShape::DoubleCircle),
    ("([", "])", NodeShape::Stadium),
    ("[[", "]]", NodeShape::Subroutine),
    ("[(", ")]", NodeShape::Cylinder),
    ("((", "))", NodeShape::Circle),
    ("{{", "}}", NodeShape::Hexagon),
    ("[/", "/]", NodeShape::Parallelogram),
    ("[\\", "\\]", NodeShape::ParallelogramAlt),
    ("[/", "\\]", NodeShape::Trapezoid),
    ("[\\", "/]", NodeShape::TrapezoidAlt),
    (">", "]", NodeShape::Asymmetric),
    ("[", "]", NodeShape::Rect),
    ("(", ")", NodeShape::Rounded),
    ("{", "}", NodeShape::Diamond),
];

fn parse_node_shape(s: &str) -> Result<Option<(NodeShape, &str, &str)>, DiagramError> {
    for &(open, close, shape) in SHAPE_DELIMS {
        if let Some(inner_start) = s.strip_prefix(open) {
            if let Some(pos) = find_closing_delim(inner_start, close, open) {
                return Ok(Some((
                    shape,
                    &inner_start[..pos],
                    &inner_start[pos + close.len()..],
                )));
            }
            // Wait: `[/a\]` vs `[/a/]`: keep trying remaining matching openers before failing.
            if open == "[/" || open == "[\\" {
                continue;
            }
            return Err(DiagramError::InvalidSyntax);
        }
    }
    if s.starts_with(['[', '(', '{', '>']) {
        return Err(DiagramError::InvalidSyntax);
    }
    Ok(None)
}

fn find_closing_delim(s: &str, close: &str, open: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let cb = close.as_bytes();
    let ob = open.as_bytes();
    let mut i = 0;
    let mut in_quote = false;
    let mut depth = 0usize;
    let track_nesting = ob.len() == 1 && cb.len() == 1 && matches!(ob[0], b'[' | b'(' | b'{');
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
        if track_nesting && bytes[i] == ob[0] {
            depth += 1;
            i += 1;
            continue;
        }
        if depth == 0 && bytes[i..].starts_with(cb) {
            return Some(i);
        }
        if track_nesting && bytes[i] == cb[0] {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }
    None
}

fn parse_edge_op(rest: &mut &str) -> Result<ParsedEdge, DiagramError> {
    let s = rest.trim_start();
    // Invisible link `~~~`.
    if s.starts_with("~~~") {
        let len = s.bytes().take_while(|&b| b == b'~').count();
        *rest = &s[len..];
        return Ok(ParsedEdge {
            style: LineStyle::Invisible,
            start: EdgeMarker::None,
            end: EdgeMarker::None,
            label: None,
        });
    }
    // Optional start marker.
    let (start_marker, body) = if let Some(r) = s.strip_prefix('<') {
        (EdgeMarker::Arrow, r)
    } else if s.starts_with("o--") || s.starts_with("o-.") || s.starts_with("o==") {
        (EdgeMarker::Circle, &s[1..])
    } else if s.starts_with("x--") || s.starts_with("x-.") || s.starts_with("x==") {
        (EdgeMarker::Cross, &s[1..])
    } else {
        (EdgeMarker::None, s)
    };

    // Dotted arrow/line: `-.->`, `-.-`, `-. label .->`, `-. label .-`
    if let Some(after_dot) = body.strip_prefix("-.") {
        return parse_dotted_edge(after_dot, start_marker, rest);
    }
    // Thick arrow/line: `==>`, `===`, `== label ==>`, `== label ===`
    if let Some(after_eq) = body.strip_prefix("==") {
        return parse_repeated_edge(after_eq, b'=', LineStyle::Thick, start_marker, rest);
    }
    // Solid arrow/line: `-->`, `---`, `-- label -->`, `-- label ---`, `--o`, `--x`
    if let Some(after_dash) = body.strip_prefix("--") {
        return parse_repeated_edge(after_dash, b'-', LineStyle::Solid, start_marker, rest);
    }
    Err(DiagramError::InvalidSyntax)
}

fn parse_dotted_edge<'a>(
    after_dot: &'a str,
    start: EdgeMarker,
    rest: &mut &'a str,
) -> Result<ParsedEdge, DiagramError> {
    // Inline dotted label: `-. label .->` or `-. label .-`
    if after_dot.starts_with(' ') || after_dot.starts_with('"') {
        if let Some(pos) = after_dot.find(".-") {
            let lbl = clean_label(after_dot[..pos].trim())?;
            let tail = &after_dot[pos + 2..];
            let (end, rem) = parse_end_marker(tail);
            *rest = rem;
            return Ok(ParsedEdge {
                style: LineStyle::Dotted,
                start,
                end,
                label: (!lbl.is_empty()).then_some(lbl),
            });
        }
        return Err(DiagramError::InvalidSyntax);
    }
    // Consume extra dots/dashes in `-.->`, `-..->`, `-.-`.
    let consumed = after_dot
        .bytes()
        .take_while(|&b| b == b'.' || b == b'-')
        .count();
    let tail = &after_dot[consumed..];
    let (end, rem) = parse_end_marker(tail);
    let (label, rem) = parse_pipe_label(rem)?;
    *rest = rem;
    Ok(ParsedEdge {
        style: LineStyle::Dotted,
        start,
        end,
        label,
    })
}

fn parse_repeated_edge<'a>(
    after: &'a str,
    ch: u8,
    style: LineStyle,
    start: EdgeMarker,
    rest: &mut &'a str,
) -> Result<ParsedEdge, DiagramError> {
    // Inline label: `-- text -->` or `== text ==>`.
    if after.starts_with(' ') && !after.trim_start().starts_with('|') {
        let needle = if ch == b'-' { "--" } else { "==" };
        if let Some(pos) = find_inline_edge_close(after, needle) {
            let lbl = clean_label(after[..pos].trim())?;
            let mut tail = &after[pos..];
            let run = tail.bytes().take_while(|&b| b == ch).count();
            tail = &tail[run..];
            let (end, rem) = parse_end_marker(tail);
            *rest = rem;
            return Ok(ParsedEdge {
                style,
                start,
                end,
                label: (!lbl.is_empty()).then_some(lbl),
            });
        }
        return Err(DiagramError::InvalidSyntax);
    }
    let extra = after.bytes().take_while(|&b| b == ch).count();
    let tail = &after[extra..];
    let (end, rem) = parse_end_marker(tail);
    let (label, rem) = parse_pipe_label(rem)?;
    // Must have at least 3 total stem chars if no end marker (e.g. `---`, `===`).
    if end == EdgeMarker::None && start == EdgeMarker::None && extra == 0 {
        return Err(DiagramError::InvalidSyntax);
    }
    *rest = rem;
    Ok(ParsedEdge {
        style,
        start,
        end,
        label,
    })
}

fn find_inline_edge_close(s: &str, needle: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let nb = needle.as_bytes();
    let mut in_quote = false;
    let mut i = 1;
    while i + nb.len() <= bytes.len() {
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
        if bytes[i..].starts_with(nb) && bytes[i - 1].is_ascii_whitespace() {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_end_marker(s: &str) -> (EdgeMarker, &str) {
    if let Some(r) = s.strip_prefix('>') {
        (EdgeMarker::Arrow, r)
    } else if let Some(r) = s.strip_prefix('o')
        && (r.is_empty() || r.starts_with([' ', '\t', '|']))
    {
        (EdgeMarker::Circle, r)
    } else if let Some(r) = s.strip_prefix('x')
        && (r.is_empty() || r.starts_with([' ', '\t', '|']))
    {
        (EdgeMarker::Cross, r)
    } else {
        (EdgeMarker::None, s)
    }
}

fn parse_pipe_label(s: &str) -> Result<(Option<String>, &str), DiagramError> {
    let trimmed = s.trim_start();
    let Some(inner) = trimmed.strip_prefix('|') else {
        return Ok((None, trimmed));
    };
    let bytes = inner.as_bytes();
    let mut i = 0;
    let mut in_quote = false;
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
        if bytes[i] == b'|' {
            let lbl = clean_label(&unquote(&inner[..i]))?;
            return Ok(((!lbl.is_empty()).then_some(lbl), &inner[i + 1..]));
        }
        i += 1;
    }
    Err(DiagramError::InvalidSyntax)
}

fn resolve_edges(
    graph: &mut FlowGraph,
    raw_edges: Vec<(Vec<String>, ParsedEdge, Vec<String>)>,
    limits: &RenderLimits,
) -> Result<(), DiagramError> {
    for (lhs, edge, rhs) in raw_edges {
        for from_id in &lhs {
            for to_id in &rhs {
                if graph.edges.len() >= limits.max_edges {
                    return Err(DiagramError::TooManyEdges);
                }
                // An id that names a subgraph gets a stand-in node, resolved afterwards.
                let from = graph.ensure_node(from_id, None, None, None, limits)?;
                let to = graph.ensure_node(to_id, None, None, None, limits)?;
                graph.edges.push(FlowEdge {
                    from,
                    to,
                    label: edge.label.clone(),
                    style: edge.style,
                    start_marker: edge.start,
                    end_marker: edge.end,
                    from_card: None,
                    to_card: None,
                    from_group: None,
                    to_group: None,
                });
            }
        }
    }
    Ok(())
}
