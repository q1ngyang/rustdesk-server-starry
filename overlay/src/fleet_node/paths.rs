//! Ephemeral paired observations. No user payload or endpoint address on the wire.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, net::IpAddr, sync::Mutex, time::Instant};

pub const PREFIX: &[u8] = b"starry-fleet/v2/path-read\n";
static UNTIL: AtomicU64 = AtomicU64::new(0);
static QUEUE: Mutex<VecDeque<Row>> = Mutex::new(VecDeque::new());
pub(crate) type Row = (i64, [(String, Option<u32>); 2]);
pub(crate) fn tag(uuid: &str, ip: IpAddr, transport: &str) -> String {
    base64::encode(Sha256::digest(format!(
        "fleet-path/1\n{uuid}\n{}\n{transport}",
        ip.to_canonical()
    )))
}
pub(crate) fn query(center: &str, node: &str, generation: u64, at: i64, nonce: &str) -> Vec<u8> {
    [
        PREFIX,
        format!("{center}\n{node}\n{generation}\n{at}\n{nonce}").as_bytes(),
    ]
    .concat()
}
pub fn respond(b: &[u8]) -> Option<Vec<u8>> {
    let n = NODE.get()?;
    if !(160..=300).contains(&b.len()) {
        return None;
    }
    let (body, sig) = b.split_at(b.len() - 64);
    let tail = std::str::from_utf8(body.strip_prefix(PREFIX)?).ok()?;
    let mut p = tail.rsplit('\n');
    let nonce = p.next()?;
    let at: i64 = p.next()?.parse().ok()?;
    let now = chrono::Utc::now().timestamp_millis();
    if !key32(nonce)
        || now.abs_diff(at) > 15000
        || body != query(&n.id.center_id, &n.id.node_id, n.id.generation, at, nonce)
    {
        return None;
    }
    let gate = n.gate.read().ok()?;
    if !gate.valid(false) {
        return None;
    }
    let pk = sign::PublicKey::from_slice(&base64::decode(&gate.key).ok()?)?;
    if !sign::verify_detached(&sign::Signature::from_bytes(sig).ok()?, body, &pk) {
        return None;
    }
    UNTIL.store(boot_ms().saturating_add(45000), Ordering::Relaxed);
    let mut q = QUEUE.lock().ok()?;
    q.retain(|r| now.abs_diff(r.0) < 120000);
    let mut reply = serde_json::to_vec(&*q).ok()?;
    drop(q);
    let sig = sign::sign_detached(&[b, &reply].concat(), &n.signing);
    reply.extend(sig.to_bytes());
    Some(reply)
}

pub struct Leg {
    ip: IpAddr,
    fd: i32,
    ws: bool,
    verified: bool,
    bytes: usize,
    delivery_bytes: usize,
    challenge: Option<(Instant, [u8; 16])>,
    rtt: Option<u32>,
}
impl Leg {
    pub fn new(fd: i32, peer: IpAddr, ws: bool, forwarded: Option<IpAddr>) -> Self {
        // Only a trusted terminating proxy that overwrites X-Real-IP and
        // passes control frames through may be declared by the operator.
        let matches_proxy = |name: &str| {
            ws && env::var(name).ok().is_some_and(|s| {
                s.split(',').any(|v| {
                    v.trim()
                        .parse::<IpAddr>()
                        .is_ok_and(|v| v.to_canonical() == peer.to_canonical())
                })
            })
        };
        let trusted = matches_proxy("STARRY_FLEET_WS_PASSTHROUGH");
        // A terminating proxy can identify the leg for diagnostics, but a
        // Pong it may generate is never an endpoint latency observation.
        let ip = forwarded
            .filter(|_| trusted || matches_proxy("STARRY_FLEET_WS_PROXY"))
            .unwrap_or(peer);
        Self {
            ip,
            fd,
            ws,
            verified: !ws || (trusted && forwarded.is_some()),
            bytes: 0,
            delivery_bytes: 0,
            challenge: None,
            rtt: None,
        }
    }
    pub fn traffic(&mut self, len: usize) {
        self.bytes = self.bytes.saturating_add(len)
    }
    // A proxy can buffer a complete burst for longer than the pair idle
    // timeout. Queue an empty Ping *in order* with the data so the reader
    // can report progress even when it sends no application messages.
    // Never issue timer probes, extend the deadline on writes or count
    // control frames as payload. One large frame costs at most one Ping.
    pub fn delivery_probe(&mut self, len: usize) -> bool {
        const STEP: usize = 256 * 1024;
        if !self.ws {
            return false;
        }
        let bytes = self.delivery_bytes.saturating_add(len);
        self.delivery_bytes = bytes % STEP;
        bytes >= STEP
    }
    pub fn pong(&mut self, bytes: &[u8]) {
        if let Some((start, nonce)) = &self.challenge {
            if nonce == bytes && self.rtt.is_none() {
                let us = start.elapsed().as_micros();
                if us > 0 && us <= 5_000_000 {
                    self.rtt = Some(us.div_ceil(1000) as u32);
                }
            }
        }
    }
    fn sample(&mut self) -> Option<[u8; 16]> {
        if self.ws {
            if self.verified && self.challenge.is_none() {
                let mut nonce = [0; 16];
                sodiumoxide::randombytes::randombytes_into(&mut nonce);
                self.challenge = Some((Instant::now(), nonce));
                return Some(nonce);
            }
        } else if self.rtt.is_none() {
            #[cfg(target_os = "linux")]
            {
                // SAFETY: the socket is still owned by the relay loop. getsockopt
                // writes at most the advertised tcp_info size and retains no pointers.
                let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
                let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::getsockopt(
                        self.fd,
                        libc::IPPROTO_TCP,
                        libc::TCP_INFO,
                        (&mut info as *mut libc::tcp_info).cast(),
                        &mut len,
                    )
                } == 0
                    && info.tcpi_rtt > 0
                {
                    self.rtt = Some(info.tcpi_rtt.div_ceil(1000));
                }
            }
        }
        None
    }
}
pub struct Pair {
    start: Instant,
    done: bool,
}
impl Pair {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            done: !managed() || boot_ms() >= UNTIL.load(Ordering::Relaxed),
        }
    }
    pub fn measure(&mut self, id: &str, a: &mut Leg, b: &mut Leg) -> [Option<[u8; 16]>; 2] {
        if self.done
            || a.bytes.min(b.bytes) < 512
            || a.bytes.saturating_add(b.bytes) < 8192
            || self.start.elapsed() < Duration::from_millis(500)
        {
            return [None, None];
        }
        if self.start.elapsed() > Duration::from_secs(90)
            || boot_ms() >= UNTIL.load(Ordering::Relaxed)
        {
            self.done = true;
            return [None, None];
        }
        let probes = if a.verified && b.verified {
            [a.sample(), b.sample()]
        } else {
            [None, None]
        };
        if a.rtt.is_some() && b.rtt.is_some() || !a.verified || !b.verified {
            self.done = true;
            let row = [a, b].map(|leg| {
                (
                    tag(id, leg.ip, if leg.ws { "wss" } else { "native" }),
                    leg.rtt,
                )
            });
            if row[0].0 != row[1].0 {
                if let Ok(mut q) = QUEUE.lock() {
                    if q.len() >= 96 {
                        q.pop_front();
                    }
                    q.push_back((chrono::Utc::now().timestamp_millis(), row));
                }
            }
        }
        probes
    }
}
