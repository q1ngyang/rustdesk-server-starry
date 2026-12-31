use base64::{encode_config, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use hbb_common::{
    timeout,
    tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        runtime::Builder,
        time::{sleep, Duration},
    },
};
use rcgen::{
    BasicConstraints, Certificate as GeneratedCertificate, CertificateParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, SanType, PKCS_ECDSA_P256_SHA256,
};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    ClientConfig, RootCertStore,
};
use serde_json::{json, Value};
use sodiumoxide::crypto::sign;
use std::{
    collections::HashMap,
    fs,
    net::{SocketAddr, TcpListener as StdTcpListener, UdpSocket as StdUdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_rustls::TlsConnector;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const CLIENT_URI: &str = "spiffe://kessoku.example/control-agent-test";
const WRONG_CLIENT_URI: &str = "spiffe://untrusted.example/control-agent-test";
const ISSUER: &str = "https://kessoku.example.test";
const REQUEST_ID: &str = "018f47d2-4ab0-7def-8b51-2a7d23b82910";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const ALL_SCOPES: &str = "starry.control.read starry.peer.verify starry.relay.read starry.relay.simulate starry.config.read starry.config.validate starry.config.plan starry.config.apply starry.config.rollback starry.runtime.reload";
const CONFIG_A: &str = "version: 4\nrelay_servers:\n  - 192.0.2.10:21117\n";
const CONFIG_B: &str = "version: 4\nrelay_servers:\n  - 192.0.2.20:21117\n";
const CONFIG_REJECTED: &str = r#"version: 3
relay_servers:
  - relay-rejected.example.test:21117
connection_auth:
  mode: audit
  issuer: https://api.example.test
  audience: rustdesk-connect
  jwks:
    file: missing-jwks.json
"#;
static CONTROL_AGENT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Environment {
    agent: Child,
    hbbs: Child,
    root: PathBuf,
}

impl Drop for Environment {
    fn drop(&mut self) {
        let _ = self.agent.kill();
        let _ = self.agent.wait();
        let _ = self.hbbs.kill();
        let _ = self.hbbs.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct TestIdentity {
    ca_der: Vec<u8>,
    client_der: Vec<u8>,
    client_key: Vec<u8>,
    wrong_client_der: Vec<u8>,
    wrong_client_key: Vec<u8>,
    untrusted_client_der: Vec<u8>,
    untrusted_client_key: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Value,
}

async fn start_control_pair(
    access_enabled: bool,
    post_write_delay_ms: Option<u64>,
) -> (
    Environment,
    u16,
    SocketAddr,
    String,
    TestIdentity,
    sign::SecretKey,
) {
    sodiumoxide::init().unwrap();
    let hbbs_port = reserve_hbbs_ports();
    let agent_port = reserve_tcp_port();
    let root = std::env::temp_dir().join(format!(
        "starry-control-agent-{}-{hbbs_port}-{agent_port}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("tls")).unwrap();
    fs::create_dir_all(root.join("control-auth")).unwrap();
    write_managed_config(&root, CONFIG_A.as_bytes());
    write_local_control_token(&root);

    let instance_id = uuid::Uuid::now_v7().to_string();
    fs::write(root.join("instance-id"), format!("{instance_id}\n")).unwrap();
    let identity = write_tls_identity(&root);
    let (service_public, service_secret) = sign::gen_keypair();
    fs::write(
        root.join("control-auth/kessoku-control.key"),
        encode_config(&service_secret.0, STANDARD_NO_PAD),
    )
    .unwrap();
    fs::write(
        root.join("control-auth/jwks.json"),
        serde_json::to_vec_pretty(&json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "use": "sig",
                "alg": "EdDSA",
                "kid": "control-test-key",
                "key_ops": ["verify"],
                "x": encode_config(service_public.0, URL_SAFE_NO_PAD)
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut agent_yaml = agent_config(hbbs_port, agent_port);
    if access_enabled {
        agent_yaml = agent_yaml.replace("write_enabled: true", "write_enabled: false");
        agent_yaml.push_str("\npeer_access_enabled: true\n");
    }
    fs::write(root.join("agent.yaml"), agent_yaml).unwrap();

    let hbbs = Command::new(env!("CARGO_BIN_EXE_hbbs"))
        .arg("--port")
        .arg(hbbs_port.to_string())
        .arg(format!(
            "--starry-config={}",
            root.join("config.yaml").display()
        ))
        .env("TEST_HBBS", "no")
        .env("RUST_LOG", "warn")
        .env("STARRY_FLEET_STATE_FILE", root.join("fleet.json"))
        .env(
            "STARRY_LOCAL_CONTROL_TOKEN_FILE",
            root.join("local-control.token"),
        )
        .current_dir(&root)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_until_listening(SocketAddr::from(([127, 0, 0, 1], hbbs_port - 1))).await;
    let mut agent = Command::new(env!("CARGO_BIN_EXE_starry-control-agent"));
    let stderr = if let Some(delay) = post_write_delay_ms {
        agent.env("STARRY_TEST_POST_WRITE_DELAY_MS", delay.to_string());
        Stdio::from(fs::File::create(root.join("lifecycle.log")).unwrap())
    } else {
        Stdio::inherit()
    };
    let agent = agent
        .arg(root.join("agent.yaml"))
        .env("RUST_LOG", "warn")
        .current_dir(&root)
        .stdout(Stdio::inherit())
        .stderr(stderr)
        .spawn()
        .unwrap();
    let environment = Environment {
        agent,
        hbbs,
        root: root.clone(),
    };
    let agent_address = SocketAddr::from(([127, 0, 0, 1], agent_port));
    wait_until_listening(agent_address).await;

    (
        environment,
        hbbs_port,
        agent_address,
        instance_id,
        identity,
        service_secret,
    )
}

#[test]
fn ordinary_peer_reports_survive_restart_without_bypassing_activation_or_starving_management() {
    let _guard = CONTROL_AGENT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use hbb_common::{
                protobuf::Message as _,
                rendezvous_proto::{
                    register_pk_response, rendezvous_message, RegisterPeer, RegisterPk,
                    RendezvousMessage,
                },
                udp::FramedSocket,
            };
            let (mut env, port, address, instance, identity, secret) = start_control_pair(true, None).await;
            let client = client_config(
                &identity.ca_der,
                Some((&identity.client_der, &identity.client_key)),
            );
            let token = service_token(
                &secret,
                &instance,
                CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Active,
                None,
            );
            let verify = |body| {
                request_json(
                    address,
                    client.clone(),
                    "POST",
                    "/control/v1/peers:verify",
                    Some(&token),
                    &[],
                    Some(body),
                )
            };
            let manage = || {
                request_json(
                    address,
                    client.clone(),
                    "GET",
                    "/control/v1/capabilities",
                    Some(&token),
                    &[],
                    None,
                )
            };
            let server = SocketAddr::from(([127, 0, 0, 1], port));
            let mut peers = Vec::new();
            let mut sockets = Vec::new();
            let mut active = Value::Null;
            for n in 1..=10u8 {
                let mut socket = FramedSocket::new("127.0.0.1:0").await.unwrap();
                let id = format!("4011000{n:02}");
                let uuid = vec![n; if n == 10 { 16 } else { 32 }];
                let body = json!({"id":id,"uuid":base64::encode(&uuid)});
                assert_eq!(verify(body.clone()).await.body["registered"], false);
                let mut msg = RendezvousMessage::new();
                msg.set_register_peer(RegisterPeer {
                    id: id.clone(),
                    ..Default::default()
                });
                socket.send(&msg, server).await.unwrap();
                socket.next_timeout(3000).await.unwrap().unwrap();
                let mut pk = RegisterPk {
                    id,
                    uuid: uuid.into(),
                    pk: vec![n; 32].into(),
                    ..Default::default()
                };
                if n == 10 {
                    pk.activation_epoch = 1;
                    pk.activation_id = vec![42; 16].into();
                }
                msg.set_register_pk(pk);
                socket.send(&msg, server).await.unwrap();
                let (bytes, _) = socket.next_timeout(3000).await.unwrap().unwrap();
                let Some(rendezvous_message::Union::RegisterPkResponse(ack)) =
                    RendezvousMessage::parse_from_bytes(&bytes).unwrap().union
                else {
                    panic!("registration failed")
                };
                assert_eq!(
                    ack.result.enum_value().ok(),
                    Some(register_pk_response::Result::OK)
                );
                if n == 10 {
                    active = body.clone();
                    active["activation_epoch"] = json!(1);
                    active["activation_id"] = json!(base64::encode([42; 16]));
                    active["route_leases"] = json!([base64::encode(&ack.route_lease)]);
                }
                peers.push(body);
                sockets.push(socket);
            }
            // Bypass the Agent decoder to exercise HBBS's independent shape check.
            let local = |params: Value| async move {
                let mut stream = TcpStream::connect(("127.0.0.1", port - 1)).await.unwrap();
                let payload = serde_json::to_vec(
                    &json!({"method":"peer.verify","request_id":"ordinary-local",
                    "auth_token":"localControlTokenForOrdinaryIntegration01","params":params}),
                )
                .unwrap();
                stream.write_all(b"STARRYCTL/1\n").await.unwrap();
                stream.write_u32(payload.len() as u32).await.unwrap();
                stream.write_all(&payload).await.unwrap();
                let mut magic = [0u8; 12];
                stream.read_exact(&mut magic).await.unwrap();
                assert_eq!(&magic, b"STARRYCTL/1\n");
                let n = stream.read_u32().await.unwrap();
                assert!(n < 4096);
                let mut output = vec![0; n as usize];
                stream.read_exact(&mut output).await.unwrap();
                let response: Value = serde_json::from_slice(&output).unwrap();
                assert_eq!(response["ok"], true);
                response["result"]["registered"].as_bool().unwrap()
            };
            assert!(local(peers[0].clone()).await);
            assert!(local(active.clone()).await);
            for body in &peers {
                let res = verify(body.clone()).await;
                assert_eq!(res.status, 200);
                assert_eq!(res.body, json!({"registered":true,"instance_id":instance}));
            }
            assert_eq!(verify(active.clone()).await.body["registered"], true);
            for (key, invalid) in [
                ("activation_epoch", json!(0)),
                ("activation_epoch", json!(2)),
                ("activation_id", json!(base64::encode([43; 16]))),
                ("route_leases", json!([base64::encode([99; 32])])),
                ("route_leases", json!([])),
            ] {
                let mut bad = active.clone();
                bad[key] = invalid;
                assert_eq!(verify(bad).await.body["registered"], false);
                for field in [Value::Null, active[key].clone()] {
                    let mut partial = peers[0].clone();
                    partial[key] = field;
                    assert!(!local(partial.clone()).await);
                    assert_eq!(verify(partial).await.status, 400);
                }
            }
            for bad in [
                json!({"id":peers[0]["id"],"uuid":peers[1]["uuid"]}),
                json!({"id":peers[0]["id"],"uuid":base64::encode([1;16])}),
                json!({"id":"401100001 ","uuid":peers[0]["uuid"]}),
            ] {
                assert_eq!(verify(bad).await.body["registered"], false);
            }
            let mut malformed = peers[0].clone();
            malformed["uuid"] = json!("***");
            assert_eq!(verify(malformed).await.status, 400);
            assert_eq!(manage().await.body["capabilities"]["peer_access"],1);
            let caps = manage().await.body;
            assert_eq!(caps["capabilities"]["peer_access_state"], 1);
            assert_eq!(caps["capabilities"]["peer_access_scope"], 1);
            assert!(caps["capabilities"].get("peer_source_proof").is_none());
            let read=service_token(&secret,&instance,CLIENT_URI,"starry.peer.read",TokenTime::Active,None);
            let query=|body|request_json(address,client.clone(),"POST","/control/v1/peers:state",Some(&read),&[],Some(body));
            let key=|n:usize|json!({"instance_id":instance,"id":peers[n]["id"],"uuid":peers[n]["uuid"]});
            let status = query(key(0)).await.body;
            assert_eq!(status["state"],"ready");
            assert_eq!(status["transport"],"native");
            assert_eq!(status["instance_id"],instance);
            assert_eq!(status["enforcement"]["unidentified_source"],"compat");
            assert_eq!(status["enforcement"]["existing_sessions"],"unaffected");
            let mut bad=key(0);
            bad["instance_id"]=json!("wrong");
            assert_eq!(query(bad).await.status,403);
            assert_eq!(query(peers[0].clone()).await.status,400);
            let mut bad=key(0);
            bad["blocked"]=json!(true);
            assert_eq!(query(bad).await.status,400);
            let mut mismatch=key(0);
            mismatch["uuid"]=peers[1]["uuid"].clone();
            assert_eq!(query(mismatch.clone()).await.body["state"],"unregistered");
            let grant=service_token(&secret,&instance,CLIENT_URI,"starry.peer.access",TokenTime::Active,None);
            let access=|body|request_json(address,client.clone(),"POST","/control/v1/peers:access",Some(&grant),&[],Some(body));
            let change=|n:usize,blocked:bool|json!({"id":peers[n]["id"],"uuid":peers[n]["uuid"],"blocked":blocked});
            assert_eq!(request_json(address,client.clone(),"POST","/control/v1/peers:access",Some(&read),&[],Some(change(0,true))).await.status,403);
            assert_eq!(request_json(address,client.clone(),"POST","/control/v1/peers:state",Some(&grant),&[],Some(key(0))).await.status,403);
            let denied=request_json(address,client.clone(),"POST","/control/v1/peers:access",Some(&token),&[],Some(change(0,true))).await;
            assert_problem(&denied,403,"SCOPE_DENIED");
            let mut wrong=change(0,true);
            wrong["uuid"]=peers[1]["uuid"].clone();
            assert_eq!(access(wrong).await.body,json!({"instance_id":instance,"registered":false,"blocked":false}));
            assert_eq!(access(peers[0].clone()).await.status,400);
            let mut malformed=change(0,true);
            malformed["extra"]=json!(0);
            assert_eq!(access(malformed).await.status,400);
            let registration=|n:usize|{
                let mut msg=RendezvousMessage::new();
                msg.set_register_pk(RegisterPk{
                    id:peers[n]["id"].as_str().unwrap().to_owned(),
                    uuid:vec![n as u8+1;32].into(),
                    pk:vec![n as u8+1;32].into(),
                    ..Default::default()
                });
                msg
            };
            let register=|mut socket:FramedSocket,msg:RendezvousMessage| async move {
                socket.send(&msg,server).await.unwrap();
                let (bytes,_)=socket.next_timeout(3000).await.unwrap().unwrap();
                let Some(rendezvous_message::Union::RegisterPkResponse(ack))=RendezvousMessage::parse_from_bytes(&bytes).unwrap().union else {panic!("register ack")};
                ack.result.enum_value().unwrap()
            };
            for _ in 0..2{
                assert_eq!(access(change(0,true)).await.body,json!({"instance_id":instance,"registered":true,"blocked":true}));
            }
            assert_eq!(query(key(0)).await.body["state"],"blocked");
            assert_eq!(query(mismatch).await.body["blocked"],false);
            let mut wrong=change(0,false);
            wrong["uuid"]=peers[1]["uuid"].clone();
            assert_eq!(access(wrong).await.body["registered"],false);
            assert_eq!(register(FramedSocket::new("127.0.0.1:0").await.unwrap(),registration(0)).await,register_pk_response::Result::SERVER_ERROR);
            assert_eq!(register(FramedSocket::new("127.0.0.1:0").await.unwrap(),registration(1)).await,register_pk_response::Result::OK);
            assert_eq!(verify(peers[0].clone()).await.body["registered"],true);
            assert_eq!(access(change(9,true)).await.body["blocked"],true);
            assert_eq!(verify(active.clone()).await.body["registered"],false);
            assert_eq!(access(change(9,false)).await.body["blocked"],false);
            assert_eq!(verify(active.clone()).await.body["registered"],false);
            env.hbbs.kill().unwrap();
            env.hbbs.wait().unwrap();
            assert_eq!(verify(peers[0].clone()).await.status, 503);
            env.hbbs = spawn_hbbs(&env.root, port);
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], port - 1))).await;
            assert_eq!(query(key(0)).await.body["state"],"blocked");
            assert_eq!(query(key(1)).await.body["state"],"offline");
            assert_eq!(query(key(9)).await.body["state"],"awaiting_registration");
            assert_eq!(verify(active).await.body["registered"], false);
            assert_eq!(register(FramedSocket::new("127.0.0.1:0").await.unwrap(),registration(0)).await,register_pk_response::Result::SERVER_ERROR);
            for _ in 0..2{
                assert_eq!(access(change(0,false)).await.body,json!({"instance_id":instance,"registered":true,"blocked":false}));
            }
            let mut ping = RendezvousMessage::new();
            ping.set_register_peer(RegisterPeer{id:peers[0]["id"].as_str().unwrap().into(),..Default::default()});
            sockets[0].send(&ping,server).await.unwrap();
            let (bytes,_) = sockets[0].next_timeout(3000).await.unwrap().unwrap();
            assert!(RendezvousMessage::parse_from_bytes(&bytes).unwrap().register_peer_response().request_pk);
            assert_eq!(query(key(0)).await.body["state"],"awaiting_registration");
            assert_eq!(register(FramedSocket::new("127.0.0.1:0").await.unwrap(),registration(0)).await,register_pk_response::Result::OK);
            assert_eq!(query(key(0)).await.body["state"],"ready");
            assert_eq!(access(change(0,false)).await.body["blocked"],false);
            assert_eq!(query(key(0)).await.body["state"],"ready");
            for round in 0..13 {
                let results =
                    hbb_common::futures_util::future::join_all(peers.iter().cloned().map(&verify))
                        .await;
                let admin = manage().await;
                assert_eq!(admin.status, 200);
                for result in results {
                    if result.status == 429 {
                        assert!(round >= 7);
                        assert_eq!(result.body["retryable"], true);
                        let wait = result.headers["retry-after"].parse::<u64>().unwrap();
                        assert!((1..=60).contains(&wait));
                        if std::env::var_os("STARRY_TEST_WAIT_RATE_RESET").is_some() {
                            sleep(Duration::from_secs(wait)).await;
                            assert_eq!(verify(peers[0].clone()).await.body["registered"], true);
                        }
                        return;
                    }
                    assert_eq!(result.status, 200);
                    assert_eq!(result.body["registered"], true);
                }
            }
            panic!("peer verification limit was not enforced")
        });
}

#[test]
fn control_agent_enforces_dual_auth_and_atomic_config_transactions() {
    let _guard = CONTROL_AGENT_TEST_LOCK.lock().unwrap();
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (_environment, hbbs_port, agent_address, instance_id, identity, service_secret) =
                start_control_pair(false, None).await;
            let agent_port = agent_address.port();
            let root = _environment.root.clone();
            let allowed_client = client_config(
                &identity.ca_der,
                Some((&identity.client_der, &identity.client_key)),
            );
            let wrong_client = client_config(
                &identity.ca_der,
                Some((&identity.wrong_client_der, &identity.wrong_client_key)),
            );
            let no_certificate = client_config(&identity.ca_der, None);
            assert!(http_request(
                agent_address,
                no_certificate,
                "GET",
                "/control/v1/capabilities",
                &[],
                None,
            )
            .await
            .is_err());
            let untrusted_client = client_config(
                &identity.ca_der,
                Some((
                    &identity.untrusted_client_der,
                    &identity.untrusted_client_key,
                )),
            );
            assert!(http_request(
                agent_address,
                untrusted_client,
                "GET",
                "/control/v1/capabilities",
                &[],
                None,
            )
            .await
            .is_err());

            let valid_token = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Active,
                None,
            );
            let denied_certificate = request_json(
                agent_address,
                wrong_client,
                "GET",
                "/control/v1/capabilities",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            assert_problem(&denied_certificate, 403, "CLIENT_CERT_DENIED");

            let missing_token = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                None,
                &[],
                None,
            )
            .await;
            assert_problem(&missing_token, 401, "AUTH_REQUIRED");

            let expired = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Expired,
                None,
            );
            let expired_response = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&expired),
                &[],
                None,
            )
            .await;
            assert_problem(&expired_response, 401, "TOKEN_EXPIRED");

            let wrong_audience = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Active,
                Some("urn:starry-control:not-this-instance"),
            );
            let wrong_audience_response = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&wrong_audience),
                &[],
                None,
            )
            .await;
            assert_problem(&wrong_audience_response, 401, "TOKEN_INVALID");

            let wrong_azp = service_token(
                &service_secret,
                &instance_id,
                WRONG_CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Active,
                None,
            );
            let wrong_azp_response = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&wrong_azp),
                &[],
                None,
            )
            .await;
            assert_problem(&wrong_azp_response, 401, "TOKEN_INVALID");

            let insufficient = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                "starry.config.read",
                TokenTime::Active,
                None,
            );
            let insufficient_response = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&insufficient),
                &[],
                None,
            )
            .await;
            assert_problem(&insufficient_response, 403, "SCOPE_DENIED");

            let capabilities = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&valid_token),
                &[("X-Request-ID", REQUEST_ID)],
                None,
            )
            .await;
            assert_eq!(capabilities.status, 200);
            for response in [&capabilities, &insufficient_response] {
                assert_eq!(
                    response.headers.get("connection").map(String::as_str),
                    Some("close")
                );
            }
            assert_eq!(
                capabilities.headers.get("x-request-id").map(String::as_str),
                Some(REQUEST_ID)
            );
            assert_eq!(capabilities.body["instance"]["id"], instance_id);
            assert_eq!(
                capabilities.body["instance"]["starry_version"],
                format!("{}-patch-v{}", env!("CARGO_PKG_VERSION"), include_str!("../PATCH_VERSION").trim())
            );
            assert_eq!(capabilities.body["capabilities"]["config_transaction"], 1);
            assert_eq!(capabilities.body["capabilities"]["peer_registry"], 2);
            assert!(capabilities.body["capabilities"].get("peer_access_state").is_none());
            assert!(capabilities.body["capabilities"].get("peer_access").is_none());
            assert_eq!(capabilities.body["capabilities"]["relay_probe_protocol"], 1);
            assert_eq!(capabilities.body["capabilities"]["relay_load_protocol"], 1);
            assert_eq!(
                capabilities.body["capabilities"]["profile_activation_lease"],
                1
            );

            let relay_read_only = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                "starry.relay.read",
                TokenTime::Active,
                None,
            );
            let relays = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/relays",
                Some(&relay_read_only),
                &[],
                None,
            )
            .await;
            assert_eq!(relays.status, 200);
            assert_eq!(relays.body["profile_activation"]["protocol_version"], 1);
            assert!(relays.body["relays"][0]["capabilities"]["relay_probe_protocol"].is_null());
            for legacy_null in [
                "telemetry_schema",
                "process_instance_id",
                "telemetry_sequence",
                "uptime_seconds",
                "active_sessions",
                "pending_pairs",
                "bandwidth_bps",
                "capacity_sessions",
                "draining",
                "admission_open",
            ] {
                assert!(
                    relays.body["relays"][0]["websocket"][legacy_null].is_null(),
                    "legacy field {legacy_null} must be null: {}",
                    relays.body
                );
            }
            assert!(relays.body["quality"]["offer_skip_reasons"].is_object());
            assert!(relays.body["quality"]["fallback_reasons"].is_object());
            assert!(relays.body["quality"]["relay_selections"].is_object());
            assert_eq!(relays.body["quality"]["protocol_version"], 1);
            assert_eq!(relays.body["quality"]["strategy"], "adaptive");
            for counter in [
                "primary_probes",
                "primary_accepted",
                "expansions_triggered",
                "p2p_cancellations",
                "estimated_probe_attempts_saved",
                "expanded_decisions",
                "stage_timeouts",
            ] {
                assert!(
                    relays.body["quality"][counter].is_number(),
                    "quality counter {counter} missing: {}",
                    relays.body
                );
            }
            assert_eq!(
                relays.body["relays"][0]["websocket"]["stale"].as_bool(),
                Some(true),
                "relay inventory: {}",
                relays.body
            );
            let serialized_inventory = serde_json::to_string(&relays.body).unwrap();
            for forbidden in [
                "allocation_id",
                "session_uuid",
                "nonce",
                "stage_token",
                "raw_report",
                "client_ip",
                "target_ip",
            ] {
                assert!(!serialized_inventory.contains(forbidden));
            }
            let wrong_scope_relays = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/relays",
                Some(&insufficient),
                &[],
                None,
            )
            .await;
            assert_problem(&wrong_scope_relays, 403, "SCOPE_DENIED");
            let relay_scope_cannot_read_config = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config",
                Some(&relay_read_only),
                &[],
                None,
            )
            .await;
            assert_problem(&relay_scope_cannot_read_config, 403, "SCOPE_DENIED");
            assert_eq!(relays.body["profile_activation"]["lease_ttl_seconds"], 45);
            assert_eq!(relays.body["profile_activation"]["burst_limit"], 12);
            assert_eq!(
                relays.body["profile_activation"]["burst_window_seconds"],
                30
            );

            let unknown_peer = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/peers:verify",
                Some(&valid_token),
                &[],
                Some(json!({
                    "id": "301132036",
                    "uuid": base64::encode([1_u8; 16]),
                    "activation_epoch": 1,
                    "activation_id": base64::encode([2_u8; 16]),
                    "route_leases": [base64::encode([3_u8; 32])]
                })),
            )
            .await;
            assert_eq!(unknown_peer.status, 200);
            assert_eq!(unknown_peer.body["instance_id"], instance_id);
            assert_eq!(unknown_peer.body["registered"], false);

            let initial = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            assert_eq!(initial.status, 200);
            assert_eq!(initial.body["drift"], false);
            assert_eq!(initial.body["format"], "yaml");
            assert_eq!(initial.body["document"], CONFIG_A);
            let initial_etag = initial.headers.get("etag").unwrap().clone();
            assert_eq!(initial.body["etag"], initial_etag);
            run_kessoku_provider_e2e(&root, agent_port, &instance_id);
            assert_eq!(
                fs::read_to_string(root.join("config.yaml")).unwrap(),
                CONFIG_A
            );

            // Keep the supervised deployment's v4 read/validate/simulate flow
            // on the same instance and generation as the transaction below.
            let status = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/status",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            assert_eq!(status.status, 200);
            assert_eq!(status.body["config"]["schema_version"], 4);
            let simulation = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/allocations:simulate",
                Some(&valid_token),
                &[],
                Some(json!({
                    "client_a": {"ip": "192.0.2.1"},
                    "client_b": {"ip": "192.0.2.2"},
                    "transport": "native",
                    "expected_config_generation": status.body["config"]["generation"],
                    "explain": true
                })),
            )
            .await;
            assert_eq!(simulation.status, 200);
            assert_eq!(
                simulation.body["config_generation"],
                status.body["config"]["generation"]
            );
            let validation = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:validate",
                Some(&valid_token),
                &[],
                Some(json!({"document": CONFIG_A, "format": "yaml"})),
            )
            .await;
            assert_eq!(validation.status, 200);
            assert_eq!(validation.body["valid"], true);

            let malformed = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:validate",
                Some(&valid_token),
                &[],
                Some(json!({
                    "document": "version: 4\nrelay_servers: ['relay:21117', 'typo:2111x']\n",
                    "format": "yaml"
                })),
            )
            .await;
            assert_eq!(malformed.status, 200);
            assert_eq!(malformed.body["valid"], false);
            assert_eq!(malformed.body["diagnostics"][0]["pointer"], "/relay_servers");

            let invalid_validation = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:validate",
                Some(&valid_token),
                &[],
                Some(json!({"document": "version: nope\n", "format": "yaml"})),
            )
            .await;
            assert_eq!(invalid_validation.status, 200);
            assert_eq!(invalid_validation.body["valid"], false);
            assert!(!invalid_validation.body["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty());
            assert_eq!(
                fs::read_to_string(root.join("config.yaml")).unwrap(),
                CONFIG_A
            );

            let missing_precondition = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&valid_token),
                &[],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_problem(&missing_precondition, 428, "PRECONDITION_REQUIRED");

            let plan = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&valid_token),
                &[
                    ("If-Match", initial_etag.as_str()),
                    ("traceparent", TRACEPARENT),
                ],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_eq!(plan.status, 200);
            assert_eq!(plan.body["base_etag"], initial_etag);
            assert_eq!(plan.body["impact"]["restart_required"], false);
            assert!(!plan.body["changes"].as_array().unwrap().is_empty());
            let apply_body = json!({
                "plan_id": plan.body["plan_id"],
                "candidate_digest": plan.body["candidate_digest"],
                "comment": "integration apply"
            });

            let missing_idempotency = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &[("If-Match", initial_etag.as_str())],
                Some(apply_body.clone()),
            )
            .await;
            assert_problem(&missing_idempotency, 428, "PRECONDITION_REQUIRED");

            let apply_headers = [
                ("If-Match", initial_etag.as_str()),
                ("Idempotency-Key", "control-agent-apply-0001"),
                ("traceparent", TRACEPARENT),
            ];
            // Hold the same transaction lock as a second writer. In release
            // builds the first apply can otherwise finish before the second
            // request arrives, correctly returning a stale ETag instead.
            let competing_writer = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join("history/transaction.lock"))
                .unwrap();
            fs2::FileExt::try_lock_exclusive(&competing_writer).unwrap();
            let competing = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &[
                    ("If-Match", initial_etag.as_str()),
                    ("Idempotency-Key", "control-agent-apply-0002"),
                ],
                Some(apply_body.clone()),
            )
            .await;
            assert_problem(&competing, 409, "OPERATION_IN_PROGRESS");
            drop(competing_writer);
            let accepted = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &apply_headers,
                Some(apply_body.clone()),
            )
            .await;
            assert_eq!(accepted.status, 202);
            let apply_id = accepted.body["id"].as_str().unwrap().to_owned();
            let apply_audit_id = accepted.body["audit_id"].as_str().unwrap().to_owned();
            let applied = wait_for_operation(
                agent_address,
                allowed_client.clone(),
                &valid_token,
                &apply_id,
            )
            .await;
            assert_eq!(applied["state"], "succeeded");
            assert_eq!(applied["audit_id"], apply_audit_id);
            assert_eq!(
                applied["activation_ack"]["source_digest"],
                plan.body["candidate_digest"]
            );
            assert!(applied["activation_ack"]["subsystem_acks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|ack| ack["accepted"] == true));
            assert_eq!(
                fs::read_to_string(root.join("config.yaml")).unwrap(),
                CONFIG_B
            );

            let repeated = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &apply_headers,
                Some(apply_body.clone()),
            )
            .await;
            assert_eq!(repeated.status, 202);
            assert_eq!(repeated.body["id"], apply_id);

            let reused = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &apply_headers,
                Some(json!({
                    "plan_id": plan.body["plan_id"],
                    "candidate_digest": plan.body["candidate_digest"],
                    "comment": "different request"
                })),
            )
            .await;
            assert_problem(&reused, 409, "IDEMPOTENCY_KEY_REUSED");

            let history = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config/history",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            assert_eq!(history.status, 200);
            let baseline = history.body["revisions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|revision| revision["result"] == "baseline")
                .expect("the first transaction must retain a rollback baseline");
            let baseline_id = baseline["id"].as_str().unwrap().to_owned();

            let current = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            let current_etag = current.headers.get("etag").unwrap().clone();
            let rollback = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:rollback",
                Some(&valid_token),
                &[
                    ("If-Match", current_etag.as_str()),
                    ("Idempotency-Key", "control-agent-rollback-0001"),
                ],
                Some(json!({"revision_id": baseline_id, "comment": "restore baseline"})),
            )
            .await;
            assert_eq!(rollback.status, 202);
            let rollback_id = rollback.body["id"].as_str().unwrap();
            let rolled_to_baseline = wait_for_operation(
                agent_address,
                allowed_client.clone(),
                &valid_token,
                rollback_id,
            )
            .await;
            assert_eq!(rolled_to_baseline["state"], "succeeded");
            assert_eq!(
                fs::read_to_string(root.join("config.yaml")).unwrap(),
                CONFIG_A
            );

            let drift_base = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            let drift_etag = drift_base.headers.get("etag").unwrap().clone();
            let drift_plan = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&valid_token),
                &[("If-Match", drift_etag.as_str())],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_eq!(drift_plan.status, 200);
            fs::write(
                root.join("config.yaml"),
                format!("# external drift\n{CONFIG_A}"),
            )
            .unwrap();
            let drift_rejected = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &[
                    ("If-Match", drift_etag.as_str()),
                    ("Idempotency-Key", "control-agent-drift-0001"),
                ],
                Some(json!({
                    "plan_id": drift_plan.body["plan_id"],
                    "candidate_digest": drift_plan.body["candidate_digest"]
                })),
            )
            .await;
            assert_problem(&drift_rejected, 412, "CONFIG_ETAG_MISMATCH");
            fs::write(root.join("config.yaml"), CONFIG_A).unwrap();

            let before_failure = request_json(
                agent_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/config",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            let before_failure_etag = before_failure.headers.get("etag").unwrap().clone();
            let expected_source_digest = before_failure.body["source_digest"]
                .as_str()
                .unwrap()
                .to_owned();
            let reload_headers = [
                ("Idempotency-Key", "control-agent-reload-0001"),
                ("traceparent", TRACEPARENT),
            ];
            let reloaded = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/runtime:reload",
                Some(&valid_token),
                &reload_headers,
                Some(json!({"expected_source_digest": expected_source_digest.clone()})),
            )
            .await;
            assert_eq!(reloaded.status, 200);
            assert_eq!(reloaded.body["source_digest"], expected_source_digest);
            let reload_audit_id = reloaded.body["audit_id"].as_str().unwrap();
            let reload_audit: Value = serde_json::from_slice(
                &fs::read(
                    root.join("history/audit")
                        .join(format!("{reload_audit_id}.json")),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(reload_audit["action"], "runtime_reload");
            assert_eq!(reload_audit["traceparent"], TRACEPARENT);
            let repeated_reload = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/runtime:reload",
                Some(&valid_token),
                &reload_headers,
                Some(json!({"expected_source_digest": expected_source_digest.clone()})),
            )
            .await;
            assert_eq!(repeated_reload.status, 200);
            assert_eq!(repeated_reload.body, reloaded.body);
            let failure_plan = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&valid_token),
                &[("If-Match", before_failure_etag.as_str())],
                Some(config_candidate(CONFIG_REJECTED)),
            )
            .await;
            assert_eq!(failure_plan.status, 200);
            let failure_apply = request_json(
                agent_address,
                allowed_client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&valid_token),
                &[
                    ("If-Match", before_failure_etag.as_str()),
                    ("Idempotency-Key", "control-agent-apply-failure-0001"),
                ],
                Some(json!({
                    "plan_id": failure_plan.body["plan_id"],
                    "candidate_digest": failure_plan.body["candidate_digest"],
                    "comment": "must roll back"
                })),
            )
            .await;
            assert_eq!(failure_apply.status, 202);
            let failure_id = failure_apply.body["id"].as_str().unwrap();
            let failed = wait_for_operation(
                agent_address,
                allowed_client.clone(),
                &valid_token,
                failure_id,
            )
            .await;
            assert_eq!(failed["state"], "rolled_back");
            assert_eq!(failed["error"]["code"], "CONFIG_INVALID");
            assert_eq!(
                fs::read_to_string(root.join("config.yaml")).unwrap(),
                CONFIG_A
            );
            assert!(root
                .join("history/operations")
                .join(format!("{failure_id}.json"))
                .is_file());
            assert!(root
                .join("history/audit")
                .read_dir()
                .unwrap()
                .next()
                .is_some());
            let apply_audit: Value = serde_json::from_slice(
                &fs::read(
                    root.join("history/audit")
                        .join(format!("{apply_audit_id}.json")),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(apply_audit["traceparent"], TRACEPARENT);
            assert_eq!(apply_audit["request_id"].as_str().unwrap().len(), 36);
            assert_history_excludes_secret(&root.join("history"), &valid_token);
            assert_history_excludes_secret(&root.join("history"), "control-agent-apply-0001");

            let read_only_port = reserve_tcp_port();
            let read_only_config = agent_config(hbbs_port, read_only_port)
                .replace("write_enabled: true", "write_enabled: false")
                .replace("backup_dir: history", "backup_dir: read-only-history")
                .replace("version: 1", "version: 1\nfleet_sync_enabled: true");
            fs::write(root.join("read-only-agent.yaml"), read_only_config).unwrap();
            let mut read_only_agent = Command::new(env!("CARGO_BIN_EXE_starry-control-agent"))
                .arg(root.join("read-only-agent.yaml"))
                .env("RUST_LOG", "warn")
                .current_dir(&root)
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap();
            let read_only_address = SocketAddr::from(([127, 0, 0, 1], read_only_port));
            wait_until_listening(read_only_address).await;
            let read_only_capabilities = request_json(
                read_only_address,
                allowed_client.clone(),
                "GET",
                "/control/v1/capabilities",
                Some(&valid_token),
                &[],
                None,
            )
            .await;
            assert_eq!(read_only_capabilities.status, 200);
            assert!(read_only_capabilities.body["capabilities"]["config_transaction"].is_null());
            let sync=service_token(&service_secret, &instance_id, CLIENT_URI, "starry.fleet.sync", TokenTime::Active, None);
            let delegated=service_token(&service_secret,&instance_id, CLIENT_URI, "starry.fleet.sync starry.relay.simulate",TokenTime::Active,None);
            let snapshot=json!({"center_id":instance_id,"revision":1,"sent_at":chrono::Utc::now().timestamp_millis(),"lease_seconds":90,"members":[],"geo":[]});
            let path="/control/v1/fleet:sync";
            for (endpoint,credential,status,code) in [
                (agent_address,&sync,404,"REQUEST_INVALID"),
                (read_only_address,&valid_token,403,"SCOPE_DENIED"),
                (read_only_address,&delegated,401,"TOKEN_INVALID"),
            ] {
                let response=request_json(endpoint,allowed_client.clone(),"POST",path,Some(credential),&[],Some(snapshot.clone())).await;
                assert_problem(&response,status,code);
            }
            let mut foreign=snapshot.clone();
            foreign["center_id"]=json!(uuid::Uuid::new_v4().to_string());
            let rejected=request_json(read_only_address,allowed_client.clone(),"POST",path,Some(&sync),&[],Some(foreign)).await;
            assert_problem(&rejected,403,"SCOPE_DENIED");
            let response=request_json(read_only_address,allowed_client.clone(),"POST",path,Some(&sync),&[],Some(snapshot.clone())).await;
            assert_eq!(response.status,200,"{}",response.body);
            assert_eq!(response.body["applied"],true);
            assert_eq!(response.body["center_id"],instance_id);
            assert_eq!(response.body["probes"],json!([]));
            let replay=request_json(read_only_address,allowed_client.clone(),"POST",path,Some(&sync),&[],Some(snapshot)).await;
            assert_ne!(replay.status,200);
            let api=|verb,route,token,data|request_json(read_only_address,allowed_client.clone(),verb,route,Some(token),&[],data);
            let caps="/control/v2/fleet/capabilities";
            let validate="/control/v2/fleet:validate";
            let apply="/control/v2/fleet:sync";
            let read=api("GET",caps,valid_token.as_str(),None).await;
            assert_eq!(read.status,200,"{}",read.body);
            assert_eq!(read.body["active_version"],1);
            let clock=||chrono::Utc::now().timestamp_millis();
            let next=json!({"center_id":instance_id,"base_revision":1,"revision":2,"sent_at":clock(),"lease_seconds":90,"members":[],
                "policy":{"providers":[],"forbid":[],"rules":[],"default":"auto"}});
            let check=api("POST",validate,&sync,Some(next.clone())).await;
            assert_eq!(check.status,200,"{}",check.body);
            assert_eq!(check.body["valid"],true);
            let mut invalid=next.clone();
            invalid["policy"]["extension"]=json!(1);
            assert_ne!(api("POST",apply,&sync,Some(invalid)).await.status,200);
            assert_eq!(api("GET",caps,&valid_token,None).await.body["revision"],1);
            assert_eq!(api("POST",apply,&valid_token,Some(next.clone())).await.status,403);
            assert_eq!(api("POST",apply,&delegated,Some(next.clone())).await.status,401);
            let ack=api("POST",apply,&sync,Some(next.clone())).await;
            assert_eq!(ack.status,200,"{}",ack.body);
            assert_eq!(ack.body,api("POST",apply,&sync,Some(next.clone())).await.body);
            let mut conflict=next.clone();
            conflict["policy"]["default"]=json!("static");
            assert_eq!(api("POST",apply,&sync,Some(conflict)).await.status,409);
            let read=api("GET",caps,&valid_token,None).await;
            assert_eq!(read.body["active_version"],2);
            assert_eq!(read.body["revision"],2);
            let status=api("GET","/control/v1/status",&valid_token,None).await;
            let sim=json!({"center_id":instance_id,"expected_revision":2,"expected_config_generation":status.body["config"]["generation"],
                "controller":{"ip":"192.0.2.20","transport":"wss"},"target":{"ip":"198.51.100.2","transport":"native"},"browser":false,"explain":true});
            let out=api("POST","/control/v2/allocations:simulate",&valid_token,Some(sim)).await;
            assert_eq!(out.status,200,"{}",out.body);
            assert_eq!(out.body["transport"],"mixed");
            assert_eq!(out.body["selection"]["kind"],"none");
            assert_eq!(api("GET","/control/v2/fleet/decisions?limit=20",&valid_token,None).await.body["items"],json!([]));
            let old=json!({"center_id":instance_id,"revision":3,"sent_at":clock(),"lease_seconds":90,"members":[],"geo":[]});
            assert_problem(&api("POST",path,&sync,Some(old)).await,409,"DOWNGRADE_BLOCKED");
            let disabled_plan = request_json(
                read_only_address,
                allowed_client,
                "POST",
                "/control/v1/config:plan",
                Some(&valid_token),
                &[("If-Match", before_failure_etag.as_str())],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_problem(&disabled_plan, 404, "REQUEST_INVALID");
            let _ = read_only_agent.kill();
            let _ = read_only_agent.wait();
        });
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn graceful_shutdown_waits_for_accepted_config_operation() {
    let _guard = CONTROL_AGENT_TEST_LOCK.lock().unwrap();
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for rollback in [false, true] {
            let (mut environment, _, agent_address, instance_id, identity, service_secret) =
                start_control_pair(false, Some(1500)).await;
            let root = environment.root.clone();
            let client = client_config(
                &identity.ca_der,
                Some((&identity.client_der, &identity.client_key)),
            );
            let token = service_token(
                &service_secret, &instance_id, CLIENT_URI, ALL_SCOPES, TokenTime::Active, None,
            );
            let initial = request_json(
                agent_address, client.clone(), "GET", "/control/v1/config",
                Some(&token), &[], None,
            ).await;
            let etag = initial.headers.get("etag").unwrap();
            let plan = request_json(
                agent_address, client.clone(), "POST", "/control/v1/config:plan",
                Some(&token), &[("If-Match", etag.as_str())],
                Some(config_candidate(CONFIG_B)),
            ).await;
            assert_eq!(plan.status, 200);
            let apply = request_json(
                agent_address, client.clone(), "POST", "/control/v1/config:apply", Some(&token),
                &[("If-Match", etag.as_str()), ("Idempotency-Key", "graceful-shutdown-0001")],
                Some(json!({
                    "plan_id": plan.body["plan_id"],
                    "candidate_digest": plan.body["candidate_digest"],
                    "comment": "test orderly shutdown during activation"
                })),
            ).await;
            assert_eq!(apply.status, 202);
            let (operation, expected, digest) = if rollback {
                let applied = wait_for_operation(agent_address, client.clone(), &token, apply.body["id"].as_str().unwrap()).await;
                assert_eq!(applied["state"], "succeeded");
                let history = request_json(agent_address, client.clone(), "GET", "/control/v1/config/history", Some(&token), &[], None).await;
                assert_eq!(history.status, 200);
                let rows = history.body["revisions"].as_array().unwrap();
                let baseline = rows.iter().find(|r|r["result"]=="baseline").unwrap();
                let undo = request_json(agent_address, client, "POST", "/control/v1/config:rollback", Some(&token),
                    &[("If-Match",rows[0]["after_etag"].as_str().unwrap()), ("Idempotency-Key","graceful-shutdown-0002")],
                    Some(json!({"revision_id":baseline["id"],"comment":"test orderly shutdown during rollback"}))).await;
                assert_eq!(undo.status, 202);
                (undo, CONFIG_A, baseline["candidate_digest"].clone())
            } else {
                (apply, CONFIG_B, plan.body["candidate_digest"].clone())
            };
            let op = operation.body["id"].as_str().unwrap();
            let read_record = |dir: &str, id: &str| -> Value {
                let path = root.join("history").join(dir).join(format!("{id}.json"));
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
            };
            // The HTTP request is over. Stop only this child, after replacement
            // but before the real HBBS activation and final audit update.
            wait_for_file_bytes(&root.join("config.yaml"), expected.as_bytes()).await;
            assert_eq!(read_record("operations", op)["state"], "running");
            assert!(Command::new("kill")
                .arg("-TERM").arg(environment.agent.id().to_string())
                .status().unwrap().success());
            let status = timeout(10_000, async {
                loop {
                    if let Some(exit) = environment.agent.try_wait().unwrap() {
                        break exit;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            }).await.expect("the agent must exit after the transaction");
            assert!(status.success());
            assert_eq!(
                fs::read_to_string(root.join("lifecycle.log")).unwrap(),
                "Starry Control Agent ready\nStarry Control Agent drained\n"
            );
            let done = read_record("operations", op);
            assert_eq!(done["state"], "succeeded");
            let audit = read_record("audit", done["audit_id"].as_str().unwrap());
            assert_eq!(audit["result"], "succeeded");
            assert_eq!(audit["operation_id"], op);
            assert_eq!(done["activation_ack"]["source_digest"], digest);
            assert_eq!(fs::read(root.join("config.yaml")).unwrap(), expected.as_bytes());
            }
        });
}

#[test]
fn reload_outage_restores_exact_bytes_and_blocks_writes_until_reconciled() {
    let _guard = CONTROL_AGENT_TEST_LOCK.lock().unwrap();
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            sodiumoxide::init().unwrap();
            let hbbs_port = reserve_hbbs_ports();
            let agent_port = reserve_tcp_port();
            let root = std::env::temp_dir().join(format!(
                "starry-control-agent-recovery-{}-{hbbs_port}-{agent_port}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("tls")).unwrap();
            fs::create_dir_all(root.join("control-auth")).unwrap();
            write_managed_config(&root, CONFIG_A.as_bytes());
            write_local_control_token(&root);
            let instance_id = uuid::Uuid::now_v7().to_string();
            fs::write(root.join("instance-id"), format!("{instance_id}\n")).unwrap();
            let identity = write_tls_identity(&root);
            let (service_public, service_secret) = sign::gen_keypair();
            fs::write(
                root.join("control-auth/jwks.json"),
                serde_json::to_vec(&json!({
                    "keys": [{
                        "kty": "OKP",
                        "crv": "Ed25519",
                        "use": "sig",
                        "alg": "EdDSA",
                        "kid": "control-test-key",
                        "key_ops": ["verify"],
                        "x": encode_config(service_public.0, URL_SAFE_NO_PAD)
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
            // Hold the first control connection after the rename until HBBS
            // has stopped. Release binaries omit the debug delay hook.
            let gate = hbb_common::tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .unwrap();
            let gate_port = gate.local_addr().unwrap().port();
            let config_path = root.join("config.yaml");
            let (release, mut stopped) = hbb_common::tokio::sync::oneshot::channel();
            hbb_common::tokio::spawn(async move {
                let mut pending = true;
                while let Ok((mut incoming, _)) = gate.accept().await {
                    if pending && fs::read(&config_path).unwrap() == CONFIG_B.as_bytes() {
                        pending = false;
                        let _ = (&mut stopped).await;
                        continue;
                    }
                    hbb_common::tokio::spawn(async move {
                        if let Ok(mut local) =
                            TcpStream::connect(("127.0.0.1", hbbs_port - 1)).await
                        {
                            let _ = hbb_common::tokio::io::copy_bidirectional(
                                &mut incoming,
                                &mut local,
                            )
                            .await;
                        }
                    });
                }
            });
            fs::write(
                root.join("agent.yaml"),
                agent_config(gate_port + 1, agent_port),
            )
            .unwrap();

            let hbbs = spawn_hbbs(&root, hbbs_port);
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], hbbs_port - 1))).await;
            let agent = Command::new(env!("CARGO_BIN_EXE_starry-control-agent"))
                .arg(root.join("agent.yaml"))
                .env("RUST_LOG", "warn")
                .current_dir(&root)
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap();
            let mut environment = Environment {
                agent,
                hbbs,
                root: root.clone(),
            };
            let agent_address = SocketAddr::from(([127, 0, 0, 1], agent_port));
            wait_until_listening(agent_address).await;
            let client = client_config(
                &identity.ca_der,
                Some((&identity.client_der, &identity.client_key)),
            );
            let token = service_token(
                &service_secret,
                &instance_id,
                CLIENT_URI,
                ALL_SCOPES,
                TokenTime::Active,
                None,
            );

            let initial = request_json(
                agent_address,
                client.clone(),
                "GET",
                "/control/v1/config",
                Some(&token),
                &[],
                None,
            )
            .await;
            let etag = initial.headers.get("etag").unwrap().clone();
            let plan = request_json(
                agent_address,
                client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&token),
                &[("If-Match", etag.as_str())],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_eq!(plan.status, 200);
            let apply = request_json(
                agent_address,
                client.clone(),
                "POST",
                "/control/v1/config:apply",
                Some(&token),
                &[
                    ("If-Match", etag.as_str()),
                    ("Idempotency-Key", "recovery-outage-apply-0001"),
                ],
                Some(json!({
                    "plan_id": plan.body["plan_id"],
                    "candidate_digest": plan.body["candidate_digest"],
                    "comment": "inject HBBS outage after atomic rename"
                })),
            )
            .await;
            assert_eq!(apply.status, 202);
            let operation_id = apply.body["id"].as_str().unwrap().to_owned();
            wait_for_file_bytes(&root.join("config.yaml"), CONFIG_B.as_bytes()).await;
            environment.hbbs.kill().unwrap();
            environment.hbbs.wait().unwrap();
            release.send(()).unwrap();

            let operation =
                wait_for_operation(agent_address, client.clone(), &token, &operation_id).await;
            assert_eq!(operation["state"], "manual_intervention_required");
            assert_eq!(operation["error"]["code"], "ROLLBACK_FAILED");
            assert_eq!(
                fs::read(root.join("config.yaml")).unwrap(),
                CONFIG_A.as_bytes()
            );

            environment.hbbs = spawn_hbbs(&root, hbbs_port);
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], hbbs_port - 1))).await;
            let current = request_json(
                agent_address,
                client.clone(),
                "GET",
                "/control/v1/config",
                Some(&token),
                &[],
                None,
            )
            .await;
            let current_etag = current.headers.get("etag").unwrap().clone();
            let plan = request_json(
                agent_address,
                client.clone(),
                "POST",
                "/control/v1/config:plan",
                Some(&token),
                &[("If-Match", current_etag.as_str())],
                Some(config_candidate(CONFIG_B)),
            )
            .await;
            assert_eq!(plan.status, 200);
            let blocked = request_json(
                agent_address,
                client,
                "POST",
                "/control/v1/config:apply",
                Some(&token),
                &[
                    ("If-Match", current_etag.as_str()),
                    ("Idempotency-Key", "recovery-outage-apply-0002"),
                ],
                Some(json!({
                    "plan_id": plan.body["plan_id"],
                    "candidate_digest": plan.body["candidate_digest"]
                })),
            )
            .await;
            assert_problem(&blocked, 503, "ROLLBACK_FAILED");
        });
}

#[derive(Clone, Copy)]
enum TokenTime {
    Active,
    Expired,
}

fn service_token(
    secret: &sign::SecretKey,
    instance_id: &str,
    azp: &str,
    scopes: &str,
    timing: TokenTime,
    audience: Option<&str>,
) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (iat, nbf, exp) = match timing {
        TokenTime::Active => (now.saturating_sub(1), now.saturating_sub(1), now + 120),
        TokenTime::Expired => (now.saturating_sub(120), now.saturating_sub(120), now - 60),
    };
    let header = encode_config(
        serde_json::to_vec(&json!({
            "alg": "EdDSA",
            "kid": "control-test-key",
            "typ": "JWT"
        }))
        .unwrap(),
        URL_SAFE_NO_PAD,
    );
    let payload = encode_config(
        serde_json::to_vec(&json!({
            "iss": ISSUER,
            "aud": audience.map(str::to_owned).unwrap_or_else(|| format!("urn:starry-control:{instance_id}")),
            "sub": "kessoku-control-service",
            "azp": azp,
            "scope": scopes,
            "act": if scopes == "starry.fleet.sync" { Value::Null } else { json!({"sub":"integration-admin"}) },
            "iat": iat,
            "nbf": nbf,
            "exp": exp,
            "jti": uuid::Uuid::now_v7().to_string()
        }))
        .unwrap(),
        URL_SAFE_NO_PAD,
    );
    let signing_input = format!("{header}.{payload}");
    let signature = sign::sign_detached(signing_input.as_bytes(), secret);
    format!(
        "{signing_input}.{}",
        encode_config(signature.as_ref(), URL_SAFE_NO_PAD)
    )
}

fn agent_config(hbbs_port: u16, agent_port: u16) -> String {
    format!(
        r#"version: 1
instance_id_file: instance-id
listen: 127.0.0.1:{agent_port}
tls:
  ca_file: tls/ca.pem
  cert_file: tls/server.pem
  key_file: tls/server-key.pem
  allowed_client_uri_sans:
    - {CLIENT_URI}
service_jwt:
  issuer: {ISSUER}
  jwks_file: control-auth/jwks.json
  audience_prefix: "urn:starry-control:"
local_control:
  address: 127.0.0.1:{}
  token_file: local-control.token
config:
  write_enabled: true
  path: config.yaml
  backup_dir: history
  max_bytes: 1048576
"#,
        hbbs_port - 1
    )
}

fn spawn_hbbs(root: &Path, port: u16) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hbbs"));
    let policy = root.join("test-policy.json");
    if policy.exists() {
        cmd.env("STARRY_SOURCE_POLICY_FILE", policy);
    }
    cmd.arg("--port")
        .arg(port.to_string())
        .arg(format!(
            "--starry-config={}",
            root.join("config.yaml").display()
        ))
        .env("TEST_HBBS", "no")
        .env("RUST_LOG", "warn")
        .env(
            "STARRY_LOCAL_CONTROL_TOKEN_FILE",
            root.join("local-control.token"),
        )
        .current_dir(root)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn write_local_control_token(root: &Path) {
    let path = root.join("local-control.token");
    fs::write(&path, "localControlTokenForOrdinaryIntegration01\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn write_managed_config(root: &Path, bytes: &[u8]) {
    let path = root.join("config.yaml");
    fs::write(&path, bytes).unwrap();
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
}

fn write_tls_identity(root: &Path) -> TestIdentity {
    let mut ca_params = CertificateParams::new(Vec::new());
    ca_params.alg = &PKCS_ECDSA_P256_SHA256;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut ca_name = DistinguishedName::new();
    ca_name.push(DnType::CommonName, "Starry Control integration CA");
    ca_params.distinguished_name = ca_name;
    let ca = GeneratedCertificate::from_params(ca_params).unwrap();

    let mut server_params = CertificateParams::new(vec!["localhost".to_owned()]);
    server_params.alg = &PKCS_ECDSA_P256_SHA256;
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server = GeneratedCertificate::from_params(server_params).unwrap();

    let client = client_certificate(CLIENT_URI);
    let wrong_client = client_certificate(WRONG_CLIENT_URI);
    let mut untrusted_ca_params = CertificateParams::new(Vec::new());
    untrusted_ca_params.alg = &PKCS_ECDSA_P256_SHA256;
    untrusted_ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let untrusted_ca = GeneratedCertificate::from_params(untrusted_ca_params).unwrap();
    let untrusted_client = client_certificate(CLIENT_URI);
    let ca_der = ca.serialize_der().unwrap();
    let client_der = client.serialize_der_with_signer(&ca).unwrap();
    let wrong_client_der = wrong_client.serialize_der_with_signer(&ca).unwrap();
    let untrusted_client_der = untrusted_client
        .serialize_der_with_signer(&untrusted_ca)
        .unwrap();
    fs::write(root.join("tls/ca.pem"), ca.serialize_pem().unwrap()).unwrap();
    fs::write(
        root.join("tls/server.pem"),
        server.serialize_pem_with_signer(&ca).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("tls/server-key.pem"),
        server.serialize_private_key_pem(),
    )
    .unwrap();
    fs::write(
        root.join("tls/client.pem"),
        client.serialize_pem_with_signer(&ca).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("tls/client-key.pem"),
        client.serialize_private_key_pem(),
    )
    .unwrap();
    TestIdentity {
        ca_der,
        client_der,
        client_key: client.serialize_private_key_der(),
        wrong_client_der,
        wrong_client_key: wrong_client.serialize_private_key_der(),
        untrusted_client_der,
        untrusted_client_key: untrusted_client.serialize_private_key_der(),
    }
}

fn run_kessoku_provider_e2e(root: &Path, agent_port: u16, instance_id: &str) {
    let Some(binary) = std::env::var_os("KESSOKU_PROVIDER_E2E_BIN") else {
        return;
    };
    let status = Command::new(binary)
        .args([
            "-test.v",
            "-test.run",
            "^TestRealStarryAgentProviderE2E$",
            "-test.count=1",
        ])
        .env(
            "STARRY_E2E_BASE_URL",
            format!("https://localhost:{agent_port}"),
        )
        .env("STARRY_E2E_INSTANCE_ID", instance_id)
        .env("STARRY_E2E_TLS_SERVER_NAME", "localhost")
        .env("STARRY_E2E_CA_FILE", root.join("tls/ca.pem"))
        .env("STARRY_E2E_CLIENT_CERT_FILE", root.join("tls/client.pem"))
        .env(
            "STARRY_E2E_CLIENT_KEY_FILE",
            root.join("tls/client-key.pem"),
        )
        .env(
            "STARRY_E2E_CONTROL_KEY_FILE",
            root.join("control-auth/kessoku-control.key"),
        )
        .env("STARRY_E2E_CONTROL_KEY_ID", "control-test-key")
        .env("STARRY_E2E_CONTROL_ISSUER", ISSUER)
        .env("STARRY_E2E_AUTHORIZED_PARTY", CLIENT_URI)
        .status()
        .expect("start the Kessoku provider E2E binary");
    assert!(status.success(), "Kessoku provider E2E failed: {status}");
}

fn client_certificate(uri: &str) -> GeneratedCertificate {
    let mut params = CertificateParams::new(Vec::new());
    params.alg = &PKCS_ECDSA_P256_SHA256;
    params.subject_alt_names = vec![SanType::URI(uri.to_owned())];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    GeneratedCertificate::from_params(params).unwrap()
}

fn client_config(ca_der: &[u8], identity: Option<(&[u8], &[u8])>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca_der.to_vec())).unwrap();
    let builder = ClientConfig::builder().with_root_certificates(roots);
    let config = match identity {
        Some((certificate, key)) => builder
            .with_client_auth_cert(
                vec![CertificateDer::from(certificate.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec())),
            )
            .unwrap(),
        None => builder.with_no_client_auth(),
    };
    Arc::new(config)
}

fn config_candidate(document: &str) -> Value {
    json!({"document": document, "format": "yaml"})
}

async fn request_json(
    address: SocketAddr,
    client: Arc<ClientConfig>,
    method: &str,
    path: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> HttpResponse {
    let mut owned_headers = Vec::new();
    if let Some(token) = token {
        owned_headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
    }
    owned_headers.extend(
        headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    let borrowed: Vec<(&str, &str)> = owned_headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    http_request(address, client, method, path, &borrowed, body)
        .await
        .unwrap()
}

async fn http_request(
    address: SocketAddr,
    client: Arc<ClientConfig>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Result<HttpResponse, String> {
    let stream = TcpStream::connect(address)
        .await
        .map_err(|error| error.to_string())?;
    let connector = TlsConnector::from(client);
    let server_name = ServerName::try_from("localhost").unwrap();
    let mut stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|error| error.to_string())?;
    let body = body
        .map(|value| serde_json::to_vec(&value).unwrap())
        .unwrap_or_default();
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\n");
    for (name, value) in headers {
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|error| error.to_string())?;
    stream
        .write_all(&body)
        .await
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    timeout(10_000, stream.read_to_end(&mut raw))
        .await
        .map_err(|_| "HTTP response timed out".to_owned())?
        .map_err(|error| error.to_string())?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "HTTP response has no header terminator".to_owned())?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|error| error.to_string())?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "HTTP response has no status".to_owned())?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let body = if raw.len() == split + 4 {
        Value::Null
    } else {
        serde_json::from_slice(&raw[split + 4..]).map_err(|error| error.to_string())?
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn assert_problem(response: &HttpResponse, status: u16, code: &str) {
    assert_eq!(
        response.status, status,
        "unexpected problem: {}",
        response.body
    );
    assert_eq!(response.body["status"], status);
    assert_eq!(response.body["code"], code);
    assert_eq!(
        response.headers.get("content-type").map(String::as_str),
        Some("application/problem+json")
    );
}

async fn wait_for_operation(
    address: SocketAddr,
    client: Arc<ClientConfig>,
    token: &str,
    operation_id: &str,
) -> Value {
    for _ in 0..100 {
        let response = request_json(
            address,
            client.clone(),
            "GET",
            &format!("/control/v1/operations/{operation_id}"),
            Some(token),
            &[],
            None,
        )
        .await;
        assert_eq!(
            response.status, 200,
            "operation lookup failed: {}",
            response.body
        );
        if matches!(
            response.body["state"].as_str(),
            Some("succeeded" | "rolled_back" | "failed" | "manual_intervention_required")
        ) {
            return response.body;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("operation {operation_id} did not complete");
}

async fn wait_for_file_bytes(path: &Path, expected: &[u8]) {
    for _ in 0..200 {
        if fs::read(path).ok().as_deref() == Some(expected) {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{} did not reach the expected transaction bytes",
        path.display()
    );
}

fn assert_history_excludes_secret(root: &Path, secret: &str) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                let raw = fs::read(entry.path()).unwrap();
                assert!(
                    !raw.windows(secret.len())
                        .any(|window| window == secret.as_bytes()),
                    "durable state contains an unredacted secret"
                );
            }
        }
    }
}

async fn wait_until_listening(address: SocketAddr) {
    for _ in 0..200 {
        if TcpStream::connect(address).await.is_ok() {
            return;
        }
        sleep(Duration::from_millis(25)).await;
    }
    panic!("{address} did not start listening");
}

fn reserve_tcp_port() -> u16 {
    StdTcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn reserve_hbbs_ports() -> u16 {
    for port in 30_001..60_000_u16 {
        let Ok(admin) = StdTcpListener::bind(("127.0.0.1", port - 1)) else {
            continue;
        };
        let Ok(tcp) = StdTcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        let Ok(udp) = StdUdpSocket::bind(("127.0.0.1", port)) else {
            continue;
        };
        let Ok(websocket) = StdTcpListener::bind(("127.0.0.1", port + 2)) else {
            continue;
        };
        drop((admin, tcp, udp, websocket));
        return port;
    }
    panic!("could not reserve HBBS ports");
}

#[test]
fn source_proof_is_single_use_and_does_not_authorize_a_blocked_registration() {
    use hbb_common::{
        protobuf::Message as _,
        rendezvous_proto::{
            register_pk_response, rendezvous_message::Union, PeerSource, RegisterPk,
            RendezvousMessage, RequestRelay,
        },
        tcp::FramedStream,
        udp::FramedSocket,
    };

    async fn enrol(port: u16, n: u8) -> FramedSocket {
        let mut peer = FramedSocket::new("127.0.0.1:0").await.unwrap();
        let mut message = RendezvousMessage::new();
        message.set_register_pk(RegisterPk {
            id: format!("7800040{n}"),
            uuid: vec![94; 32].into(), // shared machine, distinct IDs
            pk: vec![n; 32].into(),
            ..Default::default()
        });
        peer.send(&message, SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .unwrap();
        let (bytes, _) = peer.next_timeout(3000).await.unwrap().unwrap();
        let ack = RendezvousMessage::parse_from_bytes(&bytes).unwrap();
        assert_eq!(
            ack.register_pk_response().result.enum_value().unwrap(),
            register_pk_response::Result::OK
        );
        peer
    }

    async fn challenge(port: u16) -> (FramedStream, Vec<u8>) {
        let mut socket = FramedStream::new(format!("127.0.0.1:{port}"), None, 3000)
            .await
            .unwrap();
        let mut message = RendezvousMessage::new();
        message.set_peer_source(PeerSource::default());
        socket.send(&message).await.unwrap();
        let bytes = socket.next_timeout(3000).await.unwrap().unwrap();
        let response = RendezvousMessage::parse_from_bytes(&bytes).unwrap();
        let nonce = response.peer_source().challenge.to_vec();
        assert_eq!(nonce.len(), 32);
        (socket, nonce)
    }

    let _guard = CONTROL_AGENT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (mut env, port, address, instance, identity, secret) =
                start_control_pair(true, None).await;
            env.hbbs.kill().unwrap();
            env.hbbs.wait().unwrap();
            let (pk, sk) = sign::gen_keypair();
            let access = json!({"id":"78000401","uuid":base64::encode([94;32]),"blocked":true});
            fs::write(env.root.join("test-policy.json"),json!({
            "mode":"strict",
            "devices":[{"id":access["id"],"uuid":access["uuid"],"public_key":base64::encode(pk.0)}]
        }).to_string()).unwrap();
            env.hbbs = spawn_hbbs(&env.root, port);
            wait_until_listening(SocketAddr::from(([127, 0, 0, 1], port - 1))).await;
            let _source = enrol(port, 1).await;
            let mut target = enrol(port, 2).await;
            let mut request = RendezvousMessage::new();
            request.set_request_relay(RequestRelay {
                id: "78000402".to_owned(),
                uuid: uuid::Uuid::new_v4().to_string(),
                relay_server: "192.0.2.10:21117".to_owned(),
                ..Default::default()
            });
            let signed = |nonce: &[u8]| {
                let bytes = request.write_to_bytes().unwrap();
                let data = [b"starry-source-v1\0".as_slice(), nonce, &bytes].concat();
                let mut envelope = RendezvousMessage::new();
                envelope.set_peer_source(PeerSource {
                    id: "78000401".into(),
                    signature: sign::sign_detached(&data, &sk).to_bytes().to_vec().into(),
                    request: bytes.into(),
                    ..Default::default()
                });
                envelope
            };
            let mut anonymous = FramedStream::new(format!("127.0.0.1:{port}"), None, 3000)
                .await
                .unwrap();
            anonymous.send(&request).await.unwrap();
            assert!(target.next_timeout(300).await.is_none());

            let (mut one, nonce) = challenge(port).await;
            let proof = signed(&nonce);
            one.send(&proof).await.unwrap();
            let (bytes, _) = target.next_timeout(3000).await.unwrap().unwrap();
            assert!(matches!(
                RendezvousMessage::parse_from_bytes(&bytes).unwrap().union,
                Some(Union::RequestRelay(_))
            ));
            one.send(&proof).await.unwrap();
            assert!(target.next_timeout(300).await.is_none());
            let (mut two, other) = challenge(port).await;
            assert_ne!(nonce, other);
            two.send(&proof).await.unwrap();
            assert!(target.next_timeout(300).await.is_none());

            let (mut pending, nonce) = challenge(port).await;
            let token = service_token(
                &secret,
                &instance,
                CLIENT_URI,
                "starry.peer.access",
                TokenTime::Active,
                None,
            );
            let response = request_json(
                address,
                client_config(
                    &identity.ca_der,
                    Some((&identity.client_der, &identity.client_key)),
                ),
                "POST",
                "/control/v1/peers:access",
                Some(&token),
                &[],
                Some(access),
            )
            .await;
            assert_eq!(response.body["blocked"], true);
            pending.send(&signed(&nonce)).await.unwrap();
            assert!(target.next_timeout(300).await.is_none());
        });
}
