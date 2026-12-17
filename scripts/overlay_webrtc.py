"""Map the official 1.5.5 WebRTC messages onto HBBS's existing relay path."""

from pathlib import Path

if __package__:
    from .apply_overlay import add_proto_field, add_proto_oneof_arm, replace_once
else:
    from apply_overlay import add_proto_field, add_proto_oneof_arm, replace_once


ICE = """message IceCandidate {
  string id = 1;
  bytes socket_addr = 2;
  string session_key = 3;
  string candidate = 4;
}

"""


def protocol(proto: Path) -> None:
    for name, field, tag in (
        ("PunchHoleRequest", "webrtc_sdp_offer", 12),
        ("PunchHole", "webrtc_sdp_offer", 10),
        ("RelayResponse", "webrtc_sdp_answer", 12),
        ("PunchHoleSent", "webrtc_sdp_answer", 8),
        ("PunchHoleResponse", "webrtc_sdp_answer", 12),
    ):
        add_proto_field(proto, name, f"string {field} = {tag};", tag)
    content = proto.read_text(encoding="utf-8")
    if ICE not in content:
        if "message IceCandidate" in content:
            raise RuntimeError("incompatible IceCandidate descriptor")
        replace_once(proto, "message RendezvousMessage {", ICE + "message RendezvousMessage {")
    add_proto_oneof_arm(
        proto, "RendezvousMessage", "union", "IceCandidate ice_candidate = 29;", 29
    )


def apply(root: Path) -> None:
    protocol(root / "libs/hbb_common/protos/rendezvous.proto")
    server = root / "src/rendezvous_server.rs"
    if "use crate::websocket_signal::webrtc;" in server.read_text(encoding="utf-8"):
        return

    replace_once(
        server,
        "use crate::common::*;",
        "use crate::common::*;\nuse crate::websocket_signal::webrtc;",
    )
    replace_once(
        server,
        '        if test_addr.to_lowercase() != "no" {',
        '''        webrtc::start(ALWAYS_USE_RELAY.load(Ordering::SeqCst));
        if test_addr.to_lowercase() != "no" {''',
    )
    replace_once(
        server,
        """                        ALWAYS_USE_RELAY.store(false, Ordering::SeqCst);
                    }
                    self.tx.send(Data::RelayServers0(rs.to_owned())).ok();""",
        """                        ALWAYS_USE_RELAY.store(false, Ordering::SeqCst);
                    }
                    webrtc::configure(ALWAYS_USE_RELAY.load(Ordering::SeqCst));
                    self.tx.send(Data::RelayServers0(rs.to_owned())).ok();""",
    )

    # Keep the client's TCP address as the return route. Only authorization and
    # selection consume the effective address provided by the TLS terminator.
    replace_once(
        server,
        """        let effective_addr = effective_slot
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .unwrap_or(route_addr);""",
        """        let Some(upgrade) = effective_slot.lock().ok().and_then(|slot| *slot) else {
            return Ok(());
        };
        let effective_addr = upgrade.effective_addr;""",
    )
    replace_once(
        server,
        """        let (writer, receiver) =
            websocket_signal::transport(connection_id, config.outbound_queue_capacity);""",
        """        let (mut writer, receiver) =
            websocket_signal::transport(connection_id, config.outbound_queue_capacity);
        writer.browser = upgrade.browser;
        writer.trusted_wss = upgrade.trusted_wss;
        writer.max_frame_bytes = config.max_frame_bytes;""",
    )

    # Keep one target snapshot from relay selection through offer dispatch.
    replace_once(
        server,
        """        ws: bool,
    ) -> ResultType<(RendezvousMessage, Option<SocketAddr>)> {
        let mut ph = ph;""",
        """        ws: bool,
        target_websocket: Option<websocket_signal::SessionRoute>,
    ) -> ResultType<(RendezvousMessage, Option<SocketAddr>)> {
        let mut ph = ph;""",
    )
    replace_once(server, "        let target_websocket = websocket_signal::route(&id).await;\n", "")
    replace_once(
        server,
        """        let target_id = ph.id.clone();
        let websocket_target = websocket_signal::route(&target_id).await.is_some();
        let (msg, to_addr) = self
            .handle_punch_hole_request(route_addr, effective_addr, ph, key, ws)
            .await?;
        if let Some(addr) = to_addr {
            if websocket_target {
                if !websocket_signal::send_to_peer(&target_id, &msg).await {""",
        """        let mut ph = ph;
        let target_id = ph.id.clone();
        let websocket_target = websocket_signal::route(&target_id).await;
        let desktop_ws = ws && ph.conn_type.value() == 0;
        let offer = std::mem::take(&mut ph.webrtc_sdp_offer);
        let (msg, to_addr) = self
            .handle_punch_hole_request(route_addr, effective_addr, ph, key, ws, websocket_target)
            .await?;
        if let Some(addr) = to_addr {
            if let Some(route) = websocket_target {
                if !webrtc::dispatch(
                    route_addr, effective_addr.ip(), &target_id, route, msg, offer, desktop_ws,
                ).await {""",
    )
    replace_once(
        server,
        """                    let peer_id = rf.id.clone();
                    let websocket_route = websocket_signal::route(&peer_id).await;""",
        """                    if ws {
                        webrtc::cancel(route_addr);
                    }
                    let peer_id = rf.id.clone();
                    let websocket_route = websocket_signal::route(&peer_id).await;""",
    )
    replace_once(
        server,
        """                Some(rendezvous_message::Union::RelayResponse(mut rr)) => {""",
        """                Some(rendezvous_message::Union::IceCandidate(ice)) => {
                    if let Some(Sink::Ws(writer)) = sink.as_ref() {
                        return webrtc::candidate(route_addr, writer, ice);
                    }
                    return false;
                }
                Some(rendezvous_message::Union::RelayResponse(mut rr)) => {""",
    )
    replace_once(
        server,
        """                    let addr_b = AddrMangle::decode(&rr.socket_addr);
                    rr.socket_addr = Default::default();""",
        """                    let addr_b = AddrMangle::decode(&rr.socket_addr);
                    let sender = match sink.as_ref() {
                        Some(Sink::Ws(writer)) => Some(writer),
                        _ => None,
                    };
                    let reply = webrtc::claim(addr_b, sender, &mut rr);
                    if matches!(reply, webrtc::Reply::Ignore) {
                        return false;
                    }
                    rr.socket_addr = Default::default();""",
    )
    replace_once(
        server,
        """                    msg_out.set_relay_response(rr);
                    allow_err!(self.send_to_tcp_sync(msg_out, addr_b).await);""",
        """                    msg_out.set_relay_response(rr);
                    if let webrtc::Reply::Bound(id) = reply {
                        // Signing awaited a database lookup. Never consume a new
                        // connection's one-shot reply after an address was reused.
                        let addr = try_into_v4(addr_b);
                        let mut pending = self.tcp_punch.lock().await;
                        if let Some(Sink::Ws(writer)) = pending.get(&addr) {
                            if writer.connection_id == id {
                                webrtc::finalize(addr, &mut msg_out, writer);
                                let mut sink = pending.remove(&addr);
                                drop(pending);
                                Self::send_to_sink(&mut sink, msg_out).await;
                            }
                        }
                    } else {
                        allow_err!(self.send_to_tcp_sync(msg_out, addr_b).await);
                    }""",
    )
