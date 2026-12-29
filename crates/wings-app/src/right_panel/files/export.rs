//! Exporting a Markdown report as Markdown, Word, or PDF. The gateway writes the files into a folder
//! beside the report, so this works the same for a report on another machine.

use gpui::{
    Anchor, ClickEvent, Div, InteractiveElement, IntoElement, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use serde_json::Value;
use wings_i18n::generated::{format_plural, get, strings as s};
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_protocol::http_proxy::MAX_TEXT_SAVE_BYTES;
use wings_shell::model::{ToastItem, ToastTone};
use wings_tokens::generated::{font_size as fs, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    deferred_anchored_menu, menu_heading, menu_row, menu_row_base, menu_separator, menu_surface,
};
use wings_ui::scale::px;
use wings_ui::z_order::POPOVER;

use super::super::{Cx, Ws, is_local, state, warn};
use super::api::Entry;
use super::doc::Doc;
use super::edit_view::action;
use super::preview::{Content, Shown};
use super::{download, open_preview, reveal};
use crate::live_rest_ext::{ReportFormat, RestTarget, export_report, preflight_report_export};
use crate::workspace_actions::browser_pane::view as browser_view;

/// Starts the commands of the buttons shown with a finished export.
pub(crate) const COMMAND_PREFIX: &str = "report-export:";
const WIDTH_PX: f32 = 288.0;
/// `0.6875rem`
const NOTE_TEXT_PX: f32 = 11.0;
const FORMATS: [ReportFormat; 3] = [ReportFormat::Md, ReportFormat::Docx, ReportFormat::Pdf];

/// One format: whether the machine can write it, and why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Offer<'a> {
    available: bool,
    reason: &'a str,
}

/// What the machine said it can write.
enum Check {
    Asking,
    Failed(&'static str),
    Ready(Value),
}

/// The open menu, with the text the user was looking at when it opened.
pub(super) struct Export {
    entry: Entry,
    doc: Doc,
    position: Point<Pixels>,
    check: Check,
    chosen: Vec<ReportFormat>,
}

#[cfg(test)]
impl Export {
    pub(super) fn is_asking(&self) -> bool {
        matches!(self.check, Check::Asking)
    }
    pub(super) fn why_not(&self) -> Option<&'static str> {
        match self.check {
            Check::Failed(why) => Some(why),
            _ => None,
        }
    }
    pub(super) fn open_for_test(position: Point<Pixels>) -> Self {
        Self {
            entry: Entry {
                name: "report.md".into(),
                path: "report.md".into(),
                is_dir: false,
            },
            doc: Doc::new("# report"),
            position,
            check: Check::Asking,
            chosen: Vec::new(),
        }
    }
}

pub(super) fn is_markdown(path: &str) -> bool {
    let ext = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("md" | "markdown" | "mdx"))
}

/// The whole text of a shown report. A part of one is never exported.
fn report(shown: &Shown) -> Option<&Doc> {
    if shown.draft {
        return None;
    }
    match &shown.content {
        Content::Text { doc, truncated }
            if !truncated && shown.edit.is_none() && shown.shows_rendered() =>
        {
            let fits = doc.text().len() <= MAX_TEXT_SAVE_BYTES;
            (fits && is_markdown(&shown.entry.path)).then_some(doc)
        }
        _ => None,
    }
}

fn offer<'a>(table: &'a Value, format: ReportFormat) -> Offer<'a> {
    let row = &table[format.as_str()];
    Offer {
        available: row["available"].as_bool() == Some(true),
        reason: row["reason"].as_str().unwrap_or_default(),
    }
}

fn name(format: ReportFormat) -> &'static str {
    match format {
        ReportFormat::Md => s::PREVIEW_REPORT_EXPORT_FORMATS_MD,
        ReportFormat::Docx => s::PREVIEW_REPORT_EXPORT_FORMATS_DOCX,
        ReportFormat::Pdf => s::PREVIEW_REPORT_EXPORT_FORMATS_PDF,
    }
}

/// The words for a reason code; an unknown one is shown as it is.
fn reason(code: &str) -> String {
    let known = get(&format!("preview.reportExport.reasons.{code}"));
    known.map_or_else(|| super::api::display_text(code, 200), ToOwned::to_owned)
}

fn open(ws: &mut Ws, position: Point<Pixels>, cx: &mut Cx<'_>) {
    let profile = ws.browser_pane.tools.scope().map(|c| c.profile.clone());
    let target = RestTarget::capture(ws, profile.as_deref(), None);
    let files = &mut state(ws).files;
    let Some(shown) = files.preview.as_ref() else {
        return;
    };
    let Some(doc) = report(shown).cloned() else {
        return;
    };
    let entry = shown.entry.clone();
    let path = entry.path.clone();
    files.export = Some(Export {
        entry,
        doc,
        position,
        check: Check::Asking,
        chosen: Vec::new(),
    });
    cx.notify();
    let wanted = path.clone();
    let reply = target.ok().flatten().and_then(|t| {
        t.spawn_blocking("wings-export-check", move |t| {
            preflight_report_export(t, &wanted, None)
        })
        .ok()
    });
    cx.spawn(async move |weak, cx| {
        let answer = match reply {
            Some(reply) => reply.recv().await.ok(),
            None => None,
        };
        let _ = weak.update(cx, |ws, cx| {
            let menu = state(ws).files.export.as_mut();
            let Some(menu) = menu.filter(|m| m.entry.path == path) else {
                return;
            };
            menu.check = match answer {
                Some(Ok(v)) if v["formats"].is_object() => {
                    let table = v["formats"].clone();
                    let can = |f: &ReportFormat| offer(&table, *f).available;
                    menu.chosen = FORMATS.into_iter().filter(can).collect();
                    Check::Ready(table)
                }
                Some(Err(e)) if matches!(e.status(), Some(404 | 405)) => {
                    Check::Failed(s::PREVIEW_REPORT_EXPORT_UNSUPPORTED)
                }
                _ => Check::Failed(s::PREVIEW_REPORT_EXPORT_PREFLIGHT_FAILED),
            };
            cx.notify();
        });
    })
    .detach();
}

fn toggle(ws: &mut Ws, format: ReportFormat, cx: &mut Cx<'_>) {
    if let Some(menu) = state(ws).files.export.as_mut() {
        let on = !menu.chosen.contains(&format);
        let had = std::mem::take(&mut menu.chosen);
        let keep = |f: &ReportFormat| if *f == format { on } else { had.contains(f) };
        menu.chosen = FORMATS.into_iter().filter(keep).collect();
        cx.notify();
    }
}

/// Writes the chosen formats. The answer is told wherever the user is by then.
fn run(ws: &mut Ws, cx: &mut Cx<'_>) {
    let profile = ws.browser_pane.tools.scope().map(|c| c.profile.clone());
    let target = RestTarget::capture(ws, profile.as_deref(), None);
    let (local, machine) = (is_local(ws), ws.workspace.connection_id.clone());
    let files = &mut state(ws).files;
    let Some(menu) = files.export.take().filter(|m| !m.chosen.is_empty()) else {
        return;
    };
    cx.notify();
    let Check::Ready(offered) = menu.check else {
        return;
    };
    let (path, doc, chosen) = (menu.entry.path, menu.doc, menu.chosen);
    let formats = chosen.clone();
    let sent = target.ok().flatten().and_then(|t| {
        t.spawn_blocking("wings-export", move |t| {
            export_report(t, &path, doc.text(), &formats, None).map_err(|e| e.to_string())
        })
        .ok()
    });
    let Some(sent) = sent else {
        let title = s::PREVIEW_REPORT_EXPORT_FAILED_TITLE;
        return warn(ws, title, Some(super::super::view::OFFLINE), cx);
    };
    state(ws).exporting = true;
    cx.spawn(async move |weak, cx| {
        let answer = sent.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| {
            state(ws).exporting = false;
            match answer {
                Ok(result) => {
                    let id = format!("report-export-{}", ws.next_toast_id);
                    ws.next_toast_id += 1;
                    let toast = summary(id, &chosen, &result, &offered, &machine, local);
                    ws.shell.push_toast(toast);
                }
                Err(e) => warn(ws, s::PREVIEW_REPORT_EXPORT_FAILED_TITLE, Some(&e), cx),
            }
            cx.notify();
        });
    })
    .detach();
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Says what was written, what was not and why, and what came out damaged.
fn summary(
    id: String,
    asked: &[ReportFormat],
    result: &Value,
    offered: &Value,
    machine: &str,
    local: bool,
) -> ToastItem {
    let (mut files, mut skipped, mut damaged) = (Vec::new(), Vec::new(), Vec::new());
    for format in FORMATS {
        // The answer covers only what was asked for; the menu knows about the rest.
        let table = if result["formats"][format.as_str()].is_object() {
            &result["formats"]
        } else {
            offered
        };
        let state = offer(table, format);
        let output = &result["outputs"][format.as_str()];
        if let Some(path) = output["path"].as_str() {
            files.push(file_name(path));
            if output["verified"].as_bool() != Some(true) {
                damaged.push(name(format));
            }
        } else if asked.contains(&format) || !state.available {
            let code = [state.reason, result["error"].as_str().unwrap_or_default()];
            let code = code.into_iter().find(|c| !c.is_empty());
            let why = reason(code.unwrap_or("not_written"));
            skipped.push(format!("{} ({why})", name(format)));
        }
    }
    let path_of = |f: ReportFormat| result["outputs"][f.as_str()]["path"].as_str();
    let (pdf, copy) = (path_of(ReportFormat::Pdf), path_of(ReportFormat::Md));
    let folder = result["out_dir"].as_str().unwrap_or_default();
    // Without a file to open, the user needs to know exactly where the others are.
    let shown = if pdf.or(copy).is_some() {
        file_name(folder)
    } else {
        folder
    };
    let done = [("files", files.join(", ")), ("folder", shown.to_owned())];
    let done = done.each_ref().map(|(k, v)| (*k, v.as_str()));
    let mut lines = vec![text("preview.reportExport.doneMessage", &done)];
    if !skipped.is_empty() {
        let items = skipped.join("; ");
        lines.push(text("preview.reportExport.skipped", &[("items", &items)]));
    }
    if !damaged.is_empty() {
        let formats = damaged.join(", ");
        let args = [("formats", formats.as_str())];
        lines.push(text("preview.reportExport.unverified", &args));
    }
    let tone = if skipped.is_empty() && damaged.is_empty() {
        ToastTone::Success
    } else {
        ToastTone::Warning
    };
    let mut toast = ToastItem::new(id, s::PREVIEW_REPORT_EXPORT_DONE_TITLE, tone);
    toast.message = Some(super::api::display_text(&lines.join(" "), 1_000));
    let command = |verb: &str, path: &str| format!("{COMMAND_PREFIX}{verb}:{machine}\n{path}");
    let open = match (pdf, copy) {
        // Wings shows no PDF itself: this computer's viewer does, and from elsewhere it is fetched.
        (Some(pdf), _) if local => Some((s::PREVIEW_REPORT_EXPORT_OPEN_PDF, "view", pdf)),
        (Some(pdf), _) => Some((s::FILE_MENU_DOWNLOAD, "download", pdf)),
        (None, Some(copy)) => Some((s::PREVIEW_REPORT_EXPORT_OPEN_COPY, "open", copy)),
        (None, None) => None,
    };
    if let Some((label, verb, path)) = open {
        toast = toast.with_action(label, command(verb, path));
    }
    if local && !folder.is_empty() {
        let label = s::PREVIEW_REPORT_EXPORT_SHOW_IN_FOLDER;
        toast = toast.with_second_action(label, command("reveal", folder));
    }
    toast
}

/// Runs a button of a finished export. Its files are on the machine that made them, so nothing
/// happens while another one is in use.
pub(crate) fn run_command(ws: &mut Ws, command: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let Some((verb, rest)) = command.split_once(':') else {
        return;
    };
    let Some((machine, path)) = rest.split_once('\n') else {
        return;
    };
    if ws.workspace.connection_id != machine {
        return warn(ws, s::FILE_MENU_REVEAL_MISSING, None, cx);
    }
    let entry = Entry {
        name: file_name(path).to_owned(),
        path: path.to_owned(),
        is_dir: verb == "reveal",
    };
    match verb {
        "reveal" => reveal(ws, &entry, cx),
        "download" => download(ws, &entry, window, cx),
        "open" => {
            super::super::open(ws, super::super::Tool::Files, window, cx);
            open_preview(ws, entry, cx);
        }
        "view" if is_local(ws) && path.to_ascii_lowercase().ends_with(".pdf") => {
            cx.open_with_system(std::path::Path::new(path));
        }
        _ => {}
    }
}

/// The button in the preview's row of actions, for a report that can be exported.
pub(super) fn render_button(ws: &Ws, shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> Option<Div> {
    report(shown)?;
    let busy = ws.browser_pane.tools.exporting;
    let (weak, strong, tip) = (cx.weak_entity(), theme.text_primary(), *theme);
    let label = if busy {
        s::PREVIEW_REPORT_EXPORT_EXPORTING
    } else {
        s::PREVIEW_REPORT_EXPORT_BUTTON
    };
    let ink = theme.text_tertiary();
    let button = action("report-export", Icon::Updates, label, ink)
        .tooltip(move |_, cx| browser_view::tooltip(s::PREVIEW_REPORT_EXPORT_TIP, tip, cx))
        .when(busy, |el| el.opacity(0.5).cursor_default())
        .when(!busy, |el| {
            el.hover(move |st| st.text_color(strong))
                .on_click(move |e: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let at = e.position();
                    let _ = weak.update(cx, |ws, cx| open(ws, at, cx));
                })
        });
    Some(div().child(button))
}

fn note(words: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .px(px(8.0))
        .pb(px(6.0))
        .text_size(px(NOTE_TEXT_PX))
        .text_color(theme.text_tertiary())
        .child(words.into())
}

fn check_box(on: bool, theme: &Theme) -> Div {
    div()
        .flex_none()
        .size(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CHIP))
        .border_1()
        .border_color(if on {
            theme.brand()
        } else {
            theme.border_field()
        })
        .when(on, |el| {
            el.bg(theme.brand())
                .child(icon(Icon::Check, 10.0, theme.text_on_brand()))
        })
}

/// Adds the open menu over the panel.
pub(super) fn attach_menu(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some(menu) = ws.browser_pane.tools.files.export.as_ref() else {
        return root;
    };
    let weak_out = cx.weak_entity();
    let mut surface = menu_surface(theme)
        .debug_selector(|| "report-export-menu".to_owned())
        .w(px(WIDTH_PX))
        .on_mouse_down_out(move |_, _, cx| {
            let _ = weak_out.update(cx, |ws, cx| {
                state(ws).files.export = None;
                cx.notify();
            });
        })
        .child(menu_heading(s::PREVIEW_REPORT_EXPORT_TITLE, theme))
        .child(note(s::PREVIEW_REPORT_EXPORT_SNAPSHOT_NOTE, theme))
        .child(menu_separator(theme));
    match &menu.check {
        Check::Asking => surface = surface.child(note(s::PREVIEW_REPORT_EXPORT_CHECKING, theme)),
        Check::Failed(why) => {
            surface = surface.child(note(*why, theme).text_color(theme.text_danger()));
        }
        Check::Ready(table) => {
            for format in FORMATS {
                let state = offer(table, format);
                let id = format!("report-export-{}", format.as_str());
                let sel = id.clone();
                let weak = cx.weak_entity();
                let on = menu.chosen.contains(&format);
                let why = (!state.available).then(|| {
                    div()
                        .text_size(px(NOTE_TEXT_PX))
                        .text_color(theme.text_tertiary())
                        .child(reason(state.reason))
                });
                let label = div().flex_1().min_w_0().flex().flex_col();
                let hover = theme.floating_hover();
                let row = menu_row_base(theme)
                    .id(gpui::ElementId::Name(id.into()))
                    .debug_selector(move || sel.clone())
                    .child(label.child(name(format)).children(why))
                    .child(check_box(on, theme))
                    .when(!state.available, |el| el.opacity(theme.opacity_disabled()))
                    .when(state.available, |el| {
                        el.cursor_pointer().hover(move |st| st.bg(hover)).on_click(
                            move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = weak.update(cx, |ws, cx| toggle(ws, format, cx));
                            },
                        )
                    });
                surface = surface.child(row);
            }
            let count = menu.chosen.len();
            let label = format_plural("preview.reportExport.exportAction", count);
            let weak = cx.weak_entity();
            let icon = Some(Icon::Updates);
            let go = menu_row(
                "report-export-run",
                label.unwrap_or_default(),
                icon,
                false,
                theme,
            )
            .debug_selector(|| "report-export-run".to_owned())
            .when(count == 0, |el| {
                el.opacity(theme.opacity_disabled()).cursor_default()
            })
            .when(count > 0, |el| {
                el.on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, run);
                })
            });
            surface = surface.child(menu_separator(theme)).child(go);
        }
    }
    let surface = surface.text_size(px(fs::PORTAL_TYPE_UI_SIZE));
    let menu = deferred_anchored_menu(Anchor::TopRight, menu.position, None, surface, POPOVER);
    root.child(menu.into_any_element())
}
