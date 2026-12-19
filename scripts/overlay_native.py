"""Official desktop IPv4 punching. Run after admission and WebRTC integration."""
from pathlib import Path

from apply_overlay import add_proto_field, replace_once


def apply(root: Path) -> None:
    proto = root / 'libs/hbb_common/protos/rendezvous.proto'
    for name, field, tag in (
        ('PunchHoleRequest', 'int32 udp_port', 7),
        ('PunchHole', 'int32 udp_port', 4),
        ('PunchHoleResponse', 'bool is_udp', 9),
    ):
        add_proto_field(proto, name, f'{field} = {tag};', tag)

    peer = root / 'src/peer.rs'
    if 'endpoint_revision:' not in peer.read_text():
        replace_once(peer, '    pub(crate) route_generation: u64,',
                     '    pub(crate) endpoint_revision: u64,\n    pub(crate) route_generation: u64,')
        replace_once(peer, '            route_generation: 0,',
                     '            endpoint_revision: 0,\n            route_generation: 0,')
        replace_once(peer, '            w.socket_addr = addr;',
                     '            w.endpoint_revision = w.endpoint_revision.wrapping_add(1);\n            w.socket_addr = addr;')

    server = root / 'src/rendezvous_server.rs'
    if 'mod native_punch;' in server.read_text():
        return

    def sub(before, after):
        replace_once(server, before, after)

    sub('use crate::websocket_signal::webrtc;', '#[path = "native_punch.rs"]\nmod native_punch;\nuse crate::websocket_signal::webrtc;')
    sub('TcpStream(secure_tcp::TcpWriteTransport),',
        'TcpStream(secure_tcp::TcpWriteTransport, Option<Box<native_punch::Ticket>>),')
    sub('Sink::TcpStream(tcp_sink)', 'Sink::TcpStream(tcp_sink, None)')
    sub('Sink::TcpStream(s) =>', 'Sink::TcpStream(s, _) =>')
    sub('            if let Some(addr) = native_addr {\n                peer.socket_addr = addr;',
        '''            if let Some(addr) = native_addr {
                if peer.socket_addr != addr { peer.endpoint_revision = peer.endpoint_revision.wrapping_add(1); }
                peer.socket_addr = addr;''')
    for addr in ['addr', 'SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)']:
        before = f'            peer.socket_addr = {addr};\n            peer.route_generation = route_generation;'
        sub(before, '            peer.endpoint_revision = peer.endpoint_revision.wrapping_add(1);\n' + before)
    sub('                old.socket_addr = socket_addr;', '''                if old.socket_addr != socket_addr {
                    old.endpoint_revision = old.endpoint_revision.wrapping_add(1);
                }
                old.socket_addr = socket_addr;''')
    sub('''        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(bytes) {
            match msg_in.union {
                Some(rendezvous_message::Union::RegisterPeer(rp)) => {''',
        '''        // Only the empty, canonical TestNatRequest from test_udp_uat.
        if bytes.as_ref() == [0xa2, 0x01, 0x00] {
            if native_punch::allow(addr, true) {
                let mut reply = RendezvousMessage::new();
                reply.set_test_nat_response(TestNatResponse {
                    port: addr.port() as i32, ..Default::default()
                });
                socket.send(&reply, addr).await?;
            }
            return Ok(());
        }
        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(bytes) {
            match msg_in.union {
                Some(rendezvous_message::Union::RegisterPeer(rp)) => {''')
    sub('                    self.handle_hole_sent(phs, addr, Some(socket)).await?;',
        '''                    if bytes.len() <= 1400 && native_punch::allow(addr, false) {
                        self.udp_answer(phs, addr).await;
                    }''')
    # LocalAddr is a TCP/WS reply too. There is no UDP request socket to reflect to.
    sub('                    self.handle_local_addr(la, addr, Some(socket)).await?;',
        '                    let _ = la; // no UDP LocalAddr initiation')
    for name in ['hole_sent', 'local_addr']:
        sub(f"async fn handle_{name}<'a>(", f"async fn handle_{name}(")
        start = server.read_text().index(f'async fn handle_{name}(')
        end = server.read_text().index('\n    }\n', start)
        old = server.read_text()[start:end]
        new = old.replace("        socket: Option<&'a mut FramedSocket>,\n", '').replace(
            'if socket.is_none() { "TCP" } else { "UDP" }', '"TCP"')
        new = new[:new.index('        if let Some(socket) = socket {')] + '''        self.send_to_tcp(msg_out, addr_a).await;
        Ok(())'''
        sub(old, new)
    sub('self.handle_hole_sent(phs, addr, None)', 'self.handle_hole_sent(phs, addr)')
    sub('self.handle_local_addr(la, addr, None)', 'self.handle_local_addr(la, addr)')
    sub('self.handle_tcp_punch_hole_request(route_addr, effective_addr, ph, key, ws)',
        'self.handle_tcp_punch_hole_request(route_addr, effective_addr, ph, key, ws, channel.source_id())')
    sub('''        ws: bool,
    ) -> ResultType<()> {
        let mut ph = ph;''','''        ws: bool,
        source: Option<String>,
    ) -> ResultType<()> {
        let mut ph = ph;''')
    sub('ph, key, ws, websocket_target)', 'ph, key, ws, websocket_target, source)')
    sub('        target_websocket: Option<websocket_signal::SessionRoute>,',
        '        target_websocket: Option<websocket_signal::SessionRoute>,\n        source: Option<String>,')
    sub('let (native_peer_addr, native_elapsed) =', 'let (native_peer_addr, native_elapsed, revision) =')
    sub('                    peer.last_reg_time.elapsed().as_millis() as i64,',
        '                    peer.last_reg_time.elapsed().as_millis() as i64,\n                    peer.endpoint_revision,')
    sub('''                msg_out.set_punch_hole(PunchHole {
                    socket_addr,''', '''                let mut punch = PunchHole {
                    socket_addr,''')
    sub('''                });
            }
            Ok((msg_out, Some(native_peer_addr)))''','''                };
                if !ws && !target_ws && relay_quality_protocol == 0 {
                    self.offer_udp(route_addr, &id, native_peer_addr, revision, ph.udp_port, &mut punch, source).await;
                }
                msg_out.set_punch_hole(punch);
            }
            Ok((msg_out, Some(native_peer_addr)))''')
