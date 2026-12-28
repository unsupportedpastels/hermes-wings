//! Parser for Mermaid `sequenceDiagram` diagrams.

use super::model::{
    Activation, Deadline, DiagramError, NotePos, ParticipantKind, RenderLimits, SeqArrow, SeqEvent,
    SeqParticipant, SequenceDiagram, clean_label, consume_metadata_line, strip_ascii_ci_prefix,
    strip_keyword,
};

/// State of `autonumber`: every message counts, but only numbered stretches show it.
struct Numbering {
    on: bool,
    next: u32,
    step: u32,
}

impl Numbering {
    /// Reads `off`, a start, or a start and a step.
    fn read(&mut self, args: &str) -> Result<(), DiagramError> {
        self.on = !args.trim().eq_ignore_ascii_case("off");
        if !self.on {
            return Ok(());
        }
        let mut parts = args.split_whitespace().map(str::parse::<u32>);
        for value in [&mut self.next, &mut self.step] {
            if let Some(n) = parts.next() {
                *value = n.map_err(|_| DiagramError::Unsupported)?;
            }
        }
        if parts.next().is_some() {
            return Err(DiagramError::InvalidSyntax);
        }
        Ok(())
    }

    fn take(&mut self) -> Option<u32> {
        let n = self.next;
        self.next = n.saturating_add(self.step);
        self.on.then_some(n)
    }
}

const ARROW_TOKENS: &[(&str, SeqArrow)] = &[
    ("<<-->>", SeqArrow::DottedBi),
    ("<<->>", SeqArrow::SolidBi),
    ("-->>", SeqArrow::DottedArrow),
    ("->>", SeqArrow::SolidArrow),
    ("--x", SeqArrow::DottedCross),
    ("-x", SeqArrow::SolidCross),
    ("--)", SeqArrow::DottedAsync),
    ("-)", SeqArrow::SolidAsync),
    ("-->", SeqArrow::DottedLine),
    ("->", SeqArrow::SolidLine),
];

pub(crate) fn parse_sequence(
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<SequenceDiagram, DiagramError> {
    let mut seq = SequenceDiagram {
        title,
        ..Default::default()
    };
    let mut open = 0usize;
    let mut numbering = Numbering {
        on: false,
        next: 1,
        step: 1,
    };
    let mut in_acc_descr = false;
    let mut event_count = 0usize;

    for raw in lines {
        deadline.check()?;
        let line = raw.trim().trim_end_matches(';').trim();
        if line.is_empty() || consume_metadata_line(line, &mut seq.title, &mut in_acc_descr) {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "title")
            && !rest.is_empty()
        {
            seq.title = Some(clean_label(rest)?);
            continue;
        }
        if let Some(rest) = strip_ascii_ci_prefix(line, "title:") {
            seq.title = Some(clean_label(rest.trim())?);
            continue;
        }
        if let Some(rest) = strip_keyword(line, "autonumber") {
            numbering.read(rest)?;
            seq.autonumber |= numbering.on;
            continue;
        }
        // Lifelines that start or stop midway and participant groups are not drawn.
        if ["create", "destroy", "box"]
            .iter()
            .any(|kw| strip_keyword(line, kw).is_some())
        {
            return Err(DiagramError::Unsupported);
        }
        if strip_keyword(line, "link").is_some() || strip_keyword(line, "links").is_some() {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "participant") {
            add_participant_line(rest, ParticipantKind::Box, &mut seq, limits)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "actor") {
            add_participant_line(rest, ParticipantKind::Actor, &mut seq, limits)?;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "activate") {
            let p = ensure_participant(&mut seq, rest.trim(), limits)?;
            seq.events.push(SeqEvent::Activate(p));
            continue;
        }
        if let Some(rest) = strip_keyword(line, "deactivate") {
            let p = ensure_participant(&mut seq, rest.trim(), limits)?;
            seq.events.push(SeqEvent::Deactivate(p));
            continue;
        }
        if let Some(rest) = strip_keyword(line, "note") {
            check_event_cap(&mut event_count, limits)?;
            let ev = parse_note(rest, &mut seq, limits)?;
            seq.events.push(ev);
            continue;
        }
        if let Some((kind, label)) = parse_block_start(line)? {
            if open >= limits.max_subgraph_depth {
                return Err(DiagramError::NestingTooDeep);
            }
            check_event_cap(&mut event_count, limits)?;
            open += 1;
            seq.events.push(SeqEvent::BlockStart { kind, label });
            continue;
        }
        if let Some((kind, label)) = parse_block_divider(line)? {
            if open == 0 {
                return Err(DiagramError::InvalidSyntax);
            }
            check_event_cap(&mut event_count, limits)?;
            seq.events.push(SeqEvent::BlockDivider { kind, label });
            continue;
        }
        if line.eq_ignore_ascii_case("end") {
            open = open.checked_sub(1).ok_or(DiagramError::InvalidSyntax)?;
            seq.events.push(SeqEvent::BlockEnd);
            continue;
        }
        check_event_cap(&mut event_count, limits)?;
        let number = numbering.take();
        let ev = parse_message(line, number, &mut seq, limits)?;
        seq.events.push(ev);
    }
    if open > 0 || in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    if seq.participants.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(seq)
}

fn check_event_cap(count: &mut usize, limits: &RenderLimits) -> Result<(), DiagramError> {
    if *count >= limits.max_edges {
        return Err(DiagramError::TooManyEdges);
    }
    *count += 1;
    Ok(())
}

fn add_participant_line(
    rest: &str,
    kind: ParticipantKind,
    seq: &mut SequenceDiagram,
    limits: &RenderLimits,
) -> Result<(), DiagramError> {
    let t = rest.trim();
    if t.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    if t.contains("@{") {
        return Err(DiagramError::Unsupported);
    }
    let (id, label) = if let Some(pos) = find_as_keyword(t) {
        let id = t[..pos].trim();
        let lbl = clean_label(t[pos + 4..].trim())?;
        (id, lbl)
    } else {
        (t, clean_label(t)?)
    };
    if id.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    if let Some(existing) = seq.participants.iter_mut().find(|p| p.id == id) {
        existing.label = label;
        existing.kind = kind;
        return Ok(());
    }
    if seq.participants.len() >= limits.max_nodes {
        return Err(DiagramError::TooManyNodes);
    }
    seq.participants.push(SeqParticipant {
        id: id.to_owned(),
        label,
        kind,
    });
    Ok(())
}

fn find_as_keyword(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    (0..=bytes.len() - 4).find(|&i| {
        bytes[i].is_ascii_whitespace()
            && bytes[i + 1].eq_ignore_ascii_case(&b'a')
            && bytes[i + 2].eq_ignore_ascii_case(&b's')
            && bytes[i + 3].is_ascii_whitespace()
    })
}

fn ensure_participant(
    seq: &mut SequenceDiagram,
    raw_id: &str,
    limits: &RenderLimits,
) -> Result<usize, DiagramError> {
    let id = raw_id.trim();
    if id.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    if let Some(idx) = seq.participants.iter().position(|p| p.id == id) {
        return Ok(idx);
    }
    if seq.participants.len() >= limits.max_nodes {
        return Err(DiagramError::TooManyNodes);
    }
    let idx = seq.participants.len();
    seq.participants.push(SeqParticipant {
        id: id.to_owned(),
        label: clean_label(id)?,
        kind: ParticipantKind::Box,
    });
    Ok(idx)
}

fn parse_note(
    rest: &str,
    seq: &mut SequenceDiagram,
    limits: &RenderLimits,
) -> Result<SeqEvent, DiagramError> {
    let (head, body) = rest.split_once(':').ok_or(DiagramError::InvalidSyntax)?;
    let head = head.trim();
    let text = clean_label(body.trim())?;
    let pos = if let Some(target) = strip_keyword(head, "left of") {
        NotePos::LeftOf(ensure_participant(seq, target, limits)?)
    } else if let Some(target) = strip_keyword(head, "right of") {
        NotePos::RightOf(ensure_participant(seq, target, limits)?)
    } else if let Some(targets) = strip_keyword(head, "over") {
        if let Some((a, b)) = targets.split_once(',') {
            let pa = ensure_participant(seq, a, limits)?;
            let pb = ensure_participant(seq, b, limits)?;
            NotePos::Over(pa.min(pb), pa.max(pb))
        } else {
            let p = ensure_participant(seq, targets, limits)?;
            NotePos::Over(p, p)
        }
    } else {
        return Err(DiagramError::InvalidSyntax);
    };
    Ok(SeqEvent::Note { pos, text })
}

fn parse_block_start(line: &str) -> Result<Option<(String, String)>, DiagramError> {
    for kw in ["loop", "alt", "opt", "par", "critical", "break", "rect"] {
        if let Some(rest) = strip_keyword(line, kw) {
            let label = if kw == "rect" {
                String::new()
            } else {
                clean_label(rest)?
            };
            return Ok(Some((kw.to_owned(), label)));
        }
    }
    Ok(None)
}

fn parse_block_divider(line: &str) -> Result<Option<(String, String)>, DiagramError> {
    for kw in ["else", "and", "option"] {
        if let Some(rest) = strip_keyword(line, kw) {
            return Ok(Some((kw.to_owned(), clean_label(rest)?)));
        }
    }
    Ok(None)
}

fn parse_message(
    line: &str,
    number: Option<u32>,
    seq: &mut SequenceDiagram,
    limits: &RenderLimits,
) -> Result<SeqEvent, DiagramError> {
    let (lhs, text_raw) = line.split_once(':').ok_or(DiagramError::InvalidSyntax)?;
    let text = clean_label(text_raw.trim())?;
    let mut best: Option<(usize, usize, SeqArrow)> = None;
    for &(tok, arrow) in ARROW_TOKENS {
        if let Some(pos) = lhs.find(tok) {
            let replace = match best {
                None => true,
                Some((bp, bl, _)) => pos < bp || (pos == bp && tok.len() > bl),
            };
            if replace {
                best = Some((pos, tok.len(), arrow));
            }
        }
    }
    let (pos, len, arrow) = best.ok_or(DiagramError::InvalidSyntax)?;
    let from_raw = lhs[..pos].trim();
    let mut to_raw = lhs[pos + len..].trim();
    let activation = if let Some(stripped) = to_raw.strip_prefix('+') {
        to_raw = stripped.trim();
        Activation::Activate
    } else if let Some(stripped) = to_raw.strip_prefix('-') {
        to_raw = stripped.trim();
        Activation::Deactivate
    } else {
        Activation::None
    };
    let from = ensure_participant(seq, from_raw, limits)?;
    let to = ensure_participant(seq, to_raw, limits)?;
    Ok(SeqEvent::Message {
        from,
        to,
        arrow,
        text,
        activation,
        number,
    })
}
