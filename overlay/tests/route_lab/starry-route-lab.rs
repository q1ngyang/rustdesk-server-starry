//! Lab fixture: official rendezvous wire format and independently verified
//! payloads. No remote desktop, no user tokens, no real client identity.
use hbb_common::{
    anyhow::{bail, ensure, Context, Result},
    bytes::Bytes,
    futures_util::{SinkExt, StreamExt},
    message_proto::IdPk,
    protobuf::Message as _,
    rendezvous_proto::{NatType, RendezvousMessage as Msg},
    tcp::FramedStream,
    tokio::{
        self,
        net::{TcpSocket, TcpStream, UdpSocket},
        time::{sleep, timeout, Duration, Instant},
    },
};
use serde_json::json;
use sodiumoxide::crypto::{box_, secretbox, sign};
use std::{
    collections::HashMap,
    env, fs,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio_tungstenite::{client_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};
use tungstenite::{client::IntoClientRequest, Message};
use uuid::Uuid;

struct Lab {
    options: HashMap<String, String>,
    hosts: HashMap<String, Ipv4Addr>,
    relays: HashMap<String, String>,
    tls: Option<rustls::ClientConfig>,
    forwarded: bool,
}
impl Lab {
    fn args() -> Result<Self> {
        let mut a = env::args().skip(1);
        let mut options = HashMap::new();
        let mut hosts = HashMap::new();
        let mut relays = HashMap::new();
        let mut forwarded = false;
        while let Some(flag) = a.next() {
            if flag == "--secure-tcp" || flag == "--expect-recheck" {
                options.insert(flag, String::new());
                continue;
            }
            if flag == "--forwarded" {
                forwarded = true;
                continue;
            }
            let value = a.next().context("missing argument")?;
            match flag.as_str() {
                "--resolve" => {
                    let (host, address) = value.split_once('=').context("host=lab_ip")?;
                    hosts.insert(host.to_owned(), address.parse()?);
                }
                "--relay-wss" => {
                    let (relay, url) = value
                        .split_once('=')
                        .context("host:port=wss://.../ws/relay")?;
                    relays.insert(relay.to_owned(), url.to_owned());
                }
                "--hbbs" | "--key-file" | "--mode" | "--source" | "--target" | "--ca"
                | "--expect" | "--bytes" | "--hold" | "--id-url" | "--origin" => {
                    options.insert(flag, value);
                }
                _ => bail!("unknown argument {flag}"),
            }
        }
        let mut tls = None;
        if let Some(ca) = options.get("--ca") {
            use rustls::pki_types::{pem::PemObject, CertificateDer};
            let bytes = fs::read(ca)?;
            let mut store = rustls::RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(&bytes) {
                store.add(cert?)?;
            }
            ensure!(!store.is_empty(), "no CA certificates");
            tls = Some(
                rustls::ClientConfig::builder()
                    .with_root_certificates(store)
                    .with_no_client_auth(),
            );
        }
        Ok(Self {
            options,
            hosts,
            relays,
            tls,
            forwarded,
        })
    }
    fn get(&self, name: &str) -> Result<&str> {
        self.options
            .get(name)
            .map(String::as_str)
            .with_context(|| format!("missing {name}"))
    }
    fn value(&self, name: &str, default: &str) -> String {
        self.options
            .get(name)
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    }
    async fn addr(&self, host: &str, port: u16) -> Result<SocketAddr> {
        let ip = if let Some(ip) = self.hosts.get(host) {
            *ip
        } else {
            tokio::net::lookup_host((host, port))
                .await?
                .find_map(|s| match s {
                    SocketAddr::V4(ip) => Some(*ip.ip()),
                    _ => None,
                })
                .context("IPv4 lab endpoint required")?
        };
        ensure!(
            ip.is_loopback() || ip.is_private() || ip.is_documentation(),
            "use a lab-only local destination or --resolve name=lab_ip"
        );
        Ok((ip, port).into())
    }
    async fn endpoint(&self, name: &str, default: u16) -> Result<SocketAddr> {
        let (host, port) = if let Some((h, p)) = name.rsplit_once(':') {
            (h, p.parse()?)
        } else {
            (name, default)
        };
        self.addr(host, port).await
    }
    async fn tcp(&self, addr: SocketAddr, bind: Ipv4Addr) -> Result<TcpStream> {
        let s = TcpSocket::new_v4()?;
        s.bind((bind, 0).into())?;
        let c = s.connect(addr).await?;
        c.set_nodelay(true)?;
        Ok(c)
    }
    async fn ws(&self, url: &str, bind: Ipv4Addr) -> Result<Leg> {
        let mut req = url.into_client_request()?;
        let uri = req.uri();
        ensure!(
            uri.scheme_str() == Some("wss")
                && (uri.path() == "/ws/id" || uri.path() == "/ws/relay"),
            "expected a WSS lab endpoint"
        );
        let addr = self
            .addr(
                uri.host().context("hostname missing")?,
                uri.port_u16().unwrap_or(443),
            )
            .await?;
        let actual = if self.forwarded {
            req.headers_mut()
                .insert("X-Real-IP", bind.to_string().parse()?);
            Ipv4Addr::UNSPECIFIED
        } else {
            bind
        };
        if let Some(origin) = self.options.get("--origin") {
            req.headers_mut().insert("Origin", origin.parse()?);
        }
        let raw = self.tcp(addr, actual).await?;
        let connector = self.tls.clone().map(|tls| Connector::Rustls(Arc::new(tls)));
        let (socket, _) = client_async_tls_with_config(req, raw, None, connector).await?;
        Ok(Leg::Ws(Box::new(socket)))
    }
    async fn signal(
        &self,
        ws: bool,
        bind: Ipv4Addr,
        udp: bool,
        public: &sign::PublicKey,
    ) -> Result<Leg> {
        if ws {
            return self.ws(self.get("--id-url")?, bind).await;
        }
        let addr = self.endpoint(self.get("--hbbs")?, 21116).await?;
        if udp {
            let sock = UdpSocket::bind((bind, 0)).await?;
            return Ok(Leg::Udp(sock, addr));
        }
        let tcp = self.tcp(addr, bind).await?;
        let mut socket = FramedStream::from(tcp, addr);
        if self.options.contains_key("--secure-tcp") {
            // The initial KeyExchange is an HBBS message, never a PunchHole.
            // Verify the ephemeral transport key before writing any request.
            let bytes = socket
                .next_timeout(5000)
                .await
                .context("missing HBBS KeyExchange")??;
            let hello = Msg::parse_from_bytes(&bytes)?;
            let [signed] = hello.key_exchange().keys.as_slice() else {
                bail!("expected a signed HBBS KeyExchange");
            };
            let verified = sign::verify(signed, public)
                .map_err(|_| hbb_common::anyhow::anyhow!("invalid HBBS signature"))?;
            let remote = box_::PublicKey::from_slice(&verified)
                .context("invalid HBBS transport key length")?;
            let (own, secret) = box_::gen_keypair();
            let key = secretbox::gen_key();
            let sealed = box_::seal(
                &key.0,
                &box_::Nonce([0; box_::NONCEBYTES]),
                &remote,
                &secret,
            );
            let mut response = Msg::new();
            response.mut_key_exchange().keys = vec![Bytes::copy_from_slice(&own.0), sealed.into()];
            socket.send(&response).await?;
            socket.set_key(key);
        }
        Ok(Leg::Tcp(socket))
    }
    async fn connect_relay(&self, ws: bool, relay: &str, bind: Ipv4Addr) -> Result<Leg> {
        if ws {
            return self
                .ws(
                    self.relays
                        .get(relay)
                        .context("missing exact --relay-wss mapping")?,
                    bind,
                )
                .await;
        }
        let addr = self.endpoint(relay, 21117).await?;
        let tcp = self.tcp(addr, bind).await?;
        Ok(Leg::Tcp(FramedStream::from(tcp, addr)))
    }
}

enum Leg {
    Ws(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    Tcp(FramedStream),
    Udp(UdpSocket, SocketAddr),
}
impl Leg {
    async fn send(&mut self, msg: &Msg) -> Result<()> {
        self.write(msg.write_to_bytes()?.into()).await
    }
    async fn write(&mut self, bytes: Bytes) -> Result<()> {
        match self {
            Self::Ws(s) => s.send(Message::Binary(bytes)).await?,
            Self::Tcp(s) => s.send_raw(bytes.to_vec()).await?,
            Self::Udp(s, addr) => {
                s.send_to(&bytes, *addr).await?;
            }
        }
        Ok(())
    }
    async fn data(&mut self) -> Result<Bytes> {
        match self {
            Self::Ws(s) => loop {
                match s.next().await.context("websocket EOF")?? {
                    Message::Binary(bytes) if !bytes.is_empty() => return Ok(bytes),
                    Message::Ping(b) => s.send(Message::Pong(b)).await?,
                    Message::Close(_) => bail!("websocket closed"),
                    _ => {}
                }
            },
            Self::Tcp(s) => Ok(s.next().await.context("TCP EOF")??.freeze()),
            Self::Udp(s, addr) => {
                let mut buf = vec![0; 65536];
                let (n, from) = s.recv_from(&mut buf).await?;
                ensure!(from.port() == addr.port(), "unexpected HBBS UDP port");
                buf.truncate(n);
                Ok(buf.into())
            }
        }
    }
    async fn recv(&mut self) -> Result<Msg> {
        Ok(Msg::parse_from_bytes(
            &timeout(Duration::from_secs(5), self.data())
                .await
                .context("signal read timeout")??,
        )?)
    }
    async fn transfer(&mut self, to: &mut Leg, size: usize, seed: u8) -> Result<()> {
        let mut left = size;
        while left > 0 {
            let n = left.min(16384);
            let payload = Bytes::from(
                (0..n)
                    .map(|i| seed.wrapping_add(i as u8))
                    .collect::<Vec<_>>(),
            );
            self.write(payload.clone()).await?;
            let mut count = 0;
            while count < n {
                let data = to.data().await?;
                ensure!(
                    !data.is_empty()
                        && count + data.len() <= n
                        && data[..] == payload[count..count + data.len()],
                    "payload mismatch"
                );
                count += data.len();
            }
            left -= n;
        }
        Ok(())
    }
}

async fn run(lab: &Lab) -> Result<()> {
    let mode = lab.get("--mode")?;
    let (wa, wb) = match mode {
        "native" => (false, false),
        "wss" => (true, true),
        "mixed" => (false, true),
        "mixed-reverse" => (true, false),
        _ => bail!("invalid --mode"),
    };
    let source = lab.value("--source", "0.0.0.0").parse()?;
    let target = lab.value("--target", "0.0.0.0").parse()?;
    let per_direction: usize = lab.value("--bytes", "32768").parse()?;
    let hold: usize = lab.value("--hold", "0").parse()?;
    ensure!(
        hold <= 300 && per_direction > hold && per_direction <= 16777216,
        "invalid byte count or duration"
    );
    let key = fs::read_to_string(lab.get("--key-file")?)?
        .trim()
        .to_owned();
    let public =
        sign::PublicKey::from_slice(&base64::decode(&key)?).context("use HBBS PUBLIC key file")?;
    let peer = format!("lab{}", &Uuid::new_v4().simple().to_string()[..12]);
    let (peer_pk, _) = sign::gen_keypair();
    let mut target_reg = lab
        .signal(wb, target, true, &public)
        .await
        .context("target registration transport")?;
    let mut register = Msg::new();
    register.mut_register_peer().id = peer.clone();
    target_reg.send(&register).await?;
    let reply = target_reg.recv().await.context("RegisterPeer reply")?;
    ensure!(
        reply.has_register_peer_response() && reply.register_peer_response().request_pk,
        "expected fresh RegisterPeerResponse"
    );
    let mut register = Msg::new();
    let pk = register.mut_register_pk();
    pk.id = peer.clone();
    pk.uuid = Bytes::copy_from_slice(Uuid::new_v4().as_bytes());
    pk.pk = Bytes::copy_from_slice(&peer_pk.0);
    target_reg.send(&register).await?;
    let reply = target_reg.recv().await.context("RegisterPk reply")?;
    ensure!(
        reply.has_register_pk_response() && reply.register_pk_response().result.value() == 0,
        "registration rejected code={}",
        reply.register_pk_response().result.value()
    );
    let mut ctrl = lab
        .signal(wa, source, false, &public)
        .await
        .context("controller signal transport")?;
    let mut msg = Msg::new();
    let ph = msg.mut_punch_hole_request();
    ph.id = peer.clone();
    ph.version = "1.5.5".to_owned();
    ph.licence_key = key.clone();
    ph.nat_type = NatType::SYMMETRIC.into();
    ph.force_relay = true;
    ctrl.send(&msg).await?;
    let incoming = tokio::select! {
        msg=ctrl.recv()=>msg.context("controller selection reply")?,
        msg=target_reg.recv()=>msg.context("target dispatch")?,
    };
    let expected = lab.value("--expect", "*");
    if incoming.has_punch_hole_response() {
        let denied = incoming.punch_hole_response();
        ensure!(
            denied.other_failure == "no eligible WebSocket relay",
            "HBBS rejected punch, code={}",
            denied.failure.value()
        );
        ensure!(expected == "none", "no eligible WSS relay");
        println!(
            "{}",
            json!({"stage":"no_eligible","mode":mode,"relay":null})
        );
        return Ok(());
    }
    ensure!(incoming.has_punch_hole(), "missing PunchHole");
    let offered = incoming.punch_hole();
    let relay = offered.relay_server.as_str();
    ensure!(offered.force_relay, "not a forced relay handshake");
    if relay.is_empty() {
        ensure!(expected == "none", "no eligible relay");
        println!(
            "{}",
            json!({"stage":"no_eligible","mode":mode,"relay":null})
        );
        return Ok(());
    }
    println!(
        "{}",
        json!({"stage":"offered","mode":mode,"relay":relay,"source":source,"target":target})
    );
    ensure!(expected == "*" || relay == expected, "selection mismatch");
    let recheck = lab.options.contains_key("--expect-recheck");
    if recheck {
        use std::io::Write;
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        ensure!(line.trim() == "resume", "expected test barrier");
    }
    let pairing = Uuid::new_v4().to_string();
    let mut return_socket = lab
        .signal(wb, target, false, &public)
        .await
        .context("return signal transport")?;
    let mut answer = Msg::new();
    let rr = answer.mut_relay_response();
    rr.uuid = pairing.clone();
    rr.socket_addr = offered.socket_addr.clone();
    rr.relay_server = relay.to_owned();
    rr.set_id(peer.clone());
    rr.version = "1.5.5".to_owned();
    return_socket.send(&answer).await?;
    let signed = ctrl.recv().await.context("relay response")?;
    ensure!(signed.has_relay_response(), "expected RelayResponse");
    let response = signed.relay_response();
    if recheck {
        ensure!(
            !response.refuse_reason.is_empty() && response.relay_server.is_empty(),
            "a superseded assignment was not rejected"
        );
        println!("{}", json!({"stage":"rechecked","mode":mode,"relay":null}));
        return Ok(());
    }
    ensure!(
        response.refuse_reason.is_empty()
            && response.relay_server == relay
            && response.uuid == pairing,
        "HBBS relay mismatch or refusal"
    );
    let identity = sign::verify(response.pk(), &public)
        .map_err(|_| hbb_common::anyhow::anyhow!("HBBS peer signature failed"))?;
    let identity = IdPk::parse_from_bytes(&identity)?;
    ensure!(
        identity.id == peer && identity.pk.as_ref() == peer_pk.0,
        "peer identity mismatch"
    );
    drop((return_socket, target_reg, ctrl));
    let mut a = lab
        .connect_relay(wa, relay, source)
        .await
        .context("HBBR source leg")?;
    let mut b = lab
        .connect_relay(wb, relay, target)
        .await
        .context("HBBR target leg")?;
    let mut join = Msg::new();
    let req = join.mut_request_relay();
    req.uuid = pairing;
    req.licence_key = key;
    b.send(&join).await?;
    a.send(&join).await?;
    if !wa && !wb {
        if let Leg::Tcp(s) = &mut a {
            s.set_raw();
        }
        if let Leg::Tcp(s) = &mut b {
            s.set_raw();
        }
    }
    let start = Instant::now();
    let rounds = hold + 1;
    let mut count = 0;
    for round in 0..rounds {
        if round > 0 {
            sleep(Duration::from_secs(1)).await;
        }
        let n = per_direction * (round + 1) / rounds - count;
        a.transfer(&mut b, n, 0x13).await.context("forward bytes")?;
        b.transfer(&mut a, n, 0x83).await.context("reverse bytes")?;
        count += n;
        if round == 0 {
            println!(
                "{}",
                json!({"stage":"paired","mode":mode,"relay":relay,"verified_signed_peer":true,"secure_tcp": (!wa || !wb) && lab.options.contains_key("--secure-tcp"),"first_bytes_each":count})
            );
        }
    }
    println!(
        "{}",
        json!({"stage":"complete","mode":mode,"relay":relay,"bytes_a_to_b":count,"bytes_b_to_a":count,"expected_hbbr_rx":2*count,"expected_hbbr_tx":2*count,"elapsed_ms":start.elapsed().as_millis()})
    );
    Ok(())
}

fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    sodiumoxide::init().map_err(|_| hbb_common::anyhow::anyhow!("sodium init failed"))?;
    let lab = Lab::args()?;
    let hold: u64 = lab.value("--hold", "0").parse()?;
    ensure!(hold <= 300, "hold too long");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(hold + 18), run(&lab))
                .await
                .context("lab timeout")?
        })
}
