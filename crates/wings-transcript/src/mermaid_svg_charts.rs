//! SVG renderers for Mermaid `pie` and `gantt` charts.

use std::f32::consts::PI;

use super::layout::{LayoutRect, estimate_text_width};
use super::model::{Deadline, DiagramError, GanttChart, GanttStatus, PieChart};
use super::parse_charts::{DayLabel, format_day_label};
use super::xml::{DiagramPalette, Paint, TextSpec, XmlBuf, draw_title};

/// Renders a parsed `pie` chart to SVG.
pub(crate) fn render_pie_svg(
    pie: &PieChart,
    pal: &DiagramPalette,
    svg_limit: usize,
) -> Result<String, DiagramError> {
    let total: f64 = pie.slices.iter().map(|s| s.value).sum();
    let title_h = if pie.title.is_some() { 34.0 } else { 0.0 };
    let radius = 104.0f32;
    let margin = 28.0;
    let legend_gap = 36.0;
    let legend_row_h = 24.0;
    let legend_entries: Vec<String> = pie
        .slices
        .iter()
        .map(|s| {
            let pct = s.value / total * 100.0;
            if pie.show_data {
                format!(
                    "{} ({}) \u{00b7} {pct:.0}%",
                    s.label,
                    format_number(s.value)
                )
            } else {
                format!("{} \u{00b7} {pct:.0}%", s.label)
            }
        })
        .collect();
    let legend_w = legend_entries
        .iter()
        .map(|s| estimate_text_width(s, 12.0, false, false) + 26.0)
        .fold(100.0f32, f32::max);
    let legend_h = legend_entries.len() as f32 * legend_row_h;
    let body_h = (radius * 2.0).max(legend_h);
    let body_w = radius * 2.0 + legend_gap + legend_w;
    let width = body_w.max(title_width(pie.title.as_deref())) + margin * 2.0;
    let height = margin * 2.0 + title_h + body_h;
    let cx = (width - body_w) * 0.5 + radius;
    let cy = margin + title_h + body_h * 0.5;

    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(width, height, pal.bg);
    draw_title(&mut xml, width, pie.title.as_deref(), pal);

    let mut angle = -PI * 0.5;
    for (i, slice) in pie.slices.iter().enumerate() {
        let color = pal.series[i % pal.series.len()];
        let frac = (slice.value / total) as f32;
        if frac <= 0.0 {
            continue;
        }
        if frac >= 0.9999 {
            xml.circle(cx, cy, radius, Paint::fill_stroke(color, pal.bg, 1.5));
            xml.text(
                cx,
                cy,
                "100%",
                TextSpec::sans(12.5, pal.contrasting_text(color), 600, "middle"),
            );
            break;
        }
        let sweep = frac * 2.0 * PI;
        let end = angle + sweep;
        let (x1, y1) = (cx + radius * angle.cos(), cy + radius * angle.sin());
        let (x2, y2) = (cx + radius * end.cos(), cy + radius * end.sin());
        let large = u8::from(sweep > PI);
        let d = format!(
            "M{cx:.2},{cy:.2} L{x1:.2},{y1:.2} A{radius:.2},{radius:.2} 0 {large} 1 {x2:.2},{y2:.2} Z"
        );
        xml.path(&d, Paint::fill_stroke(color, pal.bg, 1.5));
        if frac >= 0.06 {
            let mid = angle + sweep * 0.5;
            xml.text(
                cx + radius * 0.64 * mid.cos(),
                cy + radius * 0.64 * mid.sin(),
                &format!("{:.0}%", frac * 100.0),
                TextSpec::sans(11.5, pal.contrasting_text(color), 600, "middle"),
            );
        }
        angle = end;
    }

    let lx = cx + radius + legend_gap;
    let ly_start = cy - legend_h * 0.5 + legend_row_h * 0.5;
    for (i, text) in legend_entries.iter().enumerate() {
        let color = pal.series[i % pal.series.len()];
        let ry = ly_start + i as f32 * legend_row_h;
        xml.rect(
            LayoutRect::new(lx, ry - 6.0, 12.0, 12.0),
            3.0,
            Paint::fill(color),
        );
        xml.text(
            lx + 18.0,
            ry,
            text,
            TextSpec::sans(12.0, pal.fg, 400, "start"),
        );
    }

    xml.close_root();
    xml.finish()
}

fn title_width(title: Option<&str>) -> f32 {
    title.map_or(0.0, |t| estimate_text_width(t, 15.0, false, true))
}

fn format_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

/// Renders a parsed `gantt` chart to SVG.
pub(crate) fn render_gantt_svg(
    gantt: &GanttChart,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut Deadline,
) -> Result<String, DiagramError> {
    let min_day = gantt
        .tasks
        .iter()
        .map(|t| t.start_day)
        .fold(f64::INFINITY, f64::min);
    let max_day = gantt
        .tasks
        .iter()
        .map(|t| t.start_day + t.duration_days)
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (max_day - min_day).max(1.0 / 288.0);
    let has_dates = min_day > 1000.0;

    let title_h = if gantt.title.is_some() { 34.0 } else { 0.0 };
    let margin = 24.0;
    let axis_h = 26.0;
    let row_h = 32.0;
    let bar_h = 20.0;
    let has_sections = gantt.tasks.iter().any(|t| !t.section.is_empty());
    let sec_col_w = if has_sections {
        gantt
            .tasks
            .iter()
            .map(|t| estimate_text_width(&t.section, 11.5, false, true) + 20.0)
            .fold(84.0f32, f32::max)
    } else {
        0.0
    };
    let chart_w = (span as f32 * 24.0).clamp(420.0, 680.0);
    // The first axis label is centered on this edge and must stay inside the canvas.
    let chart_x = (margin + sec_col_w).max(44.0);
    let chart_y = margin + title_h + axis_h;
    // Ensure trailing labels drawn outside short bars near the right edge stay inside the canvas.
    let mut right_overhang = 20.0f32;
    for task in &gantt.tasks {
        let bx = ((task.start_day - min_day) / span) as f32 * chart_w;
        let bw = ((task.duration_days / span) as f32 * chart_w).max(6.0);
        let lw = estimate_text_width(&task.label, 11.5, false, false);
        let fits_inside = task.status != GanttStatus::Milestone && lw + 14.0 <= bw;
        if !fits_inside {
            let end_x =
                bx + if task.status == GanttStatus::Milestone {
                    16.0
                } else {
                    bw + 8.0
                } + lw;
            right_overhang = right_overhang.max(end_x - chart_w + 8.0);
        }
    }
    let width = (chart_x + chart_w + right_overhang + margin)
        .max(title_width(gantt.title.as_deref()) + margin * 2.0);
    let body_h = gantt.tasks.len() as f32 * row_h;
    let height = chart_y + body_h + margin;

    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(width, height, pal.bg);
    draw_title(&mut xml, width, gantt.title.as_deref(), pal);

    let band = pal.surface.with_alpha(0.55).over(pal.bg);
    let mut row_fill = Vec::with_capacity(gantt.tasks.len());
    let mut band_idx = 0usize;
    let mut i = 0;
    while i < gantt.tasks.len() {
        let sec = &gantt.tasks[i].section;
        let start_i = i;
        while i < gantt.tasks.len() && &gantt.tasks[i].section == sec {
            i += 1;
        }
        let by = chart_y + start_i as f32 * row_h;
        let bh = (i - start_i) as f32 * row_h;
        row_fill.resize(i, if band_idx % 2 == 1 { band } else { pal.bg });
        if band_idx % 2 == 1 {
            xml.rect(
                LayoutRect::new(margin, by, width - margin * 2.0, bh),
                0.0,
                Paint::fill(band),
            );
        }
        if !sec.is_empty() {
            xml.text(
                margin + 6.0,
                by + bh * 0.5,
                sec,
                TextSpec::sans(11.5, pal.muted, 600, "start"),
            );
        }
        band_idx += 1;
    }

    let grid_paint = Paint::stroke(pal.border.with_alpha(0.5), 1.0).dashed("3,3");
    let (step, style) = axis_step(span, has_dates, gantt.tasks.iter().map(|t| t.start_day));
    let first = if step >= 1.0 {
        min_day.ceil()
    } else {
        (min_day / step - 1e-6).ceil() * step
    };
    let mut tick = 0;
    loop {
        let day = first + f64::from(tick) * step;
        if day > max_day + step * 1e-3 || tick > 12 {
            break;
        }
        tick += 1;
        let tx = chart_x + ((day - min_day) / span) as f32 * chart_w;
        xml.line((tx, chart_y), (tx, chart_y + body_h), grid_paint);
        let text = style.map_or_else(
            || format!("D{}", day.round() as i64),
            |s| format_day_label(day, s),
        );
        let spec = TextSpec::mono(10.5, pal.muted, 400, "middle");
        xml.text(tx, chart_y - 10.0, &text, spec);
    }
    xml.line(
        (chart_x, chart_y),
        (chart_x + chart_w, chart_y),
        Paint::stroke(pal.border, 1.2),
    );

    // Names drawn beside a bar cover the grid lines behind them.
    let beside = |xml: &mut XmlBuf, row: usize, x: f32, y: f32, text: &str, weight: u16| {
        let w = estimate_text_width(text, 11.5, false, false);
        xml.rect(
            LayoutRect::new(x - 3.0, y - 8.0, w + 6.0, 16.0),
            2.0,
            Paint::fill(row_fill[row]),
        );
        xml.text(x, y, text, TextSpec::sans(11.5, pal.fg, weight, "start"));
    };
    for (ti, task) in gantt.tasks.iter().enumerate() {
        deadline.check()?;
        let cy = chart_y + ti as f32 * row_h + row_h * 0.5;
        let bx = chart_x + ((task.start_day - min_day) / span) as f32 * chart_w;
        if task.status == GanttStatus::Milestone {
            let r = 8.0;
            let pts = [(bx, cy - r), (bx + r, cy), (bx, cy + r), (bx - r, cy)];
            xml.polygon(&pts, Paint::fill_stroke(pal.accent, pal.bg, 1.2));
            beside(&mut xml, ti, bx + r + 8.0, cy, &task.label, 500);
            continue;
        }
        let bw = ((task.duration_days / span) as f32 * chart_w).max(6.0);
        let fill = match task.status {
            GanttStatus::Normal => pal.accent.mix(pal.surface, 0.28),
            GanttStatus::Active => pal.accent,
            GanttStatus::Done => pal.muted.mix(pal.surface, 0.45),
            GanttStatus::Crit => pal.critical,
            GanttStatus::Milestone => pal.accent,
        };
        xml.rect(
            LayoutRect::new(bx, cy - bar_h * 0.5, bw, bar_h),
            4.0,
            Paint::fill(fill),
        );
        let lw = estimate_text_width(&task.label, 11.0, false, true);
        if lw + 12.0 <= bw {
            xml.text(
                bx + bw * 0.5,
                cy,
                &task.label,
                TextSpec::sans(11.0, pal.contrasting_text(fill), 600, "middle"),
            );
        } else {
            beside(&mut xml, ti, bx + bw + 8.0, cy, &task.label, 400);
        }
    }

    xml.close_root();
    xml.finish()
}

/// Picks a round axis step that gives at most six labels, and how to write them.
fn axis_step(
    span: f64,
    has_dates: bool,
    mut starts: impl Iterator<Item = f64>,
) -> (f64, Option<DayLabel>) {
    const STEPS: [f64; 19] = [
        1.0 / 288.0,
        1.0 / 96.0,
        1.0 / 48.0,
        1.0 / 24.0,
        1.0 / 12.0,
        0.125,
        0.25,
        0.5,
        1.0,
        2.0,
        3.0,
        7.0,
        14.0,
        28.0,
        56.0,
        91.0,
        182.0,
        365.0,
        1826.0,
    ];
    let step = STEPS
        .into_iter()
        .find(|s| span / s <= 5.0)
        .unwrap_or(span / 5.0);
    let clock = step < 1.0;
    let style = match (has_dates, clock) {
        (false, false) if starts.all(|s| s.fract() == 0.0) => None,
        (false, _) => Some(DayLabel::Time),
        (true, true) if span <= 1.0 => Some(DayLabel::Time),
        (true, true) => Some(DayLabel::DateTime),
        (true, false) if span > 180.0 => Some(DayLabel::FullDate),
        (true, false) => Some(DayLabel::MonthDay),
    };
    (step, style)
}
