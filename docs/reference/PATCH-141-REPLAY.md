# Isolated 1.4.1 verification

[简体中文](PATCH-141-REPLAY.zh-CN.md) · [Interfaces and rollback](../releases/RELEASE-NOTES-patch-v1.4.1.md) · [Individual observations](../releases/patch-v1.4.1-linux-amd64.json) · [C01–C03](../../contracts/patch/v1/compatibility.json)

## Local development binaries for S6

The archived run below used the host GNU compiler. Rebuilding it on a newer host can require glibc symbols missing from older systems. For handoff use the x86_64-unknown-linux-musl target also used by CI. Prepare the Rust 1.97.1 target standard library, musl-gcc, readelf, Python 3.11+ and offline dependencies. Verify the replayed source, then use its disposable copy on the development volume. The output directory must be new. Keep the old archive and release status unchanged. These hashes identify local files only.

```bash
bash scripts/build_amd64_dev.sh "$W/new" "$W/amd64-dev"
(cd "$W/amd64-dev" && sha256sum -c SHA256SUMS)
```

For a reproducible offline build, use the same compiler, target, linker and locked dependency bundle. Configure Cargo source replacement for the extracted vendor directory. Set `STARRY_VENDOR_DIR` to this directory on the development volume and unset `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` before running the command above. The script verifies Cargo's resolved sources and maps local paths to stable labels in the binaries. Repeat with fresh source, vendor and target directories and compare all four SHA-256 values. Omit the variable for a regular development build.

## Inputs

From the unpacked group root, run the following checks. They verify local consistency including the failed call. The digest list is unsigned.

```bash
sha256sum -c SHA256SUMS
python3 source/scripts/check_patch_evidence.py .
```

Commit `d5fd3b8` proposed the examples before implementation `87adae0`. See the observations for binary and generated source hashes, the official client manifest and the isolated Kessoku resource manifest digest. Set U to an existing read-only RustDesk Server checkout with the old submodule available for the 1.4.0 control only. Set D to a read-only rustdesk/rustdesk checkout containing the pinned workspace revision. Set P to protos/rendezvous.proto from official 1.5.5 client hbb_common `4aa4ed26519b15ede45ca3fa5b955c687b4cd3ae`. The test verifies the client file digest before comparing generated fields. Keep the existing development volume cache settings. Use CI Rust 1.97.1, the Linux build dependencies, Python 3.11+, OpenSSL, libsodium, socat and iproute2. Cache test dependencies in advance. Use disposable lab data only.

Run in Bash from the Starry root. The isolated network has no external egress. Rust tests need a non-loopback interface. A private resolver configuration avoids waiting on external DNS. With a dead route, resolution of relay.example.test initially delayed the authentication fixture beyond its listener deadline. The same test passed after changing the test namespace. The two overlay applications produced 229 identical files. Compare before building because upstream build.rs updates the time in src/version.rs. Record actual hashes for each rebuild.

```bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
: "${DEV_TEMP_BASE:?}" "${TMPDIR:?}" "${CARGO_TARGET_DIR:?}" "${U:?}" "${P:?}" "${D:?}"
mountpoint -q /mnt/dev-temp
test "$(git rev-parse '1.1.16-patch-v1.4.0^{commit}')" = 622e78431ed954ea1cc83174cd7132748861999d
python3 scripts/check_contracts.py
python3 scripts/check_workflows.py
python3 scripts/check_docs.py
python3 -m unittest discover -s scripts -p test_docs.py
python3 scripts/test_overlay_replay.py "$U" "$P" "$D"
W=$(mktemp -d "$DEV_TEMP_BASE/build/projects/starry141.XXXXXXXX")
chmod 700 "$W"
mkdir "$W/tag"
git archive 622e78431ed954ea1cc83174cd7132748861999d | tar xf - -C "$W/tag"
for group in old new; do
  T="$W/$group"
  mkdir -p "$T/libs/hbb_common" "$W/$group-bin"
  git -C "$U" archive 73523b31cfd25d77dee862e6fc9f5e1fb5e485ef | tar xf - -C "$T"
  if [ "$group" = old ]; then
    src="$W/tag"
    git -C "$U/libs/hbb_common" archive 83419b6549636ee39dacef7776c473f5802e08d6 | tar xf - -C "$T/libs/hbb_common"
  else
    src=$PWD
    pin=4b066b1fbaa8d5d6f9b53cb1e5b25e484f229da1
    git -C "$D" archive "$pin:libs/hbb_common" | tar xf - -C "$T/libs/hbb_common"
    git -C "$D" show "$pin:LICENCE" > "$T/libs/hbb_common/LICENCE"
  fi
  python3 "$src/scripts/apply_overlay.py" "$T"
  (cd "$T" && cargo build --locked --release --bins -j 4)
  cp "$CARGO_TARGET_DIR"/release/{hbbs,hbbr,rustdesk-utils,starry-control-agent} "$W/$group-bin/"
  sha256sum "$W/$group-bin/"*
done
B="$W/new-bin"
H="$W/old-bin/hbbr"
python3 scripts/test_identity.py "$B/rustdesk-utils"
printf 'nameserver 127.0.0.1\noptions attempts:1 timeout:1\n' > "$W/resolv.local"

starry_test_net() {
  sudo unshare -mn -- bash -ec '
    mount --make-rprivate /
    mount --bind "$1" /etc/resolv.conf
    ip link set lo up
    for n in 33 34 35; do ip addr add 192.0.2.$n/32 dev lo; done
    if [ "$2" = rust ]; then
      ip link add qa0 type veth peer name qa1
      ip addr add 10.42.77.1/24 dev qa0
      ip link set qa1 up
      ip link set qa0 up
      ip route add default dev qa0
      ulimit -n 8192
    fi
    shift 2
    exec setpriv --reuid "$SUDO_UID" --regid "$SUDO_GID" --clear-groups -- "$@"
  ' sh "$W/resolv.local" "$1" env HOME="$HOME" PATH="$PATH" TMPDIR="$TMPDIR" \
    CARGO_TARGET_DIR="$CARGO_TARGET_DIR" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
    RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_NET_OFFLINE=true \
    PYTHONDONTWRITEBYTECODE=1 "${@:2}"
}
(cd "$T" && starry_test_net rust cargo test --locked --lib --tests -j 4 --no-fail-fast)
(cd "$T" && starry_test_net rust cargo test --locked --test websocket_signal -- \
  --ignored --skip two_relay_observation --test-threads=1)
(cd "$T" && cargo test --locked --test websocket_signal --no-run --message-format=json) > "$W/artifacts"
ws=$(python3 -c 'import json,sys;print(next(t["executable"] for t in map(json.loads,sys.stdin) if t.get("executable") and t["target"]["name"]=="websocket_signal"))' < "$W/artifacts")
starry_test_net wire python3 scripts/test_native_punch.py "$B/hbbs"
starry_test_net wire python3 scripts/test_two_relays.py "$B" "$ws" "$W/two"
for old in hbbs hbbr; do
  mkdir "$W/mix-$old"
  for name in hbbs hbbr; do
    bin="$B/$name"
    if [ "$old" = "$name" ]; then bin="$W/old-bin/$name"; fi
    ln -s "$bin" "$W/mix-$old/$name"
  done
  starry_test_net wire env STARRY_TEST_LEGACY_TELEMETRY=1 python3 scripts/test_two_relays.py \
    "$W/mix-$old" "$ws" "$W/two-old-$old"
done
starry_fleet_case() {
  starry_test_net wire python3 scripts/test_fleet_node.py "$@"
}
starry_fleet_case "$H" --closing --supervised --baseline
for flag in bad-ack revoked conflict offline stale crash legacy busy; do
  starry_fleet_case "$B/hbbr" --closing --supervised "--$flag"
done
for flag in closing recovery accounting operations; do
  starry_fleet_case "$B/hbbr" "--$flag"
done
starry_fleet_case "$B/hbbr" --binding
for flag in light reply-address reply-features management; do
  starry_fleet_case "$B/hbbr" --binding "--$flag"
done
starry_fleet_case "$B/hbbr" --binding --management --stopped-rebuild --final
starry_fleet_case "$B/hbbr" --binding --management --persist-failure --final
starry_fleet_case "$B/hbbr" --binding --operations --final
starry_fleet_case "$B/hbbr" --binding --operations --final --switch "$H"
for binary in "$H" "$B/hbbr"; do
  starry_test_net wire python3 scripts/measure_fleet_idle.py "$binary" 65
done
```

The two-relay output directories contain private test material and raw observations. Retain only sanitized results after retiring the lab. The local HTTPS fixture verifies signatures and models idempotent confirmation. Kessoku ingestion needs its own test.

## S01 Probe and desktop verification

Run old and new HBBS separately in a dedicated center container. Obtain TEST_CENTER_PID and BRIDGE_IP from that test container. Check ownership and the assigned bridge IPv4 before running. A local route on dev lo is expected for a host's own bridge address. Never substitute 127.0.0.1. S6 is a read-only source root. Expect exit 1 on the baseline and 0 on the candidate.

```bash
test -n "$TEST_CENTER_PID" && test "$TEST_CENTER_PID" -gt 1
sudo nsenter -t "$TEST_CENTER_PID" -n -- ip route get "$BRIDGE_IP"
sudo nsenter -t "$TEST_CENTER_PID" -n -- /usr/bin/python3 -B - "$BRIDGE_IP" \
  < "$S6/tests/integration/nat-interop.py"
```

| Check | Baseline or control | Candidate |
| --- | --- | --- |
| NAT | TCP passed, UDP timed out at 1.5 s | Both returned their actual source port |
| Wire | Missing fields, zero, one-sided, out-of-range and unobserved ports | Disabled and forced paths, wrong license, old revision, duplicate, expiry, remap and reprobe asserted |
| Rust | Initial namespace failure retained | 181 default cases and 3 explicit tests including 1000 WS, WebRTC lifetime and two relays passed |
| Supervised exit | No final pending record | 21 fixture variants passed, including a 360536-byte retry |
| Static | Either legacy component omits the meter | Two real HBBRs drained, recovered, lost WSS, went down and restarted with a new epoch |

### Official clients

1. Use unchanged Linux 1.5.5 desktops. Place A and B behind distinct one-to-one private egress gateways. Allow peer UDP. For the UDP group block only peer TCP while preserving access to HBBS and HBBR. Disable WebSocket and WebRTC, enable UDP punching and start without forced routing or relay overrides. C and D disable traditional UDP punching. G, H and J use trusted WSS with WebRTC and isolated STUN.
2. Dial both ways. Display red on the target, click the input region after a visible frame, type a fresh random challenge and verify an exact match on the target before turning green. Verify green on the controller. Record the official client's final selection, sample both sockets using `ss -un`, compare reciprocal ports, then compare peer traffic, HBBR pairing and forwarded traffic. Export only ports and aggregates. TCP won the unrestricted race and still worked when UDP probing and peer UDP were blocked.
3. Compare dual trusted WSS with peer traffic allowed and with only trusted 443 available. Exercise J to C, D to J and explicit force separately. Record offer, answer and ICE in both directions. The direct WSS case saw one offer, one answer and four candidate transfers on each observed leg. WebRTC won and the spare relay pair closed. The restricted case used WebSocket relay. Mixed pairs used WebSocket or native Relay on the controller.
4. Provide a real logged-in Linux seat0 for file transfer. The initial container without a console failed. A user-mode NAT sample chose Relay. Both are excluded from UDP file evidence. Give the guest a third isolated egress and block peer TCP. Use one official file window to send 262144 bytes and receive 196608 bytes of new random data. Run `sha256sum from-guest.bin to-guest.bin` at both ends. Ports 53649 and 55412 carried UDP. Both file hashes matched on both machines.

### S02 Phase and failure samples

Each result key contains a scenario followed by controller and target aliases. auto allows both candidates, one enables one side, ports samples both sockets and nopeerudp blocks the path. Peer byte counts sum outbound network bytes in a steady interval. HBBR network bytes include background probes. paired counts completed pairings, including standby paths. WebSocket denotes a WSS relay selected by the controller.

Track the target registration source port inside the test namespace. Refresh a four-second return window on outbound UDP to 21116. Only short mode drops inbound traffic from that port outside the window. Stable mode counts without dropping. Dial immediately and after six to ten seconds. Record elapsed time. Drop one small heartbeat response for lost and one target punch response for reply. Verify one drop each. Later A to B tests retained the earlier per-device /r preference, marked saved_relay_preference. Use B to A and fresh preferences as automatic controls.

30 of 31 calls produced a frame and verified input. Eight used traditional UDP, eight TCP, one WebRTC, seven WebSocket and six native Relay. In late-ba the dial started 7143 ms after the heartbeat. Four return packets expired. HBBS offered UDP twice and TCP four times, then received two TCP answers. There was no UDP answer, pairing or frame. Peer TCP was also blocked. Immediate post-heartbeat, stable late and single-loss retry cases used UDP. With TCP restored both short-window late calls used TCP. No evidence established stale-generation dispatch. Keep client preferences, leases and response expiry intact. Public two-center comparisons and external ICE attribution remain open.

## S05, S03, S04 and outstanding gates

- Read status and relays via the trusted Agent before stopping the only static HBBR, 16 seconds after stopping it and 16 seconds after restart. HBBS and control remained available. Both static paths changed from true to false to true, with PATH_FAILED, empty eligibility and a null meter during failure. Both legacy permutations retained routing without invented counters.
- Local HTTPS tests exercised lightweight, full and custom profiles. Cases include a lost initial response, mismatched address, excess privileges, capacity, expired lease, busy stop/restart refusal and an intentionally stopped worker across a supervisor rebuild. Lightweight forwarded 4096 bytes. Mixed forwarding worked in both directions. The limited transfer carried 262144 bytes. Public paths and adding two independent hosts remain open.
- Normal supervision recorded the old process totals. The first reply was lost, the second had a different byte count and the third matched. The fixture credited once. Other cases covered offline replay interrupted by forced termination, stale state, 403, 409, legacy receivers and forced exit before persistence. This simulated process loss without a physical power interruption. Approved distinct binaries changed from 1.4.1 to 1.4.0 and back with three process instances and two acknowledged closures. Immediately before each drain, one frame was forwarded. Both retired workers had 4098 bytes each on RX and TX. An empty directory occupied the outbox path in a separate run. The stop request failed with a durable FINAL_PERSIST_FAILED receipt and the same worker remained in place. The image digest was a fixture claim. No automated image updater ran. With K03/K04, retest lost responses after database commit, conflicting samples, duplicate sequence, stale replicas, reconnection, revocation, restart, billing date changes and mutually exclusive sources.
- The 65-second baseline and candidate direct runs sent 3 and 4 reports and wrote 24576 and 32768 process bytes respectively, averaging 8 KiB per report. Candidate RSS moved from 8508 to 7896 KiB with about 0.015% of one CPU. Sampling resolution and heartbeat jitter limit this measurement. The three 60-minute trials and 24-hour A23 soak remain open.
- No physical cross-host result was obtained. S6 A13, A22, A23, A26–A28 and final A25, Kessoku durable ingestion and display, and full restoration still require evidence. Keep release locks intact. Use the linked candidate rollback instructions.
