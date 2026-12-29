//! Reads for the prompt ruler. No job here owns the socket transcript, its
//! read cursor, its cache, or its pending request. Dropping a read aborts it.
use super::{Client, Connection, Kind, Row, Tab, Value, http, page};
use crate::core::reactions::{ReactionRow, ReactionScope, ReactionStore, ReactionTarget};
use std::sync::atomic::{AtomicU64, Ordering};

/// New even when a history is replaced wholesale under the same view ID.
pub(super) struct Lifetime(u64);
impl Default for Lifetime {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// One serving socket and one incarnation of its stored transcript.
#[derive(Clone, PartialEq, Eq)]
pub struct Scope {
    pub view: u64,
    pub binding: u64,
    pub session: String,
    runtime: String,
    profile: String,
    url: String,
    slot: u64,
    epoch: u128,
    lifetime: u64,
}

impl std::fmt::Debug for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Timeline")
            .field(&self.view)
            .field(&self.binding)
            .field(&self.lifetime)
            .finish()
    }
}

impl Scope {
    /// Builds a lineage scope bound to one live canonical group-chat room incarnation.
    pub fn for_room(
        connection_id: &str,
        profile: &str,
        room_id: &str,
        room_gen: u64,
        epoch: u64,
    ) -> Self {
        Self {
            view: room_gen,
            binding: 0,
            session: room_id.to_owned(),
            runtime: "room".to_owned(),
            profile: profile.to_owned(),
            url: connection_id.to_owned(),
            slot: 0,
            epoch: u128::from(epoch),
            lifetime: room_gen,
        }
    }
}

impl Client {
    pub fn timeline_scope(&self, view: u64) -> Option<Scope> {
        let tab = self.tabs.get(self.index_of(view)?)?;
        let (one_use, epoch) = if tab.slot == self.slot {
            (self.one_use, self.sidebar_epoch)
        } else {
            let parked = self.parked.get(&tab.slot)?;
            (parked.one_use, parked.sidebar_epoch)
        };
        if one_use
            || tab.retry
            || tab.chat.stored.is_empty()
            || self.opening_tab(view)
            || tab.history.is_unconfirmed()
            || tab.history.historical
            || self.phase_for(tab) != super::Phase::Online
        {
            return None;
        }
        Some(Scope {
            view,
            binding: tab.binding,
            session: tab.chat.stored.clone(),
            runtime: tab.chat.id.clone(),
            profile: tab.profile.clone(),
            url: self.gateway_url_for(tab)?.to_owned(),
            slot: tab.slot,
            epoch: epoch.as_u128(),
            lifetime: tab.history.timeline_lifetime.0,
        })
    }

    /// Resolve the tab's own REST account only on dispatch, including parked agents.
    pub fn timeline_reader(&self, scope: &Scope) -> Option<Reader> {
        if self.timeline_scope(scope.view).as_ref() != Some(scope) {
            return None;
        }
        let mut account = self.rest_account_for_view(Some(scope.view))?;
        account.profile = crate::remote_owner::wire_profile(&scope.profile).to_owned();
        Some(Reader {
            account,
            session: scope.session.clone(),
            reaction_epoch: super::current_reaction_epoch(),
        })
    }
}

pub struct Reader {
    reaction_epoch: u64,
    account: Connection,
    session: String,
}

/// The answer to [`Read::Around`] for a row that is no longer shown.
pub const NOT_FOUND: &str = http::NOT_FOUND;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Index(Option<u64>),
    Around(u64),
    Newer { offset: usize, boundary: u64 },
    Detail(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub row: u64,
    /// When the prompt was sent. A compaction stores a prompt again under a new row, but keeps this.
    pub sent: Option<f64>,
    pub preview: String,
}

impl Mark {
    /// Whether both name the same prompt, whatever row it is stored under. The text alone does
    /// not tell: it is cut, and people write "continue" many times.
    pub fn same_prompt(&self, other: &Self) -> bool {
        self.sent.is_some() && self.sent == other.sent && self.preview == other.preview
    }
}

pub struct Window {
    pub rows: Vec<Row>,
    pub offset: usize,
    pub end: usize,
    pub boundary: u64,
    pub older: bool,
    pub newer: bool,
    reaction_epoch: u64,
    reactions: Vec<Value>,
}

impl Window {
    /// Bind once, after the read is accepted. Reuse the tab's pure reaction
    /// projection on this page, not on a copy of the (possibly long) live tail.
    pub fn bind_reactions(
        &mut self,
        client: &mut Client,
        owner: &Scope,
    ) -> Option<(ReactionScope, Vec<ReactionRow>)> {
        if client.timeline_scope(owner.view).as_ref() != Some(owner) {
            return None;
        }
        let index = client.index_of(owner.view)?;
        let mut result = None;
        client.with_tab(index, |c| {
            // Exclusive and synchronous: only the read-only projection sees
            // these rows. Restore the original buffer before publishing events.
            std::mem::swap(&mut c.tabs[index].chat.rows, &mut self.rows);
            result = c.reaction_rows(owner.view);
            std::mem::swap(&mut c.tabs[index].chat.rows, &mut self.rows);
        });
        let (scope, mut rows) = result?;
        // A detached row must never target the newest message of its role.
        let store = ReactionStore::default();
        rows.retain(|r| matches!(store.target(&scope, r), Some(ReactionTarget::Row(_))));
        client.publish_reactions(
            index,
            std::mem::take(&mut self.reactions),
            self.reaction_epoch,
        );
        Some((scope, rows))
    }
}

pub enum Reply {
    Index(Vec<Mark>, Option<u64>),
    Window(Window),
    Detail(Box<Row>),
}

impl Reader {
    /// Detail reads take the exact preview row so output normalization is also off-thread.
    pub async fn read(self, request: Read, preview: Option<Row>) -> Result<Reply, &'static str> {
        let task = http::runtime()?.spawn(async move {
            let bytes = self.fetch(request).await?;
            self.decode(request, preview, &bytes)
        });
        struct Cancel(tokio::task::AbortHandle);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _cancel = Cancel(task.abort_handle());
        task.await.map_err(|_| http::INVALID)?
    }

    async fn fetch(&self, read: Read) -> Result<Vec<u8>, &'static str> {
        let a = &self.account;
        let mut url = http::endpoint(a, &self.session)?;
        match read {
            Read::Index(after) => {
                url.path_segments_mut().unwrap().pop().push("timeline");
                url.query_pairs_mut()
                    .append_pair("profile", &a.profile)
                    .append_pair("limit", "500");
                if let Some(row) = after {
                    url.query_pairs_mut()
                        .append_pair("after_row_id", &row.to_string());
                }
            }
            Read::Detail(row) => {
                url.path_segments_mut().unwrap().push(&row.to_string());
                url.query_pairs_mut()
                    .append_pair("profile", &a.profile)
                    .append_pair("inline_images", "false");
            }
            Read::Around(_) | Read::Newer { .. } => {
                if let Read::Around(row) = read {
                    url.path_segments_mut().unwrap().push("around");
                    url.query_pairs_mut()
                        .append_pair("row_id", &row.to_string());
                } else if let Read::Newer { offset, .. } = read {
                    url.query_pairs_mut()
                        .append_pair("order", "oldest")
                        .append_pair("offset", &offset.to_string())
                        .append_pair("include_compacted", "true");
                }
                url.query_pairs_mut()
                    .append_pair("profile", &a.profile)
                    .append_pair("inline_images", "false")
                    .append_pair("tool_preview_chars", "2048")
                    .append_pair("limit", &super::older::PAGE.to_string());
            }
        }
        let budget = if matches!(read, Read::Detail(_)) {
            4 * http::LIMIT
        } else {
            http::LIMIT
        };
        let deadline = std::time::Instant::now() + http::READ_DEADLINE;
        let mut auth = http::AuthState::default();
        let body = match http::get_async(a, url.clone(), budget, None, deadline, &mut auth).await {
            Err(http::LARGE)
                if !matches!(read, Read::Index(_)) && budget < http::ESCALATED_LIMIT =>
            {
                http::get_async(a, url, http::ESCALATED_LIMIT, None, deadline, &mut auth).await?
            }
            other => other?,
        };
        Ok(body.bytes)
    }

    fn decode(
        &self,
        request: Read,
        preview: Option<Row>,
        bytes: &[u8],
    ) -> Result<Reply, &'static str> {
        let invalid = http::INVALID;
        let v: Value = serde_json::from_slice(bytes).map_err(|_| invalid)?;
        if v["session_id"] != self.session
            || !v["profile"]
                .as_str()
                .is_some_and(|p| p.eq_ignore_ascii_case(&self.account.profile))
        {
            return Err(invalid);
        }
        let p = &v["pagination"];
        let kind = match request {
            Read::Index(after) => {
                let entries = v["entries"]
                    .as_array()
                    .filter(|e| e.len() <= 500)
                    .ok_or(invalid)?;
                let mut marks = Vec::with_capacity(entries.len());
                for entry in entries {
                    let row = entry["row_id"].as_u64().filter(|r| *r > 0).ok_or(invalid)?;
                    let preview = entry["preview"]
                        .as_str()
                        .ok_or(invalid)?
                        .chars()
                        .take(120)
                        .collect();
                    let sent = entry["timestamp"].as_f64().filter(|t| *t > 0.0);
                    marks.push(Mark { row, sent, preview });
                }
                let next = if p["has_more"].as_bool().ok_or(invalid)? {
                    Some(
                        p["next_cursor"]
                            .as_u64()
                            .filter(|c| *c > 0 && after != Some(*c) && !marks.is_empty())
                            .ok_or(invalid)?,
                    )
                } else {
                    None
                };
                return Ok(Reply::Index(marks, next));
            }
            Read::Around(row) => Kind::Around(row),
            Read::Newer { offset, boundary } => Kind::Newer {
                offset,
                boundary_row_id: Some(boundary),
            },
            Read::Detail(id) => Kind::Detail(id),
        };
        let mut page = page::parse(
            &self.account,
            &self.session,
            &[],
            &kind,
            super::older::PAGE,
            vec![],
            bytes,
        )?;
        if let Read::Detail(_) = request {
            let mut detached = Tab::default();
            detached.chat.rows.push(preview.ok_or(invalid)?);
            detached.apply_page(&kind, page)?;
            return Ok(Reply::Detail(Box::new(
                detached.chat.rows.pop().ok_or(invalid)?,
            )));
        }
        let raw = v["messages"].as_array().ok_or(invalid)?;
        let first = raw
            .first()
            .and_then(|m| m["row_id"].as_u64().or_else(|| m["id"].as_u64()));
        let offset = p["offset"]
            .as_u64()
            .and_then(|o| usize::try_from(o).ok())
            .ok_or(invalid)?;
        if offset.checked_add(raw.len()) != Some(page.end_offset) || page.rows.is_empty() {
            return Err(invalid);
        }
        match request {
            Read::Around(anchor)
                if first == Some(anchor)
                    && page
                        .rows
                        .iter()
                        .any(|r| r.role == "user" && r.durable == Some(anchor)) => {}
            Read::Newer {
                offset: wanted,
                boundary,
            } if offset == wanted && first == Some(boundary) && raw.len() > 1 => {
                page.has_older = true;
            }
            _ => return Err(invalid),
        }
        Ok(Reply::Window(Window {
            rows: page.rows,
            offset,
            end: page.end_offset,
            boundary: page.boundary_row_id.ok_or(invalid)?,
            older: page.has_older,
            newer: page.has_newer,
            reactions: page.reactions,
            reaction_epoch: self.reaction_epoch,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(read: Read, body: Value) -> Result<Reply, &'static str> {
        let reader = Reader {
            reaction_epoch: 0,
            session: "one".into(),
            account: Connection {
                profile: "owner".into(),
                ..Default::default()
            },
        };
        reader.decode(read, None, &serde_json::to_vec(&body).unwrap())
    }

    #[test]
    fn metadata_order_and_cursor_are_independent_of_representative_ids() {
        let body = json!({"session_id":"one","profile":"owner","entries":[{"row_id":90,"preview":"A"}, {"row_id":8,"preview":"B"}],"pagination":{"has_more":true,"next_cursor":7}});
        let Ok(Reply::Index(entries, Some(7))) = decode(Read::Index(None), body.clone()) else {
            panic!()
        };
        assert_eq!([entries[0].row, entries[1].row], [90, 8]);
        assert!(decode(Read::Index(Some(7)), body.clone()).is_err());
        for field in ["profile", "session_id"] {
            let mut wrong = body.clone();
            wrong[field] = json!("other");
            assert!(decode(Read::Index(None), wrong).is_err());
        }
    }

    #[test]
    fn rejects_moved_windows_and_unproven_continuations() {
        let body = json!({"session_id":"one","profile":"owner","messages":[{"id":8,"role":"user","content":"q"},{"id":9,"role":"assistant","content":"a"}],"pagination":{"offset":12,"returned":2,"has_older":true,"has_newer":true}});
        let get = |read| decode(read, body.clone()).is_ok();
        assert!(get(Read::Around(8)));
        assert!(!get(Read::Around(7)));
        assert!(get(Read::Newer {
            offset: 12,
            boundary: 8
        }));
        assert!(!get(Read::Newer {
            offset: 11,
            boundary: 8
        }));
        assert!(!get(Read::Newer {
            offset: 12,
            boundary: 7
        }));
        let single_newer = json!({"session_id":"one","profile":"owner","messages":[{"id":8,"role":"user","content":"q"}],"pagination":{"offset":12,"returned":1,"has_older":true,"has_newer":true}});
        assert!(
            decode(
                Read::Newer {
                    offset: 12,
                    boundary: 8
                },
                single_newer
            )
            .is_err()
        );
    }

    #[test]
    fn fetch_escalates_windows_and_detail_but_not_index() {
        use crate::http_proxy::MAX_DOWNLOAD_BODY_BYTES;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let spawn = |replies: Vec<Vec<u8>>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let seen_bg = Arc::clone(&seen);
            let handle = std::thread::spawn(move || {
                for raw in replies {
                    let (mut stream, _) = listener.accept().unwrap();
                    let (mut buf, mut tmp) = (Vec::new(), [0u8; 2048]);
                    while let Ok(n) = stream.read(&mut tmp) {
                        buf.extend_from_slice(&tmp[..n]);
                        if n == 0 || buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    seen_bg
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf).into_owned());
                    let _ = stream.write_all(&raw);
                }
            });
            (base, seen, handle)
        };
        let head = |len: usize| {
            format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
                .into_bytes()
        };
        let ok = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
        };
        let run = |base: String, read: Read| {
            let reader = Reader {
                reaction_epoch: 0,
                session: "one".into(),
                account: Connection {
                    url: base,
                    token: "tok".into(),
                    oauth: false,
                    profile: "owner".into(),
                },
            };
            let bytes = http::runtime().unwrap().block_on(reader.fetch(read))?;
            Ok::<_, &'static str>((reader, bytes))
        };

        let opaque = "x".repeat(1_500_000);
        let around = json!({
            "session_id": "one",
            "profile": "owner",
            "messages": [{"id": 8, "role": "user", "content": "q", "codex_reasoning_items": opaque}],
            "pagination": {"offset": 12, "returned": 1, "has_older": true, "has_newer": true}
        })
        .to_string();
        let newer = json!({
            "session_id": "one",
            "profile": "owner",
            "messages": [
                {"id": 8, "role": "user", "content": "q"},
                {"id": 9, "role": "assistant", "content": "a", "codex_reasoning_items": opaque}
            ],
            "pagination": {"offset": 12, "returned": 2, "has_older": true, "has_newer": true}
        })
        .to_string();
        let detail_text = "d".repeat(4 * http::LIMIT as usize + 65_536);
        let detail = json!({
            "session_id": "one",
            "profile": "owner",
            "message": {"id": 9, "role": "tool", "content": detail_text}
        })
        .to_string();

        for (read, body) in [
            (Read::Around(8), around),
            (
                Read::Newer {
                    offset: 12,
                    boundary: 8,
                },
                newer,
            ),
            (Read::Detail(9), detail),
        ] {
            let (base, seen, srv) = spawn(vec![head(body.len()), ok(&body)]);
            let (reader, bytes) = run(base, read).expect("escalated timeline read should succeed");
            srv.join().unwrap();
            assert_eq!(seen.lock().unwrap().len(), 2);
            let preview = if matches!(read, Read::Detail(_)) {
                let mut row = Row::test("tool", "");
                row.durable = Some(9);
                row.preview = Some(0);
                Some(row)
            } else {
                None
            };
            assert!(reader.decode(read, preview, &bytes).is_ok());

            let (base2, seen2, srv2) = spawn(vec![
                head(MAX_DOWNLOAD_BODY_BYTES + 1),
                head(MAX_DOWNLOAD_BODY_BYTES + 1),
            ]);
            assert_eq!(run(base2, read).err(), Some(http::LARGE));
            srv2.join().unwrap();
            assert_eq!(seen2.lock().unwrap().len(), 2);
        }

        // Read::Index stays at http::LIMIT with no escalation retry.
        let (base, seen, srv) = spawn(vec![head(http::LIMIT as usize + 1)]);
        assert_eq!(run(base, Read::Index(None)).err(), Some(http::LARGE));
        srv.join().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}
