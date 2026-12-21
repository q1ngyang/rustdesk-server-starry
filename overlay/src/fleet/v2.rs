//! Fleet GEO v2. Signed health, endpoint facts and policy are evaluated together.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
mod control;
pub(super) mod observations;
mod paths;
pub(crate) use observations::assign;
mod validation;

#[cfg(test)]
mod vectors;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    policy: Policy,
    sites: BTreeMap<String, Site>,
    base_revision: u64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Site {
    continent: Option<String>,
    country: Option<String>,
    city_id: Option<u32>,
    #[serde(default)]
    asns: Vec<u32>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Facts {
    continent: Option<String>,
    country: Option<String>,
    city_id: Option<u32>,
    asn: Option<u32>,
    org: Option<String>,
}
fn local_address(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_multicast()
        }
        IpAddr::V6(a) => {
            a.is_unique_local()
                || a.is_loopback()
                || a.is_unicast_link_local()
                || a.is_unspecified()
                || a.is_multicast()
        }
    }
}
impl Facts {
    fn lookup(g: &GeoRuntimeSnapshot, ip: IpAddr) -> Self {
        if local_address(ip) {
            return Self::default();
        }
        let v = g.facts(ip.to_canonical());
        Self {
            continent: v.continent,
            country: v.country,
            city_id: v.city_geoname_id,
            asn: v.asn,
            org: v.asn_org,
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Policy {
    providers: Vec<Provider>,
    forbid: Vec<Ban>,
    rules: Vec<Directed>,
    default: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Provider {
    id: String,
    asns: Vec<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Ban {
    nodes: Option<Vec<String>>,
    site: Option<Conditions>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Directed {
    id: String,
    name: String,
    direction: String,
    controller: Side,
    target: Side,
    relations: Vec<String>,
    groups: Vec<Group>,
    on_empty: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Group {
    strategy: String,
    nodes: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Side {
    include: Option<Conditions>,
    exclude: Option<Conditions>,
}
type Conditions = BTreeMap<String, Vec<Value>>;
fn norm(s: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfkc()
        .normalize(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn same<T: Eq>(a: &Option<T>, b: &Option<T>) -> Option<bool> {
    Some(a.as_ref()? == b.as_ref()?)
}
impl Policy {
    fn provider(&self, n: u32) -> Option<&str> {
        self.providers
            .iter()
            .find(|p| p.asns.contains(&n))
            .map(|p| p.id.as_str())
    }
    fn field(&self, f: &Facts, k: &str, values: &[Value]) -> Option<bool> {
        let has = |s: &str| values.iter().any(|v| v.as_str() == Some(s));
        Some(match k {
            "continent" => has(f.continent.as_deref()?),
            "country" => has(f.country.as_deref()?),
            "city_id" => {
                let n = f.city_id?;
                values.iter().any(|v| v == &n)
            }
            "asn" => {
                let n = f.asn?;
                values.iter().any(|v| v == &n)
            }
            "provider" => self.provider(f.asn?).is_some_and(has),
            "org" => {
                let s = norm(f.org.as_ref()?);
                values.iter().any(|v| norm(v.as_str().unwrap_or("")) == s)
            }
            _ => return None,
        })
    }
    fn banned(&self, id: &str, site: &Site) -> Option<&'static str> {
        for b in &self.forbid {
            if b.nodes.as_ref().is_some_and(|n| n.iter().any(|x| x == id)) {
                return Some("forbidden");
            }
            if let Some(c) = &b.site {
                let mut unknown = false;
                let all = c.iter().all(|(k, v)| {
                    let f = Facts {
                        continent: site.continent.clone(),
                        country: site.country.clone(),
                        city_id: site.city_id,
                        ..Default::default()
                    };
                    let hit = if k == "asn" || k == "provider" {
                        (!site.asns.is_empty()).then(|| {
                            site.asns.iter().any(|&n| {
                                self.field(
                                    &Facts {
                                        asn: Some(n),
                                        ..Default::default()
                                    },
                                    k,
                                    v,
                                ) == Some(true)
                            })
                        })
                    } else {
                        self.field(&f, k, v)
                    };
                    unknown |= hit.is_none();
                    hit != Some(false)
                });
                if all {
                    return Some(if unknown {
                        "unknown_exclusion"
                    } else {
                        "forbidden"
                    });
                }
            }
        }
        None
    }
    fn matches(
        &self,
        r: &Directed,
        a: &Facts,
        b: &Facts,
        reverse: bool,
        trace: &mut Vec<Value>,
    ) -> bool {
        let mut ok = true;
        for (side, cond, f) in [
            (
                if reverse { "target" } else { "controller" },
                &r.controller,
                a,
            ),
            (if reverse { "controller" } else { "target" }, &r.target, b),
        ] {
            for (exclusion, set) in [(true, &cond.exclude), (false, &cond.include)] {
                if let Some(fields) = set {
                    for (field, v) in fields {
                        let hit = self.field(f, field, v);
                        let result = match hit {
                            None if exclusion => "unknown_exclusion",
                            None => "unknown",
                            Some(true) if exclusion => "excluded",
                            Some(false) if !exclusion => "miss",
                            _ => "match",
                        };
                        ok &= result == "match";
                        trace.push(
                            json!({"rule_id":r.id,"side":side,"field":field,"result":result}),
                        );
                    }
                }
            }
        }
        for field in &r.relations {
            let hit = match field.as_str() {
                "same_city" => same(&a.country, &b.country).and_then(|c| {
                    if c {
                        same(&a.city_id, &b.city_id)
                    } else {
                        Some(false)
                    }
                }),
                "same_continent" => same(&a.continent, &b.continent),
                "same_country" => same(&a.country, &b.country),
                "same_asn" => same(&a.asn, &b.asn),
                "same_provider" => same(
                    &a.asn.and_then(|n| self.provider(n)),
                    &b.asn.and_then(|n| self.provider(n)),
                ),
                _ => None,
            };
            ok &= hit == Some(true);
            trace.push(json!({"rule_id":r.id,"side":"both","field":field,"result":match hit{Some(true)=>"match",Some(false)=>"miss",None=>"unknown"}}));
        }
        ok
    }
    fn tier(&self, site: &Site, a: &Facts, b: &Facts) -> (u8, u8) {
        let tier = if same(&a.country, &b.country) == Some(true)
            && same(&a.city_id, &b.city_id) == Some(true)
            && site.city_id == a.city_id
            && site.country == a.country
        {
            0
        } else if [a, b]
            .iter()
            .any(|f| same(&site.country, &f.country) == Some(true))
        {
            1
        } else if [a, b]
            .iter()
            .any(|f| same(&site.continent, &f.continent) == Some(true))
        {
            2
        } else {
            3
        };
        let hits = [a, b]
            .iter()
            .filter(|f| {
                f.asn.is_some_and(|n| {
                    site.asns.iter().any(|&s| {
                        n == s || same(&self.provider(n), &self.provider(s)) == Some(true)
                    })
                })
            })
            .count();
        (tier, 2 - hits as u8)
    }
}

struct Decision {
    routes: Vec<String>,
    static_ok: bool,
    quality: bool,
    explanation: Value,
}
fn transports(req: RelayRequirement) -> [&'static str; 2] {
    use RelayRequirement::*;
    match req {
        NativeOnly => ["native"; 2],
        WebSocketOnly => ["wss"; 2],
        Mixed => ["native", "wss"],
        MixedControllerWs => ["wss", "native"],
    }
}
fn digest(s: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(s))
}
impl Pool {
    fn decide(
        &self,
        facts: [&Facts; 2],
        ips: Option<[IpAddr; 2]>,
        req: RelayRequirement,
        browser: bool,
        quality: &paths::View,
    ) -> Decision {
        let c = self.v2.as_ref().unwrap();
        let s = self.snapshot.as_ref().unwrap();
        let p = &c.policy;
        let [a, b] = facts;
        let mut trace = vec![];
        let mut denied = HashMap::new();
        let mut tiers = HashMap::new();
        let mut eligible = vec![];
        let config = crate::starry_config::snapshot()
            .map(|c| c.relay_quality.clone())
            .unwrap_or_default();
        let mut health = HashMap::new();
        for m in &s.members {
            let site = &c.sites[&m.id];
            tiers.insert(&m.id, p.tier(site, a, b));
            let reason = if browser {
                Some("browser_static_only")
            } else if let Some(ban) = p.banned(&m.id, site) {
                Some(ban)
            } else if req != RelayRequirement::NativeOnly && m.wss_url.is_empty() {
                Some("no_wss")
            } else {
                self.reason(&m.address, req)
            };
            if let Some(reason) = reason {
                denied.insert(&m.id, reason.trim_start_matches("fleet_"));
                continue;
            }
            let score = self
                .outcomes
                .get(&m.address)
                .and_then(|v| v.observation.as_ref())
                .map(|o| {
                    let latency = match req {
                        RelayRequirement::NativeOnly => o.native.latency,
                        RelayRequirement::WebSocketOnly => o.wss.unwrap().latency,
                        _ => o.native.latency.max(o.wss.unwrap().latency),
                    };
                    crate::relay_quality::server_score(latency, &config)
                });
            health.insert(&m.id, score);
            eligible.push(m);
        }
        let matched = if browser {
            None
        } else {
            p.rules.iter().find_map(|r| {
                if p.matches(r, a, b, false, &mut trace) {
                    Some((r, "forward"))
                } else if r.direction == "bidirectional" && p.matches(r, b, a, true, &mut trace) {
                    Some((r, "reverse"))
                } else {
                    None
                }
            })
        };
        let mut choice = vec![];
        let mut strategy = "auto";
        let mut index = None;
        let mut why = "auto";
        let mut distribution = Value::Null;
        let action = if let Some((r, _)) = matched {
            for (i, g) in r.groups.iter().enumerate() {
                choice = g
                    .nodes
                    .iter()
                    .filter_map(|n| eligible.iter().find(|m| m.id == *n).copied())
                    .collect();
                if !choice.is_empty() {
                    strategy = &g.strategy;
                    index = Some(i);
                    break;
                }
            }
            r.on_empty.as_str()
        } else {
            p.default.as_str()
        };
        let mut static_ok = browser;
        if choice.is_empty() && !browser {
            if matches!(action, "auto" | "auto_static") {
                choice = eligible;
            }
            if choice.is_empty() {
                static_ok = matches!(action, "static" | "auto_static")
                    && !p.forbid.iter().any(|b| b.site.is_some());
                why = if action == "stop" {
                    "stop"
                } else {
                    "no_eligible"
                }
            }
        }
        let mut qualities = HashMap::new();
        let mut unknown = false;
        let mut use_quality = false;
        if !choice.is_empty() {
            why = strategy;
            let sort = |m: &&Member| {
                (
                    std::cmp::Reverse(health[&m.id]),
                    std::cmp::Reverse(m.weight),
                    m.id.clone(),
                )
            };
            if strategy == "weighted" {
                let total = choice.iter().map(|m| m.weight).sum::<u32>();
                if let Some([x, y]) = ips {
                    let (x, y) = (x.min(y), x.max(y));
                    let hash = Sha256::digest(format!(
                        "{}|{}|{}|{x}|{y}",
                        s.center_id,
                        matched.unwrap().0.id,
                        index.unwrap()
                    ));
                    let mut mark = u32::from_be_bytes(hash[..4].try_into().unwrap()) % total;
                    let win = choice
                        .iter()
                        .position(|m| {
                            if mark < m.weight {
                                true
                            } else {
                                mark -= m.weight;
                                false
                            }
                        })
                        .unwrap();
                    choice.rotate_left(win);
                } else {
                    unknown = true;
                    why = "affinity_unknown";
                    distribution = json!(choice
                        .iter()
                        .map(|m| json!({"id":m.id,"weight":m.weight,"total":total}))
                        .collect::<Vec<_>>());
                }
            } else if strategy != "priority" {
                if strategy == "auto" {
                    choice.sort_by_key(|m| (tiers[&m.id], sort(m)));
                    let first = tiers[&choice[0].id].0;
                    if same(&a.country, &b.country) != Some(false) {
                        choice.retain(|m| tiers[&m.id].0 == first)
                    }
                } else {
                    choice.sort_by_key(sort)
                }
                let (winner, reason, stats) = quality.rank(&choice, req);
                why = reason;
                qualities = stats;
                use_quality = true;
                if winner > 0 {
                    let m = choice.remove(winner);
                    choice.insert(0, m);
                }
            }
        }
        let winner = choice.first().filter(|_| !unknown);
        let candidates:Vec<_>=s.members.iter().map(|m|{
 let rank=choice.iter().position(|v|v.id==m.id).map(|i|i+1);
 let reasons=if rank.is_some(){vec![]}else{vec![denied.get(&m.id).copied().unwrap_or("outside_group")]};
 json!({"id":m.id,"generation":m.generation,"eligible":rank.is_some(),"rank":rank.filter(|_|!unknown),"tier":tiers[&m.id].0,"reasons":reasons,"quality":qualities.get(&m.id)})
 }).collect();
        let explanation = json!({"center_id":s.center_id,"revision":s.revision,"rule_id":matched.map(|(r,_)|&r.id),"direction":matched.map(|(_,d)|d),"group_index":index,"trace":trace,"candidates":candidates,
 "selection":{"kind":if winner.is_some(){"managed"}else{"none"},"id":winner.map(|m|&m.id),"generation":winner.map(|m|m.generation),"reason":why},"distribution":distribution,"warnings":[],"quality_snapshot_id":quality.id,"transport":if transports(req)[0]==transports(req)[1]{transports(req)[0]}else{"mixed"},"controller_transport":transports(req)[0],"target_transport":transports(req)[1]});
        Decision {
            routes: choice.iter().map(|m| m.address.clone()).collect(),
            static_ok,
            quality: use_quality,
            explanation,
        }
    }
}

use crate::relay_observer::RelayRuntimeSnapshot;
pub(crate) use control::handle;
static RECENT: OnceLock<Mutex<VecDeque<Value>>> = OnceLock::new();
fn recent() -> &'static Mutex<VecDeque<Value>> {
    RECENT.get_or_init(Default::default)
}
fn decisions(center: &str, params: &Value) -> validation::Check<Value> {
    let limit = params["limit"].as_u64().unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(("REQUEST_INVALID", "/limit".into()));
    }
    let mut list = Vec::new();
    let records = recent()
        .lock()
        .map_err(|_| ("FLEET_UNAVAILABLE", "".into()))?;
    let mut size = 0;
    for row in records
        .iter()
        .rev()
        .filter(|r| {
            r["center_id"] == center
                && r["decided_at"].as_i64().unwrap_or(0) > now() - 900000
                && (params["decision_id"].is_null() || params["decision_id"] == r["decision_id"])
        })
        .take(limit as usize)
    {
        size += serde_json::to_vec(row).unwrap().len();
        if size > 1000000 {
            break;
        }
        list.push(row);
    }
    Ok(json!({"center_id":center,"items":list}))
}
fn record(mut row: Value, stage: &str) -> String {
    let id = Uuid::new_v4().to_string();
    row["decision_id"] = json!(id);
    row["decided_at"] = json!(now());
    row["stage"] = json!(stage);
    if let Ok(mut records) = recent().lock() {
        records.retain(|r| r["decided_at"].as_i64().unwrap_or(0) > now() - 900000);
        if records.len() >= 256 {
            records.pop_front();
        }
        records.push_back(row);
    }
    id
}
impl Pool {
    pub(crate) fn active_v2(&self) -> bool {
        self.v2.is_some()
    }
    pub(crate) fn directed(
        &self,
        g: &GeoRuntimeSnapshot,
        a: IpAddr,
        b: IpAddr,
        r: RelayRequirement,
    ) -> Option<GeoRelaySelection> {
        let c = self.v2.as_ref()?;
        let f = [Facts::lookup(g, a), Facts::lookup(g, b)];
        let facts = [&f[0], &f[1]];
        let view = paths::view(self.snapshot.as_ref()?, c, facts, r, &g.geo_id());
        let d = self.decide(
            facts,
            Some([a.to_canonical(), b.to_canonical()]),
            r,
            false,
            &view,
        );
        if d.static_ok {
            return None;
        }
        Some(GeoRelaySelection {
            relay: d.routes.first().cloned().unwrap_or_default(),
            candidates: d.routes,
            rule_name: format!(
                "fleet/{}",
                d.explanation["rule_id"].as_str().unwrap_or("auto")
            ),
            rule_index: if d.quality { 0 } else { 1 },
            direction: if d.explanation["direction"] == "reverse" {
                "reverse"
            } else {
                "direct"
            },
        })
    }
}
fn resolve(
    snapshot: &RelayRuntimeSnapshot,
    facts: [&Facts; 2],
    ips: Option<[IpAddr; 2]>,
    req: RelayRequirement,
    browser: bool,
    live: bool,
) -> Option<Decision> {
    let pool = &snapshot.fleet;
    let c = pool.v2.as_ref()?;
    let s = pool.snapshot.as_ref()?;
    let geo = snapshot.geo.geo_id();
    let mut view = paths::view(s, c, facts, req, &geo);
    if !browser {
        view.handshake = ips.map(|pair| paths::Handshake::new(
            s, &geo, snapshot.config_generation, pair, req, live,
        ));
    }
    let mut d = pool.decide(facts, ips, req, browser, &view);
    let x = &mut d.explanation;
    x["geo_snapshot_id"] = json!(geo);
    x["health_snapshot_id"] = json!(snapshot.health_snapshot_id);
    x["config_generation"] = json!(snapshot.config_generation);
    x["mode"] = json!("applied");
    x["source"] = json!("lookup");
    if let Some(ips) = ips {
        let fields = snapshot.geo.fields();
        let reasons = [0, 1].map(|i| {
            if local_address(ips[i]) {
                Some("private_address")
            } else if fields.is_empty() {
                Some("geo_db_missing")
            } else if facts[i].country.is_none() && facts[i].asn.is_none() {
                Some("lookup_missing")
            } else {
                None
            }
        });
        if reasons.iter().any(Option::is_some) {
            x["unknown"] = json!({"controller":reasons[0],"target":reasons[1]});
        }
    }
    if let Ok(required) = validation::policy(c, Some(c)) {
        if required
            .keys()
            .any(|f| !snapshot.geo.fields().contains(&f.as_str()))
        {
            x["warnings"] = json!(["geo_db_missing"]);
        }
    }
    if c.policy
        .rules
        .iter()
        .any(|r| r.groups.iter().any(|g| g.nodes.is_empty()))
    {
        x["warnings"].as_array_mut()?.push(json!("group_empty"));
    }
    let r = if browser && req == RelayRequirement::NativeOnly {
        RelayRequirement::WebSocketOnly
    } else {
        req
    };
    let eligible = snapshot
        .eligible_relays(r)
        .into_iter()
        .filter(|id| !pool.manages(id))
        .collect::<Vec<_>>();
    if d.static_ok {
        d.routes = eligible.clone();
        if let Some([a, b]) = ips {
            if let Some(group) =
                crate::geo_relay::select_relay_explained_from(&snapshot.geo, a, b, &eligible, r)
            {
                d.routes = group.candidates;
                if let Some(i) = d.routes.iter().position(|id| *id == group.relay) {
                    d.routes.rotate_left(i)
                }
            }
        }
        if let Some(id) = d.routes.first() {
            x["selection"] = json!({"kind":"static","id":id,"generation":null,"reason":if browser{"browser_static"}else{"static"}});
        }
    }
    for relay in snapshot
        .relays
        .iter()
        .filter(|relay| !pool.manages(&relay.id))
    {
        let rank = d.routes.iter().position(|q| *q == relay.id).map(|i| i + 1);
        let reasons = if rank.is_some() {
            vec![]
        } else if !d.static_ok {
            vec!["outside_group"]
        } else {
            vec!["unavailable"]
        };
        x["candidates"].as_array_mut()?.push(json!({"id":relay.id,"generation":null,"eligible":rank.is_some(),"rank":rank,"reasons":reasons,"quality":null}));
    }
    if live {
        if d.quality && x["selection"]["kind"] == "managed" {
            if let Some(id) = x["selection"]["id"].as_str() {
                if x["candidates"]
                    .as_array()?
                    .iter()
                    .any(|m| m["id"] == id && m["quality"]["cost_x4"].is_number())
                {
                    paths::remember(s, facts, req, &geo, id)
                }
            }
        }
        record(
            x.clone(),
            if d.routes.is_empty() {
                "failed"
            } else {
                "offered"
            },
        );
    }
    Some(d)
}
pub(crate) fn select(
    s: &RelayRuntimeSnapshot,
    a: IpAddr,
    b: IpAddr,
    req: RelayRequirement,
    browser: bool,
    live: bool,
) -> Option<Vec<String>> {
    if !s.fleet.active_v2() {
        return None;
    }
    let a = a.to_canonical();
    let b = b.to_canonical();
    let facts = [Facts::lookup(&s.geo, a), Facts::lookup(&s.geo, b)];
    resolve(s, [&facts[0], &facts[1]], Some([a, b]), req, browser, live).map(|d| d.routes)
}
