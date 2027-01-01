#!/usr/bin/env python3
"""Run against an actual hbbr in an isolated, loopback-only network namespace.

Assign 192.0.2.88/32 to lo inside the disposable namespace only.
Usage: python3 -B scripts/test_relay_backpressure.py /absolute/path/to/hbbr
Exercises native and WebSocket pairs directly against the real relay.
"""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time
import uuid

from test_fleet_node import b64, connect as relay_socket, native, read_exact, relay_request, reserve, ws


def connect(port):
    # Standalone hbbr reserves 127/8 for its local management protocol.
    return socket.create_connection(("192.0.2.88", port), 3)


def framed_duplex(port, key, reverse, mixed):
    """Check WS/WS and both framed TCP/WS directions before draining."""
    request = relay_request(key, uuid.uuid4())
    with relay_socket(port, True) as first, (connect(port) if mixed else relay_socket(port, True)) as second:
        first.sendall(ws(request))
        second.sendall(native(request) if mixed else ws(request))
        source, sink = (second, first) if reverse else (first, second)
        sink.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 65536)
        source.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 524288)

        def send(sock, data):
            sock.sendall(native(data) if mixed and sock is second else ws(data))

        def expect(sock, data):
            if mixed and sock is second:
                frame = native(data)
                assert read_exact(sock, len(frame)) == frame
                return
            header = read_exact(sock, 2)
            if header == b"\x89\x00":
                sock.sendall(b"\x8a\x80" + os.urandom(4))
                header = read_exact(sock, 2)
            assert header == bytes([0x82, min(126, len(data))])
            if len(data) >= 126:
                assert int.from_bytes(read_exact(sock, 2), "big") == len(data)
            assert read_exact(sock, len(data)) == data

        send(source, b"ready")
        expect(sink, b"ready")
        # The native helper encodes at most two length bytes.
        data = os.urandom(8192 if mixed else 32768)
        for count in range(4096 if mixed else 1024):
            if not select.select([], [source], [], .3)[1]:
                break
            send(source, count.to_bytes(4, "big") + data)
        else:
            raise AssertionError("forward writer never stalled")
        assert count > 0
        for _ in range(3):
            marker = os.urandom(23)
            send(sink, marker)
            expect(source, marker)
        for i in range(count):
            expect(sink, i.to_bytes(4, "big") + data)
        send(source, b"done")
        expect(sink, b"done")
        print("mixed" if mixed else "WS", "reverse", reverse, "3 replies during stall,", count, "in order")


def transfer(port, key, index):
    request = native(relay_request(key, uuid.uuid4()))
    with connect(port) as first, connect(port) as second:
        first.sendall(request)
        time.sleep(.1)
        second.sendall(request)
        time.sleep(.1)
        source, sink = (second, first) if index % 2 else (first, second)
        source.settimeout(60)
        sink.settimeout(10)
        sink.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 65536)
        sink.sendall(b"ready")
        assert read_exact(source, 5) == b"ready"
        source.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 65536)
        block = os.urandom(65536)
        count = 512

        def write():
            for i in range(count):
                source.sendall(i.to_bytes(4, "big") + block)

        with ThreadPoolExecutor(max_workers=1) as writer:
            task = writer.submit(write)
            try:
                time.sleep(35)
                if task.done():
                    task.result()
                    raise AssertionError("writer never blocked")
                sink.sendall(b"reverse")
                # A read after draining cannot detect a queued reverse reply.
                assert select.select([source], [], [], 2)[0], "TCP reply blocked by forward write"
                assert read_exact(source, 7) == b"reverse" and not task.done()
                for i in range(count):
                    assert read_exact(sink, len(block) + 4) == i.to_bytes(4, "big") + block
                task.result(timeout=5)
                source.sendall(b"end")
                assert read_exact(sink, 3) == b"end"
                print("TCP backpressure pair", index, "both directions matched", flush=True)
            finally:
                if not task.done():
                    source.close()
                    sink.close()


def run(binary, root):
    port, key = reserve(), b64(os.urandom(32))
    env = dict(HOME=str(root), PATH=os.environ["PATH"], RUST_LOG="info",
               STARRY_STAGE_DIAGNOSTICS="true")
    with (root / "relay.log").open("wb") as log:
        proc = subprocess.Popen([binary, "-p", str(port), "-k", key], cwd=root, env=env,
                                stdout=log, stderr=subprocess.STDOUT)
        try:
            for _ in range(50):
                assert proc.poll() is None
                try:
                    connect(port).close()
                    break
                except ConnectionRefusedError:
                    time.sleep(.1)
            else:
                raise AssertionError("hbbr did not start")
            for reverse in (False, True):
                for mixed in (False, True):
                    framed_duplex(port, key, reverse, mixed)
            with ThreadPoolExecutor(max_workers=6) as pool:
                tasks = [pool.submit(transfer, port, key, i) for i in range(6)]
                for task in tasks:
                    task.result()
        finally:
            proc.terminate()
            proc.wait(timeout=10)
            for line in (root / "relay.log").read_text(errors="replace").splitlines():
                if "STARRY_RELAY_END " in line:
                    print(line[line.index("STARRY_RELAY_END "):])


if __name__ == "__main__":
    if not __debug__ or os.geteuid() == 0 or socket.if_nameindex() != [(1, "lo")]:
        sys.exit("run unprivileged inside a loopback-only network namespace")
    with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as tmp:
        run(Path(sys.argv[1]).resolve(), Path(tmp))
