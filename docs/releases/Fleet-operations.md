# Fleet operations extension 1

Use an isolated centre. SERVICE_HEADER is a private file containing the short-lived service Authorization header. Keep the existing mTLS certificate, instance and service scopes.

```sh
python3 -m json.tool contracts/control/v2/examples/operations.json
for resource in operations/capabilities relays; do
  curl --fail-with-body --cacert "$CA" --cert "$CERT" --key "$KEY" --header "@$SERVICE_HEADER" "$AGENT/control/v2/fleet/$resource" || break
done
python3 -B scripts/test_fleet_node.py "$HBBR" --operations
```

GET /control/v2/fleet/operations/capabilities requires starry.control.read. For relay_inventory 1 use GET /control/v2/fleet/relays with starry.relay.read. Retain the existing workflow for A3 and legacy centres. Match the centre, revision and unique node_id plus generation against a fresh heartbeat. A stale, ambiguous or revoked record stays unknown. Static rows have no member ID. Use observed_at for HBBS probes and effective admission, timestamp and sample.process_id plus sequence for signed worker readings. Keep static traffic out of usage totals. HBBS connection auth remains independent.

Start with the unchanged POST /api/fleet/v1/report and offer X-Starry-Fleet-Ops: 1. Only a successful same-origin HTTPS reply echoing that header enables POST /api/fleet/v2/report on the next exchange. Use Ed25519 over ASCII starry-fleet/v2/report, one LF and the exact body. X-Starry-Signature contains standard base64. Preserve the 65536-byte bound, 90-second clock tolerance, persistent increasing counter, public key, generation, reply and lease rules. Only v1 can pair. Add top-level operations only in v2 and keep echoing the header. A missing echo or v2 HTTP 404 or 405 returns the next request to v1 with a new counter. HTTP 403 closes admission. Timeouts, server errors and invalid responses cannot extend leases.

## Installation

Use compose.yaml with external-image.yaml for explicit external_image mode. External ownership does not identify Watchtower. Omit upgrade and the package mount. Check capacity and strict routing groups, drain, confirm zero sessions on a fresh sample, and run a label-filtered update in an exclusive maintenance window. Preserve data and the emptied pair.code file. Keep Docker access confined to the independent image updater. Restore the previous verified image on failure.

Use upgrades.yaml instead for approved_worker. Both centre and local grants must include drain and upgrade. Exclude this container from automatic image maintenance. Mount approved read-only. Use an approved.json map from version to lowercase SHA-256 and executable hbbr-VERSION files for the local ELF platform. Use root or service ownership without group or world write access. Retain the previous package and allowlist entry. Never modify a live package in place. Explicit none disables worker upgrades. Linux installations already allowing upgrade retain the original backend when unset.

supervisor_version identifies the reporter. A standalone hbbr performs both roles. Only online workers provide worker_version and process_id. selected_release is installed or the verified package version. Only provide STARRY_FLEET_IMAGE_DIGEST for a locally verified deployment digest in sha256: format followed by 64 lowercase hex characters. Clear it if the updater cannot refresh it.

## Execution and recovery

The example contains fragments. Give upgrade_check and upgrade distinct UUIDs. Only send id, action, state, expires_at and version. A check records deduplication and receipt state without changing admission or executing a package. Check the whole batch before draining. Refresh each check before execution. operations.receipt.valid_until is a Unix timestamp at most 60 seconds ahead. Bind checks to the generation, worker and target. Recheck both files before switching, including in legacy mode. Preserve the top-level receipt and use operations.receipt for generation and process IDs.

Handle INVALID_CHECK, INVALID_VERSION and ACTION_NOT_ALLOWED before scheduling. Fix local manifest, package, permissions, platform, digest or ROLLBACK_UNAVAILABLE errors locally. CHECK_REQUIRED needs a fresh check. DRAIN_REQUIRED and ACTIVE_SESSIONS block switching. WORKER_ROLLED_BACK restores the previous executable on startup or version mismatch. ROLLBACK_FAILED needs local intervention. INTERRUPTED preserves a reserved command across a crash. A restart invalidates checks, verifies the selected digest and falls back under drain to the previous valid package or the installed executable. Inspect recovery and confirm the new process, target version, fresh signed sample, centre revision, admission and real transfer before moving on. Retain the existing revocation checks.

## Metering during external image replacement

On Linux, use an explicitly configured `STARRY_FLEET_UPGRADE_BACKEND=external_image` with a standalone managed hbbr. Drain the relay, wait for the centre to confirm zero sessions and keep the same private data volume. Use a normal shutdown signal and the example’s 30-second grace period. Replacing a container still interrupts any active connection.

After forwarding stops, a process with traffic saves its identity, process ID, running version, sequence and cumulative byte counts in `closing.json`. It sends a signed v1 report with a three-second network timeout. This last online observation has zero sessions and a temporary drain flag. Its reply cannot grant admission, run commands or change the local drain setting. If confirmation is missing, the next process sends the same sample with a fresh request counter and timestamp before reporting its own status. Each process must obtain its own admission lease.

For `Fleet final sample pending`, check connectivity, certificates, clock, volume access and generation. Admission stays closed while confirmation is pending. Re-pairing supersedes the old generation. Never transfer or edit the outbox by hand. Earlier images, forced termination, storage loss or a downgrade to a build without replay support can leave gaps. Count observed traffic only. Run `python3 -B scripts/test_fleet_node.py "$HBBR" --closing` in an isolated network to test recovery after a lost reply.
