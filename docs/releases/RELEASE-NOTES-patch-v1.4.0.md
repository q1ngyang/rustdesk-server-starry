# Starry 1.1.16-patch-v1.4.0

[简体中文](RELEASE-NOTES-patch-v1.4.0.zh-CN.md) · [Independent nodes](../examples/fleet-node/README.md) · [GEO replay](../examples/route-lab/README.md) · [Fleet GEO v2](Fleet-GEO-v2.md)

**Pause automatic updates such as Watchtower and back up the stopped installation before upgrading.** Server packages target Linux amd64. Pair this release with Kessoku 3.1.0 and official RustDesk desktop 1.5.5 or later. Skip the internal 1.3.3 build. Keep the previous programs together with matching configuration, databases, identities, Agent certificates and every relay directory. Rolling back a migrated Kessoku database requires the complete pre-upgrade backup.

**Check preview deployments separately.** The 1.3.1 preview used a different configuration and pairing protocol. The supported upgrade path starts at the public 1.3.0 release and uses config/v4. Keep the preview installation intact, reconfigure a copy and test it before switching. Do not mount preview v5 files directly.

## Highlights

- Manage independent HBBR-only nodes with one-time pairing codes, health checks, metering, logs, draining and revocation. Each node needs a separate backup of its persistent directory.
- Desktop clients can keep WebSocket enabled, try WebRTC first and fall back to a relay. Test direct transport again on a new call after the network recovers.
- Match the controller and target separately or in either direction. Rules support cities, providers, ASNs and exclusions. Measurements on both legs can favor a third country. Availability and location inform selection when measurements are insufficient. Browsers continue to use approved static WSS relays.
- Kessoku administrators can review devices without signed-in users and inspect admission status. Compatibility mode prevents recognized blocked devices from registering again and receiving new calls. Stock clients may still initiate connections or transfers, and existing sessions may continue. Strict mode limits unmodified official clients and does not ensure isolation of standalone relay traffic or existing channels.

## Scope

Isolated LAN tests covered direct connection, fallback and redial using stock Linux and Windows 1.5.5. Windows reached WSS through a local bridge. Only macOS packages were inspected. Check public NAT and international paths on your own networks. An abrupt shutdown can leave a file audit without a closing receipt. Verify the received file on disk.

Replacing a busy HBBR container disconnects relayed sessions and may lose the last metering interval. Drain nodes one at a time and confirm no sessions remain. Use a single update mechanism per node.

## Moving a laptop between networks

Leave WebSocket and WebRTC on in both stock 1.5.5 desktop clients. Use the same HBBS and its correct public key. Clear any manual Relay and check global and per-peer forced Relay preferences. In the stock 1.5.5 test, using `/r` saved the per-peer “Always connect via relay” preference. Subsequent ordinary calls stayed on the Relay. Clear this peer preference to restore automatic selection.

First verify the ordinary WSS Relay, the first video frame and remote input behind a trusted HTTPS proxy. Set `STARRY_WEBRTC_SIGNAL=true` on HBBS only. Recreate HBBS and check startup logs. Remove the variable or set it to `false` and recreate HBBS to revert. The v4 YAML needs no new field.

Route `/ws/id` on the ID domain to HBBS port 21118. Route `/ws/relay` on each Relay domain to HBBR port 21119 on the same process as native port 21117. Preserve the path and WebSocket upgrade, replace forwarding headers and supply exactly one `X-Forwarded-Proto: https` and a verified client IP at the TLS terminator. Restrict backend access to the proxies listed in `websocket_signal.trusted_proxies`. Browsers continue to use explicit static mappings and the CSP allowlist.

Both peers need trusted desktop WSS and an eligible backup Relay. Existing authorization checks still apply. Forced Relay, older peers, missing offers and unconfirmed ingress keep their existing policies. The client prepares WebRTC and Relay in parallel and prefers a usable direct path within its time window. Restrictive networks can fall back to WSS automatically. After a network change, wait for registration and reconnect. A running session may be interrupted. With no suitable Relay a connection may fail. TURN counts as relayed traffic.

HBBS tracks attempts for at most 30 seconds. Limits are 32 per target, 128 per source and 2048 overall. Each direction permits up to 64 ICE candidates of up to 4096 bytes each. The `webrtc_*` metrics describe signalling, drops and expiry. Verify the actual path using client status, peer identity and traffic. A short Relay pair can be a standby connection.

## Centre and nodes

1. Quiesce writes. Back up configuration, HBBS data and identity, Agent instance and certificates, the Kessoku database and independent node data. Replace HBBS, HBBR, utilities and Agent as a set. Keep the static configuration, verify native, WSS, Mixed, logins and control identity, then move to Kessoku 3.1.0.
2. Start with the [Agent example](../../examples/control-agent/control-agent.yaml). Set `STARRY_FLEET_STATE_FILE=/root/fleet-v1.json` on HBBS. Give one instance exclusive write access to this persistent directory. Check the existing signing identity. Set `fleet_sync_enabled: true` at the top level of the matching Agent YAML. `config.write_enabled` can stay off. For the repository example, add the [Fleet Compose override](../../examples/control-agent/fleet.yaml). Recreate services and enable `fleet-enabled` on that Kessoku instance. The joint template uses `KESSOKU_FLEET_INSTANCE=local`. Check the instance UUID, certificates and applied revision.
3. Pair using the [independent node example](../../examples/fleet-node/compose.yaml). Supply the one-time code by file and empty it after success. Keep managed and static addresses disjoint. Check local features, applied revision, signed challenges, lease and session capacity. An online report alone cannot prove eligibility. The static pool remains an independent fallback.
4. With a country database, the first rule matching either endpoint wins. JP weights 3 and 1 use stable peer IP hashing. Repeated calls between the same endpoints retain affinity. SG priority follows list order. Leave the final country list empty. Quality uses the existing score, using server path latency when peer reports are missing and sessions and bandwidth to break ties. Missing databases produce a simulation warning and use the catch-all. Empty groups cannot grant membership. Transport, health and admission still apply.
5. After revocation check the applied revision and expiry of old leases. Established traffic may finish. Use a new code, explicit `STARRY_FLEET_REPAIR=1` and a fresh key for re-pairing. Verify the new generation, restore the intended rule membership, clear the code and remove the override. Restart requires fresh sync and proofs. Preserve revocation history and restore only coherent backups.

To roll back, turn off the new signalling first and verify ordinary paths. Drain nodes and stop issuing leases before disabling Fleet sync. Restore the pre-upgrade binaries, database, identities, certificates and configuration in an isolated copy. Verify public key, instance, permissions and live sessions. Operators manage public TLS separately from internal mTLS rotation. See [Fleet v1](../reference/FLEET-v1.md).
