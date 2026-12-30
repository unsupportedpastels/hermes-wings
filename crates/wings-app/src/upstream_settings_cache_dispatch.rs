//! [`GatewayPortalUpstream`] dispatch, route prefetch, and inline bridge handlers
//! backed by [`super::SettingsCache`].

use std::sync::Arc;

use serde_json::{Value, json};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest, connection_identity_digest};
use wings_webview::embed::UpstreamResponse;

use super::rules::{
    canonical_query, has_bypass_header, has_no_store, hash_bytes, is_preview_eligible,
    is_read_only_write, is_singleflight_eligible, is_swr_eligible, is_truthy_param,
    prefetch_targets, strip_param,
};
use super::{
    CacheKey, FlightKey, FlightResult, InFlightSlot, MAX_ENTRY_BYTES, RecordMeta, SettingsCache,
    SpawnedFlight, forward_once, run_flight, spawn_flight,
};
use crate::upstream::{GatewayPortalUpstream, lock_or};

struct AfterWrite<'a>(&'a SettingsCache, bool);

impl Drop for AfterWrite<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.forget_for_write();
        }
    }
}

impl GatewayPortalUpstream {
    pub(in crate::upstream) fn send_api_request(
        &self,
        client: &HttpProxyClient,
        own: bool,
        trimmed_path: &str,
        request: ProxyRequest,
    ) -> FlightResult {
        if request.method != "GET" && request.method != "HEAD" {
            let invalidate = own && !is_read_only_write(&request.method, trimmed_path);
            if invalidate {
                self.settings_cache.forget_for_write();
            }
            let _after = AfterWrite(&self.settings_cache, invalidate);
            return forward_once(client, request);
        }
        let (kept, def_slot) = if own {
            self.defaults.find(&request)
        } else {
            Default::default()
        };
        if let Some(kept) = kept {
            return Ok(kept);
        }
        if request.method != "GET" || !request.body.is_empty() {
            let reply = forward_once(client, request)?;
            self.defaults.keep(def_slot, &reply);
            return Ok(reply);
        }

        let no_cache = has_bypass_header(&request.extra_headers);
        let (q_prof, sorted_query) = canonical_query(request.query.as_deref());
        let is_swr = is_swr_eligible(trimmed_path, &sorted_query);
        let is_preview = is_preview_eligible(trimmed_path, &sorted_query);
        let is_model_refresh = trimmed_path == "/api/model/options"
            && is_truthy_param(&sorted_query, "refresh")
            && !is_truthy_param(&sorted_query, "picker_usage");
        let is_sf = own && !no_cache && is_singleflight_eligible(trimmed_path, &sorted_query);
        let digest = connection_identity_digest(client.connection());

        enum Plan {
            Hit {
                reply: UpstreamResponse,
                refresh: Option<Box<SpawnedFlight>>,
            },
            Wait(Arc<InFlightSlot>),
            Lead {
                flight_key: FlightKey,
                slot: Arc<InFlightSlot>,
                meta: RecordMeta,
            },
            Direct {
                cacheable: bool,
                epoch: u64,
                visit: u64,
                base_key: CacheKey,
            },
        }

        let plan = {
            let mut inner = lock_or(&self.settings_cache.0);
            let own_id = inner.own_id().to_owned();
            let eff_conn = request
                .connection_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| own_id.clone(), str::to_owned);
            let eff_prof = request
                .profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(q_prof)
                .unwrap_or_else(|| inner.active_profile.clone());
            let cacheable = own && !no_cache && eff_conn == own_id;
            let key = CacheKey {
                connection_id: eff_conn,
                profile: eff_prof,
                path: trimmed_path.to_owned(),
                query: sorted_query.clone(),
            };
            let epoch = inner.epoch;
            let visit = inner.visit_seq;

            if cacheable
                && is_swr
                && let Some((reply, stale, old_hash)) = {
                    let touched = inner.next_tick();
                    inner.swr.get_mut(&key).map(|e| {
                        e.touched = touched;
                        (e.reply.clone(), e.visit < visit, e.hash)
                    })
                }
            {
                let refresh = if stale {
                    let fk = FlightKey {
                        epoch,
                        digest,
                        key: key.clone(),
                    };
                    if inner.in_flight.contains_key(&fk) {
                        None
                    } else {
                        let slot = Arc::new(InFlightSlot::default());
                        inner.in_flight.insert(fk.clone(), Arc::clone(&slot));
                        Some(Box::new(SpawnedFlight {
                            client: client.clone(),
                            request: request.clone(),
                            flight_key: fk,
                            slot,
                            meta: RecordMeta {
                                cacheable: true,
                                is_swr: true,
                                is_preview: false,
                                visit,
                                notify_if_diff: Some(old_hash),
                            },
                        }))
                    }
                } else {
                    None
                };
                Plan::Hit { reply, refresh }
            } else if is_sf {
                let fk = FlightKey {
                    epoch,
                    digest,
                    key: key.clone(),
                };
                if let Some(existing) = inner.in_flight.get(&fk) {
                    Plan::Wait(Arc::clone(existing))
                } else {
                    let slot = Arc::new(InFlightSlot::default());
                    inner.in_flight.insert(fk.clone(), Arc::clone(&slot));
                    Plan::Lead {
                        flight_key: fk,
                        slot,
                        meta: RecordMeta {
                            cacheable,
                            is_swr,
                            is_preview,
                            visit,
                            notify_if_diff: None,
                        },
                    }
                }
            } else {
                let base_key = CacheKey {
                    query: strip_param(&sorted_query, "refresh"),
                    ..key
                };
                Plan::Direct {
                    cacheable,
                    epoch,
                    visit,
                    base_key,
                }
            }
        };

        let reply = match plan {
            Plan::Hit { reply, refresh } => {
                if let Some(job) = refresh {
                    spawn_flight(
                        Arc::clone(&self.settings_cache),
                        "wings-settings-refresh",
                        *job,
                    );
                }
                return Ok(reply);
            }
            Plan::Wait(slot) => slot.wait()?,
            Plan::Lead {
                flight_key,
                slot,
                meta,
            } => run_flight(
                &self.settings_cache,
                client,
                request,
                flight_key,
                slot,
                meta,
            )?,
            Plan::Direct {
                cacheable,
                epoch,
                visit,
                base_key,
            } => {
                let reply = forward_once(client, request)?;
                if cacheable
                    && is_model_refresh
                    && reply.status == 200
                    && !has_no_store(&reply.headers)
                    && reply.body.len() <= MAX_ENTRY_BYTES
                {
                    let mut inner = lock_or(&self.settings_cache.0);
                    if inner.epoch == epoch {
                        let hash = hash_bytes(&reply.body);
                        inner.insert_swr(base_key, reply.clone(), hash, visit);
                    }
                }
                reply
            }
        };
        self.defaults.keep(def_slot, &reply);
        Ok(reply)
    }

    /// Starts in-flight GETs for `route` in parallel so they overlap webview boot.
    pub(crate) fn prefetch_settings_route(&self, route: &str, profile: &str, conn_id: &str) {
        let Some(client) = self.http_client() else {
            return;
        };
        let (agent_profile, targets) = prefetch_targets(route);
        if targets.is_empty() {
            return;
        }
        let target_profile = agent_profile
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(profile)
            .trim();
        let digest = connection_identity_digest(client.connection());
        let mut jobs = Vec::with_capacity(targets.len());
        {
            let mut inner = lock_or(&self.settings_cache.0);
            let own_id = inner.own_id().to_owned();
            let eff_conn = match conn_id.trim() {
                "" => own_id.clone(),
                id => id.to_owned(),
            };
            if eff_conn != own_id {
                return;
            }
            let eff_prof = if target_profile.is_empty() {
                inner.active_profile.clone()
            } else {
                target_profile.to_owned()
            };
            let epoch = inner.epoch;
            let visit = inner.visit_seq;
            for &(path, query) in targets {
                let (_, sorted_query) = canonical_query((!query.is_empty()).then_some(query));
                let is_swr = is_swr_eligible(path, &sorted_query);
                let is_preview = is_preview_eligible(path, &sorted_query);
                let key = CacheKey {
                    connection_id: eff_conn.clone(),
                    profile: eff_prof.clone(),
                    path: path.to_owned(),
                    query: sorted_query,
                };
                if is_swr && inner.swr.get(&key).is_some_and(|e| e.visit == visit) {
                    continue;
                }
                let fk = FlightKey {
                    epoch,
                    digest,
                    key: key.clone(),
                };
                if inner.in_flight.contains_key(&fk) {
                    continue;
                }
                let prev_hash = is_swr
                    .then(|| inner.swr.get(&key).map(|e| e.hash))
                    .flatten();
                let slot = Arc::new(InFlightSlot::default());
                inner.in_flight.insert(fk.clone(), Arc::clone(&slot));
                let request = ProxyRequest {
                    method: "GET".to_owned(),
                    path: path.to_owned(),
                    query: (!query.is_empty()).then(|| query.to_owned()),
                    profile: (!eff_prof.is_empty()).then(|| eff_prof.clone()),
                    connection_id: Some(eff_conn.clone()),
                    ..Default::default()
                };
                jobs.push(SpawnedFlight {
                    client: client.clone(),
                    request,
                    flight_key: fk,
                    slot,
                    meta: RecordMeta {
                        cacheable: true,
                        is_swr,
                        is_preview,
                        visit,
                        notify_if_diff: prev_hash,
                    },
                });
            }
        }
        for job in jobs {
            spawn_flight(
                Arc::clone(&self.settings_cache),
                "wings-settings-prefetch",
                job,
            );
        }
    }

    pub(crate) fn handle_settings_cache_bridge(
        &self,
        method: &str,
        args: &[Value],
    ) -> Option<Value> {
        let obj = args.first().and_then(Value::as_object);
        let str_field = |k: &str| obj.and_then(|o| o.get(k)).and_then(Value::as_str);
        match method {
            "settings.preview" => {
                let raw = str_field("path")
                    .unwrap_or("")
                    .split('#')
                    .next()
                    .unwrap_or("");
                let (path, query) = match raw.split_once('?') {
                    Some((p, q)) => (p, Some(q)),
                    None => (raw, None),
                };
                let data = self.settings_cache.get_preview(
                    str_field("connectionId"),
                    str_field("profile"),
                    path,
                    query,
                );
                Some(match data {
                    Some(v) => json!({ "ok": true, "data": v }),
                    None => json!({ "ok": false }),
                })
            }
            "settings.prefetch" => {
                if let Some(route) = str_field("route") {
                    let profile = str_field("profile").unwrap_or("");
                    let conn_id = str_field("connectionId").unwrap_or("");
                    self.prefetch_settings_route(route, profile, conn_id);
                }
                Some(json!({ "ok": true }))
            }
            _ => None,
        }
    }
}
