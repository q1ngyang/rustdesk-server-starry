use super::*;

#[test]
fn shared_vectors() {
    let raw = include_str!("fleet-geo-v2.vectors.json");
    let data: Value = serde_json::from_str(raw).unwrap();
    let (s, config) = validation::parse(data["sync"].clone()).unwrap();
    let aliases = data["aliases"].as_object().unwrap();
    let alias = |id: &str| {
        aliases
            .iter()
            .find(|(_, v)| v.as_str() == Some(id))
            .unwrap()
            .0
    };
    let wall = data["clock_ms"].as_i64().unwrap();
    s.validate(&[], wall).unwrap();
    let mut failed = vec![];
    for case in data["cases"].as_array().unwrap() {
        let mut cfg = config.clone();
        for key in case["rules"].as_array().into_iter().flatten() {
            cfg.policy.rules.push(
                serde_json::from_value(data["rule_library"][key.as_str().unwrap()].clone())
                    .unwrap(),
            );
        }
        if case["forbid"].is_array() {
            cfg.policy.forbid = serde_json::from_value(case["forbid"].clone()).unwrap();
        }
        validation::policy(&cfg, None).unwrap();
        let mut pool = Pool {
            snapshot: Some(s.clone()),
            v2: Some(cfg),
            ..Default::default()
        };
        let mut view = paths::View {
            wall,
            ..Default::default()
        };
        let endpoints = ["controller", "target"].map(|k| {
            let mut f = data["facts"][case[k].as_str().unwrap()].clone();
            for missing in case["missing_db"].as_array().into_iter().flatten() {
                for name in if missing == "city" {
                    vec!["city_id"]
                } else {
                    vec!["asn", "org"]
                } {
                    f.as_object_mut().unwrap().remove(name);
                }
            }
            serde_json::from_value::<Facts>(f).unwrap()
        });
        let transport =
            super::super::transport(case["transport"][0] == "wss", case["transport"][1] == "wss");
        for m in &s.members {
            let k = alias(&m.id);
            let ok = probe::PathState {
                admission: true,
                error: None,
                latency: 10,
            };
            pool.outcomes.insert(
                m.address.clone(),
                Status {
                    observation: Some(Observation {
                        at: Instant::now(),
                        wall,
                        native: ok,
                        wss: (!m.wss_url.is_empty()).then_some(ok),
                    }),
                    excluded: case["ineligible"][k].as_str().map(|v| match v {
                        "draining" => "draining",
                        "full" => "full",
                        "probe_stale" => "probe_stale",
                        "lease_expired" => "lease_expired",
                        _ => "revoked",
                    }),
                },
            );
            let values = &data["paths"][case["paths"].as_str().unwrap_or("")][k];
            if !values.is_array() {
                continue;
            }
            let stats = [0, 1].map(|i| {
                let patch = &case["sample_patch"][k][["controller", "target"][i]];
                let mut item = data["cohort_defaults"].clone();
                item["transport"] = item["transports"][i].clone();
                item["rtt_ms"] = values[i].clone();
                if let Some(p) = patch.as_object() {
                    item.as_object_mut().unwrap().extend(p.clone())
                }
                paths::SideStats {
                    rtt_ms: item["rtt_ms"].as_u64().map(|n| n as u32),
                    n: item["n"].as_u64().unwrap() as usize,
                    source: item["source"].as_str().unwrap().into(),
                    transport: item["transport"].as_str().unwrap().into(),
                    last_at: Some(wall - item["age_ms"].as_i64().unwrap()),
                    generation: item["generation"].as_u64().unwrap(),
                    ..Default::default()
                }
            });
            view.stats.insert(m.id.clone(), stats);
        }
        let d = pool.decide(
            [&endpoints[0], &endpoints[1]],
            None,
            transport,
            case["browser"] == true,
            &view,
        );
        let x = d.explanation;
        let winner = x["selection"]["id"]
            .as_str()
            .map(|id| json!(alias(id)))
            .unwrap_or_else(|| {
                if d.static_ok && case["static_ready"] == true {
                    json!("static")
                } else {
                    Value::Null
                }
            });
        let mut actual = json!({"winner":winner,"rule":x["rule_id"],"direction":x["direction"]});
        if case["expect"]["cost_x4"].is_object() {
            for candidate in x["candidates"].as_array().unwrap() {
                if let Some(n) = candidate["quality"]["cost_x4"].as_u64() {
                    actual["cost_x4"][alias(candidate["id"].as_str().unwrap())] = json!(n)
                }
            }
        }
        let pass = actual == case["expect"];
        println!(
            "GEO2 {}",
            json!({"id":case["id"],"actual":actual,"expected":case["expect"],"pass":pass,"sha256":digest(raw)})
        );
        if !pass {
            failed.push(case["id"].clone());
        }
    }
    assert_eq!(data["cases"].as_array().unwrap().len(), 52);
    assert!(failed.is_empty(), "{failed:?}");
}

pub(super) fn fixture() -> (Snapshot, Config) {
    let value: Value = serde_json::from_str(include_str!("fleet-geo-v2.vectors.json")).unwrap();
    validation::parse(value["sync"].clone()).unwrap()
}

#[test]
fn session_counts_and_bucket_boundaries() {
    let (mut s, c) = fixture();
    s.center_id = Uuid::new_v4().to_string();
    let m = &s.members[0];
    let f = Facts {
        country: Some("CN".into()),
        asn: Some(64501),
        ..Default::default()
    };
    let wall = now();
    let pair = [f.clone(), f.clone()];
    let req = RelayRequirement::NativeOnly;
    let read = |geo: &str| paths::view(&s, &c, [&f, &f], req, geo).stats[&m.id][0].clone();
    for (at, n) in [(wall, 0), (wall + 50000, 10), (wall - 900001, 20)] {
        paths::feed_pair(&s, &c, m, &pair, transports(req), "fixture", at, [n, 10]);
    }
    assert_eq!(read("fixture").n, 0);
    for n in 1..=70 {
        paths::feed_pair(
            &s,
            &c,
            m,
            &pair,
            transports(req),
            "fixture",
            wall - 200 + n as i64,
            [n, n + 1],
        );
    }
    let a = read("fixture");
    assert_eq!((a.n, a.rtt_ms, a.p95_ms), (64, Some(40), Some(68)));
    assert_eq!(read("updated").n, 0);
    let mut changed = c.clone();
    changed.sites.get_mut(&m.id).unwrap().city_id = Some(424242);
    assert_eq!(
        paths::view(&s, &changed, [&f, &f], req, "fixture").stats[&m.id][0].n,
        0
    );
    let a = paths::view(&s, &c, [&f, &f], RelayRequirement::Mixed, "fixture");
    assert_eq!((a.stats[&m.id][0].n, a.stats[&m.id][1].n), (64, 0));
    let f2 = Facts {
        asn: Some(64592),
        ..f.clone()
    };
    let isolated = paths::view(&s, &c, [&f2, &f], req, "fixture");
    assert_eq!(isolated.stats[&m.id][0].n, 0);
}

#[test]
fn cost_floor_fraction_stickiness_and_hard_exclusions() {
    let (s, _) = fixture();
    let req = RelayRequirement::NativeOnly;
    let (a, b) = (&s.members[0], &s.members[1]);
    let sample = |m: &Member, n| paths::SideStats {
        rtt_ms: Some(n),
        p95_ms: Some(n),
        n: 5,
        last_at: Some(1000000),
        generation: m.generation,
        transport: "native".into(),
        source: "cohort".into(),
        ..Default::default()
    };
    let mut v = paths::View {
        wall: 1000000,
        ..Default::default()
    };
    let pick = |v: &paths::View| v.rank(&[a, b], req).0;
    for (old, new, expected) in [
        (50, 43, 0),
        (50, 42, 1),
        (100, 86, 0),
        (100, 85, 1),
        (10, 3, 0),
        (10, 2, 1),
    ] {
        v.stats
            .insert(a.id.clone(), [sample(a, old), sample(a, old)]);
        v.stats
            .insert(b.id.clone(), [sample(b, new), sample(b, new)]);
        assert_eq!(pick(&v), expected);
    }
    v.sticky = Some(b.id.clone());
    v.stats.insert(b.id.clone(), [sample(b, 12), sample(b, 12)]);
    assert_eq!(pick(&v), 1);
    for variant in 0..9 {
        let mut invalid = sample(b, 1);
        match variant {
            0 => invalid.n = 4,
            1 => invalid.rtt_ms = None,
            2 => invalid.source = "proxy_only".into(),
            3 => invalid.last_at = Some(699999),
            4 => invalid.generation += 1,
            5 => invalid.transport = "wss".into(),
            6 => invalid.loss_bp = Some(9999),
            7 => invalid.jitter_ms = Some(5000),
            _ => invalid.last_at = Some(1000001),
        }
        v.stats.insert(b.id.clone(), [sample(b, 1), invalid]);
        assert_eq!(pick(&v), 0, "variant {variant}");
    }
    v.stats.remove(&a.id);
    v.stats.insert(b.id.clone(), [sample(b, 1), sample(b, 1)]);
    assert_eq!(pick(&v), 0);
}

#[test]
fn offered_health_rank_survives_only_the_same_live_eligible_pair() {
    let (mut s, mut c) = fixture();
    s.center_id = Uuid::new_v4().to_string();
    s.members.truncate(2);
    let [left, right] = [s.members[0].clone(), s.members[1].clone()];
    c.policy.rules.clear();
    c.sites.retain(|id, _| id == &left.id || id == &right.id);
    let mut snap = crate::relay_observer::snapshot();
    snap.fleet = Pool {
        snapshot: Some(s),
        v2: Some(c),
        ..Pool::default()
    };
    let health = |snap: &mut RelayRuntimeSnapshot, a, b| {
        for (m, latency) in [(&left, a), (&right, b)] {
            let path = probe::PathState {
                admission: true,
                error: None,
                latency,
            };
            snap.fleet.outcomes.insert(
                m.address.clone(),
                Status {
                    observation: Some(Observation {
                        at: Instant::now(),
                        wall: now(),
                        native: path,
                        wss: Some(path),
                    }),
                    excluded: None,
                },
            );
        }
    };
    let a = "192.0.2.5".parse().unwrap();
    let b = "198.51.100.5".parse().unwrap();
    let req = RelayRequirement::WebSocketOnly;
    let check = |snap: &RelayRuntimeSnapshot| snap.routing_pool(a, b, req, false);
    // A candidate can be rejected for capacity. Preview must not record
    // an offer or pin that tentative selection during the handshake.
    health(&mut snap, 5, 180);
    let center = snap.fleet.snapshot.as_ref().unwrap().center_id.clone();
    let count = || {
        decisions(&center, &json!({})).unwrap()["items"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(count(), 0);
    assert_eq!(
        capacity::preview(&snap, a, b, req),
        Some(left.address.clone())
    );
    assert_eq!(count(), 0, "preflight recorded an offer");
    assert_eq!(check(&snap)[0], left.address);
    health(&mut snap, 180, 5);
    assert_eq!(check(&snap)[0], right.address);
    health(&mut snap, 5, 180);
    assert_eq!(
        select(&snap, a, b, req, false, true).unwrap()[0],
        left.address
    );
    assert_eq!(count(), 1, "only the real offer should be visible");
    health(&mut snap, 180, 5);
    assert_eq!(
        check(&snap)[0],
        left.address,
        "a pure latency change broke the pending offer"
    );
    assert_eq!(snap.routing_pool(b, a, req, false)[0], right.address);
    assert_eq!(
        snap.routing_pool(a, b, RelayRequirement::NativeOnly, false)[0],
        right.address
    );
    assert!(!snap.routing_pool(a, b, req, true).contains(&left.address));
    let mut changed = snap.clone();
    changed.config_generation += 1;
    assert_eq!(check(&changed)[0], right.address);
    let mut changed = snap.clone();
    changed.fleet.snapshot.as_mut().unwrap().revision += 1;
    assert_eq!(check(&changed)[0], right.address);
    let mut changed = snap.clone();
    changed.fleet.snapshot.as_mut().unwrap().members[0].generation += 1;
    assert_eq!(check(&changed)[0], right.address);
    let mut changed = snap.clone();
    changed
        .fleet
        .outcomes
        .get_mut(&left.address)
        .unwrap()
        .observation
        .as_mut()
        .unwrap()
        .wss
        .as_mut()
        .unwrap()
        .admission = false;
    assert_eq!(check(&changed), vec![right.address.clone()]);
    for reason in ["fleet_unavailable", "fleet_checking", "fleet_lease_expired"] {
        let mut changed = snap.clone();
        changed
            .fleet
            .outcomes
            .get_mut(&left.address)
            .unwrap()
            .excluded = Some(reason);
        assert_eq!(check(&changed), vec![right.address.clone()]);
    }
}
