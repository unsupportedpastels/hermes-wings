//! Send diagnostics: the consent dialog in front of the gateway's debug-bundle upload
//! (`components/send-diagnostics-dialog.tsx`, `store/send-diagnostics.ts`). Nothing is read or sent
//! before the user presses Upload.

use gpui::{
    BorrowAppContext, ClipboardItem, Context, Div, FocusHandle, InteractiveElement, KeyDownEvent,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, div, prelude::FluentBuilder,
};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::scale::px;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_actions::browser_pane;

const WIDTH_PX: f32 = 480.0;
const TOP_PX: f32 = 128.0;
const SUPPORT: [(&str, &str); 3] = [
    (
        s::SEND_DIAGNOSTICS_LINKS_GITHUB,
        "https://github.com/NousResearch/hermes-agent/issues",
    ),
    (
        s::SEND_DIAGNOSTICS_LINKS_PORTAL,
        "https://portal.nousresearch.com/help",
    ),
    (
        s::SEND_DIAGNOSTICS_LINKS_DISCORD,
        "https://discord.gg/NousResearch",
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Consent,
    Uploading,
    Done(String),
    Failed(String),
}

pub(crate) struct Dialog {
    editor: Option<gpui::EntityId>,
    context: String,
    pub(crate) phase: Phase,
    focus: FocusHandle,
}

/// The open dialog, and the one-time look at the plan after View plans.
#[derive(Default)]
pub(crate) struct ErrorReport {
    pub(crate) dialog: Option<Dialog>,
    generation: u64,
    pub(crate) plan_return: Option<Subscription>,
}

pub(crate) fn open(
    ws: &mut Ws,
    context: String,
    window: Option<&mut Window>,
    cx: &mut Context<Ws>,
) {
    if ws.chat_owner.is_some() {
        if let Some(w) = window {
            ws.window_action(w, cx, move |root, w, cx| open(root, context, Some(w), cx));
        }
        return;
    }
    let editor = ws.front_editor_id();
    let focus = cx.focus_handle();
    if let Some(window) = window {
        window.focus(&focus, cx);
    }
    let report = &mut ws.live.error_report;
    report.generation += 1;
    report.dialog = Some(Dialog {
        editor,
        context,
        phase: Phase::Consent,
        focus,
    });
    cx.notify();
}

pub(crate) fn close(ws: &mut Ws, cx: &mut Context<Ws>) {
    ws.live.error_report.generation += 1;
    ws.live.error_report.dialog = None;
    ws.pending_focus_root = true;
    cx.notify();
}

pub(crate) fn upload(ws: &mut Ws, cx: &mut Context<Ws>) {
    let report = &mut ws.live.error_report;
    let Some(dialog) = report.dialog.as_mut().filter(|d| d.phase == Phase::Consent) else {
        return;
    };
    if !cx.has_global::<Pcg>() {
        return;
    }
    let editor = dialog.editor;
    dialog.phase = Phase::Uploading;
    let (context, generation) = (dialog.context.clone(), report.generation);
    if ws.with_sheet_chat(editor, cx, |_, _| ()).is_none() {
        return close(ws, cx);
    }
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let logs = cx
            .background_executor()
            .spawn(async { recent_log_text() })
            .await;
        let reply = weak.update(cx, |ws, cx| {
            if ws.live.error_report.generation != generation {
                return None;
            }
            let mut params = json!({ "error_context": context });
            if !logs.is_empty() {
                params["extra_files"] = json!({ "desktop.log": logs });
            }
            let reply = ws.with_sheet_chat(editor, cx, |_, cx| {
                cx.update_global::<Pcg, _>(|g, _| g.0.rpc_result("diagnostics.share_nous", params))
            });
            if reply.is_none() {
                close(ws, cx);
            }
            reply
        });
        let Ok(Some(reply)) = reply else { return };
        let phase = outcome(reply.recv().await.unwrap_or_else(|e| Err(e.to_string())));
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.error_report.generation != generation {
                return;
            }
            let phase = match phase {
                Phase::Failed(e) => {
                    Phase::Failed(ws.sanitize_toast_err(&e, cx).unwrap_or_default())
                }
                other => other,
            };
            if let Some(dialog) = ws.live.error_report.dialog.as_mut() {
                dialog.phase = phase;
            }
            cx.notify();
        });
    })
    .detach();
}

/// The app's own recent log lines, already stripped of secrets by the bridge call.
fn recent_log_text() -> String {
    let logs = crate::upstream::bridge_ops::handle_get_recent_logs(&[]);
    let lines = logs["lines"].as_array().into_iter().flatten();
    lines
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The link to share, or the upload's ID when the service returned no link.
fn outcome(reply: Result<Value, String>) -> Phase {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().trim().to_owned();
    match reply {
        Ok(v) if v["ok"] == true => {
            let link = text(&v, "view_url");
            Phase::Done(if link.starts_with("https://") {
                link
            } else {
                text(&v, "upload_id")
            })
        }
        Ok(v) => Phase::Failed(text(&v, "error")),
        Err(e) => Phase::Failed(e),
    }
}

/// Mounts the dialog over `root` while it is open.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(dialog) = &ws.live.error_report.dialog else {
        return root;
    };
    let act = |label: &'static str, id: &'static str, variant, f: fn(&mut Ws, &mut Context<Ws>)| {
        button(id, label, variant, ButtonSize::Sm, theme)
            .debug_selector(|| id.to_owned())
            .on_click(cx.listener(move |ws, _, _, cx| f(ws, cx)))
    };
    let line = |text: String| {
        div()
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
            .text_color(theme.text_secondary())
            .child(SharedString::from(text))
    };
    let title = match &dialog.phase {
        Phase::Consent | Phase::Uploading => s::SEND_DIAGNOSTICS_TITLE,
        Phase::Done(_) => s::SEND_DIAGNOSTICS_DONE_TITLE,
        Phase::Failed(_) => s::SEND_DIAGNOSTICS_FAILED_TITLE,
    };
    let footer = div().flex().justify_end().gap(px(8.0));
    let ghost = ButtonVariant::Ghost;
    let card = div()
        .id("portal-diagnostics")
        .debug_selector(|| "portal-diagnostics".to_owned())
        .track_focus(&dialog.focus)
        .on_key_down(cx.listener(|ws, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                close(ws, cx);
            }
            cx.stop_propagation();
        }))
        .w_full()
        .max_w(px(WIDTH_PX))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(title),
        );
    let card = match &dialog.phase {
        Phase::Consent | Phase::Uploading => {
            let busy = dialog.phase == Phase::Uploading;
            let go = if busy {
                s::SEND_DIAGNOSTICS_UPLOADING
            } else {
                s::SEND_DIAGNOSTICS_UPLOAD
            };
            card.child(line(s::SEND_DIAGNOSTICS_PRIVACY_NOTICE.to_owned()))
                .child(
                    footer
                        .child(act(
                            s::SEND_DIAGNOSTICS_CANCEL,
                            "diagnostics-cancel",
                            ghost,
                            close,
                        ))
                        .child(
                            act(go, "diagnostics-upload", ButtonVariant::Primary, upload)
                                .when(busy, |b| b.opacity(theme.opacity_disabled())),
                        ),
                )
        }
        Phase::Failed(error) => card
            .when(!error.is_empty(), |c| c.child(line(error.clone())))
            .child(line(s::SEND_DIAGNOSTICS_FAILED_HINT.to_owned()))
            .child(footer.child(act(
                s::SEND_DIAGNOSTICS_CLOSE,
                "diagnostics-close",
                ghost,
                close,
            ))),
        Phase::Done(link) => {
            let copied = link.clone();
            let copy = button(
                "diagnostics-copy",
                s::SEND_DIAGNOSTICS_COPY_LINK,
                ghost,
                ButtonSize::Sm,
                theme,
            )
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            });
            let links = SUPPORT.map(|(label, url)| {
                button(url, label, ButtonVariant::Secondary, ButtonSize::Sm, theme).on_click(
                    cx.listener(move |ws, _, _, cx| browser_pane::open_external(ws, url, cx)),
                )
            });
            card.child(line(s::SEND_DIAGNOSTICS_DONE_DESCRIPTION.to_owned()))
                .when(!link.is_empty(), |c| {
                    c.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(line(link.clone()).flex_1().min_w_0().truncate())
                            .child(copy),
                    )
                })
                .child(line(s::SEND_DIAGNOSTICS_HANDOFF_LEAD.to_owned()))
                .child(div().flex().flex_wrap().gap(px(6.0)).children(links))
                .child(footer.child(act(
                    s::SEND_DIAGNOSTICS_CLOSE,
                    "diagnostics-close",
                    ghost,
                    close,
                )))
        }
    };
    let backdrop = div()
        .id("portal-diagnostics-backdrop")
        .absolute()
        .inset_0()
        .bg(theme.transparent())
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|ws, _, _, cx| {
                cx.stop_propagation();
                close(ws, cx);
            }),
        );
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(TOP_PX))
        .px(px(16.0))
        .child(card);
    root.child(deferred_layer(backdrop, MODAL_BACKDROP))
        .child(deferred_layer(sheet, MODAL_CONTENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_becomes_a_link_an_id_or_a_reason() {
        let done = |v: Value| outcome(Ok(v));
        assert_eq!(
            done(json!({"ok": true, "view_url": "https://x.example/1", "upload_id": "u"})),
            Phase::Done("https://x.example/1".into())
        );
        assert_eq!(
            done(json!({"ok": true, "view_url": "javascript:1", "upload_id": "u"})),
            Phase::Done("u".into())
        );
        assert_eq!(
            done(json!({"ok": false, "error": "no"})),
            Phase::Failed("no".into())
        );
        assert_eq!(outcome(Err("down".into())), Phase::Failed("down".into()));
    }
}
