//! Fresh, transport-bound proofs of possession on the actual Relay listeners.
//! Do not trust registration, a TCP connect, or a generic HTTP 101.
use super::*;
use hbb_common::{
    futures_util::{stream, SinkExt, StreamExt},
    tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    },
};
use tungstenite::{protocol::WebSocketConfig, Message};

#[derive(Clone, Copy)]
pub(super) struct PathState {
    pub(super) admission: bool,
    pub(super) latency: u64,
    pub(super) error: Option<&'static str>,
}

impl PathState {
    pub(super) fn check(self, feature: &str) -> Value {
        json!({"feature":feature,"ok":self.error.is_none(),"reason":self.error.unwrap_or("")})
    }
}

fn verify(mut input: Vec<u8>, reply: &[u8], key: &sign::PublicKey) -> Result<bool, &'static str> {
    if reply.len() != 65 || reply[64] > 1 {
        return Err("PROOF_INVALID");
    }
    let sig = sign::Signature::from_bytes(&reply[..64]).map_err(|_| "PROOF_INVALID")?;
    input.push(reply[64]);
    if !sign::verify_detached(&sig, &input, key) {
        return Err("PROOF_KEY_MISMATCH");
    }
    Ok(reply[64] == 1)
}

async fn exchange(id: &str, m: &Member, ws: bool) -> Result<bool, &'static str> {
    let key = m.key().ok_or("PROOF_INVALID")?;
    let nonce = base64::encode(sodiumoxide::randombytes::randombytes(32));
    let path = if ws { "wss" } else { "native" };
    let input = format!(
        "starry-fleet/v1/challenge\n{id}\n{}\n{}\n{path}\n{nonce}",
        m.id, m.generation
    )
    .into_bytes();
    if ws {
        let config = WebSocketConfig::default()
            .max_message_size(Some(512))
            .max_frame_size(Some(512));
        let (mut socket, _) =
            tokio_tungstenite::connect_async_with_config(m.wss_url.as_str(), Some(config), true)
                .await
                .map_err(|_| "WSS_CONNECT_FAILED")?;
        socket
            .send(Message::Binary(input.clone().into()))
            .await
            .map_err(|_| "WSS_SEND_FAILED")?;
        while let Some(Ok(frame)) = socket.next().await {
            match frame {
                Message::Binary(b) => return verify(input, &b, &key),
                Message::Ping(_) | Message::Pong(_) => continue,
                _ => break,
            }
        }
        Err("WSS_PROOF_MISSING")
    } else {
        // Both lengths are in [64, 16383]. RustDesk's BytesCodec uses
        // a two-byte little-endian header here. Never allocate from a peer length.
        let mut socket = TcpStream::connect(&m.address)
            .await
            .map_err(|_| "NATIVE_CONNECT_FAILED")?;
        let mut frame = (((input.len() as u16) << 2) | 1).to_le_bytes().to_vec();
        frame.extend_from_slice(&input);
        socket
            .write_all(&frame)
            .await
            .map_err(|_| "NATIVE_SEND_FAILED")?;
        let mut reply = [0u8; 67];
        socket
            .read_exact(&mut reply)
            .await
            .map_err(|_| "NATIVE_PROOF_MISSING")?;
        if reply[..2] != ((65u16 << 2) | 1).to_le_bytes() {
            return Err("PROOF_INVALID");
        }
        verify(input, &reply[2..], &key)
    }
}
async fn probe(id: &str, m: &Member, ws: bool) -> PathState {
    let start = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(3), exchange(id, m, ws))
        .await
        .unwrap_or(Err("PROOF_TIMEOUT"));
    PathState {
        admission: result.unwrap_or(false),
        latency: start.elapsed().as_millis() as u64,
        error: result.err(),
    }
}
pub(super) async fn run(c: &'static Center) {
    loop {
        tokio::select! {
            _=c.wake.notified()=>{},
            _=tokio::time::sleep(Duration::from_secs(10))=>{},
        }
        let Some(s) = c.live.read().ok().and_then(|l| l.current().cloned()) else {
            continue;
        };
        let id = s.center_id.as_str();
        stream::iter(s.members)
            .for_each_concurrent(32, |m| async move {
                let (native, wss) = tokio::join!(probe(id, &m, false), async {
                    if m.wss_url.is_empty() {
                        None
                    } else {
                        Some(probe(id, &m, true).await)
                    }
                });
                if native.admission && c.live.read().is_ok_and(|l| l.data.v2.is_some()) {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(2),
                        super::v2::observations::collect(c, id, &m),
                    )
                    .await;
                }
                if let Ok(mut live) = c.live.write() {
                    if live
                        .current()
                        .and_then(|s| s.member(&m.id))
                        .is_some_and(|active| m.same_identity(active))
                    {
                        live.health.insert(
                            m.id,
                            Observation {
                                at: Instant::now(),
                                wall: now(),
                                native,
                                wss,
                            },
                        );
                        live.serial = live.serial.wrapping_add(1);
                    }
                }
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_proof_binds_nonce_path_and_admission() {
        let (pk, sk) = sign::gen_keypair();
        let mut proof = sign::sign_detached(b"native\nnonce\x01", &sk)
            .to_bytes()
            .to_vec();
        proof.push(1);
        assert_eq!(verify(b"native\nnonce".to_vec(), &proof, &pk), Ok(true));
        assert!(verify(b"wss\nnonce".to_vec(), &proof, &pk).is_err());
        assert!(verify(b"native\nold".to_vec(), &proof, &pk).is_err());
        proof[64] = 0;
        assert!(verify(b"native\nnonce".to_vec(), &proof, &pk).is_err());
    }
}
