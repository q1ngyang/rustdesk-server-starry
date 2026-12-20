use super::*;

#[test]
fn delivery_probes_are_directional_and_only_follow_ws_payload() {
    const STEP: usize = 256 * 1024;
    let ip = std::net::Ipv4Addr::LOCALHOST.into();
    let mut ws = paths::Leg::new(-1, ip, true, None);
    let mut other = paths::Leg::new(-1, ip, true, None);
    let mut native = paths::Leg::new(-1, ip, false, None);
    assert!(!native.delivery_probe(4 * STEP));
    assert!(!ws.delivery_probe(STEP - 1));
    assert!(!other.delivery_probe(1));
    assert!(ws.delivery_probe(2));
    assert!(!ws.delivery_probe(0));
    assert!(ws.delivery_probe(STEP - 1));
    assert!(other.delivery_probe(3 * STEP));
    assert!(!other.delivery_probe(0));
    assert!(!other.delivery_probe(STEP - 2));
    assert!(other.delivery_probe(1));
}

fn code(gen: u64) -> String {
    format!(
        "12345678-1234-1234-1234-123456789abc.99887766-0000-1111-2222-444455556666.{gen}.test-only"
    )
}

#[test]
fn private_identity_restarts_and_explicit_repair() {
    sodiumoxide::init().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("private");
    let _lock = lock(&dir).unwrap();
    assert!(lock(&dir).is_err());
    let url = "https://centre.test";
    let mut stored = load(&dir, url.into(), &code(1), false).unwrap();
    stored.counter = 19;
    stored.paired = true;
    persist(&dir, &stored).unwrap();
    for input in ["".to_owned(), code(1), code(2)] {
        let restarted = load(&dir, url.into(), &input, false).unwrap();
        assert!(restarted.paired);
        assert_eq!(restarted.counter, 19);
        assert_eq!(keys(&stored).unwrap().0, keys(&restarted).unwrap().0);
    }
    for input in ["".to_owned(), code(1)] {
        let resumed = load(&dir, url.into(), &input, true).unwrap();
        assert_eq!(resumed.counter, 19);
        assert_eq!(keys(&stored).unwrap().0, keys(&resumed).unwrap().0);
    }
    assert!(load(&dir, "https://other.test".into(), &code(2), true).is_err());
    assert!(load(&dir, url.into(), &code(2).replace("9988", "1111"), true).is_err());
    let repaired = load(&dir, url.into(), &code(2), true).unwrap();
    assert_ne!(keys(&stored).unwrap().0, keys(&repaired).unwrap().0);
    assert_eq!(repaired.counter, 0);
    assert!(!repaired.paired);
    let interrupted = load(&dir, url.into(), &code(2), true).unwrap();
    assert_eq!(keys(&repaired).unwrap().0, keys(&interrupted).unwrap().0);
    assert!(load(&dir, url.into(), &code(1), true).is_err());
}

#[test]
fn pairing_is_outbound_https_origin_only() {
    for bad in [
        "http://localhost",
        "https://user@host",
        "https://centre.test/dash/",
        "https://centre.test/?next=elsewhere",
        "https://centre.test/#foo",
    ] {
        assert!(origin(bad).is_err());
    }
    assert_eq!(
        origin("https://centre.test:8443/").unwrap(),
        "https://centre.test:8443"
    );
    assert!(parse_code(&code(0)).is_err());
}

#[test]
fn proof_binds_both_ids_generation_transport_nonce_and_live_capacity() {
    sodiumoxide::init().unwrap();
    let (public, signing) = sign::gen_keypair();
    let node = Node {
        signing,
        id: parse_code(&code(1)).unwrap(),
        gate: RwLock::new(Gate {
            key: base64::encode([1; 32]),
            wss: true,
            checking_or_active: true,
            ..Gate::default()
        }),
    };
    let challenge = format!(
        "starry-fleet/v1/challenge\n{}\n{}\n1\nwss\n{}",
        node.id.center_id,
        node.id.node_id,
        base64::encode([2; 32])
    );
    let status = |capacity| {
        let reply = node
            .challenge(challenge.as_bytes(), true, capacity)
            .unwrap();
        let sig = sign::Signature::from_bytes(&reply[..64]).unwrap();
        let mut signed = challenge.as_bytes().to_vec();
        signed.push(reply[64]);
        assert!(sign::verify_detached(&sig, &signed, &public));
        reply[64]
    };
    assert_eq!(status(true), 0);
    node.gate.write().unwrap().until = Some(boot_ms() + 10_000);
    assert_eq!(status(true), 1);
    assert_eq!(status(false), 0);
    assert!(node.challenge(challenge.as_bytes(), false, true).is_none());
    for wrong in [
        challenge.replace("9988", "1111"),
        challenge.replace("12345678", "20000000"),
        challenge.replace("\n1\n", "\n2\n"),
        format!("{challenge}\n"),
        challenge.trim_end_matches('=').to_owned(),
    ] {
        assert!(node.challenge(wrong.as_bytes(), true, true).is_none());
    }
    node.gate.write().unwrap().draining = true;
    assert_eq!(status(true), 0);
    {
        let mut gate = node.gate.write().unwrap();
        gate.draining = false;
        gate.until = Some(boot_ms());
    }
    assert_eq!(status(true), 0);
    node.close();
    assert!(node.challenge(challenge.as_bytes(), true, true).is_none());
}

#[test]
fn limits_are_positive_and_per_session_is_bounded() {
    let first = Limits {
        max_sessions: 1,
        bandwidth_mbps: 10,
        single_mbps: 2,
    };
    assert!(first.valid());
    assert!(!Limits {
        single_mbps: 11,
        ..first
    }
    .valid());
    assert!(!Limits {
        max_sessions: 0,
        ..first
    }
    .valid());
    assert!(!Limits {
        bandwidth_mbps: 1_000_001,
        ..first
    }
    .valid());
}
