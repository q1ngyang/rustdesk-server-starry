"""Exercise two HBBRs in an isolated namespace. Arguments: bin-dir websocket-test new-output-dir."""
import json
import os
import secrets
import socket
import subprocess as sp
import sys
import time
from pathlib import Path


if len(sys.argv) != 4:
    sys.exit(__doc__)
if not __debug__:
    sys.exit('Assertions are required')
if socket.if_nameindex() != [(1, 'lo')]:
    sys.exit('Run in a dedicated loopback-only network namespace')
with socket.socket() as probe:
    probe.bind(('192.0.2.33', 0))
binary_dir = Path(sys.argv[1]).resolve()
client = Path(sys.argv[2]).resolve()
d = Path(sys.argv[3]).absolute()
d.mkdir(mode=0o700)
os.chdir(d)
os.umask(0o077)
procs = {}


def start(name, *cmd, **env):
    with open(name + '.log', 'ab') as f:
        procs[name] = sp.Popen(cmd, env=dict(os.environ, **env), stdout=f, stderr=f)


def stop(name):
    p = procs.pop(name)
    p.terminate()
    try:
        p.wait(4)
    except sp.TimeoutExpired:
        p.kill()
        p.wait()


def query(method, params=None):
    data = json.dumps(dict(auth_token=token, request_id='lab', method=method, params=params or {})).encode()
    with socket.create_connection(('127.0.0.1', 32115), 3) as s:
        magic = b'STARRYCTL/1\n'
        s.sendall(magic + len(data).to_bytes(4, 'big') + data)
        f = s.makefile('rb')
        assert f.readline() == magic
        res = json.loads(f.read(int.from_bytes(f.read(4), 'big')))
        assert res['ok'], res.get('error')
        return res['result']


def snap(label):
    r = query('relays')
    out = {'relays': r}
    for t in ['native', 'wss', 'mixed']:
        out[t] = query('allocation.simulate', dict(client_a={'ip': '192.0.2.1'}, client_b={'ip': '192.0.2.2'}, transport=t))
    Path(label + '.json').write_text(json.dumps(out, indent=2))
    print(label, r['health_snapshot_id'], flush=True)
    for node in r['relays']:
        ws = node['websocket']
        print(node['id'], node['native']['state'], ws['state'], ws['draining'],
              node['quality_candidate'], node['eligible_for'], ws['error_code'], flush=True)


def relay(p):
    start('r' + str(p), binary_dir / 'hbbr', '-p', str(p), STARRY_RELAY_TELEMETRY_SECRET_FILE=str(d / 'secret'), STARRY_RELAY_DRAINING_FILE=str(d / str(p)))


def proxy(p):
    start('p' + str(p), 'socat', f'OPENSSL-LISTEN:{p + 3},bind=127.0.0.1,reuseaddr,fork,cert=cert,key=server.key,verify=0', f'TCP:127.0.0.1:{p + 2}')


def wait_for(port, condition):
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        node = query('relays')['relays'][ports.index(port)]
        if condition(node['native']['state'], node['websocket']):
            return
        time.sleep(0.5)
    raise RuntimeError(f"Relay {port} did not converge")


def healthy(native, ws):
    return native == 'online' and ws['state'] == 'healthy' and ws['admission_open'] is True


token = secrets.token_hex(32)
Path('token').write_text(token)
Path('secret').write_text(secrets.token_hex(32))
for cn in ['ca', 'server']:
    sp.run([
        'openssl', 'req', '-new', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=' + cn,
        '-keyout', cn + '.key', '-out', cn + '.csr',
    ], stderr=sp.DEVNULL, check=True)
Path('ext').write_text('subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\n')
sp.run(['openssl', 'x509', '-req', '-in', 'ca.csr', '-signkey', 'ca.key',
        '-out', 'ca.pem', '-days', '2'], check=True)
sp.run(['openssl', 'x509', '-req', '-in', 'server.csr', '-CA', 'ca.pem', '-CAkey',
        'ca.key', '-CAcreateserial', '-out', 'cert', '-days', '2', '-extfile', 'ext'],
       check=True)
ports = [32117, 32217]
endpoints = [
    dict(relay=f'192.0.2.33:{p}', url=f'wss://localhost:{p + 3}/ws/telemetry',
         telemetry_secret_file=str(d / 'secret'))
    for p in ports
]
cfg = {
    'version': 4,
    'relay_servers': [endpoint['relay'] for endpoint in endpoints],
    'websocket_signal': {
        'enabled': True,
        'relay_health': dict(interval_seconds=5, timeout_ms=1000, success_threshold=1,
                             failure_threshold=1, endpoints=endpoints),
    },
}
Path('config.yaml').write_text(json.dumps(cfg))
try:
    for p in ports:
        relay(p)
        proxy(p)
    time.sleep(1)
    start('hbbs', binary_dir / 'hbbs', '-p', '32116', '--starry-config=' + str(d / 'config.yaml'), STARRY_LOCAL_CONTROL_TOKEN_FILE=str(d / 'token'), SSL_CERT_FILE=str(d / 'ca.pem'))
    time.sleep(4)
    for m in ['capabilities', 'status']:
        Path(m + '.json').write_text(json.dumps(query(m), indent=2))
    start('client', client, '--ignored', '--exact', 'two_relay_observation', '--nocapture', STARRY_LAB=str(d))

    def step(i, label):
        snap(label)
        Path('go' + str(i)).touch()
        if i == 0:
            for _ in range(100):
                if Path('pending').exists() and Path('pending').stat().st_size:
                    break
                time.sleep(0.1)
            port = int(Path('pending').read_text().split(':')[1])
            wait_for(port, lambda _, ws: ws['pending_pairs'] == 1)
            snap('pending')
            Path('pair').touch()
        f = Path('landed' + str(i))
        for _ in range(200):
            if f.exists() and f.stat().st_size:
                break
            assert procs['client'].poll() is None, 'protocol endpoint failed'
            time.sleep(0.1)
        p = int(f.read_text().split(':')[1])
        print(i, label, p, flush=True)
        return p
    for port in ports:
        wait_for(port, healthy)
    a = step(0, 'healthy')
    b = next((p for p in ports if p != a))
    Path(str(a)).touch()
    wait_for(a, lambda _, ws: ws['draining'] is True)
    assert step(1, 'drain') == b
    wait_for(a, lambda _, ws: ws['admission_rejections'] > 0 and ws['active_sessions'] == 1)
    assert step(2, 'retry') == b
    Path(str(a)).unlink()
    wait_for(a, healthy)
    step(3, 'recovered')
    stop('p' + str(b))
    wait_for(b, lambda native, ws: native == 'online' and ws['state'] == 'unhealthy')
    assert step(4, 'wss_down') == a
    proxy(b)
    wait_for(b, healthy)
    step(5, 'wss_back')
    stop('r' + str(a))
    wait_for(a, lambda native, ws: native == 'offline' and ws['state'] == 'unhealthy')
    assert step(6, 'node_down') == b
    relay(a)
    wait_for(a, lambda native, ws: healthy(native, ws) and ws['telemetry_restarts'] >= 1)
    step(7, 'restart')
    assert procs['client'].wait(4) == 0
    def observed(label, port):
        payload = json.loads(Path(label + '.json').read_text())
        return payload['relays']['relays'][ports.index(port)]

    def static(label, port):
        r = observed(label, port)
        m = r['meter']
        ws = r['websocket']
        assert m['source'] == 'static' and m['range'] == 'process'
        assert m['sampled_at_unix_ms'] == ws['observed_at_unix_ms']
        assert ws['telemetry_sequence'] > 0 and ws['process_instance_id']
        assert r['readiness']['source'] == 'static'
        return r

    if os.environ.get('STARRY_TEST_LEGACY_TELEMETRY') == '1':
        for label in ('healthy', 'retry', 'recovered', 'wss_back', 'restart'):
            for port in ports:
                assert observed(label, port).get('meter') is None
        print('PASS legacy telemetry health and routing, no invented counters')
    else:
        old = static('healthy', a)
        drained = static('drain', a)
        assert drained['readiness']['reason'] == 'DRAINING'
        assert drained['websocket']['process_instance_id'] == old['websocket']['process_instance_id']
        assert drained['websocket']['telemetry_sequence'] > old['websocket']['telemetry_sequence']
        for key in ('rx_bytes', 'tx_bytes'):
            assert drained['meter'][key] > old['meter'][key]
            assert static('retry', a)['meter'][key] >= drained['meter'][key]
        assert observed('node_down', a).get('meter') is None
        assert observed('wss_down', b).get('meter') is None
        assert static('wss_back', b)['meter']['rx_bytes'] > 0
        new = static('restart', a)
        assert new['websocket']['process_instance_id'] != old['websocket']['process_instance_id']
        print('PASS static process counters, drain, stale exclusion and new epoch', flush=True)
    for label in ('drain', 'retry'):
        sample = json.loads(Path(label + '.json').read_text())
        for mode in ('native', 'wss', 'mixed'):
            assert sample[mode]['selection']['relay_id'] == f'192.0.2.33:{b}'
finally:
    for n in list(procs):
        stop(n)
