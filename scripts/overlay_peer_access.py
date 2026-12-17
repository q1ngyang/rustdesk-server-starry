"""Enforce the persistent HBBS access decision at the existing signal boundaries."""
from pathlib import Path


def apply(upstream: Path) -> None:
    path = upstream / "src/rendezvous_server.rs"
    source = path.read_text(encoding="utf-8")

    def before(anchor: str, guard: str) -> None:
        nonlocal source
        if guard + anchor in source:
            return
        if source.count(anchor) != 1:
            raise RuntimeError(f"peer access guard anchor changed: {anchor!r}")
        source = source.replace(anchor, guard + anchor)

    before("                    if !rp.id.is_empty() {", """
                    let _reading = self.pm.db.access_change.clone().read_owned().await;
                    if self.pm.db.awaiting(&rp.id) {
                        let mut response = RendezvousMessage::new();
                        response.set_register_peer_response(RegisterPeerResponse {
                            request_pk: true,
                            ..Default::default()
                        });
                        socket.send(&response, addr).await?;
                        return Ok(());
                    }
                    if self.pm.db.blocked(&rp.id) {
                        return Ok(());
                    }
""")
    before("        let fast_identity_verified = self.is_verified_fast_registration(&rk).await;", """
        if self.pm.db.blocked(&rk.id) {
            return Some(RegisterPkOutcome {
                result: register_pk_response::Result::SERVER_ERROR,
                id: rk.id,
                activation: None,
            });
        }
""")
    before("                    let decision = connection_auth::authorize_connection_attempt(\n                        &ph.token,", """
                    if self.unavailable(&ph.id) {
                        let mut denied = RendezvousMessage::new();
                        denied.set_punch_hole_response(PunchHoleResponse {
                            failure: punch_hole_response::Failure::OFFLINE.into(),
                            ..Default::default()
                        });
                        Self::send_to_sink(sink, denied).await;
                        return false;
                    }
""")
    before("                    let decision = connection_auth::authorize_connection_attempt(\n                        &rf.token,", """
                    if self.unavailable(&rf.id) {
                        let mut denied = RendezvousMessage::new();
                        denied.set_relay_response(RelayResponse {
                            refuse_reason: "Peer unavailable".to_owned(),
                            ..Default::default()
                        });
                        Self::send_to_sink(sink, denied).await;
                        return false;
                    }
""")
    before("                    let relay_quality_decision =\n                        relay_quality::decision_for_response(", """
                    if self.unavailable(rr.id()) {
                        return false;
                    }
""")
    before("        // punch hole sent from B, tell A that B is ready to be connected", """
        if self.unavailable(&phs.id) {
            return Ok(());
        }
""")
    before("        // relay local addrs of B to A", """
        if self.unavailable(&la.id) {
            return Ok(());
        }
""")
    before("        let req=crate::fleet::transport(websocket_signal::is_websocket_route(dispatch.controller_route)", """
        if self.unavailable(&dispatch.target_id) {
            return;
        }
""")
    before("            if let Some(peer) = self.pm.get_in_memory(peer_id).await {\n                let elapsed", """
            if self.unavailable(peer_id) {
                continue;
            }
""")
    before("            match parsed.union {\n                Some(rendezvous_message::Union::RegisterPeer(_))", """
            if let Some(rendezvous_message::Union::RegisterPeer(rp)) = &parsed.union {
                if self.pm.db.blocked(&rp.id) {
                    return None;
                }
            }
""")
    before("                    self.touch_registered_peer(&token.peer_id).await;\n                    return self", """
                    if self.pm.db.registered_again(&token.peer_id, &uuid).await.is_err() {
                        return Some(token);
                    }
                    drop(reading);
                    if self.unavailable(&token.peer_id) || !peer_admission::current(&token).await {
                        return Some(token);
                    }
""")
    before("                            token.touch();\n                            profile_activation::touch_route(", """
                            // A bound signalling connection has a bound source ID.
                            // Anonymous dial sockets only carry a target ID. Never guess by IP.
                            if self.unavailable(&token.peer_id) || !peer_admission::current(&token).await {
                                break;
                            }
""")
    before("                    profile_activation::touch_route(\n                        &token.peer_id,", """
                    if self.unavailable(&token.peer_id) || !peer_admission::current(&token).await {
                        break;
                    }
""")
    before("use crate::common::*;", '#[path = "peer_admission.rs"]\nmod peer_admission;\n')
    before("    offered_relays: Arc<", "    source_policy: Arc<peer_admission::Policy>,\n")
    before("            offered_relays: Default::default(),",
           "            source_policy: Arc::new(peer_admission::Policy::load()?),\n")
    before("                    if let Some(mut outcome) =\n                        self.process_register_pk(rk, addr,", """
                    let _reading = self.pm.db.access_change.clone().read_owned().await;
                    let uuid = rk.uuid.clone();
""")
    before("                        if route_generation != 0 {\n                            profile_activation::record_ready_ack();", """
                        if outcome.result == register_pk_response::Result::OK {
                            self.pm.db.registered_again(&outcome.id, &uuid).await?;
                        }
""")
    before("                    let Some(mut outcome) =\n                        self.process_register_pk(rk, effective_addr,", """
                    let reading = self.pm.db.access_change.clone().read_owned().await;
                    let uuid = rk.uuid.clone();
""")
    before("    ) -> bool {\n        let addr = route_addr;\n        if let Ok(msg_in)",
           "        channel: &mut peer_admission::Channel<'_>,\n")
    before("            match msg_in.union {\n                Some(rendezvous_message::Union::PunchHoleRequest(ph))", """
            let msg_in = match channel.admit(self, sink, msg_in).await {
                Ok(Some(request)) => request,
                Ok(None) => return true,
                Err(()) => return false,
            };
""")
    for name in ("ph", "rf"):
        end = source.index("                    // There may be several attempts", source.index(
            f"                    if self.unavailable(&{name}.id)"))
        guard = f"""                    if self.unavailable(&{name}.id) || !channel.allowed(self).await {{
                        return false;
                    }}
"""
        if source[end-len(guard):end] != guard:
            source = source[:end] + guard + source[end:]
    before("            let mut keep_reading = true;",
           "            let mut channel = peer_admission::Channel::default();\n")
    before("                    let mut keep_reading = self.handle_tcp(",
           "                    let mut channel = peer_admission::Channel::default();\n")
    before("        let mut heartbeat = interval(Duration::from_millis(config.keepalive_interval_ms));",
           "        let mut channel = peer_admission::Channel::registered(&token);\n")
    source = source.replace("key, ws, signal_transport).await;",
                            "key, ws, signal_transport, &mut channel).await;")
    marker = "connection_auth::SignalTransport::WebSocket,\n"
    if source.count(marker) != 3:
        raise RuntimeError("WebSocket signalling call sites changed")
    for indent in (24, 32, 40):
        prefix = "\n" + " " * indent
        anchor = prefix + marker + " " * (indent-4) + ")"
        source = source.replace(anchor, prefix + marker + " " * indent + "&mut channel,\n"
                                + " " * (indent-4) + ")")
    if source.count("&mut channel") != 5:
        raise RuntimeError("expected five admission call sites")
    path.write_text(source, encoding="utf-8")
