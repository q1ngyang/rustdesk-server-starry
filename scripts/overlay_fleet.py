"""Inject narrowly scoped fleet hooks into the pinned upstream HBBS."""
from pathlib import Path


def apply(root: Path) -> None:
    path = root / "src/rendezvous_server.rs"
    text = path.read_text(encoding="utf-8")
    if "crate::fleet::initialize(" in text:
        return

    def replace(old: str, new: str) -> None:
        nonlocal text
        if text.count(old) != 1:
            raise RuntimeError(f"Fleet HBBS anchor changed: {old!r}")
        text = text.replace(old, new)

    replace("        let mmdb_startup =", """        if let Err(error) = crate::fleet::initialize(rs.inner.sk.as_ref(), &rs.relay_servers0) {
            bail!("Fleet startup: {}", error);
        }
        let mmdb_startup =""")
    replace('            "capabilities" if empty_params =>', '''            method if method.starts_with("fleet2.") => crate::fleet::v2::handle(request_id,method,request.params).await,
            "fleet.sync" => crate::fleet::sync(request_id,request.params).await,
            "capabilities" if empty_params =>''')
    replace("        let candidate = starry_config::load_candidate()", """        let _ownership = crate::fleet::TRANSACTION.lock().await;
        let candidate = starry_config::load_candidate()""")
    replace("        let plan = starry_config::plan_activation(&candidate)", """        crate::fleet::check_static(&candidate.config.relay_servers)?;
        let plan = starry_config::plan_activation(&candidate)""")

    replace("if self.relay_servers0.len() > 1 {", "if !self.relay_servers0.is_empty() {")
    replace("""    if !rs.is_empty() {
        tx.send(Data::RelayServers(rs)).ok();
    }""", """    tx.send(Data::RelayServers(rs)).ok();""")

    replace("""        scope: Option<crate::offered_relays::Scope>,
    ) -> String {""","""        scope: Option<crate::offered_relays::Scope>,
        browser: bool,
    ) -> String {""")
    replace("""                                requirement,
                                None,
                            );""","""                                requirement,
                                None,
                                false,
                            );""")
    replace("""        let eligible = snapshot.eligible_relays(requirement);
        if eligible.is_empty()""","""        let eligible = snapshot.routing_pool(pa, pb, requirement, browser);
        if eligible.is_empty()""")
    replace("""        let eligible = snapshot.eligible_relays(requirement);
        let matched_rule""","""        let eligible = snapshot.routing_pool(pa, pb, requirement, false);
        let matched_rule""")

    replace("                    rf.fast_relay_authorization =", """                    let browser = websocket_signal::is_browser_route(route_addr).await ||
                        websocket_route.is_some_and(|s|s.browser);
                    let req = crate::fleet::transport(ws,websocket_target);
                    if !crate::fleet::request_allowed(&rf.relay_server,req,browser,effective_addr.ip(),target.map(|(_,ip)|ip),quality_selection.is_some()) {
                        let mut denied=RendezvousMessage::new();
                        denied.set_relay_response(RelayResponse{
                            refuse_reason:"Relay no longer available".to_owned(),..Default::default()
                        });
                        // Enqueue before dropping the WebSocket write transport on return.
                        allow_err!(self.send_to_tcp_sync(denied, route_addr).await);
                        return false;
                    }
                    if !browser {if let Some((_,ip))=target {crate::fleet::v2::assign(&rf.uuid,&rf.relay_server,effective_addr.ip(),ip,req);}}
                    rf.fast_relay_authorization =""")
    # The target may send its reply over a new connection. Preserve the id
    # before set_pk() replaces the oneof, and support id-less acknowledgments.
    replace("                    let id = rr.id();", """                    let id = rr.id();
                    let registered_target = if !ws || id.is_empty() {
                        None
                    } else {
                        websocket_signal::route(id).await
                    };""")
    replace("""                    if !rr.relay_server.is_empty() {
                        let controller_effective = websocket_signal::connection_effective(addr_b)
                            .await
                            .unwrap_or(addr_b);
                        let controller_ws = websocket_signal::is_websocket_route(addr_b).await;
                        let requirement = match (ws, controller_ws) {
                            (true, true) => websocket_signal::RelayRequirement::WebSocketOnly,
                            (true, false) | (false, true) => {
                                websocket_signal::RelayRequirement::Mixed
                            }
                            (false, false) => websocket_signal::RelayRequirement::NativeOnly,
                        };""", """                    let controller_effective = websocket_signal::connection_effective(addr_b)
                        .await
                        .unwrap_or(addr_b);
                    let controller_ws = websocket_signal::is_websocket_route(addr_b).await;
                    let requirement = crate::fleet::transport(controller_ws, ws);
                    let browser = websocket_signal::is_browser_route(addr_b).await
                        || sender.is_some_and(|writer| writer.browser)
                        || registered_target.is_some_and(|route| route.browser);
                    let target_ip = registered_target.map(|route| route.effective_ip)
                        .unwrap_or(effective_addr.ip());
                    if !rr.relay_server.is_empty()
                        && requirement == websocket_signal::RelayRequirement::NativeOnly
                        && !crate::fleet::pool().manages(&rr.relay_server)
                        && crate::fleet::allowed(&rr.relay_server, requirement, browser)
                    {""")
    replace("                if !force_websocket_relay && peer_is_lan {", """                if !force_websocket_relay && peer_is_lan
                    && !relay_server.is_empty()
                    && !crate::fleet::pool().manages(&relay_server)
                {""")
    replace("                    if let Some(quality_decision) = relay_quality_decision {", """                    let negotiated=relay_quality_decision.is_some();
                    if let Some(quality_decision) = relay_quality_decision {""")
    replace("                    rr.fast_relay_authorization =", """                    let denied_by_fleet = !rr.relay_server.is_empty()
                        && !crate::fleet::request_allowed(
                            &rr.relay_server, requirement, browser, controller_effective.ip(), Some(target_ip),negotiated,
                        );
                    if denied_by_fleet {
                        rr.relay_server.clear();
                        rr.webrtc_sdp_answer.clear();
                        rr.relay_quality_decision=Default::default();
                        rr.refuse_reason="Relay no longer available".into();
                    }
                    if !browser {crate::fleet::v2::assign(&rr.uuid,&rr.relay_server,controller_effective.ip(),target_ip,requirement);}
                    rr.fast_relay_authorization =""")
    # Only a bound punch has a verified reply channel and an unambiguous
    # original request type. Do not key this off peer-supplied refusal text.
    finalize = "                                webrtc::finalize(addr, &mut msg_out, writer);"
    replace(finalize, finalize + """
                                if denied_by_fleet {
                                    // 1.5.5 checks refuse_reason on RequestRelay only.
                                    // Retire ICE first, then replace the entire oneof.
                                    msg_out.set_punch_hole_response(PunchHoleResponse {
                                        failure: punch_hole_response::Failure::OFFLINE.into(),
                                        other_failure: "Relay no longer available".to_owned(),
                                        ..Default::default()
                                    });
                                }""")
    replace("        let controller = Self::relay_quality_message(dispatch.controller);","""        let req=crate::fleet::transport(websocket_signal::is_websocket_route(dispatch.controller_route).await,dispatch.target_websocket);
        let browser=websocket_signal::is_browser_route(dispatch.controller_route).await ||
            websocket_signal::is_browser_route(dispatch.target_route).await;
        if !crate::fleet::dispatch_allowed(&dispatch.controller,req,browser,dispatch.initiator_ip,dispatch.target_ip) {return;}
        let controller = Self::relay_quality_message(dispatch.controller);""")
    replace("    RelayServers(RelayServers),", "    RelayServers(Arc<RelayServers>, RelayServers),")
    replace("Data::RelayServers(rs) => {", """Data::RelayServers(configured, rs) => {
                            if !Arc::ptr_eq(&configured,&self.relay_servers0) { continue; }""")
    replace("tx.send(Data::RelayServers(rs)).ok();","tx.send(Data::RelayServers(rs0,rs)).ok();")
    # Include address resolution in each periodic check's budget. A delayed
    # member cannot hold all completed results beyond the next check.
    replace("""            if FramedStream::new(&host, None, CHECK_RELAY_TIMEOUT)
                .await
                .is_ok()
            {""", """            let probe = FramedStream::new(&host, None, CHECK_RELAY_TIMEOUT);
            if matches!(timeout(CHECK_RELAY_TIMEOUT, probe).await, Ok(Ok(_))) {""")
    replace("Data::RelayServers0(rs) => {", """Data::RelayServers0(rs) => {
                            let Ok(_guard) = crate::fleet::TRANSACTION.try_lock() else {continue};""")
    replace("if !websocket_signal::relay_ready() {","""if !websocket_signal::relay_ready() &&
                        (writer.browser || !crate::fleet::pool().wss_ready()) {""")
    # The caller takes the RTC offer before choosing a relay. Pass only
    # its presence so an unforced direct race never waits for a worker.
    replace("""    async fn handle_punch_hole_request(
        &mut self,""", """    async fn handle_punch_hole_request(
        &mut self,
        rtc_offer: bool,""")
    replace(".handle_punch_hole_request(route_addr, effective_addr, ph, key, ws, websocket_target)",
            ".handle_punch_hole_request(desktop_ws && !offer.is_empty(), route_addr, effective_addr, ph, key, ws, websocket_target)")
    replace("""            let mut relay_server = self.get_relay_server(
                effective_addr.ip(),
                peer_effective_addr.ip(),
                requirement,
                scope,
            );""", """            let browser = websocket_signal::is_browser_route(route_addr).await ||
                target_websocket.is_some_and(|s|s.browser);
            let forced = ph.force_relay || ALWAYS_USE_RELAY.load(Ordering::SeqCst) || (peer_is_lan ^ is_lan);
            let check = crate::fleet::capacity::needed(requirement, browser, forced, rtc_offer);
            crate::fleet::capacity::review(check, effective_addr.ip(), peer_effective_addr.ip(), requirement).await;
            let mut relay_server = self.get_relay_server(
                effective_addr.ip(),
                peer_effective_addr.ip(),
                requirement,
                scope,
                browser,
            );""")
    replace("""let relay_quality_offer = relay_quality::create_offer(
                relay_quality_protocol,""","""let relay_quality_offer = relay_quality::create_offer(
                if browser {0} else {relay_quality_protocol},""")
    replace("(true, false) | (false, true) => websocket_signal::RelayRequirement::Mixed,", """(true, false) => websocket_signal::RelayRequirement::MixedControllerWs,
                (false, true) => websocket_signal::RelayRequirement::Mixed,""")
    replace("        let eligible = snapshot.routing_pool(pa, pb, requirement, browser);", """        if let Some(routes)=crate::fleet::v2::select(&snapshot,pa,pb,requirement,browser,true){
            return routes.into_iter().next().unwrap_or_default();
        }
        let eligible = snapshot.routing_pool(pa, pb, requirement, browser);""")
    replace("                                effective_addr.ip(),\n                                controller_effective.ip(),", "                                controller_effective.ip(),\n                                target_ip,")
    replace("                if !force_websocket_relay && peer_is_lan", "                if !force_websocket_relay && peer_is_lan && !crate::fleet::pool().active_v2()")
    replace("                        && !crate::fleet::pool().manages(&rr.relay_server)", "                        && !crate::fleet::pool().active_v2() && !crate::fleet::pool().manages(&rr.relay_server)")
    path.write_text(text, encoding="utf-8")
