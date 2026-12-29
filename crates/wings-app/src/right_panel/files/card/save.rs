//! Save only bytes from the card's owning chat. Picking a path is not permission
//! to replace a file, unless the picker has asked about it.
use super::super::{MAX_DOWNLOAD_BODY_BYTES, run_job, run_off_thread};
use super::*;
use gpui::{AnyWindowHandle, PromptButton, PromptLevel};
use std::{io::Write, path::PathBuf, time::Duration};

/// The Windows and macOS pickers ask before they return an existing name. A Linux portal may not,
/// and neither does the picker of a test.
const PICKER_ASKS: bool = cfg!(any(windows, target_os = "macos")) && !cfg!(test);

pub(in super::super) fn from_panel(ws: &mut Ws, entry: &Entry, w: &mut Window, cx: &mut Cx<'_>) {
    let Some(scope) = ws.browser_pane.tools.scope().cloned() else {
        return;
    };
    let target = Target {
        scope,
        raw: entry.path.clone(),
        source: Source::Attachment(entry.path.clone()),
        entry: entry.clone(),
    };
    start(ws, target, None, w, cx);
}

pub(super) fn download(
    ws: &mut Ws,
    target: Target,
    ui: Entity<Buttons>,
    w: &mut Window,
    cx: &mut Cx<'_>,
) {
    if ui.read(cx).saving {
        return;
    }
    panel::follow_scope(ws, cx);
    start(ws, target, Some(ui), w, cx);
}

fn start(
    ws: &mut Ws,
    target: Target,
    ui: Option<Entity<Buttons>>,
    w: &mut Window,
    cx: &mut Cx<'_>,
) {
    if target.entry.path.is_empty()
        || !api::is_valid_name(&target.entry.name)
        || !target.current(ws, cx)
    {
        return warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, None, cx);
    }
    let handle = w.window_handle();
    let path = target.entry.path.clone();
    let busy = ui.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| api::download(t, &path, MAX_DOWNLOAD_BODY_BYTES),
        move |ws, result, cx| {
            if !target.current(ws, cx) {
                return;
            }
            match result {
                Ok(bytes) => pick(target, bytes, ui, handle, cx),
                Err(e) => {
                    if let Some(ui) = ui {
                        ui.update(cx, |b, _| b.saving = false);
                    }
                    warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, Some(&e), cx);
                }
            }
        },
    );
    if !sent {
        return warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, None, cx);
    }
    if let Some(busy) = busy {
        busy.update(cx, |ui, _| ui.saving = true);
    }
    cx.notify();
}

pub(in super::super) fn write(
    dest: PathBuf,
    bytes: std::sync::Arc<Vec<u8>>,
    replace: bool,
) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .create_new(!replace)
        .truncate(replace)
        .open(dest)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

fn pick(
    target: Target,
    bytes: Vec<u8>,
    ui: Option<Entity<Buttons>>,
    handle: AnyWindowHandle,
    cx: &mut Cx<'_>,
) {
    let (dir, _) = crate::live_bridge::parse_save_prompt_target(&serde_json::Value::Null);
    let picked = cx.prompt_for_new_path(&dir, Some(&target.entry.name));
    cx.spawn(async move |weak, cx| {
        let result = async {
            let Ok(Ok(Some(dest))) = picked.await else {
                return Ok(false);
            };
            let bytes = std::sync::Arc::new(bytes);
            for replace in [PICKER_ASKS, true] {
                if !weak
                    .update(cx, |ws, cx| target.current(ws, cx))
                    .unwrap_or(false)
                {
                    return Ok(false);
                }
                if replace && !PICKER_ASKS {
                    let Ok(rx) = handle.update(cx, |_, w, cx| {
                        w.prompt(
                            PromptLevel::Warning,
                            s::PREVIEW_OVERWRITE,
                            Some(&dest.to_string_lossy()),
                            &[
                                PromptButton::cancel(s::COMMON_CANCEL),
                                PromptButton::ok(s::COMMON_REPLACE),
                            ],
                            cx,
                        )
                    }) else {
                        return Ok(false);
                    };
                    if rx.await != Ok(1)
                        || !weak
                            .update(cx, |ws, cx| target.current(ws, cx))
                            .unwrap_or(false)
                    {
                        return Ok(false);
                    }
                }
                let (path, data) = (dest.clone(), bytes.clone());
                match run_off_thread("wings-save-file", move || write(path, data, replace)).await {
                    Some(Ok(())) => return Ok(true),
                    Some(Err(e)) if !replace && e.kind() == std::io::ErrorKind::AlreadyExists => {
                        continue;
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        }
        .await;
        let _ = weak.update(cx, |ws, cx| {
            if let Some(ui) = &ui {
                ui.update(cx, |b, _| {
                    b.saving = false;
                    b.saved = result == Ok(true);
                });
            } else if result == Ok(true) {
                ws.push_toast(
                    s::FILE_MENU_DOWNLOAD_SAVED,
                    None,
                    wings_shell::model::ToastTone::Success,
                );
            }
            if result.is_err() && target.current(ws, cx) {
                warn(ws, s::FILE_MENU_DOWNLOAD_FAILED, None, cx);
            }
            cx.notify();
        });
        if result == Ok(true)
            && let Some(ui) = ui
        {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = weak.update(cx, |_, cx| {
                ui.update(cx, |b, _| b.saved = false);
                cx.notify();
            });
        }
    })
    .detach();
}
