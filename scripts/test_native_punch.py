"""Run with the built hbbs in an isolated lo-only namespace with TEST-NET-1 .33-.35."""
import contextlib
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

SERVER = ("192.0.2.33", 21116)
A, B = "192.0.2.34", "192.0.2.35"
TARGET = b"123456789"
PROBE = bytes.fromhex("a20100")


def vint(n):
    return bytes([n]) if n < 128 else bytes([128 + n % 128]) + vint(n >> 7)


def field(idx, value):
    if isinstance(value, int):
        return vint(idx * 8) + vint(value)
    return vint(idx * 8 + 2) + vint(len(value)) + value


def parse(body):
    data = iter(body)

    def number():
        result = 0
        for shift in range(0, 70, 7):
            n = next(data)
            result |= (n & 127) << shift
            if n < 128:
                return result
        raise ValueError("varint")

    result = {}
    while True:
        try:
            key = number()
        except StopIteration:
            return result
        assert key % 8 in (0, 2)
        result[key >> 3] = number() if not key % 8 else bytes(next(data) for _ in range(number()))


def receive(s):
    head = s.recv(1)
    assert head
    length = int.from_bytes(head + s.recv(head[0] & 3, socket.MSG_WAITALL), "little") >> 2
    return parse(s.recv(length, socket.MSG_WAITALL))


def send(s, data):
    n = 1 if len(data) < 64 else 2
    s.sendall((len(data) * 4 + n - 1).to_bytes(n, "little") + data)


def quiet(s):
    s.settimeout(.16)
    try:
        assert not s.recv(4096), "unexpected delivery"
    except TimeoutError:
        pass
    finally:
        s.settimeout(2)


@contextlib.contextmanager
def center(binary, **config):
    with tempfile.TemporaryDirectory() as cwd:
        with subprocess.Popen([binary, "-k", "lab", "-r", "192.0.2.33:21117"], cwd=cwd,
                              stdout=subprocess.DEVNULL, env=dict(os.environ, TEST_HBBS="no", **config)) as proc:
            try:
                for _ in range(60):
                    try:
                        with socket.create_connection(SERVER, .1):
                            break
                    except OSError:
                        time.sleep(.05)
                assert proc.poll() is None
                yield
            finally:
                proc.terminate()


def run(binary, mode, **env):
    with center(binary, **env), contextlib.ExitStack() as stack:
        def udp(host, port=0):
            sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
            sock.bind((host, port))

            sock.settimeout(2)
            return sock

        reg, answer, client = udp(B), udp(B), udp(A, 65535)
        reg.sendto(field(15, field(1, TARGET) + field(2, secrets.token_bytes(32)) + field(3, secrets.token_bytes(32))), SERVER)
        assert parse(parse(reg.recv(512))[16]).get(1, 0) == 0

        def attempt(port=None, force=False, licence=b"lab", repeat=None, nat=1):
            stream = repeat
            if not stream:
                stream = stack.enter_context(socket.create_connection(SERVER, 2, (A, 0)))
            data = field(1, TARGET) + field(2, nat) + field(3, licence)
            if port is not None:
                data += field(7, port)
            if force:
                data += field(8, 1)
            send(stream, field(8, data))
            if licence != b"lab":
                assert parse(receive(stream)[11]).get(3) == 3
                quiet(reg)
                return
            msg = parse(parse(reg.recv(4096))[9])
            assert bool(msg.get(5)) == force
            return stream, msg

        client.sendto(PROBE + b'\x08\x01', SERVER)
        quiet(client)
        client.sendto(field(8, field(1, TARGET) + field(7, 65535)), SERVER)
        quiet(reg)
        client.sendto(PROBE, SERVER)
        if mode == "disabled":
            quiet(client)
            assert not attempt(65535)[1].get(4)
            return
        assert parse(parse(client.recv(32))[21])[1] == 65535
        if mode == "forced":
            msg = attempt(65535)[1]
            assert msg[3] == 2 and not msg.get(4)
            return
        attempt(65535, licence=b"other")
        for port in (None, 0, 1, 65534, 65536, 2**31 - 1):
            assert not attempt(port)[1].get(4)
        assert not attempt(65535, force=True)[1].get(4)
        assert not attempt(65535, nat=2)[1].get(4)

        def reply(msg, target=TARGET):
            return field(10, field(1, msg[1]) + field(2, target) + field(4, 1) + field(5, b"1.5.5"))

        stream, first = attempt(65535)
        assert first[4] == 65535
        _, current = attempt(65535, repeat=stream)
        answer.sendto(reply(first), SERVER)
        answer.sendto(reply(current, b'987654321'), SERVER)
        client.sendto(reply(current), SERVER)
        answer.sendto(reply(current) + field(33, b'x' * 1500), SERVER)
        quiet(stream)
        quiet(client)
        answer.sendto(reply(current), SERVER)
        res = parse(receive(stream)[11])
        assert res[9] == 1
        encoded = int.from_bytes(res[1], "little")
        assert ((encoded & 0x1ffff) - ((encoded >> 17) & 65535)) == answer.getsockname()[1]
        answer.sendto(reply(current), SERVER)
        quiet(client)
        quiet(stream)
        stream, msg = attempt(65535)
        answer.sendto(field(6, field(1, TARGET)), SERVER)
        assert 7 in parse(answer.recv(512))
        answer.sendto(reply(msg), SERVER)
        quiet(stream)
        reg, answer = answer, reg
        stream, msg = attempt(65535)
        time.sleep(6.2)
        answer.sendto(reply(msg), SERVER)
        quiet(stream)
        assert not attempt(65535)[1].get(4)
        client.sendto(PROBE, SERVER)
        assert 21 in parse(client.recv(32))
        stream, msg = attempt(65535)
        answer.sendto(reply(msg), SERVER)
        assert parse(receive(stream)[11])[9] == 1


if __name__ == "__main__":
    if not __debug__ or socket.if_nameindex() != [(1, "lo")]:
        sys.exit(__doc__)
    path = str(Path(sys.argv[1]).resolve())
    for scenario, flags in [("normal", {}), ("disabled", {"STARRY_NATIVE_UDP": "false"}),
                            ("forced", {"ALWAYS_USE_RELAY": "Y"})]:
        run(path, scenario, **flags)
        print("PASS", scenario, flush=True)
