//! REST sidecar refreshers and scoped `sessions.changed` delta patching shared
//! across windows via [`super::SharedSidecarGlobal`].

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Window};
use wings_protocol::core::Phase;
use wings_protocol::core::mail::{MAX_ROW_READS, SessionsDelta};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::SidebarSession;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::live_pump;
use crate::live_project::subagent_sidebar_sync as sss;
use crate::live_project_rows::sidebar_filter as sf;
use crate::live_rest::cond::{
    fetch_profile_appearances_conditional, fetch_sessions_snapshot_conditional,
};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

use super::pin_reads::SidebarRead;
use super::project_reads::{TreeRead, refresh_projects_tree_with};
use super::repair::Lost;
use super::routine;
use super::rows::{fetch_and_patch_session_rows, remove_deleted_ids};
use super::{
    SESSIONS_DIRTY_DEBOUNCE, SIDECAR_DIRTY_DEBOUNCE, SharedSidecarGlobal, SyncKey, conn_key,
    fan_out_siblings, refresh_projects_tree, rest_client, with_shared,
};

fn is_due(map: &HashMap<String, Instant>, profile: &str, now: Instant, gap: Duration) -> bool {
    map.get(profile)
        .is_none_or(|prev| now.saturating_duration_since(*prev) >= gap)
}

/// Drains due `sessions.changed`, `projects.changed`, and `cron.changed` work for
/// `profile` under shared trailing-edge coalescing. When `window_visible == false`,
/// pending flags stay queued without issuing network requests.
pub(crate) fn drain_network_dirty_at(
    ws: &mut WingsWorkspace,
    sidecars_just_fetched: bool,
    window_visible: bool,
    now: Instant,
    http_override: Option<&HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !window_visible || !ws.is_live_mode() || ws.live.last_phase != Some(Phase::Online) {
        return;
    }
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let Some(prof) = cx.try_global::<Pcg>().and_then(|g| {
        let on = g.0.home_phase() == Phase::Online;
        on.then(|| norm_profile(g.0.home_profile()).to_owned())
    }) else {
        return;
    };
    let (others_due, sessions_due, projects_due, jobs_due) = with_shared(cx, |g| {
        g.reset_for(key);
        let last = g.last_others_drain;
        (
            last.is_none_or(|t| now.saturating_duration_since(t) >= SESSIONS_DIRTY_DEBOUNCE),
            is_due(&g.last_sessions_drain, &prof, now, SESSIONS_DIRTY_DEBOUNCE),
            is_due(&g.last_projects_drain, &prof, now, SIDECAR_DIRTY_DEBOUNCE),
            is_due(&g.last_jobs_drain, &prof, now, SIDECAR_DIRTY_DEBOUNCE),
        )
    });
    let (run_delta, run_projects, run_jobs) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let delta = if sessions_due {
            c.take_sessions_delta()
        } else {
            None
        };
        if sidecars_just_fetched {
            let _ = (c.take_projects_dirty(), c.take_jobs_dirty());
            (delta, false, false)
        } else {
            let projects = projects_due && c.take_projects_dirty();
            let jobs = jobs_due && c.take_jobs_dirty();
            (delta, projects, jobs)
        }
    });
    if run_delta.is_some() || run_projects || run_jobs {
        with_shared(cx, |g| {
            if run_delta.is_some() {
                g.last_sessions_drain.insert(prof.clone(), now);
            }
            if run_projects {
                g.last_projects_drain.insert(prof.clone(), now);
            }
            if run_jobs {
                g.last_jobs_drain.insert(prof.clone(), now);
            }
        });
    }
    if others_due {
        let changes = cx.update_global::<Pcg, _>(|g, _| g.0.take_other_changes());
        if !changes.is_empty() {
            with_shared(cx, |g| g.last_others_drain = Some(now));
            super::inbox::read_changed(ws, changes, run_delta.is_some(), window, cx);
        }
    }
    super::inbox::poll_others(ws, now, window, cx);
    if let Some(delta) = run_delta {
        apply_sessions_delta_with_http(ws, &prof, delta, http_override.cloned(), window, cx);
    }
    if run_projects {
        let http = http_override.cloned().or_else(|| rest_client(ws));
        refresh_projects_tree_with(ws, http, &prof, (TreeRead::Full, true), window, cx);
    }
    if run_jobs && let Some(http) = http_override.cloned().or_else(|| rest_client(ws)) {
        refresh_routines_with_http(ws, &http, &prof, true, window, cx);
    }
}

/// Shared, coalesced conditional-GET refresh of `GET /api/sessions?limit=100`.
pub(crate) fn refresh_session_meta(
    ws: &mut WingsWorkspace,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(http) = rest_client(ws) {
        refresh_session_meta_with_http(ws, &http, profile, force, window, cx);
    }
}

pub(crate) fn refresh_session_meta_with_http(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    run_session_meta_fetch(ws, http, profile, force, ListSync::Never, window, cx);
}

/// Backstop conditional GET: skips all work on `304`; if `200` returns changed
/// rows, also refreshes `session.list` so missed push events are repaired.
pub(crate) fn refresh_session_meta_and_sync_list(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    run_session_meta_fetch(ws, http, profile, true, ListSync::OnChange, window, cx);
}

fn shown_fields(rows: &[SidebarSession]) -> HashSet<(&str, Option<&str>, bool, u64)> {
    let key = |r| {
        let r: &SidebarSession = r;
        (
            r.id.as_str(),
            r.title.as_deref(),
            r.archived,
            r.message_count,
        )
    };
    rows.iter().map(key).collect()
}

/// Whether `next` says nothing new: "active" alone just ends five minutes after a message.
fn only_active_differs(prev: Option<&Vec<SidebarSession>>, next: &[SidebarSession]) -> bool {
    prev.is_some_and(|prev| {
        prev.len() == next.len()
            && prev.iter().zip(next).all(|(a, b)| {
                let mut a = a.clone();
                a.is_active = b.is_active;
                a == *b
            })
    })
}

/// Whether `next` has the chats of `shown`. What is never kept on disk does not count when
/// `shown` is from there.
pub(crate) fn same_rows(shown: &[SidebarSession], next: &[SidebarSession], saved: bool) -> bool {
    if !saved {
        return only_active_differs(Some(&shown.to_vec()), next);
    }
    shown.len() == next.len()
        && shown.iter().zip(next).all(|(a, b)| {
            let mut a = a.clone();
            a.preview.clone_from(&b.preview);
            a.first_branch_message.clone_from(&b.first_branch_message);
            (a.is_active, a.running) = (b.is_active, b.running);
            a == *b
        })
}

pub(crate) fn rest_denied() -> bool {
    real_web_view_denied() || os_keychain_denied()
}

/// What a read of the chat rows means for the chat list itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListSync {
    Never,
    /// Loads the list when these rows changed.
    OnChange,
    /// Loads the list unless these rows are the ones it was shown with before the network went,
    /// also when that cannot be found out.
    Check,
}

fn reload_list(cx: &mut App) {
    cx.update_global::<Pcg, _>(|g, _| {
        if g.0.phase == Phase::Online {
            g.0.list(false);
        }
    });
}

/// After a reconnect: compares the chat list on screen with the server's.
pub(crate) fn check_list(
    ws: &mut WingsWorkspace,
    http_override: Option<&HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !cx.has_global::<Pcg>() || !cx.update_global::<Pcg, _>(|g, _| g.0.take_list_check()) {
        return;
    }
    let prof = norm_profile(cx.global::<Pcg>().0.profile()).to_owned();
    let Some(http) = http_override.cloned().or_else(|| rest_client(ws)) else {
        return reload_list(cx);
    };
    run_session_meta_fetch(ws, &http, &prof, true, ListSync::Check, window, cx);
    super::repair::request_live_states(ws, &prof, window, cx);
}

/// The list from disk was found to be the gateway's while the connection was made. `names` are
/// the first messages of its chats, which are not kept on disk.
pub(crate) fn confirm_early(
    ws: &mut WingsWorkspace,
    names: &[(String, String)],
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let whole = cx.update_global::<Pcg, _>(|g, _| {
        let names = names.iter().map(|(id, text)| (id.as_str(), text.as_str()));
        g.0.take_list_check().then(|| g.0.confirm_list(names))
    });
    match whole {
        None => return,
        Some(false) => reload_list(cx),
        Some(true) => {}
    }
    let prof = norm_profile(cx.global::<Pcg>().0.profile()).to_owned();
    super::repair::request_live_states(ws, &prof, window, cx);
    live_pump::sync_for_window(ws, window, cx, false);
}

fn run_session_meta_fetch(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    profile: &str,
    force: bool,
    sync_list: ListSync,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let check = sync_list == ListSync::Check;
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let prof = norm_profile(profile).to_owned();
    let sk = SyncKey::SessionMeta(prof.clone());
    let has_local = with_shared(cx, |g| g.slot_fetched(&key, &sk))
        || !ws
            .live
            .dirty_refresh
            .session_meta
            .for_profile(&prof)
            .is_empty();
    // Rows patched or pinned since the last snapshot are not what the cached reply holds, and rows
    // from disk have to be seen next to it.
    let has_local = has_local
        && !cx.global::<Pcg>().0.chats_unconfirmed()
        && with_shared(cx, |g| {
            g.can_skip_metadata(&prof)
                && !g.repair.patched_meta.contains(&prof)
                && g.pinned.get(&prof) == ws.live.cached_pinned.get(&prof)
        });
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), force)) else {
        if check {
            // The read under way is followed by one more, which then compares.
            cx.update_global::<Pcg, _>(|g, _| g.0.put_back_list_check());
        }
        return;
    };
    with_shared(cx, |g| g.repair.patched_meta.remove(&prof));
    let lost = Lost::new(&key, &sk, tok);
    let (generation, req_prof, http_c) =
        (ws.live.connection_generation, prof.clone(), http.clone());
    let mark = cx.update_global::<Pcg, _>(|g, _| g.0.row_read_mark());
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-sessions-meta".into());
    if b.spawn(move || {
        let res = fetch_sessions_snapshot_conditional(&http_c, &req_prof, has_local).map(
            |(opt, same)| {
                opt.map(|mut v| {
                    let parsed = sss::parse_sessions_snapshot(&v);
                    (parsed, v["sessions"].take(), same)
                })
            },
        );
        let _ = tx.send_blocking(res);
    })
    .is_err()
    {
        with_shared(cx, |g| {
            g.finish(&key, &sk, tok, false);
        });
        if check {
            reload_list(cx);
        }
        return;
    }
    let (origin, http_retry) = (window.window_handle(), http.clone());
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.ok().unwrap_or(Err(String::new()));
        let applied = weak.update_in(cx, |this, win, cx| {
            let (current, rerun) = with_shared(cx, |g| g.finish(&key, &sk, tok, res.is_ok()));
            // A row patched while this list was on its way may be newer than the list.
            let raced = with_shared(cx, |g| g.repair.patched_meta.contains(&prof));
            if res.is_err() {
                with_shared(cx, |g| g.repair.patched_meta.insert(prof.clone()));
                let waited = cx.update_global::<Pcg, _>(|g, _| g.0.take_list_check());
                if (check || waited) && !this.is_stale_conn(generation) {
                    reload_list(cx);
                }
            }
            let rerun = rerun || (raced && res.is_ok());
            if current && !this.is_stale_conn(generation) && matches!(res, Ok(None)) {
                // Even an unchanged full list confirms its pins over an older summary.
                with_shared(cx, |g| g.confirm_pins(&prof, tok));
            }
            if let Ok(Some(((mut pins, mut rows), raw, not_modified))) = res
                && current
                && !this.is_stale_conn(generation)
            {
                cx.update_global::<Pcg, _>(|g, _| {
                    let raw = raw.as_array().map_or(&[][..], Vec::as_slice);
                    g.0.note_session_rows(&prof, raw, mark);
                });
                with_shared(cx, |g| g.reconcile_pins(&prof, tok, &mut pins, &mut rows));
                // A cached reply only proves the list stale when a shown field differs.
                let unconfirmed = check && cx.global::<Pcg>().0.chats_unconfirmed();
                let quiet = if check {
                    let shown = this.live.dirty_refresh.session_meta.for_profile(&prof);
                    same_rows(shown, &rows, unconfirmed)
                        && this.live.cached_pinned.get(&prof) == Some(&pins)
                } else {
                    with_shared(cx, |g| {
                        only_active_differs(g.session_meta.get(&prof), &rows)
                            && g.pinned.get(&prof) == Some(&pins)
                    })
                };
                let list_stale = !(not_modified || quiet)
                    || shown_fields(this.live.dirty_refresh.session_meta.for_profile(&prof))
                        != shown_fields(&rows);
                let changed = with_shared(cx, |g| {
                    let same = g.session_meta.get(&prof) == Some(&rows)
                        && g.pinned.get(&prof) == Some(&pins);
                    if !same {
                        g.session_meta.insert(prof.clone(), rows.clone());
                        g.pinned.insert(prof.clone(), pins.clone());
                    }
                    !same
                });
                let local_same = this.live.dirty_refresh.session_meta.for_profile(&prof) == rows
                    && this.live.cached_pinned.get(&prof) == Some(&pins);
                if !local_same {
                    this.live
                        .dirty_refresh
                        .session_meta
                        .replace(&prof, rows.clone());
                    this.live.cached_pinned.insert(prof.clone(), pins.clone());
                    live_pump::sync_for_window(this, win, cx, false);
                }
                if check {
                    let names = rows
                        .iter()
                        .filter_map(|r| Some((r.id.as_str(), r.preview.as_deref()?)));
                    let whole =
                        !list_stale && cx.update_global::<Pcg, _>(|g, _| g.0.confirm_list(names));
                    if !whole {
                        reload_list(cx);
                    } else if unconfirmed {
                        live_pump::sync_for_window(this, win, cx, false);
                    }
                }
                if changed {
                    if sync_list == ListSync::OnChange && list_stale {
                        reload_list(cx);
                    }
                    fan_out_siblings(origin, &key, cx, |sib| {
                        let s_same = sib.live.dirty_refresh.session_meta.for_profile(&prof) == rows
                            && sib.live.cached_pinned.get(&prof) == Some(&pins);
                        if !s_same {
                            sib.live
                                .dirty_refresh
                                .session_meta
                                .replace(&prof, rows.clone());
                            sib.live.cached_pinned.insert(prof.clone(), pins.clone());
                            true
                        } else {
                            false
                        }
                    });
                }
            }
            if rerun && !this.is_stale_conn(generation) {
                let due = cx.update_global::<Pcg, _>(|g, _| g.0.take_list_check());
                let next = if due { ListSync::Check } else { sync_list };
                run_session_meta_fetch(this, &http_retry, &prof, true, next, win, cx);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

pub(crate) fn refresh_routines_with_http(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let prof = norm_profile(profile);
    if let Some(list) = routine::ListClient::resolve(ws, http, prof, None, cx) {
        list.refresh(ws, force, window, cx);
    }
}

pub(crate) fn refresh_appearances_with_http(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let sk = SyncKey::Appearances;
    let has_local = ws.live.fetched_appearances;
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), force)) else {
        return;
    };
    let lost = Lost::new(&key, &sk, tok);
    let (generation, http_c) = (ws.live.connection_generation, http.clone());
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-appearances".into());
    if b.spawn(move || {
        _ = tx.send_blocking(fetch_profile_appearances_conditional(&http_c, has_local))
    })
    .is_err()
    {
        with_shared(cx, |g| {
            g.finish(&key, &sk, tok, false);
        });
        return;
    }
    ws.live.appearances_in_flight = true;
    let (origin, http_retry) = (window.window_handle(), http.clone());
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.ok().unwrap_or(Err(String::new()));
        let applied = weak.update_in(cx, |this, win, cx| {
            this.live.finish_appearances(generation, true);
            let (current, rerun) = with_shared(cx, |g| g.finish(&key, &sk, tok, res.is_ok()));
            if let Ok(Some(map)) = res
                && current
                && !this.is_stale_conn(generation)
            {
                with_shared(cx, |g| {
                    g.appearances = Some(map.clone());
                });
                if this.live.cached_appearances != map || !this.live.fetched_appearances {
                    this.live.cached_appearances = map.clone();
                    this.live.fetched_appearances = true;
                    live_pump::sync_for_window(this, win, cx, false);
                }
                fan_out_siblings(origin, &key, cx, |sib| {
                    if sib.live.cached_appearances != map || !sib.live.fetched_appearances {
                        sib.live.cached_appearances = map.clone();
                        sib.live.fetched_appearances = true;
                        true
                    } else {
                        false
                    }
                });
            }
            if rerun && !this.is_stale_conn(generation) {
                refresh_appearances_with_http(this, &http_retry, true, win, cx);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

pub(crate) fn refresh_sidebar_usage_with_http(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let sk = SyncKey::SidebarUsage;
    let has_local = ws.live.dirty_refresh.fetched_cross_profile_pins;
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), force)) else {
        return;
    };
    let lost = Lost::new(&key, &sk, tok);
    // The summary endpoint always serves this window's home machine, even if a
    // remote chat triggered the read. Never let it replace that agent’s full list.
    let read = SidebarRead::start(ws, profile, tok, cx);
    let prof = read.home.clone();
    let generation = ws.live.connection_generation;
    let http_c = http.clone();
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-sidebar-usage".into());
    if b.spawn(move || {
        let _ = tx.send_blocking(
            crate::live_rest::cond::fetch_sidebar_usage_and_pinned_conditional(
                &http_c, &prof, has_local,
            ),
        );
    })
    .is_err()
    {
        with_shared(cx, |g| {
            g.finish(&key, &sk, tok, false);
        });
        return;
    }
    let (origin, p_retry, http_retry) = (window.window_handle(), profile.to_owned(), http.clone());
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.ok().unwrap_or((None, None, false));
        let applied = weak.update_in(cx, |this, win, cx| {
            let (usage, pins, ok) = res;
            let valid =
                !this.is_stale_conn(generation) && conn_key(this, cx).as_ref() == Some(&key);
            let (current, rerun) = with_shared(cx, |g| g.finish(&key, &sk, tok, valid && ok));
            if !current || !valid {
                return;
            }
            if ok && let Some(pins) = pins {
                let update = read.accept(this, usage, pins, cx);
                update.install(this);
                live_pump::sync_for_window(this, win, cx, false);
                fan_out_siblings(origin, &key, cx, |sib| {
                    update.install(sib);
                    true
                });
            }
            if rerun {
                refresh_sidebar_usage_with_http(this, &http_retry, &p_retry, true, win, cx);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

/// Applies a scoped `sessions.changed` delta via single-row fetches (zero list reads),
/// removing `deleted_ids` in place, or falling back to a full list refresh when required.
pub(crate) fn apply_sessions_delta_with_http(
    ws: &mut WingsWorkspace,
    profile: &str,
    delta: SessionsDelta,
    http_override: Option<HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let prof = norm_profile(profile).to_owned();
    if delta.full_refresh {
        trigger_full_sessions_refresh(ws, &prof, http_override.as_ref(), window, cx);
        if delta.tree_changed {
            refresh_projects_tree(ws, &prof, true, window, cx);
        }
        return;
    }
    let (to_fetch, held): (Vec<String>, Vec<String>) = {
        let c = &cx.global::<Pcg>().0;
        let ignored = cx.try_global::<SharedSidecarGlobal>();
        delta
            .session_ids
            .into_iter()
            .filter(|id| {
                // A listed chat is never filtered as a subagent child: it can be both.
                c.has_session(id)
                    || !(c.is_known_subagent_session(id)
                        || ignored.is_some_and(|g| g.matches(&key) && g.is_ignored(id)))
            })
            .partition(|id| {
                delta.tree_changed || !(c.is_active_busy_session(id) && c.has_session(id))
            })
    };
    // Classify before deletion drops the source from both the client and the window.
    if super::inbox::delta_touches_inbox(
        ws,
        &key,
        &prof,
        &to_fetch,
        &delta.deleted_ids,
        delta.tree_changed,
        cx,
    ) {
        crate::shell_links::refresh_inbox(ws, &prof, true, window, cx);
    }
    let removed_any = remove_deleted_ids(ws, &key, &prof, &delta.deleted_ids, cx);
    // The open stream shows the turn itself; other changes wait for its end or a slow re-read.
    cx.update_global::<Pcg, _>(|g, _| held.iter().for_each(|id| g.0.hold_busy_change(id)));
    if removed_any {
        sf::invalidate_archived_cache_for(&ws.live);
        live_pump::sync_for_window(ws, window, cx, false);
        let deleted = delta.deleted_ids;
        let p_c = prof.clone();
        fan_out_siblings(window.window_handle(), &key, cx, |sib| {
            for id in &deleted {
                super::rows::forget_row(&mut sib.live, &p_c, id);
            }
            true
        });
    }
    if delta.tree_changed {
        let http = http_override.clone().or_else(|| rest_client(ws));
        refresh_projects_tree_with(ws, http, &prof, (TreeRead::Membership, true), window, cx);
    }
    if to_fetch.is_empty() {
        return;
    }
    if to_fetch.len() > MAX_ROW_READS {
        trigger_full_sessions_refresh(ws, &prof, http_override.as_ref(), window, cx);
        return;
    }
    // While the initial session list for this profile is still in flight, queue one trailing
    // list refresh instead of issuing per-row reads or an overlapping short list.
    let meta_sk = SyncKey::SessionMeta(prof.clone());
    let deferred_to_initial_list = with_shared(cx, |g| {
        if !g.slot_fetched(&key, &meta_sk) && g.slot_in_flight(&key, &meta_sk) {
            let _ = g.begin(&key, meta_sk.clone(), true);
            true
        } else {
            false
        }
    });
    if deferred_to_initial_list {
        return;
    }
    let Some(http) = http_override.or_else(|| rest_client(ws)) else {
        trigger_full_sessions_refresh(ws, &prof, None, window, cx);
        return;
    };
    fetch_and_patch_session_rows(ws, &http, &prof, to_fetch, window, cx);
}

pub(super) fn trigger_full_sessions_refresh(
    ws: &mut WingsWorkspace,
    prof: &str,
    http_override: Option<&HttpProxyClient>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        if c.phase == Phase::Online {
            c.list(false);
            if !c.mail.unsupported {
                c.refresh_mail();
            }
        }
    });
    sf::invalidate_archived_cache_for(&ws.live);
    if ws.workspace.sidebar.filter.show_archived {
        ws.project_client_now(cx);
    }
    super::older::recheck_after_gap(ws, http_override.cloned(), window, cx);
    match http_override {
        Some(http) => refresh_session_meta_with_http(ws, http, prof, true, window, cx),
        None => refresh_session_meta(ws, prof, true, window, cx),
    }
}
