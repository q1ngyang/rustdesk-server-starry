//! Independent leased Relay inventory. No authority over the static v4 file.
use crate::{
    geo_relay::{GeoRelaySelection, GeoRuntimeSnapshot},
    local_control,
    relay_observer::{
        NativeRuntimeStatus, RelayCapabilities, RelayRuntimeView, WebSocketRuntimeStatus,
    },
    websocket_signal::RelayRequirement,
};
use hbb_common::{
    log,
    tokio::{self, sync::Notify},
};
use serde_derive::{Deserialize, Serialize};
use serde_json::{json, Value};
use sodiumoxide::crypto::sign;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{OnceLock, RwLock},
    time::{Duration, Instant},
};
use uuid::Uuid;
pub(crate) mod capacity;
mod probe;
#[cfg(test)]
mod tests;
pub(crate) mod v2;

const MAX_MEMBERS: usize = 256;
const FRESH: Duration = Duration::from_secs(45);
static CENTER: OnceLock<Center> = OnceLock::new();
// Serializes pool ownership changes, including static reloads.
pub(crate) static TRANSACTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub(crate) center_id: String,
    revision: u64,
    sent_at: i64,
    lease_seconds: u32,
    members: Vec<Member>,
    #[serde(default)]
    geo: Option<Vec<Rule>>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Member {
    id: String,
    generation: u64,
    address: String,
    wss_url: String,
    public_key: String,
    weight: u32,
    checking: bool,
    available: bool,
    sessions: u32,
    bandwidth_bps: u64,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Rule {
    name: String,
    countries: Vec<String>,
    nodes: Vec<String>,
    strategy: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v2: Option<v2::Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_ack: Option<Value>,
    current: Option<Snapshot>,
    // A deleted / superseded generation must never be resurrected.
    retired: BTreeMap<String, u64>,
    retired_addresses: HashSet<String>,
    #[serde(default)]
    retired_keys: HashSet<String>,
    server_key: String,
}

#[derive(Clone)]
struct Observation {
    at: Instant,
    wall: i64,
    native: probe::PathState,
    wss: Option<probe::PathState>,
}
#[derive(Default)]
struct Live {
    data: Journal,
    deadline: Option<Instant>,
    health: HashMap<String, Observation>,
    checks: HashMap<String, capacity::Checks>,
    serial: u64,
}

struct Center {
    signing: sign::SecretKey,
    live: RwLock<Live>,
    path: PathBuf,
    wake: Notify,
    _file: File,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| !id.is_nil() && id.to_string() == s)
}

fn canonical(raw: &str) -> String {
    if let Ok(sa) = raw.parse::<std::net::SocketAddr>() {
        return sa.to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains(':') {
        lower
    } else {
        format!("{lower}:21117")
    }
}

impl Member {
    fn same_identity(&self, other: &Self) -> bool {
        self.id == other.id
            && self.generation == other.generation
            && self.public_key == other.public_key
            && self.address == other.address
            && self.wss_url == other.wss_url
    }

    fn key(&self) -> Option<sign::PublicKey> {
        let bytes = base64::decode(&self.public_key).ok()?;
        if self.public_key != base64::encode(&bytes) {
            return None;
        }
        sign::PublicKey::from_slice(&bytes)
    }
}

type Error = (&'static str, &'static str);
const CONFLICT: Error = (
    "FLEET_CONFLICT",
    "Conflicting center, revision, generation or relay ownership.",
);
const INVALID: Error = ("FLEET_INVALID", "Invalid fleet/v1 snapshot.");
const UNAVAILABLE: Error = (
    "FLEET_UNAVAILABLE",
    "The persistent HBBS fleet store is unavailable.",
);

impl Snapshot {
    fn rules(&self) -> &[Rule] {
        self.geo.as_deref().unwrap_or_default()
    }

    fn validate(&self, static_pool: &[String], wall: i64) -> Result<(), Error> {
        if !uuid(&self.center_id)
            || self.members.len() > MAX_MEMBERS
            || self.lease_seconds == 0
            || self.lease_seconds > 90
            || self.sent_at > wall + 5000
            || self.expires() <= wall
            || self.rules().len() > 256
        {
            return Err(INVALID);
        }
        let mut ids = HashSet::new();
        let mut addresses = HashSet::new();
        let mut keys = HashSet::new();
        let mut paths = HashSet::new();
        let owned: HashSet<_> = static_pool.iter().map(|s| canonical(s)).collect();
        for m in &self.members {
            let address = canonical(&m.address);
            if owned.contains(&address) {
                return Err(CONFLICT);
            }
            let Ok(hp) = m.address.parse::<http::uri::Authority>() else {
                return Err(INVALID);
            };
            if !uuid(&m.id)
                || m.generation == 0
                || !(1..=100).contains(&m.weight)
                || m.checking && m.available
                || !ids.insert(m.id.as_str())
                || !addresses.insert(address)
                || !keys.insert(&m.public_key)
                || hp.port_u16().unwrap_or(0) == 0
                || hp.host().is_empty()
                || m.address.contains('@')
                || m.address.len() > 261
                || m.key().is_none()
            {
                return Err(INVALID);
            }
            if !m.wss_url.is_empty() {
                let u = url::Url::parse(&m.wss_url).map_err(|_| INVALID)?;
                if u.scheme() != "wss"
                    || !u.has_host()
                    || u.path() != "/ws/relay"
                    || u.query().is_some()
                    || u.fragment().is_some()
                    || !u.username().is_empty()
                    || u.password().is_some()
                    || !paths.insert(u)
                {
                    return Err(INVALID);
                }
            }
        }
        let mut names = HashSet::new();
        let mut countries = HashSet::new();
        for (i, r) in self.rules().iter().enumerate() {
            let mut members = HashSet::new();
            // Repair may temporarily remove a referenced node from members. Never
            // redirect such a reference to another generation by address.
            if r.name.is_empty()
                || r.name.len() > 80
                || r.name.chars().any(char::is_control)
                || !names.insert(&r.name)
                || (r.countries.is_empty() != (i + 1 == self.rules().len()))
                || !matches!(r.strategy.as_str(), "priority" | "weighted" | "quality")
                || r.countries.iter().any(|c| {
                    c.len() != 2
                        || !c.bytes().all(|x| x.is_ascii_uppercase())
                        || !countries.insert(c)
                })
                || r.nodes.len() > MAX_MEMBERS
                || r.nodes.iter().any(|id| !uuid(id) || !members.insert(id))
            {
                return Err(INVALID);
            }
        }
        Ok(())
    }
    fn expires(&self) -> i64 {
        self.sent_at
            .saturating_add(1000 * i64::from(self.lease_seconds))
    }
    fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }
}

impl Journal {
    fn advance(&self, next: Snapshot) -> Result<Self, Error> {
        let mut new = self.clone();
        if let Some(old) = &self.current {
            if old.center_id != next.center_id
                || next.revision < old.revision
                || next.sent_at <= old.sent_at
            {
                return Err(CONFLICT);
            }
            if next.revision == old.revision
                && (next.rules() != old.rules()
                    || next.members.len() != old.members.len()
                    || old.members.iter().any(|m| {
                        next.member(&m.id).is_none_or(|n| {
                            !n.same_identity(m) || n.weight != m.weight || n.checking != m.checking
                        })
                    }))
            {
                return Err(CONFLICT);
            }
            for m in &old.members {
                let n = next.member(&m.id);
                if n.is_some_and(|n| m.same_identity(n)) {
                    continue;
                }
                if n.is_some_and(|n| n.generation <= m.generation || n.public_key == m.public_key) {
                    return Err(CONFLICT);
                }
                new.retired.insert(m.id.clone(), m.generation);
                new.retired_keys.insert(m.public_key.clone());
                new.retired_addresses.insert(canonical(&m.address));
            }
        }
        for m in &next.members {
            if new.retired.get(&m.id).is_some_and(|&g| g >= m.generation)
                || new.retired_keys.contains(&m.public_key)
            {
                return Err(CONFLICT);
            }
        }
        new.current = Some(next);
        Ok(new)
    }
}

fn persist(path: &Path, record: &Journal) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let tmp = parent.join(format!(".fleet-{}.tmp", Uuid::new_v4()));
    let mut opt = OpenOptions::new();
    opt.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    let mut f = opt.open(&tmp)?;
    let result = (|| {
        let body = serde_json::to_vec(record)?;
        f.write_all(&body)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()?;
        if fs::read(path)? != body {
            return Err(io::Error::other("fleet readback mismatch"));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn initialize(
    sk: Option<&sign::SecretKey>,
    static_pool: &[String],
) -> Result<(), String> {
    let Some(path) = std::env::var_os("STARRY_FLEET_STATE_FILE").map(PathBuf::from) else {
        return Ok(());
    };
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("STARRY_FLEET_STATE_FILE must name an absolute file".into());
    }
    let key = base64::encode(
        sk.ok_or("Fleet requires the persistent HBBS signing identity")?
            .public_key()
            .as_ref(),
    );
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_added_extension("lock"))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "Fleet state is in use")?;
    let mut data: Journal = match fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .map_err(|_| "Invalid fleet state, restore the matching backup")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Journal::default(),
        Err(e) => return Err(e.to_string()),
    };
    if !data.server_key.is_empty() && key != data.server_key {
        return Err("Fleet server identity mismatch".into());
    }
    data.server_key = key;
    if !disjoint(&data, static_pool) {
        return Err("Managed relay overlaps static pool".into());
    }
    // On restart keep revision and revocations but require a fresh signed sync
    // and new path proofs before admitting traffic.
    CENTER
        .set(Center {
            signing: sk.unwrap().clone(),
            live: RwLock::new(Live {
                data,
                ..Live::default()
            }),
            path,
            wake: Notify::new(),
            _file: file,
        })
        .map_err(|_| "Fleet already configured")?;
    tokio::spawn(probe::run(CENTER.get().unwrap()));
    log::info!("fleet/v1 ready, awaiting fresh sync");
    Ok(())
}
fn disjoint(j: &Journal, relays: &[String]) -> bool {
    j.current.as_ref().is_none_or(|s| {
        !s.members
            .iter()
            .any(|m| relays.iter().any(|r| canonical(r) == canonical(&m.address)))
    })
}
pub(crate) fn check_static(relays: &[String]) -> Result<(), String> {
    if let Some(c) = CENTER.get() {
        if !disjoint(
            &c.live.read().map_err(|_| "Fleet unavailable")?.data,
            relays,
        ) {
            return Err("Relay owned by managed pool".into());
        }
    }
    Ok(())
}

pub(crate) async fn sync(request_id: String, params: Value) -> local_control::Response {
    let _guard = TRANSACTION.lock().await;
    let applied = (|| {
        let c = CENTER.get().ok_or(UNAVAILABLE)?;
        let next: Snapshot = serde_json::from_value(params).map_err(|_| INVALID)?;
        let wall = now();
        let static_pool = relay_observer_pool();
        next.validate(&static_pool, wall)?;
        let mut live = c.live.write().map_err(|_| UNAVAILABLE)?;
        if live.data.v2.is_some() {
            return Err(("DOWNGRADE_BLOCKED", "Fleet v2 is active."));
        }
        let candidate = live.data.advance(next.clone())?;
        if persist(&c.path, &candidate).is_err() {
            live.deadline = None;
            return Err(UNAVAILABLE);
        }
        let ttl = next.expires().saturating_sub(now()).clamp(0, 90_000) as u64;
        live.deadline = Some(Instant::now() + Duration::from_millis(ttl));
        live.retain_members(&next);
        live.data = candidate;
        live.serial = live.serial.wrapping_add(1);
        let mut probes = Vec::new();
        for m in next.members.iter().filter(|m| m.checking) {
            if let Some(o) = live.health.get(&m.id).filter(|o| o.at.elapsed() < FRESH) {
                let mut checks = vec![o.native.check("native")];
                if let Some(p) = &o.wss {
                    checks.push(p.check("wss"))
                }
                probes.push(json!({"id":m.id,"generation":m.generation,"checks":checks}));
            }
        }
        c.wake.notify_one();
        Ok(
            json!({"center_id":next.center_id,"revision":next.revision,"applied":true,"server_key":live.data.server_key,"probes":probes}),
        )
    })();
    match applied {
        Ok(value) => local_control::Response::success(request_id, value),
        Err((code, detail)) => {
            local_control::Response::error(request_id, code, detail, code == UNAVAILABLE.0)
        }
    }
}
fn relay_observer_pool() -> Vec<String> {
    crate::relay_observer::static_pool()
}

impl Live {
    fn retain_members(&mut self, next: &Snapshot) {
        let Live {
            health,
            checks,
            data,
            ..
        } = self;
        health.retain(|id, _| {
            data.current
                .as_ref()
                .and_then(|s| s.member(id))
                .is_some_and(|m| next.member(id).is_some_and(|n| m.same_identity(n)))
        });
        checks.retain(|id, _| health.contains_key(id));
    }

    fn current(&self) -> Option<&Snapshot> {
        let s = self.data.current.as_ref()?;
        (self.deadline? > Instant::now() && s.expires() > now()).then_some(s)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Pool {
    v2: Option<v2::Config>,
    snapshot: Option<Snapshot>,
    outcomes: HashMap<String, Status>,
    pub(crate) serial: u64,
}
#[derive(Clone)]
struct Status {
    observation: Option<Observation>,
    excluded: Option<&'static str>,
}

impl Status {
    fn reason(&self, req: RelayRequirement) -> Option<&'static str> {
        if let Some(reason) = self.excluded {
            return Some(reason);
        }
        let Some(obs) = self.observation.as_ref() else {
            return Some("fleet_probe_missing");
        };
        if obs.at.elapsed() >= FRESH {
            return Some("fleet_probe_stale");
        }
        if req != RelayRequirement::WebSocketOnly {
            if obs.native.error.is_some() {
                return Some("native_unavailable");
            }
            if !obs.native.admission {
                return Some("admission_closed");
            }
        }
        if req != RelayRequirement::NativeOnly {
            let Some(w) = obs.wss else {
                return Some("wss_not_configured");
            };
            if w.error.is_some() {
                return Some("wss_unhealthy");
            }
            if !w.admission {
                return Some("admission_closed");
            }
        }
        None
    }
}
pub(crate) fn pool() -> Pool {
    let Some(l) = CENTER.get().and_then(|c| c.live.read().ok()) else {
        return Pool::default();
    };
    let Some(s) = l.data.current.as_ref() else {
        return Pool::default();
    };
    let mut p = Pool {
        snapshot: Some(s.clone()),
        v2: l.data.v2.clone(),
        serial: l.serial,
        ..Pool::default()
    };
    let expired = l.current().is_none();
    for m in &s.members {
        let excluded = if expired {
            Some("fleet_lease_expired")
        } else if m.checking {
            Some("fleet_checking")
        } else if !m.available {
            Some("fleet_unavailable")
        } else {
            None
        };
        p.outcomes.insert(
            m.address.clone(),
            Status {
                observation: l.health.get(&m.id).cloned(),
                excluded,
            },
        );
    }
    p
}

impl Pool {
    pub(crate) fn manages(&self, address: &str) -> bool {
        self.outcomes.contains_key(address)
            || self
                .outcomes
                .keys()
                .any(|s| canonical(s) == canonical(address))
    }
    pub(crate) fn reason(&self, address: &str, req: RelayRequirement) -> Option<&'static str> {
        self.outcomes
            .get(address)
            .or_else(|| {
                self.outcomes
                    .iter()
                    .find(|(s, _)| canonical(s) == canonical(address))
                    .map(|(_, status)| status)
            })?
            .reason(req)
    }
    pub(crate) fn append_to(&self, views: &mut Vec<RelayRuntimeView>) {
        let Some(s) = self.snapshot.as_ref() else {
            return;
        };
        for m in &s.members {
            let status = &self.outcomes[&m.address];
            let obs = status.observation.as_ref();
            let native = status.reason(RelayRequirement::NativeOnly).is_none();
            let ws = status.reason(RelayRequirement::WebSocketOnly).is_none();
            let mut eligible_for = Vec::new();
            if native {
                eligible_for.push("native".into())
            }
            if ws {
                eligible_for.push("wss".into())
            }
            if native && ws {
                eligible_for.push("mixed".into())
            }
            let stamp = obs
                .and_then(|o| chrono::DateTime::from_timestamp_millis(o.wall))
                .map(|dt| dt.to_rfc3339());
            let stale = obs.is_none_or(|o| o.at.elapsed() >= FRESH);
            let refs = s
                .rules()
                .iter()
                .filter(|r| r.nodes.contains(&m.id))
                .map(|r| format!("fleet/{}", r.name))
                .collect();
            let latency = obs.map(|o| o.wss.filter(|p| p.admission).unwrap_or(o.native).latency);
            views.push(RelayRuntimeView {
                id: m.address.clone(),
                version: None,
                configured_order: views.len(),
                capabilities: RelayCapabilities {
                    relay_probe_protocol: Some(1),
                    relay_load_protocol: Some(1),
                },
                // control/v1 reserves this flag for authenticated
                // relay-telemetry/v1 samples. Fleet reports are independent.
                quality_candidate: false,
                native: NativeRuntimeStatus {
                    state: if native { "online" } else { "offline" }.into(),
                    observed_at: stamp
                        .clone()
                        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
                },
                websocket: WebSocketRuntimeStatus {
                    configured: !m.wss_url.is_empty(),
                    url: (!m.wss_url.is_empty()).then(|| m.wss_url.clone()),
                    state: if m.wss_url.is_empty() {
                        "disabled"
                    } else if ws {
                        "healthy"
                    } else {
                        "unhealthy"
                    }
                    .into(),
                    observed_at: stamp.clone(),
                    last_probe_at: stamp,
                    observed_at_unix_ms: obs.map(|o| o.wall as u64),
                    age_seconds: obs.map(|o| o.at.elapsed().as_secs()),
                    stale,
                    latency_ms: latency,
                    active_sessions: (!stale).then_some(m.sessions),
                    bandwidth_bps: (!stale).then_some(m.bandwidth_bps),
                    admission_open: Some(native || ws),
                    error_code: status.excluded.map(str::to_owned),
                    ..Default::default()
                },
                meter: None,
                readiness: json!({"source":"hbbs","reason":
                    if status.excluded==Some("fleet_checking") {"PENDING_CENTER"}
                    else if stale || status.excluded==Some("fleet_lease_expired") {"STALE"}
                    else if status.excluded.is_some() {"UNAVAILABLE"}
                    else if !(native && (ws || m.wss_url.is_empty())) {"PATH_FAILED"}
                    else {"READY_LOCAL"},
                    "retryable": !native || (!m.wss_url.is_empty() && !ws),
                    "sampled_at_unix_ms":obs.map(|o|o.wall),
                    "native_reason":status.reason(RelayRequirement::NativeOnly),
                    "wss_reason":status.reason(RelayRequirement::WebSocketOnly),
                    "mixed_reason":status.reason(RelayRequirement::Mixed)}),
                eligible_for,
                referenced_by_rules: refs,
            });
        }
    }

    pub(crate) fn choices(
        &self,
        geo: &GeoRuntimeSnapshot,
        a: IpAddr,
        b: IpAddr,
        req: RelayRequirement,
    ) -> Option<GeoRelaySelection> {
        let s = self.snapshot.as_ref()?;
        let (a, b) = (a.to_canonical(), b.to_canonical());
        if self.active_v2() {
            return self.directed(geo, a, b, req);
        }
        let (ca, cb) = geo.countries(a, b);
        let rule = s.rules().iter().enumerate().find(|(_, r)| {
            r.countries.is_empty()
                || [ca.as_ref(), cb.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|c| r.countries.contains(c))
        });
        let (index, name, strategy, mut list) = if let Some((index, r)) = rule {
            (
                index,
                r.name.as_str(),
                r.strategy.as_str(),
                r.nodes
                    .iter()
                    .filter_map(|id| s.member(id))
                    .collect::<Vec<_>>(),
            )
        } else {
            (0, "default", "quality", s.members.iter().collect())
        };
        list.retain(|m| self.reason(&m.address, req).is_none());
        if list.is_empty() {
            return None;
        }
        match strategy {
            "weighted" => {
                // Stable affinity makes predictions repeatable for both ends of
                // a session. No shared counter is consumed by a simulation.
                use sha2::{Digest, Sha256};
                let (x, y) = if a < b { (a, b) } else { (b, a) };
                let hash = Sha256::digest(format!("{}|{name}|{x}|{y}", s.center_id).as_bytes());
                let mut bucket = u32::from_be_bytes(hash[..4].try_into().unwrap())
                    % list.iter().map(|m| m.weight).sum::<u32>();
                for i in 0..list.len() {
                    if bucket < list[i].weight {
                        list.rotate_left(i);
                        break;
                    }
                    bucket -= list[i].weight;
                }
            }
            "quality" => {
                let config = crate::starry_config::snapshot()
                    .map(|c| c.relay_quality.clone())
                    .unwrap_or_default();
                list.sort_by_cached_key(|m| {
                    let status = &self.outcomes[&m.address];
                    let latency = status.observation.as_ref().map_or(3000, |o| {
                        let n = o.native.latency;
                        match req {
                            RelayRequirement::NativeOnly => n,
                            RelayRequirement::WebSocketOnly => o.wss.map_or(3000, |w| w.latency),
                            RelayRequirement::Mixed | RelayRequirement::MixedControllerWs => {
                                n.max(o.wss.map_or(3000, |w| w.latency))
                            }
                        }
                    });
                    // No trusted capacity denominator in fleet/v1. Treat the
                    // normalized load as unknown, then use measured load for ties.
                    (
                        std::cmp::Reverse(crate::relay_quality::server_score(latency, &config)),
                        m.sessions,
                        m.bandwidth_bps,
                        latency,
                    )
                });
            }
            _ => {}
        }
        Some(GeoRelaySelection {
            relay: list[0].address.clone(),
            candidates: list.into_iter().map(|m| m.address.clone()).collect(),
            rule_name: format!("fleet/{name}"),
            rule_index: index,
            direction: if rule.is_some_and(|(_, r)| {
                !r.countries.is_empty() && !ca.as_ref().is_some_and(|c| r.countries.contains(c))
            }) {
                "reverse"
            } else {
                "direct"
            },
        })
    }
    pub(crate) fn uses_quality(&self, group: &GeoRelaySelection) -> bool {
        if self.active_v2() {
            return group.rule_index == 0;
        }
        self.snapshot
            .as_ref()
            .and_then(|s| s.rules().get(group.rule_index))
            .is_none_or(|r| r.strategy == "quality")
    }
    pub(crate) fn wss_ready(&self) -> bool {
        self.outcomes
            .values()
            .any(|s| s.reason(RelayRequirement::WebSocketOnly).is_none())
    }
    pub(crate) fn has_countries(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.rules().iter().any(|r| !r.countries.is_empty()))
    }
}

// A formerly managed address is never interpreted as a legacy override except
// after an explicit change of ownership to the static pool.
pub(crate) fn allowed(address: &str, req: RelayRequirement, browser: bool) -> bool {
    let Some(c) = CENTER.get() else { return true };
    let Ok(l) = c.live.read() else { return false };
    let addr = canonical(address);
    let Some(s) = l.data.current.as_ref() else {
        return true;
    };
    let Some(m) = s.members.iter().find(|m| canonical(&m.address) == addr) else {
        return !l.data.retired_addresses.contains(&addr)
            || relay_observer_pool().iter().any(|r| canonical(r) == addr);
    };
    if browser || l.current().is_none() || m.checking || !m.available {
        return false;
    }
    Status {
        observation: l.health.get(&m.id).cloned(),
        excluded: None,
    }
    .reason(req)
    .is_none()
}

pub(crate) fn request_allowed(
    address: &str,
    req: RelayRequirement,
    browser: bool,
    a: IpAddr,
    b: Option<IpAddr>,
    negotiated: bool,
) -> bool {
    if !allowed(address, req, browser) {
        return false;
    }
    // Desktop peers may have a local override. Browser peers must use a
    // healthy static WSS mapping even when Fleet is disabled.
    if !browser && CENTER.get().is_none() {
        return true;
    }
    let snapshot = crate::relay_observer::snapshot();
    if !browser && !snapshot.manages(address) && !snapshot.fleet.active_v2() {
        return true;
    }
    if !snapshot.is_consistent() || (!browser && b.is_none()) {
        return false;
    }
    let routes = snapshot.routing_pool(a, b.unwrap_or(a), req, browser);
    if snapshot.fleet.active_v2() && !browser {
        return routes
            .first()
            .is_some_and(|r| canonical(r) == canonical(address))
            || negotiated
                && snapshot
                    .fleet
                    .choices(&snapshot.geo, a, b.unwrap_or(a), req)
                    .is_some_and(|g| {
                        snapshot.fleet.uses_quality(&g) && contains_route(&g.candidates, address)
                    });
    }
    contains_route(&routes, address)
}

fn contains_route(routes: &[String], address: &str) -> bool {
    let key = canonical(address);
    routes.iter().any(|route| canonical(route) == key)
}

pub(crate) fn transport(a: bool, b: bool) -> RelayRequirement {
    match (a, b) {
        (true, true) => RelayRequirement::WebSocketOnly,
        (false, false) => RelayRequirement::NativeOnly,
        (true, false) => RelayRequirement::MixedControllerWs,
        _ => RelayRequirement::Mixed,
    }
}
pub(crate) fn dispatch_allowed(
    payload: &crate::relay_quality::DispatchPayload,
    req: RelayRequirement,
    browser: bool,
    a: IpAddr,
    b: IpAddr,
) -> bool {
    use crate::relay_quality::DispatchPayload;
    if matches!(payload, DispatchPayload::Cancel(_)) {
        return true;
    }
    if browser {
        return false;
    }
    if CENTER.get().is_none() {
        return true;
    }
    // An in-flight expansion or cached decision can outlive a GEO edit.
    // Resolve the original endpoints once, using one current snapshot.
    let snapshot = crate::relay_observer::snapshot();
    if !snapshot.is_consistent() {
        return false;
    }
    let routes = snapshot.routing_pool(a, b, req, false);
    if snapshot.fleet.active_v2() {
        if let Some(group) = snapshot.fleet.choices(&snapshot.geo, a, b, req) {
            if !snapshot.fleet.uses_quality(&group) {
                return false;
            }
        }
    }
    payload_in_pool(payload, &routes)
}

fn payload_in_pool(payload: &crate::relay_quality::DispatchPayload, routes: &[String]) -> bool {
    use crate::relay_quality::DispatchPayload;
    match payload {
        DispatchPayload::Offer(o) => {
            o.candidates
                .iter()
                .all(|v| contains_route(routes, &v.relay_server))
                && contains_route(routes, &o.fallback_relay)
                && (o.primary_relay.is_empty() || contains_route(routes, &o.primary_relay))
        }
        DispatchPayload::Decision(d) => contains_route(routes, &d.relay_server),
        DispatchPayload::Cancel(_) => true,
    }
}
