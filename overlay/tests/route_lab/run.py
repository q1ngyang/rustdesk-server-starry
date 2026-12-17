"""Exercise the generated development binaries in a fresh network namespace."""
import json
import os
from pathlib import Path
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time

from country_fixture import database


def create_certificates():
    for cn in ("ca", "lab"):
        sp.run([
            "openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes",
            "-subj", "/CN=" + cn, "-keyout", cn + ".key", "-out", cn + ".csr",
        ], stderr=sp.DEVNULL, check=True)
    Path("ca-ext").write_text(
        "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n"
    )
    Path("ext").write_text(
        "subjectAltName=DNS:localhost,DNS:id.lab.invalid,DNS:jp.lab.invalid,"
        "DNS:sg.lab.invalid,DNS:other.lab.invalid\nbasicConstraints=CA:FALSE\n"
    )
    sp.run([
        "openssl", "x509", "-req", "-in", "ca.csr", "-signkey", "ca.key",
        "-out", "ca.pem", "-days", "2", "-extfile", "ca-ext",
    ], check=True, stderr=sp.DEVNULL)
    sp.run([
        "openssl", "x509", "-req", "-in", "lab.csr", "-CA", "ca.pem",
        "-CAkey", "ca.key", "-CAcreateserial", "-out", "cert",
        "-days", "2", "-extfile", "ext",
    ], check=True, stderr=sp.DEVNULL)


def prepare_loopback():
    if socket.if_nameindex() != [(1, "lo")] or Path("/proc/self/ns/net").readlink() == Path("/proc/1/ns/net").readlink():
        sys.exit("run with unshare --user --map-root-user --net")
    sp.run(["ip", "link", "set", "lo", "up"], check=True)
    addresses = [f"192.0.2.{n}" for n in range(30, 34)]
    for prefix in ("192.0.2", "198.51.100", "203.0.113"):
        addresses += [f"{prefix}.{n}" for n in (10, 11, 12)]
    for address in addresses:
        sp.run(["ip", "addr", "add", address + "/32", "dev", "lo"], check=True)


def run(binaries, children):
    def start(name, *args, **env):
        wd = Path(name)
        wd.mkdir()
        if name == "id":
            (wd / "mmdb").mkdir()
            (wd / "mmdb/GeoLite2-Country.mmdb").write_bytes(database())
        # Every process uses fresh local settings and identities.
        test_env = {key: os.environ[key] for key in ("PATH", "TMPDIR")}
        with open(name + ".log", "wb") as log:
            children.append(sp.Popen(
                [str(v) for v in args], cwd=wd, env=dict(test_env, **env),
                stdout=log, stderr=log, start_new_session=True,
            ))

    def tunnel(name, port, target):
        cert, key = Path("cert").resolve(), Path("lab.key").resolve()
        start(name, "socat",
              f"OPENSSL-LISTEN:{port},reuseaddr,fork,cert={cert},key={key},verify=0",
              f"TCP:127.0.0.1:{target}")

    create_certificates()
    tunnel("id-tls", 35443, 35118)
    relays, endpoints = [], []
    extra = [
        "--id-url", "wss://id.lab.invalid:35443/ws/id",
        "--resolve", "id.lab.invalid=192.0.2.30", "--forwarded",
    ]
    for index, name in enumerate(("jp", "sg", "other")):
        port = 36117 + 100 * index
        relay_ip = f"192.0.2.{31 + index}"
        relay = f"{relay_ip}:{port}"
        relays.append(relay)
        start(name, binaries / "hbbr", "--port", port)
        tunnel(name + "-tls", port + 3, port + 2)
        endpoints.append(dict(relay=relay, url=f"wss://localhost:{port + 3}/ws/relay"))
        extra += [
            "--relay-wss", f"{relay}=wss://{name}.lab.invalid:{port + 3}/ws/relay",
            "--resolve", f"{name}.lab.invalid={relay_ip}",
        ]
    rules = [
        dict(name=country, symmetric=True, match=dict(client_a=country, client_b="*"),
             relays=[relays[i]])
        for i, country in enumerate(("JP", "SG", "*"))
    ]
    config = dict(
        version=4, relay_servers=relays, secure_tcp=dict(mode="auto"), mmdb=dict(update_on_start=False),
        geo=dict(enabled=True, rules=rules),
        websocket_signal=dict(enabled=True, relay_health=dict(
            interval_seconds=5, timeout_ms=2000, success_threshold=1,
            failure_threshold=1, endpoints=endpoints,
        )),
    )
    Path("config.yaml").write_text(json.dumps(config))
    start("id", binaries / "hbbs", "--port", 35116,
          "--starry-config=" + str(Path("config.yaml").resolve()),
          SSL_CERT_FILE=str(Path("ca.pem").resolve()))
    # Let the initial native and WSS health checks finish.
    time.sleep(4)
    client = [
        str(binaries / "starry-route-lab"), "--secure-tcp", "--hbbs", "192.0.2.30:35116",
        "--key-file", "id/id_ed25519.pub", "--ca", "ca.pem", *extra,
    ]
    for index, prefix in enumerate(("192.0.2", "198.51.100", "203.0.113")):
        for mode in ("native", "wss", "mixed", "mixed-reverse"):
            for proc in children:
                if proc.poll() is not None:
                    raise RuntimeError(f"{proc.args[0]} exited {proc.returncode}")
            cmd = client + [
                "--mode", mode, "--source", prefix + ".10", "--target", prefix + ".11",
                "--expect", relays[index], "--bytes", "65537",
            ]
            if index == 0 and mode == "mixed":
                cmd += ["--hold", "2"]
            out = sp.run(cmd, text=True, capture_output=True, timeout=30)
            events = [json.loads(line) for line in out.stdout.splitlines()]
            print(json.dumps(dict(country=("JP", "SG", "unknown")[index], mode=mode,
                                  exit=out.returncode, events=events, error=out.stderr)),
                  flush=True)
            out.check_returncode()
            if len(events) != 3 or events[-1].get("stage") != "complete":
                raise RuntimeError("missing the complete pairing result")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: run.py BIN_DIRECTORY")
    prepare_loopback()
    os.umask(0o077)
    children = []
    binaries = Path(sys.argv[1]).resolve()
    original = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="starry-geo-", dir=os.environ["TMPDIR"]) as work:
        try:
            os.chdir(work)
            run(binaries, children)
        finally:
            for proc in children:
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGTERM)
            for proc in children:
                proc.wait(timeout=4)
            os.chdir(original)
