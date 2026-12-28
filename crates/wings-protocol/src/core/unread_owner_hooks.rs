//! Client lifecycle hooks connecting Bot Chat turns, settlement, and tab visits
//! to [`UnreadOwnerStore`].
use super::*;

fn now_ms() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH);
    i64::try_from(d.unwrap_or_default().as_millis()).unwrap_or(i64::MAX)
}

fn tab_sid(tab: &Tab) -> Option<&str> {
    [tab.chat.stored.as_str(), tab.chat.id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty())
}

fn ensure_bot_owner(
    s: &mut UnreadOwnerStore,
    conn: &str,
    prof: &str,
    root: &str,
    tip: &str,
    focused: bool,
) -> String {
    let scope = OwnerScope::new(conn, prof);
    if let Some(i) = s.owner_pos(root, &scope).or_else(|| {
        (!tip.is_empty())
            .then(|| s.owner_pos(tip, &scope))
            .flatten()
    }) {
        let mut changed = false;
        if s.owners[i].focused != focused {
            s.owners[i].focused = focused;
            changed = true;
        }
        if !tip.is_empty() && s.owners[i].tip.as_deref() != Some(tip) {
            s.owners[i].tip = Some(tip.to_owned());
            changed = true;
        }
        if changed {
            s.bump();
        }
        return s.owners[i].profile.clone();
    }
    s.upsert_bot_chat_owner(BotChatUnreadOwner {
        connection_id: conn.to_owned(),
        profile: prof.to_owned(),
        alias: prof.to_owned(),
        id: root.to_owned(),
        tip: (!tip.is_empty()).then(|| tip.to_owned()),
        focused,
    });
    prof.to_owned()
}

fn set_owner_focus(s: &mut UnreadOwnerStore, target: Option<(&str, &str, &str)>) {
    let mut changed = false;
    for owner in &mut s.owners {
        let want = target.is_some_and(|(conn, prof, root)| {
            owner.connection_id == conn
                && (owner.profile == prof || owner.alias == prof)
                && owner.id == root
        });
        if owner.focused != want {
            owner.focused = want;
            changed = true;
        }
    }
    if changed {
        s.bump();
    }
}

fn clear_unread_guard(s: &mut UnreadOwnerStore, conn: &str, prof: &str, id: &str, now: i64) {
    if id.is_empty() {
        return;
    }
    if s.guards
        .get(&pin_guard_key(conn, prof, id))
        .is_some_and(|g| g.value)
    {
        s.record_unread_guard(conn, prof, id, false, false, now);
    }
}

fn record_live_read_for_owner(
    s: &mut UnreadOwnerStore,
    conn: &str,
    owner_prof: &str,
    root: &str,
    tip: &str,
    busy: bool,
    needs_read_through: bool,
) {
    if busy || root.is_empty() || tip.is_empty() {
        return;
    }
    let key = bot_unread_key(Some(conn), owner_prof);
    if s.live_turns.contains_key(&key) {
        return;
    }
    let wm = s.watermarks.get(&key);
    if !needs_read_through
        && wm.is_some_and(|w| {
            w.pending.as_ref().is_some_and(|p| p.read && p.tip == tip)
                || (w.pending.is_none()
                    && w.canonical.as_ref().is_some_and(|c| c.tip == tip)
                    && s.read_revisions
                        .get(&key)
                        .is_some_and(|&r| r >= s.roster_revision))
        })
    {
        return;
    }
    let sample = match wm.and_then(|w| w.canonical.as_ref()) {
        Some(c) if !needs_read_through && c.tip == tip => LiveReadSample::Observed {
            chat: CanonicalSample {
                id: root.to_owned(),
                resolved_id: Some(tip.to_owned()),
                last_active: c.at,
                message_count: c.count,
                live_message_count: c.count,
            },
            turn: None,
        },
        _ => LiveReadSample::TimedOut,
    };
    let rev = s.advance_roster_revision();
    let _ = s.observe_live_read(&key, tip, rev, sample);
}

impl Client {
    pub(crate) fn note_routed_bot_turn_started(&mut self) {
        let idx = self.routing.unwrap_or(self.selected);
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let conn = normalize_connection_id(Some(&self.unread_connection_id())).to_owned();
        let prof = normalize_profile(&tab.profile).to_owned();
        let focused = self
            .tabs
            .get(self.selected)
            .is_some_and(|t| t.view_id == tab.view_id);
        let bot_id = self
            .bot_canonical_identity_for_tab(tab)
            .map(|(r, t)| (r.to_owned(), t.to_owned()));
        let sid = tab_sid(tab)
            .or_else(|| bot_id.as_ref().map(|(r, _)| r.as_str()))
            .map(str::to_owned);
        let Some(sid) = sid else {
            return;
        };
        let is_bot_mode = tab.workspace_mode == WorkspaceMode::Bots;
        if bot_id.is_none() && !is_bot_mode {
            return;
        }
        let scope = OwnerScope::new(&conn, &prof);
        with_store_mut(self, |s| {
            if let Some((root, tip)) = &bot_id {
                let _ = ensure_bot_owner(s, &conn, &prof, root, tip, focused);
            }
            let _ = s.begin_bot_chat_turn(&sid, &scope);
        });
    }

    pub(crate) fn finish_routed_turn(&mut self) {
        let idx = self.routing.unwrap_or(self.selected);
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let (view, stored, live) = (tab.view_id, tab.chat.stored.clone(), tab.chat.id.clone());
        let focused = self
            .tabs
            .get(self.selected)
            .is_some_and(|t| t.view_id == view);
        let out = self.record_tab_unread_completion(idx, focused);
        self.tabs[idx].unread = !focused && out != CompletionOutcome::ConsumedPolled;
        with_store_mut(self, |s| s.suppress_settled = true);
        let ids = [stored.as_str(), live.as_str()];
        self.mark_settled(&ids);
        self.record_settled_unread(&ids);
        with_store_mut(self, |s| s.suppress_settled = false);
    }

    /// Reconciles owner-qualified unread markers when `mark_settled` records turn settlement.
    pub(crate) fn record_settled_unread(&mut self, ids: &[&str]) {
        if with_store(self, |s| s.suppress_settled) {
            return;
        }
        let non_empty: Vec<&str> = ids.iter().copied().filter(|s| !s.is_empty()).collect();
        if non_empty.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        let routed = self.routing.filter(|&i| i < self.tabs.len());
        let indices: Vec<usize> = routed
            .into_iter()
            .chain(0..self.tabs.len())
            .filter(|&i| {
                let t = &self.tabs[i];
                t.slot == self.slot
                    && seen.insert(t.view_id)
                    && non_empty.iter().any(|id| t.owns_session(id))
            })
            .collect();
        if !indices.is_empty() {
            for idx in indices {
                let view = self.tabs[idx].view_id;
                let focused = self
                    .tabs
                    .get(self.selected)
                    .is_some_and(|t| t.view_id == view);
                let out = self.record_tab_unread_completion(idx, focused);
                if !focused && out != CompletionOutcome::ConsumedPolled {
                    self.tabs[idx].unread = true;
                }
            }
            return;
        }
        let conn = normalize_connection_id(Some(&self.unread_connection_id())).to_owned();
        let prof = normalize_profile(self.profile()).to_owned();
        let scope = OwnerScope::new(&conn, &prof);
        let now = now_ms();
        with_store_mut(self, |s| {
            for id in &non_empty {
                if s.bot_chat_unread_owner(id, &scope).is_some() {
                    let _ = s.light_unread_completion(id, Some(&scope), Some(&prof), false, now);
                    return;
                }
            }
        });
    }

    fn record_tab_unread_completion(&mut self, idx: usize, focused: bool) -> CompletionOutcome {
        let Some(tab) = self.tabs.get(idx) else {
            return CompletionOutcome::Suppressed;
        };
        let conn = normalize_connection_id(Some(&self.unread_connection_id())).to_owned();
        let prof = normalize_profile(&tab.profile).to_owned();
        let bot_id = self
            .bot_canonical_identity_for_tab(tab)
            .map(|(r, t)| (r.to_owned(), t.to_owned()));
        let sid = tab_sid(tab)
            .or_else(|| bot_id.as_ref().map(|(r, _)| r.as_str()))
            .map(str::to_owned);
        let Some(sid) = sid else {
            return CompletionOutcome::Suppressed;
        };
        let scope = OwnerScope::new(&conn, &prof);
        let now = now_ms();
        with_store_mut(self, |s| {
            let owner_prof = if let Some((root, tip)) = &bot_id {
                Some(ensure_bot_owner(s, &conn, &prof, root, tip, focused))
            } else {
                s.owner_pos(&sid, &scope).map(|i| {
                    if s.owners[i].focused != focused {
                        s.owners[i].focused = focused;
                        s.bump();
                    }
                    s.owners[i].profile.clone()
                })
            };
            let out = s.light_unread_completion(&sid, Some(&scope), Some(&prof), focused, now);
            if matches!(out, CompletionOutcome::FocusedRead(_)) {
                let (root, tip) = match &bot_id {
                    Some((r, t)) => (r.as_str(), t.as_str()),
                    None => s
                        .bot_chat_unread_owner(&sid, &scope)
                        .map_or((sid.as_str(), sid.as_str()), |c| {
                            (c.id.as_str(), sid.as_str())
                        }),
                };
                let (root, tip) = (root.to_owned(), tip.to_owned());
                let op = owner_prof.as_deref().unwrap_or(&prof);
                record_live_read_for_owner(s, &conn, op, &root, &tip, false, true);
            }
            out
        })
    }

    /// Acknowledges owner-qualified Bot Chat unread state and updates focus on a tab visit.
    pub(crate) fn ack_tab_visit_unread(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        tab.unread = false;
        let tab = &self.tabs[index];
        let conn = normalize_connection_id(Some(&self.unread_connection_id())).to_owned();
        let raw_prof = tab.profile.clone();
        let prof = normalize_profile(&raw_prof).to_owned();
        let bot_id = self
            .bot_canonical_identity_for_tab(tab)
            .map(|(r, t)| (r.to_owned(), t.to_owned()));
        let sid = tab_sid(tab).map(str::to_owned);
        let alt_sid = (!tab.chat.id.is_empty() && sid.as_deref() != Some(tab.chat.id.as_str()))
            .then(|| tab.chat.id.clone());
        let busy = tab.chat.busy;
        let is_bot_mode = tab.workspace_mode == WorkspaceMode::Bots;
        let scope = OwnerScope::new(&conn, &prof);
        let now = now_ms();
        with_store_mut(self, |s| {
            let target = if let Some((root, tip)) = &bot_id {
                let op = ensure_bot_owner(s, &conn, &prof, root, tip, true);
                Some((op, root.clone(), tip.clone()))
            } else {
                [sid.as_deref(), alt_sid.as_deref()]
                    .into_iter()
                    .flatten()
                    .find_map(|id| {
                        s.bot_chat_unread_owner(id, &scope).map(|c| {
                            let tip = c
                                .tip
                                .clone()
                                .filter(|t| !t.is_empty())
                                .unwrap_or_else(|| id.to_owned());
                            (c.profile.clone(), c.id.clone(), tip)
                        })
                    })
            };
            match target {
                Some((owner_prof, root, tip)) => {
                    set_owner_focus(s, Some((&conn, &owner_prof, &root)));
                    let mut live =
                        s.ack_stored_session_id(&root, &owner_prof, Some(&conn), Some(now));
                    if prof != owner_prof {
                        live |= s.ack_stored_session_id(&root, &prof, Some(&conn), Some(now));
                    }
                    if !raw_prof.is_empty() && raw_prof != prof && raw_prof != owner_prof {
                        live |= s.ack_stored_session_id(&root, &raw_prof, Some(&conn), Some(now));
                    }
                    if !tip.is_empty() && tip != root {
                        live |= s.ack_stored_session_id(&tip, &owner_prof, Some(&conn), Some(now));
                    }
                    if !is_bot_mode {
                        for id in [sid.as_deref(), alt_sid.as_deref()].into_iter().flatten() {
                            let _ = s.ack_stored_session_id(id, &prof, None, Some(now));
                        }
                    }
                    clear_unread_guard(s, &conn, &owner_prof, &root, now);
                    clear_unread_guard(s, &conn, &owner_prof, &tip, now);
                    if prof != owner_prof {
                        clear_unread_guard(s, &conn, &prof, &tip, now);
                    }
                    record_live_read_for_owner(s, &conn, &owner_prof, &root, &tip, busy, live);
                }
                None => {
                    set_owner_focus(s, None);
                    if let Some(id) = sid.as_deref() {
                        let _ = s.ack_stored_session_id(id, &prof, None, Some(now));
                        clear_unread_guard(s, &conn, &prof, id, now);
                    }
                }
            }
        });
    }

    pub(in crate::core) fn sync_bot_owner_attach(
        &mut self,
        profile: &str,
        root: &str,
        tip: &str,
        background: bool,
    ) {
        let conn = normalize_connection_id(Some(&self.unread_connection_id())).to_owned();
        let prof = normalize_profile(profile);
        let now = now_ms();
        with_store_mut(self, |s| {
            let owner_prof = ensure_bot_owner(s, &conn, prof, root, tip, !background);
            if !background {
                set_owner_focus(s, Some((&conn, &owner_prof, root)));
                let mut live = s.ack_stored_session_id(root, &owner_prof, Some(&conn), Some(now));
                if prof != owner_prof {
                    live |= s.ack_stored_session_id(root, prof, Some(&conn), Some(now));
                }
                if profile != prof {
                    live |= s.ack_stored_session_id(root, profile, Some(&conn), Some(now));
                }
                clear_unread_guard(s, &conn, &owner_prof, root, now);
                clear_unread_guard(s, &conn, &owner_prof, tip, now);
                record_live_read_for_owner(s, &conn, &owner_prof, root, tip, false, live);
            }
        });
    }
}

fn marker_scoped_connection(id: &str) -> Option<String> {
    let rest = id.strip_prefix(OWNER_MARKER)?;
    let Value::Array(p) = serde_json::from_str::<Value>(rest).ok()? else {
        return None;
    };
    let [a, _, _] = p.as_slice() else {
        return None;
    };
    let cn = a.as_str()?.trim();
    (!cn.is_empty()).then(|| cn.to_owned())
}

impl UnreadOwnerStore {
    /// Clears all installation-owned markers, watermarks, owners, guards, and work
    /// rosters for `conn`. Returns `true` when visible marker, guard, or roster state changed.
    pub fn clear_connection_install(&mut self, conn: &str) -> bool {
        let norm = norm_c(Some(conn));
        let pfx = format!("{norm}::");
        let mut doomed = HashSet::new();
        for (prof, ids) in &self.markers {
            for id in ids {
                if let Ok((mc, _)) = decode_marker(prof, id)
                    && norm_c(Some(&mc)) == norm
                {
                    doomed.insert(id.clone());
                }
            }
        }
        for id in self.transient.iter().chain(&self.live_finishes) {
            if marker_scoped_connection(id).is_some_and(|c| norm_c(Some(&c)) == norm) {
                doomed.insert(id.clone());
            }
        }
        let mut visible = false;
        if !doomed.is_empty() {
            self.markers.retain(|_, b| {
                let n = b.len();
                b.retain(|x| !doomed.contains(x));
                visible |= b.len() != n;
                !b.is_empty()
            });
            let tn = self.transient.len();
            self.transient.retain(|x| !doomed.contains(x));
            visible |= self.transient.len() != tn;
            for id in &doomed {
                self.live_finishes.remove(id);
                self.last_read_at_ms.remove(id);
            }
        }
        let gn = self.guards.len();
        self.guards.retain(|k, _| !k.starts_with(&pfx));
        visible |= self.guards.len() != gn;
        let rn = self.owner_rosters.len();
        self.owner_rosters
            .retain(|(c, _), _| norm_c(Some(c)) != norm);
        visible |= self.owner_rosters.len() != rn;
        let mut any = visible || !doomed.is_empty();
        let on = self.owners.len();
        self.owners
            .retain(|c| norm_c(Some(&c.connection_id)) != norm);
        any |= self.owners.len() != on;
        let tn = self.live_turns.len();
        self.live_turns.retain(|k, _| !k.starts_with(&pfx));
        any |= self.live_turns.len() != tn;
        let wn = self.watermarks.len();
        self.watermarks.retain(|k, _| !k.starts_with(&pfx));
        any |= self.watermarks.len() != wn;
        let rrn = self.read_revisions.len();
        self.read_revisions.retain(|k, _| !k.starts_with(&pfx));
        any |= self.read_revisions.len() != rrn;
        if any {
            self.bump();
        }
        visible
    }

    /// Tracks the last known non-empty `install_id` for `conn`, clearing prior
    /// installation state only when a different known `install_id` arrives.
    pub fn sync_connection_install(&mut self, conn: &str, install_id: Option<&str>) -> bool {
        let Some(next) = install_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let norm = norm_c(Some(conn)).to_owned();
        match self.connection_installs.get(&norm) {
            Some(prev) if prev == next => false,
            Some(_) => {
                let changed = self.clear_connection_install(&norm);
                self.connection_installs.insert(norm, next.to_owned());
                changed
            }
            None => {
                self.connection_installs.insert(norm, next.to_owned());
                false
            }
        }
    }

    /// Registers or updates the canonical `(root, tip)` owner mapping learned from
    /// a remote poll without modifying an existing owner's focus state or alias.
    pub fn record_polled_canonical_owner(&mut self, conn: &str, prof: &str, root: &str, tip: &str) {
        let root = root.trim();
        if root.is_empty() {
            return;
        }
        let norm = norm_c(Some(conn));
        let prof = normalize_profile(prof);
        let tip = tip.trim();
        let tip_opt = (!tip.is_empty()).then_some(tip);
        let mut changed = false;
        if let Some(t) = tip_opt {
            for owner in &mut self.owners {
                if owner.connection_id == norm
                    && (owner.profile == prof || owner.alias == prof)
                    && owner.id != root
                    && owner.tip.as_deref() == Some(t)
                {
                    owner.tip = None;
                    changed = true;
                }
            }
        }
        if let Some(owner) = self.owners.iter_mut().find(|c| {
            c.connection_id == norm && (c.profile == prof || c.alias == prof) && c.id == root
        }) {
            if let Some(t) = tip_opt
                && owner.tip.as_deref() != Some(t)
            {
                owner.tip = Some(t.to_owned());
                changed = true;
            }
            if changed {
                self.bump();
            }
            return;
        }
        self.upsert_bot_chat_owner(BotChatUnreadOwner {
            connection_id: norm.to_owned(),
            profile: prof.to_owned(),
            alias: prof.to_owned(),
            id: root.to_owned(),
            tip: tip_opt.map(str::to_owned),
            focused: false,
        });
    }
}
