"""Attach Fleet lifecycle, admission, accounting and challenges to hbbr."""
from pathlib import Path


def apply(root: Path) -> None:
    # A binary without the managed-worker handshake must reject the CLI
    # before opening a legacy listener, even if mistakenly staged locally.
    cli = root / "src/hbbr.rs"
    text = cli.read_text(encoding="utf-8")
    if "fleet-worker" not in text:
        anchor = "        .args_from_usage(&args)\n        .get_matches();"
        if text.count(anchor) != 1:
            raise RuntimeError("Fleet worker CLI anchor changed")
        text = text.replace(anchor, """        .args_from_usage(&args)
        .arg(clap::Arg::new("fleet-worker").long("fleet-worker").hide(true))
        .get_matches();
        if matches.is_present("fleet-worker") != std::env::var_os("STARRY_FLEET_SUPERVISED").is_some() {
            hbb_common::bail!("missing Fleet supervisor channel");
        }""")
        cli.write_text(text, encoding="utf-8")

    if "fleet_node::flush_on_exit" not in text:
        # The relay runtime and its I/O tasks have stopped at this point.
        end = "    )?;\n    Ok(())"
        if text.count(end) != 1 or text.count("    start(\n") != 1:
            raise RuntimeError("Fleet shutdown anchor changed")
        text = text.replace("    start(\n", "    let result = start(\n")
        text = text.replace(end, "    );\n    hbbs::fleet_node::flush_on_exit();\n    result")
        cli.write_text(text, encoding="utf-8")

    path = root / "src/relay_server.rs"
    source = path.read_text(encoding="utf-8")
    if "use hbbs::fleet_node;" in source:
        return

    def edit(old: str, new: str, count: int = 1) -> None:
        nonlocal source
        if source.count(old) != count:
            raise RuntimeError(f"Fleet relay anchor count changed: {old!r}")
        source = source.replace(old, new)

    edit("use async_speed_limit::Limiter;", """use async_speed_limit::Limiter;
use hbbs::fleet_node;""")
    # Fleet nodes use the authenticated centre key, never a generated local
    # server key. Missing/invalid config must not open an unmanaged listener.
    edit("    let key = get_server_sk(key);", "")
    edit("    let port2 = port + 2;", """    let port2 = port.checked_add(2).ok_or_else(|| hbb_common::anyhow::anyhow!("invalid hbbr port"))?;""")
    edit("""    let main_task = async move {
        loop {
            log::info!("Start");
            io_loop(listen_any(port).await?, listen_any(port2).await?, &key).await;
        }
    };""", """    let main_task = async move {
        check_params();
        if fleet_node::supervising() {
            fleet_node::start(fleet_metrics, port)?;
            std::future::pending::<()>().await;
        }
        let mut listeners = (listen_any(port).await?, listen_any(port2).await?);
        fleet_node::start(fleet_metrics, port)?;
        let key = if fleet_node::managed() { String::new() } else { get_server_sk(key) };
        loop {
            log::info!("Start");
            io_loop(listeners.0, listeners.1, &key).await;
            listeners = (listen_any(port).await?, listen_any(port2).await?);
        }
    };""")
    edit("""    check_params();
    let limiter = <Limiter>::new(TOTAL_BANDWIDTH.load(Ordering::SeqCst) as _);""",
         """    let limiter = <Limiter>::new(total_limit_bps() as _);""")
    edit("            let headers = req.headers();", """            if fleet_node::managed() && (req.uri().path() != "/ws/relay" || req.uri().query().is_some()) {
                return Err(http::Response::builder().status(http::StatusCode::NOT_FOUND)
                    .body(Some("Not found".to_owned())).unwrap());
            }
            let headers = req.headers();""")
    edit("    if !ws && ip.is_loopback() {", "    if !ws && ip.is_loopback() && !fleet_node::managed() {")
    edit("fn is_draining() -> bool {", """fn fleet_metrics() -> fleet_node::Metrics {
    let limits = fleet_node::limits().unwrap_or_else(|| {
        let bandwidth_mbps = (TOTAL_BANDWIDTH.load(Ordering::SeqCst) / 1_048_576).clamp(1, 1_000_000);
        fleet_node::Limits {
            max_sessions: MAX_RELAY_SESSIONS.load(Ordering::SeqCst).clamp(1, 1_000_000),
            bandwidth_mbps,
            single_mbps: (SINGLE_BANDWIDTH.load(Ordering::SeqCst) / 1_048_576).clamp(1, bandwidth_mbps),
        }
    });
    fleet_node::Metrics {
        sessions: ACTIVE_RELAY_SESSIONS.load(Ordering::SeqCst),
        bandwidth_bps: ACTIVE_RELAY_BANDWIDTH_BPS.load(Ordering::SeqCst),
        draining: is_draining(),
        limits,
    }
}

fn total_limit_bps() -> usize {
    fleet_node::limits().map_or_else(|| TOTAL_BANDWIDTH.load(Ordering::SeqCst), |l| l.bandwidth_mbps * 1_000_000)
}

fn session_limit() -> usize {
    fleet_node::limits().map_or_else(|| MAX_RELAY_SESSIONS.load(Ordering::SeqCst).max(1), |l| l.max_sessions)
}

fn is_draining() -> bool {
    if fleet_node::draining() { return true; }""")
    edit("    let capacity_sessions = MAX_RELAY_SESSIONS.load(Ordering::Relaxed).max(1);",
         "    let capacity_sessions = session_limit();")
    edit("    let capacity_bandwidth_bps = TOTAL_BANDWIDTH.load(Ordering::Relaxed).max(1);",
         "    let capacity_bandwidth_bps = total_limit_bps().max(1);")
    edit("    let admission_open = !draining && load.active_sessions < load.capacity_sessions;",
         "    let admission_open = fleet_node::admitting(false) && admission_available();")
    edit("""    !is_draining()
        && ACTIVE_RELAY_SESSIONS.load(Ordering::SeqCst)
            < MAX_RELAY_SESSIONS.load(Ordering::SeqCst).max(1)""",
         """    !is_draining()
        && ACTIVE_RELAY_SESSIONS.load(Ordering::SeqCst) < session_limit()
        && (!fleet_node::managed() || ACTIVE_RELAY_BANDWIDTH_BPS.load(Ordering::SeqCst) < total_limit_bps())""")
    edit("        let capacity = MAX_RELAY_SESSIONS.load(Ordering::SeqCst).max(1);",
         "        let capacity = session_limit();")
    edit("                                >= MAX_RELAY_SESSIONS.load(Ordering::SeqCst).max(1)",
         "                                >= session_limit()")
    edit("""        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {""", """        if bytes.starts_with(fleet_node::CHALLENGE) {
            let allowed = PROBE_RATE_LIMITER.lock()
                .map(|mut limiter| limiter.allow(probe_source_ip, unix_seconds()))
                .unwrap_or(false);
            if !allowed {
                increment(&PROBE_RATE_LIMITED);
            } else if let Some(response) = fleet_node::challenge(&bytes, stream.is_ws(), admission_available()) {
                if stream.send_raw(response.into()).await.is_ok() {
                    increment(&PROBE_SUCCESSFUL);
                }
            } else {
                increment(&PROBE_MALFORMED);
            }
            return;
        }
        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {""")
    edit("struct PendingPeer {", "struct PendingPeer {\n    admission_epoch: u64,")
    edit("                                stream: Box::new(stream),",
         "                                admission_epoch,\n                                stream: Box::new(stream),")
    edit("                    if !key.is_empty() && rf.licence_key != key {",
         """                    let Some(admission_epoch) = fleet_node::authorization(stream.is_ws(), &rf.licence_key) else {
                        increment(&ADMISSION_REJECTIONS);
                        return;
                    };
                    if !key.is_empty() && rf.licence_key != key {""")
    edit("                        let Some(mut load_guard) = RelayLoadGuard::try_new() else {",
         """                        // The lease or drain state may have changed during queueing.
                        if pending.admission_epoch != admission_epoch
                            || fleet_node::authorization(stream.is_ws(), &rf.licence_key) != Some(admission_epoch)
                            || !fleet_node::admitting(pending.stream.is_ws()) || !admission_available() {
                            increment(&ADMISSION_REJECTIONS);
                            return;
                        }
                        let Some(mut load_guard) = RelayLoadGuard::try_new() else {""")
    edit("                        if !admission_available()",
         "                        if !fleet_node::admitting(stream.is_ws()) || !admission_available()")
    edit("                        let peer = &mut pending.stream;", """                        // Close the race between incrementing the live
                        // guard and a supervisor closing admission for stop.
                        if fleet_node::authorization(stream.is_ws() || pending.stream.is_ws(), &rf.licence_key) != Some(admission_epoch) {
                            increment(&ADMISSION_REJECTIONS);
                            return;
                        }
                        let peer = &mut pending.stream;""")
    edit("                    let nb = bytes.len() * 8;", """                    let len = bytes.len();
                    fleet_node::received(len);
                    let nb = len * 8;
                    if let Some(limits) = fleet_node::limits() {
                        // Adjust existing sessions, too. Keep static blocklist and
                        // downgrade throttling in addition to the managed cap.
                        let single = (limits.single_mbps * 1_000_000) as f64;
                        let total_cap = (limits.bandwidth_mbps * 1_000_000) as f64;
                        if limiter.speed_limit() != single { limiter.set_speed_limit(single); }
                        if total_limiter.speed_limit() != total_cap { total_limiter.set_speed_limit(total_cap); }
                        if blacked || downgrade { limiter.consume(nb).await; }
                    }""", 2)
    for dst in ("stream", "peer"):
        send = f"                        {dst}.send_raw(bytes.into()).await?;"
        edit(send, send + "\n                        fleet_node::forwarded(len);")
    edit("struct PendingPeer {","struct PendingPeer {\n    leg: fleet_node::paths::Leg,")
    edit("    let probe_source_ip = addr.ip();","""    let probe_source_ip = addr.ip();
    #[cfg(target_os="linux")]
    let fd=std::os::fd::AsRawFd::as_raw_fd(&stream);
    #[cfg(not(target_os="linux"))]
    let fd=-1;
    let mut forwarded_ip=None;
    let forwarded=&mut forwarded_ip;""")
    edit("            let headers = req.headers();","""            let headers = req.headers();
            *forwarded=headers.get("X-Real-IP").and_then(|v|v.to_str().ok()?.parse::<IpAddr>().ok());""")
    edit("make_pair_(ws_stream,", "make_pair_(fleet_node::paths::Leg::new(fd,probe_source_ip,true,forwarded_ip),ws_stream,")
    edit("            FramedStream::from(stream, addr),","""            fleet_node::paths::Leg::new(fd,probe_source_ip,false,None),
            FramedStream::from(stream, addr),""")
    edit("async fn make_pair_(\n","async fn make_pair_(\n    leg:fleet_node::paths::Leg,\n")
    edit("        if bytes.starts_with(fleet_node::CHALLENGE) {","""        if bytes.starts_with(fleet_node::paths::PREFIX) && !stream.is_ws() {
            let allowed=PROBE_RATE_LIMITER.lock().is_ok_and(|mut l|l.allow(probe_source_ip,unix_seconds()));
            if allowed {
                if let Some(reply)=fleet_node::paths::respond(&bytes) {
                    let _=stream.send_raw(reply.into()).await;
                }
            }
            return;
        }
        if bytes.starts_with(fleet_node::CHALLENGE) {""")
    edit("                            PendingPeer {","                            PendingPeer {\n                                leg,")
    edit("                        if let Err(err) = relay(","                        if let Err(err) = relay(&rf.uuid,leg,pending.leg,")
    edit("async fn relay(\n","async fn relay(\n    uuid:&str,mut incoming:fleet_node::paths::Leg,mut waiting:fleet_node::paths::Leg,\n")
    edit("    let mut last_recv_time =","    let mut pair=fleet_node::paths::Pair::new();\n    let mut last_recv_time =")
    edit("async fn recv(&mut self)", "async fn recv(&mut self, _leg:Option<&mut fleet_node::paths::Leg>)",3)
    edit("    fn is_ws(&self) -> bool;","""    async fn measure_ping(&mut self, _nonce:[u8;16]) {}
    fn is_ws(&self) -> bool;""")
    edit("    fn set_raw(&mut self) {}","""    async fn measure_ping(&mut self, nonce:[u8;16]){
        let _=self.send(tungstenite::Message::Ping(nonce.to_vec().into())).await;
    }
    fn set_raw(&mut self) {}""")
    edit("                        _ => Some(Ok(BytesMut::new())),","""                        tungstenite::Message::Pong(data)=>{
                            if let Some(leg)=_leg{leg.pong(&data)}
                            Some(Ok(BytesMut::new()))
                        }
                        _ => Some(Ok(BytesMut::new())),""")
    edit("30_000, stream.recv()", "30_000, stream.recv(None)")
    for src,leg in [("peer","waiting"),("stream","incoming")]:
        edit(f"res = {src}.recv() => {{", f"res = {src}.recv(Some(&mut {leg})) => {{")
        dst="stream" if src=="peer" else "peer"
        send=f"                        {dst}.send_raw(bytes.into()).await?;"
        edit(send,send+f"\n                        {leg}.traffic(len);")
    edit("        let n = tm.elapsed().as_millis() as usize;","""        let [left,right]=pair.measure(uuid,&mut incoming,&mut waiting);
        if let Some(n)=left {stream.measure_ping(n).await;}
        if let Some(n)=right {peer.measure_ping(n).await;}
        let n = tm.elapsed().as_millis() as usize;""")
    path.write_text(source, encoding="utf-8")
