//! Gateway state behind Desktop's interactive tool cards (message-parts.tsx:134-142, 182-195):
//! the `theme.pick` and `setup_beat` server requests (store/theme-pick.ts, store/setup-beat.ts;
//! gateway tui_gateway/contracts/server_requests.py:162 and :408) and the connection operation
//! that `manage_catalog` / `manage_connections` open (`connection.request` / `connection.update` /
//! `connection.respond`, tui_gateway/contracts/connectors_operation.py:226-310,
//! store/connection-request.ts:508-541).
use super::*;

/// An open `theme.pick` request (store/theme-pick.ts:17-21).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemePick {
    pub id: Value,
    /// `accent` or `layout` (ThemePickRequestParams.picker).
    pub picker: String,
}

/// An open `setup_beat` request (store/setup-beat.ts:78-86).
#[derive(Clone, Debug, PartialEq)]
pub struct SetupBeat {
    pub id: Value,
    pub beat: String,
    pub question: String,
    pub card: Value,
    pub tool_call_id: Option<String>,
}

/// One credential field on a catalog/MCP target (`ConnectionTargetEnvField`,
/// `connectors_operation.py:67-76`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnvField {
    pub name: String,
    pub required: bool,
    pub secret: bool,
    pub default: String,
    pub prompt: String,
}

/// Non-secret Advanced choices recorded on an approved catalog target (`CatalogApproved`,
/// `connectors_operation.py:111-118`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogApproved {
    pub force: bool,
    pub enable: bool,
    pub ref_sha: Option<String>,
}

/// One `ConnectionOperationTarget` (connectors_operation.py:143-205), as the card draws it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnTarget {
    pub name: String,
    pub kind: String,
    pub action: String,
    pub state: String,
    pub resolved: bool,
    pub detail: String,
    pub display: String,
    pub description: String,
    pub tier: String,
    pub platforms: Vec<String>,
    pub tools: Vec<String>,
    pub skill: String,
    pub phase: String,
    pub target_profile: String,
    pub connect_url: String,
    pub connection_id: String,
    pub alias: String,
    pub launch: String,
    /// `remote` or `stdio` (ConnectionTargetLaunchKind).
    pub launch_kind: String,
    pub launch_previous: String,
    pub launch_cwd: String,
    pub launch_env: Vec<String>,
    /// An install that replaces an existing server entry.
    pub update: bool,
    pub instructions: String,
    pub discovery_error: String,
    pub enabled: Option<bool>,
    pub missing_env: Vec<String>,
    pub already_installed: bool,
    pub server_errors: Vec<(String, String)>,
    pub repo: String,
    pub sha: String,
    pub subdir: String,
    pub scan_status: String,
    pub scan_summary: String,
    pub requires_hermes: String,
    pub has_desktop_half: bool,
    pub required_env: Vec<EnvField>,
    pub approved: Option<CatalogApproved>,
}

fn strings(v: &Value) -> Vec<String> {
    array(v)
        .iter()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

impl ConnTarget {
    fn read(t: &Value) -> Option<Self> {
        let name = field(t, "name").trim();
        if name.is_empty() {
            return None;
        }
        let approved = t
            .get("approved")
            .filter(|v| v.is_object())
            .map(|a| CatalogApproved {
                force: a["force"] == true,
                enable: a["enable"] != false,
                ref_sha: a["ref"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            });
        Some(Self {
            name: name.to_owned(),
            kind: field(t, "kind").to_owned(),
            action: field(t, "action").to_owned(),
            state: field(t, "state").to_owned(),
            resolved: t["resolved"] == true,
            detail: field(t, "detail").to_owned(),
            display: field(t, "display").to_owned(),
            description: field(t, "description").to_owned(),
            tier: field(t, "tier").to_owned(),
            platforms: strings(&t["platforms"]),
            tools: strings(&t["tools"]),
            skill: field(t, "skill").to_owned(),
            phase: field(t, "phase").to_owned(),
            target_profile: field(t, "target_profile").to_owned(),
            connect_url: field(t, "connect_url").to_owned(),
            connection_id: field(t, "connection_id").to_owned(),
            alias: field(t, "alias").to_owned(),
            launch: field(&t["launch"], "target").to_owned(),
            launch_kind: field(&t["launch"], "kind").to_owned(),
            launch_previous: field(&t["launch"], "previous_target").to_owned(),
            launch_cwd: field(&t["launch"], "cwd").to_owned(),
            launch_env: strings(&t["launch"]["env"]),
            update: t["update"] == true,
            instructions: field(t, "instructions").to_owned(),
            discovery_error: field(t, "discovery_error").to_owned(),
            enabled: t["enabled"].as_bool(),
            missing_env: strings(&t["missing_env"]),
            already_installed: t["already_installed"] == true,
            server_errors: array(&t["server_errors"])
                .iter()
                .map(|e| (field(e, "name").to_owned(), field(e, "error").to_owned()))
                .collect(),
            repo: field(t, "repo").to_owned(),
            sha: field(t, "sha").to_owned(),
            subdir: field(t, "subdir").to_owned(),
            scan_status: field(&t["scan"], "status").to_owned(),
            scan_summary: field(&t["scan"], "summary").to_owned(),
            requires_hermes: field(t, "requires_hermes").to_owned(),
            has_desktop_half: t["has_desktop_half"] == true,
            required_env: array(&t["required_env"])
                .iter()
                .filter_map(|e| {
                    let n = field(e, "name");
                    (!n.is_empty()).then(|| EnvField {
                        name: n.to_owned(),
                        required: e["required"] == true,
                        secret: e["secret"] == true,
                        default: field(e, "default").to_owned(),
                        prompt: field(e, "prompt").to_owned(),
                    })
                })
                .collect(),
            approved,
        })
    }
}

/// The open connection operation (store/connection-request.ts:118-135).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnRequest {
    pub op_id: String,
    pub seq: u64,
    pub settled: bool,
    pub targets: Vec<ConnTarget>,
    pub tool_call_id: String,
    /// Rows answered, with the seq each answer was sent at: a row's verbs stay held until a newer
    /// frame answers it (catalog-install-tool.tsx:162-165). An answer to the whole card has no name.
    pub sent: Vec<(String, u64)>,
    /// `catalogInstall.sendFailed` after a refused `connection.respond`.
    pub send_failed: bool,
    /// `display` payload (`ConnectionDisplay.suggested`, `connectors_operation.py:211-214`).
    pub display_suggested: Vec<String>,
    /// A `manage_connections` display card: no rows, apps to choose from.
    pub display: bool,
}

impl ConnRequest {
    pub fn sending(&self) -> bool {
        self.sent.iter().any(|(_, at)| self.seq <= *at)
    }

    /// True while an answer to row `name`, or to the whole card, awaits the next frame.
    pub fn sending_to(&self, name: &str) -> bool {
        let held = |(to, at): &(String, u64)| self.seq <= *at && (to == name || to.is_empty());
        self.sent.iter().any(held)
    }

    /// An install card, as opposed to one that connects accounts or servers.
    pub fn is_catalog(&self) -> bool {
        let catalog = |t: &ConnTarget| matches!(t.kind.as_str(), "plugin" | "skill");
        self.targets.iter().any(catalog)
    }
}

const MAX_KEPT: usize = 32;

/// Per-chat card state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cards {
    pub theme_pick: Option<ThemePick>,
    /// What the user picked, shown as the receipt until tool.complete brings the result
    /// (theme-tool.tsx:157-160).
    pub theme_answered: Option<Value>,
    pub setup_beat: Option<SetupBeat>,
    /// `(tool_call_id, beat, answer)` sent from the card (setup-beat-tool.tsx:130-133).
    pub beat_answered: Option<(String, String, Value)>,
    pub connection: Option<ConnRequest>,
    /// Settled operations a later one replaced, oldest first: every install card, and the last
    /// connect card once an install follows it (store/connection-request.ts:441-459).
    pub kept: Vec<ConnRequest>,
}

impl Cards {
    /// `connection.request` (normalizeConnectionRequest) and `connection.update`
    /// (applyConnectionUpdate): every frame carries the full target snapshot; an older seq moves
    /// nothing.
    pub fn connection_frame(&mut self, p: &Value, opening: bool) {
        let op = field(p, "op_id");
        if op.is_empty() {
            return;
        }
        let seq = p["seq"].as_u64().unwrap_or_default();
        let same = self.connection.as_ref().is_some_and(|c| c.op_id == op);
        if !opening && !same {
            return;
        }
        if let Some(cur) = self
            .connection
            .as_mut()
            .filter(|c| c.op_id == op && (seq <= c.seq || (!opening && c.settled)))
        {
            if opening && cur.tool_call_id.is_empty() {
                cur.tool_call_id = field(p, "tool_call_id").to_owned();
            }
            return;
        }
        let old = self.connection.take();
        let replaced = old.clone().filter(|_| !same);
        let prev = old.filter(|_| same);
        let mut next = prev.clone().unwrap_or_default();
        next.op_id = op.to_owned();
        next.seq = seq.max(next.seq);
        if p["targets"].is_array() {
            next.targets = array(&p["targets"])
                .iter()
                .filter_map(ConnTarget::read)
                .collect();
        }
        if p["display"]["suggested"].is_array() {
            next.display_suggested = strings(&p["display"]["suggested"]);
        }
        next.display |= p["display"].is_object();
        if opening {
            let tc = field(p, "tool_call_id");
            if !tc.is_empty() {
                next.tool_call_id = tc.to_owned();
            }
        }
        if p["settled"] == true {
            next.settled = true;
        }
        let seq = next.seq;
        next.sent.retain(|(_, at)| seq <= *at);
        if !next.sending() {
            next.send_failed = false;
        }
        if let Some(replaced) = replaced {
            let catalog = next.is_catalog();
            let stays = |c: &ConnRequest| c.is_catalog() || catalog;
            self.kept.retain(|c| c.op_id != next.op_id && stays(c));
            if replaced.settled && stays(&replaced) {
                self.kept.push(replaced);
            }
            // Bounded: only a chat that installs all day keeps this many.
            let extra = self.kept.len().saturating_sub(MAX_KEPT);
            self.kept.drain(..extra);
        }
        self.connection = Some(next);
    }

    /// `request.cancel {id}`: drop the card that request opened (theme-pick.ts:29-40,
    /// setup-beat.ts:94-105).
    pub fn cancel(&mut self, id: &Value) {
        if self.theme_pick.as_ref().is_some_and(|t| &t.id == id) {
            self.theme_pick = None;
        }
        if self.setup_beat.as_ref().is_some_and(|t| &t.id == id) {
            self.setup_beat = None;
        }
    }
}

/// A Desktop `set_theme` swatch (`themes/accents.ts:20-29`).
pub const THEME_SWATCHES: [(&str, &str, PortalAccent); 7] = [
    ("green", "GitHub green", PortalAccent::Green),
    ("cyan", "Cyber cyan", PortalAccent::Cyan),
    ("nous", "Nous blue", PortalAccent::Blue),
    ("violet", "Ultraviolet", PortalAccent::Violet),
    ("pink", "Barbie pink", PortalAccent::Pink),
    ("red", "Electric red", PortalAccent::Red),
    ("orange", "Safety orange", PortalAccent::Orange),
];

/// All 8 Desktop swatches in `themes/accents.ts:20-29` order (Mono first, then the 7 Portal accents).
pub const ALL_SWATCH_IDS: [(&str, &str); 8] = [
    ("mono", "Mono"),
    ("green", "GitHub green"),
    ("cyan", "Cyber cyan"),
    ("nous", "Nous blue"),
    ("violet", "Ultraviolet"),
    ("pink", "Barbie pink"),
    ("red", "Electric red"),
    ("orange", "Safety orange"),
];

/// `NOUS_ACCENT` (`themes/accents.ts:9`).
pub const NOUS_HEX: u32 = 0x0053fd;

/// Parse a 6-digit hex color (`#rrggbb` or `rrggbb`) into `0xRRGGBB`.
pub fn parse_hex_color(input: &str) -> Option<u32> {
    let raw = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(raw, 16).ok()
}

/// Normalize a `custom:#rrggbb` / `#rrggbb` pick (`themes/accents.ts:63-72`).
/// Returns `(wire_id_or_null, rgb_hex)`.
pub fn normalize_custom_accent(input: &str) -> Option<(Value, u32)> {
    let raw = input.trim().strip_prefix("custom:").unwrap_or(input.trim());
    let hex = parse_hex_color(raw)?;
    if hex == NOUS_HEX {
        Some((Value::Null, hex))
    } else {
        Some((json!(format!("custom:#{hex:06x}")), hex))
    }
}

/// `accentName` (themes/accents.ts:75-77).
pub fn accent_name(id: &str) -> String {
    ALL_SWATCH_IDS.iter().find(|(i, _)| *i == id).map_or_else(
        || id.trim_start_matches("custom:").to_owned(),
        |(_, n)| (*n).to_owned(),
    )
}

impl Client {
    /// Server requests the cards answer (core.rs `request` routes them here).
    pub(super) fn card_request(&mut self, id: Value, method: &str, p: &Value) -> bool {
        match method {
            "theme.pick" if matches!(field(p, "picker"), "accent" | "layout") => {
                self.chat.cards.theme_answered = None;
                self.chat.cards.theme_pick = Some(ThemePick {
                    id,
                    picker: field(p, "picker").to_owned(),
                });
                true
            }
            "setup_beat" if !field(p, "beat").is_empty() => {
                self.chat.cards.beat_answered = None;
                let tool = field(p, "tool_call_id");
                self.chat.cards.setup_beat = Some(SetupBeat {
                    id,
                    beat: field(p, "beat").to_owned(),
                    question: field(p, "question").to_owned(),
                    card: p["card"].clone(),
                    tool_call_id: (!tool.is_empty()).then(|| tool.to_owned()),
                });
                true
            }
            _ => false,
        }
    }

    fn card_reply(&mut self, id: Value, result: Value) -> bool {
        self.phase == Phase::Online
            && self
                .tx
                .send(Command::Reply {
                    id,
                    result: Ok(result),
                })
                .is_ok()
    }

    /// `pickTheme` / `cancelThemePick` (store/theme-pick.ts:42-64). An accent is applied first
    /// (applyAppearance) and answered with the Desktop swatch id; the card clears only once sent.
    pub fn answer_theme_pick(&mut self, view: u64, result: Value) -> bool {
        let Some(index) = self.index_of(view) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(index, |c| {
            let Some(pick) = c.chat.cards.theme_pick.clone() else {
                return;
            };
            if c.card_reply(pick.id, result.clone()) {
                c.chat.cards.theme_pick = None;
                c.chat.cards.theme_answered = result.get("picked").cloned();
                c.chat.changed_cards();
                sent = true;
            }
        });
        sent
    }

    /// `answerSetupBeat` (store/setup-beat.ts:116-135): `{answer}` for the waiting beat.
    pub fn answer_setup_beat(&mut self, view: u64, answer: Value) -> bool {
        let Some(index) = self.index_of(view) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(index, |c| {
            let Some(beat) = c.chat.cards.setup_beat.clone() else {
                return;
            };
            if c.card_reply(beat.id, json!({ "answer": answer })) {
                c.chat.cards.setup_beat = None;
                c.chat.cards.beat_answered = Some((
                    beat.tool_call_id.unwrap_or_default(),
                    beat.beat,
                    answer.clone(),
                ));
                c.chat.changed_cards();
                sent = true;
            }
        });
        sent
    }

    /// `respondToConnectionRequest` (store/connection-request.ts:508-532): `connection.respond`
    /// with `{op_id, owner: {session_id, type: "session"}, result}`.
    pub fn respond_connection(
        &mut self,
        view: u64,
        result: Value,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        let index = self.index_of(view)?;
        let mut rx = None;
        self.with_tab(index, |c| {
            if c.phase != Phase::Online {
                return;
            }
            let sid = c.chat.id.clone();
            let Some(req) = c.chat.cards.connection.as_mut() else {
                return;
            };
            let names: Vec<String> = match array(&result["targets"]) {
                [] => vec![String::new()],
                rows => rows.iter().map(|t| field(t, "name").to_owned()).collect(),
            };
            if req.settled || sid.is_empty() || names.iter().any(|n| req.sending_to(n)) {
                return;
            }
            let seq = req.seq;
            req.sent.extend(names.into_iter().map(|n| (n, seq)));
            req.send_failed = false;
            let params = json!({
                "op_id": req.op_id,
                "owner": {"session_id": sid, "type": "session"},
                "result": result,
            });
            c.chat.changed_cards();
            rx = Some(c.rpc_result("connection.respond", params));
        });
        rx
    }

    /// Try again on row `name` of the open operation: the backend mints a fresh link, or runs the
    /// row again, and answers with a frame (`reissueConnectionTarget`).
    pub fn reissue_connection(
        &mut self,
        view: u64,
        op_id: &str,
        name: &str,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        let index = self.index_of(view)?;
        let mut rx = None;
        self.with_tab(index, |c| {
            let sid = c.chat.id.clone();
            let open = c.chat.cards.connection.as_ref();
            let known = open.is_some_and(|r| {
                r.op_id == op_id && !r.settled && r.targets.iter().any(|t| t.name == name)
            });
            if c.phase != Phase::Online || sid.is_empty() || !known {
                return;
            }
            let params = json!({
                "connectors": [name],
                "owner": {"session_id": sid, "type": "session"},
                "reconnect": true,
            });
            rx = Some(c.rpc_result("connectors.connect", params));
        });
        rx
    }

    /// A refused `connection.respond`: release the verbs and show `sendFailed`.
    pub fn connection_send_failed(&mut self, view: u64, op_id: &str) {
        let Some(index) = self.index_of(view) else {
            return;
        };
        self.with_tab(index, |c| {
            if let Some(req) = c
                .chat
                .cards
                .connection
                .as_mut()
                .filter(|r| r.op_id == op_id)
            {
                req.sent.clear();
                req.send_failed = true;
                c.chat.changed_cards();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn stale_connection_request_replay_preserves_newer_update() {
        let mut cards = Cards::default();
        cards.connection_frame(
            &json!({"op_id":"op1","seq":2,"targets":[{"name":"gh","kind":"plugin","state":"connected"}]}),
            true,
        );
        cards.connection_frame(
            &json!({"op_id":"op1","seq":1,"tool_call_id":"tc1","targets":[{"name":"gh","kind":"plugin","state":"pending"}]}),
            true,
        );
        let conn = cards.connection.as_ref().unwrap();
        assert_eq!(conn.seq, 2);
        assert_eq!(conn.tool_call_id, "tc1");
        assert_eq!(conn.targets[0].state, "connected");
        // Newer opening replay without tool_call_id preserves it; target names are trimmed.
        cards.connection_frame(
            &json!({"op_id":"op1","seq":3,"targets":[{"name":" gh ","kind":"plugin"},{"name":"  ","kind":"plugin"}]}),
            true,
        );
        let conn = cards.connection.as_mut().unwrap();
        assert_eq!((conn.tool_call_id.as_str(), conn.targets.len()), ("tc1", 1));
        assert_eq!(conn.targets[0].name, "gh");
        conn.settled = true;
        let late = json!({"op_id":"op1","seq":4,"targets":[{"name":"gh","state":"failed"}]});
        cards.connection_frame(&late, false);
        assert_eq!(cards.connection.as_ref().unwrap().seq, 3);
    }

    #[test]
    fn a_later_operation_keeps_settled_install_cards_only() {
        let mut cards = Cards::default();
        let mut open = |op: &str, kind: &str| {
            let target = json!({"name": op, "kind": kind, "state": "connected"});
            let frame = json!({"op_id": op, "seq": 1, "tool_call_id": op, "targets": [target]});
            cards.connection_frame(&frame, true);
            let done = json!({"op_id": op, "seq": 2, "settled": true, "targets": [target]});
            cards.connection_frame(&done, false);
            let kept = cards.kept.iter().map(|c| c.op_id.clone());
            kept.collect::<Vec<_>>()
        };
        assert!(open("connect-1", "connector").is_empty());
        assert!(open("connect-2", "connector").is_empty());
        assert_eq!(open("install-1", "plugin"), ["connect-2"]);
        assert_eq!(open("install-2", "skill"), ["connect-2", "install-1"]);
        assert_eq!(open("connect-3", "connector"), ["install-1", "install-2"]);
    }

    #[test]
    fn offline_guards_and_connection_send_failed_reset() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            profile: "work".into(),
            ..Default::default()
        });
        c.chat.id = "s1".into();
        c.chat.cards.theme_pick = Some(ThemePick {
            id: json!("r1"),
            picker: "accent".into(),
        });
        c.chat.cards.setup_beat = Some(SetupBeat {
            id: json!("r2"),
            beat: "name".into(),
            question: "Name?".into(),
            card: json!({}),
            tool_call_id: None,
        });
        c.chat.cards.connection_frame(
            &json!({"op_id":"op1","seq":1,"targets":[{"name":"demo","kind":"plugin","state":"failed"}]}),
            true,
        );
        let v = c.view_id;
        assert!(!c.answer_theme_pick(v, json!({"cancelled": true})));
        assert!(c.chat.cards.theme_pick.is_some());
        assert!(!c.answer_setup_beat(v, json!({"name": "Ada"})));
        assert!(c.chat.cards.setup_beat.is_some());
        assert!(c.respond_connection(v, json!({})).is_none());
        assert!(!c.chat.cards.connection.as_ref().unwrap().sending());
        assert!(rx.try_recv().is_err());

        c.phase = Phase::Online;
        assert!(c.respond_connection(v, json!({"targets": []})).is_some());
        assert!(c.chat.cards.connection.as_ref().unwrap().sending());
        assert!(matches!(
            rx.try_recv().expect("connection.respond"),
            Command::Rpc { method, .. } if method == "connection.respond"
        ));
        c.connection_send_failed(v, "wrong-op");
        assert!(c.chat.cards.connection.as_ref().unwrap().sending());
        c.connection_send_failed(v, "op1");
        let conn = c.chat.cards.connection.as_ref().unwrap();
        assert!(!conn.sending() && conn.send_failed);
    }
}
