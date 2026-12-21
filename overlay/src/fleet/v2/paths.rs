//! Aggregates only. IPs and the rendezvous UUID never enter a cohort key.
use super::*;
pub(super) const WINDOW: i64 = 900_000;
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct SideStats {
    pub transport: String,
    pub rtt_ms: Option<u32>,
    pub p95_ms: Option<u32>,
    pub loss_bp: Option<u32>,
    pub jitter_ms: Option<u32>,
    pub n: usize,
    pub last_at: Option<i64>,
    #[serde(skip)]
    pub generation: u64,
    #[serde(skip)]
    pub source: String,
}
#[derive(Clone, Default)]
pub(super) struct View {
    pub id: String,
    pub wall: i64,
    pub stats: HashMap<String, [SideStats; 2]>,
    pub sticky: Option<String>,
    pub(super) handshake: Option<Handshake>,
}
fn affinity(s: &Snapshot, f: [&Facts; 2], req: RelayRequirement, geo: &str) -> String {
    digest(serde_json::to_vec(&(&s.center_id, s.revision, f, transports(req), geo)).unwrap())
}
impl View {
    pub fn rank(
        &self,
        nodes: &[&Member],
        req: RelayRequirement,
    ) -> (usize, &'static str, HashMap<String, Value>) {
        let mut info = HashMap::new();
        let mut scores = vec![];
        let ts = transports(req);
        let config = crate::starry_config::snapshot()
            .map(|s| s.relay_quality.clone())
            .unwrap_or_default();
        for m in nodes {
            let empty = ts.map(|transport| SideStats {
                transport: transport.into(),
                ..Default::default()
            });
            let pair = self.stats.get(&m.id).unwrap_or(&empty);
            let reason = if pair.iter().all(|v| v.n == 0) {
                "cold_start"
            } else if pair.iter().any(|v| v.rtt_ms.is_none_or(|n| n == 0)) {
                "one_sided"
            } else if pair.iter().any(|v| v.source != "cohort") {
                "proxy_only"
            } else if pair.iter().any(|v| v.generation != m.generation) {
                "generation_changed"
            } else if pair.iter().zip(ts).any(|(v, t)| v.transport != t) {
                "transport_changed"
            } else if pair.iter().any(|v| v.n < 5) {
                "insufficient_samples"
            } else if pair.iter().any(|v| {
                v.last_at
                    .is_none_or(|at| at > self.wall || self.wall.saturating_sub(at) > 300000)
            }) {
                "stale"
            } else if pair.iter().any(|v| {
                v.loss_bp
                    .is_some_and(|n| n > config.primary_max_loss_basis_points)
                    || v.jitter_ms.is_some_and(|n| n >= config.jitter_bad_ms)
            }) {
                "degraded"
            } else {
                "comparable"
            };
            let cost = (reason == "comparable").then(|| {
                let [a, b] = pair.each_ref().map(|v| u64::from(v.rtt_ms.unwrap()));
                4 * (a + b) + a.abs_diff(b)
            });
            scores.push(cost);
            info.insert(m.id.clone(),json!({"source":if cost.is_some(){"cohort"}else{"server_health"},"controller":pair[0],"target":pair[1],"cost_x4":cost,"confidence":if cost.is_some(){"estimated"}else{"unavailable"},"reason":reason}));
        }
        // Never override measured paths, fixed priority or weighted choices.
        if nodes.len() > 1 && scores.iter().all(Option::is_none) {
            if let Some(h) = &self.handshake {
                let winner = h.first(nodes);
                if winner != 0 {
                    return (winner, "sticky", info);
                }
            }
        }
        let Some(_) = scores[0] else {
            return (0, "server_health", info);
        };
        let base = nodes
            .iter()
            .enumerate()
            .position(|(i, m)| scores[i].is_some() && self.sticky.as_ref() == Some(&m.id))
            .unwrap_or(0);
        let old = scores[base].unwrap();
        let best = (0..nodes.len())
            .filter(|&i| scores[i].is_some())
            .min_by_key(|&i| (scores[i], i != base, &nodes[i].id))
            .unwrap();
        let difference = old.saturating_sub(scores[best].unwrap());
        if difference >= 60 && 100 * difference >= 15 * old {
            info.get_mut(&nodes[best].id).unwrap()["reason"] = json!("better_path");
            (best, "better_path", info)
        } else if base != 0 {
            info.get_mut(&nodes[base].id).unwrap()["reason"] = json!("sticky");
            (base, "sticky", info)
        } else {
            (0, "server_health", info)
        }
    }
}
#[derive(Default)]
struct History {
    buckets: HashMap<String, VecDeque<(i64, u32)>>,
    sticky: HashMap<String, (i64, String)>,
}
static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
fn history() -> &'static Mutex<History> {
    HISTORY.get_or_init(Default::default)
}
fn bucket(
    s: &Snapshot,
    c: &Config,
    m: &Member,
    f: &Facts,
    t: &str,
    geo: &str,
    providers: &str,
) -> Option<String> {
    Some(digest(
        serde_json::to_vec(&(
            &s.center_id,
            &m.id,
            m.generation,
            &c.sites[&m.id],
            providers,
            f.country.as_ref()?,
            f.asn?,
            t,
            geo,
        ))
        .ok()?,
    ))
}
// Both legs may share the same cohort. Insert a pair under one lock so
// previews never see half a contribution or count a session twice.
pub(super) fn feed_pair(
    s: &Snapshot,
    c: &Config,
    m: &Member,
    f: &[Facts; 2],
    ts: [&str; 2],
    geo: &str,
    at: i64,
    rtt: [u32; 2],
) {
    let now = now();
    if rtt.iter().any(|n| !(1..=60000).contains(n)) || at > now || at < now - WINDOW {
        return;
    }
    let providers = digest(serde_json::to_vec(&c.policy.providers).unwrap());
    let keys = [0, 1].map(|i| bucket(s, c, m, &f[i], ts[i], geo, &providers));
    let Ok(mut h) = history().lock() else { return };
    if keys[0] == keys[1] {
        if let [Some(key), _] = keys {
            h.push(key, at, now, (rtt[0] + rtt[1]).div_ceil(2));
        }
    } else {
        for (key, value) in keys.into_iter().zip(rtt) {
            if let Some(key) = key {
                h.push(key, at, now, value);
            }
        }
    }
}
impl History {
    fn push(&mut self, key: String, at: i64, now: i64, rtt: u32) {
        if self.buckets.len() >= 8192 && !self.buckets.contains_key(&key) {
            let oldest = self
                .buckets
                .iter()
                .min_by_key(|(_, b)| b.back().map(|p| p.0))
                .map(|(k, _)| k.clone())
                .unwrap();
            self.buckets.remove(&oldest);
        }
        let b = self.buckets.entry(key).or_default();
        b.retain(|(time, _)| *time >= now - WINDOW);
        let pos = b.partition_point(|(t, _)| *t <= at);
        b.insert(pos, (at, rtt));
        if b.len() > 64 {
            b.pop_front();
        }
    }
}
pub(super) fn remember(s: &Snapshot, f: [&Facts; 2], req: RelayRequirement, geo: &str, id: &str) {
    if let Ok(mut h) = history().lock() {
        let time = now();
        h.sticky.retain(|_, (at, _)| *at > time - 120000);
        if h.sticky.len() < 4096 {
            let key = affinity(s, f, req, geo);
            if h.sticky.get(&key).is_none_or(|(_, current)| current != id) {
                h.sticky.insert(key, (time, id.into()));
            }
        }
    }
}
pub(super) fn view(
    s: &Snapshot,
    c: &Config,
    facts: [&Facts; 2],
    req: RelayRequirement,
    geo: &str,
) -> View {
    let mut view = View {
        wall: now(),
        ..Default::default()
    };
    let providers = digest(serde_json::to_vec(&c.policy.providers).unwrap());
    let Ok(h) = history().lock() else { return view };

    view.sticky = h
        .sticky
        .get(&affinity(s, facts, req, geo))
        .filter(|(at, _)| *at > view.wall - 120000)
        .map(|(_, id)| id.clone());
    for m in &s.members {
        let pair = [0, 1].map(|i| {
            let t = transports(req)[i];
            let mut v = SideStats {
                transport: t.into(),
                source: "cohort".into(),
                generation: m.generation,
                ..Default::default()
            };
            if let Some(b) =
                bucket(s, c, m, facts[i], t, geo, &providers).and_then(|k| h.buckets.get(&k))
            {
                let mut values: Vec<_> = b
                    .iter()
                    .filter(|(at, _)| *at >= view.wall - WINDOW && *at <= view.wall)
                    .map(|&(at, n)| {
                        v.last_at = Some(at.max(v.last_at.unwrap_or(0)));
                        n
                    })
                    .collect();
                values.sort_unstable();
                let n = values.len();
                v.n = n;
                if n > 0 {
                    v.rtt_ms = Some((values[(n - 1) / 2] + values[n / 2]).div_ceil(2));
                    v.p95_ms = Some(values[(95 * n).div_ceil(100) - 1]);
                }
            }
            v
        });
        view.stats.insert(m.id.clone(), pair);
    }
    let ordered: BTreeMap<_, _> = view.stats.iter().collect();
    view.id = digest(serde_json::to_vec(&(ordered, &view.sticky)).unwrap());
    view
}

// Legacy peers echo the offered relay on a new socket. They cannot follow a
// replacement address in RequestRelay's ACK. During the initial handshake
// stabilize the *winner*, never the admission result. All callers still check
// the current first route. No raw endpoints, offers or session IDs on disk.
const HANDSHAKE: Duration = Duration::from_secs(10);
const MAX_HANDSHAKES: usize = 4096;
#[derive(Default)]
struct Windows {
    entries: HashMap<String, (Instant, String)>,
    expiry: VecDeque<(Instant, String)>,
}

impl Windows {
    fn first(&mut self, at: Instant, key: String, offered: bool, nodes: &[&Member]) -> usize {
        while let Some((start, _)) = self.expiry.front() {
            if at.saturating_duration_since(*start) < HANDSHAKE {
                break;
            }
            self.evict();
        }
        if let Some((_, id)) = self.entries.get(&key) {
            return nodes.iter().position(|n| &n.id == id).unwrap_or(0);
        }
        if offered {
            if self.entries.len() >= MAX_HANDSHAKES {
                self.evict();
            }
            self.expiry.push_back((at, key.clone()));
            self.entries.insert(key, (at, nodes[0].id.clone()));
        }
        0
    }
    fn evict(&mut self) {
        if let Some((_, key)) = self.expiry.pop_front() {
            self.entries.remove(&key);
        }
    }
}

#[derive(Clone)]
pub(super) struct Handshake {
    scope: String,
    offered: bool,
}

impl Handshake {
    pub(super) fn new(
        s: &Snapshot,
        geo: &str,
        config: u64,
        ips: [IpAddr; 2],
        req: RelayRequirement,
        offered: bool,
    ) -> Self {
        let scope = digest(
            serde_json::to_vec(&(
                &s.center_id,
                s.revision,
                geo,
                config,
                ips.map(|ip| ip.to_canonical()),
                transports(req),
            ))
            .unwrap(),
        );
        Self { scope, offered }
    }
    fn first(&self, nodes: &[&Member]) -> usize {
        static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
        // Membership is the already filtered policy group. Do not extend the
        // window on retries. A replaced or ineligible member changes the key.
        let mut members: Vec<_> = nodes
            .iter()
            .map(|m| (&m.id, m.generation, &m.address))
            .collect();
        members.sort_unstable();
        let key = digest(serde_json::to_vec(&(&self.scope, members)).unwrap());
        let Ok(mut windows) = WINDOWS.get_or_init(Default::default).lock() else {
            return 0;
        };
        windows.first(Instant::now(), key, self.offered, nodes)
    }
}

#[cfg(test)]
mod handshake_tests {
    use super::*;
    #[test]
    fn reads_do_not_pin_or_extend_and_keys_are_bounded() {
        let (s, _) = super::super::vectors::fixture();
        let before = [&s.members[0], &s.members[1]];
        let after = [before[1], before[0]];
        let mut window = Windows::default();
        let t = Instant::now();
        window.first(t, "probe".into(), false, &before);
        assert_eq!(window.first(t, "probe".into(), false, &after), 0);
        assert!(window.entries.is_empty());
        assert_eq!(window.first(t, "offer".into(), true, &before), 0);
        assert_eq!(
            window.first(
                t + HANDSHAKE - Duration::from_millis(1),
                "offer".into(),
                true,
                &after
            ),
            1
        );
        assert_eq!(
            window.first(t + HANDSHAKE, "offer".into(), false, &after),
            0
        );
        assert!(window.entries.is_empty());
        for i in 0..=MAX_HANDSHAKES {
            window.first(t + HANDSHAKE, i.to_string(), true, &before);
        }
        assert_eq!(window.entries.len(), MAX_HANDSHAKES);
        assert_eq!(window.expiry.len(), MAX_HANDSHAKES);
        assert!(!window.entries.contains_key("0"));
    }
}
