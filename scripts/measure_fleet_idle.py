#!/usr/bin/env python3
"""Small Linux Fleet smoke measurement. Use in an isolated netns; no S6 soak claim."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

from test_fleet_node import start_server, wait_for


def sample(pid):
    root = Path("/proc") / str(pid)
    stat = (root / "stat").read_text().split()
    cpu = (int(stat[13]) + int(stat[14])) / os.sysconf("SC_CLK_TCK")
    io = dict(line.split(": ") for line in (root / "io").read_text().splitlines())
    rss = int(next(line for line in (root / "status").read_text().splitlines()
                   if line.startswith("VmRSS:")).split()[1])
    return cpu, int(io["write_bytes"]), int(io["wchar"]), rss


def measure(binary, path, duration):
    center = start_server(path)
    center.features = ["native", "metrics"]
    center.lease = 90
    env = {"KESSOKU_URL": f"https://127.0.0.1:{center.server_port}",
           "STARRY_PAIR_CODE_FILE": str(path / "pair.code"),
           "STARRY_FLEET_CA_FILE": str(path / "ca.pem"),
           "HOME": str(path), "PATH": os.environ["PATH"]}
    proc = subprocess.Popen([binary, "--port", str(center.port)], cwd=path, env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_for(lambda: center.latest.get("checks"))
        time.sleep(1)
        before = center.counter
        started = time.monotonic()
        cpu, disk, chars, rss = sample(proc.pid)
        time.sleep(duration)
        end, written, sent, current = sample(proc.pid)
        dt = time.monotonic() - started
        assert proc.poll() is None and center.counter > before
        return dict(seconds=round(dt, 2), one_core_percent=round(100 * (end - cpu) / dt, 3),
                    write_bytes=written - disk, wchar=sent - chars, reports=center.counter - before,
                    rss_kib=[rss, current])
    finally:
        proc.terminate()
        proc.wait(timeout=8)
        center.shutdown()
        center.server_close()


if __name__ == "__main__":
    if not __debug__ or socket.if_nameindex() != [(1, "lo")] or len(sys.argv) != 3:
        sys.exit("Use in a loopback-only network namespace: measure_fleet_idle.py HBBR SECONDS")
    with tempfile.TemporaryDirectory() as directory:
        print(json.dumps(measure(Path(sys.argv[1]).resolve(), Path(directory), int(sys.argv[2]))))
