//! Integration cases for reply routing and the real WebRTC expiry clock.
use super::*;

#[test]
fn fleet_retired_address_rejection_precedes_wss_close() {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            sodiumoxide::init().unwrap();
            let port = reserve_hbbs_ports();
            let root = tempfile::Builder::new()
                .prefix("starry-fleet-response-")
                .tempdir()
                .unwrap()
                .keep();
            let (probe, _, ca, _, observed, task) = start_wss_probe(&root).await;
            let config = root.join("config.yaml");
            let state = root.join("state.json");
            let static_relay = "localhost:21117";
            let retired = "old.invalid:21117";
            let other = "offline.invalid:21117";
            fs::write(
                &config,
                profile_activation_websocket_config(static_relay, probe),
            )
            .unwrap();
            // Restart preserves revocations. Without a fresh sync even a relay
            // still listed in the last snapshot must stay unavailable.
            let (pk, _) = sign::gen_keypair();
            let journal = serde_json::json!({
                "current": {
                    "center_id": uuid::Uuid::new_v4().to_string(),
                    "revision": 2,
                    "sent_at": chrono::Utc::now().timestamp_millis(),
                    "lease_seconds": 90,
                    "members": [{
                        "id": uuid::Uuid::new_v4().to_string(),
                        "generation": 1,
                        "address": other,
                        "wss_url": "wss://offline.invalid/ws/relay",
                        "public_key": base64::encode(pk.as_ref()),
                        "weight": 1,
                        "checking": true,
                        "available": false,
                        "sessions": 0,
                        "bandwidth_bps": 0
                    }]
                },
                "retired": {},
                "retired_addresses": [retired],
                "server_key": ""
            });
            fs::write(&state, journal.to_string()).unwrap();
            let hbbs = Command::new(env!("CARGO_BIN_EXE_hbbs"))
                .arg("--port")
                .arg(port.to_string())
                .arg(format!("--starry-config={}", config.display()))
                .env("SSL_CERT_FILE", &ca)
                .env("STARRY_FLEET_STATE_FILE", &state)
                .env("ALWAYS_USE_RELAY", "N")
                .env("STARRY_WEBRTC_SIGNAL", "true")
                .env("RUST_LOG", "warn")
                .current_dir(&root)
                .spawn()
                .unwrap();
            let _env = TestEnvironment {
                children: vec![hbbs],
                tasks: vec![task],
                root,
            };
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], port + 2))).await;
            wait_for_wss_probe(&observed).await;
            let peer = "17773245";
            let mut target = connect_registered_websocket(port, peer, 40).await;
            for _ in 0..6 {
                for addr in [retired, other] {
                    let mut source = rtc_socket(port, true, false).await;
                    send_request_relay_ws(&mut source, peer, addr, "").await;
                    let ack = rtc_receive(&mut source).await;
                    assert_eq!(
                        ack.relay_response().refuse_reason,
                        "Relay no longer available"
                    );
                    assert!(ack.relay_response().relay_server.is_empty());
                }
            }
            assert_target_received_nothing(&mut target, "unavailable relay").await;
            // The answer is sent over a short connection separate from the
            // registration. Old peers can omit the id, the address or both.
            for addr in [retired, other, static_relay, ""] {
                for with_id in [false, true] {
                    let mut source = rtc_socket(port, true, false).await;
                    send_request_relay_ws(&mut source, peer, static_relay, "").await;
                    let request = rtc_receive(&mut target).await;
                    assert_eq!(request.request_relay().relay_server, static_relay);
                    let mut response = RendezvousMessage::new();
                    let rr = response.mut_relay_response();
                    rr.socket_addr = request.request_relay().socket_addr.clone();
                    rr.uuid = request.request_relay().uuid.clone();
                    rr.relay_server = addr.to_owned();
                    if with_id {
                        rr.set_id(peer.to_owned());
                    }
                    let mut reply_conn = rtc_socket(port, true, false).await;
                    rtc_send(&mut reply_conn, &response).await;
                    let msg = rtc_receive(&mut source).await;
                    assert!(msg.has_relay_response());
                    let reply = msg.relay_response();
                    if addr == retired || addr == other {
                        assert!(reply.relay_server.is_empty());
                        assert_eq!(reply.refuse_reason, "Relay no longer available");
                    } else {
                        assert_eq!(reply.relay_server, addr);
                        assert!(reply.refuse_reason.is_empty());
                    }
                }
            }
            // A bound WebRTC offer came from PunchHoleRequest. On this leg
            // 1.5.5 dials a RelayResponse even when refuse_reason is set.
            // The explicit RequestRelay acknowledgements above stay unchanged.
            let public = wait_for_server_key(&_env.root).await;
            let peer = "17773246";
            let mut target =
                connect_registered_via(port, peer, &[43; 16], &[42; 32], None, true).await;
            let key = format!("sha-256 {}AB", "AB:".repeat(31));
            let offer = rtc_description("offer", &key, "all");
            let answer = rtc_description("answer", &key, "all");
            for addr in [retired, other, static_relay] {
                let mut source = rtc_socket(port, true, false).await;
                rtc_send(&mut source, &rtc_punch(peer, &public, "", &offer)).await;
                let ph = expect_punch(rtc_receive(&mut target).await, static_relay);
                assert_eq!(ph.webrtc_sdp_offer, offer);
                let uuid = uuid::Uuid::new_v4().to_string();
                let mut response = rtc_reply(&ph, peer, &answer, &uuid);
                response.mut_relay_response().relay_server = addr.to_owned();
                let mut sender = rtc_socket(port, true, false).await;
                rtc_send(&mut sender, &response).await;
                let msg = rtc_receive(&mut source).await;
                if addr == static_relay {
                    assert_eq!(msg.relay_response().relay_server, static_relay);
                    assert_eq!(msg.relay_response().webrtc_sdp_answer, answer);
                    assert_eq!(msg.relay_response().uuid, uuid);
                } else {
                    assert!(
                        msg.has_punch_hole_response(),
                        "expected punch failure, got relay={} empty={} refused={}",
                        msg.has_relay_response(),
                        msg.relay_response().relay_server.is_empty(),
                        !msg.relay_response().refuse_reason.is_empty()
                    );
                    let failure = msg.punch_hole_response();
                    assert_eq!(failure.other_failure, "Relay no longer available");
                    assert!(failure.socket_addr.is_empty());
                    assert!(failure.pk.is_empty());
                    assert!(failure.relay_server.is_empty());
                    assert!(failure.webrtc_sdp_answer.is_empty());
                    assert!(!msg.has_relay_response());
                }
            }
        });
}

#[test]
#[ignore = "real 30-second negotiation lifetime and HBBS restart"]
fn webrtc_capacity_absolute_lifetime_and_restart() {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            sodiumoxide::init().unwrap();
            let port = reserve_hbbs_ports();
            let root = tempfile::Builder::new()
                .prefix("starry-webrtc-expire-")
                .tempdir()
                .unwrap()
                .keep();
            let (probe, _, ca, _, count, task) = start_wss_probe(&root).await;
            let config = root.join("config.yaml");
            let relay = "localhost:21117";
            fs::write(&config, websocket_load_config(relay, probe)).unwrap();
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_hbbs"));
            let log_path = root.join("test.log");
            cmd.arg("--port")
                .arg(port.to_string())
                .arg(format!("--starry-config={}", config.display()))
                .env("SSL_CERT_FILE", &ca)
                .env("ALWAYS_USE_RELAY", "N")
                .env("STARRY_WEBRTC_SIGNAL", "true")
                .env("RUST_LOG", "info")
                .current_dir(&root)
                .stdout(fs::File::create(&log_path).unwrap())
                .stderr(Stdio::inherit());
            let child = cmd.spawn().unwrap();
            let mut env = TestEnvironment {
                children: vec![child],
                tasks: vec![task],
                root,
            };
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], port + 2))).await;
            wait_for_wss_probe(&count).await;
            let public = wait_for_server_key(&env.root).await;
            let peer = "t3-starry-peer-1";
            let peer2 = "t3-starry-peer-2";
            let key = format!("sha-256 {}AB", "AB:".repeat(31));
            let offer = rtc_description("offer", &key, "all");
            let answer = rtc_description("answer", &key, "all");
            let mut target =
                connect_registered_via(port, peer, &[43; 16], &[42; 32], None, true).await;
            let mut second =
                connect_registered_via(port, peer2, &[45; 16], &[44; 32], None, true).await;
            // One source, one fingerprint and two different targets. Fill the
            // per-target limit before trying the other target.
            let mut active = Vec::new();
            for n in 0..33 {
                let mut controller = rtc_socket(port, true, false).await;
                rtc_send(&mut controller, &rtc_punch(peer, &public, "", &offer)).await;
                let ph = expect_punch(rtc_receive(&mut target).await, relay);
                if n == 32 {
                    assert!(ph.webrtc_sdp_offer.is_empty());
                    let mut response = rtc_socket(port, true, false).await;
                    rtc_send(&mut response, &rtc_reply(&ph, peer, &answer, "overflow")).await;
                    let msg = rtc_receive(&mut controller).await;
                    assert!(msg.relay_response().webrtc_sdp_answer.is_empty());
                    assert_eq!(msg.relay_response().relay_server, relay);
                } else {
                    assert_eq!(ph.webrtc_sdp_offer, offer);
                    active.push((controller, ph));
                }
            }
            let mut extra = rtc_socket(port, true, false).await;
            rtc_send(&mut extra, &rtc_punch(peer2, &public, "", &offer)).await;
            let other = expect_punch(rtc_receive(&mut second).await, relay);
            assert_eq!(other.webrtc_sdp_offer, offer);
            let last = Instant::now();
            for (n, (ctrl, ph)) in active.iter_mut().enumerate().rev() {
                let value = format!("test-control-{n}");
                let mut peer_tx = rtc_socket(port, true, false).await;
                rtc_send(
                    &mut peer_tx,
                    &rtc_candidate("", ph.socket_addr.clone(), &key, &value),
                )
                .await;
                rtc_expect_ice(ctrl, &key, &value).await;
            }
            let boundary = "Q".repeat(4096);
            let mut tx = rtc_socket(port, true, false).await;
            rtc_send(
                &mut tx,
                &rtc_candidate("", other.socket_addr.clone(), &key, &boundary),
            )
            .await;
            rtc_expect_ice(&mut extra, &key, &boundary).await;
            let mut oversized = rtc_socket(port, true, false).await;
            rtc_send(
                &mut oversized,
                &rtc_candidate("", other.socket_addr.clone(), &key, &"Q".repeat(4097)),
            )
            .await;
            assert_target_received_nothing(&mut extra, "oversized candidate").await;
            let mut reply = rtc_socket(port, true, false).await;
            rtc_send(&mut reply, &rtc_reply(&other, peer2, &answer, "other")).await;
            assert_eq!(
                rtc_receive(&mut extra)
                    .await
                    .relay_response()
                    .webrtc_sdp_answer,
                answer
            );
            rtc_send(
                &mut extra,
                &rtc_candidate(peer2, Bytes::new(), &key, "back-to-peer2"),
            )
            .await;
            rtc_expect_ice(&mut second, &key, "back-to-peer2").await;
            assert_target_received_nothing(&mut target, "cross-target candidate").await;
            // Preserve device registration independently of the attempt deadline.
            for _ in 0..3 {
                sleep(Duration::from_secs(9)).await;
                for socket in [&mut target, &mut second] {
                    socket
                        .send(Message::Binary(Vec::new().into()))
                        .await
                        .unwrap();
                }
            }
            sleep(Duration::from_millis(31250).saturating_sub(last.elapsed())).await;
            let mut stale = rtc_socket(port, true, false).await;
            rtc_send(
                &mut stale,
                &rtc_candidate("", other.socket_addr.clone(), &key, "after-expiry"),
            )
            .await;
            assert_target_received_nothing(&mut extra, "expired controller").await;
            let (ctrl, expired) = &mut active[0];
            let mut expired_reply = rtc_socket(port, true, false).await;
            rtc_send(
                &mut expired_reply,
                &rtc_reply(expired, peer, &answer, "expired"),
            )
            .await;
            let msg = rtc_receive(ctrl).await;
            assert_eq!(msg.relay_response().relay_server, relay);
            assert_eq!(msg.relay_response().uuid, "expired");
            assert!(msg.relay_response().webrtc_sdp_answer.is_empty());
            assert!(!msg.relay_response().pk().is_empty());
            let logs = fs::read_to_string(&log_path).unwrap();
            for blocked in [
                offer.as_str(),
                answer.as_str(),
                key.as_str(),
                "test-control-",
                boundary.as_str(),
            ] {
                assert!(!logs.contains(blocked), "sensitive material in log");
            }
            let stats = logs
                .lines()
                .rev()
                .find(|l| l.contains("STARRY_WEBRTC_STATS"))
                .unwrap_or("");
            println!(
                "elapsed_ms={} aggregate={}",
                last.elapsed().as_millis(),
                stats
            );
            assert!(stats.contains("webrtc_active: 0 "));
            assert!(stats.contains("webrtc_expired_total: 33 "));
            // Kill HBBS with one attempt still pending, then verify a new
            // registration only consumes an answer to its own fresh request.
            let mut before = rtc_socket(port, true, false).await;
            rtc_send(&mut before, &rtc_punch(peer, &public, "", &offer)).await;
            let pending = expect_punch(rtc_receive(&mut target).await, relay);
            assert_eq!(pending.webrtc_sdp_offer, offer);
            env.children[0].kill().unwrap();
            env.children[0].wait().unwrap();
            let next = count.load(Ordering::SeqCst) + 1;
            env.children.push(cmd.spawn().unwrap());
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], port + 2))).await;
            wait_for_wss_probe_count(&count, next).await;
            let mut new_target =
                connect_registered_via(port, peer, &[43; 16], &[42; 32], None, true).await;
            let mut after = rtc_socket(port, true, false).await;
            rtc_send(&mut after, &rtc_punch(peer, &public, "", &offer)).await;
            let fresh = expect_punch(rtc_receive(&mut new_target).await, relay);
            assert_eq!(fresh.webrtc_sdp_offer, offer);
            assert_ne!(fresh.socket_addr, pending.socket_addr);
            let mut old_tx = rtc_socket(port, true, false).await;
            rtc_send(
                &mut old_tx,
                &rtc_candidate("", pending.socket_addr.clone(), &key, "before-restart"),
            )
            .await;
            let mut old_rr = rtc_socket(port, true, false).await;
            rtc_send(&mut old_rr, &rtc_reply(&pending, peer, &answer, "old")).await;
            assert_target_received_nothing(&mut after, "stale reply on restart").await;
            let mut fresh_tx = rtc_socket(port, true, false).await;
            rtc_send(&mut fresh_tx, &rtc_reply(&fresh, peer, &answer, "fresh")).await;
            let msg = rtc_receive(&mut after).await;
            assert_eq!(msg.relay_response().uuid, "fresh");
            assert_eq!(msg.relay_response().webrtc_sdp_answer, answer);
        });
}
