# Control Agent

**English** | [简体中文](https://github.com/q1ngyang/rustdesk-server-starry/wiki/ZH-CN-Control-Agent)

`starry-control-agent` is an optional Linux management component for one local
Starry HBBS instance. Kessoku or another controller talks to the Agent over
HTTPS with mutual TLS and a scoped service JWT. Only the Agent talks to HBBS,
using the bounded loopback `STARRYCTL/1` protocol on `127.0.0.1:21115`.

The Agent is not an account API and is not required for the HBBS data plane.
Stopping it removes management access without disabling the last active HBBS
configuration.

## Security boundary

Every remote request requires both:

1. a client certificate chaining to `tls.ca_file` whose URI SAN exactly
   matches one configured `allowed_client_uri_sans` item; and
2. an EdDSA service JWT from the separate `service_jwt.jwks_file`, with maximum
   five-minute lifetime, expected issuer, `azp`, requested scope, and audience
   `urn:starry-control:<instance_id>`.

Connection JWT keys and service JWT keys are deliberately separate. The API
surface is fixed by [`contracts/control/v1/openapi.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/contracts/control/v1/openapi.yaml).
There is no arbitrary command, arbitrary path, Docker/systemd control, URL
fetch, shell, or raw `21115` proxy.

Keep the Agent listener on host loopback for a same-host controller or on a
firewall-restricted private management address. Never publish `21120` through
the public RustDesk or reverse-proxy listener.

## Linux installation

The Linux archive/container and `rustdesk-server-starry-control-agent` DEB
contain the Agent. The DEB installs but does not automatically enable its
systemd service. No Windows Agent artifact is published in v1.4.0 because the
atomic transaction implementation is release-supported only on Unix filesystems.

Start from [`config/control-agent.example.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/config/control-agent.example.yaml):

```yaml
version: 1
instance_id_file: /var/lib/rustdesk-server-starry/control-agent-instance-id
listen: 127.0.0.1:21120
local_control:
  address: 127.0.0.1:21115
  token_file: /etc/rustdesk-server-starry/local-control.token
config:
  write_enabled: false
  path: /etc/rustdesk-server-starry/managed/config.yaml
  backup_dir: /var/lib/rustdesk-server-starry/config-history
  max_bytes: 1048576
```

Install the server certificate/key, client CA, and service public JWKS at the
configured paths. The Agent service user needs read access to those files,
read/write access only to the managed config and state directory, and no
access to Docker socket or host service-control interfaces.

HBBS and the Agent must share one independent local-control token. The DEB
creates `/etc/rustdesk-server-starry/local-control.token` with mode `0600` and
configures HBBS through `STARRY_LOCAL_CONTROL_TOKEN_FILE`. For containers,
create `secrets/local-control.token` as 32–256 base64url characters, make it
readable only by the Agent numeric UID, and mount the same read-only file into
both services. An absent, broadly readable, malformed, or mismatched token
fails closed. The token is never accepted by the remote Control API.

For write-enabled atomic replacement, the existing managed config must be
owned by the Agent service UID and primary GID. Making a root-owned file merely
group-writable is insufficient: atomic rename creates a new inode, and the
least-privilege Agent deliberately refuses to start with writes enabled if it
cannot preserve the exact owner. The DEB sets the managed file to `rustdesk-starry:rustdesk-starry`
mode `0640`; a container bind mount must use the numeric UID/GID from its
Compose environment. The config must not be group/other-writable, and every
parent component must be a real, confined directory; each transaction binds
replacement to the parent device/inode observed with the source bytes.
The state root and its generated subdirectories must be Agent-owned mode
`0700`; durable JSON/YAML files are single-link regular files at mode `0600`.
TLS keys, the Agent YAML, and service JWKS remain
root-owned and read-only to the Agent.

For containers, use [`examples/control-agent/compose.yaml`](https://github.com/q1ngyang/rustdesk-server-starry/blob/main/examples/control-agent/compose.yaml).
The sidecar shares the HBBS network namespace solely so `127.0.0.1:21115`
remains local. It shares the Starry config volume read/write while HBBS mounts
the same volume read-only. The example Agent binds host loopback and starts in
read-only mode.

## Read-only commissioning

Leave `write_enabled: false` for initial deployment. The Agent authenticates
requests normally, advertises only read/simulation capabilities, and returns
404 for plan, apply, rollback, and runtime reload.

Verify in order:

1. no client certificate, wrong CA, and wrong URI SAN fail;
2. missing/expired/wrong audience, `azp`, or scope service JWT fails;
3. `GET /control/v1/capabilities`, `/status`, `/relays`, `/config/schema`, and
   `/config` return structured data; `/config` includes the exact managed UTF-8
   YAML and strong ETag but never dereferences secret-file references; each
   Relay entry reports the exact HBBR Starry version last observed through its
   WSS handshake, or `null` for a legacy or unprobed endpoint;
4. `POST /peers:verify` requires `starry.peer.verify`. With only `id` and `uuid`, HBBS matches the persisted ID and complete registration bytes exactly. Standard Base64 supports the official client's 32-byte value across restarts.
   Any activation field requires a complete `activation_epoch`, `activation_id` and `route_leases` set matching a live activation on this instance. Registration alone cannot prove a live route.
   Each certificate URI and service has 120 verification requests per minute, separate from management and Fleet sync. Wait the number of seconds in `Retry-After` on 429. Require a successful response with the expected `instance_id` and `registered` set to true.
5. `POST /allocations:simulate` returns a trace while repeated calls leave
   rotation/health/generation and production counters unchanged; and
6. the listener is unreachable from public networks and HBBS `21115` remains
   loopback-only.

For patch-v1.4.0, capability discovery includes `relay_quality: 1`,
`relay_active_probe: 1`, `relay_probe_protocol: 1`,
`relay_load_protocol: 1`, `fast_relay_authorization: 1`,
`profile_activation_lease: 1`, and `peer_registry: 2`.
The `/relays` response includes `quality`, `fast_relay`, and
`profile_activation` aggregate runtime objects. Each Relay reports explicit
probe/load capability versions, telemetry observation time/age/stale state,
and whether it is currently a quality candidate. Quality counters aggregate
the current `adaptive`/`eager` strategy, primary probes/accepts, expansions,
P2P cancellations, estimated attempts saved, expanded decisions/timeouts,
hysteresis/cache hits, and accepted, duplicate, stage-mismatched, late,
invalid, and binding-mismatched reports without exposing full client IPs,
allocation/session UUIDs, stage tokens, nonces, or raw reports. Fast
Relay counters identify issuance, exact retry reuse, delivery, and fail-closed
reasons; they never include a token, session UUID, or signed authorization.
Profile activation counters identify lease/ACK/renewal/deactivation/cleanup,
stale, rate, TTL, and bounded-capacity outcomes; they never include a peer ID,
UUID, public key, activation ID, or route lease.
Kessoku should gate its FastCompat controls on the capability and the schema v4
digest, then use the same validate/plan/apply/audit transaction as every other
configuration change.

Kessoku should separately gate Profile switching on
`profile_activation_lease: 1`. It must retain leases by HBBS `instance.id` and
use `/peers:verify` against each issuing instance; a lease is never
cluster-wide. See the
[Profile Activation Lease v1 contract](../../reference/PROFILE-ACTIVATION-LEASE-v1.md).

Each response includes `X-Request-ID`; a valid W3C `traceparent` is retained in
durable audit records for mutations. Do not send a raw user connection token
or a Fast Relay signed grant to this API.

## Device admission

Set `peer_access_enabled: true` at the top level of the Agent YAML and restart the Agent
only on instances that require this permission. It defaults to off and is independent of
`config.write_enabled`, Fleet sync and identity verification. Expect `capabilities.peer_access = 1`
only when HBBS also supports local `peer.access`. Keep mTLS, the issuer, the authorized party
and the instance audience. Use the actual administrator as `act.sub` in a short-lived service
JWT scoped to `starry.peer.access`. Reporting services retain only `starry.peer.verify`.

Send exactly `{"id":"123456789","uuid":"AQIDBA==","blocked":true}` to
`POST /control/v1/peers:access`, replacing the sample values with the full registration.
Send false to undo. Confirm the instance ID, `registered=true` and the requested blocked value.
A mismatch returns two false values and changes nothing. Retries are idempotent. Restoring
the registry restores its policy. Disabling the API leaves the policy in force.

HBBS invalidates the signalling route and denies registration, renewal, lookup and new relay
allocation for a blocked target. Registry verification remains available for administration.
Active leases cannot override admission. Separate anonymous dial sockets carry only the target
ID, so outbound calls from such a source cannot reliably be denied. Never infer identity from
a shared IP. Existing direct and relay data streams remain open. Older HBBS builds do not
enforce this policy after rollback.

### Query readiness on each instance

Keep `peer_registry=2` and `peer_access=1`. Require both `peer_access_state=1` and
`peer_access_scope=1` before using the new endpoint. Use mTLS and a separate JWT
scope `starry.peer.read` with the existing audience and actor checks. The read,
reporting and management rate limits are separate. The access scope does not grant reads.

```http
POST /control/v1/peers:state
Content-Type: application/json

{"instance_id":"49adbe35-d252-48ce-b0e4-63ca693ec4f7","id":"123456789","uuid":"AQIDBA=="}
```

Supply the complete registration as canonical padded standard Base64. A different instance
returns 403. Extra and missing fields return 400. The Agent verifies the instance and passes
only ID and registration to local `peer.state`. Reads never refresh the route. A released
device may still be waiting to register again.

```json
{
  "instance_id": "49adbe35-d252-48ce-b0e4-63ca693ec4f7",
  "registered": true, "blocked": false, "ready": false,
  "state": "awaiting_registration", "transport": "none",
  "enforcement": {
    "mode": "compat", "registration": "deny_when_blocked",
    "target": "deny_when_blocked", "bound_source": "deny_when_blocked",
    "verified_source": "unavailable", "unidentified_source": "compat",
    "existing_sessions": "unaffected"
  }
}
```

| state | Meaning |
| --- | --- |
| unregistered | No exact match. The policy of any other identity stays private |
| blocked | Access denied. Ordinary registry verification can still match |
| awaiting_registration | Access restored. RegisterPeer requests a fresh RegisterPk. The marker survives retries and restarts |
| ready | A current signalling route exists, with transport websocket or native. Authentication, pairing and first frame can still fail |
| offline | A matching registration has no fresh route. All states except ready have transport none |

Confirm the write on each instance. Poll the relevant instance for `ready=true` and back
off on 429. Report unsupported, inconsistent or unavailable instances separately. Do not
assume a fixed recovery delay.

### Optional source proof

Leave `STARRY_SOURCE_POLICY_FILE` unset on HBBS for default compatibility. A reused
registration socket is bound to the current connection and generation only. UDP registration,
IP, account tokens, names, claimed IDs and pairing UUIDs cannot identify an independent caller.

To opt in, set the variable to a read-only JSON file on a separate instance and restart HBBS.
Verify each device out of band and provision a unique Ed25519 verification key alongside
its ID and full registration. Keep the private key on the device. Replace the placeholder
below. Invalid files, empty lists, duplicate IDs or duplicate keys prevent startup.

```json
{"mode":"compat","devices":[{"id":"123456789","uuid":"AQIDBA==","public_key":"<standard Base64 of 32-byte Ed25519 public key>"}]}
```

1. With `peer_source_proof=1`, send an empty PeerSource in the RendezvousMessage oneof,
   tag 106, over server-authenticated WSS or Secure TCP. HBBS returns a random 32-byte
   challenge in field 1.
2. On the same socket within 15 seconds, leave field 1 empty and send ID in field 2,
   a 64-byte detached signature in field 3 and the exact serialized RendezvousMessage in
   field 4. Sign ASCII `starry-source-v1`, one zero byte, the challenge and the raw message
   concatenated in order. Sign each PunchHoleRequest or RequestRelay separately. A reused
   registration must match. Challenges are single-use. Failed proof cannot fall back on the
   same socket. Existing authorization and lease checks still apply.
3. In `compat`, a pinned device has `verified_source=deny_when_blocked`. A new anonymous
   connection remains possible. This mode cannot guarantee two-way isolation.
4. Only explicit `strict` advertises `peer_source_strict=1` and rejects all new HBBS calls
   and relay requests without proof. Stock 1.5.5, 1.4.9 and WebClient cannot initiate calls
   or file transfers and may display a generic connection error. Test with a proof-capable
   client such as a future Akari build first. Remove revoked bindings and restart. Removing
   the variable and restarting restores compatibility without clearing database denials.

HBBS cannot enforce this policy on standalone HBBR pairing, established direct or relayed
data sessions or direct IP access. Further client and relay admission support is required.

## Enabling configuration writes

Only set `write_enabled: true` after staging apply/rollback and outage recovery
have passed on the target filesystem. A normal change uses:

1. `GET /config` and retain the strong ETag over exact disk bytes;
2. `POST /config:validate` with the YAML candidate;
3. `POST /config:plan` with `If-Match`; review risk, changes, digest, instance,
   generation, and expiry;
4. `POST /config:apply` with the same `If-Match`, candidate digest, plan ID,
   and a unique 16–128 byte `Idempotency-Key`; and
5. poll `GET /operations/{id}` until `succeeded`, then compare its activation
   acknowledgement to `GET /config` and `/status`.

Every JSON Pointer at `/relay_quality` or below it is classified as at least
`medium`, including enabling/disabling the feature, changing strategy or
thresholds, and replacing/removing the whole object. Authentication mode and
other higher-risk changes retain their existing `high`/`critical` precedence.

The Agent rejects concurrent/stale plans and external disk drift. An
idempotency key can replay only the exact same mutation. A successful apply is
reported only after atomic disk replacement and HBBS acknowledgment of source
digest, effective digest, generation, and every required subsystem.
Terminal operation, idempotency, audit, and recovery records expire after 24
hours and are additionally constrained by count and a 256 MiB aggregate state
budget. Pending/running/manual-intervention records are never pruned
automatically; a full protected store fails closed until an operator
reconciles it.

Each rollback creates a new audited transaction. The Agent keeps configuration
history separately, up to 100 revisions or 128 MiB. When a write exceeds either
limit it prunes the oldest entries first. It protects the newest two entries,
the newest match for the active file, and the most recent distinct alternative
when available. Multiple revisions can contain identical bytes. Refresh
`/config/history` before choosing a target because older IDs can expire.
Keep a separate backup for long-term recovery.

On Unix, SIGTERM stops admission and waits for accepted work to finish. HTTP
202 reports acceptance of an apply or rollback. Request draining and transaction
completion share one 25-second deadline. Stop management writes first, keep
HBBS running until the Agent exits, and reconcile any unresolved operations
after a timeout or forced exit. The Agent writes `Starry Control Agent ready`
at startup and `Starry Control Agent drained` on graceful shutdown to stderr
without instance names, addresses, or request details. The Agent never applies
`restart_required` plans or invokes Docker or systemd.

## Recovery runbook

Alert on any operation in `rolled_back`, `failed`, or
`manual_intervention_required`, on runtime/disk drift, and on Agent audit/state
persistence errors.

For an ordinary automatic rollback, verify that disk ETag and HBBS source
digest again match the pre-operation values before retrying with a new plan and
idempotency key. For `manual_intervention_required`:

1. disable/stop the Agent or return its config to read-only;
2. preserve `config-history/operations`, `audit`, `recovery`, `revisions`, and
   `idempotency` as incident evidence;
3. compare the managed file's exact bytes/owner/mode and the local HBBS runtime
   generation/digests with the operation recovery manifest;
4. restore the reviewed last-known-good bytes and perform a local acknowledged
   reload; and
5. restart the Agent only after disk/runtime consistency is proven.

Never delete the state directory merely to clear the block; doing so discards
the evidence needed to know which bytes and runtime were active.
