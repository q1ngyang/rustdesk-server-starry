//! Source evidence belongs to one live signalling socket. Never infer it from an
//! address, account, relay UUID, machine fingerprint, or a target in a request.
use super::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

const TTL: Duration = Duration::from_secs(15);
const DOMAIN: &[u8] = b"starry-source-v1\0";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    mode: Mode,
    devices: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Strict,
    Compat,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    id: String,
    uuid: String,
    public_key: String,
}

#[derive(Default)]
pub(super) struct Policy {
    strict: bool,
    devices: HashMap<String, (Vec<u8>, sign::PublicKey)>,
}

fn identity(id: &str, uuid: &str) -> Option<Vec<u8>> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) || uuid.len() > 256 {
        return None;
    }
    let decoded = base64::decode(uuid).ok()?;
    (!decoded.is_empty() && base64::encode(&decoded) == uuid).then_some(decoded)
}

pub(super) fn state_key(params: &Value) -> Option<(&str, Vec<u8>)> {
    if params.as_object()?.len() != 2 {
        return None;
    }
    let id = params["id"].as_str()?;
    Some((id, identity(id, params["uuid"].as_str()?)?))
}

impl Policy {
    pub(super) fn load() -> ResultType<Self> {
        match std::env::var_os("STARRY_SOURCE_POLICY_FILE") {
            None => Ok(Self::default()),
            Some(path) => Self::parse(&std::fs::read(path)?),
        }
    }

    fn parse(bytes: &[u8]) -> ResultType<Self> {
        let config: Config = serde_json::from_slice(bytes)?;
        let mut policy = Self {
            strict: matches!(config.mode, Mode::Strict),
            ..Default::default()
        };
        let mut keys = HashSet::new();
        for device in config.devices {
            let Some(uuid) = identity(&device.id, &device.uuid) else {
                bail!("invalid source registration");
            };
            let key = base64::decode(&device.public_key)?;
            let Some(pk) = sign::PublicKey::from_slice(&key) else {
                bail!("invalid source key length");
            };
            if !keys.insert(key) || policy.devices.insert(device.id, (uuid, pk)).is_some() {
                bail!("ambiguous source binding");
            }
        }
        if !policy.enabled() {
            bail!("empty source policy");
        }
        Ok(policy)
    }

    pub(super) fn enabled(&self) -> bool {
        !self.devices.is_empty()
    }

    pub(super) fn strict(&self) -> bool {
        self.strict
    }
}

#[derive(Default)]
pub(super) struct Channel<'a> {
    bound: Option<&'a websocket_signal::SessionToken>,
    challenge: Option<(Instant, [u8; 32])>,
    proof_started: bool,
    verified: Option<String>,
}

pub(super) async fn current(token: &websocket_signal::SessionToken) -> bool {
    websocket_signal::route(&token.peer_id)
        .await
        .is_some_and(|route| {
            route.generation == token.generation && route.connection_id == token.connection_id
        })
}

impl<'a> Channel<'a> {
    pub(super) fn source_id(&self) -> Option<String> {
        self.verified.clone()
    }

    pub(super) fn registered(token: &'a websocket_signal::SessionToken) -> Self {
        Self {
            bound: Some(token),
            ..Default::default()
        }
    }

    pub(super) async fn allowed(&self, server: &RendezvousServer) -> bool {
        if let Some(token) = self.bound {
            if !current(token).await || server.unavailable(&token.peer_id) {
                return false;
            }
        }
        !self
            .verified
            .as_ref()
            .is_some_and(|id| server.unavailable(id))
    }

    // Ok(None) keeps the connection open for a single signed request.
    pub(super) async fn admit(
        &mut self,
        server: &RendezvousServer,
        sink: &mut Option<Sink>,
        msg: RendezvousMessage,
    ) -> Result<Option<RendezvousMessage>, ()> {
        use rendezvous_message::Union;
        if !self.allowed(server).await {
            return Err(());
        }
        let policy = &server.source_policy;
        let Some(Union::PeerSource(proof)) = &msg.union else {
            if (policy.strict() || self.proof_started)
                && matches!(
                    &msg.union,
                    Some(Union::PunchHoleRequest(_) | Union::RequestRelay(_))
                )
            {
                self.challenge = None;
                return Err(());
            }
            return Ok(Some(msg));
        };
        self.proof_started = true;
        let outstanding = self.challenge.take();
        if !policy.enabled() {
            return Err(());
        }
        if proof == &PeerSource::default() {
            if sink.is_none() {
                return Err(());
            }
            let mut nonce = [0; 32];
            sodiumoxide::randombytes::randombytes_into(&mut nonce);
            self.challenge = Some((Instant::now(), nonce));
            let mut reply = RendezvousMessage::new();
            reply.set_peer_source(PeerSource {
                challenge: nonce.to_vec().into(),
                ..Default::default()
            });
            RendezvousServer::send_to_sink(sink, reply).await;
            return Ok(None);
        }
        let (started, nonce) = outstanding.ok_or(())?;
        if started.elapsed() >= TTL
            || !proof.challenge.is_empty()
            || proof.request.is_empty()
            || proof.request.len() > 65536
            || self.bound.is_some_and(|token| token.peer_id != proof.id)
            || self.verified.as_ref().is_some_and(|id| id != &proof.id)
        {
            return Err(());
        }
        let (uuid, pk) = policy.devices.get(&proof.id).ok_or(())?;
        let signature = sign::Signature::from_bytes(&proof.signature).map_err(|_| ())?;
        let data = [DOMAIN, &nonce, &proof.request].concat();
        if !sign::verify_detached(&signature, &data, pk) {
            return Err(());
        }
        let inner = RendezvousMessage::parse_from_bytes(&proof.request).map_err(|_| ())?;
        if !matches!(
            &inner.union,
            Some(Union::PunchHoleRequest(_) | Union::RequestRelay(_))
        ) || !server
            .registered_identity(&proof.id, uuid)
            .await
            .map_err(|_| ())?
            || server.unavailable(&proof.id)
        {
            return Err(());
        }
        self.verified = Some(proof.id.clone());
        Ok(Some(inner))
    }
}

impl RendezvousServer {
    pub(super) fn unavailable(&self, id: &str) -> bool {
        self.pm.db.blocked(id) || self.pm.db.awaiting(id)
    }

    async fn registered_identity(&self, id: &str, uuid: &[u8]) -> ResultType<bool> {
        Ok(self.pm.db.get_peer(id).await?.is_some_and(|p| {
            p.id == id && p.uuid == uuid && p.status != Some(0) && !p.pk.is_empty()
        }))
    }

    pub(super) async fn admission_state(&self, id: &str, uuid: &[u8]) -> ResultType<Value> {
        let _read = self.pm.db.access_change.read().await;
        let registered = self.registered_identity(id, uuid).await?;
        let blocked = registered && self.pm.db.blocked(id);
        let (state, transport) = if !registered {
            ("unregistered", "none")
        } else if blocked {
            ("blocked", "none")
        } else if self.pm.db.awaiting(id) {
            ("awaiting_registration", "none")
        } else if let Some(route) = websocket_signal::route(id).await {
            if route.idle_millis < REG_TIMEOUT as u64 {
                ("ready", "websocket")
            } else {
                ("offline", "none")
            }
        } else if let Some(peer) = self.pm.get_in_memory(id).await {
            let peer = peer.read().await;
            if peer.socket_addr.port() != 0
                && peer.last_reg_time.elapsed().as_millis() < REG_TIMEOUT as u128
            {
                ("ready", "native")
            } else {
                ("offline", "none")
            }
        } else {
            ("offline", "none")
        };
        let strict = self.source_policy.strict();
        let pinned = registered
            && self
                .source_policy
                .devices
                .get(id)
                .is_some_and(|(v, _)| v == uuid);
        Ok(json!({
            "registered":registered,"blocked":blocked,"state":state,"transport":transport,
            "ready":state=="ready",
            "enforcement":{
                "mode":if strict {"strict"}else{"compat"},
                "registration":"deny_when_blocked","target":"deny_when_blocked",
                "bound_source":"deny_when_blocked",
                "verified_source":if pinned {"deny_when_blocked"}else{"unavailable"},
                "unidentified_source":if strict {"deny"}else{"compat"},
                "existing_sessions":"unaffected"
            }
        }))
    }
}
