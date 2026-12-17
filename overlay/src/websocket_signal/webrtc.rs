//! Optional signalling for the desktop client's WebRTC transport race.
//! The ordinary signed relay response still uses the one-shot punch map.
use super::{routing, SessionRoute, WsWriteTransport};
use hbb_common::{
    bytes::Bytes,
    log,
    protobuf::Message,
    rendezvous_proto::{IceCandidate, RelayResponse, RendezvousMessage},
    tokio, try_into_v4,
};
use once_cell::sync::Lazy;
use serde_derive::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

const LIFETIME: Duration = Duration::from_secs(30);
const MAX_ENDPOINT: usize = 16 * 1024;
const MAX_CANDIDATE: usize = 4096;
const MAX_PER_DIRECTION: usize = 64;
const MAX_ACTIVE: usize = 2048;
const MAX_ROUTES: usize = 8192;
const MAX_PER_TARGET: usize = 32;
const MAX_PER_SOURCE: usize = 128;

static REQUESTED: Lazy<bool> = Lazy::new(|| {
    std::env::var("STARRY_WEBRTC_SIGNAL").is_ok_and(|v| v.eq_ignore_ascii_case("true"))
});
static ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: Lazy<Mutex<Registry>> = Lazy::new(Mutex::default);

fn state() -> MutexGuard<'static, Registry> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn configure(forced: bool) {
    let enabled = *REQUESTED && !forced;
    let mut registry = state();
    ENABLED.store(enabled, Ordering::Release);
    if !enabled {
        registry.cancel_all(true);
    }
    log::info!("STARRY_WEBRTC_SIGNAL={} requested={} always_use_relay={} requires trusted WSS desktop connections", enabled, *REQUESTED, forced);
}

pub(crate) fn start(forced: bool) {
    configure(forced);
    // Keep the disabled baseline observable, too. The only values logged
    // here are aggregate counters. Never log peer, endpoint or ICE material.
    tokio::spawn(async {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut previous = String::new();
        loop {
            tick.tick().await;
            state().sweep(Instant::now());
            let mut current = String::new();
            status(&mut current);
            if current != previous {
                log::info!("STARRY_WEBRTC_STATS {}", current.trim().replace('\n', " "));
                previous = current;
            }
        }
    });
}

fn trusted(writer: &WsWriteTransport) -> bool {
    writer.trusted_wss && !writer.browser && !writer.is_closed()
}

#[derive(Deserialize)]
struct Endpoint {
    #[serde(rename = "type")]
    kind: String,
    ice_policy: String,
    sdp: String,
}

// Match hbb_common's wire session_key (the offer's bare fingerprint,
// including its algorithm). It is only a correlation value, never authority.
fn fingerprint(value: &str, kind: &str) -> Option<String> {
    if value.len() > MAX_ENDPOINT {
        return None;
    }
    let payload = value.strip_prefix("webrtc://")?;
    let desc: Endpoint = serde_json::from_slice(&base64::decode(payload).ok()?).ok()?;
    if desc.kind != kind || desc.ice_policy != "all" || !desc.sdp.starts_with("v=0\r\n") {
        return None;
    }
    let mut media = None;
    let mut application = false;
    let mut fingerprint = None;
    for line in desc.sdp.lines() {
        if line.starts_with("m=") {
            media = Some(line.starts_with("m=application "));
            application |= media == Some(true);
        }
        if media == Some(false) {
            continue;
        }
        if let Some(fp) = line.strip_prefix("a=fingerprint:") {
            let digest = fp.strip_prefix("sha-256 ")?;
            if digest.len() != 95
                || digest
                    .split(':')
                    .any(|b| b.len() != 2 || !b.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                return None;
            }
            if fingerprint.replace(fp).is_some_and(|prev| prev != fp) {
                return None;
            }
        }
    }
    if !application {
        return None;
    }
    fingerprint.map(str::to_owned)
}

// A queued candidate can expire or its registration can be replaced before
// the writer resumes. Avoid retaining the whole session with each frame.
pub(super) struct Delivery {
    live: Arc<AtomicBool>,
    deadline: Instant,
    bytes: Vec<u8>,
}

impl Delivery {
    pub(super) fn into_bytes(self) -> Option<Vec<u8>> {
        (self.live.load(Ordering::Acquire) && Instant::now() < self.deadline).then_some(self.bytes)
    }
}

struct Attempt {
    source: IpAddr,
    peer: String,
    generation: u64,
    controller: WsWriteTransport,
    target: WsWriteTransport,
    key: String,
    offer_hash: [u8; 32],
    echo: Bytes,
    deadline: Instant,
    live: Arc<AtomicBool>,
    answered: bool,
    seen: [HashSet<[u8; 32]>; 2],
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

struct Retired {
    deadline: Instant,
    echo: Bytes,
    // Server policy or ICE expiry can end the extension while an ordinary
    // relay response is still due. Never hand it to a replacement writer.
    pending: Option<(u64, String)>,
}

#[derive(Default)]
struct Registry {
    active: HashMap<SocketAddr, Attempt>,
    echoes: HashMap<Bytes, SocketAddr>,
    // A response has no session_key. Keep the old return address out of
    // service for another negotiation, even after an early disconnect.
    retired: HashMap<SocketAddr, Retired>,
    offers: u64,
    skipped_policy: u64,
    skipped_format: u64,
    skipped_limit: u64,
    answers: u64,
    forwarded: [u64; 2],
    expired: u64,
    dropped: u64,
}

impl Registry {
    fn retire(&mut self, addr: SocketAddr) {
        self.end(addr, false);
    }

    fn end(&mut self, addr: SocketAddr, allow_pending: bool) {
        if let Some(entry) = self.active.remove(&addr) {
            self.echoes.remove(&entry.echo);
            let pending = (allow_pending
                && !entry.answered
                && !entry.controller.is_closed()
                && !entry.target.is_closed())
            .then(|| (entry.controller.connection_id, entry.peer.clone()));
            self.retired.insert(
                addr,
                Retired {
                    deadline: Instant::now() + LIFETIME,
                    echo: entry.echo.clone(),
                    pending,
                },
            );
        }
    }

    fn cancel_all(&mut self, allow_pending: bool) {
        for addr in self.active.keys().copied().collect::<Vec<_>>() {
            self.end(addr, allow_pending);
        }
    }

    fn old_reply(&mut self, addr: SocketAddr, rr: &mut RelayResponse) -> Reply {
        let plain_relay = rr.id().is_empty() && rr.webrtc_sdp_answer.is_empty();
        rr.webrtc_sdp_answer.clear();
        let Some(old) = self.retired.get_mut(&addr) else {
            return Reply::Ordinary;
        };
        // RequestRelay's independent acknowledgement has neither peer ID nor
        // answer. IPv6 echoes are stable for the lifetime of the connection.
        if old.echo != rr.socket_addr || plain_relay {
            return Reply::Ordinary;
        }
        if let Some((id, peer)) = old.pending.as_ref() {
            if rr.id() == peer {
                let id = *id;
                old.pending = None;
                return Reply::Bound(id);
            }
        }
        Reply::Ignore
    }

    fn sweep(&mut self, now: Instant) {
        self.retired.retain(|_, entry| now < entry.deadline);
        let due: Vec<_> = self
            .active
            .iter()
            .filter_map(|(addr, item)| {
                (item.deadline <= now || item.controller.is_closed() || item.target.is_closed())
                    .then_some(*addr)
            })
            .collect();
        for addr in due {
            self.end(addr, true);
            self.expired += 1;
        }
    }

    fn full(&self, peer: &str, source: IpAddr) -> bool {
        self.active.len() >= MAX_ACTIVE
            || self.active.len() + self.retired.len() >= MAX_ROUTES
            || self.active.values().filter(|v| v.source == source).count() >= MAX_PER_SOURCE
            || self.active.values().filter(|v| v.peer == peer).count() >= MAX_PER_TARGET
    }
}

pub(super) fn cancel_all() {
    state().cancel_all(false);
}

pub(super) fn disconnect(connection_id: u64) {
    let mut reg = state();
    let ended: Vec<_> = reg
        .active
        .iter()
        .filter_map(|(addr, e)| {
            (e.controller.connection_id == connection_id || e.target.connection_id == connection_id)
                .then_some(*addr)
        })
        .collect();
    for addr in ended {
        reg.retire(addr);
    }
}

pub(crate) fn cancel(addr: SocketAddr) {
    let mut registry = state();
    let addr = try_into_v4(addr);
    registry.retire(addr);
    if let Some(entry) = registry.retired.get_mut(&addr) {
        entry.pending = None;
    }
}

pub(super) fn status(output: &mut String) {
    let reg = state();
    let _ = writeln!(output, "webrtc_signal: {}", ENABLED.load(Ordering::Acquire));
    let _ = writeln!(output, "webrtc_active: {}", reg.active.len());
    let _ = writeln!(output, "webrtc_offers_total: {}", reg.offers);
    let _ = writeln!(
        output,
        "webrtc_skipped_policy_total: {}",
        reg.skipped_policy
    );
    let _ = writeln!(
        output,
        "webrtc_skipped_format_total: {}",
        reg.skipped_format
    );
    let _ = writeln!(output, "webrtc_skipped_limit_total: {}", reg.skipped_limit);
    let _ = writeln!(output, "webrtc_answers_total: {}", reg.answers);
    let _ = writeln!(output, "webrtc_ice_to_target_total: {}", reg.forwarded[0]);
    let _ = writeln!(
        output,
        "webrtc_ice_to_controller_total: {}",
        reg.forwarded[1]
    );
    let _ = writeln!(output, "webrtc_expired_total: {}", reg.expired);
    let _ = writeln!(output, "webrtc_ice_dropped_total: {}", reg.dropped);
}

pub(crate) async fn dispatch(
    addr: SocketAddr,
    source: IpAddr,
    peer: &str,
    expected: SessionRoute,
    mut message: RendezvousMessage,
    offer: String,
    desktop_ws: bool,
) -> bool {
    let Some(target) = routing::current_writer(peer, expected).await else {
        return false;
    };
    let send = |m: &RendezvousMessage| {
        m.write_to_bytes()
            .is_ok_and(|bytes| target.send_binary(bytes).is_ok())
    };
    let addr = try_into_v4(addr);
    let controller =
        if desktop_ws && !offer.is_empty() && trusted(&target) && ENABLED.load(Ordering::Acquire) {
            routing::connection_writer(addr).await.filter(trusted)
        } else {
            None
        };
    let key = controller
        .as_ref()
        .and_then(|_| fingerprint(&offer, "offer"));
    let mut reg = state();
    if let Some(entry) = reg.active.get(&addr) {
        // Never rebind another request to an in-flight return socket.
        if entry.peer != peer
            || entry.generation != expected.generation
            || entry.target.connection_id != expected.connection_id
            || controller.as_ref().map(|c| c.connection_id) != Some(entry.controller.connection_id)
            || entry.offer_hash != <[u8; 32]>::from(Sha256::digest(offer.as_bytes()))
            || entry.answered
            || entry.deadline <= Instant::now()
        {
            return true;
        }
        let punch = message.mut_punch_hole();
        punch.socket_addr = entry.echo.clone();
        punch.webrtc_sdp_offer = offer;
        if send(&message) {
            return true;
        }
        reg.retire(addr);
        return false;
    }
    let Some(controller) = controller.filter(|_| ENABLED.load(Ordering::Acquire)) else {
        if !offer.is_empty() {
            reg.skipped_policy += 1;
        }
        return send(&message);
    };
    let Some(key) = key else {
        reg.skipped_format += 1;
        return send(&message);
    };
    if reg.retired.contains_key(&addr)
        || reg.full(peer, source)
        || target.is_closed()
        || controller.is_closed()
    {
        reg.skipped_limit += 1;
        return send(&message);
    }
    let offer_hash = Sha256::digest(offer.as_bytes()).into();
    let punch = message.mut_punch_hole();
    let echo = punch.socket_addr.clone();
    punch.webrtc_sdp_offer = offer;
    if message.compute_size() > target.max_frame_bytes as u64 {
        message.mut_punch_hole().webrtc_sdp_offer.clear();
        reg.skipped_limit += 1;
        return send(&message);
    }
    reg.echoes.insert(echo.clone(), addr);
    reg.active.insert(
        addr,
        Attempt {
            source,
            peer: peer.to_owned(),
            generation: expected.generation,
            controller,
            target: target.clone(),
            key,
            offer_hash,
            echo,
            deadline: Instant::now() + LIFETIME,
            live: Arc::new(AtomicBool::new(true)),
            answered: false,
            seen: Default::default(),
        },
    );
    if !send(&message) {
        reg.retire(addr);
        return false;
    }
    reg.offers += 1;
    true
}

pub(crate) enum Reply {
    Ignore,
    Ordinary,
    Bound(u64),
}

// Run before RelayResponse.id is replaced by its signed peer key.
pub(crate) fn claim(
    addr: SocketAddr,
    sender: Option<&WsWriteTransport>,
    rr: &mut RelayResponse,
) -> Reply {
    let addr = try_into_v4(addr);
    let valid_answer = sender.is_some_and(trusted)
        && rr.refuse_reason.is_empty()
        && !rr.uuid.is_empty()
        && fingerprint(&rr.webrtc_sdp_answer, "answer").is_some();
    let mut reg = state();
    let Some(entry) = reg.active.get_mut(&addr) else {
        return reg.old_reply(addr, rr);
    };
    if entry.echo != rr.socket_addr
        || rr.id() != entry.peer
        || entry.answered
        || entry.controller.is_closed()
        || entry.target.is_closed()
    {
        return Reply::Ignore;
    }
    let connection_id = entry.controller.connection_id;
    if valid_answer && Instant::now() < entry.deadline && ENABLED.load(Ordering::Acquire) {
        entry.answered = true;
    } else {
        rr.webrtc_sdp_answer.clear();
        reg.retire(addr);
    }
    Reply::Bound(connection_id)
}

pub(crate) fn finalize(
    addr: SocketAddr,
    message: &mut RendezvousMessage,
    writer: &WsWriteTransport,
) {
    let mut reg = state();
    let addr = try_into_v4(addr);
    let valid = reg.active.get(&addr).is_some_and(|e| {
        e.answered
            && e.controller.connection_id == writer.connection_id
            && !e.target.is_closed()
            && e.deadline > Instant::now()
    });
    if !valid
        || message.relay_response().pk().is_empty()
        || message.relay_response().webrtc_sdp_answer.is_empty()
        || !message.relay_response().refuse_reason.is_empty()
        || message.compute_size() > writer.max_frame_bytes as u64
    {
        message.mut_relay_response().webrtc_sdp_answer.clear();
        reg.retire(addr);
    } else {
        reg.answers += 1;
    }
}

pub(crate) fn candidate(addr: SocketAddr, sender: &WsWriteTransport, ice: IceCandidate) -> bool {
    if !trusted(sender) || !ENABLED.load(Ordering::Acquire) {
        return false;
    }
    let mut registry = state();
    let accepted = registry.forward(addr, sender, ice);
    if !accepted {
        registry.dropped += 1;
    }
    // Bad extensions must not close a controller's ordinary punch socket.
    accepted
        || registry
            .active
            .get(&try_into_v4(addr))
            .is_some_and(|entry| entry.controller.connection_id == sender.connection_id)
}

impl Registry {
    fn forward(&mut self, addr: SocketAddr, sender: &WsWriteTransport, ice: IceCandidate) -> bool {
        if ice.session_key.len() > 128
            || ice.candidate.is_empty()
            || ice.candidate.len() > MAX_CANDIDATE
        {
            return false;
        }
        let (addr, direction) = match (ice.id.is_empty(), ice.socket_addr.is_empty()) {
            (false, true) => (try_into_v4(addr), 0),
            (true, false) => {
                let Some(controller) = self.echoes.get(&ice.socket_addr) else {
                    return false;
                };
                (*controller, 1)
            }
            _ => return false,
        };
        let Some(entry) = self.active.get_mut(&addr) else {
            return false;
        };
        if entry.deadline <= Instant::now()
            || entry.key != ice.session_key
            || entry.controller.is_closed()
            || entry.target.is_closed()
        {
            return false;
        }
        let receiver = if direction == 0 {
            if !entry.answered
                || sender.connection_id != entry.controller.connection_id
                || ice.id != entry.peer
            {
                return false;
            }
            &entry.target
        } else {
            &entry.controller
        };
        let hash: [u8; 32] = Sha256::digest(ice.candidate.as_bytes()).into();
        let seen = &mut entry.seen[direction];
        if seen.contains(&hash) {
            return true;
        }
        if seen.len() >= MAX_PER_DIRECTION {
            self.dropped += 1;
            return true;
        }
        let mut msg = RendezvousMessage::new();
        msg.set_ice_candidate(IceCandidate {
            session_key: ice.session_key,
            candidate: ice.candidate,
            ..Default::default()
        });
        let Ok(bytes) = msg.write_to_bytes() else {
            return false;
        };
        if bytes.len() <= receiver.max_frame_bytes
            && receiver.send_ice(Delivery {
                live: entry.live.clone(),
                deadline: entry.deadline,
                bytes,
            })
        {
            seen.insert(hash);
            self.forwarded[direction] += 1;
        } else {
            self.dropped += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websocket_signal::session::Queues;

    fn setup(capacity: usize) -> (Registry, SocketAddr, WsWriteTransport, Queues, Queues) {
        let addr = "127.0.0.1:41000".parse::<SocketAddr>().unwrap();
        let (ctrl, down) = WsWriteTransport::channel(200_001, capacity);
        let (target, up) = WsWriteTransport::channel(200_002, capacity);
        let echo = Bytes::from_static(b"echo");
        let mut registry = Registry::default();
        registry.echoes.insert(echo.clone(), addr);
        registry.active.insert(
            addr,
            Attempt {
                source: addr.ip(),
                peer: "target".to_owned(),
                generation: 77,
                controller: ctrl.clone(),
                target,
                key: "first".to_owned(),
                offer_hash: [0; 32],
                echo,
                deadline: Instant::now() + LIFETIME,
                live: Arc::new(AtomicBool::new(true)),
                answered: false,
                seen: Default::default(),
            },
        );
        (registry, addr, ctrl, down, up)
    }

    fn reverse(value: &str) -> IceCandidate {
        IceCandidate {
            socket_addr: Bytes::from_static(b"echo"),
            session_key: "first".to_owned(),
            candidate: value.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn webrtc_ice_is_disposable_and_control_capacity_is_independent() {
        let (mut registry, addr, ctrl, _down, _up) = setup(1);
        let (sender, _rx) = WsWriteTransport::channel(200_003, 1);
        assert!(!registry.forward(addr, &sender, reverse(&"x".repeat(MAX_CANDIDATE + 1))));
        assert!(registry.forward(addr, &sender, reverse(&"x".repeat(MAX_CANDIDATE))));
        assert!(registry.forward(addr, &sender, reverse(&"x".repeat(MAX_CANDIDATE))));
        assert!(registry.forward(addr, &sender, reverse("queue full")));
        assert_eq!(registry.forwarded, [0, 1]);
        assert_eq!(registry.dropped, 1);
        assert!(ctrl.send_binary(vec![1]).is_ok());
        assert!(!ctrl.is_closed());

        let mut outbound = IceCandidate {
            id: "target".to_owned(),
            session_key: "first".to_owned(),
            candidate: "a".to_owned(),
            ..Default::default()
        };
        assert!(!registry.forward(addr, &ctrl, outbound.clone()));
        registry.active.get_mut(&addr).unwrap().answered = true;
        assert!(!registry.forward(addr, &sender, outbound.clone()));
        assert!(registry.forward(addr, &ctrl, outbound.clone()));
        outbound.session_key = "other".to_owned();
        assert!(!registry.forward(addr, &ctrl, outbound));
        let attempt = registry.active.get_mut(&addr).unwrap();
        for n in 1..MAX_PER_DIRECTION {
            attempt.seen[1].insert(Sha256::digest(n.to_be_bytes()).into());
        }
        assert!(registry.forward(addr, &sender, reverse("quota full")));
        assert_eq!(registry.active[&addr].seen[1].len(), MAX_PER_DIRECTION);
        assert_eq!(registry.forwarded, [1, 1]);
        assert_eq!(registry.dropped, 2);
    }

    #[test]
    fn webrtc_expiry_and_policy_allow_one_unextended_pending_reply() {
        for policy in [true, false] {
            let (mut registry, addr, ctrl, _down, _up) = setup(1);
            let attempt = &registry.active[&addr];
            let queued = Delivery {
                live: attempt.live.clone(),
                deadline: attempt.deadline,
                bytes: vec![1],
            };
            let deadline = attempt.deadline;
            if policy {
                registry.cancel_all(true);
            } else {
                registry.sweep(deadline);
                assert_eq!(registry.expired, 1);
            }
            assert!(registry.active.is_empty() && registry.echoes.is_empty());
            assert!(queued.into_bytes().is_none());
            assert!(!registry.forward(addr, &ctrl, reverse("stale")));
            let mut rr = RelayResponse {
                socket_addr: Bytes::from_static(b"echo"),
                webrtc_sdp_answer: "stale".to_owned(),
                ..Default::default()
            };
            rr.set_id("target".to_owned());
            assert!(matches!(
                registry.old_reply(addr, &mut rr),
                Reply::Bound(200_001)
            ));
            assert!(rr.webrtc_sdp_answer.is_empty());
            assert!(matches!(registry.old_reply(addr, &mut rr), Reply::Ignore));
            registry.sweep(deadline + LIFETIME);
            assert!(registry.retired.is_empty());
        }
    }

    #[test]
    fn webrtc_envelope_requires_one_application_fingerprint_and_all_policy() {
        let key = format!("sha-256 {}11", "22:".repeat(31));
        let encode = |description: &str, policy: &str| {
            format!(
                "webrtc://{}",
                base64::encode(
                    serde_json::json!({"type":"offer","sdp":description,"ice_policy":policy})
                        .to_string()
                )
            )
        };
        let body = format!(
            "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:{key}\r\n"
        );
        assert_eq!(fingerprint(&encode(&body, "all"), "offer"), Some(key));
        assert!(fingerprint(&encode(&body, "all"), "answer").is_none());
        assert!(fingerprint(&encode(&body, "relay"), "offer").is_none());
        assert!(fingerprint(
            &encode(&body.replace("application", "video"), "all"),
            "offer"
        )
        .is_none());
        assert!(fingerprint(&encode(&body.replace("22:", "22"), "all"), "offer").is_none());
        assert!(fingerprint(
            &encode(&(body.clone() + &body.replace("11", "33")), "all"),
            "offer"
        )
        .is_none());
        assert!(fingerprint("webrtc://@@@@", "offer").is_none());
    }
}
