//! Explicit chat actions only. The gateway owns this flag; a profile preference is not a proxy.
use super::*;

#[derive(Default)]
pub(in crate::core) struct YoloState {
    active: Option<bool>,
    pending: Option<PendingChange>,
}

// Ordered info owns the value, but the latest matching slash still gets its notice.
struct PendingChange {
    id: u64,
    saw_info: bool,
}

impl YoloState {
    pub(in crate::core) fn retain_if_missing(&mut self, old: &Self) {
        self.active = self.active.or(old.active);
    }
}

impl Chat {
    pub(in crate::core) fn apply_yolo_info(&mut self, info: &Value) {
        if let Some(active) = info["yolo"].as_bool()
            && info.get("session_id").is_none_or(|id| id == &self.id)
        {
            self.yolo.active = Some(active);
            if let Some(change) = &mut self.yolo.pending {
                change.saw_info = true;
            }
        }
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::core) struct YoloOwner {
    view: u64,
    slot: u64,
    epoch: uuid::Uuid,
    profile: String,
}

/// The identity and flag shown on a palette row. A stale row cannot toggle a replacement chat.
#[derive(PartialEq, Eq)]
pub struct YoloTarget {
    owner: YoloOwner,
    binding: u64,
    session: String,
    active: bool,
}

impl YoloTarget {
    pub fn active(&self) -> bool {
        self.active
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Slash,
    Palette,
    Create,
}

pub(in crate::core) struct Request {
    target: YoloTarget,
    id: u64,
    source: Source,
}

fn runtime(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && !id.contains(['/', '\\'])
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
        && id.chars().count() <= CLIENT_ACTIVITY_MAX_SESSION_ID_LEN
}

fn fresh(tab: &Tab) -> bool {
    tab.chat.id.is_empty()
        && tab.chat.stored.is_empty()
        && tab.lookup.is_empty()
        && tab.bot_root.is_none()
        && tab.workspace_mode == WorkspaceMode::Sessions
        && tab.gone_from.is_none()
        && tab.restored_draft.is_none()
        && !tab.chat.busy
}

impl Client {
    fn yolo_owner(&self, tab: &Tab) -> Option<YoloOwner> {
        let (conn, epoch) = if tab.slot == self.slot {
            (self.connection.as_ref()?, self.sidebar_epoch)
        } else {
            let parked = self.parked.get(&tab.slot)?;
            (parked.connection.as_ref()?, parked.sidebar_epoch)
        };
        if self.phase_for(tab) != Phase::Online
            || conn.url.trim().is_empty()
            || conn.profile != tab.profile
            || !upstream_rpc::is_valid_profile_name(crate::remote_owner::wire_profile(&tab.profile))
            || (self.roster_revision != 0 && !self.agent_available(&tab.profile))
            || tab.retry
            || tab.asleep
            || tab.restored
            || tab.archived_parked
            || tab.retired_replay
            || self.opening_tab(tab.view_id)
            || tab.history.is_unconfirmed()
            || tab.history.loading_tail()
            || tab.history.tail_failed()
            || self.mail_for(tab).read_only(tab)
        {
            return None;
        }
        Some(YoloOwner {
            view: tab.view_id,
            slot: tab.slot,
            epoch,
            profile: tab.profile.clone(),
        })
    }

    pub fn yolo_target(&self, view: u64) -> Option<YoloTarget> {
        let tab = &self.tabs[self.index_of(view)?];
        if tab.creating.is_some() || tab.creating_slash.is_some() || tab.yolo_wait.is_some() {
            return None;
        }
        self.yolo_target_for(tab)
    }

    fn yolo_target_for(&self, tab: &Tab) -> Option<YoloTarget> {
        let owner = self.yolo_owner(tab)?;
        let active = if runtime(&tab.chat.id) {
            tab.chat.yolo.active.unwrap_or(false)
        } else if fresh(tab) {
            tab.yolo_arm.as_ref() == Some(&owner)
        } else {
            return None;
        };
        Some(YoloTarget {
            owner,
            binding: tab.binding,
            session: tab.chat.id.clone(),
            active,
        })
    }

    /// Flip the originating chat's own flag, without assuming the front chat's value.
    pub fn toggle_yolo(&mut self) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        // Queued text draining later is not a new request to change this chat.
        if tab.slot != self.slot || tab.queue.active_send.is_some() {
            return false;
        }
        let Some(target) = self.yolo_target(tab.view_id) else {
            return false;
        };
        self.change_yolo(target, Source::Slash)
    }

    /// Set the inverse of what this window showed. Never fall through to global selection.
    pub fn toggle_palette_yolo(&mut self, target: YoloTarget) -> bool {
        let Some(index) = self.index_of(target.owner.view) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(index, |c| {
            if c.yolo_target(target.owner.view).as_ref() == Some(&target) {
                sent = c.change_yolo(target, Source::Palette);
            }
        });
        sent
    }

    fn change_yolo(&mut self, target: YoloTarget, source: Source) -> bool {
        if target.session.is_empty() {
            if source == Source::Create {
                return false;
            }
            self.yolo_arm = (!target.active).then_some(target.owner);
            if source == Source::Slash {
                self.sys(if target.active {
                    "YOLO off"
                } else {
                    "YOLO armed for this chat"
                });
            }
            return true;
        }
        let mut params = json!({"key":"yolo", "session_id":target.session});
        if source != Source::Slash {
            params["value"] = if source == Source::Create || !target.active {
                "1"
            } else {
                "0"
            }
            .into();
        }
        let id = self.next_id + 1;
        let request = Request { target, id, source };
        if !self.rpc_sent(
            Action::SlashExec(SlashExec::Yolo(Box::new(request))),
            "config.set",
            params,
        ) {
            return false;
        }
        self.chat.yolo.pending = Some(PendingChange {
            id,
            saw_info: false,
        });
        if source == Source::Create {
            self.yolo_wait = Some(id);
        }
        true
    }

    // Only a successful create of this exact draft can spend an arm. Resume/replay cannot.
    pub(in crate::core) fn armed_create_matches(&self, id: u64, v: &Value) -> bool {
        self.yolo_arm.as_ref().is_none_or(|arm| {
            self.binding == id
                && fresh(self)
                && self.yolo_owner(self).as_ref() == Some(arm)
                && runtime(field(v, "session_id"))
                && v["info"]
                    .get("session_id")
                    .is_none_or(|s| s == &v["session_id"])
                && (self.creating.is_some() || self.creating_slash.is_some())
        })
    }

    pub(in crate::core) fn finish_opening(&mut self, id: u64, created: bool) {
        if let Some(arm) = self.yolo_arm.take() {
            self.restore_first_tray();
            if created
                && self.binding == id
                && let Some(target) = self.yolo_target_for(self)
                && target.owner == arm
                && !target.session.is_empty()
                && self.change_yolo(target, Source::Create)
            {
                return;
            }
            self.restore_unsent();
            return;
        }
        // Only the accepted snapshot, after all its early events, can release
        // a local opening queue. Replaying an old result cannot release it again.
        if !created
            && !self.retry
            && !self.opening()
            && !self.chat.id.is_empty()
            && self.queue.attaching.take().is_some()
        {
            self.flush_ready_local_queue_to_canonical();
        }
        self.finish_create();
    }

    pub(super) fn finish_yolo(&mut self, request: Request, reply: Option<&Value>) {
        let Request { target, id, source } = request;
        let current = self.yolo_owner(self).as_ref() == Some(&target.owner)
            && self.binding == target.binding
            && self.chat.id == target.session
            && reply.is_none_or(|v| {
                self.in_scope(v) && v.get("session_id").is_none_or(|s| s == &target.session)
            });
        let waiting = source == Source::Create && self.yolo_wait == Some(id);
        if let Some(change) = self.chat.yolo.pending.take_if(|p| p.id == id)
            && current
        {
            self.confirm_yolo(source, change.saw_info, reply);
        }
        if waiting {
            if current {
                self.yolo_wait = None;
                self.finish_create();
            } else {
                self.restore_unsent();
            }
        }
    }

    fn confirm_yolo(&mut self, source: Source, saw_info: bool, reply: Option<&Value>) {
        let answer = reply
            .filter(|v| {
                v["key"] == "yolo"
                    && v["scope"] == "session"
                    && v.get("ok").is_none_or(|ok| ok == true)
                    && v["error"].is_null()
            })
            .and_then(|v| match v["value"].as_str()? {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            });
        if saw_info && answer != self.chat.yolo.active {
            return;
        }
        if let Some(on) = answer {
            self.chat.yolo.active = Some(on);
            if source == Source::Slash {
                self.sys(if on {
                    "YOLO on for this chat"
                } else {
                    "YOLO off for this chat"
                });
            }
        } else if source == Source::Slash {
            self.sys("error: Could not toggle YOLO");
        }
    }
}

impl Tab {
    /// Keep a first prompt that hasn't left separate from newer input, even on close.
    pub(in crate::core) fn hold_first_send(&mut self) -> bool {
        let waiting = self.yolo_wait.take().is_some();
        if !waiting && !self.files.has_first_send() {
            return false;
        }
        if waiting {
            self.chat.yolo.pending = None;
        }
        self.restore_first_tray();
        self.yolo_arm = None;
        if self.queue.sending_entry.is_some() {
            // restore_unsent_queue puts the original entry back at the head.
            self.queue.parked |= waiting;
            self.prepare_first_requeue();
        } else if self.files.has_first_send() {
            let reply_to = self
                .files
                .take_creating_reply()
                .or_else(|| self.files.take_sending_reply());
            let text = self
                .creating
                .take()
                .or_else(|| self.files.take_text())
                .unwrap_or_default();
            self.queue.kept.count_return();
            self.queue
                .failed_submissions
                .push(queue::FailedQueuedSubmission {
                    text,
                    attachments: self.files.take_send_items(),
                    reply_to,
                });
        } else if let Some(text) = self.creating_slash.take() {
            // Slash commands never own the files in the composer.
            self.queue
                .failed_submissions
                .push(queue::FailedQueuedSubmission {
                    text,
                    attachments: Vec::new(),
                    reply_to: None,
                });
        }
        self.restore_unsent_queue();
        self.files.clear_prepared();
        true
    }
}
