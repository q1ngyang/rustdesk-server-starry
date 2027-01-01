# Starry 1.1.16-patch-v1.4.1

[简体中文](RELEASE-NOTES-patch-v1.4.1.zh-CN.md) · [Machine-readable contract](../../contracts/patch/v1/compatibility.json) · [Local results](patch-v1.4.1-linux-amd64.json) · [Replay](../reference/PATCH-141-REPLAY.md)

**Starry 1.4.1 passed its pre-release checks.** The baseline is official tag `1.1.16-patch-v1.4.0` at `622e78431ed954ea1cc83174cd7132748861999d`. The functional, installation (A26), relay enrollment (A27) and maintenance (A28) results below apply to the stated environments. The historical development snapshot retains its original status and failures. Use the artifacts from this version’s release page.

For a new Linux amd64 site with accounts, an admin console, signalling and relay, we recommend [StarryDesk S6](https://github.com/q1ngyang/starrydesk-s6). Check that the matching S6 image and Compose file have been released before deploying. For standalone Starry, see [Docker](https://github.com/q1ngyang/rustdesk-server-starry/wiki/Docker-Deployment) and [native installation](https://github.com/q1ngyang/rustdesk-server-starry/wiki/Native-Deployment).

## 1.4.1 development checks and limitations

- The official Linux 1.5.5 desktop delivered pointer and keyboard events across hosts with automatic direct selection and forced relay on an isolated encrypted network. A separate forced relay used WSS over a restricted public high port with a temporary test CA. Both the target input and the controller frame changes were observed. The proxy also counted two unattributed 5xx responses and the relay logged a read error during teardown. This run does not establish universal NAT traversal, external ICE success or automatic certificate renewal.
- An encrypted relay delivered a 32 MiB download and a 256 KiB upload. Independent reads after close matched the original lengths and SHA-256 values. Two larger transfers in the opposite direction on a slow path did not finish. Keep the original, retry to an empty destination and verify the received file. Reliable resume and first-attempt success on every network remain unproven.
- The same Starry programs ran in an isolated S6 development deployment. Playwright drove a separate Chrome for the browser steps. Checks covered installation on an empty volume, admin sign-in, enrollment of a lightweight relay, real assignments, accounting, quiesced backup, recovery on fresh local volumes and reconnection. Separate tests covered draining, failover, re-enrollment and final readings. One reporting gap remained after recovery. Kessoku and S6 have separate release and end-to-end checks.

## S01 Native desktop UDP

The baseline replied on TCP 21115 and timed out on UDP 21116 at the same bridge address. The generated protocol lacked three fields. The overlay adds `PunchHoleRequest.udp_port=7`, `PunchHole.udp_port=4` and `PunchHoleResponse.is_udp=9` as int32, int32 and bool.

1. Official 1.5.5 sends an empty TestNatRequest from test_udp_uat. HBBS answers only the exact three bytes `a2 01 00` with the observed source port. Probes and UDP answers share budgets of 4096 events per second globally and 96 per IP, 2048 source buckets and 8192 short-lived mappings. The answer limit is 1400 bytes.
2. The original TCP or WebSocket request must pass the existing authorization. A traditional UDP offer requires two native IPv4 endpoints, a recent observation of the controller port at its egress and permission for direct traffic. Forced relay, symmetric NAT policy, invalid or absent ports, mixed pairs, trusted dual WSS and extended route selection retain their respective paths. UDP cannot initiate a PunchHoleRequest.
3. The target's handle_punch_hole sends PunchHoleSent from its punching socket. Its port may differ from registration. Within six seconds the exact echo, target, current endpoint generation, egress and admission state must match. The response consumes the original TCP channel once, returning the observed UDP endpoint, server-selected relay and original signed key semantics. Late, mismatched or UDP LocalAddr return requests cannot redirect traffic. The controller needs a local UDP socket and is_udp. A mapping or IP cannot establish device identity.
4. Verify the client's final selection, both sockets, traffic, screen, input and file hashes separately. A per-device relay preference can persist after using `/r` on 1.5.5. Use a clean test profile for automatic selection. Client priorities are unchanged.

For a temporary rollback, recreate HBBS with `STARRY_NATIVE_UDP=false`. Registration remains available. The flag suppresses new probes and offers without restoring UDP replies to self-reported addresses.

## S02 Observability

Set `STARRY_STAGE_DIAGNOSTICS=true` on the relevant processes and recreate them. This is off by default. Use the existing authenticated Agent `GET /control/v1/status` to read stages. Process totals count signalling events. Recent observations correlate requests, endpoint revisions, heartbeat age, eligibility, queues, dispatch and replies using local attempt numbers for up to 30 seconds and 128 entries. Contention may drop observations. A disabled or older endpoint returns null or omits the field.

HBBR emits at most 128 STARRY_RELAY_END lines per 30 seconds. First identifies the socket slot observed closing first. Reason distinguishes EOF, read/write errors, timeout and policy. The next action releases the pair. This does not establish packet-level FIN ordering across hosts. New observations exclude addresses, IDs, keys, pairing codes, SDP and candidates. Keep unfiltered application logs private.

Track registration, traditional UDP, TCP, dual trusted WSS WebRTC and actual relay traffic separately. Compare existing STARRY_WEBRTC_STATS with bidirectional offer, answer and ICE observations and the controller's final choice. A successful fallback pairing may precede a WebRTC win. A short mapping with peer TCP blocked produced a no-frame case. TCP answers appeared after the next heartbeat. Retain the failure. Public ICE timeouts and historical mixed disconnects remain unattributed.

### Full-duplex WebSocket forwarding and retest

Frozen R4 used `0c4d2edc`. Earlier fixes added delivery probes for large transfers and excluded blocked writes from the receive-idle budget. A full write window could still stall reverse messages. Development commit `0ee682a2` keeps the reverse direction readable while a WebSocket pair waits for write readiness. Each direction holds at most one frame. Forwarded bytes are counted after a successful flush. Native and mixed pairs still blocked on sends at that point. Both now use the same one-frame bound. Native pairs keep raw mode and mixed pairs keep their framing. Check for the reverse marker before resuming reads. The mixed accounting test checks for the empty Ping at 256 KiB, replies with a Pong and verifies the exact payload totals in both directions. With diagnostics enabled, match the private pairing log and the first exit slot by generation within one HBBR process. Never export raw pairing logs. Missing or ambiguous matches remain unknown.

Run `scripts/test_relay_backpressure.py` against the actual HBBR with both pairing orders. Check that reverse messages arrive before reopening the receive window, then verify frame order, contents, subsequent traffic and idle expiry. Isolated tests covered direct WS and trusted WSS through Caddy. In public R4 trials, one relay completed two bidirectional file runs. The other redialed during both bidirectional and one-way transfers.

The follow-up covered both public relays. Two isolated official Linux 1.5.5 endpoints on one client machine reached a remote center and each designated relay over public WSS with Nginx and trusted certificates on port 443. Each encrypted pair carried a 4 MiB download and a 256 KiB upload. Both receivers closed and reread the files. Sizes and SHA-256 matched with no partial files left. Each endpoint dialed its relay once. No proxy 5xx was observed. Both relays logged a read error at teardown. This does not identify which network peer closed first. Proxy counters confirm the path. Accounting was checked separately using application readings.

Repeat TCP-only tests in both directions. Some incoming SYNs reached the initiating host before its outgoing SYN and triggered an immediate RST. A separate registration port change coincided with a test desktop change. Keep generation and heartbeat checks intact. Natural mapping expiry remains unconfirmed.

## S05 Installation, enrollment and maintenance

- A26 uses capabilities and status on the existing mTLS and service JWT channel with `starry.control.read`. Inspect readiness.hbbs, local_control, agent_control, static_native, static_wss and their observation time. The existing ready field keeps its meaning. NO_STATIC_RELAY means no static relay is configured. Check each path independently, including actual external reachability.
- A27 keeps the lightweight relay as a single direct HBBR. Optionally supply the non-secret C03 constraints through `STARRY_FLEET_BINDING_FILE`, keeping the invitation in its original separate file. Check HTTPS origin, center and node UUIDs, generation, full endpoint, WSS and features. Local approval remains mandatory. Reject mismatches, duplicates, unknown features or extra privileges in the reply. Preserve the same state directory and identity across interruption. Clear the invitation on success. Explicit enrollment at a new generation follows the existing revocation and repair procedure. Legacy nodes still require manual setup.
- A28 optionally writes status.json atomically, mode 0600, in an existing private `STARRY_FLEET_STATUS_DIR`, preferably tmpfs. By default there is no extra writer. No new service or network endpoint is required. Check observed_at, sampled_at, stale_after and lease_until in Unix seconds. Render expired observations as STALE. Keep missing times, sessions and permissions unknown. Distinguish PENDING_PAIR, PENDING_CENTER, REPORT_TIMEOUT, PAIR_REJECTED, BINDING_MISMATCH, FEATURE_MISMATCH, DRAINING, FULL, STOPPED, WORKER_UNAVAILABLE and READY_LOCAL. Respect retryable. Explicit stop requires explicit start. On ACTIVE_SESSIONS drain and wait. Local center_eligible is always null.
- Query `GET /control/v1/relays` with `starry.relay.read`. Match the instance, complete host and port, eligible_for and individual path reasons. Avoid inferring stop intent or current sessions from a stale or generic unavailable result. Verify forwarding separately.

## S03 and S04 Accounting

C01 final and first readings across a same-version restart were checked with a Kessoku 3.1.1 development receiver. Supervision requires local `STARRY_FLEET_FINAL_METER=1` and exactly one `X-Starry-Fleet-Final: 1` on a valid ordinary HTTPS response. This is independent of Fleet Ops. Normal v1/v2 bodies stay unchanged. A legacy receiver leaves the final reading unconfirmed. Direct external_image preserves closing.json and the earlier ordinary response semantics without exact confirmation.

Drain before changing workers. Supervision closes admission, checks sessions and saves the old process, actual version and cumulative counters in supervised-closing.json before replacement. Shutdown attempts delivery. Restart replays pending work before current samples. Use the original v1 signature domain and a new counter around the immutable sample. Deduplicate by center, node, generation, process and sequence, then acknowledge exact counters only after persistence. Retry lost and mismatched acknowledgements. Freeze 403 and 409 for reconciliation. Reject stale state. A closing response grants no lease or command. A forced exit before a snapshot leaves an unknown gap.

With the external_image backend, an idle HBBR previously skipped its exit report when both byte counters were zero. On graceful shutdown a worker that has confirmed activation now attempts one signed v1 offline sample. It reserves a report counter, creates no zero-traffic settlement, ignores any commands in the reply and never replays the old departure on restart. Existing metering for traffic and supervised workers is unchanged.

An updated controller can publish the withdrawal to HBBS early. Older controllers publish on their normal schedule. Abrupt termination, loss of power, an unreachable controller or missing activation confirmation still require expiry and observation. For planned work, drain first, confirm that assignment has closed and check active sessions. A report acknowledgement does not confirm publication. Run `python3 -B scripts/test_fleet_node.py /path/to/hbbr --withdraw` to exercise a clean exit, lost response and fresh worker return.

C02 uses existing authenticated private WSS telemetry. HBBS requests `X-Starry-Static-Meter: 1`. Only static HBBR includes static_meter in its signed payload. Agent static_meter=1 indicates projection support. Check each relay. Key samples by instance UUID, full endpoint, process epoch and sequence. Time is Unix milliseconds. Compute separate deltas for bytes received by the forwarding loop and successfully written bytes. Summing both double-counts one-way delivery. Segment at restart and reject repeated sequences or decreases within an epoch. Managed, older, stale or failed paths have a null or missing meter. A development Kessoku receiver persisted readings, avoided recounting on the next sample and archived history. A full billing period remains unverified.

## Static Relay inventory and activation

Validation, startup and reload check the entire `relay_servers` list. If a port or another entry is malformed, correct the indicated entry and preview the change again. Valid names stay configured even when temporarily unavailable. Compare the configured count in the acknowledgement with an inventory from the same generation. An older sample cannot confirm the current deployment.

Reload preserves existing native availability. New, previously offline and re-added addresses require a successful native check before native assignment. WebSocket and mixed paths retain their own health, capacity and drain requirements.

## Upgrade and rollback

Keep config/v4. Pause image updaters, drain individually, check sessions and pending confirmations, stop writes and preserve a consistent backup of configuration, databases, identities, certificates, node state, approvals and binary digests. Rehearse on copies. The deployer owns image replacement. approved_worker changes only the locally approved hbbr executable. Verify the observed worker version, new process and unchanged image identity. Avoid two competing update mechanisms.

Disable diagnostics by removing its switch. Retire readers when disabling the status file. Resolve permission conflicts before proceeding. Reconcile pending samples before disabling C01. If unresolved, stop writes and preserve them separately. Legacy programs cannot read the supervised outbox. Never discard pending samples, reset counters or reuse the new data directory under an old binary. Restore the complete pre-upgrade backup and original 1.4.0 programs to empty directories. Check generation with the center before reopening admission.

### Relay eligibility lost before a WebRTC answer

RustDesk 1.5.5 dials a RelayResponse during the initial punch. When a locally rejected route belongs to a bound WebRTC punch, HBBS now retires ICE and returns a PunchHoleResponse with a fixed reason and no address, key or SDP. Peer text cannot trigger this translation. Explicit RequestRelay refusals and legacy empty acknowledgements retain their wire format.

After applying the overlay, run `cargo test --locked --offline --test websocket_signal fleet_retired_address_rejection_precedes_wss_close` for retired, unavailable and healthy routes, old acknowledgements and explicit retries. The historical empty address lacked the refusal field in logs. Error 115 alone cannot establish its cause.

## First assignment after a managed relay fills up

A session could be offered the last sampled route after both managed workers had filled their slots. For a new selection that already needs a relay, HBBS checks the selected worker again. Both native and WSS admission depend on the same session and bandwidth counters. An explicit closed response removes that worker from consideration and reruns the current policy, including any permitted static fallback. An older check completing late cannot reopen the worker. A new periodic observation is required.

This check does not reserve a slot. HBBS checks the initial choice and at most one replacement within a shared 300 ms wait budget. Concurrent requests share work under a global concurrency limit and a per-worker rate limit. Timeouts, missing responses and exhausted budgets leave existing eligibility and expiry rules in force. A worker may still fill after confirmation. Simultaneous requests for the last slot and clients holding an explicit old address may need to reconnect. Keep spare capacity. Normal native direct attempts, unforced desktop WebRTC races and browser-only static routes do not wait for the extra check.

## Interrupted Debian package builds

The HBBS, HBBR, utility and control agent packages are now written to a temporary directory beside the destination. The builder checks the control and data archives before replacing the final file. If a write fails, discard any temporary files left by an unclean shutdown and retry the build. Check the release checksum before installing or replacing a package produced by an older builder.

## Standalone notices

The Linux tarball contains the four programs, LICENSE and Starry-Cargo.txt. Keep both notices with the programs if you download individual binaries. The container carries both under /usr/share/doc/rustdesk-server-starry/. Each Debian package includes the license and dependency texts together in its copyright file. This preserves both on minimal Debian installations that omit the separate Starry-Cargo.txt. The inventory covers the lockfile, including optional tools and target-specific dependencies. A dash denotes a missing text. Review the revised source, notices and corresponding source handoff before distribution.

Starting with the local change on 2027-01-01, the server uses [RustDesk's in-tree library](https://github.com/rustdesk/rustdesk/tree/4b066b1fbaa8d5d6f9b53cb1e5b25e484f229da1/libs/hbb_common) with the repository LICENCE. The separate hbb_common submodule and default_net are excluded. HBBS no longer sends a device fingerprint for daily server update checks. Operators should monitor releases themselves. The client download URL configured through `--software-url` remains available. Earlier test results apply only to their original revisions.
