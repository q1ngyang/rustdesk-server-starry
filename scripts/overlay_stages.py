"""Observations on the existing queues, private control and HBBR pair loop."""
from pathlib import Path
from textwrap import indent
from apply_overlay import replace_once


def apply(root: Path) -> None:
    lib = root / 'src/lib.rs'
    if "pub mod stages;" not in lib.read_text():
        replace_once(lib, "mod relay_observer;", "mod relay_observer;\npub mod stages;")
    server = root / 'src/rendezvous_server.rs'
    if 'use crate::stages;' not in server.read_text():
        signal(server)
    relay = root / 'src/relay_server.rs'
    if 'hbbs::stages::relay_end' not in relay.read_text():
        forwarding(relay)
    if "async fn queue_delivery_ping" not in relay.read_text():
        delivery_progress(relay)
    if "let mut read_idle = Duration::ZERO;" not in relay.read_text():
        receive_budget(relay)
    if "mod relay_io;" not in relay.read_text():
        duplex(relay)


def receive_budget(relay):
    # Relay forwarding, bandwidth limits and probe writes share the select
    # loop. Neither socket can be polled during these awaits. Counting that
    # time as idle lets an overdue tick discard already buffered input.
    replace_once(relay, """    let mut last_recv_time = std::time::Instant::now();
    loop {
        tokio::select! {""", """    // Only charge time spent waiting for inbound traffic. Sending
    // bytes or a probe is not evidence of progress at the remote end.
    let mut read_idle = Duration::ZERO;
    loop {
        let wait_started = std::time::Instant::now();
        tokio::select! {""")
    for source, leg in [("peer", "waiting"), ("stream", "incoming")]:
        arm = f"""            res = {source}.recv(Some(&mut {leg})) => {{
                if let Some(Ok(bytes)) = res {{
                    """
        replace_once(relay, arm + "last_recv_time = std::time::Instant::now();",
                     arm + "read_idle = Duration::ZERO;")
    replace_once(relay, "                if last_recv_time.elapsed().as_secs() > 30 {",
                 """                read_idle += wait_started.elapsed();
                if read_idle.as_secs() > 30 {""")


def delivery_progress(relay):
    # The next binary send flushes both frames. The automatic Pong is
    # consumed by the existing WS read loop. The distinct empty payload
    # cannot answer the 16-byte Fleet RTT challenge.
    replace_once(relay, "    fn is_ws(&self) -> bool;",
                 """    async fn queue_delivery_ping(&mut self) -> ResultType<()> { Ok(()) }
    fn is_ws(&self) -> bool;""")
    replace_once(relay, "    async fn measure_ping(&mut self, nonce:[u8;16]){",
                 """    async fn queue_delivery_ping(&mut self) -> ResultType<()> {
        self.feed(tungstenite::Message::Ping(Default::default())).await?;
        Ok(())
    }
    async fn measure_ping(&mut self, nonce:[u8;16]){""")
    for out, leg in [("stream", "incoming"), ("peer", "waiting")]:
        anchor = f"                        if let Err(e) = {out}.send_raw(bytes.into()).await {{"
        replace_once(relay, anchor, f"""                        if {leg}.delivery_probe(len) {{
                            if let Err(e) = {out}.queue_delivery_ping().await {{
                                ended("{leg}","write_error");
                                return Err(e.into());
                            }}
                        }}
""" + anchor)


def signal(server):
    def before(anchor, code):
        replace_once(server, anchor, code + anchor)

    before('use crate::websocket_signal::webrtc;', 'use crate::stages;\n')
    before('                reply.set_test_nat_response(TestNatResponse {',
           '                stages::record(None, "udp_probe", false, None);\n')
    before('                if old.socket_addr != socket_addr {', '''
                stages::record(None, if old.socket_addr == socket_addr {"native_heartbeat"} else {"native_remap"}, false, None);
''')
    before('        let target_id = ph.id.clone();', '''
        stages::record(Some(route_addr), if ws {"ws_request"} else {"tcp_request"}, true, None);
''')
    before('            if elapsed >= REG_TIMEOUT {', '''
            stages::record(Some(route_addr), if target_ws {"ws_target"} else {"native_target"},
                false, (!target_ws).then_some((revision,native_elapsed)));
''')
    before('            let force_websocket_relay =', '''
            stages::record(Some(route_addr), if relay_server.is_empty() {"relay_missing"} else {"relay_eligible"}, false, None);
''')
    before('                msg_out.set_punch_hole(punch);', '''
                let kind = if punch.force_relay || punch.nat_type.enum_value()==Ok(NatType::SYMMETRIC) {
                    "relay_required"
                } else if punch.udp_port > 0 { "udp_offer" } else { "tcp_offer" };
                stages::record(Some(route_addr),kind,false,None);
''')
    before('                self.tx.send(Data::Msg(msg.into(), addr))?;', '''
                stages::record(Some(route_addr),"native_queued",false,None);
''')
    replace_once(server,'Data::Msg(msg, addr) => { allow_err!(socket.send(msg.as_ref(), addr).await); }',
        '''Data::Msg(msg, addr) => {
                            let outcome = socket.send(msg.as_ref(), addr).await;
                            if let Some(rendezvous_message::Union::PunchHole(p)) = &msg.union {
                                stages::record(Some(AddrMangle::decode(&p.socket_addr)),
                                    if outcome.is_ok() {"native_sent"} else {"native_send_failed"}, false, None);
                            }
                            allow_err!(outcome);
                        }''')
    replace_once(server,'        let addr_a = AddrMangle::decode(&phs.socket_addr);',
        '''        let addr_a = AddrMangle::decode(&phs.socket_addr);
        stages::record(Some(addr_a),"tcp_answer",false,None);''')
    before('                    msg_out.set_relay_response(rr);',
           '                    stages::record(Some(addr_b),"relay_answer",false,None);\n')
    before('                    rf.socket_addr = AddrMangle::encode(route_addr).into();',
           '                    stages::record(Some(route_addr),"relay_request",true,None);\n')
    before('                    "source_proof": self.source_policy.enabled(),',
           '                    "readiness": 1, "static_meter": 1,\n')
    before('                        "ready": relay.is_consistent() && auth_ready,', '''
                        "readiness": relay.readiness(auth_ready),
                        "stages": stages::snapshot(),
''')


def forwarding(relay):
    replace_once(relay, '    let mut pair=fleet_node::paths::Pair::new();',
                 '''    let opened = std::time::Instant::now();
    let ended = |side, cause| hbbs::stages::relay_end(side,cause,opened.elapsed());
    let mut pair=fleet_node::paths::Pair::new();''')
    for out, side, branch in [('stream','waiting','waiting'),('peer','incoming','incoming')]:
        anchor = f'                        {out}.send_raw(bytes.into()).await?;'
        other = 'incoming' if side == 'waiting' else 'waiting'
        replace_once(relay, anchor, f'''                        if let Err(e) = {out}.send_raw(bytes.into()).await {{
                            ended("{other}","write_error");
                            return Err(e.into());
                        }}''')
        replace_once(relay, f'''                        {branch}.traffic(len);
                        fleet_node::forwarded(len);
                    }}
                }} else {{
                    break;''', f'''                        {branch}.traffic(len);
                        fleet_node::forwarded(len);
                    }}
                }} else {{
                    ended("{side}", if res.is_none() {{"eof"}} else {{"read_error"}});
                    break;''')
    replace_once(relay, '                    bail!("Timeout");',
                 '                    ended("timer","idle");\n                    bail!("Timeout");')
    replace_once(relay, '                log::info!("{} blocked", ip);',
                 '                ended("policy","blocked");\n                log::info!("peer blocked");')


def static_meter(root: Path) -> None:
    relay = root / 'src/relay_server.rs'
    if 'x-starry-static-meter' in relay.read_text():
        return
    replace_once(relay,'fn telemetry_payload() -> String {','fn telemetry_payload(meter: bool) -> String {')
    replace_once(relay,'    let payload = serde_json::json!({\n        "telemetry_schema":',
                 '    let mut payload = serde_json::json!({\n        "telemetry_schema":')
    replace_once(relay,'''    base64::encode_config(
        serde_json::to_vec(&payload).unwrap_or_default(),''','''    if meter {
        if let Some((rx, tx)) = fleet_node::static_totals() {
            payload["static_meter"] = serde_json::json!({"rx_bytes": rx, "tx_bytes": tx});
        }
    }
    base64::encode_config(
        serde_json::to_vec(&payload).unwrap_or_default(),''')
    replace_once(relay,'    request_nonce: &str,\n) -> bool {','    request_nonce: &str,\n    meter: bool,\n) -> bool {')
    replace_once(relay,'    let payload = telemetry_payload();','    let payload = telemetry_payload(meter);')
    replace_once(relay,'if !add_authenticated_telemetry_headers(&mut response, &request_nonce) {',
                 '''let mut offer = req.headers().get_all("x-starry-static-meter").iter();
                let meter = offer.next().is_some_and(|v|v=="1") && offer.next().is_none();
                if !add_authenticated_telemetry_headers(&mut response, &request_nonce, meter) {''')


def duplex(relay):
    """Permit one queued write per WS leg without serializing reverse traffic."""
    replace_once(relay, "async fn relay(\n", """#[path = "relay_io.rs"]
mod relay_io;

async fn relay(
""")
    replace_once(relay, "    fn is_ws(&self) -> bool;", """    fn websocket(&mut self) -> Option<&mut relay_io::Ws> { None }
    fn is_ws(&self) -> bool;""")
    impl = "impl StreamTrait for tokio_tungstenite::WebSocketStream<TcpStream> {"
    replace_once(relay, impl, impl + """
    fn websocket(&mut self) -> Option<&mut relay_io::Ws> { Some(self) }""")
    start = "    let mut read_idle = Duration::ZERO;"
    replace_once(relay, start, start + """
    let duplex = stream.is_ws() && peer.is_ws();
    let mut to_stream = None;
    let mut to_peer = None;""")
    clock = "        let wait_started = std::time::Instant::now();"
    replace_once(relay, clock, clock + """
        let read_stream = to_peer.is_none();
        let read_peer = to_stream.is_none();""")
    for source, sender, dest, receiver in [
        ("peer", "waiting", "stream", "incoming"),
        ("stream", "incoming", "peer", "waiting"),
    ]:
        # Keep the pinned bandwidth, policy and accounting logic for both legs.
        arm = f"            res = {source}.recv(Some(&mut {sender})) => {{\n"
        original = relay.read_text().split(arm, 1)[1].split("\n            },", 1)[0]
        anchor = f"                        if {receiver}.delivery_probe(len) {{"
        count = "                        fleet_node::forwarded(len);"
        write = original[original.index(anchor):original.index(count) + len(count)]
        body = original.replace(write, f"""                        if duplex {{
                            to_{dest} = Some(relay_io::Delivery::new(bytes.into(), {receiver}.delivery_probe(len)));
                        }} else {{
{indent(write, "    ")}
                        }}""")
        sock = "peer.as_mut()" if source == "peer" else "stream"
        replace_once(relay, arm + original, f"""            event = relay_io::event({sock}, &mut {sender}, &mut to_{source}, read_{source}) => {{
                match event {{
                    Ok(relay_io::Event::Input(res)) => {{
{indent(body, "        ")}
                    }}
                    Ok(relay_io::Event::Flushed) => {{
                        let len = to_{source}.take().expect("completed WebSocket frame").len;
                        {receiver}.traffic(len);
                        fleet_node::forwarded(len);
                    }}
                    Err(error) => {{
                        ended("{sender}", "write_error");
                        return Err(error.into());
                    }}
                }}""")
    replace_once(relay, "                read_idle += wait_started.elapsed();",
                 "                if read_stream && read_peer { read_idle += wait_started.elapsed(); }")
    measure = """        let [left,right]=pair.measure(uuid,&mut incoming,&mut waiting);
        if let Some(n)=left {stream.measure_ping(n).await;}
        if let Some(n)=right {peer.measure_ping(n).await;}"""
    replace_once(relay, measure, """        if to_stream.is_none() && to_peer.is_none() {
""" + indent(measure, "    ") + """
        }""")
