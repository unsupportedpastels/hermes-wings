//! The home sidebar summary and individual session lists have independent flights,
//! but both publish pins. Order those writes by request, separately for each agent.
use super::{Pcg, SharedSidecarGlobal, SyncKey, WingsWorkspace, norm_profile, with_shared};
use crate::live_project::pinned;
use crate::live_rest::cond::ProfilePinnedRows;
use gpui::App;
use std::collections::{HashMap, HashSet};
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::SidebarSession;

pub(super) enum Source {
    Profile(u64),
    Sidebar(u64),
}

impl SharedSidecarGlobal {
    // A newer summary may already have won before the session GET (including a
    // bodyless 304) completes. Keep that provenance for the next conditional GET.
    pub(super) fn confirm_pins(&mut self, profile: &str, token: u64) -> bool {
        if matches!(self.pin_reads.get(profile), Some(Source::Sidebar(t)) if *t > token) {
            return false;
        }
        self.pin_reads
            .insert(profile.to_owned(), Source::Profile(token));
        true
    }

    pub(super) fn can_skip_metadata(&self, profile: &str) -> bool {
        // A pins-only replacement is not the full cached body. An older summary can
        // also land before this 304; keep the cached body available in that race.
        let can_replace = profile != self.sidebar_exclusion
            && self
                .flights
                .get(&SyncKey::SidebarUsage)
                .is_some_and(super::FlightSlot::is_in_flight);
        !can_replace && matches!(self.pin_reads.get(profile), Some(Source::Profile(_)))
    }

    pub(super) fn reconcile_pins(
        &mut self,
        profile: &str,
        token: u64,
        pins: &mut HashSet<String>,
        rows: &mut Vec<SidebarSession>,
    ) {
        if self.confirm_pins(profile, token) {
            return;
        }
        // Keep the newer summary's pins (including ones outside this page), but
        // still take the rest of the older full list. Pins must precede the cap.
        pins.clear();
        if let Some(latest) = self.pinned.get(profile) {
            pins.clone_from(latest);
        }
        let previous = std::mem::take(rows);
        if let Some(latest) = self.session_meta.get(profile) {
            rows.extend(latest.iter().filter(|r| r.pinned).cloned());
        }
        pinned::keep_unpinned(rows, pins, previous);
    }
}

pub(super) struct SidebarRead {
    pub(super) home: String,
    token: u64,
    before: HashMap<String, HashSet<String>>,
}

impl SidebarRead {
    pub(super) fn start(ws: &WingsWorkspace, profile: &str, token: u64, cx: &mut App) -> Self {
        // A home refresh can explicitly target another agent alongside its full
        // metadata read. A fleet key can never identify an agent in this summary.
        let home = if remote_owner::is_remote(profile) {
            norm_profile(cx.global::<Pcg>().0.home_profile())
        } else {
            norm_profile(profile)
        }
        .to_owned();
        with_shared(cx, |g| g.sidebar_exclusion.clone_from(&home));
        Self {
            token,
            // A local toggle can settle without a metadata GET. Snapshot only
            // the pin IDs in the other home profiles for this one shared flight.
            before: ws
                .live
                .cached_pinned
                .iter()
                .filter(|(p, _)| **p != home && !remote_owner::is_remote(p))
                .map(|(p, s)| (p.clone(), s.clone()))
                .collect(),
            home,
        }
    }

    pub(super) fn accept(
        self,
        ws: &WingsWorkspace,
        usage: Option<HashMap<String, usize>>,
        mut pins: ProfilePinnedRows,
        cx: &mut App,
    ) -> Update {
        let current = norm_profile(cx.global::<Pcg>().0.home_profile()).to_owned();
        with_shared(cx, |g| {
            g.cross_profile_pinned_loaded = true;
            if let Some(counts) = &usage {
                g.profile_usage = Some(counts.clone());
            }
            // Filter both positive rows and missing rows (an implicit unpin). Counts
            // are independent: a newer pin in one profile does not invalidate them.
            let eligible = |profile: &str| {
                let p = norm_profile(profile);
                !remote_owner::is_remote(p)
                    && p != self.home
                    && p != current
                    && !matches!(g.pin_reads.get(p), Some(Source::Profile(t)) if *t > self.token)
                    && (self.before.get(p) == ws.live.cached_pinned.get(p)
                        || (!g.repair.patched_meta.contains(p)
                            && g.pinned.get(p) == ws.live.cached_pinned.get(p)))
            };
            pins.retain(|(p, _)| eligible(p));
            let mut covered = usage.clone();
            if let Some(counts) = &mut covered {
                counts.retain(|p, _| eligible(p));
            }
            // A covered agent missing from the pin slices has no pins. Only
            // materialize an empty slice when it overlaps an actual profile read.
            if let Some(counts) = &mut covered {
                let listed: HashSet<_> = pins.iter().map(|(p, _)| p.clone()).collect();
                counts.retain(|p, _| {
                    if listed.contains(p) {
                        return false;
                    }
                    let Some(slot) = g.flights.get(&SyncKey::SessionMeta(p.clone())) else {
                        g.pinned.remove(p);
                        return true;
                    };
                    // Don't copy or invalidate a warm page with no pin change.
                    if slot.is_in_flight()
                        || g.pinned.get(p).is_some_and(|s| !s.is_empty())
                        || ws.live.cached_pinned.get(p).is_some_and(|s| !s.is_empty())
                    {
                        pins.push((p.clone(), Vec::new()));
                    }
                    false
                });
            }
            for (p, rows) in &mut pins {
                let ids = rows.iter().map(|r| r.id.clone()).collect();
                if g.flights.contains_key(&SyncKey::SessionMeta(p.clone())) {
                    g.pin_reads.insert(p.clone(), Source::Sidebar(self.token));
                    if let Some(previous) = g.session_meta.remove(p) {
                        pinned::keep_unpinned(rows, &ids, previous);
                    }
                    g.session_meta.insert(p.clone(), rows.clone());
                }
                g.pinned.insert(p.clone(), ids);
            }
            Update {
                usage,
                covered,
                pins,
            }
        })
    }
}

pub(super) struct Update {
    usage: Option<HashMap<String, usize>>,
    covered: Option<HashMap<String, usize>>,
    pins: ProfilePinnedRows,
}

impl Update {
    pub(super) fn install(&self, ws: &mut WingsWorkspace) {
        let home = crate::remote_tabs::home_profile(ws).to_owned();
        ws.live.dirty_refresh.fetched_cross_profile_pins = true;
        pinned::apply_cross_profile_pinned(
            &mut ws.live,
            &home,
            self.pins.clone(),
            self.covered.as_ref(),
        );
        if let Some(usage) = &self.usage {
            ws.live.cached_profile_usage.clone_from(usage);
        }
    }
}
