use super::*;
use crate::relay_observer::{self, RelayRuntimeSnapshot};
use validation::{Check, Failure};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Simulation {
    center_id: String,
    expected_revision: u64,
    expected_config_generation: u64,
    controller: Endpoint,
    target: Endpoint,
    browser: bool,
    explain: bool,
    draft: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    ip: Option<IpAddr>,
    facts: Option<Facts>,
    transport: String,
}
impl Endpoint {
    fn resolve(&self, g: &GeoRuntimeSnapshot, path: &str) -> Check<(Facts, bool)> {
        let ws = match self.transport.as_str() {
            "native" => false,
            "wss" => true,
            _ => return Err(("REQUEST_INVALID", format!("{path}/transport"))),
        };
        let f = match (&self.facts, self.ip) {
            (Some(f), None) => {
                validation::facts(f, path)?;
                f.clone()
            }
            (None, Some(ip)) => Facts::lookup(g, ip),
            _ => return Err(("REQUEST_INVALID", path.into())),
        };
        Ok((f, ws))
    }
}
fn revision(l: &Live) -> u64 {
    l.data.current.as_ref().map_or(0, |s| s.revision)
}
fn check(
    l: &Live,
    center: &str,
    v: Value,
    geo: &GeoRuntimeSnapshot,
    commit: bool,
) -> Check<(Journal, Value)> {
    let (s, c) = validation::parse(v)?;
    let old = l.data.v2.as_ref();
    if s.center_id != center {
        return Err(("FLEET_CONFLICT", "/center_id".into()));
    }
    let same = l.data.current.as_ref() == Some(&s) && old == Some(&c);
    if !same && (c.base_revision != revision(l) || s.revision < revision(l) || s.revision == 0) {
        return Err(("REVISION_CONFLICT", "/base_revision".into()));
    }
    if s.revision == revision(l) && old.is_none_or(|o| o.policy != c.policy || o.sites != c.sites) {
        return Err(("REVISION_CONFLICT", "/revision".into()));
    }
    if commit && same {
        if let Some(ref answer) = l.data.last_ack {
            return Ok((l.data.clone(), answer.clone()));
        }
    }
    s.validate(&relay_observer_pool(), now()).map_err(|e| {
        (
            if e == CONFLICT { e.0 } else { "POLICY_INVALID" },
            "/members".into(),
        )
    })?;
    let required = validation::policy(&c, old)?;
    let fields = geo.fields();
    let mut warnings = vec![];
    for (name, ptr) in &required {
        if !fields.contains(&name.as_str()) {
            let unchanged = old.is_some_and(|o| {
                c.policy.providers == o.policy.providers
                    && c.policy.rules.iter().all(|r| {
                        o.policy.rules.iter().any(|q| {
                            let mut prev = q.clone();
                            for g in &mut prev.groups {
                                g.nodes.retain(|id| c.sites.contains_key(id))
                            }
                            prev == *r
                        })
                    })
            });
            if !unchanged {
                return Err(("GEO_DB_MISSING", ptr.clone()));
            }
            warnings.push("geo_db_missing");
        }
    }
    if c.policy
        .rules
        .iter()
        .any(|r| r.groups.iter().any(|g| g.nodes.is_empty()))
    {
        warnings.push("group_empty")
    }
    if let Some(prev) = &l.data.current {
        for (i, m) in s.members.iter().enumerate() {
            let replaced = prev.member(&m.id).is_some_and(|p| !p.same_identity(m))
                || prev.member(&m.id).is_none() && l.data.retired.contains_key(&m.id);
            if replaced
                && (!m.checking
                    || c.policy
                        .rules
                        .iter()
                        .any(|r| r.groups.iter().any(|g| g.nodes.contains(&m.id))))
            {
                return Err(("FLEET_CONFLICT", format!("/members/{i}/generation")));
            }
        }
    }
    let mut j = if same {
        l.data.clone()
    } else {
        l.data
            .advance(s.clone())
            .map_err(|_| ("FLEET_CONFLICT", "/revision".into()))?
    };
    let result = if commit {
        let mut probes = vec![];
        for m in s.members.iter().filter(|m| m.checking) {
            if !l
                .data
                .current
                .as_ref()
                .and_then(|p| p.member(&m.id))
                .is_some_and(|p| p.same_identity(m))
            {
                continue;
            }
            if let Some(o) = l.health.get(&m.id).filter(|o| o.at.elapsed() < FRESH) {
                let mut checks = vec![o.native.check("native")];
                if let Some(w) = o.wss {
                    checks.push(w.check("wss"))
                }
                probes.push(json!({"id":m.id,"generation":m.generation,"checks":checks}));
            }
        }
        json!({"center_id":center,"revision":s.revision,"sent_at":s.sent_at,"applied":true,"server_key":j.server_key,"probes":probes,"warnings":warnings,"policy_version":2})
    } else {
        json!({"center_id":center,"base_revision":c.base_revision,"valid":true,"warnings":warnings,"required_fields":required.keys().collect::<Vec<_>>()})
    };
    j.v2 = Some(c);
    if commit {
        j.last_ack = Some(result.clone());
    }
    Ok((j, result))
}
fn unavailable() -> Failure {
    ("FLEET_UNAVAILABLE", "".into())
}
fn simulate(mut snap: RelayRuntimeSnapshot, center: &str, params: Value, l: &Live) -> Check<Value> {
    validation::strict(&params, "")?;
    let input: Simulation =
        serde_json::from_value(params).map_err(|_| ("REQUEST_INVALID", "".into()))?;
    if input.center_id != center {
        return Err(("FLEET_CONFLICT", "/center_id".into()));
    }
    if input.expected_revision != revision(l) {
        return Err(("REVISION_CONFLICT", "/expected_revision".into()));
    }
    if input.expected_config_generation != snap.config_generation || !snap.is_consistent() {
        return Err(("SNAPSHOT_CHANGED", "/expected_config_generation".into()));
    }
    let geo = &snap.geo;
    let (a, aw) = input.controller.resolve(geo, "/controller")?;
    let (b, bw) = input.target.resolve(geo, "/target")?;
    let req = transport(aw, bw);
    let ips = input
        .controller
        .ip
        .zip(input.target.ip)
        .map(|(a, b)| [a.to_canonical(), b.to_canonical()]);
    let mode = if let Some(draft) = input.draft {
        let (j, _) = check(l, center, draft, geo, false)?;
        let mut future = Pool {
            snapshot: j.current,
            v2: j.v2,
            ..Default::default()
        };
        for m in &future.snapshot.as_ref().unwrap().members {
            let current = l
                .data
                .current
                .as_ref()
                .and_then(|s| s.member(&m.id))
                .filter(|p| p.same_identity(m));
            let mut status = current
                .and_then(|p| snap.fleet.outcomes.get(&p.address))
                .cloned()
                .unwrap_or(Status {
                    excluded: Some("probe_missing"),
                    observation: None,
                });
            if !m.available || m.checking {
                status.excluded = Some("unavailable")
            }
            future.outcomes.insert(m.address.clone(), status);
        }
        snap.fleet = future;
        "draft"
    } else {
        "applied"
    };
    let mut result = resolve(&snap, [&a, &b], ips, req, input.browser, false)
        .ok_or_else(|| ("REVISION_CONFLICT", "/expected_revision".into()))?
        .explanation;
    result["mode"] = json!(mode);
    result["source"] = json!(if ips.is_some() { "lookup" } else { "scenario" });
    if !input.explain {
        result["trace"] = json!([])
    }
    Ok(result)
}
fn process(method: &str, params: Value) -> Check<Value> {
    let c = CENTER.get().ok_or_else(unavailable)?;
    let center = params["center"]
        .as_str()
        .filter(|v| uuid(v))
        .ok_or_else(unavailable)?;
    let v = params["input"].clone();
    let snap = relay_observer::snapshot();
    let geo = &snap.geo;
    let mut l = c.live.write().map_err(|_| unavailable())?;
    if l.data
        .current
        .as_ref()
        .is_some_and(|s| s.center_id != center)
    {
        return Err(("FLEET_CONFLICT", "/center_id".into()));
    }
    match method {
        "fleet2.operations" => Ok(json!({"center_id":center,"revision":revision(&l),
            "relay_inventory": if params["enabled"] == true {1} else {0}})),
        "fleet2.relays" if params["enabled"] == true => inventory(&snap, center, &l),
        "fleet2.capabilities" => Ok(json!({
        "center_id":center,"versions":[1,2],"active_version":if l.data.v2.is_some(){2}else{1},"revision":revision(&l),
        "sync_enabled":params["enabled"],"features":["direction","bidirectional","exclude","forbid","auto","path_v1","explain"],
        "fields":geo.fields(),"databases":geo.databases(),"geo_snapshot_id":geo.geo_id(),"quality_sources":["server_health","cohort","client_probe"],"transports":["native","wss","mixed"],"browser_managed":false,
        "limits":{"members":256,"rules":128,"policy_bytes":60000,"body_bytes":1048576}
        })),
        "fleet2.validate" | "fleet2.sync" => {
            let commit = method == "fleet2.sync";
            let (candidate, result) = check(&l, center, v, geo, commit)?;
            if !commit || candidate.current == l.data.current {
                return Ok(result);
            }
            if persist(&c.path, &candidate).is_err() {
                l.deadline = None;
                return Err(unavailable());
            }
            let next = candidate.current.as_ref().unwrap();
            let ttl = next.expires().saturating_sub(now()).clamp(0, 90000) as u64;
            let Live { health, data, .. } = &mut *l;
            health.retain(|id, _| {
                data.current
                    .as_ref()
                    .and_then(|s| s.member(id))
                    .is_some_and(|m| next.member(id).is_some_and(|n| m.same_identity(n)))
            });
            l.deadline = Some(Instant::now() + Duration::from_millis(ttl));
            l.serial = l.serial.wrapping_add(1);
            l.data = candidate;
            c.wake.notify_one();
            Ok(result)
        }
        "fleet2.simulate" => simulate(snap, center, v, &l),
        "fleet2.decisions" => decisions(center, &v),
        _ => Err(("REQUEST_INVALID", "".into())),
    }
}
pub(crate) async fn handle(id: String, method: &str, params: Value) -> local_control::Response {
    let _guard = TRANSACTION.lock().await;
    let out = match process(method, params) {
        Ok(v) => v,
        Err((code, path)) => json!({"problem":code,"path":path}),
    };
    local_control::Response::success(id, out)
}

// Never infer membership by comparing a host (or a DNS result) with an
// independently sampled address list. Both views must share the same lease.
fn inventory(snap: &RelayRuntimeSnapshot, center: &str, live: &Live) -> Check<Value> {
    let current = live.current().ok_or_else(unavailable)?;
    if current.center_id != center
        || !snap.is_consistent()
        || snap.fleet.serial != live.serial
        || snap.fleet.snapshot.as_ref() != Some(current)
    {
        return Err(("SNAPSHOT_CHANGED", "/revision".into()));
    }
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for relay in &snap.relays {
        if !seen.insert(canonical(&relay.id)) {
            return Err(("FLEET_CONFLICT", "/relays".into()));
        }
        let mut row = json!({"id":relay.id, "source":"static","eligible_for":relay.eligible_for});
        let ws = &relay.websocket;
        if let Some(m) = current.members.iter().find(|m| m.address == relay.id) {
            row["source"] = json!("fleet");
            row["node_id"] = json!(m.id);
            row["generation"] = json!(m.generation);
            if let Some(stamp) = &ws.observed_at {
                row["observed_at"] = json!(stamp);
                if !ws.stale {
                    row["admission_open"] = json!(ws.admission_open);
                }
            }
        } else if snap.fleet.manages(&relay.id) {
            return Err(("FLEET_CONFLICT", "/relays".into()));
        } else if let Some(stamp) = &ws.observed_at {
            row["observed_at"] = json!(stamp);
            if !ws.stale && ws.admission_open.is_some() {
                row["admission_open"] = json!(ws.admission_open);
            }
        }
        rows.push(row);
    }
    Ok(json!({"center_id":center,"revision":current.revision,"relays":rows}))
}
