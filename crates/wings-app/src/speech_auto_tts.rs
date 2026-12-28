//! One-time import of `voice.auto_tts` as the initial `hermes.desktop.autoSpeakReplies` default.
//!
//! Runs directly over [`Client::agent_rpc`] (`config.get`) so `core/events.rs` stays untouched.
//! Once the local preference key is present (either previously saved or toggled in this session),
//! the server default is never queried or applied again. Disk writes are skipped whenever
//! `ws.options.state_preset.is_some()`.

use std::collections::{BTreeMap, HashSet, VecDeque};

use gpui::{App, BorrowAppContext, Global, WeakEntity};
use serde_json::{Value, json};
#[cfg(not(test))]
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

use super::{
    AUTO_SPEAK_KEY, Cx, Pcg, SpeakController, Ws, norm_profile, on_sync, shared_connection_id,
};
use crate::prefs;

const CONFIG_KEY: &str = "voice.auto_tts";
const MAX_PROBED_OWNERS: usize = 64;
type ConfigReply = async_channel::Receiver<Result<Value, String>>;
/// Shared connection identity: `(shared_connection_id, slot, slot_epoch, profile)`.
type SharedOwnerKey = (String, u64, u128, String);

#[derive(Default)]
struct AutoTtsImport {
    /// `true` once a local preference already existed, the user toggled, or an import landed.
    done: bool,
    /// `true` while a `config.get("voice.auto_tts")` request is in flight.
    in_flight: bool,
    /// Shared live owners already probed (prevents repeated RPCs across windows on error/unset
    /// values while re-probing automatically when `slot_epoch` or connection identity changes).
    probed: HashSet<SharedOwnerKey>,
    probed_order: VecDeque<SharedOwnerKey>,
    #[cfg(test)]
    prefs_path: Option<std::path::PathBuf>,
}

impl Global for AutoTtsImport {}

impl AutoTtsImport {
    fn record_probed(&mut self, key: SharedOwnerKey) {
        if self.probed.contains(&key) {
            return;
        }
        if self.probed.len() >= MAX_PROBED_OWNERS
            && let Some(oldest) = self.probed_order.pop_front()
        {
            self.probed.remove(&oldest);
        }
        self.probed_order.push_back(key.clone());
        self.probed.insert(key);
    }
}

/// Records that the user explicitly chose the local read-aloud setting.
pub(super) fn mark_chosen(cx: &mut App) {
    cx.update_default_global::<AutoTtsImport, _>(|state, _| {
        state.done = true;
        state.probed.clear();
        state.probed_order.clear();
    });
}

/// Triggers the one-time `voice.auto_tts` probe once a live connection is online.
pub(super) fn maybe_import(ws: &Ws, cx: &mut Cx<'_>) {
    if ws.options.state_preset.is_some() || real_web_view_denied() || !ws.is_live_online(cx) {
        return;
    }
    probe_if_needed(ws, cx);
}

fn load_prefs(cx: &App) -> prefs::SharedUiPrefs {
    #[cfg(test)]
    if let Some(path) = cx
        .try_global::<AutoTtsImport>()
        .and_then(|s| s.prefs_path.as_deref())
    {
        return prefs::load_shared_ui_prefs_from(path);
    }
    #[cfg(not(test))]
    let _ = cx;
    prefs::load_shared_ui_prefs()
}

fn has_saved_choice(ws: &Ws, cx: &App) -> bool {
    let mut map = load_prefs(cx);
    ws.secondary.shared_prefs.apply_to_prefs(&mut map);
    map.contains_key(AUTO_SPEAK_KEY)
}

fn owner_key(ws: &Ws, cx: &App) -> Option<SharedOwnerKey> {
    let client = &cx.try_global::<Pcg>()?.0;
    Some((
        shared_connection_id(ws, client),
        client.agent_slot(),
        client.sidebar_epoch.as_u128(),
        norm_profile(client.profile()).to_owned(),
    ))
}

fn probe_if_needed(ws: &Ws, cx: &mut Cx<'_>) {
    if ws.options.state_preset.is_some() || !ws.is_live_online(cx) {
        return;
    }
    let Some(key) = owner_key(ws, cx) else {
        return;
    };
    let skip = cx
        .try_global::<AutoTtsImport>()
        .is_some_and(|s| s.done || s.in_flight || s.probed.contains(&key));
    if skip {
        return;
    }
    if has_saved_choice(ws, cx) {
        mark_chosen(cx);
        return;
    }
    cx.update_default_global::<AutoTtsImport, _>(|s, _| {
        s.in_flight = true;
        s.record_probed(key.clone());
    });
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        let profile = g.0.profile().to_owned();
        g.0.agent_rpc(Some(&profile), "config.get", json!({ "key": CONFIG_KEY }))
    });
    let weak = cx.weak_entity();
    spawn_probe(key, rx, weak, cx);
}

fn spawn_probe(key: SharedOwnerKey, rx: ConfigReply, weak: WeakEntity<Ws>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let reply = rx.recv().await;
        cx.update(|cx| apply_reply(&key, reply, &weak, cx));
    })
    .detach();
}

fn parse_bool(raw: &Value) -> Option<bool> {
    match raw {
        Value::Bool(b) => Some(*b),
        Value::String(s) => crate::workspace::prefs_hydrate::parse_bool_str(s),
        _ => None,
    }
}

fn parse_auto_tts(val: &Value) -> Option<bool> {
    if val
        .get("key")
        .and_then(Value::as_str)
        .is_some_and(|k| k != CONFIG_KEY)
    {
        return None;
    }
    if let Some(raw) = val.get("value") {
        return parse_bool(raw);
    }
    val.get("config")
        .and_then(|c| c.pointer("/voice/auto_tts"))
        .or_else(|| val.pointer("/voice/auto_tts"))
        .and_then(parse_bool)
}

fn persist_imported(ws: &mut Ws, on: bool, cx: &App) {
    let value = Some(on.to_string());
    ws.secondary
        .shared_prefs
        .set_entry(AUTO_SPEAK_KEY.to_owned(), value.clone());
    if ws.options.state_preset.is_some() {
        return;
    }
    #[cfg(test)]
    let path = cx
        .try_global::<AutoTtsImport>()
        .and_then(|s| s.prefs_path.clone());
    #[cfg(not(test))]
    let path = {
        let _ = cx;
        (!os_keychain_denied()).then(prefs::default_path).flatten()
    };
    if let Some(path) = path {
        let updates = BTreeMap::from([(AUTO_SPEAK_KEY.to_owned(), value)]);
        let _ = prefs::schedule_shared_ui_prefs_update(&path, &updates);
    }
}

fn apply_reply(
    key: &SharedOwnerKey,
    reply: Result<Result<Value, String>, async_channel::RecvError>,
    weak: &WeakEntity<Ws>,
    cx: &mut App,
) {
    let already_done = cx.update_default_global::<AutoTtsImport, _>(|s, _| {
        s.in_flight = false;
        s.done
    });
    if already_done {
        return;
    }
    let Ok(Ok(val)) = reply else {
        return;
    };
    let Some(imported) = parse_auto_tts(&val) else {
        return;
    };
    let Some(entity) = weak.upgrade() else {
        return;
    };
    entity.update(cx, |ws, cx| {
        if ws.options.state_preset.is_some()
            || !ws.is_live_online(cx)
            || owner_key(ws, cx).as_ref() != Some(key)
        {
            return;
        }
        if has_saved_choice(ws, cx) {
            mark_chosen(cx);
            return;
        }
        mark_chosen(cx);
        persist_imported(ws, imported, cx);
        if imported {
            cx.update_default_global::<SpeakController, _>(|c, _| {
                c.enabled = Some(true);
                c.watched.clear();
                c.window_refs.clear();
            });
            ws.workspace.composer.speak_replies = true;
            cx.notify();
            on_sync(ws, cx);
        } else {
            cx.update_default_global::<SpeakController, _>(|c, _| {
                c.enabled = Some(false);
            });
            if ws.workspace.composer.speak_replies {
                ws.workspace.composer.speak_replies = false;
                cx.notify();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::live_client::direct_conn;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Event};
    use wings_protocol::core::{Client, Tab};

    type Rx = UnboundedReceiver<Command>;
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_prefs_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wings-auto-tts-{tag}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("wings-prefs.json")
    }

    fn finish_connect(client: &mut Client) {
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
    }

    fn reconnect(vcx: &mut VisualTestContext, rx: &mut Rx) {
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Disconnected("drop".into()));
                g.0.dial();
                finish_connect(&mut g.0);
            });
        });
        while rx.try_recv().is_ok() {}
    }

    fn connect_url(vcx: &mut VisualTestContext, rx: &mut Rx, url: &str) {
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.disconnect();
                g.0.connect(direct_conn(url.into(), "tok".into()));
                finish_connect(&mut g.0);
            });
        });
        while rx.try_recv().is_ok() {}
    }

    fn open(
        cx: &mut TestAppContext,
        opts: RuntimeOptions,
    ) -> (WindowHandle<Ws>, VisualTestContext, Rx) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
            finish_connect(&mut client);
            let mut tab = Tab::new(1);
            (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
            client.tabs = vec![tab];
            cx.set_global(Pcg(client));
        });
        while rx.try_recv().is_ok() {}
        let base = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
        let vcx = VisualTestContext::from_window(win.into(), cx);
        (win, vcx, rx)
    }

    fn config_get_call(rx: &mut Rx) -> Option<(u64, Value)> {
        std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
            Command::Rpc { id, method, params }
                if method == "config.get" && params["key"] == CONFIG_KEY =>
            {
                Some((id, params))
            }
            _ => None,
        })
    }

    fn set_path(vcx: &mut VisualTestContext, path: &std::path::Path) {
        vcx.update(|_, cx| {
            cx.update_default_global::<AutoTtsImport, _>(|s, _| {
                s.prefs_path = Some(path.to_path_buf())
            });
        });
    }

    #[gpui::test]
    fn imports_once_and_persists_without_speaking_stale_reply(cx: &mut TestAppContext) {
        let path = temp_prefs_path("once");
        let (win, mut vcx, mut rx) = open(cx, RuntimeOptions::default());
        set_path(&mut vcx, &path);

        // Existing settled reply before import must not be spoken.
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0]
                    .chat
                    .receive(&json!({"type": "message.complete", "payload": {"text": "Old"}}));
            });
        });
        // Real on_sync under install_test_guards() stays silent to keep unrelated tests isolated.
        win.update(&mut vcx, |ws, _, cx| maybe_import(ws, cx))
            .unwrap();
        assert!(config_get_call(&mut rx).is_none());

        // Calling probe_if_needed issues one config.get("voice.auto_tts").
        win.update(&mut vcx, |ws, _, cx| {
            probe_if_needed(ws, cx);
            probe_if_needed(ws, cx);
        })
        .unwrap();
        let (id, params) = config_get_call(&mut rx).expect("config.get");
        assert_eq!(params["key"], CONFIG_KEY);
        assert_eq!(params["profile"], "default");
        assert!(config_get_call(&mut rx).is_none());

        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({ "key": CONFIG_KEY, "value": true })),
                });
            });
        });
        vcx.run_until_parked();

        win.read_with(&vcx, |ws, cx| {
            assert!(ws.workspace.composer.speak_replies);
            assert_eq!(cx.global::<SpeakController>().enabled, Some(true));
            assert!(cx.global::<SpeakController>().active.is_none());
        })
        .unwrap();
        let saved = prefs::load_shared_ui_prefs_from(&path);
        assert_eq!(saved.get(AUTO_SPEAK_KEY).map(String::as_str), Some("true"));

        // Further probes (even after reconnect) never re-query.
        reconnect(&mut vcx, &mut rx);
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.connection_generation += 1;
            probe_if_needed(ws, cx);
        })
        .unwrap();
        assert!(config_get_call(&mut rx).is_none());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui::test]
    fn existing_local_choice_and_inflight_toggle_override_server_default(cx: &mut TestAppContext) {
        let path = temp_prefs_path("existing");
        let updates = BTreeMap::from([(AUTO_SPEAK_KEY.to_owned(), Some("false".to_owned()))]);
        prefs::update_shared_ui_prefs_to(&path, &updates).unwrap();

        let (win, mut vcx, mut rx) = open(cx, RuntimeOptions::default());
        set_path(&mut vcx, &path);
        win.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        assert!(config_get_call(&mut rx).is_none());

        // Reset in-memory state with an empty prefs file and test explicit toggle while in flight.
        let path2 = temp_prefs_path("inflight");
        vcx.update(|_, cx| {
            cx.set_global(AutoTtsImport {
                prefs_path: Some(path2.clone()),
                ..AutoTtsImport::default()
            });
            cx.update_default_global::<SpeakController, _>(|c, _| c.enabled = Some(false));
        });
        win.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        let (id, _) = config_get_call(&mut rx).expect("config.get");
        // User explicitly chooses false before reply arrives.
        vcx.update(|_, cx| mark_chosen(cx));
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({ "key": CONFIG_KEY, "value": true })),
                });
            });
        });
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, cx| {
            assert!(!ws.workspace.composer.speak_replies);
            assert_eq!(cx.global::<SpeakController>().enabled, Some(false));
        })
        .unwrap();
        assert!(!path2.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _ = std::fs::remove_dir_all(path2.parent().unwrap());
    }

    #[gpui::test]
    fn false_persists_once_and_errors_retry_only_on_reconnect(cx: &mut TestAppContext) {
        let path = temp_prefs_path("false-err");
        let (win, mut vcx, mut rx) = open(cx, RuntimeOptions::default());
        set_path(&mut vcx, &path);

        win.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        let (id, _) = config_get_call(&mut rx).expect("first probe");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Err("boom".into()),
                });
            });
        });
        vcx.run_until_parked();
        assert!(!path.exists());
        // Same shared owner (even if window-local generation drifts) does not spam retries.
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.connection_generation += 1;
            probe_if_needed(ws, cx);
        })
        .unwrap();
        assert!(config_get_call(&mut rx).is_none());

        // Reconnect rotates slot epoch, retries, and persists `false` once.
        reconnect(&mut vcx, &mut rx);
        win.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        let (id, _) = config_get_call(&mut rx).expect("retry probe");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({ "key": CONFIG_KEY, "value": false })),
                });
            });
        });
        vcx.run_until_parked();
        let saved = prefs::load_shared_ui_prefs_from(&path);
        assert_eq!(saved.get(AUTO_SPEAK_KEY).map(String::as_str), Some("false"));
        reconnect(&mut vcx, &mut rx);
        win.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        assert!(config_get_call(&mut rx).is_none());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui::test]
    fn w3_two_windows_different_generations_share_probe_for_null_and_error(
        cx: &mut TestAppContext,
    ) {
        let path = temp_prefs_path("w3-multi");
        let (w1, mut vcx, mut rx) = open(cx, RuntimeOptions::default());
        set_path(&mut vcx, &path);
        let w2 = cx.add_window(|_, cx| {
            Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        w1.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 3)
            .unwrap();
        w2.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 0)
            .unwrap();

        // Error response is cached under shared owner key; alternating windows do not ping-pong.
        w1.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        let (id, _) = config_get_call(&mut rx).expect("initial error probe");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Err("boom".into()),
                });
            });
        });
        vcx.run_until_parked();
        for _ in 0..3 {
            w2.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
                .unwrap();
            w1.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
                .unwrap();
        }
        assert!(config_get_call(&mut rx).is_none());

        // Reconnect advances slot_epoch: one retry runs; null (unset) also shares one probe entry.
        reconnect(&mut vcx, &mut rx);
        w2.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        let (id, _) = config_get_call(&mut rx).expect("post-reconnect null probe");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({ "key": CONFIG_KEY, "value": null })),
                });
            });
        });
        vcx.run_until_parked();
        for _ in 0..3 {
            w1.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
                .unwrap();
            w2.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
                .unwrap();
        }
        assert!(config_get_call(&mut rx).is_none());

        // Switching connection identity re-probes once and stays bounded.
        connect_url(&mut vcx, &mut rx, "http://127.0.0.1:10");
        w1.update(&mut vcx, |ws, _, cx| probe_if_needed(ws, cx))
            .unwrap();
        assert!(config_get_call(&mut rx).is_some());
        let mut state = AutoTtsImport::default();
        for i in 0..(MAX_PROBED_OWNERS + 10) {
            state.record_probed(("http://127.0.0.1:9".into(), 0, i as u128, "default".into()));
        }
        assert_eq!(state.probed.len(), MAX_PROBED_OWNERS);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[gpui::test]
    fn state_preset_skips_probe_and_disk_writes(cx: &mut TestAppContext) {
        let path = temp_prefs_path("preset");
        let opts = RuntimeOptions {
            state_preset: Some("empty".into()),
            ..RuntimeOptions::default()
        };
        let (win, mut vcx, mut rx) = open(cx, opts);
        set_path(&mut vcx, &path);
        win.update(&mut vcx, |ws, _, cx| {
            probe_if_needed(ws, cx);
            persist_imported(ws, true, cx);
        })
        .unwrap();
        assert!(config_get_call(&mut rx).is_none());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn parse_auto_tts_handles_expected_shapes() {
        assert_eq!(
            parse_auto_tts(&json!({"key": CONFIG_KEY, "value": true})),
            Some(true)
        );
        assert_eq!(
            parse_auto_tts(&json!({"key": CONFIG_KEY, "value": false})),
            Some(false)
        );
        assert_eq!(
            parse_auto_tts(&json!({"key": CONFIG_KEY, "value": "true"})),
            Some(true)
        );
        assert_eq!(
            parse_auto_tts(&json!({"key": CONFIG_KEY, "value": "medium"})),
            None
        );
        assert_eq!(
            parse_auto_tts(&json!({"key": CONFIG_KEY, "value": null})),
            None
        );
        assert_eq!(
            parse_auto_tts(&json!({"key": "other", "value": true})),
            None
        );
        assert_eq!(
            parse_auto_tts(&json!({"config": {"voice": {"auto_tts": true}}})),
            Some(true)
        );
    }
}
