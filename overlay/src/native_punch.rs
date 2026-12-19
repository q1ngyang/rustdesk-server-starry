//! IPv4 UDP is a candidate of an already authorized native TCP request.
//! A NAT observation is not authentication. Never send to a decoded UDP address.
use super::*;
use std::sync::Mutex as BudgetLock;

const TTL: Duration = Duration::from_secs(6);
const MAX_MAPPINGS: usize = 8192;
const MAX_IPS: usize = 2048;
const RATE: usize = 4096;
const PER_IP: usize = 96;

struct Probes {
    since: Instant,
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
    mapped: HashMap<SocketAddr, Instant>,
}

impl Probes {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            total: 0,
            by_ip: HashMap::new(),
            mapped: HashMap::new(),
        }
    }

    fn allow(&mut self, addr: SocketAddr, probe: bool, now: Instant) -> bool {
        if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
            return false;
        }
        if now.duration_since(self.since) >= Duration::from_secs(1) {
            self.since = now;
            self.total = 0;
            self.by_ip.clear();
            self.mapped.retain(|_, t| now.duration_since(*t) < TTL);
        }
        if self.total >= RATE
            || (self.by_ip.len() >= MAX_IPS && !self.by_ip.contains_key(&addr.ip()))
        {
            return false;
        }
        let n = self.by_ip.entry(addr.ip()).or_default();
        if *n >= PER_IP {
            return false;
        }
        *n += 1;
        self.total += 1;
        if probe {
            if self.mapped.len() >= MAX_MAPPINGS && !self.mapped.contains_key(&addr) {
                return false;
            }
            self.mapped.insert(addr, now);
        }
        true
    }

    fn mapped(&self, ip: IpAddr, port: i32, now: Instant) -> bool {
        let Ok(port) = u16::try_from(port) else {
            return false;
        };
        ip.is_ipv4()
            && port != 0
            && self
                .mapped
                .get(&SocketAddr::new(ip, port))
                .is_some_and(|at| now.duration_since(*at) < TTL)
    }
}

static PROBES: Lazy<BudgetLock<Probes>> = Lazy::new(|| BudgetLock::new(Probes::new()));
static ENABLED: Lazy<bool> = Lazy::new(|| {
    !matches!(
        std::env::var("STARRY_NATIVE_UDP").as_deref(),
        Ok("false" | "0")
    )
});

pub(super) fn allow(addr: SocketAddr, probe: bool) -> bool {
    *ENABLED
        && PROBES
            .lock()
            .is_ok_and(|mut p| p.allow(try_into_v4(addr), probe, Instant::now()))
}

// An echo is the exact opaque value sent to B. Only decode a well-formed
// IPv4 AddrMangle for the TCP map lookup (upstream subtracts unchecked).
fn route(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.is_empty() || bytes.len() > 11 {
        return None;
    }
    let mut padded = [0; 16];
    padded[..bytes.len()].copy_from_slice(bytes);
    let raw = u128::from_le_bytes(padded);
    let stamp = (raw >> 17) & u32::MAX as u128;
    u32::try_from((raw >> 49).checked_sub(stamp)?).ok()?;
    u16::try_from((raw & 0x1ffff).checked_sub(stamp & 0xffff)?).ok()?;
    Some(AddrMangle::decode(bytes))
}

pub(super) struct Ticket {
    target: String,
    source: Option<String>,
    echo: Bytes,
    relay: String,
    endpoint: SocketAddr,
    revision: u64,
    issued: Instant,
}

impl Ticket {
    fn valid(
        &self,
        phs: &PunchHoleSent,
        addr: SocketAddr,
        endpoint: SocketAddr,
        revision: u64,
    ) -> bool {
        self.issued.elapsed() < TTL
            && self.target == phs.id
            && self.echo == phs.socket_addr
            && self.endpoint == endpoint
            && self.revision == revision
            && try_into_v4(endpoint).ip() == try_into_v4(addr).ip()
            && addr.port() != 0
    }
}

impl RendezvousServer {
    pub(super) async fn offer_udp(
        &self,
        controller: SocketAddr,
        target: &str,
        endpoint: SocketAddr,
        revision: u64,
        port: i32,
        punch: &mut PunchHole,
        source: Option<String>,
    ) {
        let controller = try_into_v4(controller);
        let mut pending = self.tcp_punch.lock().await;
        let Some(Sink::TcpStream(_, slot)) = pending.get_mut(&controller) else {
            return;
        };
        *slot = None;
        if !*ENABLED
            || punch.force_relay
            || punch.nat_type.enum_value() == Ok(NatType::SYMMETRIC)
            || ALWAYS_USE_RELAY.load(Ordering::SeqCst)
            || !try_into_v4(endpoint).is_ipv4()
            || !PROBES
                .lock()
                .is_ok_and(|p| p.mapped(controller.ip(), port, Instant::now()))
        {
            return;
        }
        punch.udp_port = port;
        *slot = Some(Box::new(Ticket {
            target: target.to_owned(),
            source,
            endpoint,
            revision,
            echo: punch.socket_addr.clone(),
            relay: punch.relay_server.clone(),
            issued: Instant::now(),
        }));
    }

    pub(super) async fn udp_answer(&mut self, phs: PunchHoleSent, addr: SocketAddr) {
        let Some(controller) = route(&phs.socket_addr) else {
            return;
        };
        let Some(peer) = self.pm.get_in_memory(&phs.id).await else {
            return;
        };
        let _guard = self.pm.db.access_change.clone().read_owned().await;
        let peer = peer.read().await;
        if peer.last_reg_time.elapsed().as_millis() >= REG_TIMEOUT as u128
            || self.unavailable(&phs.id)
            || ALWAYS_USE_RELAY.load(Ordering::SeqCst)
        {
            return;
        }
        let mut pending = self.tcp_punch.lock().await;
        let Some(Sink::TcpStream(_, Some(ticket))) = pending.get(&controller) else {
            return;
        };
        if !ticket.valid(&phs, addr, peer.socket_addr, peer.endpoint_revision)
            || ticket
                .source
                .as_ref()
                .is_some_and(|id| self.unavailable(id))
        {
            return;
        }
        crate::stages::record(Some(controller), "udp_answer", false, None);
        let relay_server = ticket.relay.clone();
        let mut sink = pending.remove(&controller);
        drop(pending);
        let pk = match &self.inner.sk {
            Some(sk) if !phs.version.is_empty() => {
                let id_pk = hbb_common::message_proto::IdPk {
                    id: phs.id,
                    pk: peer.pk.clone(),
                    ..Default::default()
                };
                let Ok(data) = id_pk.write_to_bytes() else {
                    return;
                };
                sign::sign(&data, sk).into()
            }
            _ => Bytes::new(),
        };
        drop(peer);
        drop(_guard);
        let mut response = PunchHoleResponse {
            socket_addr: AddrMangle::encode(addr).into(),
            pk,
            relay_server,
            is_udp: true,
            ..Default::default()
        };
        if let Ok(nat) = phs.nat_type.enum_value() {
            response.set_nat_type(nat);
        }
        let mut msg = RendezvousMessage::new();
        msg.set_punch_hole_response(response);
        tokio::spawn(async move {
            Self::send_to_sink(&mut sink, msg).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_mapping_bounds_retry_expiry_and_budget() {
        let mut p = Probes::new();
        let a: SocketAddr = "192.0.2.7:65535".parse().unwrap();
        let t = Instant::now();
        for port in [-1, 0, 1, 65535, 65536, i32::MAX] {
            assert!(!p.mapped(a.ip(), port, t));
        }
        assert!(p.allow(a, true, t));
        assert!(p.mapped(a.ip(), 65535, t));
        assert!(!p.mapped("192.0.2.8".parse().unwrap(), 65535, t));
        assert!(!p.mapped(a.ip(), 65535, t + TTL));
        for _ in 1..PER_IP {
            assert!(p.allow(a, true, t));
        }
        assert!(!p.allow(a, true, t));
        assert!(p.allow(a, true, t + TTL));
        assert!(p.mapped(a.ip(), 65535, t + TTL));
        assert_eq!(route(&AddrMangle::encode(a)), Some(a));
        assert!(route(&[255; 11]).is_none() && route(&[0, 0, 2]).is_none());
    }
    #[test]
    fn reply_uses_new_port_but_current_registration_and_exact_echo() {
        let endpoint = "192.0.2.2:1000".parse().unwrap();
        let addr = "192.0.2.2:5000".parse().unwrap();
        let mut p = PunchHoleSent {
            id: "target".into(),
            socket_addr: AddrMangle::encode(addr).into(),
            ..Default::default()
        };
        let mut t = Ticket {
            target: p.id.clone(),
            source: None,
            endpoint,
            revision: 3,
            echo: p.socket_addr.clone(),
            relay: String::new(),
            issued: Instant::now(),
        };
        assert!(t.valid(&p, addr, endpoint, 3));
        assert!(!t.valid(&p, addr, endpoint, 4));
        assert!(!t.valid(&p, addr, addr, 3));
        assert!(!t.valid(&p, "192.0.2.3:5000".parse().unwrap(), endpoint, 3));
        p.id.push('x');
        assert!(!t.valid(&p, addr, endpoint, 3));
        p.id.pop();
        p.socket_addr = Bytes::new();
        assert!(!t.valid(&p, addr, endpoint, 3));
        p.socket_addr = t.echo.clone();
        t.issued -= TTL;
        assert!(!t.valid(&p, addr, endpoint, 3));
    }
}
