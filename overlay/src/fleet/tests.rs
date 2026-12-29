use super::*;
use RelayRequirement::{Mixed, NativeOnly, WebSocketOnly};

fn snapshot() -> Snapshot {
    let node = |index: u8| Member {
        id: Uuid::from_u128(index as u128).to_string(),
        generation: 1,
        address: format!("r{index}.test:21117"),
        wss_url: if index == 1 {
            String::new()
        } else {
            format!("wss://r{index}.test/ws/relay")
        },
        public_key: base64::encode([index; 32]),
        weight: if index == 1 { 3 } else { 1 },
        checking: false,
        available: true,
        sessions: 0,
        bandwidth_bps: 0,
    };
    let members = vec![node(1), node(2)];
    let rule = Rule {
        name: "catch-all".into(),
        countries: vec![],
        nodes: members.iter().map(|v| v.id.clone()).collect(),
        strategy: "priority".into(),
    };
    Snapshot {
        center_id: Uuid::from_u128(3).to_string(),
        revision: 1,
        sent_at: now(),
        lease_seconds: 90,
        members,
        geo: Some(vec![rule]),
    }
}

#[test]
fn validate_before_replacing_either_pool() {
    let mut s = snapshot();
    let wall = s.sent_at;
    assert!(s.validate(&[], wall).is_ok());
    assert_eq!(s.validate(&["R1.TEST".into()], wall), Err(CONFLICT));
    assert_eq!(s.validate(&[], wall + 90_000), Err(INVALID));
    assert_eq!(s.validate(&[], wall - 5_001), Err(INVALID));
    let j = Journal::default().advance(s.clone()).unwrap();
    assert!(!disjoint(&j, &["r2.test:21117".into()]));
    s.members[1].wss_url = "ws://r2.test/ws/relay".into();
    assert_eq!(s.validate(&[], wall), Err(INVALID));
    s.members[1].wss_url.clear();
    s.members[1].public_key = s.members[0].public_key.clone();
    assert_eq!(s.validate(&[], wall), Err(INVALID));
}

#[test]
fn removal_survives_persistence_and_requires_rotated_identity() {
    let mut s = snapshot();
    let original = s.members[0].clone();
    let j = Journal::default().advance(s.clone()).unwrap();
    assert!(j.advance(s.clone()).is_err());
    s.sent_at += 1;
    s.members[0].sessions += 2;
    assert!(j.advance(s.clone()).is_ok());
    s.members.clear();
    assert!(j.advance(s.clone()).is_err());
    s.revision += 1;
    s.geo.as_mut().unwrap()[0].nodes.clear();
    assert!(s.validate(&[], s.sent_at).is_ok());
    let j = j.advance(s.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pool");
    persist(&file, &j).unwrap();
    let j: Journal = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert!(j.current.as_ref().unwrap().members.is_empty());
    assert!(j.retired_addresses.contains(&original.address));
    s.sent_at += 1;
    s.revision += 1;
    s.members.push(original);
    assert!(j.advance(s.clone()).is_err());
    s.members[0].generation += 1;
    assert!(j.advance(s.clone()).is_err());
    s.members[0].public_key = base64::encode([4; 32]);
    assert!(j.advance(s.clone()).is_ok());
    s.center_id = Uuid::new_v4().to_string();
    assert!(j.advance(s).is_err());
}

#[test]
fn both_clocks_and_fresh_path_proof_are_required() {
    let mut live = Live {
        data: Journal::default().advance(snapshot()).unwrap(),
        ..Default::default()
    };
    assert!(live.current().is_none());
    live.deadline = Some(Instant::now() + Duration::from_secs(60));
    assert!(live.current().is_some());
    live.data.current.as_mut().unwrap().sent_at = now() - 91_000;
    assert!(live.current().is_none());
    let mut p = ready_pool();
    let s = p.outcomes.get_mut("r2.test:21117").unwrap();
    s.observation
        .as_mut()
        .unwrap()
        .wss
        .as_mut()
        .unwrap()
        .admission = false;
    assert_eq!(s.reason(NativeOnly), None);
    assert_eq!(s.reason(Mixed), Some("admission_closed"));
    assert_eq!(s.reason(WebSocketOnly), Some("admission_closed"));
    s.observation.as_mut().unwrap().at = Instant::now() - FRESH;
    assert_eq!(s.reason(NativeOnly), Some("fleet_probe_stale"));
    s.excluded = Some("fleet_unavailable");
    assert_eq!(s.reason(Mixed), Some("fleet_unavailable"));
}

pub(super) fn ready_pool() -> Pool {
    let s = snapshot();
    let ok = probe::PathState {
        admission: true,
        error: None,
        latency: 3,
    };
    let mut p = Pool::default();
    for m in &s.members {
        p.outcomes.insert(
            m.address.clone(),
            Status {
                observation: Some(Observation {
                    at: Instant::now(),
                    wall: now(),
                    native: ok,
                    wss: (!m.wss_url.is_empty()).then_some(ok),
                }),
                excluded: None,
            },
        );
    }
    p.snapshot = Some(s);
    p
}

#[test]
fn priority_quality_and_empty_groups_respect_transport_and_admission() {
    let mut p = ready_pool();
    let geo = crate::geo_relay::runtime_snapshot();
    let a = "192.0.2.11".parse().unwrap();
    let b = "203.0.113.1".parse().unwrap();
    let choose = |p: &Pool, transport| p.choices(&geo, a, b, transport).map(|r| r.relay);
    assert_eq!(choose(&p, NativeOnly).as_deref(), Some("r1.test:21117"));
    assert_eq!(choose(&p, Mixed).as_deref(), Some("r2.test:21117"));
    let s = p.snapshot.as_mut().unwrap();
    s.members[0].sessions = 10;
    s.geo.as_mut().unwrap()[0].strategy = "quality".into();
    assert_eq!(choose(&p, NativeOnly).as_deref(), Some("r2.test:21117"));
    p.outcomes.get_mut("r2.test:21117").unwrap().excluded = Some("fleet_checking");
    assert_eq!(choose(&p, NativeOnly).as_deref(), Some("r1.test:21117"));
    assert_eq!(choose(&p, Mixed), None);
    p.snapshot.as_mut().unwrap().geo.as_mut().unwrap()[0]
        .nodes
        .clear();
    assert_eq!(choose(&p, NativeOnly), None);
}

#[test]
fn weighted_affinity_is_bidirectional_and_canonical_for_dual_stack_peers() {
    let mut p = ready_pool();
    p.snapshot.as_mut().unwrap().geo.as_mut().unwrap()[0].strategy = "weighted".into();
    let geo = crate::geo_relay::runtime_snapshot();
    let a = "192.0.2.10".parse().unwrap();
    let mapped = "::ffff:192.0.2.10".parse().unwrap();
    let mut primary = 0;
    for i in 0..4096u32 {
        let b = IpAddr::V4((0x0a000000 + i).into());
        let first = p.choices(&geo, a, b, NativeOnly).unwrap();
        let second = p.choices(&geo, b, mapped, NativeOnly).unwrap();
        assert_eq!(first.relay, second.relay);
        primary += usize::from(first.relay == "r1.test:21117");
    }
    assert!(
        (2900..=3250).contains(&primary),
        "3:1 selection count {primary}"
    );
}

#[test]
fn quality_dispatch_rechecks_the_group_even_when_both_nodes_remain_healthy() {
    use crate::relay_quality::DispatchPayload;
    use hbb_common::rendezvous_proto::{
        RelayQualityCandidate, RelayQualityDecision, RelayQualityOffer,
    };
    let mut p = ready_pool();
    let geo = crate::geo_relay::runtime_snapshot();
    let a = "192.0.2.11".parse().unwrap();
    let b = "203.0.113.1".parse().unwrap();
    let routes = |p: &Pool| p.choices(&geo, a, b, NativeOnly).unwrap().candidates;
    let r1 = "r1.test:21117";
    let r2 = "r2.test:21117";
    let decision = DispatchPayload::Decision(RelayQualityDecision {
        relay_server: r2.into(),
        ..Default::default()
    });
    let offer = |candidate: &str, fallback: &str, primary: &str| {
        DispatchPayload::Offer(RelayQualityOffer {
            fallback_relay: fallback.into(),
            primary_relay: primary.into(),
            candidates: vec![RelayQualityCandidate {
                relay_server: candidate.into(),
                ..Default::default()
            }],
            ..Default::default()
        })
    };
    p.snapshot.as_mut().unwrap().geo.as_mut().unwrap()[0].strategy = "quality".into();
    let original = routes(&p);
    p.snapshot.as_mut().unwrap().geo.as_mut().unwrap()[0].nodes.pop();
    let updated = routes(&p);
    for payload in [
        decision,
        offer(r2, r1, r1),
        offer(r1, r2, r1),
        offer(r1, r1, r2),
    ] {
        assert!(payload_in_pool(&payload, &original));
        assert!(!payload_in_pool(&payload, &updated));
    }
    assert!(payload_in_pool(&offer(r1, r1, r1), &updated));
    assert!(contains_route(&updated, "R1.TEST"));
    assert!(!contains_route(&updated, "unmapped.test:21117"));
}
