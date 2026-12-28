//! Parsers for Mermaid `stateDiagram` / `stateDiagram-v2` and `erDiagram`.

use super::model::{
    Deadline, DiagramError, Direction, EdgeMarker, ErAttribute, ErDiagram, ErEntity, FlowEdge,
    FlowGraph, LineStyle, NodeShape, RenderLimits, Subgraph, clean_label, consume_metadata_line,
    parse_quoted, split_colon_outside_quotes, split_statements, strip_keyword, unquote,
};

pub(crate) fn parse_state(
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<FlowGraph, DiagramError> {
    let mut graph = FlowGraph {
        title,
        direction: Direction::TopDown,
        is_state: true,
        ..Default::default()
    };
    let mut sg_stack: Vec<usize> = Vec::new();
    let mut in_acc_descr = false;
    let mut note: Option<(String, Vec<String>)> = None;
    let mut notes = 0usize;
    let mut start_counter = 0usize;
    let mut end_counter = 0usize;

    for raw in lines {
        deadline.check()?;
        let line = raw.trim().trim_end_matches(';').trim();
        if line.is_empty() {
            continue;
        }
        if let Some((target, mut text)) = note.take() {
            if line.eq_ignore_ascii_case("end note") {
                add_note(
                    &target,
                    &text.join("\n"),
                    sg_stack.last(),
                    &mut graph,
                    &mut notes,
                    limits,
                )?;
            } else {
                text.push(line.to_owned());
                note = Some((target, text));
            }
            continue;
        }
        if consume_metadata_line(line, &mut graph.title, &mut in_acc_descr) {
            continue;
        }
        if line == "--" {
            // Parallel regions.
            return Err(DiagramError::Unsupported);
        }
        if strip_keyword(line, "classDef").is_some() || strip_keyword(line, "class").is_some() {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "direction") {
            let d = Direction::parse(rest.trim()).ok_or(DiagramError::InvalidSyntax)?;
            if let Some(&sg) = sg_stack.last() {
                graph.subgraphs[sg].direction = Some(d);
            } else {
                graph.direction = d;
            }
            continue;
        }
        if let Some(rest) = strip_keyword(line, "note") {
            let target = strip_keyword(rest, "right of")
                .or_else(|| strip_keyword(rest, "left of"))
                .ok_or(DiagramError::Unsupported)?;
            match target.split_once(':') {
                Some((id, text)) => {
                    add_note(
                        id.trim(),
                        text,
                        sg_stack.last(),
                        &mut graph,
                        &mut notes,
                        limits,
                    )?;
                }
                None => note = Some((target.trim().to_owned(), Vec::new())),
            }
            continue;
        }
        if line == "}" {
            sg_stack.pop().ok_or(DiagramError::InvalidSyntax)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "state") {
            parse_state_decl(rest, &mut graph, &mut sg_stack, limits)?;
            continue;
        }
        if let Some(arrow_pos) = line.find("-->") {
            if graph.edges.len() >= limits.max_edges {
                return Err(DiagramError::TooManyEdges);
            }
            let from_raw = line[..arrow_pos].trim();
            let after = line[arrow_pos + 3..].trim();
            let (to_raw, label) = match after.split_once(':') {
                Some((t, l)) => {
                    let lbl = clean_label(l.trim())?;
                    (t.trim(), (!lbl.is_empty()).then_some(lbl))
                }
                None => (after, None),
            };
            let sg = sg_stack.last().copied();
            let from =
                resolve_state_node(from_raw, true, sg, &mut graph, &mut start_counter, limits)?;
            let to = resolve_state_node(to_raw, false, sg, &mut graph, &mut end_counter, limits)?;
            graph.edges.push(FlowEdge {
                from,
                to,
                label,
                style: LineStyle::Solid,
                start_marker: EdgeMarker::None,
                end_marker: EdgeMarker::Arrow,
                from_card: None,
                to_card: None,
                from_group: None,
                to_group: None,
            });
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once(':') {
            let id = lhs.trim();
            if id.is_empty() || id.contains(' ') {
                return Err(DiagramError::InvalidSyntax);
            }
            let shape = graph.find_node(id).is_none().then_some(NodeShape::Rounded);
            let idx = graph.ensure_node(id, None, shape, sg_stack.last().copied(), limits)?;
            let detail = clean_label(rhs.trim())?;
            if !detail.is_empty() {
                graph.nodes[idx].detail_lines.push(detail);
            }
            continue;
        }
        if !line.contains(' ') {
            let shape = graph
                .find_node(line)
                .is_none()
                .then_some(NodeShape::Rounded);
            graph.ensure_node(line, None, shape, sg_stack.last().copied(), limits)?;
            continue;
        }
        return Err(DiagramError::InvalidSyntax);
    }
    if !sg_stack.is_empty() || note.is_some() || in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    graph.resolve_containers()?;
    if graph.nodes.is_empty() && graph.subgraphs.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(graph)
}

/// Adds a note as its own box, tied to its state by a dotted line.
fn add_note(
    target: &str,
    text: &str,
    sg: Option<&usize>,
    graph: &mut FlowGraph,
    count: &mut usize,
    limits: &RenderLimits,
) -> Result<(), DiagramError> {
    if target.is_empty() || target.contains(' ') {
        return Err(DiagramError::InvalidSyntax);
    }
    if graph.edges.len() >= limits.max_edges {
        return Err(DiagramError::TooManyEdges);
    }
    let sg = sg.copied();
    let shape = graph
        .find_node(target)
        .is_none()
        .then_some(NodeShape::Rounded);
    let from = graph.ensure_node(target, None, shape, sg, limits)?;
    let id = format!("__note_{count}");
    *count += 1;
    let label = clean_label(text)?;
    let to = graph.ensure_node(&id, Some(&label), Some(NodeShape::Note), sg, limits)?;
    graph.edges.push(FlowEdge {
        from,
        to,
        label: None,
        style: LineStyle::Dotted,
        start_marker: EdgeMarker::None,
        end_marker: EdgeMarker::None,
        from_card: None,
        to_card: None,
        from_group: None,
        to_group: None,
    });
    Ok(())
}

fn resolve_state_node(
    raw: &str,
    is_source: bool,
    sg: Option<usize>,
    graph: &mut FlowGraph,
    counter: &mut usize,
    limits: &RenderLimits,
) -> Result<usize, DiagramError> {
    if raw == "[*]" {
        let prefix = if is_source { "__start" } else { "__end" };
        let id = format!("{prefix}_{}_{}", sg.unwrap_or(9999), *counter);
        *counter += 1;
        let shape = if is_source {
            NodeShape::StateStart
        } else {
            NodeShape::StateEnd
        };
        return graph.ensure_node(&id, Some(""), Some(shape), sg, limits);
    }
    let id = raw.split(":::").next().unwrap_or(raw).trim();
    if id.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    let shape = graph.find_node(id).is_none().then_some(NodeShape::Rounded);
    graph.ensure_node(id, None, shape, sg, limits)
}

fn parse_state_decl(
    rest: &str,
    graph: &mut FlowGraph,
    sg_stack: &mut Vec<usize>,
    limits: &RenderLimits,
) -> Result<(), DiagramError> {
    let t = rest.trim();
    let (head, opens) = match t.strip_suffix('{') {
        Some(h) => (h.trim(), true),
        None => (t, false),
    };
    let (id, label, shape) = if head.starts_with('"') {
        let (lbl, rem) = parse_quoted(head).ok_or(DiagramError::InvalidSyntax)?;
        let id = strip_keyword(rem.trim(), "as")
            .ok_or(DiagramError::InvalidSyntax)?
            .trim();
        if id.is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        (id.to_owned(), clean_label(&lbl)?, NodeShape::Rounded)
    } else if let Some(pos) = head.find("<<")
        && let Some(end) = head[pos + 2..].find(">>")
    {
        let id = head[..pos].trim();
        let kind = head[pos + 2..pos + 2 + end].trim();
        let shape = if kind.eq_ignore_ascii_case("choice") {
            NodeShape::Diamond
        } else if kind.eq_ignore_ascii_case("fork") || kind.eq_ignore_ascii_case("join") {
            NodeShape::StateFork
        } else {
            NodeShape::Rounded
        };
        (id.to_owned(), String::new(), shape)
    } else if head.starts_with("[[") {
        return Err(DiagramError::InvalidSyntax);
    } else {
        let id = head.trim();
        if id.is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        (id.to_owned(), clean_label(id)?, NodeShape::Rounded)
    };
    if opens {
        if sg_stack.len() >= limits.max_subgraph_depth {
            return Err(DiagramError::NestingTooDeep);
        }
        let sg_idx = graph.subgraphs.len();
        graph.subgraphs.push(Subgraph {
            id,
            title: label,
            parent: sg_stack.last().copied(),
            direction: None,
            members: Vec::new(),
        });
        sg_stack.push(sg_idx);
    } else {
        graph.ensure_node(
            &id,
            Some(&label),
            Some(shape),
            sg_stack.last().copied(),
            limits,
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ER diagram parser
// ---------------------------------------------------------------------------

const ER_LEFT: &[(&str, EdgeMarker)] = &[
    ("||", EdgeMarker::ErOnlyOne),
    ("|o", EdgeMarker::ErZeroOrOne),
    ("o|", EdgeMarker::ErZeroOrOne),
    ("}|", EdgeMarker::ErOneOrMore),
    ("|{", EdgeMarker::ErOneOrMore),
    ("}o", EdgeMarker::ErZeroOrMore),
    ("o{", EdgeMarker::ErZeroOrMore),
];

const ER_RIGHT: &[(&str, EdgeMarker)] = &[
    ("||", EdgeMarker::ErOnlyOne),
    ("o|", EdgeMarker::ErZeroOrOne),
    ("|o", EdgeMarker::ErZeroOrOne),
    ("|{", EdgeMarker::ErOneOrMore),
    ("}|", EdgeMarker::ErOneOrMore),
    ("o{", EdgeMarker::ErZeroOrMore),
    ("}o", EdgeMarker::ErZeroOrMore),
];

pub(crate) fn parse_er(
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<ErDiagram, DiagramError> {
    let mut er = ErDiagram {
        title,
        ..Default::default()
    };
    let mut active: Option<usize> = None;
    let mut in_acc_descr = false;

    for raw in lines {
        deadline.check()?;
        let line = raw.trim().trim_end_matches(';').trim();
        if line.is_empty() || consume_metadata_line(line, &mut er.title, &mut in_acc_descr) {
            continue;
        }
        if let Some(eidx) = active {
            if line == "}" {
                active = None;
                continue;
            }
            if er.entities[eidx].attributes.len() >= 64 {
                return Err(DiagramError::TooManyNodes);
            }
            er.entities[eidx].attributes.push(parse_er_attr(line)?);
            continue;
        }
        if let Some(rest) = strip_keyword(line, "direction") {
            er.direction = Direction::parse(rest.trim()).ok_or(DiagramError::InvalidSyntax)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "title")
            && !rest.is_empty()
        {
            er.title = Some(clean_label(rest)?);
            continue;
        }
        if let Some(brace) = line.find('{')
            && !is_er_rel_brace(line, brace)
        {
            let head = line[..brace].trim();
            let after = line[brace + 1..].trim();
            let (id, label) = parse_er_entity_name(head)?;
            let eidx = ensure_entity(&mut er, &id, label, limits)?;
            if let Some(inner) = after.strip_suffix('}') {
                for part in split_statements(inner.trim()) {
                    if er.entities[eidx].attributes.len() >= 64 {
                        return Err(DiagramError::TooManyNodes);
                    }
                    er.entities[eidx].attributes.push(parse_er_attr(part)?);
                }
                continue;
            }
            if !after.is_empty() {
                return Err(DiagramError::InvalidSyntax);
            }
            active = Some(eidx);
            continue;
        }
        if let Some(edge) = try_parse_er_relation(line, &mut er, limits)? {
            if er.edges.len() >= limits.max_edges {
                return Err(DiagramError::TooManyEdges);
            }
            er.edges.push(edge);
            continue;
        }
        let (id, label) = parse_er_entity_name(line)?;
        if id.contains(' ') && !line.starts_with('"') {
            return Err(DiagramError::InvalidSyntax);
        }
        ensure_entity(&mut er, &id, label, limits)?;
    }
    if active.is_some() || in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    if er.entities.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(er)
}

fn is_er_rel_brace(line: &str, brace: usize) -> bool {
    let before = &line.as_bytes()[..brace];
    let after = &line.as_bytes()[brace + 1..];
    (before.last().is_some_and(|&b| matches!(b, b'|' | b'o')))
        || after.starts_with(b"--")
        || after.starts_with(b"..")
}

/// Splits an entity reference into its id and, when it has one, its `[alias]`.
fn parse_er_entity_name(raw: &str) -> Result<(String, Option<String>), DiagramError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    if t.starts_with('"') {
        let (name, rem) = parse_quoted(t).ok_or(DiagramError::InvalidSyntax)?;
        if !rem.trim().is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        return Ok((clean_label(&name)?, None));
    }
    if let Some(open) = t.find('[')
        && t.ends_with(']')
    {
        let id = t[..open].trim();
        let lbl = clean_label(&t[open + 1..t.len() - 1])?;
        return Ok((id.to_owned(), Some(lbl)));
    }
    Ok((clean_label(t)?, None))
}

fn ensure_entity(
    er: &mut ErDiagram,
    id: &str,
    label: Option<String>,
    limits: &RenderLimits,
) -> Result<usize, DiagramError> {
    if let Some(idx) = er.entities.iter().position(|e| e.id == id) {
        if let Some(lbl) = label {
            er.entities[idx].label = lbl;
        }
        return Ok(idx);
    }
    if er.entities.len() >= limits.max_nodes {
        return Err(DiagramError::TooManyNodes);
    }
    let idx = er.entities.len();
    er.entities.push(ErEntity {
        id: id.to_owned(),
        label: label.unwrap_or_else(|| id.to_owned()),
        attributes: Vec::new(),
    });
    Ok(idx)
}

fn parse_er_attr(line: &str) -> Result<ErAttribute, DiagramError> {
    let (main, comment) = if let Some(q) = line.find('"') {
        let (c, rem) = parse_quoted(&line[q..]).ok_or(DiagramError::InvalidSyntax)?;
        if !rem.trim().is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        (line[..q].trim(), Some(clean_label(&c)?))
    } else {
        (line.trim(), None)
    };
    let parts: Vec<&str> = main.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(DiagramError::InvalidSyntax);
    }
    let kind = parts[0].to_owned();
    let name = parts[1].to_owned();
    let key = (parts.len() >= 3).then(|| parts[2..].join(" ").replace(" ,", ","));
    Ok(ErAttribute {
        kind,
        name,
        key,
        comment,
    })
}

fn try_parse_er_relation(
    line: &str,
    er: &mut ErDiagram,
    limits: &RenderLimits,
) -> Result<Option<FlowEdge>, DiagramError> {
    let (rel_part, label) = match split_colon_outside_quotes(line) {
        Some((a, b)) => {
            let lbl = clean_label(&unquote(b.trim()))?;
            (a.trim(), (!lbl.is_empty()).then_some(lbl))
        }
        None => (line.trim(), None),
    };
    let bytes = rel_part.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i + 6 <= bytes.len() {
        if bytes[i] == b'"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if !in_quote {
            let slice = &rel_part[i..];
            for &(l_tok, l_mark) in ER_LEFT {
                if let Some(after_l) = slice.strip_prefix(l_tok) {
                    let (style, after_mid) = if let Some(r) = after_l.strip_prefix("--") {
                        (LineStyle::Solid, r)
                    } else if let Some(r) = after_l.strip_prefix("..") {
                        (LineStyle::Dotted, r)
                    } else {
                        continue;
                    };
                    for &(r_tok, r_mark) in ER_RIGHT {
                        if let Some(rhs) = after_mid.strip_prefix(r_tok) {
                            let lhs = rel_part[..i].trim();
                            let rhs = rhs.trim();
                            if lhs.is_empty() || rhs.is_empty() {
                                return Err(DiagramError::InvalidSyntax);
                            }
                            let (lid, llbl) = parse_er_entity_name(lhs)?;
                            let (rid, rlbl) = parse_er_entity_name(rhs)?;
                            let from = ensure_entity(er, &lid, llbl, limits)?;
                            let to = ensure_entity(er, &rid, rlbl, limits)?;
                            return Ok(Some(FlowEdge {
                                from,
                                to,
                                label,
                                style,
                                start_marker: l_mark,
                                end_marker: r_mark,
                                from_card: None,
                                to_card: None,
                                from_group: None,
                                to_group: None,
                            }));
                        }
                    }
                }
            }
        }
        i += 1;
    }
    Ok(None)
}
