use crate::{
    allocation_explain::{self, AllocationTrace, MatchedRule},
    fast_relay,
    geo_relay::{self, GeoRelaySelection, GeoRuntimeSnapshot},
    profile_activation, relay_quality, starry_config,
    websocket_signal::{self, RelayRequirement, RuntimeHealthSnapshot},
};
use once_cell::sync::Lazy;
use serde_derive::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::RwLock,
};

static POOL: Lazy<RwLock<RelayPoolState>> = Lazy::new(|| RwLock::new(RelayPoolState::default()));

#[derive(Clone, Default)]
struct RelayPoolState {
    generation: u64,
    configured: Vec<String>,
    native_online: Vec<String>,
    native_observed_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct NativeRuntimeStatus {
    pub(crate) state: String,
    pub(crate) observed_at: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct WebSocketRuntimeStatus {
    pub(crate) configured: bool,
    pub(crate) url: Option<String>,
    pub(crate) state: String,
    pub(crate) last_probe_at: Option<String>,
    pub(crate) observed_at: Option<String>,
    pub(crate) observed_at_unix_ms: Option<u64>,
    pub(crate) age_seconds: Option<u64>,
    pub(crate) stale: bool,
    pub(crate) latency_ms: Option<u64>,
    pub(crate) telemetry_schema: Option<u32>,
    pub(crate) process_instance_id: Option<String>,
    pub(crate) telemetry_sequence: Option<u64>,
    pub(crate) uptime_seconds: Option<u64>,
    pub(crate) telemetry_restarts: u64,
    pub(crate) last_restart_at: Option<String>,
    pub(crate) load_basis_points: Option<u32>,
    pub(crate) active_sessions: Option<u32>,
    pub(crate) pending_pairs: Option<u32>,
    pub(crate) capacity_sessions: Option<u32>,
    pub(crate) bandwidth_bps: Option<u64>,
    pub(crate) bandwidth_ema_alpha_basis_points: Option<u32>,
    pub(crate) capacity_bandwidth_bps: Option<u64>,
    pub(crate) draining: Option<bool>,
    pub(crate) admission_open: Option<bool>,
    pub(crate) admission_rejections: Option<u64>,
    pub(crate) probe_malformed: Option<u64>,
    pub(crate) probe_unsupported: Option<u64>,
    pub(crate) probe_rate_limited: Option<u64>,
    pub(crate) probe_successful: Option<u64>,
    pub(crate) telemetry_auth_failures: Option<u64>,
    pub(crate) error_code: Option<String>,
    pub(crate) error_message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RelayCapabilities {
    pub(crate) relay_probe_protocol: Option<u32>,
    pub(crate) relay_load_protocol: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RelayRuntimeView {
    pub(crate) id: String,
    pub(crate) version: Option<String>,
    pub(crate) capabilities: RelayCapabilities,
    pub(crate) quality_candidate: bool,
    pub(crate) configured_order: usize,
    pub(crate) native: NativeRuntimeStatus,
    pub(crate) websocket: WebSocketRuntimeStatus,
    pub(crate) eligible_for: Vec<String>,
    pub(crate) readiness: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) meter: Option<Value>,
    pub(crate) referenced_by_rules: Vec<String>,
}

#[derive(Clone, Serialize)]
pub(crate) struct RelayRuntimeSnapshot {
    pub(crate) config_generation: u64,
    pub(crate) health_snapshot_id: String,
    pub(crate) relays: Vec<RelayRuntimeView>,
    pub(crate) quality: relay_quality::RuntimeSnapshot,
    pub(crate) fast_relay: fast_relay::RuntimeSnapshot,
    pub(crate) profile_activation: profile_activation::RuntimeSnapshot,
    pub(crate) warning: String,
    #[serde(skip)]
    relay_pool_generation: u64,
    #[serde(skip)]
    pub(crate) geo: GeoRuntimeSnapshot,
    #[serde(skip)]
    pub(crate) fleet: crate::fleet::Pool,
}

#[derive(Debug)]
pub(crate) struct SimulationError {
    pub(crate) code: &'static str,
    pub(crate) detail: String,
    pub(crate) retryable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SimulationRequest {
    client_a: ClientEndpoint,
    client_b: ClientEndpoint,
    transport: String,
    #[serde(rename = "explain", default = "default_true")]
    _explain: bool,
    #[serde(default)]
    expected_config_generation: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientEndpoint {
    ip: String,
}

impl RelayRuntimeView {
    // Reachability remains visible even when this HBBR rejects new pairs.
    fn admission_exclusion(&self) -> Option<&'static str> {
        if self.websocket.stale {
            None
        } else if self.websocket.draining == Some(true) {
            Some("draining")
        } else if self.websocket.admission_open == Some(false) {
            Some("admission_closed")
        } else {
            None
        }
    }
}

impl RelayRuntimeSnapshot {
    pub(crate) fn manages(&self, address: &str) -> bool {
        self.fleet.manages(address)
    }
    pub(crate) fn readiness(&self, auth: bool) -> Value {
        let mut found = false;
        let mut native = false;
        let mut wss = false;
        for relay in self.relays.iter().filter(|r| !self.manages(&r.id)) {
            found = true;
            if relay.admission_exclusion().is_none() {
                native |= relay.eligible_for.iter().any(|p| p == "native");
                wss |= relay.eligible_for.iter().any(|p| p == "wss") && !relay.websocket.stale;
            }
        }
        let hbbs = self.is_consistent() && auth;
        let reason = if !hbbs {
            "HBBS_NOT_READY"
        } else if !found {
            "NO_STATIC_RELAY"
        } else if !native {
            "PATH_FAILED"
        } else {
            "READY_LOCAL"
        };
        serde_json::json!({"source":"hbbs","observed_at":chrono::Utc::now().timestamp(),
            "hbbs":hbbs,"local_control":true,"static_native":found.then_some(native),
            "static_wss":found.then_some(wss),"reason":reason,"retryable":reason!="READY_LOCAL"})
    }
    pub(crate) fn is_consistent(&self) -> bool {
        self.relay_pool_generation == self.config_generation
    }

    pub(crate) fn eligible_relays(&self, requirement: RelayRequirement) -> Vec<String> {
        self.relays
            .iter()
            .filter(|relay| relay.admission_exclusion().is_none())
            .filter(|relay| match requirement {
                RelayRequirement::NativeOnly => relay
                    .eligible_for
                    .iter()
                    .any(|transport| transport == "native"),
                RelayRequirement::WebSocketOnly => relay
                    .eligible_for
                    .iter()
                    .any(|transport| transport == "wss"),
                RelayRequirement::Mixed | RelayRequirement::MixedControllerWs => relay
                    .eligible_for
                    .iter()
                    .any(|transport| transport == "mixed"),
            })
            .map(|relay| relay.id.clone())
            .collect()
    }

    pub(crate) fn configured_relays(&self) -> Vec<String> {
        self.relays.iter().map(|relay| relay.id.clone()).collect()
    }

    pub(crate) fn exclusion_reasons(
        &self,
        requirement: RelayRequirement,
    ) -> HashMap<String, String> {
        self.relays
            .iter()
            .filter_map(|relay| {
                self.exclusion_reason(&relay.id, requirement)
                    .map(|reason| (relay.id.to_ascii_lowercase(), reason))
            })
            .collect()
    }

    pub(crate) fn exclusion_reason(
        &self,
        relay_id: &str,
        requirement: RelayRequirement,
    ) -> Option<String> {
        let relay = self
            .relays
            .iter()
            .find(|relay| relay.id.eq_ignore_ascii_case(relay_id))?;
        if self.fleet.manages(relay_id) {
            return self.fleet.reason(relay_id, requirement).map(str::to_owned);
        }
        let native = relay.native.state == "online";
        let websocket = relay.websocket.state == "healthy";
        match requirement {
            RelayRequirement::NativeOnly if !native => Some("native_unavailable".to_owned()),
            RelayRequirement::WebSocketOnly if !relay.websocket.configured => {
                Some("wss_not_configured".to_owned())
            }
            RelayRequirement::WebSocketOnly if !websocket => Some("wss_unhealthy".to_owned()),
            RelayRequirement::Mixed | RelayRequirement::MixedControllerWs if !native => {
                Some("native_unavailable".to_owned())
            }
            RelayRequirement::Mixed | RelayRequirement::MixedControllerWs
                if !relay.websocket.configured =>
            {
                Some("wss_not_configured".to_owned())
            }
            RelayRequirement::Mixed | RelayRequirement::MixedControllerWs if !websocket => {
                Some("wss_unhealthy".to_owned())
            }
            _ => relay.admission_exclusion().map(str::to_owned),
        }
    }

    // Resolve ownership and rule membership once for live, quality and simulated selection.
    pub(crate) fn routing_pool(
        &self,
        a: IpAddr,
        b: IpAddr,
        req: RelayRequirement,
        browser: bool,
    ) -> Vec<String> {
        if let Some(routes) = crate::fleet::v2::select(self, a, b, req, browser, false) {
            return routes;
        }
        if !browser {
            if let Some(group) = self.fleet.choices(&self.geo, a, b, req) {
                return group.candidates;
            }
        }
        self.eligible_relays(req)
            .into_iter()
            .filter(|r| !self.fleet.manages(r))
            .collect()
    }

    pub(crate) fn select_geo(
        &self,
        client_a: IpAddr,
        client_b: IpAddr,
        eligible_relays: &[String],
        requirement: RelayRequirement,
    ) -> Option<GeoRelaySelection> {
        if eligible_relays
            .first()
            .is_some_and(|r| self.fleet.manages(r))
        {
            return self
                .fleet
                .choices(&self.geo, client_a, client_b, requirement);
        }
        geo_relay::select_relay_explained_from(
            &self.geo,
            client_a,
            client_b,
            eligible_relays,
            requirement,
        )
    }

    pub(crate) fn quality_candidates(
        &self,
        client_a: IpAddr,
        client_b: IpAddr,
        requirement: RelayRequirement,
        fallback: &str,
        maximum: usize,
    ) -> Vec<RelayRuntimeView> {
        // Managed quality uses signed liveness and the fleet feed. Never
        // label these as static relay-telemetry/v1 in the inventory.
        if let Some(group) = self
            .fleet
            .choices(&self.geo, client_a, client_b, requirement)
        {
            if !self.fleet.uses_quality(&group) || group.relay != fallback {
                return vec![];
            }
            return group
                .candidates
                .iter()
                .filter_map(|addr| self.relays.iter().find(|v| v.id == *addr).cloned())
                .take(maximum)
                .collect();
        }
        let eligible = self.routing_pool(client_a, client_b, requirement, false);
        let mut ordered = self
            .select_geo(client_a, client_b, &eligible, requirement)
            .map(|selection| selection.candidates)
            .unwrap_or_else(|| eligible.clone());
        bounded_quality_views(&self.relays, &mut ordered, fallback, maximum)
    }
}

fn bounded_quality_views(
    relays: &[RelayRuntimeView],
    ordered: &mut Vec<String>,
    fallback: &str,
    maximum: usize,
) -> Vec<RelayRuntimeView> {
    let fallback_is_quality_candidate = relays
        .iter()
        .find(|view| view.id.eq_ignore_ascii_case(fallback))
        .map(|view| view.quality_candidate)
        .unwrap_or(false);
    if fallback_is_quality_candidate {
        if let Some(index) = ordered
            .iter()
            .position(|relay| relay.eq_ignore_ascii_case(fallback))
        {
            ordered.rotate_left(index);
        }
    }
    ordered
        .iter()
        .filter_map(|relay| {
            relays
                .iter()
                .find(|view| view.id.eq_ignore_ascii_case(relay))
                .filter(|view| view.quality_candidate)
                .cloned()
        })
        .take(maximum)
        .collect()
}

pub(crate) fn install_static_pool(
    raw: &str,
    generation: u64,
) -> Result<(Vec<String>, Vec<String>), String> {
    let relays = starry_config::static_relay_list(raw)?;
    crate::fleet::check_static(&relays)?;
    let mut pool = POOL.write().map_err(|_| "Relay pool unavailable")?;
    // Preserve already confirmed members during unrelated reloads. An edit
    // cannot turn an offline or newly added endpoint into an eligible Relay.
    let retained: HashSet<_> = pool
        .native_online
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let online: Vec<_> = relays
        .iter()
        .filter(|s| retained.contains(&s.to_ascii_lowercase()))
        .cloned()
        .collect();
    pool.configured.clone_from(&relays);
    pool.native_online.clone_from(&online);
    pool.generation = generation;
    Ok((relays, online))
}

pub(crate) fn update_native_online(relays: &[String]) {
    if let Ok(mut pool) = POOL.write() {
        pool.native_online = relays.to_vec();
        pool.native_observed_at = Some(now());
    }
}

pub(crate) fn static_pool() -> Vec<String> {
    POOL.read().expect("relay pool lock").configured.clone()
}

pub(crate) fn snapshot() -> RelayRuntimeSnapshot {
    let active = starry_config::active_snapshot();
    let pool = POOL.read().map(|pool| pool.clone()).unwrap_or_default();
    let max_telemetry_age_seconds = active
        .config
        .as_ref()
        .map(|config| config.relay_quality.max_telemetry_age_seconds)
        .unwrap_or_else(|| starry_config::RelayQualityConfig::default().max_telemetry_age_seconds);
    let health = websocket_signal::health_runtime_snapshot(max_telemetry_age_seconds);
    let geo = geo_relay::runtime_snapshot();
    build_snapshot(active, pool, health, geo)
}

pub(crate) fn simulate(
    params: Value,
    rotation_snapshot: usize,
) -> Result<AllocationTrace, SimulationError> {
    let request: SimulationRequest =
        serde_json::from_value(params).map_err(|err| SimulationError {
            code: "REQUEST_INVALID",
            detail: format!("invalid allocation simulation request: {err}"),
            retryable: false,
        })?;
    let client_a = request
        .client_a
        .ip
        .parse::<IpAddr>()
        .map_err(|_| SimulationError {
            code: "IP_INVALID",
            detail: "client_a.ip is not a valid IPv4 or IPv6 address".to_owned(),
            retryable: false,
        })?;
    let client_b = request
        .client_b
        .ip
        .parse::<IpAddr>()
        .map_err(|_| SimulationError {
            code: "IP_INVALID",
            detail: "client_b.ip is not a valid IPv4 or IPv6 address".to_owned(),
            retryable: false,
        })?;
    let requirement =
        RelayRequirement::parse(Some(&request.transport)).ok_or_else(|| SimulationError {
            code: "TRANSPORT_INVALID",
            detail: "transport must be native, wss, or mixed".to_owned(),
            retryable: false,
        })?;
    let snapshot = snapshot();
    if !snapshot.is_consistent() {
        return Err(SimulationError {
            code: "STARRY_NOT_READY",
            detail: "Relay pool and active configuration generations are not synchronized"
                .to_owned(),
            retryable: true,
        });
    }
    if let Some(expected) = request.expected_config_generation {
        if expected != snapshot.config_generation {
            return Err(SimulationError {
                code: "PLAN_STALE",
                detail: format!(
                    "expected configuration generation {expected}, active generation is {}",
                    snapshot.config_generation
                ),
                retryable: false,
            });
        }
    }
    let configured = snapshot.configured_relays();
    let eligible = snapshot.routing_pool(client_a, client_b, requirement, false);
    let matched_rule = snapshot
        .select_geo(client_a, client_b, &eligible, requirement)
        .map(|selection| MatchedRule {
            name: selection.rule_name,
            index: selection.rule_index,
            direction: selection.direction.to_owned(),
            relay_id: selection.relay,
        });
    let mut exclusion_reasons = snapshot.exclusion_reasons(requirement);
    for relay in configured.iter().filter(|r| !eligible.contains(r)) {
        let reason = if snapshot.fleet.manages(relay) {
            "outside_fleet_group"
        } else {
            "static_fallback"
        };
        exclusion_reasons
            .entry(relay.to_ascii_lowercase())
            .or_insert_with(|| reason.to_owned());
    }
    let mut trace = allocation_explain::explain_relay_selection(
        &configured,
        &eligible,
        matched_rule,
        rotation_snapshot,
        snapshot.config_generation,
        snapshot.health_snapshot_id,
        &exclusion_reasons,
    );
    if snapshot.fleet.has_countries() && !snapshot.geo.country_available() {
        trace
            .warnings
            .push("Fleet country MMDB unavailable. Using catch-all.".into());
    }
    Ok(trace)
}

fn build_snapshot(
    active: starry_config::ActiveConfigSnapshot,
    pool: RelayPoolState,
    health: RuntimeHealthSnapshot,
    geo: GeoRuntimeSnapshot,
) -> RelayRuntimeSnapshot {
    let observed_at = now();
    let native_observed_at = pool
        .native_observed_at
        .clone()
        .unwrap_or_else(|| observed_at.clone());
    let native_online: HashSet<String> = pool
        .native_online
        .iter()
        .map(|relay| relay.to_ascii_lowercase())
        .collect();
    let websocket_signal_enabled = active
        .config
        .as_ref()
        .map(|config| config.websocket_signal.enabled)
        .unwrap_or(false);
    let legacy_fallback_relays: HashSet<String> = active
        .config
        .as_ref()
        .map(|config| {
            config
                .relay_quality
                .legacy_fallback_relays
                .iter()
                .map(|relay| relay.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let mut rule_references: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(config) = active.config.as_ref() {
        for rule in &config.geo.rules {
            for relay in &rule.relays {
                rule_references
                    .entry(relay.to_ascii_lowercase())
                    .or_default()
                    .push(rule.name.clone());
            }
        }
    }

    let mut relays: Vec<RelayRuntimeView> = pool
        .configured
        .iter()
        .enumerate()
        .map(|(configured_order, relay)| {
            let native = native_online.contains(&relay.to_ascii_lowercase());
            let endpoint = health.endpoint(relay);
            let websocket_configured = endpoint.is_some();
            let websocket_healthy = websocket_signal_enabled && health.is_healthy(relay);
            let explicitly_legacy = legacy_fallback_relays.contains(&relay.to_ascii_lowercase());
            let relay_probe_protocol = endpoint.and_then(|endpoint| endpoint.relay_probe_protocol);
            let relay_load_protocol = endpoint.and_then(|endpoint| endpoint.relay_load_protocol);
            let quality_candidate = !explicitly_legacy
                && endpoint
                    .map(|endpoint| {
                        endpoint.state == "healthy"
                            && endpoint.relay_probe_protocol.unwrap_or_default() >= 1
                            && endpoint.relay_load_protocol.unwrap_or_default() >= 1
                            && !endpoint.stale
                            && endpoint.load.is_some()
                    })
                    .unwrap_or(false);
            let websocket_state = if !health.enabled {
                "disabled"
            } else if !health.is_ready() || endpoint.is_none() {
                "unknown"
            } else {
                endpoint.map(|endpoint| endpoint.state).unwrap_or("unknown")
            };
            let mut eligible_for = Vec::new();
            if native {
                eligible_for.push("native".to_owned());
            }
            if websocket_healthy {
                eligible_for.push("wss".to_owned());
            }
            if native && websocket_healthy {
                eligible_for.push("mixed".to_owned());
            }
            let mut view = RelayRuntimeView {
                id: relay.clone(),
                version: endpoint.and_then(|endpoint| endpoint.version.clone()),
                capabilities: RelayCapabilities {
                    relay_probe_protocol,
                    relay_load_protocol,
                },
                quality_candidate,
                configured_order,
                native: NativeRuntimeStatus {
                    state: if native { "online" } else { "offline" }.to_owned(),
                    observed_at: native_observed_at.clone(),
                },
                websocket: WebSocketRuntimeStatus {
                    configured: websocket_configured,
                    url: endpoint.map(|endpoint| public_probe_url(&endpoint.url)),
                    state: websocket_state.to_owned(),
                    last_probe_at: endpoint.and_then(|endpoint| endpoint.last_probe_at.clone()),
                    observed_at: endpoint.and_then(|endpoint| endpoint.observed_at.clone()),
                    observed_at_unix_ms: endpoint.and_then(|endpoint| endpoint.observed_at_unix_ms),
                    age_seconds: endpoint.and_then(|endpoint| endpoint.age_seconds),
                    stale: endpoint.map(|endpoint| endpoint.stale).unwrap_or(true),
                    latency_ms: endpoint.and_then(|endpoint| endpoint.latency_ms),
                    telemetry_schema: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.telemetry_schema),
                    process_instance_id: endpoint
                        .and_then(|endpoint| endpoint.telemetry_instance_id.clone()),
                    telemetry_sequence: endpoint.and_then(|endpoint| endpoint.telemetry_sequence),
                    uptime_seconds: endpoint.and_then(|endpoint| endpoint.telemetry_uptime_seconds),
                    telemetry_restarts: endpoint
                        .map(|endpoint| endpoint.telemetry_restarts)
                        .unwrap_or_default(),
                    last_restart_at: endpoint.and_then(|endpoint| endpoint.last_restart_at.clone()),
                    load_basis_points: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.load_basis_points),
                    active_sessions: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.active_sessions),
                    pending_pairs: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.pending_pairs),
                    capacity_sessions: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.capacity_sessions),
                    bandwidth_bps: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.bandwidth_bps),
                    bandwidth_ema_alpha_basis_points: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.bandwidth_ema_alpha_basis_points),
                    capacity_bandwidth_bps: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.capacity_bandwidth_bps),
                    draining: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.draining),
                    admission_open: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.admission_open),
                    admission_rejections: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.admission_rejections),
                    probe_malformed: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.probe_malformed),
                    probe_unsupported: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.probe_unsupported),
                    probe_rate_limited: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.probe_rate_limited),
                    probe_successful: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.probe_successful),
                    telemetry_auth_failures: endpoint
                        .and_then(|endpoint| endpoint.load.as_ref())
                        .map(|load| load.telemetry_auth_failures),
                    error_code: endpoint.and_then(|endpoint| endpoint.error_code.clone()),
                    error_message: endpoint.and_then(|endpoint| endpoint.error_message.clone()),
                },
                readiness: Value::Null,
                meter: endpoint.filter(|e| !e.stale && e.state=="healthy" && e.error_code.is_none())
                    .and_then(|e| e.load.as_ref()).and_then(|l| {
                        let m = l.static_meter?;
                        Some(serde_json::json!({"source":"static","range":"process",
                            "sampled_at_unix_ms":l.observed_at_unix_ms, "rx_bytes":m.rx_bytes,"tx_bytes":m.tx_bytes}))
                    }),
                eligible_for,
                referenced_by_rules: rule_references
                    .remove(&relay.to_ascii_lowercase())
                    .unwrap_or_default(),
            };
            let w=&view.websocket;
            let reason=if w.stale && w.configured {"STALE"} else if w.draining==Some(true) {"DRAINING"}
                else if w.active_sessions.zip(w.capacity_sessions).is_some_and(|(n,max)|n>=max) {"FULL"}
                else if view.admission_exclusion().is_some() {"ADMISSION_CLOSED"}
                else if !native || (w.configured && !websocket_healthy) {"PATH_FAILED"} else {"READY_LOCAL"};
            view.readiness=serde_json::json!({"source":"static","reason":reason,"retryable":reason!="READY_LOCAL",
                "sampled_at_unix_ms":w.observed_at_unix_ms,"native":native,"wss":w.configured.then_some(websocket_healthy),
                "admitted":view.admission_exclusion().is_none()});
            view.quality_candidate &= view.admission_exclusion().is_none();
            view
        })
        .collect();

    let fleet = crate::fleet::pool();
    fleet.append_to(&mut relays);
    let missing_db = fleet.has_countries() && !geo.country_available();
    let mut warning =
        "Relay probes do not prove a complete two-client remote-control session.".to_owned();
    if missing_db {
        warning.push_str(" Fleet country MMDB unavailable. Using catch-all.");
    }
    RelayRuntimeSnapshot {
        config_generation: active.generation,
        health_snapshot_id: if fleet.serial == 0 {
            format!("health-{}", health.snapshot_id)
        } else {
            format!("health-{}-fleet-{}", health.snapshot_id, fleet.serial)
        },
        fleet,
        relays,
        quality: relay_quality::runtime_snapshot(),
        fast_relay: fast_relay::runtime_snapshot(),
        profile_activation: profile_activation::runtime_snapshot(),
        warning,
        relay_pool_generation: pool.generation,
        geo,
    }
}

fn public_probe_url(telemetry_url: &str) -> String {
    telemetry_url
        .strip_suffix("/ws/telemetry")
        .map(|prefix| format!("{prefix}/ws/relay"))
        .unwrap_or_else(|| telemetry_url.to_owned())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    #[test]
    fn static_pool_reload_never_guesses_native_eligibility() {
        let _guard = TEST_LOCK.lock().unwrap();
        let addresses = ["kept", "offline", "removed"].map(String::from);
        install_static_pool(&addresses.join(","), 0).unwrap();
        update_native_online(&["kept".to_owned(), "removed".to_owned()]);
        assert!(install_static_pool("kept,broken:2111x", 1).is_err());
        assert_eq!(static_pool(), addresses);
        assert_eq!(
            snapshot().eligible_relays(RelayRequirement::NativeOnly),
            ["kept", "removed"]
        );
        let next = ["new", "offline", "kept"].map(String::from);
        install_static_pool(&next.join(","), 0).unwrap();
        assert_eq!(static_pool(), next);
        assert_eq!(
            snapshot().eligible_relays(RelayRequirement::NativeOnly),
            ["kept"]
        );
        update_native_online(&["new".to_owned(), "kept".to_owned()]);
        assert_eq!(
            snapshot().eligible_relays(RelayRequirement::NativeOnly),
            ["new", "kept"]
        );
        install_static_pool("", 0).unwrap();
        install_static_pool(&next.join(","), 0).unwrap();
        assert!(snapshot()
            .eligible_relays(RelayRequirement::NativeOnly)
            .is_empty());
    }

    #[test]
    fn inventory_preserves_order_and_explains_native_exclusion() {
        let _guard = TEST_LOCK.lock().unwrap();
        install_static_pool("relay-a,relay-b", 0).unwrap();
        update_native_online(&["relay-b".to_owned()]);
        let snapshot = snapshot();
        assert_eq!(snapshot.relays[0].configured_order, 0);
        assert_eq!(snapshot.relays[1].configured_order, 1);
        assert_eq!(
            snapshot.exclusion_reason("relay-a", RelayRequirement::NativeOnly),
            Some("native_unavailable".to_owned())
        );
        assert_eq!(
            snapshot.eligible_relays(RelayRequirement::NativeOnly),
            ["relay-b"]
        );
    }

    fn test_relay(id: &str, quality_candidate: bool) -> RelayRuntimeView {
        RelayRuntimeView {
            id: id.to_owned(),
            version: quality_candidate.then(|| "1.1.16-patch-v1.3.0".to_owned()),
            capabilities: RelayCapabilities {
                relay_probe_protocol: quality_candidate.then_some(1),
                relay_load_protocol: quality_candidate.then_some(1),
            },
            quality_candidate,
            configured_order: 0,
            native: NativeRuntimeStatus {
                state: "online".to_owned(),
                observed_at: "2026-08-31T00:00:00.000Z".to_owned(),
            },
            websocket: WebSocketRuntimeStatus {
                configured: quality_candidate,
                url: quality_candidate.then(|| format!("wss://{id}/ws/relay")),
                state: if quality_candidate {
                    "healthy"
                } else {
                    "unknown"
                }
                .to_owned(),
                last_probe_at: None,
                observed_at: None,
                observed_at_unix_ms: None,
                age_seconds: None,
                stale: !quality_candidate,
                latency_ms: quality_candidate.then_some(10),
                load_basis_points: quality_candidate.then_some(100),
                active_sessions: quality_candidate.then_some(1),
                capacity_sessions: quality_candidate.then_some(100),
                bandwidth_bps: quality_candidate.then_some(1),
                capacity_bandwidth_bps: quality_candidate.then_some(100),
                error_code: None,
                ..Default::default()
            },
            eligible_for: vec!["native".to_owned()],
            readiness: Value::Null,
            meter: None,
            referenced_by_rules: Vec::new(),
        }
    }

    #[test]
    fn fresh_refusal_filters_every_transport_without_changing_reachability() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut pool = snapshot();
        let mut a = test_relay("a", true);
        a.eligible_for = vec!["native".into(), "wss".into(), "mixed".into()];
        a.websocket.admission_open = Some(false);
        let mut b = a.clone();
        b.id = "b".into();
        b.websocket.admission_open = Some(true);
        pool.relays = vec![a, b];
        for transport in [
            RelayRequirement::NativeOnly,
            RelayRequirement::WebSocketOnly,
            RelayRequirement::Mixed,
        ] {
            pool.relays[0].websocket.stale = false;
            pool.relays[0].websocket.draining = Some(false);
            assert_eq!(pool.eligible_relays(transport), ["b"]);
            assert_eq!(
                pool.exclusion_reason("a", transport).as_deref(),
                Some("admission_closed")
            );
            pool.relays[0].websocket.draining = Some(true);
            assert_eq!(
                pool.exclusion_reason("a", transport).as_deref(),
                Some("draining")
            );
            pool.relays[0].websocket.stale = true;
            assert_eq!(pool.eligible_relays(transport), ["a", "b"]);
            assert_eq!(pool.exclusion_reason("a", transport), None);
        }
    }

    #[test]
    fn legacy_geo_entries_do_not_consume_quality_candidate_limit() {
        let relays = vec![
            test_relay("legacy-a:21117", false),
            test_relay("legacy-b:21117", false),
            test_relay("legacy-c:21117", false),
            test_relay("quality-d:21117", true),
            test_relay("quality-e:21117", true),
        ];
        let mut ordered = relays.iter().map(|relay| relay.id.clone()).collect();
        let selected = bounded_quality_views(&relays, &mut ordered, "legacy-a:21117", 3);
        assert_eq!(
            selected
                .iter()
                .map(|relay| relay.id.as_str())
                .collect::<Vec<_>>(),
            ["quality-d:21117", "quality-e:21117"]
        );
    }
}
