//! Parsers for Mermaid `pie` and `gantt` charts.

use std::collections::HashMap;

use super::model::{
    Deadline, DiagramError, GanttChart, GanttStatus, GanttTask, PieChart, PieSlice, RenderLimits,
    clean_label, consume_metadata_line, parse_quoted, strip_keyword,
};

pub(crate) fn parse_pie(
    header_rest: &str,
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<PieChart, DiagramError> {
    let mut chart = PieChart {
        title,
        ..Default::default()
    };
    let mut rem = header_rest.trim();
    if let Some(after) = strip_keyword(rem, "showData") {
        chart.show_data = true;
        rem = after.trim();
    }
    if let Some(after) = strip_keyword(rem, "title")
        && !after.is_empty()
    {
        chart.title = Some(clean_label(after)?);
    } else if !rem.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    let mut in_acc_descr = false;
    for raw in lines {
        deadline.check()?;
        let line = raw.trim();
        if line.is_empty() || consume_metadata_line(line, &mut chart.title, &mut in_acc_descr) {
            continue;
        }
        if let Some(after) = strip_keyword(line, "title") {
            chart.title = Some(clean_label(after)?);
            continue;
        }
        if line.eq_ignore_ascii_case("showData") {
            chart.show_data = true;
            continue;
        }
        if !line.starts_with('"') {
            return Err(DiagramError::InvalidSyntax);
        }
        let (lbl_raw, after_q) = parse_quoted(line).ok_or(DiagramError::InvalidSyntax)?;
        let val_str = after_q
            .trim()
            .strip_prefix(':')
            .ok_or(DiagramError::InvalidSyntax)?
            .trim();
        let value: f64 = val_str.parse().map_err(|_| DiagramError::InvalidSyntax)?;
        if !value.is_finite() || value < 0.0 {
            return Err(DiagramError::InvalidSyntax);
        }
        if chart.slices.len() >= limits.max_nodes {
            return Err(DiagramError::TooManyNodes);
        }
        chart.slices.push(PieSlice {
            label: clean_label(&lbl_raw)?,
            value,
        });
    }
    if in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    let total: f64 = chart.slices.iter().map(|s| s.value).sum();
    if chart.slices.is_empty() || !total.is_finite() || total <= 0.0 {
        return Err(DiagramError::Empty);
    }
    Ok(chart)
}

// ---------------------------------------------------------------------------
// Gantt chart parser
// ---------------------------------------------------------------------------

pub(crate) fn parse_gantt(
    lines: &[String],
    title: Option<String>,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<GanttChart, DiagramError> {
    let mut chart = GanttChart {
        title,
        date_format: "YYYY-MM-DD".to_owned(),
        tasks: Vec::new(),
    };
    let mut section = String::new();
    let mut in_acc_descr = false;
    let mut end_by_id: HashMap<String, f64> = HashMap::new();
    let mut last_end: Option<f64> = None;

    for raw in lines {
        deadline.check()?;
        let line = raw.trim();
        if line.is_empty() || consume_metadata_line(line, &mut chart.title, &mut in_acc_descr) {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "title") {
            chart.title = Some(clean_label(rest)?);
            continue;
        }
        if let Some(rest) = strip_keyword(line, "dateFormat") {
            chart.date_format = rest.trim().to_owned();
            continue;
        }
        if strip_keyword(line, "axisFormat").is_some()
            || strip_keyword(line, "tickInterval").is_some()
            || strip_keyword(line, "todayMarker").is_some()
            || strip_keyword(line, "weekday").is_some()
            || strip_keyword(line, "click").is_some()
        {
            continue;
        }
        // These move task ends, so ignoring them would draw wrong dates.
        if ["excludes", "includes", "inclusiveEndDates", "weekend"]
            .iter()
            .any(|kw| strip_keyword(line, kw).is_some())
        {
            return Err(DiagramError::Unsupported);
        }
        if let Some(rest) = strip_keyword(line, "section") {
            section = clean_label(rest)?;
            continue;
        }
        let (label_raw, meta_raw) = line.split_once(':').ok_or(DiagramError::InvalidSyntax)?;
        let label = clean_label(label_raw.trim())?;
        if label.is_empty() {
            return Err(DiagramError::InvalidSyntax);
        }
        if chart.tasks.len() >= limits.max_nodes {
            return Err(DiagramError::TooManyNodes);
        }
        let task = parse_gantt_task(
            label,
            &section,
            meta_raw,
            &chart.date_format,
            &end_by_id,
            last_end,
        )?;
        let finish = task.start_day + task.duration_days;
        if let Some(ref id) = task.id {
            end_by_id.insert(id.clone(), finish);
        }
        last_end = Some(finish);
        chart.tasks.push(task);
    }
    if in_acc_descr {
        return Err(DiagramError::InvalidSyntax);
    }
    if chart.tasks.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(chart)
}

fn parse_gantt_task(
    label: String,
    section: &str,
    meta_raw: &str,
    date_format: &str,
    end_by_id: &HashMap<String, f64>,
    last_end: Option<f64>,
) -> Result<GanttTask, DiagramError> {
    let mut parts: Vec<&str> = meta_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }
    let mut status = GanttStatus::Normal;
    let mut idx = 0;
    while idx < parts.len() {
        let tok = parts[idx];
        if tok.eq_ignore_ascii_case("crit") {
            status = GanttStatus::Crit;
        } else if tok.eq_ignore_ascii_case("done") {
            if status != GanttStatus::Crit {
                status = GanttStatus::Done;
            }
        } else if tok.eq_ignore_ascii_case("active") {
            if status != GanttStatus::Crit {
                status = GanttStatus::Active;
            }
        } else if tok.eq_ignore_ascii_case("milestone") {
            status = GanttStatus::Milestone;
        } else if tok.eq_ignore_ascii_case("vert") {
            return Err(DiagramError::Unsupported);
        } else {
            break;
        }
        idx += 1;
    }
    parts.drain(..idx);
    if parts.is_empty() {
        return Err(DiagramError::InvalidSyntax);
    }

    let mut id: Option<String> = None;
    let mut start: Option<f64> = None;
    let end_spec: &str;

    match parts.len() {
        // A lone value is the end; the task starts where the previous one stopped.
        1 => end_spec = parts[0],
        2 => {
            if let Some(d) = parse_start_spec(parts[0], date_format, end_by_id) {
                start = Some(d);
                end_spec = parts[1];
            } else {
                id = Some(parts[0].to_owned());
                end_spec = parts[1];
            }
        }
        _ => {
            id = Some(parts[0].to_owned());
            start = Some(
                parse_start_spec(parts[1], date_format, end_by_id)
                    .ok_or(DiagramError::InvalidSyntax)?,
            );
            end_spec = parts[2];
        }
    }

    let start_day = start.or(last_end).unwrap_or(0.0);
    let duration_days = match parse_duration_days(end_spec) {
        Some(days) => days,
        None => {
            parse_date_day(end_spec, date_format).ok_or(DiagramError::InvalidSyntax)? - start_day
        }
    };
    if !start_day.is_finite() || !duration_days.is_finite() || duration_days < 0.0 {
        return Err(DiagramError::InvalidSyntax);
    }
    Ok(GanttTask {
        id,
        label,
        section: section.to_owned(),
        status,
        start_day,
        duration_days,
    })
}

fn parse_start_spec(
    spec: &str,
    date_format: &str,
    end_by_id: &HashMap<String, f64>,
) -> Option<f64> {
    if let Some(rest) = strip_keyword(spec, "after") {
        let mut latest: Option<f64> = None;
        for dep in rest.split_whitespace() {
            let d = *end_by_id.get(dep)?;
            latest = Some(latest.map_or(d, |cur| cur.max(d)));
        }
        return latest;
    }
    parse_date_day(spec, date_format)
}

fn parse_duration_days(spec: &str) -> Option<f64> {
    let t = spec.trim();
    if t.len() < 2 {
        return None;
    }
    let (num_str, unit) = t.split_at(t.len() - 1);
    let n: f64 = num_str.trim().parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    let mult = match unit {
        "d" | "D" => 1.0,
        "w" | "W" => 7.0,
        "h" | "H" => 1.0 / 24.0,
        "m" => 1.0 / (24.0 * 60.0),
        "s" => 1.0 / (24.0 * 3600.0),
        // `M` is months and `y` years, whose length depends on the date.
        _ => return None,
    };
    Some(n * mult)
}

/// Parses a date into days since 1970-01-01, by `date_format` or as an ISO date.
///
/// A time without a date counts from day 0.
pub(crate) fn parse_date_day(spec: &str, date_format: &str) -> Option<f64> {
    const ISO: [&str; 5] = [
        "YYYY-MM-DD",
        "YYYY-MM-DD HH:mm",
        "YYYY-MM-DDTHH:mm",
        "YYYY-MM-DD HH:mm:ss",
        "YYYY-MM-DDTHH:mm:ss",
    ];
    let spec = spec.trim();
    std::iter::once(date_format.trim())
        .chain(ISO)
        .find_map(|format| parse_date_as(spec, format))
}

fn parse_date_as(spec: &str, format: &str) -> Option<f64> {
    let (mut rest, mut format) = (spec, format);
    let (mut y, mut m, mut d) = (None, 1i64, 1i64);
    let (mut hour, mut minute, mut second) = (0i64, 0i64, 0i64);
    if format.is_empty() {
        return None;
    }
    while let Some(c) = format.chars().next() {
        let run = format.chars().take_while(|&k| k == c).count();
        if !c.is_ascii_alphabetic() || c == 'T' {
            rest = rest.strip_prefix(c)?;
            format = &format[c.len_utf8()..];
            continue;
        }
        let digits = rest
            .bytes()
            .take(if run == 4 { 4 } else { 2 })
            .take_while(u8::is_ascii_digit)
            .count();
        // Doubled letters mean a padded number of exactly that length.
        if digits == 0 || (run > 1 && digits != run) {
            return None;
        }
        let n: i64 = rest[..digits].parse().ok()?;
        match (c, run) {
            ('Y', 4) => y = Some(n),
            ('Y', 2) => y = Some(2000 + n),
            ('M', 1 | 2) => m = n,
            ('D', 1 | 2) => d = n,
            ('H', 1 | 2) => hour = n,
            ('m', 1 | 2) => minute = n,
            ('s', 1 | 2) => second = n,
            _ => return None,
        }
        (rest, format) = (&rest[digits..], &format[run..]);
    }
    if !rest.is_empty() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let day = match y {
        Some(y) => {
            if !(1900..=2999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                return None;
            }
            let day = days_from_civil(y, m as u32, d as u32);
            // Reject dates such as February 31.
            if civil_from_days(day) != (y, m as u32, d as u32) {
                return None;
            }
            day as f64
        }
        None if format_has_date(m, d) => return None,
        None => 0.0,
    };
    Some(day + (hour * 3600 + minute * 60 + second) as f64 / 86_400.0)
}

const fn format_has_date(m: i64, d: i64) -> bool {
    m != 1 || d != 1
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = u64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(day: i64) -> (i64, u32, u32) {
    let z = day + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (yoe as i64 + era * 400 + i64::from(m <= 2), m, d)
}

/// How precisely axis labels name a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DayLabel {
    Time,
    DateTime,
    MonthDay,
    FullDate,
}

/// Formats a moment given in days since 1970-01-01.
pub(crate) fn format_day_label(day: f64, style: DayLabel) -> String {
    let minutes = (day * 1440.0).round() as i64;
    let (y, m, d) = civil_from_days(minutes.div_euclid(1440));
    let clock = minutes.rem_euclid(1440);
    let (hh, mm) = (clock / 60, clock % 60);
    match style {
        DayLabel::Time => format!("{hh:02}:{mm:02}"),
        DayLabel::DateTime => format!("{m:02}-{d:02} {hh:02}:{mm:02}"),
        DayLabel::MonthDay => format!("{m:02}-{d:02}"),
        DayLabel::FullDate => format!("{y:04}-{m:02}-{d:02}"),
    }
}
