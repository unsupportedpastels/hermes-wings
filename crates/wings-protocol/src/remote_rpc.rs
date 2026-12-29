//! Settings of agents on other machines: read, changed, and tried again after losing to another
//! writer. The caller brings the connection, see [`crate::remote_owner`].

use std::collections::HashMap;
use std::future::Future;

use serde_json::{Value, json};

use crate::core::bot_meta::{BotMeta, BotMetaPatch, SaveReply, configure_params, parse_bot_metas};

/// Reads again this often after losing to another writer.
const ATTEMPTS: usize = 3;
const REFUSED: &str = "The machine refused the change";

/// Reads the settings of every agent on the machine that `ask` reaches.
pub async fn read_bot_metas<F>(
    mut ask: impl FnMut(&'static str, Value) -> F,
) -> Result<HashMap<String, BotMeta>, String>
where
    F: Future<Output = Result<Value, String>>,
{
    let list = ask("profiles.list", json!({"include_sessions": true})).await?;
    Ok(parse_bot_metas(&list))
}

/// Puts `patch` on `profile` as the machine that `ask` reaches holds it, and returns the result.
pub async fn save_bot_meta<F>(
    mut ask: impl FnMut(&'static str, Value) -> F,
    profile: &str,
    patch: &BotMetaPatch,
) -> Result<BotMeta, String>
where
    F: Future<Output = Result<Value, String>>,
{
    for _ in 0..ATTEMPTS {
        let list = ask("profiles.list", json!({"include_sessions": false})).await?;
        let Some(params) = configure_params(&list, profile, patch) else {
            break;
        };
        let mut held = parse_bot_metas(&list).remove(profile).unwrap_or_default();
        let reply = ask("profiles.configure", params).await?;
        match SaveReply::read(&reply) {
            SaveReply::Conflict => {}
            SaveReply::Saved => {
                patch.apply(&mut held);
                return Ok(held);
            }
            // A gateway that cannot keep it has not kept it.
            _ => break,
        }
    }
    Err(REFUSED.to_owned())
}

/// A gateway socket for tests, here and in the app.
#[doc(hidden)]
pub mod stub {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    use super::*;

    pub type Answer = Box<dyn FnMut(&str, &Value) -> Value + Send>;

    /// Serves `answer` on a local address, to any number of sockets; each reply is the frame's
    /// `result`. Returns the address.
    pub fn serve(answer: Answer) -> String {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(answer));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                listener.set_nonblocking(true).expect("nonblocking");
                let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                while let Ok((stream, _)) = listener.accept().await {
                    let answer = std::sync::Arc::clone(&answer);
                    tokio::spawn(async move {
                        let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        let ready = json!({"jsonrpc": "2.0", "method": "event",
                        "params": {"type": "gateway.ready",
                            "payload": {"session_authority": true}}});
                        let _ = socket.send(Message::text(ready.to_string())).await;
                        while let Some(Ok(message)) = socket.next().await {
                            let Ok(text) = message.to_text() else { break };
                            let Ok(ask) = serde_json::from_str::<Value>(text) else {
                                break;
                            };
                            let method = ask["method"].as_str().unwrap_or_default();
                            // The handshake is not one of the calls under test.
                            let result = if ask["id"].is_string() {
                                json!({"capabilities_result": {}})
                            } else {
                                (answer.lock().expect("answer"))(method, &ask["params"])
                            };
                            let frame =
                                json!({"jsonrpc": "2.0", "id": ask["id"], "result": result});
                            let _ = socket.send(Message::text(frame.to_string())).await;
                        }
                    });
                }
            });
        });
        url
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use futures_util::FutureExt;

    use super::*;

    fn pin() -> BotMetaPatch {
        BotMetaPatch {
            pinned: Some(true),
            ..BotMetaPatch::default()
        }
    }

    #[test]
    fn a_change_is_put_on_what_the_machine_holds_and_repeated_after_a_conflict() {
        let mut calls = Vec::new();
        let mut revision = 0;
        let ask = |method: &'static str, params: Value| {
            calls.push((method, params));
            ready(Ok(if method == "profiles.list" {
                revision += 1;
                json!({"profiles": [{"name": "ops",
                    "last_session": {"id": "s9"},
                    "ui_meta": {"hermes-bots": {"color": "red", "groups": ["Lab"]}},
                    "ui_meta_revisions": {"hermes-bots": revision}}]})
            } else if revision == 1 {
                json!({"applied": {"ui_meta_conflicts": {"hermes-bots": 2}}})
            } else {
                json!({"applied": {"ui_meta": true}})
            }))
        };
        let saved = save_bot_meta(ask, "ops", &pin()).now_or_never().unwrap();
        let saved = saved.unwrap();
        assert!(saved.pinned && saved.groups == ["Lab"]);
        assert_eq!(calls.len(), 4);
        let last = &calls[3].1;
        assert_eq!(last["ui_meta"]["hermes-bots"]["color"], "red");
        assert_eq!(last["ui_meta_expected_revisions"]["hermes-bots"], 2);

        let ask = |_: &'static str, _: Value| {
            ready(Ok(
                json!({"profiles": [{"name": "ops", "last_session": {"id": "s9"}}]}),
            ))
        };
        let all = read_bot_metas(ask).now_or_never().unwrap().unwrap();
        assert_eq!(all["ops"].recent_chat.as_deref(), Some("s9"));
    }

    #[test]
    fn a_machine_that_cannot_keep_it_or_is_gone_is_an_error() {
        let old = |method: &'static str, _: Value| {
            ready(Ok(match method {
                "profiles.list" => json!({"profiles": [{"name": "ops"}]}),
                _ => json!({}),
            }))
        };
        let refused = |who| save_bot_meta(old, who, &pin()).now_or_never().unwrap();
        assert!(refused("ops").is_err());
        assert!(refused("nobody").is_err());
        let gone = |_: &'static str, _: Value| ready(Err("gone".to_owned()));
        assert!(read_bot_metas(gone).now_or_never().unwrap().is_err());
    }
}
