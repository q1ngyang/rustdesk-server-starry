#!/usr/bin/env python3
"""Exercise a real isolated hbbr with a local HTTPS Fleet v1 protocol fixture.

Linux only. Requires OpenSSL and libsodium. Does not contact Kessoku, and must
not be counted as end-to-end production control-plane acceptance.
"""
import base64
import ctypes
import ctypes.util
import http.server
import hashlib
import shutil
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import uuid


def b64(data):
    return base64.b64encode(data).decode()


def verify(key, signature, data):
    sodium = ctypes.CDLL(ctypes.util.find_library("sodium"))
    assert len(key) == 32 and len(signature) == 64
    assert sodium.crypto_sign_verify_detached(signature, data, ctypes.c_ulonglong(len(data)), key) == 0


def reserve():
    for _ in range(20):
        with socket.socket() as a, socket.socket() as b:
            a.bind(("127.0.0.1", 0))
            p = a.getsockname()[1]
            try:
                b.bind(("127.0.0.1", p + 2))
            except OSError:
                continue
            return p
    raise RuntimeError("no test ports available")


def read_exact(s, size):
    out = bytearray()
    while len(out) < size:
        data = s.recv(size - len(out))
        if not data:
            raise EOFError
        out.extend(data)
    return bytes(out)


def native(data):
    header = len(data) << 2
    if header < 256:
        return bytes([header]) + data
    return (header | 1).to_bytes(2, "little") + data


def ws(data):
    mask = secrets.token_bytes(4)
    header = bytes([0x82, len(data) | 128]) if len(data) < 126 else b"\x82\xfe" + len(data).to_bytes(2, "big")
    return header + mask + bytes(x ^ mask[i % 4] for i, x in enumerate(data))


def connect(port, websocket=False):
    s = socket.create_connection(("127.0.0.1", port + (2 if websocket else 0)), 3)
    if websocket:
        s.sendall(("GET /ws/relay HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n"
                   "Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
                   f"Sec-WebSocket-Key: {b64(secrets.token_bytes(16))}\r\n\r\n").encode())
        head = b""
        while not head.endswith(b"\r\n\r\n"):
            head += read_exact(s, 1)
            assert len(head) < 8192
        assert head.startswith(b"HTTP/1.1 101")
    return s


def relay_request(key, pair):
    # RendezvousMessage.request_relay (18), RequestRelay.uuid (2), licence_key (6)
    req = b"\x12\x24" + str(pair).encode() + b"\x32\x2c" + key.encode()
    return b"\x92\x01" + bytes([len(req)]) + req


class Centre(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        h = self.server
        ops = getattr(h, "ops", False)
        protocol = "v2" if ops and h.latest and self.path.endswith("/v2/report") else "v1"
        assert self.path == f"/api/fleet/{protocol}/report"
        if ops:
            assert self.headers.get("X-Starry-Fleet-Ops") == "1"
        data = self.rfile.read(int(self.headers["Content-Length"]))
        assert len(data) <= 65536
        payload = json.loads(data)
        final = payload.get("final_meter") == 1
        supports = self.headers.get("X-Starry-Fleet-Final")=="1" and getattr(h,"final",False)
        if final:
            assert supports and protocol=="v1" and payload["draining"] and not payload["sample"]["sessions"]
        else:
            assert "final_meter" not in payload
            assert protocol == ("v2" if ops and h.latest else "v1")
        public = base64.b64decode(payload["public_key"], validate=True)
        verify(public, base64.b64decode(self.headers["X-Starry-Signature"], validate=True),
               f"starry-fleet/{protocol}/report\n".encode() + data)
        assert ("operations" in payload) == (protocol == "v2")
        assert payload["center_id"] == h.centre and payload["node_id"] == h.node
        assert payload["generation"] == h.generation and payload["counter"] > h.counter
        h.counter = payload["counter"]
        if not h.public:
            assert payload["code"] == h.code
            h.public = public
            self.close_connection = True  # Simulate a lost initial reply.
            return
        assert "code" not in payload and h.public == public
        if final and getattr(h, "offline", False):
            self.close_connection = True
            h.disconnected = True
            return
        if h.deny:
            h.rejected_counter = h.counter
            self.send_error(403)
            return
        checks = payload.get("checks", [])
        active = getattr(h, "active_generation", None) == h.generation or set(x["feature"] for x in checks if x["ok"]) == set(h.features)
        if active:
            h.active_generation = h.generation
        response = {"node_id": h.node, "generation": h.generation,
                    "features": h.features, "address": f"127.0.0.1:{h.port}",
                    "wss_url": "wss://localhost/ws/relay" if "wss" in h.features else "", "server_key": h.key,
                    "checks": checks, "state": "active" if active else "checking",
                    "lease_seconds": h.lease if active else 0}
        if "--reply-address" in sys.argv:
            response["address"] = f"127.0.0.1:{h.port + 1}"
        if "--reply-features" in sys.argv:
            response["features"] = h.features + ["service"]
        if final:
            assert "receipt" not in payload and not payload.get("operations")
            sample=payload["sample"]
            key=(h.centre,h.node,h.generation,sample["process_id"],sample["sequence"])
            if h.accepted.setdefault(key,sample)!=sample:
                self.send_error(409)
                return
            response["final_ack"]={k:sample[k] for k in ("process_id","sequence","rx_bytes","tx_bytes")}
            h.final_requests+=1
            if getattr(h,"bad_ack",False) and h.final_requests==2:
                response["final_ack"]["tx_bytes"]+=1
        if active and h.commands and not final:
            if "receipt" in payload:
                assert payload["receipt"]["id"] == h.commands[0]["id"]
                h.record.append((h.commands.pop(0)["action"], payload))
            if h.commands:
                response["command"] = h.commands[0]
                if getattr(h, "block_persist", None) and h.commands[0]["action"] == "stop":
                    h.block_persist.mkdir(mode=0o700)
                    h.worker_before = payload["sample"]["process_id"]
                if hasattr(h, "previous") and h.commands[0]["action"] == "drain":
                    # Produce a known tail after the last ordinary sample, before drain.
                    req = native(relay_request(h.key, uuid.uuid4()))
                    packet = native(secrets.token_bytes(4096))
                    with connect(h.port) as a, connect(h.port) as b:
                        a.sendall(req)
                        b.sendall(req)
                        a.sendall(packet)
                        assert read_exact(b, len(packet)) == packet
                    time.sleep(.2)
                    h.tail_size = len(packet)
        if not final:
            h.latest = payload
        if getattr(h, "closing", None) is not None:
            h.closing.append(payload)
            if payload.get("sample") == {"online": False}:
                response["lease_seconds"] = 0
            if payload.get("sample") == {"online": False} and getattr(h, "lose_withdrawal", False):
                h.lose_withdrawal = False
                self.close_connection = True
                return
            if payload.get("draining") and h.drop_final:
                h.drop_final = False
                self.close_connection = True
                return
        encoded = json.dumps(response).encode()
        self.send_response(200)
        if supports:
            self.send_header("X-Starry-Fleet-Final","1")
        if ops:
            self.send_header("X-Starry-Fleet-Ops", "1")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def challenge(h, websocket, expected):
    kind = "wss" if websocket else "native"
    data = (f"starry-fleet/v1/challenge\n{h.centre}\n{h.node}\n{h.generation}\n{kind}\n"
            f"{b64(secrets.token_bytes(32))}").encode()
    with connect(h.port, websocket) as s:
        s.sendall((ws if websocket else native)(data))
        assert read_exact(s, 2) == (b"\x82\x41" if websocket else b"\x05\x01")
        signature = read_exact(s, 65)
        assert signature[-1] == expected
        verify(h.public, signature[:-1], data + bytes([expected]))


def rejected(h, websocket, key):
    with connect(h.port, websocket) as s:
        s.sendall((ws if websocket else native)(relay_request(key, uuid.uuid4())))
        assert s.recv(1) == b""


def wait_for(predicate, timeout=15):
    until = time.monotonic() + timeout
    while not predicate():
        assert time.monotonic() < until, "timed out"
        time.sleep(.05)


def start_server(path):
    h = http.server.HTTPServer(("127.0.0.1", 0), Centre)
    h.node = str(uuid.uuid4())
    h.centre = str(uuid.uuid4())
    h.generation = 1
    h.public = None
    h.latest = {}
    h.accepted = {}
    h.final_requests = 0
    h.commands = []
    h.record = []
    h.port = reserve()
    h.features = ["native", "wss", "metrics", "drain", "limits"]
    h.lease = 5
    h.counter = 0
    h.deny = False
    h.key = b64(secrets.token_bytes(32))
    h.code = f"{h.centre}.{h.node}.1.{secrets.token_hex(18)}"
    (path / "pair.code").write_text(h.code)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-days", "1", "-subj", "/CN=Fleet test CA", "-keyout", "ca.key",
                    "-out", "ca.pem"], check=True, cwd=path, stderr=subprocess.DEVNULL)
    subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost",
                    "-keyout", "leaf.key", "-out", "leaf.csr"], check=True, cwd=path, stderr=subprocess.DEVNULL)
    (path / "ext").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n")
    subprocess.run(["openssl", "x509", "-req", "-in", "leaf.csr", "-days", "1",
                    "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-extfile", "ext",
                    "-out", "leaf.pem"], check=True, cwd=path, stderr=subprocess.DEVNULL)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(path / "leaf.pem", path / "leaf.key")
    h.socket = ctx.wrap_socket(h.socket, server_side=True)
    threading.Thread(target=h.serve_forever, daemon=True).start()
    return h


def exercise_management(binary, path, h, env):
    releases = path / "releases"
    releases.mkdir(mode=0o700)
    current, wrong = "1.1.16-patch-v1.4.1", "1.1.16-patch-v1.4.2"
    exe = releases / f"hbbr-{current}"
    shutil.copyfile(binary, exe)
    exe.chmod(0o500)
    os.link(exe, releases / f"hbbr-{wrong}")
    with exe.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    manifest = releases / "approved.json"
    approved = {current: digest, wrong: digest}
    h.current = current
    if "--switch" in sys.argv:
        assert h.ops and h.final
        h.previous = "1.1.16-patch-v1.4.0"
        previous = releases / f"hbbr-{h.previous}"
        shutil.copyfile(sys.argv[sys.argv.index("--switch") + 1], previous)
        previous.chmod(0o500)
        with previous.open("rb") as source:
            approved[h.previous] = hashlib.file_digest(source, "sha256").hexdigest()
        assert approved[h.previous] != approved[current]
    manifest.write_text(json.dumps(approved))
    manifest.chmod(0o400)
    h.features.extend(["system", "logs", "upgrade", "service"])
    h.lease = 90
    env.update(STARRY_FLEET_RELEASES=str(releases), STARRY_FLEET_ALLOW="drain,limits,service,logs,system,upgrade")
    stamp = lambda offset: time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + offset))

    def enqueue(action, **args):
        h.commands.append(dict(id=str(uuid.uuid4()), action=action, state="pending",
                               expires_at=stamp(300), **args))

    if getattr(h, "ops", False):
        env["STARRY_FLEET_UPGRADE_BACKEND"] = "approved_worker"
        env["STARRY_FLEET_IMAGE_DIGEST"] = "sha256:" + "a" * 64
        if hasattr(h, "previous"):
            for version in (h.previous, current):
                enqueue("upgrade_check", version=version)
                enqueue("drain")
                enqueue("upgrade", version=version)
                enqueue("resume")
            return
        enqueue("upgrade_check", version=current, url="disallowed")
        enqueue("upgrade_check", version=current)
        enqueue("drain")
        enqueue("upgrade", version=current)
        enqueue("resume")
        return
    if "--persist-failure" in sys.argv:
        h.block_persist = path / ".starry-fleet/supervised-closing.json"
        enqueue("stop")
        return
    if "--stopped-rebuild" in sys.argv:
        enqueue("stop")
        return
    enqueue("limits", max_sessions=2, bandwidth_mbps=8, single_mbps=1)
    enqueue("logs")
    enqueue("stop")
    enqueue("start")
    enqueue("restart")
    enqueue("upgrade", version=current)
    enqueue("drain")
    enqueue("upgrade", version="../no")
    enqueue("upgrade", version=wrong)
    enqueue("upgrade", version=current)
    enqueue("maintenance", until=stamp(180))
    enqueue("resume")


def verify_operations(h):
    wait_for(lambda: not h.commands, 40)
    if hasattr(h, "previous"):
        assert len(h.record) == 8
        process = h.record[0][1]["sample"]["process_id"]
        old = []
        for i, (action, report) in enumerate(h.record):
            ops = report["operations"]
            assert report["receipt"]["ok"], report["receipt"].get("reason")
            assert ops["supervisor_version"] == h.current
            assert ops["image_digest"] == "sha256:" + "a" * 64
            expected = h.previous if 2 <= i < 6 else h.current
            assert ops["worker_version"] == report["version"] == expected
            assert report["draining"] == (i % 4 in (1, 2))
            if action == "upgrade":
                assert ops["receipt"]["before_process_id"] == process
                old.append(process)
                process = ops["receipt"]["after_process_id"]
                assert process not in old
            assert ops["process_id"] == report["sample"]["process_id"] == process
        assert [key[3] for key in h.accepted] == old
        assert all(row["rx_bytes"] == row["tx_bytes"] == h.tail_size for row in h.accepted.values())
        print("PASS exact final bytes for both actual workers", h.tail_size)
        print("PASS approved 1.4.1 -> 1.4.0 -> 1.4.1, two old process ACKs and unchanged image")
        return
    assert len(h.record) == 5
    before = h.record[0][1]["sample"]["process_id"]
    for i, (action, report) in enumerate(h.record):
        ops, receipt = report["operations"], report["receipt"]
        assert ops["upgrade_backend"] == "approved_worker"
        assert ops["worker_version"] == report["version"] == ops["supervisor_version"]
        assert ops["process_id"] == report["sample"]["process_id"]
        assert ops["image_digest"] == "sha256:" + "a" * 64
        assert (before == ops["process_id"]) == (i < 3)
        assert report["draining"] == (i in (2, 3))
        assert receipt["ok"] == (i != 0)
        if i == 0:
            assert receipt["reason"] == "INVALID_CHECK"
        if action in ("upgrade_check", "upgrade"):
            detail = ops["receipt"]
            assert detail["id"] == receipt["id"] and detail["generation"] == 1
            assert detail["before_process_id"] == before
            assert detail["after_process_id"] == ops["process_id"]
            if i == 1:
                assert 0 < detail["valid_until"] - report["timestamp"] <= 60
    print("Fleet operations passed: v1 negotiation, v2 signatures, read-only check, receipt and reinstall")


def verify_management(h):
    wait_for(lambda: not h.commands, 90)
    time.sleep(.2)
    assert len(h.record) == 12
    for i, (action, report) in enumerate(h.record):
        receipt = report["receipt"]
        expected = {5: "DRAIN_REQUIRED", 7: "UNTRUSTED_RELEASE", 8: "WORKER_ROLLED_BACK"}.get(i, "")
        assert receipt["reason"] == expected and receipt["ok"] is (not expected), (action, receipt["reason"])
        if action == "stop":
            assert report["sample"] == {"online": False}
        else:
            assert report["sample"]["online"]
            for key in ["cpu_percent", "memory_percent", "disk_percent"]:
                assert 0 <= report["sample"][key] <= 100
        if i == 0:
            assert report["limits"] == dict(max_sessions=2, bandwidth_mbps=8, single_mbps=1)
        if action == "logs":
            assert 0 < len(receipt["lines"]) <= 200
            assert all(len(line.encode()) <= 512 and h.code not in line for line in receipt["lines"])
        if i in [4, 8, 9]:
            assert h.record[i - 1][1]["sample"]["process_id"] != report["sample"]["process_id"]
        if i in [6, 7, 8, 9, 10]:
            assert report["draining"]
    assert not h.latest["draining"]
    challenge(h, False, 1)
    challenge(h, True, 1)
    print("Fleet management passed: system, logs, limits, stop/start/restart, drain, rollback, maintenance/resume")


def accounting_commands(h):
    h.features.append("logs")
    h.lease = 90
    for i in range(9):
        action = {0: "limits", 1: "drain", 5: "resume"}.get(i, "logs")
        command = dict(id=str(uuid.uuid4()), action=action, state="pending",
                       expires_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 240)))
        if i == 0:
            command.update(max_sessions=2, bandwidth_mbps=1, single_mbps=1)
        h.commands.append(command)


def verify_accounting(h):
    wait_for(lambda: h.latest.get("checks"))
    time.sleep(.15)
    req = relay_request(h.key, uuid.uuid4())
    size = 8192
    packet = secrets.token_bytes(size)
    count = 32
    with connect(h.port) as a, connect(h.port, True) as b:
        a.sendall(native(req))
        b.sendall(ws(req))
        start = time.monotonic()
        for i in range(count):
            a.sendall(native(packet))
            # Each 256 KiB of application data queues exactly one empty
            # delivery Ping ahead of the frame. Neither Ping nor Pong is billed.
            if (i + 1) * size == 256 * 1024:
                header = read_exact(b, 2)
                assert header == b"\x89\x00", (i + 1, header.hex())
                b.sendall(b"\x8a\x80" + secrets.token_bytes(4))
                print("Fleet delivery Ping before block", i + 1, header.hex(), flush=True)
            assert read_exact(b, 4) == b"\x82\x7e" + size.to_bytes(2, "big")
            assert read_exact(b, size) == packet
        duration = time.monotonic() - start
        assert 1.8 < duration < 5, duration
        wait_for(lambda: len(h.record) >= 3)
        challenge(h, False, 0)
        rejected(h, True, h.key)
        b.sendall(ws(b"still-running"))
        assert read_exact(a, 14) == native(b"still-running")
        wait_for(lambda: len(h.record) >= 5)
        stats = h.record[4][1]["sample"]
        assert stats["rx_bytes"] == stats["tx_bytes"] == size * count + 13, (stats["rx_bytes"], stats["tx_bytes"])
        assert stats["sessions"] == 1
    wait_for(lambda: not h.commands)
    assert h.latest["sample"]["sessions"] == 0
    challenge(h, True, 1)
    print(f"Fleet accounting passed: {size * count} bytes in {duration:.3f}s (1 Mbps), exact RX/TX, drain and resume")


def recovery(binary, path, h, env):
    env["STARRY_FLEET_REPAIR"] = "1"
    h.lease = 90
    key = None
    for stage in ["initial", "re-pair", "same code", "empty file", "rejected"]:
        if stage == "re-pair":
            old = h.public
            h.public = None
            h.generation = 2
            h.counter = 0
            h.code = f"{h.centre}.{h.node}.2.{secrets.token_hex(18)}"
            (path / "pair.code").write_text(h.code)
        elif stage == "empty file":
            (path / "pair.code").write_text("")
        h.latest = {}
        h.rejected_counter = 0
        if stage == "rejected":
            h.commands = [dict(id=str(uuid.uuid4()), action="limits", state="pending",
                               max_sessions=4, single_mbps=1, bandwidth_mbps=1,
                               expires_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 180)))]
        proc = subprocess.Popen([binary, "--port", str(h.port)], env=env, cwd=path,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        try:
            wait_for(lambda: h.latest and getattr(h, "active_generation", None) == h.generation, 30)
            time.sleep(.2)
            challenge(h, False, 1)
            if stage == "re-pair":
                assert old != h.public
                key = h.public
            elif key:
                assert key == h.public
            if stage == "rejected":
                h.deny = True
                wait_for(lambda: h.rejected_counter)
                time.sleep(.2)
                rejected(h, True, h.key)
                rejected(h, False, h.key)
        finally:
            proc.terminate()
            out = proc.communicate(timeout=6)[0]
            assert h.code.encode() not in out
    print("Fleet recovery passed: fresh key, same code, empty code, monotonic restart, immediate 403 closure")


def idle_withdrawal(binary, path, h, env):
    """An idle, external-image worker must withdraw without manufacturing traffic."""
    env["STARRY_FLEET_UPGRADE_BACKEND"] = "external_image"
    h.lease = 90
    h.closing = []
    h.drop_final = False
    for lost in (False, True, False):
        base = h.counter
        h.lose_withdrawal = lost
        proc = subprocess.Popen([binary, "--port", str(h.port)], env=env, cwd=path,
                                stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
        try:
            wait_for(lambda: getattr(h, "active_generation", None) == h.generation
                     and h.latest.get("counter", 0) > base
                     and h.latest.get("sample", {}).get("online"))
            time.sleep(.2)
            assert proc.poll() is None and not h.latest.get("draining")
            before = h.counter
            proc.terminate()
            assert proc.wait(6) == 0
            new = [v for v in h.closing if v["counter"] > before]
            assert new and new[-1]["sample"] == {"online": False}, "idle process exited without withdrawal"
            assert len([v for v in new if not v["sample"]["online"]]) == 1
            assert set(new[-1]) == {"center_id", "node_id", "generation", "public_key",
                                    "counter", "timestamp", "version", "sample"}
            assert not h.lose_withdrawal and not h.accepted and not h.final_requests
            assert not list((path / ".starry-fleet").glob("*closing.json"))
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    print("PASS idle signed withdrawal, lost response, no outbox and fresh online reports")


def closing_sample(binary, path, h, env):
    """A lost final reply must not reorder or duplicate consumption."""
    h.closing = []
    h.drop_final = True
    h.lease = 90
    env["STARRY_FLEET_UPGRADE_BACKEND"] = "external_image"
    pending = path / ".starry-fleet/closing.json"
    supervised = "--supervised" in sys.argv
    if supervised:
        h.features.append("service")
        env.update(STARRY_FLEET_ALLOW="service,drain,limits", STARRY_FLEET_FINAL_METER="1")
        h.final = "--legacy" not in sys.argv
        env["STARRY_FLEET_STATUS_DIR"] = str(path)
        h.bad_ack="--bad-ack" in sys.argv
        pending = pending.with_name("supervised-closing.json")

    def start():
        return subprocess.Popen([binary, "--port", str(h.port)], env=env, cwd=path,
                                stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)

    proc = start()
    try:
        wait_for(lambda: h.latest.get("checks"))
        time.sleep(.2)
        req = native(relay_request(h.key, uuid.uuid4()))
        packet = native(secrets.token_bytes(8192))
        with connect(h.port) as a, connect(h.port) as b:
            a.sendall(req)
            b.sendall(req)
            for _ in range(44):
                a.sendall(packet)
                assert read_exact(b, len(packet)) == packet
            if "--busy" in sys.argv:
                first = h.latest["sample"]["process_id"]
                for action in ["stop", "restart"]:
                    h.commands.append(dict(id=str(uuid.uuid4()), action=action, state="pending",
                                           expires_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time()+90))))
                wait_for(lambda: len(h.record) == 2, 40)
                for _, report in h.record:
                    assert report["receipt"]["reason"] == "ACTIVE_SESSIONS"
                    assert report["sample"]["process_id"] == first
                assert not pending.exists() and not h.accepted
                observation = json.loads((path / "status.json").read_text())
                assert observation["reason"] == "FULL" and observation["sample_sessions"] == 1
                b.sendall(packet)
                assert read_exact(a, len(packet)) == packet
                print("PASS busy stop/restart refused, old worker and active transfer retained")
                return
            if supervised:
                a.close()
                b.close()
                time.sleep(.5)
            if "--crash" in sys.argv:
                proc.kill()
                proc.wait(timeout=7)
                assert h.drop_final and not pending.exists()
                print("PASS forced termination leaves unobserved bytes unknown")
                return
            proc.terminate()
            assert proc.wait(timeout=7) == 0
        if "--legacy" in sys.argv:
            observed = json.loads((path / "status.json").read_text())
            assert observed["final_meter"] == "UNCONFIRMED"
            assert h.drop_final and not pending.exists() and not h.accepted
            print("PASS no negotiated capability, final stays unconfirmed")
            return
        if "--baseline" in sys.argv:
            assert h.drop_final and not pending.exists()
            print("REPRODUCED no supervised final on legacy centre or binary")
            return
        assert not h.drop_final and pending.stat().st_mode & 0o777 == 0o600
        prev, end = h.closing[-2:]
        sample = end["sample"]
        assert sample["online"] and sample["sessions"] == 0
        assert end["draining"] and end["version"] == prev["version"]
        assert sample["process_id"] == prev["sample"]["process_id"]
        assert sample["sequence"] > prev["sample"]["sequence"]
        assert sample["rx_bytes"] == sample["tx_bytes"] == 44 * len(packet)
        offset = len(h.closing)
        if "--revoked" in sys.argv:
            h.deny = True
        if "--conflict" in sys.argv:
            next(iter(h.accepted.values()))["rx_bytes"] += 1
        if "--offline" in sys.argv:
            h.offline = True
            proc = start()
            wait_for(lambda: getattr(h, "disconnected", False))
            assert pending.is_file()
            rejected(h, False, h.key)
            proc.kill()
            proc.wait(timeout=7)
            assert pending.is_file()
            h.offline = False
            print("PASS disconnected restart, forced exit with outbox, no admission")
        if "--stale" in sys.argv:
            stale = json.loads(pending.read_bytes())
            stale["sequence"] = stale["reserved"] = 1
            pending.write_text(json.dumps(stale))
            count = h.counter
            proc = start()
            time.sleep(3)
            assert pending.exists() and h.counter == count and proc.poll() is None
            rejected(h, False, h.key)
            print("PASS stale outbox held without sending or accepting traffic")
            return
        proc = start()
        if h.deny or "--conflict" in sys.argv:
            wait_for(lambda: pending.exists() and json.loads(pending.read_text()).get("rejected"))
            count=h.counter
            time.sleep(3)
            assert h.counter==count
            rejected(h,False,h.key)
            print("PASS rejected final frozen and no admission")
            return
        retries=2 if getattr(h,"bad_ack",False) else 1
        wait_for(lambda: len(h.closing) >= offset + retries+1)
        retry, fresh = h.closing[offset],h.closing[offset+retries]
        if supervised:
            assert len(h.accepted)==1 and h.final_requests==retries+1
            print("PASS immutable final, signed attempts",h.final_requests,"credited",len(h.accepted))
        assert end["counter"] < retry["counter"] < fresh["counter"]
        assert retry["sample"] == sample and retry["draining"]
        assert retry["version"] == end["version"] and not pending.exists()
        assert fresh["sample"]["process_id"] != sample["process_id"]
        assert not fresh["draining"] and fresh["sample"]["rx_bytes"] == 0
        print("Final meter passed: signed retry precedes live process, 360536 bytes")
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=7)


def run(binary, path, h):
    env = {"KESSOKU_URL": f"https://127.0.0.1:{h.server_port}", "STARRY_PAIR_CODE_FILE": str(path / "pair.code"),
           "STARRY_FLEET_CA_FILE": str(path / "ca.pem"), "STARRY_FLEET_ALLOW": "drain,limits",
           "STARRY_RELAY_MAX_SESSIONS": "1", "HOME": str(path), "PATH": os.environ["PATH"]}
    if "--final" in sys.argv:
        env.update(STARRY_FLEET_FINAL_METER="1")
        h.final=True
    if "--withdraw" in sys.argv:
        idle_withdrawal(binary, path, h, env)
        return
    if "--closing" in sys.argv:
        closing_sample(binary, path, h, env)
        return
    if "--recovery" in sys.argv:
        recovery(binary, path, h, env)
        return
    h.ops = "--operations" in sys.argv
    management = h.ops or "--management" in sys.argv
    accounting = "--accounting" in sys.argv
    if accounting:
        accounting_commands(h)
        env.update(STARRY_FLEET_ALLOW="drain,limits,logs")
    elif management:
        exercise_management(binary, path, h, env)
    if "--light" in sys.argv:
        h.features=["native","metrics"]
        env.pop("STARRY_FLEET_ALLOW")
    if "--binding" in sys.argv:
        binding=path/"binding.json"
        document=dict(format=1,origin=env["KESSOKU_URL"],center_id=h.centre,node_id=h.node,generation=1,
                      address=f"127.0.0.1:{h.port}",wss_url="wss://localhost/ws/relay" if "wss" in h.features else "",
                      features=h.features)
        env.update(STARRY_FLEET_BINDING_FILE=str(binding),STARRY_FLEET_STATUS_DIR=str(path))
        for changes in [dict(center_id=str(uuid.uuid4())),dict(generation=2),dict(origin="https://other.invalid"),
                        dict(features=h.features+["unknown"]),dict(code="prohibited")]:
            binding.write_text(json.dumps({**document,**changes}))
            result=subprocess.run([binary,"--port",str(h.port)],env=env,cwd=path,capture_output=True,timeout=4)
            assert result.returncode and not h.public and not (path/".starry-fleet/node.json").exists()
        binding.write_text(json.dumps(document))
    proc = subprocess.Popen([binary, "--port", str(h.port)], env=env, cwd=path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    try:
        wait_for(lambda: h.public)
        rejected(h, False, h.key)
        if accounting:
            verify_accounting(h)
            return
        if "--binding" in sys.argv:
            status=path/"status.json"
            if "--reply-address" in sys.argv or "--reply-features" in sys.argv:
                expected = "BINDING_MISMATCH" if "--reply-address" in sys.argv else "FEATURE_MISMATCH"
                wait_for(lambda: status.exists() and json.loads(status.read_text())["reason"] == expected)
                assert json.loads(status.read_text())["bound"] is False
                rejected(h, False, h.key)
                print("PASS reply mismatch denied before admission", expected)
                return
            wait_for(lambda: status.exists() and json.loads(status.read_text()).get("bound"))
            observed=json.loads(status.read_text())
            assert observed["center_eligible"] is None and observed["source"]=="fleet_node"
            assert h.code not in status.read_text() and status.stat().st_mode & 0o777==0o600
            print("PASS binding, authority, interrupted pairing, private local observation")
        if h.ops:
            verify_operations(h)
            if getattr(h,"final",False):
                assert len(h.accepted) == (2 if hasattr(h, "previous") else 1)
                print("PASS supervised upgrade final confirmed")
            return
        if "--persist-failure" in sys.argv:
            wait_for(lambda: h.block_persist.is_dir())
            wait_for(lambda: json.loads(status.read_text())["reason"] == "FINAL_PENDING")
            state = json.loads((path / ".starry-fleet/node.json").read_text())
            assert state["management"]["receipt"]["reason"] == "FINAL_PERSIST_FAILED"
            assert not state["management"]["stopped"] and not h.accepted
            rejected(h, False, h.key)
            h.block_persist.rmdir()  # Only the empty directory introduced by this fixture.
            wait_for(lambda: len(h.record) == 1)
            report = h.record[0][1]
            assert not report["receipt"]["ok"] and report["sample"]["process_id"] == h.worker_before
            assert report["receipt"]["reason"] == "FINAL_PERSIST_FAILED"
            print("PASS blocked outbox refused stop, persisted failure receipt and kept the same worker")
            return
        if "--stopped-rebuild" in sys.argv:
            wait_for(lambda: len(h.record) == 1 and not h.commands)
            assert h.record[0][1]["receipt"]["ok"]
            wait_for(lambda: json.loads(status.read_text())["reason"] == "STOPPED")
            key, counter = h.public, h.counter
            proc.terminate()
            proc.communicate(timeout=7)
            (path / "pair.code").write_text("")
            proc = subprocess.Popen([binary, "--port", str(h.port)], env=env, cwd=path,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            wait_for(lambda: h.counter > counter and h.latest.get("sample") == {"online": False})
            wait_for(lambda: json.loads(status.read_text())["reason"] == "STOPPED")
            observed = json.loads(status.read_text())
            assert observed["stopped"] and not observed["worker_online"]
            assert observed["sample_sessions"] is None and h.public == key
            with socket.socket() as check:
                check.settimeout(1)
                assert check.connect_ex(("127.0.0.1", h.port)) != 0
            print("PASS explicit stop preserved across supervisor rebuild, same identity and no listener")
            return
        if management:
            verify_management(h)
            return
        wait_for(lambda: h.latest.get("checks"))
        time.sleep(.2)
        challenge(h, False, 1)
        if "--light" in sys.argv:
            rejected(h,True,h.key)
            req=native(relay_request(h.key,uuid.uuid4()))
            with connect(h.port) as a,connect(h.port) as b:
                a.sendall(req)
                b.sendall(req)
                packet=native(secrets.token_bytes(4096))
                a.sendall(packet)
                assert read_exact(b,len(packet))==packet
            print("PASS lightweight native only 4096 bytes, no extra worker")
            return
        challenge(h, True, 1)
        rejected(h, True, b64(secrets.token_bytes(32)))
        req = relay_request(h.key, uuid.uuid4())
        with connect(h.port) as a, connect(h.port, True) as b:
            a.sendall(native(req))
            b.sendall(ws(req))
            a.sendall(native(b"from-a"))
            assert read_exact(b, 8) == b"\x82\x06from-a"
            b.sendall(ws(b"from-b"))
            assert read_exact(a, 7) == native(b"from-b")
            challenge(h, True, 0)  # Full
            rejected(h, False, h.key)
            time.sleep(h.lease + .25)
            b.sendall(ws(b"stays"))
            assert read_exact(a, 6) == native(b"stays")
        time.sleep(.2)
        challenge(h, False, 0)  # Lease expired
        rejected(h, False, h.key)
        rejected(h, True, h.key)
        assert (path / ".starry-fleet/node.json").stat().st_mode & 0o777 == 0o600
        print("Fleet fixture passed: lost first ACK, signatures, challenge, key, Mixed, capacity and expiry")
    finally:
        proc.terminate()
        out = proc.communicate(timeout=6)[0]
        assert h.code.encode() not in out
        print("\n".join(s for s in out.decode(errors="replace").splitlines() if "Fleet" in s))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="hbbr-fleet-", dir=os.environ["TMPDIR"]) as tmp:
        path = Path(tmp)
        with start_server(path) as server:
            run(str(Path(sys.argv[1]).resolve()), path, server)
