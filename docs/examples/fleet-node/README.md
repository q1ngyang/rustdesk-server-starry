# Managed standalone HBBR

[简体中文](README.zh-CN.md) · Starry 1.1.16-patch-v1.4.0 and Kessoku 3.1.0

## Pair the relay

Enable Fleet on the intended centre and grant its Agent the separate `starry.fleet.sync` scope. Remove conflicting static entries before enrolling a relay. Keep each node under one centre. Never mount the centre private key, control certificates or a Docker socket here.

Copy `examples/fleet-node/` to a private location on the Linux relay host. Copy `.env.example` to `.env` and set the verified local image and the Kessoku HTTPS origin, such as `https://api.example.com`. Omit paths and credentials. Choose local capabilities with `STARRY_FLEET_ALLOW`. Prepare networking before requesting a one-time pairing code in Kessoku.

- Publish TCP 21117 for native connections. A native IP-only node needs no public certificate.
- For WSS, proxy the exact `/ws/relay` path from your TLS site to `127.0.0.1:21119` with WebSocket upgrade support and appropriate timeouts. Keep 21119 private. HBBS and clients must trust the WSS certificate. Both transports must reach this same HBBR.
- The node reports outbound over HTTPS. Use system trust, or provide a read-only test CA in a single PEM file named by `STARRY_FLEET_CA_FILE`. Keep server certificate verification enabled.

Use a new directory in Bash. Keep existing `pair.code` or data from other instances separate.

```bash
umask 077
mkdir -p data
read -rsp 'Fleet code ' code && printf '%s\n' "$code" > pair.code
unset code
printf '\n'
docker compose config --quiet
docker compose up -d --pull never
docker compose logs --tail 80 hbbr
```

After binding, run `: > pair.code` on the host to keep the empty mount. New sessions require successful checks, centre synchronization and a positive active lease. HTTP 403 closes admission immediately. A disconnected node stops accepting new pairs within 90 seconds of sending the last granted report. Existing sessions continue. Resolve any failed capabilities or routing issues before re-pairing.

For a standalone binary set the same environment variables, supply `STARRY_PAIR_CODE_FILE` and run `hbbr` from a stable working directory. The node uses `.starry-fleet` under this directory, or `STARRY_FLEET_DIR` if set. Use a private 0700 directory or allow the node to create it inside an existing parent. The Compose example persists it at `data/.starry-fleet`. Protect the node key, counter and command journal. Never run clones. Re-pair if a restored stale counter is rejected.

For explicit re-pairing, revoke the old generation in Kessoku first and verify that new assignments have stopped. Mount a newer code for the same centre and node, set `STARRY_FLEET_REPAIR=1`, then recreate the service. A fresh key is generated. Subsequent restarts with that same generation or an empty code retain the new identity. Clear the file and restore `STARRY_FLEET_REPAIR=0` after binding. Changing the API origin requires a separate migration.

## Local authorization

Select mandatory `native` and `metrics`. Select `wss` only with the reverse proxy ready. Explicitly authorize optional features in Kessoku and the comma-separated `STARRY_FLEET_ALLOW` setting. Unavailable capabilities fail enrolment.

| Option | Scope |
| --- | --- |
| `drain` | Drain, resume and maintenance windows. Reopening still requires a valid lease |
| `limits` | Session capacity, total Mbps and per-session Mbps. Remote limits use 1,000,000 bits per second per Mbps. Counters cover actual relayed payload bytes, excluding transport overhead |
| `system` | Linux CPU, memory and disk usage for the state filesystem, subject to container visibility |
| `logs` | Locally generated, structured status snapshots. Five memory chunks of 8192 bytes each, up to 24 hours and 200 lines per receipt. Cleared on restart. Configure host log retention separately, as Compose caps container log size and count only |
| `service` | A persistent Linux supervisor starts, stops and restarts the relay worker. Stop and restart require zero sessions. The console cannot start a stopped supervisor |
| `upgrade` | A locally approved Linux worker of a compatible version. Requires the `drain` feature, an explicit drain, zero active sessions and a local allowlist |

## Optional worker upgrades

Verify binary provenance and SHA-256 through an independent trusted channel. Place the approved executable in `approved/hbbr-1.1.16-patch-v1.4.0`. Map each approved version to its 64-character lowercase SHA-256 in `approved/approved.json`. Use root or service-user ownership and no group or world write access. Never auto-approve an unverified download.

```json
{"1.1.16-patch-v1.4.0":"<replace-with-verified-sha256>"}
```

Grant `upgrade,drain` as needed. Use `docker compose -f compose.yaml -f upgrades.yaml` for all Compose operations on this node. For a standalone binary set `STARRY_FLEET_RELEASES` to the absolute local directory. A version number selects an allowlisted executable. The supervisor checks its digest, startup, listeners and reported version. On startup failure or a version mismatch, it attempts to restore the preceding worker and leaves the relay drained. Keep the preceding file and allowlist entry. Inspect the actual version and failed receipt before resuming. Upgrade the supervisor through local deployment tooling.

## Local checks

From the Git root, use a built Linux HBBR, Python 3.11 or newer, OpenSSL, libsodium and a development-disk `TMPDIR`. The management test copies the binary into this temporary directory. These tests use real HBBR processes with an HTTPS fixture. Run separate acceptance with Kessoku, the WSS proxy and official clients.

```bash
python3 -B scripts/test_fleet_node.py "$HBBR"
python3 -B scripts/test_fleet_node.py "$HBBR" --accounting
python3 -B scripts/test_fleet_node.py "$HBBR" --management
python3 -B scripts/test_fleet_node.py "$HBBR" --recovery
```
